//! The sweep asks every agent (`memory-sweep-every-agent`, rule 8;: "the sweep asking
//! every agent the same question through the one agent interface (which conversations it has, and how far each goes),
//! so Claude, Codex, Antigravity, OpenCode and our harness are covered the same way, with no agent named in the sweep").
//!
//! - **One question.** Each agent's entry answers which top-level conversations it has, as documents memory's client
//!   reads ([`agent_slots::MemoryKeys::conversations`]): its own files from a listing of its folder, or the spool
//!   documents the Gateway has already written for its chats, handed in as [`agent_slots::memory::Spools`]. An entry
//!   that does not answer is not swept; a removed agent has no entry, so its chats are left untouched.
//! - **Every folder in use.** Each agent is asked once per folder in use: the one it runs on now, every distinct
//!   Pioneer folder a chat of it ran in, and its own install's (the default), except on an instance that holds every
//!  agent to Pioneer's folders (test sweeps only its own folders).
//! - **Guarded.** Each answer goes through the guard on the Memory slot's limit ([`SlotGuard::guarded`]): an agent that
//!   times out or panics is marked faulty, left out of that round and asked again next time.
//! - **One list, one comparison, one send.** Every answer goes to memory's client as one list ([`m1`]); it answers with
//!   the pieces the store lacks, which `dt sync` sends, each session under its lock key as before. No split by kind: the
//!   same list, comparison and send for every document.
//! - **Not half old, half new.** The flag takes effect only once memory's client takes the list ([`m1::takes`], its
//!   exit-2 probe the only gate); until then the sweep, the after-switch check and `--memory-check` run as before, and
//!   Settings › Memory says why.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use agent_slots::memory::{Conversation, Spools};
use wire::{RanIn, SessionEntry};

use crate::agent::{AgentDef, Home, Slot, SlotGuard};

/// The Gateway's spool documents for one agent's chats, as it hands them in.
pub struct GatewaySpools(pub Vec<Conversation>);

impl Spools for GatewaySpools {
    fn documents(&self) -> Vec<Conversation> {
        self.0.clone()
    }
}

/// The names in the Gateway's spool folder (`<state>/memory/pioneer/`), from a listing: never a document opened.
pub fn spool_names(state_dir: &Path) -> HashSet<String> {
    let dir = crate::memory::spool_path(state_dir, "x").parent().map(Path::to_path_buf).unwrap_or_default();
    std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()
}

/// One agent's chats' spool documents the Gateway has written (the chat's, its explorers', its earlier branches'),
/// under `label` (the label a send of them goes under), each with the lock key it is sent under, as each is sent after a
/// turn: the chat's own (`chat_lock_key` of its store id) for the chat and its explorers, an earlier branch's own.
pub fn spool_documents(state_dir: &Path, entries: &[SessionEntry], def: &AgentDef, label: &str, names: &HashSet<String>) -> Vec<(Conversation, String)> {
    let mut out = Vec::new();
    let mut add = |id: &str, key: &str| {
        if names.contains(&format!("{id}.json")) {
            out.push((Conversation { host: label.to_owned(), path: crate::memory::spool_path(state_dir, id) }, key.to_owned()));
        }
    };
    for e in entries.iter().filter(|e| e.agent.0 == def.id && !crate::memory_capture::is_pio_session(&e.session_id.0)) {
        let id = crate::memory::store_id(&e.agent.0, &e.agent_session_id().0);
        let key = crate::memory::chat_lock_key(&id);
        add(&id, &key);
        for c in &e.subagents {
            add(&crate::memory::child_id(&id, &c.session_id.0), &key);
        }
        for b in &e.branches {
            let bid = crate::memory::store_id(&e.agent.0, &b.agent_session.0);
            add(&bid, &crate::memory::chat_lock_key(&bid));
        }
    }
    out
}

/// Every folder `def` is in use in, as the home its readers are handed: the one it runs on now (`now`), every distinct
/// Pioneer folder a chat of it ran in, and its own install's, unless the instance holds every agent to Pioneer's.
pub fn homes_in_use(folders: &crate::agent::folder::Folders, def: &AgentDef, entries: &[SessionEntry], now: &Home) -> Vec<Home> {
    let mut out = vec![now.clone()];
    if folders.root.as_os_str().is_empty() {
        return out;
    }
    let mut ran: Vec<&RanIn> = entries.iter().filter(|e| e.kind == def.kind).filter_map(|e| e.ran_in.as_ref()).filter(|r| matches!(r, RanIn::Pioneer(_))).collect();
    ran.dedup();
    for r in ran {
        out.push(crate::agent::folder::home_for(folders, Some(def), Some(r)));
    }
    if !folders.forced {
        out.push(crate::agent::folder::home_for(folders, None, None));
    }
    let mut uniq: Vec<Home> = Vec::new();
    for h in out {
        if !uniq.contains(&h) {
            uniq.push(h);
        }
    }
    uniq
}

/// What every agent answered: the documents, each once; the lock key of each spool document (its chat's); and the
/// agents left out this round, with why.
#[derive(Debug, Default)]
pub struct Asked {
    pub conversations: Vec<Conversation>,
    pub keys: HashMap<PathBuf, String>,
    pub faulty: Vec<String>,
}

