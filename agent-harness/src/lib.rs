//! Our harness's agents, `builder` and `agent1`: served over ACP by this repository's `harness-acp`
//! (the agents on disk in a local harness checkout). Their chats run only here, so their history and sub-agent
//! records are this app's own; terminal `harness run`s leave talk records, read-only.

use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
};

use agent_slots::types::{AgentKind, HistoryEvent, ModeInfo};

use agent_slots::{
    AgentDef, Elsewhere, ElsewhereSlot, ForkSlot, Home, RewindPoint, RewindSlot, Launch, LaunchCtx, Look, StartFolders, Media, MemoryRoute, Offered, Procs, Quirks, RulesHere, RulesSource, Run,
    SessionsSlot, Slot, SourceCache,
};
use agent_slots::machine::{Found, one_line, stamp};

const HEAD: u64 = 64 * 1024;

/// Our harness's modes, as harness-acp names them (`MODES` there); the folder view offers them
/// before any session has started.
pub fn modes() -> Vec<ModeInfo> {
    [
        ("ask_first", "Ask first", "Asks before every edit, command and other action"),
        ("accept_edits", "Accept edits", "File edits in this folder go ahead; commands and other actions still ask"),
    ]
    .into_iter()
    .map(|(id, name, d)| ModeInfo { id: id.into(), name: name.into(), description: Some(d.into()) })
    .collect()
}

fn argv(name: &str, harness_acp: &Path) -> Vec<String> {
    // Sealed releases ship a pre-synced read-only `.venv` inside `harness-acp/`: invoke its Python
    // interpreter directly (`-m harness_acp`) so launch never triggers `uv` lockfile validation or
    // `.venv/.lock` writes under read-only sealed permissions / Linux Landlock. Fall back to `uv run`
    // only when `.venv/bin/python` does not exist (e.g. unsynced dev checkout or unit-test placeholders).
    let venv_py = harness_acp.join(".venv").join("bin").join("python");
    if venv_py.is_file() {
        vec![venv_py.display().to_string(), "-m".into(), "harness_acp".into(), name.into()]
    } else {
        vec!["uv".into(), "run".into(), "--project".into(), harness_acp.display().to_string(), "harness-acp".into(), name.into()]
    }
}

/// The folders its start is handed (B15): its program, `harness-acp/` in the app's own folder; its sessions folder in
/// the instance's state, where harness-acp keeps its sessions so `session/load` can reopen them; and the Gateway's review
/// folder, where it keeps its review snapshots.
pub const START_FOLDERS: StartFolders = StartFolders { program: Some("harness-acp"), sessions: Some("harness-sessions"), review: true };

/// The harness agent is built for one folder, starts in the folder's mode for it, and keeps review
/// snapshots where the host reads them.
fn per_folder(c: &LaunchCtx) -> Vec<String> {
    vec![
        "--folder".to_owned(),
        c.folder.to_owned(),
        "--mode".to_owned(),
        c.mode.clone(),
        "--review-dir".to_owned(),
        c.review_dir.display().to_string(),
        "--session-dir".to_owned(),
        c.session_dir.display().to_string(),
    ]
}

/// A talk record's title and time: the first prompt (without the scripted run's preamble).
pub(crate) fn read_talk(path: &Path, updated: i64, repo: &Path) -> Option<Found> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = vec![0u8; HEAD as usize];
    let n = f.read(&mut head).ok()?;
    talk_of(&head[..n], path, updated, repo)
}

