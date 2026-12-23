//! The agents' own records, mirrored into the transcript of record (turn 41), read only.
//!
//! A chat of an agent with a history slot (Claude Code's session file, Codex's rollout) that
//! has not run here (brought in with "Add to this project", or listed from the agent's own list)
//! has no transcript of record yet. Its history is read from the agent's own file, so it can be
//! read without starting the agent; which file, and how each line reads, is the agent's entry's
//! (`agent/`). This module holds what every such file shares.
//!
//! The files are append-only JSON lines. Each chat keeps its place in its file (a byte offset, in
//! `state/mirrors.json`); a read takes only the complete lines after it, turns them into the
//! updates the thread draws, and appends them to the transcript. Nothing in the agents' homes is
//! ever written, and no agent is started.
//!
//! While the chat runs here the agent writes its own file too; those lines are already in the
//! transcript (the host recorded them as they streamed), so when the chat shuts down its place moves
//! to the file's end. A host that stopped while the chat ran here does the same at its next start.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use wire::AgentKind;

/// One chat's place in its agent's file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub path: PathBuf,
    /// Bytes of the file already in the transcript.
    pub offset: u64,
    /// The chat is running here: the agent's own lines are already being recorded.
    #[serde(default)]
    pub here: bool,
    /// The person spoke since the last turn end (Claude's file has no turn-end line).
    #[serde(default)]
    pub open_turn: bool,
}

/// Every chat's place, kept in one file.
pub struct Mirrors {
    file: PathBuf,
    places: HashMap<String, Place>,
}

impl Mirrors {
    /// Read the places. A chat that was running here when the host stopped skips to its file's end.
    pub fn load(file: PathBuf) -> Self {
        let mut places: HashMap<String, Place> = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let mut changed = false;
        for p in places.values_mut() {
            if p.here {
                p.offset = file_len(&p.path);
                p.here = false;
                p.open_turn = false;
                changed = true;
            }
        }
        let m = Self { file, places };
        if changed {
            m.save();
        }
        m
    }

    fn save(&self) {
        if let Some(dir) = self.file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&self.file, serde_json::to_string_pretty(&self.places).unwrap_or_default());
    }

    pub fn get(&self, session: &str) -> Option<Place> {
        self.places.get(session).cloned()
    }

    pub fn set(&mut self, session: &str, place: Place) {
        if self.places.get(session) != Some(&place) {
            self.places.insert(session.to_owned(), place);
            self.save();
        }
    }

    /// The chat runs here from now (`true`), or stopped (`false`: its place moves to the file's end).
    pub fn running_here(&mut self, session: &str, here: bool) {
        if let Some(mut p) = self.get(session) {
            p.here = here;
            if !here {
                p.offset = file_len(&p.path);
                p.open_turn = false;
            }
            self.set(session, p);
        }
    }

    /// Chats whose place is known (the ones that can be followed).
    pub fn sessions(&self) -> Vec<String> {
        self.places.keys().cloned().collect()
    }
}

