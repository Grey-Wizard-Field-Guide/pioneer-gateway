//! ACP first (step 8, `agent-acp-first`, rule 8): an outside agent's past conversations as it answers them itself over
//! ACP (`session/list`), for Recent, where it offers them (`agentCapabilities.sessionCapabilities.list`). Used only
//! with that flag on; the one place the flag chooses ACP's answer or the agent's file reader is
//! [`SlotGuard::first`](super::SlotGuard::first).
//!
//! **Process cost, plainly.** Each ask starts the agent's own program, as a chat starts it (for Claude Code and Codex
//! their adapter through `npx`, which starts Claude Code's or Codex's own program; Antigravity's `agy acp`, whose
//! start refreshes its login), sends `initialize` and `session/list` (each page of it), and stops the agent's whole
//! process group as soon as it has answered, at most [`LIMIT`]. No session is opened, no prompt is sent, no model is
//! called. Outside agents only, all at once: at the Gateway's start, then at most once every [`EVERY`] per agent, and
//! only while Recent is read. Measured on a copy: `session/list` writes nothing into any chat's record (Claude
//! Code's project files, Codex's rollouts and thread index unchanged); Codex writes its own state files into its
//! folder on any start, as for a chat.
//!
//! **What ACP does not give, so the file reader still gives it** (the plan's order: ACP where the agent reports it,
//! else its own reader): which rows are terminal runs (never shown), the record a chat's history is read from, and
//! a row's note; running elsewhere stays its probe. A row ACP lists that the file reader also has takes those from
//! it by id; ACP's id, folder, title and time win. A row only the file reader has is not listed (ACP wins).
//!
//! **History is not read with `session/load` here.** Both adapters write into the chat's own record when it is
//! loaded (measured on a copy: claude-agent-acp 0.106.0 appends a `tools-used` line to the session file;
//! codex-acp 2.6.0 appends a `thread_settings_applied` line to the rollout and moves the thread's time to now), so a
//! load is not a read. [`replay`] exists for the shadow diff only (`tests/acp_shadow.rs`, on a copy); the Gateway
//! never calls it.

use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::agent::{AgentDef, Found};

/// How long one ask may take in all, start to answer: Past conversations' own limit.
pub const LIMIT: Duration = agent_slots::Slot::Sessions.limit();

/// How often one agent may be asked again, while Recent is read (its answer is kept between asks).
pub const EVERY: Duration = Duration::from_secs(60);

/// One conversation as the agent lists it (ACP's `SessionInfo`).
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub id: String,
    pub cwd: PathBuf,
    pub title: Option<String>,
    /// Seconds since the epoch (`updatedAt`); `None`: it gave none.
    pub updated: Option<i64>,
}

/// What an agent answered: every conversation it lists, and whether it loads one (`loadSession`: it can be brought in
/// and continued here).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Listed {
    pub rows: Vec<Row>,
    pub loads: bool,
}

/// An agent started for one ask: its process group, stopped when this is dropped.
struct Asking {
    child: Child,
    stdin: ChildStdin,
    rx: mpsc::Receiver<Value>,
    deadline: Instant,
    next: u64,
    /// The `session/update` notifications seen so far.
    updates: Vec<Value>,
}

