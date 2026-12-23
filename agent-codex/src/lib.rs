//! Codex, through its published ACP adapter, on the owner's own ChatGPT login. Its records: its own
//! index (`$CODEX_HOME/state_5.sqlite`, read from a copy), each thread's rollout file, its rules file
//! (every folder, shared on this machine) and its threads' writer locks.

use std::path::{Path, PathBuf};

use serde_json::Value;
use agent_slots::types::{AgentKind, AgentRule, Decision, SubagentAbout};

use agent_slots::{
    AgentDef, Elsewhere, ElsewhereSlot, ForkSlot, HistorySlot, RewindPoint, RewindSlot, Home, Launch, Look, Media, MemoryRoute, Offered, Procs, Quirks, RulesHere, RulesSource,
    Saved, SessionsSlot, SignsIn, SourceCache, SubagentSlot, plain, source_of,
};
use agent_slots::{
    history::{self, Child, HistoryAt},
    machine::{Found, app_label, copy_db, one_line, query, stamp},
    mirror::{Ev, at_of, spoken, text},
};

/// Its kind: the family key its chats are saved under (an open id, step 3).
pub const KIND: AgentKind = AgentKind::of("codex");

/// Its pin: the adapter and the oldest Codex it supports, its download link (the release's `agents.toml` is
/// generated from every agent's own).
pub const PIN: &str = include_str!("../agent.toml");

/// The adapter package and its one version, from its `agent.toml` (the latest stable release when this
/// release was built; never resolved from npm at run time).
pub fn codex_acp() -> &'static str {
    agent_slots::own::adapter_in(PIN)
}

/// Its own folder (AH-H17, step 6): `$CODEX_HOME`, else `~/.codex`; its readers read only this.
pub const FOLDER: &str = "CODEX_HOME";

/// The apps that run its threads, by a part of their command line, the first that matches (AH-H16, step 6; the order
/// the Gateway's guess had).
const APPS: &[(&str, &str)] = &[("codex", "Codex"), ("claude", "Claude Code")];

/// A path under its own folder (`None`: the home it is given holds none of it).
/// Its saved chats, read for memory: its exception (group 5 of the standard-core plan).
pub mod memory_reader;
/// Its own files, its one exception (group 3 of the standard-core plan): every reader of them starts there.
pub mod own_files;

fn under(h: &Home, rel: &str) -> Option<PathBuf> {
    h.dir(FOLDER).map(|d| d.join(rel))
}

/// Where its writer locks are, as a process's open files name them (nothing matches without its folder).
fn locks(h: &Home) -> String {
    h.dir(FOLDER).map(|d| format!("{}/thread-writer-locks/", d.display())).unwrap_or_else(|| "\0".into())
}

fn argv(_: &Path) -> Vec<String> {
    vec!["npx".into(), "-y".into(), codex_acp().into()]
}

/// Its own index, the `threads` table, from a copy, when it changed. Sub-agent threads are left out.
fn scan(h: &Home, cache: &mut SourceCache, scratch: &Path) -> Vec<Found> {
    let Some(db) = own_files::index(h) else { return Vec::new() };
    let st = (stamp(&db).map(|s| s.1).unwrap_or(0), stamp(Path::new(&format!("{}-wal", db.display()))).map(|s| s.1).unwrap_or(0));
    if db.exists() && cache.stamp != Some(st) {
        if let Some(copy) = copy_db(&db, scratch, "codex-state.sqlite") {
            let rows = query(&copy, "select id, cwd, source, rollout_path, coalesce(nullif(name,''), nullif(title,''), nullif(first_user_message,''), preview) as title, coalesce(updated_at_ms, updated_at*1000) as ms from threads where archived = 0 and (first_user_message != '' or coalesce(name, '') != '') and source not like '{\"subagent%' and id not in (select child_thread_id from thread_spawn_edges)");
            cache.rows = rows
                .into_iter()
                .filter_map(|r| {
                    let id = r.get("id")?.as_str()?.to_owned();
                    let cwd = PathBuf::from(r.get("cwd")?.as_str()?);
                    let title = r.get("title").and_then(|t| t.as_str()).filter(|t| !t.trim().is_empty()).unwrap_or("Codex session");
                    let ms = r.get("ms").and_then(|m| m.as_i64()).unwrap_or(0);
                    let gone = !cwd.is_dir();
                    // `codex exec` threads (source "exec", originator codex_exec). Codex's
                    // `has_user_event` is 0 on every thread here, so it can't tell them apart.
                    let terminal = (r.get("source").and_then(|s| s.as_str()) == Some("exec")).then_some("codex exec");
                    Some(Found {
                        id,
                        kind: KIND,
                        source: "codex",
                        title: one_line(title),
                        resumable: !gone,
                        note: gone.then(|| "its folder is gone, so it can't be started here".to_owned()),
                        cwd,
                        updated: ms / 1000,
                        open_elsewhere: false,
                        elsewhere: None,
                        // Its rollout file: the thread's own record (read only, turn 41).
                        path: r.get("rollout_path").and_then(|p| p.as_str()).filter(|p| !p.is_empty()).map(PathBuf::from),
                        terminal,
                        ran_in: None,
                    })
                })
                .collect();
        }
        cache.stamp = Some(st);
    }
    cache.rows.clone()
}

/// Its rollout file, as its index names it.
fn history_file(_: &Home, _: &str, found: Option<&Found>) -> Option<PathBuf> {
    found.and_then(|f| f.path.clone())
}

/// Step 5: a thread's history, opened at a point in its rollout file, as its index names it.
fn open(h: &Home, _: &str, found: Option<&Found>, from: history::From) -> Option<HistoryAt> {
    history::open_file_in(&h.index, Some(&FOLD), found?.path.clone()?, from, false)
}

/// Step 5: a rollout followed from a place, each line checked and read.
fn follow(at: HistoryAt) -> history::Stream {
    history::follow_lines(at, line, check)
}