/// A talk's Recent row from its first 64 KB (`head`).
fn talk_of(head: &[u8], path: &Path, updated: i64, repo: &Path) -> Option<Found> {
    let text = String::from_utf8_lossy(head);
    let agent = text.lines().next()?.trim_start_matches("# ").split(" — ").next()?.trim().to_owned();
    let first = text.split("**you:**").nth(1)?.split("\n**").next()?.trim();
    // A scripted or supervised run puts its rules first, then a blank line, then the prompt.
    let preamble = first.starts_with("Scripted run") || first.starts_with("Supervised run") || first.starts_with("Turn ");
    let prompt = if preamble { first.split("\n\n").nth(1).unwrap_or(first) } else { first };
    // `harness run --turns` writes "mode: unsupervised (scripted turns)" or "mode: supervised by …
    // (one scripted turn per run …)"; a person's talk writes "mode: supervised (a person …)".
    let mode = text.lines().take(4).find_map(|l| l.strip_prefix("mode:")).unwrap_or("");
    let scripted = mode.contains("scripted") || preamble;
    Some(Found {
        id: format!("talk:{}", path.strip_prefix(repo).unwrap_or(path).display()),
        kind: KIND,
        source: "harness-cli",
        title: format!("{} · {}", agent, one_line(prompt)),
        cwd: repo.to_path_buf(),
        updated,
        resumable: false,
        note: Some("a harness talk: its record is a text summary, not a history the harness can load, so it opens read-only".into()),
        open_elsewhere: false,
        elsewhere: None,
        path: Some(path.to_path_buf()),
        terminal: scripted.then_some("harness --turns"),
        ran_in: None,
    })
}

/// Terminal harness runs: the talk records in `<repo>/talks/**/*.md`, re-read only when changed.
fn scan(h: &Home, cache: &mut SourceCache, _scratch: &Path) -> Vec<Found> {
    // No checkout: the native harness is off (no development flag), or none is configured.
    if h.repo.as_os_str().is_empty() {
        return vec![];
    }
    let mut seen = HashSet::new();
    let mut stack = vec![(h.repo.join("talks"), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                if depth < 2 {
                    stack.push((p, depth + 1));
                }
                continue;
            }
            if p.extension().is_none_or(|x| x != "md") {
                continue;
            }
            let Some(st) = stamp(&p) else { continue };
            seen.insert(p.clone());
            if cache.files.get(&p).is_some_and(|(s, _)| *s == st) && !cache.pending.contains(&p) {
                continue;
            }
            // From the index when it has the whole talk (`agent-file-index`), else its first 64 KB read as before.
            let found = match h.index.ask(&p, Some(&FOLD), std::time::Duration::ZERO) {
                Some(i) if i.whole => {
                    cache.pending.remove(&p);
                    i.get::<State>().and_then(|s| talk_of(&s.head, &p, st.1, &h.repo))
                }
                _ => {
                    if h.index.is_store() {
                        cache.pending.insert(p.clone());
                    }
                    read_talk(&p, st.1, &h.repo)
                }
            };
            cache.files.insert(p, (st, found));
        }
    }
    cache.files.retain(|p, _| seen.contains(p));
    cache.pending.retain(|p| seen.contains(p));
    cache.files.values().filter_map(|(_, f)| f.clone()).collect()
}

/// Its folded state of one talk record (`agent-file-index`): its first 64 KB, what its Recent row is read from (its
/// first prompt), never more.
#[derive(Debug, Clone, Default, PartialEq)]
struct State {
    head: Vec<u8>,
}

impl agent_slots::index::Folded for State {
    fn fold(&mut self, line: &[u8], _at: u64) {
        let room = (HEAD as usize).saturating_sub(self.head.len());
        if room > 0 {
            self.head.extend_from_slice(&line[..line.len().min(room)]);
            if line.len() < room {
                self.head.push(b'\n');
            }
        }
    }

    fn save(&self) -> serde_json::Value {
        // Its bytes as text: the row reads them as text (a character cut at 64 KB reads the same either way).
        serde_json::json!({ "head": String::from_utf8_lossy(&self.head) })
    }