pub fn file_len(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

/// How many sub-agents' places [`SubPlaces`] keeps; past it the one used longest ago goes.
const SUB_PLACES: usize = 32;

/// A finished sub-agent's place in its own record, and the events read up to it, by (agent, file, where its events
/// start), kept in memory while the host runs (C5,: like a chat's place in `state/mirrors.json`). A second open
/// reads only what was appended; a file that shrank or was replaced (another dev/ino) is read again from its start.
#[derive(Default)]
pub struct SubPlaces(std::sync::Mutex<SubPlacesIn>);

#[derive(Default)]
struct SubPlacesIn {
    places: HashMap<(AgentKind, PathBuf, u64), SubPlace>,
    tick: u64,
}

struct SubPlace {
    at: agent_slots::history::HistoryAt,
    ident: (u64, u64),
    events: Vec<Ev>,
    used: u64,
}

fn ident_of(p: &Path) -> Option<((u64, u64), u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(p).ok()?;
    Some(((m.dev(), m.ino()), m.len()))
}

impl SubPlaces {
    /// The events from `start`, going on from the kept place; `read` reads from a place and says where it stopped.
    pub fn read(&self, kind: AgentKind, start: agent_slots::history::HistoryAt, read: impl FnOnce(&agent_slots::history::HistoryAt) -> (Vec<Ev>, agent_slots::history::HistoryAt)) -> Vec<Ev> {
        let key = (kind, start.source.clone(), start.offset);
        let now = ident_of(&start.source);
        let kept = {
            let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
            m.places.remove(&key).filter(|k| now.is_some_and(|(ident, len)| ident == k.ident && len >= k.at.offset))
        };
        let (at, mut events) = match kept {
            Some(k) => (k.at, k.events),
            None => (start, Vec::new()),
        };
        let (more, at) = read(&at);
        events.extend(more);
        if let Some((ident, _)) = now {
            let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
            m.tick += 1;
            let used = m.tick;
            if m.places.len() >= SUB_PLACES {
                if let Some(old) = m.places.iter().min_by_key(|(_, p)| p.used).map(|(k, _)| k.clone()) {
                    m.places.remove(&old);
                }
            }
            m.places.insert(key, SubPlace { at, ident, events: events.clone(), used });
        }
        events
    }
}

/// The byte offset of the first line stamped after `after_ms` (the file's end if none is): the shared reader's.
pub use agent_slots::history::offset_after;

// What a line reads as, and the small readers the agents' line readers share, live in `agent-slots` (the crate split).
pub use agent_slots::mirror::Ev;

/// The complete lines after `offset`, as events; the new offset (after the last complete line),
/// followed through the agent's guarded history stream: a record in a shape it does not know leaves
/// the place before it.
pub fn read_new(g: &crate::agent::SlotGuard, kind: AgentKind, place: &mut Place) -> Vec<Ev> {
    let Some(d) = crate::agent::of_kind(kind) else { return vec![] };
    let Some(follow) = d.history.as_ref().map(|h| h.follow) else { return vec![] };
    let at = agent_slots::history::HistoryAt { source: place.path.clone(), offset: place.offset, open_turn: place.open_turn, child: false };
    let got = g.follow(d, crate::agent::Slot::History, move || follow(at));
    if let Some(at) = got.at() {
        place.path = at.source.clone();
        place.offset = at.offset;
        place.open_turn = at.open_turn;
    }
    got.events()
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol_schema::v1::SessionUpdate;

    fn place(dir: &Path, name: &str, lines: &[&str]) -> Place {
        let p = dir.join(name);
        std::fs::write(&p, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        Place { path: p, offset: 0, here: false, open_turn: false }
    }

    fn kinds(ev: &[Ev]) -> Vec<&'static str> {
        ev.iter()
            .map(|e| match e {
                Ev::Update(SessionUpdate::UserMessageChunk(_), _) => "you",
                Ev::Update(SessionUpdate::AgentMessageChunk(_), _) => "agent",
                Ev::Update(SessionUpdate::AgentThoughtChunk(_), _) => "thought",
                Ev::Update(SessionUpdate::ToolCall(_), _) => "tool",
                Ev::TurnEnd(_) => "end",
                _ => "other",
            })
            .collect()
    }

    #[test]
    fn a_claude_file_reads_as_the_thread_and_grows_line_by_line() {
        let dir = std::env::temp_dir().join(format!("mirror-claude-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut p = place(&dir, "s.jsonl", &[
            r#"{"type":"user","timestamp":"2026-10-14T10:00:00.250Z","message":{"content":"hello"}}"#,
            r#"{"type":"user","isMeta":true,"message":{"content":"meta"}}"#,
            r#"{"type":"user","message":{"content":"<command-name>/clear</command-name>"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"hm"},{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"a"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1"}]}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"sub"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"done"}]}}"#,
        ]);
        let ev = read_new(&crate::agent::SlotGuard::default(), AgentKind::of("claude"), &mut p);
        assert_eq!(kinds(&ev), vec!["you", "thought", "tool", "agent"]);
        assert!(matches!(&ev[0], Ev::Update(_, Some(t)) if (*t - 1_791_972_000_250.0).abs() < 1.0));
        // A half-written line waits; the next prompt ends the turn before it.
        let mut f = std::fs::OpenOptions::new().append(true).open(&p.path).unwrap();
        use std::io::Write;
        f.write_all(br#"{"type":"user","message":{"content":"again"}}"#).unwrap();
        assert!(read_new(&crate::agent::SlotGuard::default(), AgentKind::of("claude"), &mut p).is_empty());
        f.write_all(b"\n").unwrap();
        assert_eq!(kinds(&read_new(&crate::agent::SlotGuard::default(), AgentKind::of("claude"), &mut p)), vec!["end", "you"]);
        assert!(read_new(&crate::agent::SlotGuard::default(), AgentKind::of("claude"), &mut p).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Answer-shaped history stream reads and resumes where it stopped; a line in a shape its reader doesn't know
    /// stops it before that line, reading nothing of it, and marks Claude's history line in Settings › Agents with
    /// what paused; once the file is right again it reads on and the mark clears.
    #[test]
    fn answer_shaped_history_reads_the_same_and_steps_aside_on_a_changed_format() {
        let dir = std::env::temp_dir().join(format!("mirror-general-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let lines = [
            r#"{"type":"user","timestamp":"2026-10-14T10:00:00.250Z","message":{"content":"hello"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"hm"},{"type":"text","text":"done"}]}}"#,
        ];
        let general = crate::agent::SlotGuard::new();
        let claude = crate::agent::of_kind(AgentKind::of("claude")).unwrap();
        let mut new = place(&dir, "new.jsonl", &lines);
        let ev = read_new(&general, AgentKind::of("claude"), &mut new);
        assert_eq!(kinds(&ev), vec!["you", "thought", "agent"]);
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(&new.path).unwrap();
        f.write_all(b"{\"message\":\"a line in a shape it doesn't know\"}\n").unwrap();
        let before = new.offset;
        assert!(read_new(&general, AgentKind::of("claude"), &mut new).is_empty());
        assert_eq!(new.offset, before, "the place moved past a line it doesn't know");
        let why = general.fault(claude, crate::agent::Slot::History).expect("its history line is marked");
        assert!(why.contains("paused") && why.contains("a line with no type"), "{why}");
        // Brought right again (the line replaced by one it knows): it reads on, and the mark clears.
        std::fs::write(&new.path, lines.iter().map(|l| format!("{l}\n")).collect::<String>() + r#"{"type":"user","message":{"content":"again"}}"# + "\n").unwrap();
        assert_eq!(kinds(&read_new(&general, AgentKind::of("claude"), &mut new)), vec!["end", "you"]);
        assert!(general.fault(claude, crate::agent::Slot::History).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_codex_rollout_reads_as_the_thread() {
        let dir = std::env::temp_dir().join(format!("mirror-codex-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut p = place(&dir, "r.jsonl", &[
            r#"{"timestamp":"2026-10-14T10:00:00Z","type":"session_meta","payload":{"id":"x"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"rules"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>x</environment_context>"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"fix it"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"reasoning","summary":[{"type":"summary_text","text":"looking"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{}","call_id":"c1"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"fixed"}]}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#,
        ]);
        assert_eq!(kinds(&read_new(&crate::agent::SlotGuard::default(), AgentKind::of("codex"), &mut p)), vec!["you", "thought", "tool", "agent", "end"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_host_that_stopped_while_a_chat_ran_here_skips_what_it_recorded() {
        let dir = std::env::temp_dir().join(format!("mirror-places-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = place(&dir, "s.jsonl", &[r#"{"type":"user","message":{"content":"hi"}}"#]);
        let file = dir.join("mirrors.json");
        let mut m = Mirrors::load(file.clone());
        m.set("s", Place { offset: 0, here: true, ..p.clone() });
        let m = Mirrors::load(file);
        assert_eq!(m.get("s").map(|x| (x.offset, x.here)), Some((file_len(&p.path), false)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_chat_that_ran_here_follows_from_after_its_last_recorded_event() {
        let dir = std::env::temp_dir().join(format!("mirror-after-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut p = place(&dir, "s.jsonl", &[
            r#"{"type":"user","timestamp":"2026-10-14T10:00:00Z","message":{"content":"said here"}}"#,
            r#"{"type":"user","timestamp":"2026-10-14T11:00:00Z","message":{"content":"said in Zed"}}"#,
        ]);
        let ten_thirty = 1_791_973_800_000.0;
        p.offset = offset_after(&p.path, ten_thirty);
        let ev = read_new(&crate::agent::SlotGuard::default(), AgentKind::of("claude"), &mut p);
        assert!(matches!(&ev[..], [Ev::Update(SessionUpdate::UserMessageChunk(c), _)] if format!("{c:?}").contains("said in Zed")));
        assert_eq!(offset_after(&p.path, ten_thirty + 7_200_000.0), file_len(&p.path));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An invented Claude parent and its sub-agent, laid out as Claude keeps them, in a
    /// throwaway Claude home, read through Claude's entry. The sub-agent's every line is a side conversation; its
    /// meta file names the parent's tool call. Read by agent id and by tool call, it is the same record. (Claude's
    /// own readers of these files are tested in `agent-claude`, on the same files.)
    #[test]
    fn a_claude_subagent_is_read_by_agent_id_or_tool_call_with_its_side_lines() {
        let home = std::env::temp_dir().join(format!("mirror-claude-home-{}", std::process::id()));
        let proj = home.join("projects/-tmp-try");
        let parent = "11111111-2222-3333-4444-555555555555";
        let subs = proj.join(parent).join("subagents");
        std::fs::create_dir_all(&subs).unwrap();
        // The parent: its tool call starting the sub-agent; its own side lines are not its thread.
        std::fs::write(proj.join(format!("{parent}.jsonl")), [
            r#"{"type":"user","message":{"content":"look around"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_01Invented","name":"Agent","input":{"description":"Find greet","prompt":"Find which file defines greet.\nSay what it returns.","subagent_type":"Explore"}}]}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"side"}]}}"#,
            "",
        ].join("\n")).unwrap();
        std::fs::write(subs.join("agent-a0invented01.jsonl"), [
            r#"{"type":"user","isSidechain":true,"agentId":"a0invented01","message":{"content":"Find which file defines greet."}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"tool_use","id":"toolu_r1","name":"Read","input":{"file_path":"greet.py"}}]}}"#,
            r#"{"type":"user","isSidechain":true,"message":{"content":[{"type":"tool_result","tool_use_id":"toolu_r1"}]}}"#,
            r#"{"type":"attachment","isSidechain":true}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"greet.py defines greet; it returns hello."}]}}"#,
            "",
        ].join("\n")).unwrap();
        std::fs::write(subs.join("agent-a0invented01.meta.json"), r#"{"agentType":"Explore","description":"Find greet","toolUseId":"toolu_01Invented"}"#).unwrap();
        // Another project with a file of the same agent id is never looked in.
        std::fs::create_dir_all(home.join("projects/-elsewhere/other/subagents")).unwrap();
        let h = crate::agent::home().with_dir("CLAUDE_CONFIG_DIR", &home);
        use crate::agent::{subagent_about, subagent_file, subagent_key};
        let g = crate::agent::SlotGuard::default();
        let claude_subagent = |p: &str, c: &str| subagent_file(&g, AgentKind::of("claude"), &h, p, c);
        let claude_subagent_key = |p: &str, c: &str| subagent_key(&g, AgentKind::of("claude"), &h, p, c);

        let by_agent = claude_subagent(parent, "a0invented01").expect("by agent id");
        let by_tool = claude_subagent(parent, &format!("{parent}:replay-subagent:toolu_01Invented")).expect("by tool call");
        assert_eq!(by_agent, by_tool);
        assert_eq!(claude_subagent_key(parent, "a0invented01").as_deref(), Some("toolu_01Invented"));
        assert_eq!(claude_subagent_key(parent, "a0invented01"), claude_subagent_key(parent, &format!("{parent}:replay-subagent:toolu_01Invented")));
        // The steps and the result, with the side lines kept.
        let ev = crate::agent::subagent_events(&g, AgentKind::of("claude"), &h, parent, "a0invented01");
        assert_eq!(kinds(&ev), vec!["you", "tool", "agent"]);
        // As a main conversation the same file reads as nothing (why it was empty before).
        assert!(read_new(&crate::agent::SlotGuard::default(), AgentKind::of("claude"), &mut Place { path: by_agent.clone(), offset: 0, here: false, open_turn: false }).is_empty());
        // Title and task from the parent's entry, either way it is named.
        let about = subagent_about(&g, AgentKind::of("claude"), &h, parent, "a0invented01").unwrap();
        assert_eq!(about.title.as_deref(), Some("Find greet"));
        assert_eq!(about.task.as_deref(), Some("Find which file defines greet.\nSay what it returns."));
        assert_eq!(subagent_about(&g, AgentKind::of("claude"), &h, parent, &format!("{parent}:replay-subagent:toolu_01Invented")), Some(about));
        // Names that are not plain, or of another parent, find nothing.
        assert_eq!(claude_subagent(parent, "../../x"), None);
        assert_eq!(claude_subagent(parent, &format!("{parent}:replay-subagent:toolu_../x")), None);
        assert_eq!(claude_subagent("other", "a0invented01"), None);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// C5: a sub-agent opened again goes on from its kept place: only what was appended is read, the events are the
    /// same as a whole read, and a file that shrank or was replaced is read again from its start.
    #[test]
    fn a_sub_agent_opened_again_reads_only_what_was_appended() {
        let dir = std::env::temp_dir().join(format!("pc-subplaces-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (you, agent) = (
            r#"{"type":"user","isSidechain":true,"message":{"content":"Find greet."}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"greet.py."}]}}"#,
        );
        let p = place(&dir, "agent-a1.jsonl", &[you, agent]).path;
        let (g, kind, subs) = (crate::agent::SlotGuard::default(), AgentKind::of("claude"), SubPlaces::default());
        let d = crate::agent::of_kind(kind).unwrap();
        let follow = d.subagents.as_ref().unwrap().follow;
        let read_whole = || {
            let at = agent_slots::history::HistoryAt { source: p.clone(), offset: 0, open_turn: false, child: true };
            g.follow(d, crate::agent::Slot::Subagents, move || follow(at)).events()
        };
        // Where each read started.
        let from = |subs: &SubPlaces| {
            let mut started = None;
            let ev = subs.read(kind, agent_slots::history::HistoryAt { source: p.clone(), offset: 0, open_turn: false, child: true }, |at| {
                started = Some(at.offset);
                let (from, back) = (at.clone(), at.clone());
                let got = g.follow(d, crate::agent::Slot::Subagents, move || follow(from));
                let next = got.at().cloned();
                (got.events(), next.unwrap_or(back))
            });
            (ev, started.unwrap())
        };
        let len = file_len(&p);
        let (first, at) = from(&subs);
        assert_eq!((kinds(&first), at), (vec!["you", "agent"], 0));
        // Opened again: nothing new read, the same events.
        let (again, at) = from(&subs);
        assert_eq!((again.clone(), at), (first.clone(), len));
        // Appended: read from where it stopped; the same as a whole read.
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        use std::io::Write;
        writeln!(f, "{you}").unwrap();
        drop(f);
        let (more, at) = from(&subs);
        assert_eq!(at, len);
        assert_eq!(more, read_whole());
        assert_eq!(kinds(&more), vec!["you", "agent", "end", "you"]);
        // Shrunk: from the start.
        std::fs::write(&p, format!("{agent}\n")).unwrap();
        let (short, at) = from(&subs);
        assert_eq!((kinds(&short), at), (vec!["agent"], 0));
        // Replaced by another file at the same path (another inode), longer: from the start.
        let other = dir.join("other.jsonl");
        std::fs::write(&other, format!("{you}\n{agent}\n{you}\n")).unwrap();
        std::fs::rename(&other, &p).unwrap();
        let (replaced, at) = from(&subs);
        assert_eq!((kinds(&replaced), at), (vec!["you", "agent", "end", "you"], 0));
        assert_eq!(replaced, read_whole());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