impl Asking {
    fn start(argv: &[String], env: &[(String, String)], dir: &Path) -> Result<Self, String> {
        let (program, args) = argv.split_first().ok_or("no command")?;
        let _ = std::fs::create_dir_all(dir);
        use std::os::unix::process::CommandExt;
        let (nice_prog, nice_args) = super::wrap_with_nice(program, args.to_vec(), super::AGENT_CHILD_NICE_INCREMENT);
        // In a group of its own, so the whole agent (an adapter run by npx starts more than one process) is stopped.
        let mut cmd = Command::new(&nice_prog);
        cmd.process_group(0)
            .args(&nice_args)
            .envs(env.iter().cloned())
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        crate::sandbox::strip_secret_env_std(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("its start failed: {e}"))?;
        let (stdin, stdout) = (child.stdin.take().ok_or("no stdin")?, child.stdout.take().ok_or("no stdout")?);
        let (tx, rx) = mpsc::channel::<Value>();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    if tx.send(v).is_err() {
                        break;
                    }
                }
            }
        });
        Ok(Self { child, stdin, rx, deadline: Instant::now() + LIMIT, next: 1, updates: Vec::new() })
    }

    fn send(&mut self, v: Value) -> Result<(), String> {
        writeln!(self.stdin, "{v}").and_then(|_| self.stdin.flush()).map_err(|e| format!("it stopped: {e}"))
    }

    /// One request and its answer: its result, or its error in words. A request from the agent meanwhile is
    /// refused (nothing is offered to it); its `session/update`s are kept.
    fn ask(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next;
        self.next += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        loop {
            let left = self.deadline.checked_duration_since(Instant::now()).ok_or_else(|| format!("no answer to {method} in {} s", LIMIT.as_secs()))?;
            let v = self.rx.recv_timeout(left).map_err(|_| format!("no answer to {method} in {} s", LIMIT.as_secs()))?;
            match (v.get("method").and_then(Value::as_str), v.get("id")) {
                (Some("session/update"), None) => self.updates.push(v["params"].clone()),
                (Some(_), Some(rid)) => {
                    let rid = rid.clone();
                    self.send(json!({"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": "not offered while listing"}}))?;
                }
                (None, Some(rid)) if rid.as_u64() == Some(id) => {
                    return match v.get("error") {
                        Some(e) => Err(format!("{method}: {} ({})", e["message"].as_str().unwrap_or("an error"), e["code"])),
                        None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                    };
                }
                _ => {}
            }
        }
    }

    fn initialize(&mut self) -> Result<Value, String> {
        let init = self.ask("initialize", json!({
            "protocolVersion": 1, "clientCapabilities": {}, "clientInfo": {"name": "agent-chat-host", "version": env!("CARGO_PKG_VERSION")}}))?;
        Ok(init.get("agentCapabilities").cloned().unwrap_or(Value::Null))
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        let _ = super::kill_process_group(self.child.id());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Ask the agent started as `argv` with `env` (in `dir`, the Gateway's own scratch folder) for its past
/// conversations: every page of its `session/list`, with no folder given (all of them). `Ok(None)`: it doesn't offer
/// `session/list`. Blocking, at most [`LIMIT`]; the agent is stopped before this returns.
pub fn list(argv: &[String], env: &[(String, String)], dir: &Path) -> Result<Option<Listed>, String> {
    let mut a = Asking::start(argv, env, dir)?;
    let caps = a.initialize()?;
    if caps.pointer("/sessionCapabilities/list").is_none_or(Value::is_null) {
        return Ok(None);
    }
    let loads = caps.get("loadSession").and_then(Value::as_bool).unwrap_or(false);
    let mut rows = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let params = match &cursor {
            Some(c) => json!({"cursor": c}),
            None => json!({}),
        };
        let r = a.ask("session/list", params)?;
        rows.extend(r["sessions"].as_array().into_iter().flatten().filter_map(row));
        match r.get("nextCursor").and_then(Value::as_str) {
            // A cursor it gave before would never end.
            Some(c) if cursor.as_deref() != Some(c) => cursor = Some(c.to_owned()),
            _ => break,
        }
    }
    Ok(Some(Listed { rows, loads }))
}

/// One `SessionInfo` (`None`: no id or no folder, which ACP requires).
fn row(s: &Value) -> Option<Row> {
    let id = s.get("sessionId")?.as_str()?.to_owned();
    let cwd = PathBuf::from(s.get("cwd")?.as_str()?);
    let title = s.get("title").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned);
    let updated = s.get("updatedAt").and_then(Value::as_str).and_then(secs_of);
    Some(Row { id, cwd, title, updated })
}

/// Seconds since the epoch of ACP's `updatedAt` (`2026-12-04T11:09:55.000Z`), by the readers' own parser
/// (`None`: not a time).
pub fn secs_of(t: &str) -> Option<i64> {
    Some(agent_slots::machine::parse_secs(t)).filter(|s| *s > 0)
}

/// Recent's rows for `def` from what it listed over ACP (step 8): ACP's id, folder, title and time; from its file
/// reader's row with the same id (`files`), what ACP doesn't give (whether it is a terminal run, the record its
/// history is read from, its note, its source key); a conversation only the file reader has is not listed. One whose
/// folder is gone can't be started here, as the file readers say.
pub fn rows(def: &AgentDef, listed: &Listed, files: Vec<Found>) -> Vec<Found> {
    let source = def.sessions.as_ref().map(|s| s.source).unwrap_or(def.id);
    let label = def.sessions.as_ref().map(|s| s.label).unwrap_or(def.look.name);
    listed
        .rows
        .iter()
        .map(|r| {
            let file = files.iter().find(|f| f.id == r.id);
            let gone = !r.cwd.is_dir();
            Found {
                id: r.id.clone(),
                kind: def.kind,
                source: file.map(|f| f.source).unwrap_or(source),
                title: agent_slots::machine::one_line(r.title.as_deref().or(file.map(|f| f.title.as_str())).unwrap_or(&format!("{label} session"))),
                cwd: r.cwd.clone(),
                updated: r.updated.or(file.map(|f| f.updated)).unwrap_or(0),
                resumable: listed.loads && !gone,
                note: match (file.and_then(|f| f.note.clone()), gone) {
                    (Some(n), _) => Some(n),
                    (None, true) => Some("its folder is gone, so it can't be started here".to_owned()),
                    (None, false) if !listed.loads => Some(format!("{} can't open a past conversation here", def.look.name)),
                    _ => None,
                },
                open_elsewhere: false,
                elsewhere: None,
                path: file.and_then(|f| f.path.clone()),
                terminal: file.and_then(|f| f.terminal),
                ran_in: None,
            }
        })
        .collect()
}