/// The agents asked: every entry offered with these flags that answers the question.
pub fn asked_agents(flags: &wire::DevFlags) -> Vec<&'static AgentDef> {
    crate::agent::AGENTS.iter().copied().filter(|d| crate::agent::offered(d, flags) && d.memory_keys.conversations.is_some()).collect()
}

/// Ask every agent (blocking: each answer on the guard's own thread), its current folder from the environment.
/// `labels`: the label of each agent's spool documents, by its id ([`crate::memory::spool_host`]); an agent with none
/// has no spool documents handed in.
pub fn ask_every_agent(g: &SlotGuard, flags: &wire::DevFlags, folders: &crate::agent::folder::Folders, state_dir: &Path, entries: &[SessionEntry], labels: &HashMap<String, String>) -> Asked {
    ask(g, &asked_agents(flags), folders, state_dir, entries, labels, &crate::agent::home())
}

/// [`ask_every_agent`] of the agents `defs`, `now` the home they run on now.
pub fn ask(g: &SlotGuard, defs: &[&'static AgentDef], folders: &crate::agent::folder::Folders, state_dir: &Path, entries: &[SessionEntry], labels: &HashMap<String, String>, now: &Home) -> Asked {
    let names = spool_names(state_dir);
    // Layer A pre-m1 dedup: unconditionally skip individual native disk files owned by existing
    // `pio_*` chats (even if `uniform-memory-capture` was later toggled off — rollback-safe).
    // Directory roots (like a projects root holding side memory files) are preserved so Layer B
    // can still sweep unrelated legacy chats and `<project>/memory/**` side files.
    let pio_owned = crate::memory_capture::pio_owned_external_ids(entries);
    let mut out = Asked::default();
    let mut seen = HashSet::new();
    let mut failed: HashSet<&'static str> = HashSet::new();
    let store = g.store();
    let queued_before = store.queued_count();
    for pass in 0..2 {
        for &def in defs {
            if pass > 0 && failed.contains(def.id) {
                continue;
            }
            let Some(ask) = def.memory_keys.conversations else { continue };
            let docs = if pass == 0 {
                let d = labels.get(def.id).map(|l| spool_documents(state_dir, entries, def, l, &names)).unwrap_or_default();
                for (c, k) in &d {
                    out.keys.insert(c.path.clone(), k.clone());
                }
                d
            } else {
                labels.get(def.id).map(|l| spool_documents(state_dir, entries, def, l, &names)).unwrap_or_default()
            };
            let spools = Arc::new(GatewaySpools(docs.into_iter().map(|(c, _)| c).collect()));
            for home in homes_in_use(folders, def, entries, now) {
                let (h, sp) = (g.home(def, &home), spools.clone());
                match g.guarded(def, Slot::Memory, move || ask(&h, &*sp)) {
                    Ok(v) => {
                        for c in v {
                            if !c.path.is_dir() && crate::memory_capture::path_owned_by_pio(&c.path, &pio_owned) {
                                continue;
                            }
                            if seen.insert((c.host.clone(), c.path.clone())) {
                                out.conversations.push(c);
                            }
                        }
                    }
                    Err(f) => {
                        failed.insert(def.id);
                        out.faulty.push(format!("{} ({f})", def.look.name));
                        break;
                    }
                }
            }
        }
        // On a cold file-index (first sweep on a fresh instance or `--memory-check`), pass 1 queues
        // unindexed conversation files asynchronously; wait for that batch to finish folding and collect
        // them in canonical order once. On steady-state sweeps nothing is queued, so we stop immediately
        // without opening any conversation file.
        if pass == 0 {
            if store.queued_count() == queued_before {
                break;
            }
            store.wait_idle(std::time::Duration::from_secs(10));
            out.conversations.clear();
            seen.clear();
        }
    }
    out
}

/// The lock key a piece the client lists is sent under: its chat's, for a spool document the Gateway wrote (as after a
/// turn), else its file's, as the sweep keys it today ([`crate::memory::SweepPiece::key_in`]).
pub fn key_of(asked: &Asked, g: &SlotGuard, p: &crate::memory::SweepPiece) -> String {
    asked.keys.get(Path::new(&p.path)).cloned().unwrap_or_else(|| p.key_in(g))
}

/// The labels of the spool documents for every agent asked that has any chat in `entries`, as a send of them would go
/// now ([`crate::memory::spool_host`]).
pub async fn spool_labels(mem: &crate::memory::Memory, flags: &wire::DevFlags, entries: &[SessionEntry]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for def in asked_agents(flags) {
        // `agents-declare-route-and-label`: only an agent whose chats go from this app's record has spool documents;
        // one whose own files memory's client reads is not asked for a label it never posts under. Off: as before.
        if !crate::memory::capture_of(true, def).is_some_and(|c| c.from_record()) {
            continue;
        }
        if entries.iter().any(|e| e.agent.0 == def.id) {
            out.insert(def.id.to_owned(), crate::memory::spool_host(mem, def.id).await);
        }
    }
    out
}

/// Settings › Memory's words while the flag is on and the client takes the list (`faulty`: the agents left out).
pub fn on_words(faulty: &[String]) -> String {
    let mut s = "on: every agent is asked which conversations it has, and memory's client is given the one list".to_owned();
    if !faulty.is_empty() {
        s.push_str(&format!("; left out this time, asked again next time: {}", faulty.join(", ")));
    }
    s
}

/// Memory capture M1 contract. Everything that depends on its shape is in this module.
///
/// - **Memory's flag:** `DT_FLAG_BEHIND_LIST=1`, set on every call here ([`CLIENT_FLAG`], the one place), never on any
///  other call of the client. A spool under its agent's own label also needs `DT_FLAG_OPEN_AGENT_LABEL=1`, which
///  leaves to the instance's environment; the label is's ([`crate:memory:spool_host`]), so a spool goes under its
///   agent's name only where the client takes it.
/// - **Probe:** `dt behind --help`. Exit 0: the client takes the list. Exit 2 (argparse: no such subcommand, or its
///   flag off): it refuses. The only gate. Input errors exit 1, never 2.
/// - **Call:** `dt behind -`, the list on stdin as `{"conversations": [{"host", "path"}, …]}` (a path may be a folder:
///   Claude's projects root, for its orphan sessions and memory files).
/// - **Answer:** `dt check`'s warning on its own line when there is one, then one JSON object on one line: `pieces`
///   (`id`, `host`, `path`, `store_count`, `rows`, and `kind`, `why`, `conversation`), `total`, the counts `missing`,
///   `lost`, `behind`, `unreadable` and `refused` (each named, never sent), `warning`, `maintenance`; any other field is
///   allowed. Read only: it sends nothing and writes no `pending.json`.
/// - **Send:** `dt sync --pieces -`, stdin `{"pieces": [...]}` (the pieces as the client gave them), one session at a
///   time under its lock key. Its answer: `{"done": {<outcome>: n}, "pieces": [{"id", "outcome", "detail"}]}`, or
///   `{"skipped": "another sync is running", …}`.
pub mod m1 {
    use std::path::PathBuf;

    use serde_json::{Value, json};

    use agent_slots::memory::Conversation;

    use crate::memory::{Memory, SweepPiece};

    /// The subcommand.
    pub const SUBCOMMAND: &str = "behind";
    /// The memory service's own flag for M1, set on the client's command for every call here: the one place.
    pub const CLIENT_FLAG: Option<(&str, &str)> = Some(("DT_FLAG_BEHIND_LIST", "1"));

    /// What the probe found, for one client file (its path and modified time).
    #[derive(Clone, Default)]
    pub struct Probe(std::sync::Arc<std::sync::Mutex<Option<((PathBuf, Option<std::time::SystemTime>), Result<(), String>)>>>);

    impl PartialEq for Probe {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    impl std::fmt::Debug for Probe {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("m1::Probe")
        }
    }

    /// The client's command for `args`, with the memory service's flag (the client's own store and records settings, as every other
    /// call).
    async fn run(mem: &Memory, args: &[&str], stdin: Option<String>) -> Result<String, (Option<i32>, String)> {
        let env: Vec<(&str, &str)> = CLIENT_FLAG.into_iter().collect();
        crate::memory::dt_status_pub(mem, args, stdin, &env).await
    }

    /// Whether this instance's client takes the list: `Ok`, or why not in words. Asked once per client file (again when
    /// its path or modified time changes); a probe that could not run is asked again next time.
    pub async fn takes(mem: &Memory) -> Result<(), String> {
        let Some(client) = mem.client() else { return Err(format!("not yet: the memory client is not installed (looked for {})", mem.dt.display())) };
        if mem.store.is_none() {
            return Err("not yet: this instance doesn't capture".into());
        }
        let key = (client.clone(), std::fs::metadata(&client).and_then(|m| m.modified()).ok());
        if let Some((k, r)) = mem.every_probe.0.lock().unwrap().as_ref() {
            if *k == key {
                return r.clone();
            }
        }
        let r = match run(mem, &[SUBCOMMAND, "--help"], None).await {
            Ok(_) => Ok(()),
            Err((Some(2), e)) => Err(format!(
                "not yet: memory's client doesn't take the list of conversations ({} {SUBCOMMAND}: {}); update dt to run the sweep",
                client.display(),
                e.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("exit 2").trim()
            )),
            Err((_, e)) => return Err(format!("not yet: memory's client could not be asked whether it takes the list ({}); update dt to run the sweep", e.lines().next().unwrap_or("").trim())),
        };
        match &r {
            Ok(()) => eprintln!("memory: the memory client {} takes the list of conversations: the sweep asks every agent", client.display()),
            Err(why) => eprintln!("memory: the sweep asks every agent: {why}"),
        }
        *mem.every_probe.0.lock().unwrap() = Some((key, r.clone()));
        r
    }

    /// What the client answered for a list.
    #[derive(Debug, Default, PartialEq)]
    pub struct Behind {
        pub warning: String,
        pub report: String,
        pub pieces: Vec<SweepPiece>,
        /// Each piece as the client gave it (every field it wrote), by its id: what is handed back to `dt sync --pieces`.
        pub given: std::collections::HashMap<String, Value>,
        /// Each piece's rows on disk, as the client counts them, by its id (where it says).
        pub rows: std::collections::HashMap<String, u64>,
        /// Pieces looked at, where it says.
        pub total: Option<u64>,
        /// Its counts of those listed (where it gives them).
        pub kinds: Option<wire::MemoryBehindKinds>,
        /// Pieces it cannot read, by name, with why: never sent.
        pub unreadable: Vec<String>,
        /// Entries it refused, with why: never sent.
        pub refused: Vec<String>,
    }

    /// The list as the client is given it.
    pub fn input(list: &[Conversation]) -> String {
        json!({ "conversations": list.iter().map(|c| json!({ "host": c.host, "path": c.path.display().to_string() })).collect::<Vec<_>>() }).to_string()
    }

    /// One named entry of its `unreadable` or `refused`: "<id or path> (<host>): <why>".
    fn named(v: &Value) -> String {
        let text = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("");
        let what = if text("id").is_empty() { text("path") } else { text("id") };
        format!("{what} ({}): {}", text("host"), text("why"))
    }

    /// The client's answer, read: `<warning>\n<report as JSON>`, or the report alone (as `dt check`'s is read).
    pub fn read(text: &str) -> Behind {
        let (warning, report) = match text.rfind("\n{") {
            Some(i) => (text[..i].trim().to_owned(), text[i + 1..].trim().to_owned()),
            None if text.trim_start().starts_with('{') => (String::new(), text.trim().to_owned()),
            None => (text.trim().to_owned(), String::new()),
        };
        let v: Value = serde_json::from_str(&report).unwrap_or(Value::Null);
        let listed: Vec<Value> = v.get("pieces").and_then(|p| p.as_array()).cloned().unwrap_or_default();
        let pieces: Vec<SweepPiece> = listed.iter().filter_map(|p| serde_json::from_value(p.clone()).ok()).collect();
        let given = listed.iter().filter_map(|p| Some((p.get("id")?.as_str()?.to_owned(), p.clone()))).collect();
        let rows = listed.iter().filter_map(|p| Some((p.get("id")?.as_str()?.to_owned(), p.get("rows")?.as_u64()?))).collect();
        let count = |k: &str| v.get(k).and_then(|x| x.as_u64());
        let kinds = match (count("missing"), count("lost"), count("behind")) {
            (None, None, None) => None,
            (m, l, b) => Some(wire::MemoryBehindKinds { missing: m.unwrap_or(0), lost: l.unwrap_or(0), behind: b.unwrap_or(0) }),
        };
        let names = |k: &str| v.get(k).and_then(|x| x.as_array()).map(|a| a.iter().map(named).collect()).unwrap_or_default();
        Behind { warning, report, pieces, given, rows, total: count("total"), kinds, unreadable: names("unreadable"), refused: names("refused") }
    }

    /// The list given to the client: what the store lacks of it (read only). Its unreadable and refused entries are
    /// logged by name.
    pub async fn behind(mem: &Memory, list: &[Conversation]) -> Result<Behind, String> {
        let b = run(mem, &[SUBCOMMAND, "-"], Some(input(list))).await.map(|t| read(&t)).map_err(|(_, e)| e)?;
        for u in &b.unreadable {
            eprintln!("memory: memory's client cannot read {u}; not sent");
        }
        for r in &b.refused {
            eprintln!("memory: memory's client refused {r}; not sent");
        }
        Ok(b)
    }

    /// What one `dt sync --pieces` did: its outcomes counted, each piece's outcome line.
    #[derive(Debug, Default, PartialEq)]
    pub struct Synced {
        pub done: Vec<(String, u64)>,
        pub lines: Vec<String>,
    }

    /// Its answer, read: `{"done": {...}, "pieces": [{id, outcome, detail}]}`, or `{"skipped": <why>}` (every piece
    /// counted as skipped).
    pub fn read_sync(text: &str, n: usize) -> Synced {
        let v: Value = text.lines().rev().find_map(|l| serde_json::from_str::<Value>(l.trim()).ok().filter(|v| v.is_object())).unwrap_or(Value::Null);
        if let Some(why) = v.get("skipped") {
            let why = why.as_str().map(str::to_owned).unwrap_or_else(|| why.to_string());
            return Synced { done: vec![(format!("skipped ({why})"), n as u64)], lines: vec![format!("skipped: {why}")] };
        }
        let done = v.get("done").and_then(|d| d.as_object()).map(|m| m.iter().map(|(k, x)| (k.clone(), x.as_u64().unwrap_or(0))).collect()).unwrap_or_default();
        let lines = v
            .get("pieces")
            .and_then(|p| p.as_array())
            .map(|a| {
                a.iter()
                    .map(|p| {
                        let t = |k: &str| p.get(k).and_then(|x| x.as_str()).unwrap_or("");
                        if t("detail").is_empty() { format!("{}: {}", t("id"), t("outcome")) } else { format!("{}: {} ({})", t("id"), t("outcome"), t("detail")) }
                    })
                    .collect()
            })
            .unwrap_or_default();
        Synced { done, lines }
    }

    /// The pieces of one session sent by `dt sync --pieces -`, each as the client gave it in `b` (or as listed); no
    /// `pending.json`. Each piece's outcome line is logged.
    pub async fn sync(mem: &Memory, given: &std::collections::HashMap<String, Value>, pieces: &[SweepPiece]) -> Result<Synced, String> {
        let list: Vec<Value> = pieces.iter().map(|p| given.get(&p.id).cloned().unwrap_or_else(|| serde_json::to_value(p).unwrap_or(Value::Null))).collect();
        let text = run(mem, &["sync", "--pieces", "-"], Some(json!({ "pieces": list }).to_string())).await.map_err(|(_, e)| e)?;
        let s = read_sync(&text, pieces.len());
        for l in &s.lines {
            eprintln!("memory: {l}");
        }
        Ok(s)
    }
}

/// The sweep's answer as Settings › Memory shows it, from the client's answer.
pub fn sweep_of(at: String, answer: &Result<m1::Behind, String>) -> wire::MemorySweep {
    match answer {
        Ok(b) => wire::MemorySweep { at, ok: true, warning: b.warning.clone(), report: b.report.clone(), sent: String::new() },
        Err(e) => wire::MemorySweep { at, ok: false, warning: e.clone(), report: String::new(), sent: String::new() },
    }
}

/// The after-switch check, from the client's answer for the list after the sweep's send: every piece looked at, those
/// the store is behind on (with the store's count and the rows the client counts on disk), memory's counts of them,
/// and what it could not read or refused.
pub fn caught_up_of(at: String, answer: Result<m1::Behind, String>) -> wire::MemoryCaughtUp {
    match answer {
        Err(e) => wire::MemoryCaughtUp { at, error: Some(e), ..Default::default() },
        Ok(b) => {
            let behind: Vec<wire::MemoryBehind> = b
                .pieces
                .iter()
                .map(|p| wire::MemoryBehind { id: p.id.clone(), what: p.host.clone(), disk: b.rows.get(&p.id).copied().unwrap_or(p.store_count + 1), store: p.store_count })
                .collect();
            let pieces = b.total.unwrap_or(behind.len() as u64).max(behind.len() as u64) as u32;
            wire::MemoryCaughtUp { at, pieces, caught_up: pieces - behind.len() as u32, behind, unreadable: b.unreadable, refused: b.refused, kinds: b.kinds, ..Default::default() }
        }
    }
}

/// What `--memory-check` says it looked at, with the flag on and the client taking the list.
pub const CHECK_WHAT: &str = "every agent's conversations, as memory's client expands them";

#[cfg(test)]
mod tests {
    use super::*;

    /// The client's answer is read as `dt check`'s is: a warning, then the report; its pieces as today's list.
    #[test]
    fn the_answer_is_read_as_dt_checks() {
        let b = m1::read("2 behind\n{\"pieces\": [{\"id\": \"a\", \"host\": \"codex\", \"path\": \"/x\", \"store_count\": 3, \"rows\": 5}], \"total\": 9}");
        assert_eq!(b.warning, "2 behind");
        assert_eq!(b.pieces, vec![crate::memory::SweepPiece { id: "a".into(), host: "codex".into(), path: "/x".into(), store_count: 3 }]);
        assert_eq!(b.total, Some(9));
        let c = caught_up_of("t".into(), Ok(b));
        assert_eq!((c.pieces, c.caught_up, c.behind[0].disk, c.behind[0].store), (9, 8, 5, 3));
        assert_eq!(m1::read("{\"pieces\": []}").warning, "");
        assert!(m1::read("no report").pieces.is_empty());
    }

    /// Memory's answer as its note 21:35 gives it: the extra fields read or let pass; unreadable and refused
    /// named and never among the pieces; its counts where today's numbers go; each piece kept whole for the send.
    #[test]
    fn memorys_answer_is_read_as_it_gives_it() {
        let text = "Memory is missing 1 conversation\n{\"pieces\": [{\"id\": \"r1\", \"host\": \"codex\", \"path\": \"/r1.jsonl\", \"store_count\": 0, \"rows\": 9, \"kind\": \"conversation\", \"why\": \"missing\", \"conversation\": \"/r1.jsonl\"}], \"total\": 3, \"missing\": 1, \"lost\": 0, \"behind\": 0, \"differs_known\": 0, \"unreadable\": [{\"id\": \"u1\", \"host\": \"codex\", \"path\": \"/u1.jsonl\", \"store_count\": 0, \"why\": \"Error: Incorrect padding\"}], \"refused\": [{\"host\": \"nobody\", \"path\": \"/p\", \"why\": \"label not taken\"}], \"missing_by_kind\": {\"conversation\": 1}, \"maintenance\": {\"known\": true, \"last_finished\": \"x\"}, \"warning\": \"Memory is missing 1 conversation\"}";
        let b = m1::read(text);
        assert_eq!(b.warning, "Memory is missing 1 conversation");
        assert_eq!(b.pieces.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), vec!["r1"]);
        assert_eq!(b.given["r1"]["why"], "missing", "the piece is kept whole for dt sync --pieces");
        assert_eq!(b.unreadable, vec!["u1 (codex): Error: Incorrect padding".to_owned()]);
        assert_eq!(b.refused, vec!["/p (nobody): label not taken".to_owned()]);
        let c = caught_up_of("t".into(), Ok(b));
        assert_eq!((c.pieces, c.caught_up, c.behind.len()), (3, 2, 1));
        assert_eq!(c.kinds, Some(wire::MemoryBehindKinds { missing: 1, lost: 0, behind: 0 }));
        assert!(c.unreadable[0].starts_with("u1") && c.refused.len() == 1 && !c.behind.iter().any(|x| x.id == "u1"));
        let lines = crate::memory::caught_up_lines_of(&c, "s", "w");
        assert!(lines.contains("of those not in: 1 missing, 0 lost, 0 behind") && lines.contains("unreadable  u1") && lines.contains("refused  /p"), "{lines}");
    }

    /// `dt sync --pieces`'s answer: its outcomes counted and each piece's line; another sync running: every piece skipped.
    #[test]
    fn a_send_is_read_as_dt_sync_answers() {
        let s = m1::read_sync("{\"done\": {\"sent\": 2}, \"pieces\": [{\"id\": \"a\", \"outcome\": \"sent\", \"detail\": \"9 rows from 0; the store holds 9\"}, {\"id\": \"b\", \"outcome\": \"sent\", \"detail\": \"\"}]}", 2);
        assert_eq!(s.done, vec![("sent".to_owned(), 2)]);
        assert_eq!(s.lines, vec!["a: sent (9 rows from 0; the store holds 9)".to_owned(), "b: sent".to_owned()]);
        let k = m1::read_sync("{\"skipped\": \"another sync is running\", \"holder\": 1}", 3);
        assert_eq!(k.done, vec![("skipped (another sync is running)".to_owned(), 3)]);
    }

    use crate::agent::{AGENTS, AgentDef, MemoryKeys};

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sweep-every-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn entry(session: &str, agent: &str, kind: &str, extra: serde_json::Value) -> SessionEntry {
        let mut v = serde_json::json!({ "session_id": session, "agent": agent, "kind": kind, "folder": { "path": "/tmp", "name": "tmp" },
            "title": null, "state": "idle", "updated_at": "2026-12-05T00:00:00Z" });
        for (k, x) in extra.as_object().cloned().unwrap_or_default() {
            v[k] = x;
        }
        serde_json::from_value(v).unwrap()
    }

    /// A stand-in machine: one Claude conversation with a sub-agent, two Codex threads (one spawned by the other, as its
    /// index says), and the Gateway's spool documents for an Antigravity chat, a harness chat with an explorer and an
    /// earlier branch, and a chat of an agent no longer in the list.
    struct Machine {
        root: PathBuf,
        home: Home,
        state: PathBuf,
        entries: Vec<SessionEntry>,
        claude: PathBuf,
        codex: PathBuf,
        spawned: PathBuf,
        sub: PathBuf,
    }

    fn machine(name: &str) -> Machine {
        let root = tmp(name);
        let h = root.join("home");
        let claude = h.join(".claude/projects/-tmp-w/c1aude00-0000-4000-8000-0000000000aa.jsonl");
        write(&claude, "{\"type\":\"user\"}\n");
        let sub = h.join(".claude/projects/-tmp-w/c1aude00-0000-4000-8000-0000000000aa/subagents/agent-a1.jsonl");
        write(&sub, "{}\n");
        let codex = h.join(".codex/sessions/2026/12/05/rollout-2026-12-05T10-00-00-019a0c0d-0000-7000-8000-0000000000c1.jsonl");
        let spawned = h.join(".codex/sessions/2026/12/05/rollout-2026-12-05T10-00-05-019a0c0d-0000-7000-8000-0000000000c2.jsonl");
        write(&codex, "{}\n");
        write(&spawned, "{}\n");
        let sql = "create table threads (id text, source text); create table thread_spawn_edges (parent_thread_id text, child_thread_id text);\
                   insert into threads values ('019a0c0d-0000-7000-8000-0000000000c1', 'cli'), ('019a0c0d-0000-7000-8000-0000000000c2', '{\"subagent\":1}');\
                   insert into thread_spawn_edges values ('019a0c0d-0000-7000-8000-0000000000c1', '019a0c0d-0000-7000-8000-0000000000c2');";
        assert!(std::process::Command::new("sqlite3").arg(h.join(".codex/state_5.sqlite")).arg(sql).status().unwrap().success());
        let state = root.join("state");
        for id in ["antigravity__chat-A1", "builder__chat-H1", "builder__chat-H1__subagents__E1", "builder__chat-H0", "gone__chat-G1"] {
            write(&crate::memory::spool_path(&state, id), "{}");
        }
        let entries = vec![
            entry("A1", "antigravity", "antigravity", serde_json::json!({})),
            entry("H1", "harness/builder", "harness", serde_json::json!({
                "subagents": [{ "session_id": "E1", "title": "explorer", "state": "idle", "started_at": "" }, { "session_id": "E9", "title": "never sent", "state": "idle", "started_at": "" }],
                "branches": [{ "agent_session": "H0", "record": "H1~1", "seq": 3, "at": "", "text": "", "to": "" }] })),
            entry("G1", "gone", "gone", serde_json::json!({})),
            // A chat made while the Memory switch was off: no spool document was written, so nothing to send.
            entry("A2", "antigravity", "antigravity", serde_json::json!({})),
        ];
        let home = Home::with_vars(&AGENTS, |k| (k == "HOME").then(|| h.clone()));
        Machine { root, home, state, entries, claude, codex, spawned, sub }
    }

    fn labels() -> HashMap<String, String> {
        [("antigravity", "pioneer"), ("harness/builder", "pioneer")].into_iter().map(|(a, l)| (a.to_owned(), l.to_owned())).collect()
    }

    fn every(m: &Machine, g: &SlotGuard) -> Asked {
        let flags = crate::agent::all_flags();
        ask(g, &asked_agents(&flags), &crate::agent::folder::Folders::default(), &m.state, &m.entries, &labels(), &m.home)
    }

    /// Every agent answers the one question: Claude's and Codex's top-level files from their own folders (no sub-agent,
    /// no spawned thread), each agent captured from the Gateway's record its spool documents (the chat's, its explorer's,
    /// its earlier branch's), each with its chat's lock key; a removed agent's chats and a chat never sent are left out.
    #[test]
    fn every_agent_answers_the_same_question() {
        let m = machine("answers");
        let g = SlotGuard::new();
        let a = every(&m, &g);
        let got: std::collections::BTreeSet<(String, PathBuf)> = a.conversations.iter().map(|c| (c.host.clone(), c.path.clone())).collect();
        let spool = |id: &str| ("pioneer".to_owned(), crate::memory::spool_path(&m.state, id));
        let want: std::collections::BTreeSet<(String, PathBuf)> = [
            ("claude-code".to_owned(), m.claude.clone()),
            // Its one folder entry: the projects root.
            ("claude-code".to_owned(), m.claude.parent().and_then(|d| d.parent()).unwrap().to_path_buf()),
            ("codex".to_owned(), m.codex.clone()),
            spool("antigravity__chat-A1"),
            spool("builder__chat-H1"),
            spool("builder__chat-H1__subagents__E1"),
            spool("builder__chat-H0"),
        ]
        .into_iter()
        .collect();
        assert_eq!(got, want);
        assert!(!got.iter().any(|(_, p)| *p == m.spawned || *p == m.sub));
        assert_eq!(a.conversations.len(), got.len(), "each document once");
        assert_eq!(a.keys.get(&crate::memory::spool_path(&m.state, "builder__chat-H1__subagents__E1")).map(String::as_str), Some("pioneer:builder__chat-H1"));
        assert_eq!(a.keys.get(&crate::memory::spool_path(&m.state, "builder__chat-H0")).map(String::as_str), Some("pioneer:builder__chat-H0"));
        assert!(a.faulty.is_empty());
        // The same list on every call.
        assert_eq!(every(&m, &g).conversations, a.conversations);
        // Once indexed, no conversation file or spool document is opened to answer: all unreadable, the same answer.
        use std::os::unix::fs::PermissionsExt;
        let docs: Vec<PathBuf> = a.conversations.iter().map(|c| c.path.clone()).filter(|p| !p.is_dir()).chain([m.spawned.clone(), m.sub.clone()]).collect();
        for d in &docs {
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0)).unwrap();
        }
        let blind = every(&m, &g);
        for d in &docs {
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        assert_eq!(blind.conversations, a.conversations);
        let _ = std::fs::remove_dir_all(&m.root);
    }

    /// Byte-identical with the flag on and off: each chat's label and lock key in the sweep's list are the ones it is
    /// sent under after a turn (an agent's own file: its route's label and `lock_key_in`; a spool document: the label
    /// the spool send picks and its chat's key), and a spool document's store id is the chat's.
    #[tokio::test]
    async fn labels_and_keys_are_todays() {
        let m = machine("keys");
        let g = SlotGuard::new();
        let mem = crate::memory::Memory::default();
        let a = every(&m, &g);
        for c in &a.conversations {
            let piece = crate::memory::SweepPiece { id: String::new(), host: c.host.clone(), path: c.path.display().to_string(), store_count: 0 };
            let key = key_of(&a, &g, &piece);
            let stem = c.path.file_stem().unwrap().to_str().unwrap().to_owned();
            let of = |e: &&SessionEntry| stem.starts_with(&crate::memory::store_id(&e.agent.0, &e.session_id.0)) || e.branches.iter().any(|b| stem == crate::memory::store_id(&e.agent.0, &b.agent_session.0));
            if let Some(e) = m.entries.iter().find(of) {
                assert_eq!(c.host, crate::memory::spool_host(&mem, &e.agent.0).await, "{}", c.path.display());
                let chat = crate::memory::store_id(&e.agent.0, &e.agent_session_id().0);
                let branch = e.branches.iter().map(|b| crate::memory::store_id(&e.agent.0, &b.agent_session.0)).find(|b| c.path.file_stem().unwrap() == b.as_str());
                assert_eq!(key, crate::memory::chat_lock_key(&branch.unwrap_or(chat)), "{}", c.path.display());
            } else {
                let def = AGENTS.iter().find(|d| d.memory_keys.hosts.first() == Some(&c.host.as_str())).expect("an agent keeps it");
                assert_eq!(Some(c.host.as_str()), def.memory.label(), "the label it is posted under after a turn");
                assert_eq!(key, crate::memory::lock_key_in(&g, &c.host, &c.path), "{}", c.path.display());
                assert_eq!(key, crate::memory::lock_key(&c.host, &c.path));
            }
        }
        let names: Vec<String> = a.conversations.iter().filter(|c| c.path.starts_with(&m.state)).map(|c| c.path.file_stem().unwrap().to_string_lossy().into_owned()).collect();
        assert!(names.contains(&crate::memory::store_id("antigravity", "A1")) && names.contains(&crate::memory::store_id("harness/builder", "H1")));
        let _ = std::fs::remove_dir_all(&m.root);
    }

    static PANICS: AgentDef = AgentDef {
        id: "panics",
        kind: wire::AgentKind::of("panics"),
        memory_keys: MemoryKeys { conversations: Some(|_, _| panic!("a reader that panics")), ..MemoryKeys::BASE },
        ..AgentDef::BASE
    };
    static SLOW: AgentDef = AgentDef {
        id: "slow",
        kind: wire::AgentKind::of("slow"),
        memory_keys: MemoryKeys {
            conversations: Some(|_, _| {
                std::thread::sleep(Slot::Memory.limit() + std::time::Duration::from_secs(1));
                Vec::new()
            }),
            ..MemoryKeys::BASE
        },
        ..AgentDef::BASE
    };

    /// An agent that panics or overruns the Memory slot's limit is marked faulty and left out of that round; the
    /// others are asked as ever. With `agent-slots-guarded` off the guard still holds for the sweep.
    #[test]
    fn a_faulty_agent_is_left_out_of_the_round() {
        let m = machine("faulty");
        let g = SlotGuard::new();
        let claude = AGENTS.iter().copied().find(|d| d.memory_keys.hosts.first() == Some(&"claude-code")).unwrap();
        let a = ask(&g, &[&PANICS, &SLOW, claude], &crate::agent::folder::Folders::default(), &m.state, &m.entries, &labels(), &m.home);
        assert_eq!(a.conversations.iter().map(|c| c.path.clone()).collect::<Vec<_>>(), vec![m.claude.clone(), m.claude.parent().and_then(|d| d.parent()).unwrap().to_path_buf()]);
        assert_eq!(a.faulty.len(), 2, "{:?}", a.faulty);
        assert!(g.fault(&PANICS, Slot::Memory).is_some_and(|f| f.contains("panic")) && g.fault(&SLOW, Slot::Memory).is_some());
        let mut lines = agent_slots::contract(&PANICS);
        g.mark_lines(&PANICS, &mut lines);
        assert!(lines.iter().find(|l| l.slot == "memory").and_then(|l| l.fault.clone()).is_some(), "Settings › Agents shows it faulty");
        let _ = std::fs::remove_dir_all(&m.root);
    }

    /// Every folder in use: the one now, each distinct Pioneer folder a chat ran in, and the agent's own install's; an
    /// instance holding every agent to Pioneer's folders never sweeps the own install's (test sweeps only its own).
    #[test]
    fn every_folder_in_use() {
        let claude = AGENTS.iter().copied().find(|d| d.memory_keys.hosts.first() == Some(&"claude-code")).unwrap();
        let now = Home::with_vars(&AGENTS, |k| (k == "HOME").then(|| PathBuf::from("/h")));
        let ran = |d: &str| entry("C1", "claude", "claude", serde_json::json!({ "ran_in": { "on": "pioneer", "dir": d } }));
        let entries = vec![ran("/p/one"), ran("/p/two"), ran("/p/one"), entry("C2", "claude", "claude", serde_json::json!({ "ran_in": { "on": "own" } }))];
        let on = crate::agent::folder::Folders::new(Path::new("/d/state"), None);
        let var = match claude.records {
            agent_slots::Records::Folder { var, .. } => var,
            _ => unreachable!("its own folder"),
        };
        let dirs = |hs: Vec<Home>| hs.iter().map(|h| h.dir(var).map(Path::to_path_buf)).collect::<Vec<_>>();
        let got = dirs(homes_in_use(&on, claude, &entries, &now));
        assert!(got.contains(&Some(PathBuf::from("/p/one"))) && got.contains(&Some(PathBuf::from("/p/two"))), "{got:?}");
        assert_eq!(got.len(), 4, "now, two Pioneer folders and the own install's, each once: {got:?}");
        let forced = crate::agent::folder::Folders::new(Path::new("/d/state"), Some("pioneer"));
        assert_eq!(dirs(homes_in_use(&forced, claude, &entries, &now)).len(), 3, "no own install's folder on an instance that holds to Pioneer's");
    }

    /// The list as the client is given it: each document with its label.
    #[test]
    fn the_list_is_each_document_with_its_label() {
        let l = vec![Conversation { host: "codex".into(), path: "/a b.jsonl".into() }];
        assert_eq!(m1::input(&l), r#"{"conversations":[{"host":"codex","path":"/a b.jsonl"}]}"#);
    }
}