    fn copy(&self) -> Box<dyn agent_slots::index::Folded> {
        Box::new(self.clone())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn load(v: &serde_json::Value) -> Option<Box<dyn agent_slots::index::Folded>> {
    Some(Box::new(State { head: v.get("head")?.as_str()?.as_bytes().to_vec() }))
}

/// How its talk records fold into the index.
pub static FOLD: agent_slots::index::Fold = agent_slots::index::Fold { id: "harness", version: 1, start: || Box::new(State::default()), load };

/// A talk record as numbered events: `**you:** …` and `**<agent>:** …` blocks, in order.
fn read_only(found: &Found) -> Vec<HistoryEvent> {
    match found.path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
        Some(text) => talk_events(found, &text),
        None => Vec::new(),
    }
}

/// [`read_only`] from the record's text, handed in.
fn talk_events(found: &Found, text: &str) -> Vec<HistoryEvent> {
    use agent_client_protocol_schema::v1::{ContentBlock, ContentChunk, SessionId, SessionNotification, SessionUpdate};
    let sid = SessionId::new(found.id.clone());
    let mut out: Vec<HistoryEvent> = Vec::new();
    let mut push = |u: SessionUpdate| {
        let seq = out.len() as u64;
        out.push(HistoryEvent { seq, update: Some(SessionNotification::new(sid.clone(), u)), turn_end: None });
    };
    let user = |t: String| SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::from(t)));
    let agent = |t: String| SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(t)));
    let mut cur: Option<(bool, String)> = None;
    for line in text.lines().skip(1) {
        let starts = line.strip_prefix("**").and_then(|r| r.split_once(":**"));
        match starts {
            Some((who, rest)) if !who.contains(' ') => {
                if let Some((u, t)) = cur.take() {
                    push(if u { user(t.trim().to_owned()) } else { agent(t.trim().to_owned()) });
                }
                cur = Some((who == "you", rest.trim_start().to_owned()));
            }
            _ => {
                if let Some((_, t)) = cur.as_mut() {
                    t.push('\n');
                    t.push_str(line);
                }
            }
        }
    }
    if let Some((u, t)) = cur.take() {
        push(if u { user(t.trim().to_owned()) } else { agent(t.trim().to_owned()) });
    }
    out
}

/// A terminal harness run going now: `harness run <agent> …` (by uv or python).
fn probe(procs: &Procs, _h: &Home) -> Elsewhere {
    let mut out = Elsewhere::default();
    for (pid, cmd) in &procs.all {
        if let Some(rest) = cmd.split(" harness run ").nth(1).or_else(|| cmd.split("harness/__main__.py run ").nth(1)) {
            if !cmd.contains("harness-acp") {
                let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).unwrap_or_default();
                let scripted = rest.split_whitespace().any(|a| a == "--turns");
                out.runs.push((*pid, cwd, rest.split_whitespace().next().unwrap_or("agent").to_owned(), scripted));
            }
        }
    }
    // A `uv run harness run` shows twice (uv and its python); keep one per folder and agent.
    out.runs.sort_by(|a, b| (a.1.clone(), a.2.clone()).cmp(&(b.1.clone(), b.2.clone())));
    out.runs.dedup_by(|a, b| a.1 == b.1 && a.2 == b.2);
    out
}

// Step 5: its probe reads only the machine's command lines, no record of its own, so its format check is the probe
// itself (`checked: probe`): there is no shape of a file to step aside on.

/// A run listed in Recent while it goes (its record is written when it ends).
fn run_row(r: &Run, now: i64) -> Found {
    let (pid, cwd, agent, scripted) = r;
    Found {
        id: format!("run:{pid}"),
        kind: KIND,
        source: "harness-cli",
        title: format!("{agent} · {} in progress", if *scripted { "a terminal run" } else { "a harness talk" }),
        cwd: PathBuf::from(cwd),
        updated: now,
        resumable: false,
        note: Some("running in the terminal; its record appears here when it ends".into()),
        open_elsewhere: true,
        elsewhere: Some("the terminal".into()),
        path: None,
        terminal: scripted.then_some("harness --turns"),
        ran_in: None,
    }
}

const WHY_NOT: &[(Slot, &str)] = &[
    (Slot::State, "nothing to sign in to: it uses this machine's model routes"),
    (Slot::History, "its chats run only here, so this app's own record is its history"),
    (Slot::Subagents, "this app's own record: it reports its sub-agents itself"),
];

agent_slots::built_for!(4);