/// A conversation's history as the agent replays it on `session/load` (its `session/update`s, in order). **For the
/// shadow diff only, on a copy** (`tests/acp_shadow.rs`): a load writes into the chat's own record (see the top of
/// this file), so the Gateway never calls it. Blocking, at most [`LIMIT`]; the agent is stopped before this returns.
pub fn replay(argv: &[String], env: &[(String, String)], dir: &Path, id: &str, cwd: &Path) -> Result<Vec<Value>, String> {
    let mut a = Asking::start(argv, env, dir)?;
    let caps = a.initialize()?;
    if !caps.get("loadSession").and_then(Value::as_bool).unwrap_or(false) {
        return Err("it doesn't offer session/load".into());
    }
    a.ask("session/load", json!({"sessionId": id, "cwd": cwd.display().to_string(), "mcpServers": []}))?;
    // Updates sent straight after the answer (as claude-agent-acp's current states) are not history; what came
    // before it is the replay.
    Ok(std::mem::take(&mut a.updates).into_iter().filter(|u| u["sessionId"].as_str() == Some(id)).map(|u| u["update"].clone()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_as_acp_sends_them() {
        assert_eq!(secs_of("2026-12-04T11:09:55.000Z"), Some(1796382595));
        assert_eq!(secs_of("2000-02-29T00:00:00Z"), Some(951782400));
        assert_eq!(secs_of("yesterday"), None);
    }

    fn found(id: &str, terminal: Option<&'static str>) -> Found {
        Found {
            id: id.into(),
            kind: agent_slots::types::AgentKind::of("claude"),
            source: "claude-code",
            title: format!("file title {id}"),
            cwd: PathBuf::from("/"),
            updated: 5,
            resumable: true,
            note: None,
            open_elsewhere: false,
            elsewhere: None,
            path: Some(PathBuf::from(format!("/r/{id}.jsonl"))),
            terminal,
            ran_in: None,
        }
    }

    /// ACP's rows win; what it doesn't give comes from the file reader's row with the same id; a row only the file
    /// reader has is left out; an agent with no reader (Antigravity) lists under its own id.
    #[test]
    fn acp_rows_take_from_the_file_reader_only_what_acp_lacks() {
        let tmp = std::env::temp_dir();
        let listed = Listed {
            rows: vec![
                Row { id: "a".into(), cwd: tmp.clone(), title: Some("ACP title".into()), updated: Some(100) },
                Row { id: "t".into(), cwd: tmp.clone(), title: None, updated: None },
                Row { id: "n".into(), cwd: PathBuf::from("/no/such/folder"), title: None, updated: Some(7) },
            ],
            loads: true,
        };
        let def = crate::agent::by_id("claude").unwrap();
        let out = rows(def, &listed, vec![found("a", None), found("t", Some("claude -p")), found("only-file", None)]);
        let ids: Vec<&str> = out.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["a", "t", "n"], "ACP's list, in its order; the file-only row left out");
        assert_eq!((out[0].title.as_str(), out[0].updated, out[0].source, out[0].path.as_deref()), ("ACP title", 100, "claude-code", Some(Path::new("/r/a.jsonl"))));
        assert_eq!((out[1].title.as_str(), out[1].updated, out[1].terminal), ("file title t", 5, Some("claude -p")), "a terminal run stays one");
        assert!(!out[2].resumable && out[2].note.as_deref() == Some("its folder is gone, so it can't be started here") && out[2].title == "Claude Code session");
        let ag = crate::agent::by_id("antigravity").unwrap();
        let out = rows(ag, &Listed { rows: vec![Row { id: "g".into(), cwd: tmp, title: Some("made in its own app".into()), updated: Some(9) }], loads: true }, vec![]);
        assert_eq!((out[0].source, out[0].kind.key(), out[0].resumable, out[0].path.is_none()), ("antigravity", "antigravity", true, true));
    }

    /// The stand-in as Antigravity (its probe's `initialize`, capabilities twice over), listing three
    /// conversations two to a page: every page is read and its `SessionInfo`s become rows; without `session/list`
    /// advertised, `None` (its file reader answers).
    #[test]
    fn every_page_of_session_list_is_read_from_the_stand_in() {
        let standin = Path::new(env!("CARGO_MANIFEST_DIR")).join("../checks/standin_agent.py");
        if !standin.is_file() {
            // Public exports omit the repo-internal `checks/` directory; skip cleanly there.
            return;
        }
        let dir = std::env::temp_dir().join(format!("acp-list-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let rows = json!([
            {"sessionId": "g1", "cwd": "/tmp", "title": "first", "updatedAt": "2026-12-04T11:00:00Z"},
            {"sessionId": "g2", "cwd": "/tmp", "title": null, "updatedAt": "2026-12-03T11:00:00Z"},
            {"sessionId": "g3", "cwd": "/tmp", "title": "third"},
        ]);
        std::fs::write(dir.join("antigravity.sessions"), rows.to_string()).unwrap();
        std::fs::write(dir.join("antigravity.pagesize"), "2").unwrap();
        let argv: Vec<String> = ["python3", standin.to_str().unwrap(), "--for", "antigravity", "--", "agy", "acp"].iter().map(|s| s.to_string()).collect();
        let env = vec![("STANDIN_LOG".to_owned(), dir.display().to_string())];
        let l = list(&argv, &env, &dir).unwrap().expect("it lists");
        assert!(l.loads);
        assert_eq!(l.rows.iter().map(|r| (r.id.as_str(), r.title.as_deref(), r.updated)).collect::<Vec<_>>(),
            [("g1", Some("first"), Some(1796382000)), ("g2", None, Some(1796295600)), ("g3", Some("third"), None)]);
        let asked: Vec<Value> = std::fs::read_to_string(dir.join("antigravity.jsonl")).unwrap().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        let kinds: Vec<&str> = asked.iter().filter_map(|r| r["kind"].as_str()).filter(|k| !["argv", "env", "folders"].contains(k)).collect();
        assert_eq!(kinds, ["initialize", "session/list", "session/list"], "two pages, no session opened, no prompt");
        std::fs::write(dir.join("antigravity.nolist"), "").unwrap();
        std::fs::remove_file(dir.join("antigravity.sessions")).unwrap();
        assert_eq!(list(&argv, &env, &dir).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The seam (`SlotGuard::first`): the file reader until the agent has listed, then ACP's rows;
    /// a failed ask keeps what it listed before; an agent that doesn't list stays on its file
    /// reader. Through Recent's own call (`machine::recent_of`) on an empty home: Antigravity, with no reader, lists
    /// only once it has answered.
    #[test]
    fn the_seam_chooses_acp_once_an_answer_arrives() {
        let ag = crate::agent::by_id("antigravity").unwrap();
        let empty = std::env::temp_dir().join(format!("acp-seam-test-{}", std::process::id()));
        std::fs::create_dir_all(&empty).unwrap();
        let home = agent_slots::Home::with_vars(&crate::agent::AGENTS, |k| (k == "HOME").then(|| empty.clone()));
        let one = Listed { rows: vec![Row { id: "g".into(), cwd: empty.clone(), title: Some("own app".into()), updated: Some(1) }], loads: true };
        let recent = |g: &crate::agent::SlotGuard| {
            let mut caches = std::collections::HashMap::new();
            crate::machine::recent_of(g, ag, &mut caches, &home, &empty).into_iter().map(|f| f.id).collect::<Vec<_>>()
        };
        let on = crate::agent::SlotGuard::new();
        assert!(recent(&on).is_empty() && !crate::agent::brings_in(&on, ag), "before it answers: its file reader (none)");
        assert!(on.list_due(ag, true) && !on.list_due(ag, true), "one ask at a time");
        assert!(on.listed(ag, Ok(Some(one.clone()))) && on.lists_seen() == 1);
        assert_eq!(recent(&on), ["g"]);
        assert!(crate::agent::brings_in(&on, ag));
        assert!(!on.list_due(ag, false), "asked again only after a minute");
        assert!(!on.listed(ag, Err("no answer".into())) && recent(&on) == ["g"], "a failed ask keeps the last list");
        assert!(on.listed(ag, Ok(None)) && recent(&on).is_empty(), "it doesn't list: its file reader again");
        let _ = std::fs::remove_dir_all(&empty);
    }
}