/// The shape every rollout line was written for (the format check, step 5): an object with a string `type` and its
/// `payload` as an object. Types it doesn't draw pass: only a shape it would misread makes it step aside.
pub(crate) fn check(v: &Value) -> Result<(), String> {
    if v.get("type").and_then(|t| t.as_str()).is_none() {
        return Err("a line with no type".into());
    }
    if !v.get("payload").is_some_and(|p| p.is_object()) {
        return Err("a line with no payload".into());
    }
    Ok(())
}

/// One rollout line.
pub(crate) fn line(v: &Value, _side: bool, _open_turn: &mut bool, out: &mut Vec<Ev>) {
    use agent_client_protocol_schema::v1::{SessionUpdate, StopReason, ToolCall, ToolCallStatus};
    let at = at_of(v);
    let Some(p) = v.get("payload") else { return };
    let pt = p.get("type").and_then(|t| t.as_str());
    match (v.get("type").and_then(|t| t.as_str()), pt) {
        (Some("response_item"), Some("message")) => {
            let role = p.get("role").and_then(|r| r.as_str()).unwrap_or("");
            for c in p.get("content").and_then(|c| c.as_array()).cloned().unwrap_or_default() {
                let Some(t) = c.get("text").and_then(|t| t.as_str()) else { continue };
                match role {
                    "user" if spoken(t) => out.push(Ev::Update(SessionUpdate::UserMessageChunk(text(t)), at)),
                    "assistant" if !t.trim().is_empty() => out.push(Ev::Update(SessionUpdate::AgentMessageChunk(text(t)), at)),
                    _ => {}
                }
            }
        }
        (Some("response_item"), Some("reasoning")) => {
            for s in p.get("summary").and_then(|c| c.as_array()).cloned().unwrap_or_default() {
                if let Some(t) = s.get("text").and_then(|t| t.as_str()).filter(|t| !t.trim().is_empty()) {
                    out.push(Ev::Update(SessionUpdate::AgentThoughtChunk(text(t)), at));
                }
            }
        }
        (Some("response_item"), Some("function_call" | "custom_tool_call")) => {
            let id = p.get("call_id").and_then(|x| x.as_str()).unwrap_or("call").to_owned();
            let name = p.get("name").and_then(|x| x.as_str()).unwrap_or("tool").to_owned();
            let input = p.get("arguments").or_else(|| p.get("input")).cloned();
            let call = ToolCall::new(id, name).status(ToolCallStatus::Completed).raw_input(input);
            out.push(Ev::Update(SessionUpdate::ToolCall(call), at));
        }
        (Some("event_msg"), Some("task_complete")) => out.push(Ev::TurnEnd(StopReason::EndTurn)),
        (Some("event_msg"), Some("turn_aborted")) => out.push(Ev::TurnEnd(StopReason::Cancelled)),
        _ => {}
    }
}

/// A spawned thread's rollout (`$CODEX_HOME/sessions/**/rollout-…-<id>.jsonl`). The id must be a
/// plain name.
fn subagent_file(h: &Home, _parent: &str, id: &str) -> Option<PathBuf> {
    rollout_file(h, id)
}

/// Step 5: a spawned thread whole: Codex names each once (no key), its title is the one it is listed under, and its
/// own rollout from the start.
fn child(h: &Home, parent: &str, id: &str) -> Option<Child> {
    let source = subagent_file(h, parent, id)?;
    Some(Child { key: None, about: subagent_about(h, parent, id), at: HistoryAt { source, offset: 0, open_turn: false, child: true } })
}

/// A thread's rollout (`$CODEX_HOME/sessions/**/rollout-…-<id>.jsonl`). The id must be a plain name.
fn rollout_file(h: &Home, id: &str) -> Option<PathBuf> {
    own_files::rollout(h, id)
}

/// A thread's own settings (starting never changes a session's settings), as codex-acp's mode. codex-acp
/// 2.6 opens a thread in the mode of its active permission profile, else its own default ("agent", Auto review),
/// and applies that mode with the next turn: so a thread whose settings are another mode would have them replaced.
/// Its rollout's latest `thread_settings_applied` (else `turn_context`) says what they are; read only.
///
/// With `agent-file-index` on, its latest settings line is asked of the index (the rollout folded once, kept current by
/// what is appended); a rollout not folded whole within the wait is read from its end, as before.
fn saved_mode(h: &Home, id: &str) -> Saved {
    let settings = rollout_file(h, id).and_then(|f| match h.index.ask(&f, Some(&FOLD), agent_slots::index::ASK_WAIT) {
        Some(i) if i.whole => i.get::<State>().and_then(|s| s.settings.clone()),
        _ => last_settings(&f),
    });
    match settings {
        Some(v) => mode_of_settings(&v),
        None => Saved::None,
    }
}

/// A thread's last recorded model and reasoning effort, read from its rollout ONLY when Pioneer's own
/// session record has neither `chosen` nor `config_options` yet.
/// Reads `turn_context` and `thread_settings_applied` independently of `approval_policy` so a mode-only
/// `thread_settings_applied` never erases an earlier `turn_context` model.
fn saved_settings(h: &Home, id: &str) -> Vec<(agent_slots::AtOpen, String)> {
    let (model, effort) = match rollout_file(h, id).and_then(|f| match h.index.ask(&f, Some(&FOLD), agent_slots::index::ASK_WAIT) {
        Some(i) if i.whole => i.get::<State>().map(|s| (s.model.clone(), s.effort.clone())),
        _ => Some(last_model_effort(&f)),
    }) {
        Some(pair) => pair,
        None => return Vec::new(),
    };
    let Some(model) = model else { return Vec::new() };
    let mut out = vec![(agent_slots::AtOpen::Model, model)];
    if let Some(effort) = effort {
        out.push((agent_slots::AtOpen::Effort, effort));
    }
    out
}

/// Only a line naming one of these is parsed for a thread's settings.
const SETTINGS: [&[u8]; 2] = [b"\"thread_settings_applied\"", b"\"turn_context\""];

/// Its folded state of one rollout (`agent-file-index`): the latest settings line's settings, its latest
/// non-empty model and effort (tracked independently so mode-only updates never erase model), and its time stamps.
#[derive(Debug, Clone, Default, PartialEq)]
struct State {
    settings: Option<Value>,
    model: Option<String>,
    effort: Option<String>,
    stamps: agent_slots::index::Stamps,
    /// The thread its first line names for memory's lock (C7), once that line is folded.
    thread: Option<String>,
}