/// The store's id of one of its chats, which this app sends from its own record (AH-H22, step 6; moved from the
/// Gateway's `server.rs`): `<agent>__chat-<session>`, the agent's own name without `harness/`.
fn store_id(agent: &str, session: &str) -> String {
    format!("{}__chat-{session}", agent.rsplit('/').next().unwrap_or(agent))
}

/// Its kind: the family key its chats are saved under (an open id, step 3); our harness's two agents share it.
pub const KIND: AgentKind = AgentKind::of("harness");

macro_rules! harness_agent {
    ($name:literal) => {
        AgentDef {
            id: concat!("harness/", $name),
            interface: BUILT_FOR,
            kind: KIND,
            label: $name,
            launch: Launch { argv: |p| argv($name, p), per_folder: Some(per_folder), source: || "our harness".into() },
            // Its program (`harness-acp/`, in the app's own folder), its sessions folder and the review folder (B15).
            start_folders: START_FOLDERS,
            modes,
            learns_options: false,
            reviews: true,
            quirks: Quirks { says: "its own note on what an always answer covers", shows_pages: false, pages: None, mcp_bounded_approval: false },
            steering: Offered::Yes("told to the running turn, at its next model request"),
            steer_route: agent_slots::SteerRoute::Extension,
            instruction_route: agent_slots::InstructionRoute::Standard,
            signs_in: None,
            media: Media { images: true, files: true, blobs: true, image_limit: None, says: "images and files" },
            sessions: Some(SessionsSlot {
                source: "harness-cli",
                label: "harness",
                scan,
                read_only: Some(read_only),
                read_only_text: Some(talk_events),
                bring_in: false,
                says: "terminal runs' talk records in the harness checkout's talks/, read-only",
                running_note: Some("running in {app}; its record appears here when it ends"),
            }),
            fork: Some(ForkSlot {
                then_load: false,
                says: "by a copy: harness-acp copies its saved record of the chat under a new id and opens it, so the fork remembers everything",
            }),
            rewind: Some(RewindSlot {
                point: RewindPoint::TurnsBefore,
                says: "rewinds by a copy: harness-acp copies its saved record of the chat cut before that message (the turns before it) and opens it",
            }),
            elsewhere: Some(ElsewhereSlot { probe, checked: probe, run_row: Some(run_row), says: "a harness run in a terminal, listed while it goes" }),
            rules: RulesSource::Host(
                "kept by this app, per folder; revoke here",
                RulesHere { source: "host", none: "none given to our harness here", some: "{n} given to our harness here", every_folder: false, shared: false, shared_title: "" },
            ),
            memory: MemoryRoute::Host { says: "this app sends each chat to this instance's store, labelled pioneer, as <agent>__chat-<session>", label: "pioneer" },
            look: Look {
                name: $name,
                short: "our harness",
                icon: "hexagon",
                colour: "agent-harness",
                hex: "#9ece6a",
                path: "M8 3.3 12.1 5.65v4.7L8 12.7 3.9 10.35v-4.7ZM8 7.3a.7.7 0 1 0 0 1.4.7.7 0 1 0 0-1.4Z",
            },
            why_not: WHY_NOT,
            own: None,
            saved_mode: None,
            // Already Pioneer's own: each instance's own state folder.
            folder: None,
            // Its talk records, in the checkout it runs from (AH-H17, step 6).
            records: agent_slots::Records::Checkout,
            // No file of its own: this app sends each chat from its own record, under the store id above (AH-H22).
            // Declared (`agents-declare-route-and-label`): sent from this app's record under `pioneer`, its own label (its ids,
            // `harness/<name>`, are not a label memory's client takes).
            memory_keys: agent_slots::MemoryKeys {
                store_id: Some(store_id),
                called: "harness chat",
                conversations: Some(agent_slots::memory::from_spools),
                capture: Some(agent_slots::Capture::Record { label: "pioneer", called: "harness chat" }),
                ..agent_slots::MemoryKeys::BASE
            },
            // Its talk records fold into the index for their Recent rows (`agent-file-index`).
            fold: Some(&FOLD),
            // Offered only in development, from the checkout the Gateway is given (`--dev`, `--harness-repo`).
            checkout: Some(agent_slots::Checkout {
                called: "native harness",
                settings: "harness.agents.",
                settings_say: "Our harness's agent {id}",
                unset: "harness.toml's",
                option: "--harness-repo",
                // The checkout this app's harness agents come from (also named in harness-acp's `pyproject.toml`), when
                // the build named one: our own builds do, the release archive's does not (it names no folder of this
                // machine).
                built_in: option_env!("PIONEER_HARNESS_REPO"),
                build_var: "PIONEER_HARNESS_REPO",
            }),
            // harness-acp's permission requests say what an "always" answer covers in `_meta.harness`.
            permission_meta: Some("harness"),
            footprint: agent_slots::RuntimeFootprint {
                home_rw: &[".cache/uv", ".local/share/uv"],
                home_ro: &[".codex"],
                env_override: None,
                shared_ro: &[".agents", ".config/dt"],
                ..agent_slots::RuntimeFootprint::EMPTY
            },
            // History and sub-agents: none (its words are in WHY_NOT).
            ..AgentDef::BASE
        }
    };
}