impl agent_slots::index::Folded for State {
    fn fold(&mut self, line: &[u8], at: u64) {
        self.stamps.line(line, at);
        if at == 0 {
            self.thread = thread_of(serde_json::from_slice::<Value>(line).ok().as_ref());
        }
        if !SETTINGS.iter().any(|n| contains(line, n)) {
            return;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else { return };
        if let Some(t) = find_settings(&v) {
            self.settings = Some(t);
        }
        let (m, e) = find_model_effort(&v);
        if let Some(m) = m {
            self.model = Some(m);
        }
        if let Some(e) = e {
            self.effort = Some(e);
        }
    }

    fn save(&self) -> Value {
        serde_json::json!({
            "settings": self.settings,
            "model": self.model,
            "effort": self.effort,
            "stamps": self.stamps,
            "thread": self.thread,
        })
    }

    fn copy(&self) -> Box<dyn agent_slots::index::Folded> {
        Box::new(self.clone())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn stamps(&self) -> Option<&agent_slots::index::Stamps> {
        Some(&self.stamps)
    }
}

fn load(v: &Value) -> Option<Box<dyn agent_slots::index::Folded>> {
    let settings = match v.get("settings")? {
        Value::Null => None,
        s => Some(s.clone()),
    };
    let model = non_empty_str(v.get("model"));
    let effort = non_empty_str(v.get("effort"));
    let thread = v.get("thread").and_then(|t| t.as_str()).map(str::to_owned);
    Some(Box::new(State { settings, model, effort, stamps: serde_json::from_value(v.get("stamps")?.clone()).ok()?, thread }))
}

/// How its rollouts fold into the index.
pub static FOLD: agent_slots::index::Fold = agent_slots::index::Fold { id: "codex", version: 3, start: || Box::new(State::default()), load };

fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(|s| s.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// Extract `(model, effort)` from a rollout line (`turn_context` or `thread_settings_applied`) independently of
/// `find_settings`'s `approval_policy` guard.
fn find_model_effort(v: &Value) -> (Option<String>, Option<String>) {
    let Value::Object(o) = v else { return (None, None) };
    match o.get("type").and_then(|t| t.as_str()) {
        Some("thread_settings_applied") => {
            if let Some(ts) = o.get("thread_settings") {
                let model = non_empty_str(ts.get("model"));
                let effort = non_empty_str(ts.get("model_reasoning_effort"))
                    .or_else(|| non_empty_str(ts.get("reasoning_effort")))
                    .or_else(|| non_empty_str(ts.get("effort")));
                return (model, effort);
            }
            return (None, None);
        }
        Some("turn_context") => {
            if let Some(p) = o.get("payload") {
                let collab = p.get("collaboration_mode").and_then(|c| c.get("settings"));
                let model = non_empty_str(p.get("model"))
                    .or_else(|| collab.and_then(|s| non_empty_str(s.get("model"))));
                let effort = non_empty_str(p.get("effort"))
                    .or_else(|| non_empty_str(p.get("reasoning_effort")))
                    .or_else(|| non_empty_str(p.get("model_reasoning_effort")))
                    .or_else(|| collab.and_then(|s| non_empty_str(s.get("reasoning_effort"))));
                return (model, effort);
            }
            return (None, None);
        }
        _ => {}
    }
    for child in o.values() {
        let (m, e) = find_model_effort(child);
        if m.is_some() || e.is_some() {
            return (m, e);
        }
    }
    (None, None)
}

/// The rollout's latest non-empty `(model, effort)` across `thread_settings_applied` and `turn_context`, read
/// backward from EOF when the rollout is not yet folded whole in `FileIndex`.
fn last_model_effort(file: &Path) -> (Option<String>, Option<String>) {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(file) else { return (None, None) };
    let Ok(meta) = f.metadata() else { return (None, None) };
    let mut end = meta.len();
    let mut tail: Vec<u8> = Vec::new();
    let (mut model, mut effort) = (None, None);
    const CHUNK: u64 = 256 * 1024;
    loop {
        let start = end.saturating_sub(CHUNK);
        let mut buf = vec![0u8; (end - start) as usize];
        if f.seek(SeekFrom::Start(start)).is_err() || f.read_exact(&mut buf).is_err() {
            return (model, effort);
        }
        buf.extend_from_slice(&tail);
        tail = buf;
        let mut lines: Vec<&[u8]> = tail.split(|b| *b == b'\n').collect();
        let keep = if start > 0 { lines.remove(0).to_vec() } else { Vec::new() };
        for l in lines.iter().rev() {
            if !SETTINGS.iter().any(|n| contains(l, n)) {
                continue;
            }
            let Ok(v) = serde_json::from_slice::<Value>(l) else { continue };
            let (m, e) = find_model_effort(&v);
            if model.is_none() {
                model = m;
            }
            if effort.is_none() {
                effort = e;
            }
            if model.is_some() && effort.is_some() {
                return (model, effort);
            }
        }
        if start == 0 {
            return (model, effort);
        }
        tail = keep;
        end = start;
    }
}

/// The rollout's latest settings line (`thread_settings_applied`'s `thread_settings`, or a `turn_context`'s
/// payload), read from the end.
fn last_settings(file: &Path) -> Option<Value> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(file).ok()?;
    let mut end = f.metadata().ok()?.len();
    let mut tail: Vec<u8> = Vec::new();
    const CHUNK: u64 = 256 * 1024;
    loop {
        let start = end.saturating_sub(CHUNK);
        let mut buf = vec![0u8; (end - start) as usize];
        f.seek(SeekFrom::Start(start)).ok()?;
        f.read_exact(&mut buf).ok()?;
        buf.extend_from_slice(&tail);
        tail = buf;
        // Whole lines only: the first is cut unless the file starts there.
        let mut lines: Vec<&[u8]> = tail.split(|b| *b == b'\n').collect();
        let keep = if start > 0 { lines.remove(0).to_vec() } else { Vec::new() };
        for l in lines.iter().rev() {
            if !SETTINGS.iter().any(|n| contains(l, n)) {
                continue;
            }
            let Ok(v) = serde_json::from_slice::<Value>(l) else { continue };
            if let Some(t) = find_settings(&v) {
                return Some(t);
            }
        }
        if start == 0 {
            return None;
        }
        tail = keep;
        end = start;
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn find_settings(v: &Value) -> Option<Value> {
    match v {
        Value::Object(o) => {
            match o.get("type").and_then(|t| t.as_str()) {
                Some("thread_settings_applied") => return o.get("thread_settings").cloned(),
                Some("turn_context") if o.get("payload").is_some_and(|p| p.get("approval_policy").is_some()) => return o.get("payload").cloned(),
                _ => {}
            }
            o.values().find_map(find_settings)
        }
        _ => None,
    }
}

/// codex-acp 2.6's modes, from a thread's settings: read-only, workspace-write (each asking the person),
/// agent (Auto review), agent-full-access; the network off in all but full access. Anything else is said in
/// words and matched to none.
pub(crate) fn mode_of_settings(t: &Value) -> Saved {
    // A permission profile of the owner's own: the adapter offers it as a mode and opens the thread in it.
    if let Some(id) = t.get("active_permission_profile").and_then(|p| p.get("id").or(Some(p))).and_then(|p| p.as_str()).filter(|p| !p.starts_with(':')) {
        return Saved::Mode(format!("permission-profile:{id}"));
    }
    let approval = t.get("approval_policy").and_then(|a| a.as_str()).unwrap_or("?");
    let reviewer = t.get("approvals_reviewer").and_then(|a| a.as_str()).unwrap_or("user");
    // What it may write and whether it reaches the network: the sandbox policy where given, else the profile.
    let (fs, network) = if let Some(sp) = t.get("sandbox_policy").filter(|v| v.is_object()) {
        let fs = match sp.get("type").and_then(|v| v.as_str()) {
            Some("read-only") => "read-only",
            Some("workspace-write") => "workspace-write",
            Some("danger-full-access") => "full",
            _ => "?",
        };
        let net = fs == "full" || sp.get("network_access").and_then(|v| v.as_bool()).unwrap_or(false);
        (fs, net)
    } else if let Some(pp) = t.get("permission_profile").filter(|v| v.is_object()) {
        let fsys = pp.get("file_system");
        let fs = match (pp.get("type").and_then(|v| v.as_str()), fsys.and_then(|f| f.get("type")).and_then(|v| v.as_str())) {
            (Some("disabled"), _) | (_, Some("unrestricted")) => "full",
            (_, Some("restricted")) => {
                let writes = fsys.and_then(|f| f.get("entries")).and_then(|e| e.as_array()).is_some_and(|e| e.iter().any(|x| x.get("access").and_then(|a| a.as_str()) == Some("write")));
                if writes { "workspace-write" } else { "read-only" }
            }
            _ => "?",
        };
        let net = fs == "full" || pp.get("network").and_then(|v| v.as_str()) == Some("enabled");
        (fs, net)
    } else {
        ("?", false)
    };
    let mode = match (fs, network, approval, reviewer) {
        ("read-only", false, "on-request", "user") => Some("read-only"),
        ("workspace-write", false, "on-request", "user") => Some("workspace-write"),
        ("workspace-write", false, "on-request", "auto_review") => Some("agent"),
        ("full", _, "never", "user") => Some("agent-full-access"),
        _ => None,
    };
    match mode {
        Some(m) => Saved::Mode(m.into()),
        None => Saved::Unmatched(format!("files {fs}, network {}, approvals {approval}, reviewer {reviewer}", if network { "on" } else { "off" })),
    }
}

/// Its title is the one it is listed under, and its task its parent's card's.
fn subagent_about(_: &Home, _: &str, _: &str) -> Option<SubagentAbout> {
    None
}

/// A Codex thread whose writer lock another program holds open.
fn probe(procs: &Procs, h: &Home) -> Elsewhere {
    let mut out = Elsewhere::default();
    let locks = locks(h);
    for (pid, cmd) in &procs.all {
        if !cmd.contains("codex") {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else { continue };
        for fd in fds.flatten() {
            if let Ok(t) = std::fs::read_link(fd.path()) {
                let s = t.to_string_lossy();
                if let Some(rest) = s.split(&locks).nth(1).or_else(|| s.split("/.codex/thread-writer-locks/").nth(1)) {
                    out.ids.insert(rest.trim_end_matches(".lock").to_owned(), app_label(*pid, cmd, APPS, procs));
                }
            }
        }
    }
    out
}

/// Step 5: the same probe with its format check. A writer lock is `<thread id>.lock`, the id a plain name; a lock in
/// another shape can't say which thread it holds, so the answer is "can't tell" (held closed by the guard), never
/// "free".
fn checked(procs: &Procs, h: &Home) -> Elsewhere {
    let mut out = probe(procs, h);
    let locks = locks(h);
    for (pid, cmd) in &procs.all {
        if !cmd.contains("codex") {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else { continue };
        for fd in fds.flatten() {
            if let Ok(t) = std::fs::read_link(fd.path()) {
                let s = t.to_string_lossy();
                if let Some(rest) = s.split(&locks).nth(1).or_else(|| s.split("/.codex/thread-writer-locks/").nth(1)) {
                    if !rest.strip_suffix(".lock").is_some_and(plain) {
                        out.cant_tell = true;
                    }
                }
            }
        }
    }
    out
}

/// Codex keeps command prefixes in its rules file (`prefix_rule(pattern=[…], decision="allow")`);
/// they hold in every folder.
fn rules(h: &Home, _folder: &Path) -> Vec<AgentRule> {
    let Some(rules) = under(h, "rules/default.rules") else { return Vec::new() };
    let mut out = Vec::new();
    for line in std::fs::read_to_string(&rules).unwrap_or_default().lines() {
        let l = line.trim();
        let Some(inner) = l.strip_prefix("prefix_rule(").and_then(|r| r.strip_suffix(')')) else { continue };
        let pattern: Vec<String> = inner
            .split("pattern=[")
            .nth(1)
            .and_then(|r| r.split(']').next())
            .map(|p| p.split(',').map(|w| w.trim().trim_matches('"').to_owned()).filter(|w| !w.is_empty()).collect())
            .unwrap_or_default();
        let decision = if inner.contains(r#"decision="allow""#) { Decision::Allow } else { Decision::Reject };
        out.push(AgentRule {
            id: format!("codex:{}:{l}", rules.display()),
            kind: KIND,
            decision,
            text: format!("commands starting {}", pattern.join(" ")),
            every_folder: true,
            source: rules.display().to_string(),
        });
    }
    out
}

/// Take one rule out of its rules file.
fn revoke(id: &str) -> Result<bool, String> {
    let rest = id.strip_prefix("codex:").ok_or("bad rule id")?;
    let (file, line) = rest.split_once(":prefix_rule(").map(|(f, l)| (f, format!("prefix_rule({l}"))).ok_or("bad rule id")?;
    let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
    let kept: Vec<&str> = text.lines().filter(|l| l.trim() != line).collect();
    let found = kept.len() != text.lines().count();
    if found {
        std::fs::write(file, kept.join("\n") + "\n").map_err(|e| e.to_string())?;
    }
    Ok(found)
}

/// Memory's send lock (AH-H21, step 6; moved from the Gateway's `memory.rs`): a spawned thread is its parent's session
/// (its first line names the parent thread), else the thread's own id.
fn lock_key(path: &Path) -> String {
    let meta = std::fs::File::open(path).ok().and_then(|f| {
        use std::io::BufRead;
        let mut line = String::new();
        std::io::BufReader::new(f).read_line(&mut line).ok()?;
        serde_json::from_str::<Value>(&line).ok()
    });
    key_of(thread_of(meta.as_ref()).as_deref(), path)
}

/// The thread a rollout's first line names for the lock: a spawned thread's parent, else its own id.
fn thread_of(meta: Option<&Value>) -> Option<String> {
    let payload = meta.filter(|m| m.get("type").and_then(|t| t.as_str()) == Some("session_meta")).and_then(|m| m.get("payload"));
    let parent = payload.and_then(|p| p.pointer("/source/subagent/thread_spawn/parent_thread_id")).and_then(|t| t.as_str()).filter(|t| !t.is_empty());
    let own = payload.and_then(|p| p.get("id")).and_then(|t| t.as_str());
    parent.or(own).map(str::to_owned)
}

fn key_of(thread: Option<&str>, path: &Path) -> String {
    match thread {
        Some(t) => format!("codex:{t}"),
        None => format!("codex:{}", path.file_stem().and_then(|n| n.to_str()).unwrap_or("")),
    }
}

/// [`lock_key`] through the index (`agent-file-index`, C7): the thread its folded first line names, once the index
/// has folded that line (only a line ending in a newline is ever folded and kept); until then [`lock_key`] itself, from
/// the same bytes, so the key is byte-identical to today's in every case (a first line not yet ended parses as it
/// does today, and that answer is never kept).
fn lock_key_in(h: &Home, path: &Path) -> String {
    if let Some(i) = h.index.ask(path, Some(&FOLD), std::time::Duration::ZERO).filter(|i| i.offset > 0) {
        if let Some(s) = i.get::<State>() {
            return key_of(s.thread.as_deref(), path);
        }
    }
    lock_key(path)
}

/// The sweep's question (`memory-sweep-every-agent`): its top-level threads' rollout files,
/// `sessions/**/rollout-*.jsonl`. No rollout is opened to answer; memory's client expands each thread into its pieces.
///
/// - `agent-file-index` off: a listing of its own folder, a spawned thread (a sub-agent) left out as its own thread
///   index names it (`thread_spawn_edges`, or a sub-agent's `source`), read from a copy as Recent reads it: a
///   rollout's name does not say. A rollout that index does not know is a thread of its own.
/// - On: the index's records of its rollouts, a spawned thread left out by its record (the thread its first line names
///   is a parent's, not its own) and, as off, by its thread index: a spawned rollout need not name its parent in its
///   first line, and the thread index is not a conversation file.
fn conversations(h: &Home, _: &dyn agent_slots::memory::Spools) -> Vec<agent_slots::memory::Conversation> {
    let Some(sessions) = own_files::root(h) else { return Vec::new() };
    let rollout = |p: &Path| p.starts_with(&sessions) && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("rollout-") && n.ends_with(".jsonl"));
    let stem = |p: &Path| p.file_stem().and_then(|n| n.to_str()).unwrap_or("").to_owned();
    let listed = own_files::rollouts(h);
    // Its first line folded (until then the record cannot say whose thread it is: answered once it can), naming its own
    // thread, not a parent's.
    let own = |p: &Path, i: &agent_slots::index::Indexed| i.offset > 0 && i.get::<State>().and_then(|s| s.thread.as_deref()).is_none_or(|t| stem(p).ends_with(t));
    let files = match agent_slots::memory::from_index(h, Some(&FOLD), &listed, rollout, own) {
        Some(files) => files,
        None => listed,
    };
    if files.is_empty() {
        return Vec::new();
    }
    // Its thread index too, either way: a spawned thread's rollout need not name its parent in its first line
    // (`thread_spawn_edges` may be the only record of it).
    let spawned = spawned_threads(h);
    let files: Vec<PathBuf> = files.into_iter().filter(|p| !spawned.iter().any(|id| stem(p).ends_with(id.as_str()))).collect();
    files.into_iter().map(|path| agent_slots::memory::Conversation { host: MEMORY_HOST.into(), path }).collect()
}

/// The threads its index names as spawned (sub-agents), from a copy of the index (none when it has no index).
fn spawned_threads(h: &Home) -> Vec<String> {
    let Some(db) = own_files::index(h).filter(|d| d.is_file()) else { return Vec::new() };
    let scratch = std::env::temp_dir().join(format!("agent-codex-threads-{}-{:?}", std::process::id(), std::thread::current().id()));
    let Some(copy) = copy_db(&db, &scratch, "state.sqlite") else { return Vec::new() };
    let rows = query(&copy, "select id from threads where source like '{\"subagent%' union select child_thread_id as id from thread_spawn_edges");
    let _ = std::fs::remove_dir_all(&scratch);
    rows.into_iter().filter_map(|r| r.get("id")?.as_str().filter(|i| plain(i)).map(str::to_owned)).collect()
}

/// The memory client's host for its rollout files.
const MEMORY_HOST: &str = "codex";

agent_slots::built_for!(4);

pub static CODEX: AgentDef = AgentDef {
    id: "codex",
    interface: BUILT_FOR,
    kind: KIND,
    label: "codex",
    launch: Launch { argv, per_folder: None, source: || source_of(codex_acp()) },
    modes: Vec::new,
    learns_options: true,
    reviews: false,
    // Codex names pages for the Editor to show beside the chat.
    quirks: Quirks { says: "none: a plain ACP client (sub-agents in the protocol's form, the terminal display)", shows_pages: true, pages: Some(".codex/visualizations"), mcp_bounded_approval: false },
    steering: Offered::Yes("told to the running turn"),
    steer_route: agent_slots::SteerRoute::Prompt,
    instruction_route: agent_slots::InstructionRoute::Standard,
    // Its login and its own command, for its sign-in as it answers over ACP (step 7). A real
    // difference: ACP names no command (exceptions.toml, `signs_in`, stated).
    signs_in: Some(SignsIn { what: "ChatGPT login", how: "codex login", retry_env: &[] }),
    media: Media { images: true, files: true, blobs: true, image_limit: None, says: "images and files" },
    sessions: Some(SessionsSlot { source: "codex", label: "Codex", scan, read_only: None, read_only_text: None, bring_in: true, says: "its thread index, read from a copy", running_note: None }),
    history: Some(HistorySlot { file: history_file, needs_index: true, line, says: "its rollout file, followed as it grows", open, follow }),
    fork: Some(ForkSlot { then_load: false, says: "natively: its adapter's session/fork (the app server's thread/fork, a new rollout marked forked_from_id), open at once" }),
    rewind: Some(RewindSlot {
        point: RewindPoint::LastMessageBefore,
        says: "rewinds natively: its adapter's session/fork from the message before (the app server's thread/fork up to that turn, lastTurnId)",
    }),
    subagents: Some(SubagentSlot { file: subagent_file, about: subagent_about, key: None, says: "live; finished ones from their own threads' rollouts", child, follow }),
    elsewhere: Some(ElsewhereSlot { probe, checked, run_row: None, says: "a thread whose writer lock another program holds" }),
    rules: RulesSource::Files {
        read: rules,
        prefix: "codex:",
        revoke: Some(revoke),
        says: "its rules file: every folder, shared on this machine",
        here: RulesHere {
            source: "machine",
            none: "{n} command prefixes allowed always, in Codex's own rules",
            some: "{n} command prefixes allowed always, in Codex's own rules",
            every_folder: true,
            shared: true,
            shared_title: "Kept in Codex's own rules file: shared with every program on this machine, production included",
        },
    },
    memory: MemoryRoute::Host { says: "this app, labelled codex: its rollout file after each turn here, and the sweep for the rest; nothing is stored twice", label: "codex" },
    look: Look { name: "Codex", short: "codex", icon: "prompt", colour: "agent-codex", hex: "#7dcfff", path: "M4.3 5.2 7.1 8l-2.8 2.8M8.6 11h3.3" },
    why_not: &[],
    // The person's own Codex (codex-acp starts `CODEX_PATH`, else its bundled copy). 2.6.0 asks the
    // model for a predicted next prompt after every turn (`thread/sample`): a billed call nothing here uses.
    own: Some(agent_slots::own::OwnAgent { program: "codex", setting: "agents.codex.executable", hand: agent_slots::own::Hand::Env("CODEX_PATH"), extra_env: &[("CODEX_ACP_PROMPT_SUGGESTIONS", "false")] }),
    saved_mode: Some(saved_mode),
    saved_settings: Some(saved_settings),
    // codex-acp 2.6.0 sends `thread/resume` (and `thread/fork`) with no model of its own: ACP's `session/resume` has no
    // field for one and its `_meta` is read only for extra roots and the MCP wait. The `config` it sends is the JSON
    // object in `CODEX_CONFIG`, read once at its start, so Codex opens the thread on that `model` (measured on a
    // stand-in thread: no "recorded with model … but is resuming with …" warning, the thread's settings on it). Its
    // reasoning effort the same way, at Codex's own config key `model_reasoning_effort` (Codex 0.166's config; without it
    // Codex opens the thread at the carried model's own default effort, not the one the chat last ran at).
    model_at_open: Some(agent_slots::ModelAtOpen {
        env: "CODEX_CONFIG",
        keys: &[(agent_slots::AtOpen::Model, "model"), (agent_slots::AtOpen::Effort, "model_reasoning_effort")],
    }),
    // Codex's documented CODEX_HOME, which codex-acp passes on; "the directory must already exist".
    folder: Some(agent_slots::folder::Move { env: &[("CODEX_HOME", "{dir}")], args: &[], make: &["{dir}"] }),
    records: agent_slots::Records::Folder { var: FOLDER, under_home: ".codex" },
    // Declared (`agents-declare-route-and-label`): memory's client reads its own files, under its label.
    memory_keys: agent_slots::MemoryKeys {
        hosts: &[MEMORY_HOST],
        lock: Some(lock_key),
        lock_in: Some(lock_key_in),
        conversations: Some(conversations),
        capture: Some(agent_slots::Capture::OwnFiles { label: MEMORY_HOST }),
        ..agent_slots::MemoryKeys::BASE
    },
    fold: Some(&FOLD),
    // Its adapter's steering takes content blocks as a prompt does.
    steer_attachments: true,
    // Opening a thread another Codex holds: codex-acp's error says so.
    in_use: Some(agent_slots::InUse { says: &["thread_active_writer", "in use by another Codex"], app: "another Codex app" }),
    pin: Some(PIN),
    // Its saved chats, read for memory in memory's one format (`memory_reader`): nothing calls it yet.
    history_reader: Some(&memory_reader::READER),
    // Its older page reference, `::codex-inline-vis{file="x.html"}` (B14: Codex's own, so in its entry).
    page_marker: Some(PAGE_MARKER),
    footprint: agent_slots::RuntimeFootprint {
        home_rw: &[".codex"],
        env_override: Some("CODEX_HOME"),
        shared_ro: &[".agents", ".config/dt"],
        ..agent_slots::RuntimeFootprint::EMPTY
    },
    ..AgentDef::BASE
};

/// The opening of Codex's older page reference (`::codex-inline-vis{file="x.html"}`), from openai/codex.
pub const PAGE_MARKER: &str = "::codex-inline-vis{";

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn managed(writes: bool, network: &str) -> Value {
        let mut entries = vec![json!({ "path": { "type": "special", "value": { "kind": "root" } }, "access": "read" })];
        if writes {
            entries.push(json!({ "path": { "type": "path", "path": "/w" }, "access": "write" }));
            entries.push(json!({ "path": { "type": "special", "value": { "kind": "tmpdir" } }, "access": "write" }));
        }
        json!({ "type": "managed", "file_system": { "type": "restricted", "entries": entries }, "network": network })
    }

    /// The behaviour suite (`agent-slots`, step 2 of "Agent readers: the existing slots made general"), the same for
    /// every agent, on this crate's own samples (`samples/`, invented records laid out as it keeps them).
    #[test]
    fn behaves_as_the_interface_says_on_its_samples() {
        let s = agent_slots::behaviour::Samples::copy(&Path::new(env!("CARGO_MANIFEST_DIR")).join("samples"), &[&CODEX]);
        agent_slots::behaviour::run(&CODEX, &s);
    }

    /// C7: the lock key through the index is today's, byte for byte, for a spawned thread and its parent; a first line
    /// still being written answers as its file's own name, through the index or not, and the thread once it is whole.
    #[test]
    fn the_lock_key_through_the_index_is_todays() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("codex-lock-in-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let plain = Home { home: dir.clone(), folders: vec![(FOLDER, dir.clone())], repo: PathBuf::new(), index: Default::default() };
        let indexed = plain.clone().with_index(agent_slots::index::Index::of(std::sync::Arc::new(agent_slots::index::Folding)));
        let parent = dir.join("rollout-p.jsonl");
        std::fs::write(&parent, "{\"type\":\"session_meta\",\"payload\":{\"id\":\"T1\"}}\n{\"type\":\"x\"}\n").unwrap();
        let spawned = dir.join("rollout-s.jsonl");
        std::fs::write(&spawned, "{\"type\":\"session_meta\",\"payload\":{\"id\":\"T2\",\"source\":{\"subagent\":{\"thread_spawn\":{\"parent_thread_id\":\"T1\"}}}}}\n").unwrap();
        for f in [&parent, &spawned] {
            assert_eq!(lock_key_in(&indexed, f), lock_key(f));
            assert_eq!(lock_key_in(&plain, f), lock_key(f));
            assert_eq!(lock_key(f), "codex:T1");
        }
        // A first line still being written.
        let half = dir.join("rollout-h.jsonl");
        std::fs::write(&half, "{\"type\":\"session_meta\",\"payload\":{\"id\":\"T3").unwrap();
        assert_eq!((lock_key_in(&indexed, &half), lock_key_in(&plain, &half)), (lock_key(&half), lock_key(&half)));
        assert_eq!(lock_key(&half), "codex:rollout-h");
        let mut f = std::fs::OpenOptions::new().append(true).open(&half).unwrap();
        f.write_all(b"\"}}\n").unwrap();
        drop(f);
        assert_eq!((lock_key_in(&indexed, &half), lock_key_in(&plain, &half), lock_key(&half)), ("codex:T3".into(), "codex:T3".into(), "codex:T3".into()));
        // A first line that is whole JSON with no newline yet: today's key parses it; so does the key through the
        // index, which keeps nothing of it (its fold is still empty), until the newline lands.
        let ended = dir.join("rollout-e.jsonl");
        std::fs::write(&ended, "{\"type\":\"session_meta\",\"payload\":{\"id\":\"T4\"}}").unwrap();
        assert_eq!(lock_key(&ended), "codex:T4");
        assert_eq!((lock_key_in(&indexed, &ended), lock_key_in(&plain, &ended)), (lock_key(&ended), lock_key(&ended)));
        let i = indexed.index.ask(&ended, Some(&FOLD), std::time::Duration::ZERO).unwrap();
        assert_eq!((i.offset, i.get::<State>().unwrap().thread.clone()), (0, None), "an unended first line is kept");
        std::fs::OpenOptions::new().append(true).open(&ended).unwrap().write_all(b"\n").unwrap();
        assert_eq!((lock_key_in(&indexed, &ended), lock_key_in(&plain, &ended), lock_key(&ended)), ("codex:T4".into(), "codex:T4".into(), "codex:T4".into()));
        let i = indexed.index.ask(&ended, Some(&FOLD), std::time::Duration::ZERO).unwrap();
        assert_eq!(i.get::<State>().unwrap().thread.as_deref(), Some("T4"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_threads_settings_are_codex_acps_mode_or_none() {
        let t = |approval: &str, reviewer: &str, pp: Value| json!({ "approval_policy": approval, "approvals_reviewer": reviewer, "permission_profile": pp });
        assert_eq!(mode_of_settings(&t("on-request", "user", managed(true, "restricted"))), Saved::Mode("workspace-write".into()));
        assert_eq!(mode_of_settings(&t("on-request", "auto_review", managed(true, "restricted"))), Saved::Mode("agent".into()));
        assert_eq!(mode_of_settings(&t("on-request", "user", managed(false, "restricted"))), Saved::Mode("read-only".into()));
        assert_eq!(mode_of_settings(&t("never", "user", json!({ "type": "disabled" }))), Saved::Mode("agent-full-access".into()));
        // The network on with the workspace: none of the adapter's modes.
        assert!(matches!(mode_of_settings(&t("on-request", "auto_review", managed(true, "enabled"))), Saved::Unmatched(_)));
        // A turn_context's sandbox policy.
        let tc = json!({ "approval_policy": "on-request", "approvals_reviewer": "user", "sandbox_policy": { "type": "workspace-write", "network_access": false } });
        assert_eq!(mode_of_settings(&tc), Saved::Mode("workspace-write".into()));
        // A permission profile of the owner's own.
        assert_eq!(mode_of_settings(&json!({ "active_permission_profile": { "id": "dev" } })), Saved::Mode("permission-profile:dev".into()));
    }

    #[test]
    fn the_latest_settings_line_of_a_rollout_is_read_from_its_end() {
        let dir = std::env::temp_dir().join(format!("codex-saved-{}", std::process::id()));
        let day = dir.join("sessions/2026/11/16");
        std::fs::create_dir_all(&day).unwrap();
        let id = "01a1c700-0000-7132-bb86-000000000089";
        let f = day.join(format!("rollout-2026-11-16T10-00-00-{id}.jsonl"));
        let line = |reviewer: &str| json!({ "type": "event_msg", "payload": { "type": "thread_settings_applied", "thread_settings": { "approval_policy": "on-request", "approvals_reviewer": reviewer, "permission_profile": managed(true, "restricted") } } }).to_string();
        let filler = json!({ "type": "response_item", "payload": { "text": "x".repeat(300_000) } }).to_string();
        std::fs::write(&f, [line("auto_review"), filler.clone(), line("user"), filler.clone(), filler].join("\n") + "\n").unwrap();
        let h = Home { home: dir.clone(), folders: vec![(FOLDER, dir.clone())], repo: PathBuf::new(), index: Default::default() };
        assert_eq!(saved_mode(&h, id), Saved::Mode("workspace-write".into()));
        assert_eq!(saved_mode(&h, "01a1c700-0000-0000-0000-000000000000"), Saved::None);
        std::fs::write(&f, "{\"type\":\"session_meta\"}\n").unwrap();
        assert_eq!(saved_mode(&h, id), Saved::None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Lock-In #3: `saved_settings` extracts `model` and `effort` from `turn_context` (even without
    /// `approval_policy`, and from `collaboration_mode.settings`) and `thread_settings_applied`, never
    /// letting a later mode-only `thread_settings_applied` erase an earlier `turn_context` model — verified
    /// through BOTH `FileIndex` (`FOLD` v3) and direct backward tail-scan (`last_model_effort`).
    #[test]
    fn saved_settings_reads_turn_context_and_survives_mode_only_updates() {
        use agent_slots::AtOpen;
        let dir = std::env::temp_dir().join(format!("codex-saved-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let day = dir.join("sessions/2026/12/16");
        std::fs::create_dir_all(&day).unwrap();
        let id = "01a1c700-0000-7132-bb86-000000000099";
        let f = day.join(format!("rollout-2026-12-16T10-00-00-{id}.jsonl"));
        // turn_context WITHOUT approval_policy (collaboration_mode.settings fallback) followed by a mode-only
        // thread_settings_applied without model/effort, plus whitespace-only line that must be ignored.
        let tc1 = json!({
            "type": "turn_context",
            "payload": {
                "collaboration_mode": { "settings": { "model": "gpt-5.4", "reasoning_effort": "high" } }
            }
        })
        .to_string();
        let mode_only = json!({
            "type": "event_msg",
            "payload": {
                "type": "thread_settings_applied",
                "thread_settings": { "approval_policy": "on-request", "approvals_reviewer": "user" }
            }
        })
        .to_string();
        let blank_model = json!({
            "type": "turn_context",
            "payload": { "model": "   ", "effort": "" }
        })
        .to_string();
        let filler = json!({ "type": "response_item", "payload": { "text": "x".repeat(300_000) } }).to_string();
        std::fs::write(&f, [tc1, filler.clone(), mode_only, blank_model, filler].join("\n") + "\n").unwrap();

        let plain = Home { home: dir.clone(), folders: vec![(FOLDER, dir.clone())], repo: PathBuf::new(), index: Default::default() };
        let indexed = plain.clone().with_index(agent_slots::index::Index::of(std::sync::Arc::new(agent_slots::index::Folding)));

        // Direct backward tail-scan (plain) and FileIndex FOLD v3 (indexed) must agree 100%.
        let want = vec![(AtOpen::Model, "gpt-5.4".into()), (AtOpen::Effort, "high".into())];
        assert_eq!(saved_settings(&plain, id), want);
        assert_eq!(saved_settings(&indexed, id), want);

        // Newer explicit model + effort overrides earlier values.
        let tc2 = json!({
            "type": "turn_context",
            "payload": { "model": "gpt-5.4-mini", "effort": "low" }
        })
        .to_string();
        let mut content = std::fs::read_to_string(&f).unwrap();
        content.push_str(&tc2);
        content.push('\n');
        std::fs::write(&f, content).unwrap();
        let want2 = vec![(AtOpen::Model, "gpt-5.4-mini".into()), (AtOpen::Effort, "low".into())];
        assert_eq!(saved_settings(&plain, id), want2);
        assert_eq!(saved_settings(&indexed, id), want2);

        // State::load handles absent/null model & effort cleanly.
        let stamps = serde_json::to_value(agent_slots::index::Stamps::default()).unwrap();
        let loaded = (FOLD.load)(&json!({ "settings": null, "stamps": stamps, "thread": null })).expect("load with absent model/effort");
        let st = loaded.as_any().downcast_ref::<State>().unwrap();
        assert_eq!((st.model.as_deref(), st.effort.as_deref()), (None, None));
        let loaded_null = (FOLD.load)(&json!({ "settings": null, "model": null, "effort": null, "stamps": stamps, "thread": null })).expect("load with null model/effort");
        let st2 = loaded_null.as_any().downcast_ref::<State>().unwrap();
        assert_eq!((st2.model.as_deref(), st2.effort.as_deref()), (None, None));
        assert_eq!(FOLD.version, 3);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