pub static BUILDER: AgentDef = harness_agent!("builder");
pub static AGENT1: AgentDef = harness_agent!("agent1");

#[cfg(test)]
mod tests {
    use super::*;

    /// The behaviour suite (`agent-slots`, step 2 of "Agent readers: the existing slots made general"), the same for
    /// every agent, on this crate's own samples (`samples/`, invented records laid out as it keeps them).
    #[test]
    fn behaves_as_the_interface_says_on_its_samples() {
        let s = agent_slots::behaviour::Samples::copy(&Path::new(env!("CARGO_MANIFEST_DIR")).join("samples"), &[&BUILDER, &AGENT1]);
        agent_slots::behaviour::run(&BUILDER, &s);
        agent_slots::behaviour::run(&AGENT1, &s);
    }

    /// Moved from the Gateway's `machine.rs` with the crate split (Claude's markers are tested in `agent-claude`).
    /// The Gateway's Recent row of a talk shows the note it is found with (`machine::row`, when nothing runs it).
    #[test]
    fn terminal_runs_by_their_own_markers() {
        let dir = std::env::temp_dir().join(format!("talks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let scripted = dir.join("a.md");
        std::fs::write(&scripted, "# builder — 2026-10-01T10:00\nmode: unsupervised (scripted turns)\n\n**you:** Scripted run: no one answers.\n\nBuild it.\n").unwrap();
        let person = dir.join("b.md");
        std::fs::write(&person, "# builder — 2026-10-01T10:00\nmode: supervised (a person on the other end)\n\n**you:** hello\n").unwrap();
        let old = dir.join("c.md");
        std::fs::write(&old, "# scratch — 2026-08-08T17:49\n\n**you:** hi there\n").unwrap();
        let t = |p: &Path| read_talk(p, 0, &dir).unwrap();
        assert_eq!(t(&scripted).terminal, Some("harness --turns"));
        assert_eq!(t(&scripted).title, "builder · Build it.");
        assert_eq!(t(&person).terminal, None);
        assert_eq!(t(&old).terminal, None);
        assert!(t(&person).note.unwrap().starts_with("a harness talk"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn argv_uses_sealed_venv_python_directly_when_present_and_falls_back_to_uv() {
        let missing = Path::new("/nonexistent/sealed/harness-acp");
        assert_eq!(
            argv("builder", missing),
            vec!["uv", "run", "--project", "/nonexistent/sealed/harness-acp", "harness-acp", "builder"]
        );

        let dir = std::env::temp_dir().join(format!("harness-acp-argv-{}", std::process::id()));
        let py = dir.join(".venv").join("bin").join("python");
        std::fs::create_dir_all(py.parent().unwrap()).unwrap();
        std::fs::write(&py, "#!/bin/sh\n").unwrap();
        assert_eq!(
            argv("builder", &dir),
            vec![py.display().to_string(), "-m".into(), "harness_acp".into(), "builder".into()]
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
