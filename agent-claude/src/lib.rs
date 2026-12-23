//! Claude, through its published ACP adapter, on the owner's own Claude login. Its records, under
//! Claude Code's home (`$CLAUDE_CONFIG_DIR`, else `~/.claude`): one file per conversation in its
//! project folder, its sub-agents' files beside it (`<session>/subagents/`), one file per running
//! process (`sessions/<pid>.json`); its "always" answers in each folder's own Claude settings.

use std::{
    io::{BufRead, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use serde_json::Value;
use agent_slots::types::{AgentKind, AgentRule, Decision, SubagentAbout};

use agent_slots::{
    AgentDef, Elsewhere, ElsewhereSlot, ForkSlot, HistorySlot, RewindPoint, RewindSlot, Home, Launch, Look, Media, MemoryRoute, Offered, Procs, Quirks, RulesHere, RulesSource,
    SessionsSlot, SignsIn, SourceCache, SubagentSlot, plain,
};
use agent_slots::{
    history::{self, Child, HistoryAt},
    machine::{Found, app_label, one_line, stamp},
    mirror::{Ev, at_of, spoken, text},
};

/// Its kind: the family key its chats are saved under (an open id, step 3).
pub const KIND: AgentKind = AgentKind::of("claude");

/// Its pin: the adapter and the oldest Claude Code it supports, its download link (the release's `agents.toml` is
/// generated from every agent's own).
pub const PIN: &str = include_str!("../agent.toml");

/// The adapter package and its one version, from its `agent.toml` (the latest stable release when this
/// release was built; never resolved from npm at run time).
pub fn claude_acp() -> &'static str {
    agent_slots::own::adapter_in(PIN)
}

/// Its own folder (AH-H17, step 6): `$CLAUDE_CONFIG_DIR`, else `~/.claude`; its readers read only this.
pub const FOLDER: &str = "CLAUDE_CONFIG_DIR";

/// The apps that run its conversations, by a part of their command line, the first that matches (AH-H16, step 6;
/// the order the Gateway's guess had).
const APPS: &[(&str, &str)] = &[("codex", "Codex"), ("claude", "Claude Code")];

/// A folder under its own (`None`: the home it is given holds none of it).
/// Its saved chats, read for memory: its exception (group 5 of the standard-core plan).
pub mod memory_reader;
/// Its own files, its one exception (group 3 of the standard-core plan): every reader of them starts there.
pub mod own_files;

fn under(h: &Home, rel: &str) -> Option<PathBuf> {
    h.dir(FOLDER).map(|d| d.join(rel))
}

/// A folder under its own, listed.
fn list(h: &Home, rel: &str) -> std::io::Result<std::fs::ReadDir> {
    std::fs::read_dir(under(h, rel).ok_or(std::io::ErrorKind::NotFound)?)
}

const HEAD: u64 = 64 * 1024;
const TAIL: u64 = 64 * 1024;

fn argv(_: &Path) -> Vec<String> {
    vec!["npx".into(), "-y".into(), claude_acp().into()]
}

// ---- Past conversations ----

/// The text of a Claude user message, if it is a person's prompt (not a command echo or meta line).
fn prompt(v: &Value) -> Option<String> {
    if v.get("isMeta").and_then(|m| m.as_bool()) == Some(true) {
        return None;
    }
    let c = v.pointer("/message/content")?;
    let text = match c {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
            .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join(" "),
        _ => return None,
    };
    let t = text.trim();
    if t.is_empty() || t.starts_with('<') || t.starts_with("Caveat:") {
        return None;
    }
    Some(t.to_owned())
}

/// A Claude Code session started without a person at it: print mode (`claude -p`) or the Python SDK.
pub fn terminal(entrypoint: Option<&str>) -> Option<&'static str> {
    match entrypoint {
        Some("sdk-cli") => Some("claude -p"),
        Some("sdk-py") => Some("claude Python SDK"),
        _ => None,
    }
}

/// What a Recent row is made of, line by line: the folder (`cwd`), the first prompt (as its one-line title), whether
/// its first person's line is a side conversation's, how it was started, and the newest `ai-title` / `custom-title`.
#[derive(Debug, Clone, Default, PartialEq)]
struct Row {
    cwd: Option<PathBuf>,
    first: Option<String>,
    title: Option<String>,
    custom: Option<String>,
    sidechain: bool,
    /// How it was started: `cli` (interactive Claude Code), `sdk-ts` (an ACP adapter: Zed, this manager), `sdk-cli`
    /// (`claude -p`), `sdk-py` (the Python SDK, from a script).
    entrypoint: Option<String>,
}

impl Row {
    /// Whether a line holding these bytes can change the row (a line that can't is never parsed).
    fn wants(&self, line: &[u8]) -> bool {
        let has = |n: &[u8]| agent_slots::index::contains(line, n);
        (self.entrypoint.is_none() && has(b"\"entrypoint\""))
            || (self.cwd.is_none() && has(b"\"cwd\""))
            || (self.first.is_none() && has(b"\"user\""))
            || has(b"\"ai-title\"")
            || has(b"\"custom-title\"")
    }

    /// One line, in file order.
    fn line(&mut self, v: &Value) {
        if self.entrypoint.is_none() {
            self.entrypoint = v.get("entrypoint").and_then(|e| e.as_str()).map(str::to_owned);
        }
        match v.get("type").and_then(|t| t.as_str()) {
            Some("ai-title") => self.title = v.get("aiTitle").and_then(|t| t.as_str()).map(one_line).or(self.title.take()),
            Some("custom-title") => self.custom = v.get("customTitle").and_then(|t| t.as_str()).map(one_line).or(self.custom.take()),
            Some("user") => {
                if self.cwd.is_none() {
                    self.cwd = v.get("cwd").and_then(|c| c.as_str()).map(PathBuf::from);
                }
                if self.first.is_none() {
                    if v.get("isSidechain").and_then(|s| s.as_bool()) == Some(true) {
                        self.sidechain = true;
                    }
                    self.first = prompt(v).map(|p| one_line(&p));
                }
            }
            _ => {
                if self.cwd.is_none() {
                    self.cwd = v.get("cwd").and_then(|c| c.as_str()).map(PathBuf::from);
                }
            }
        }
    }

    /// The Recent row of the file at `path`, last changed at `updated` (`None`: no folder, a side conversation's, or
    /// nothing to call it).
    fn found(&self, path: &Path, updated: i64) -> Option<Found> {
        let cwd = self.cwd.clone()?;
        if self.sidechain {
            return None;
        }
        let title = self.custom.clone().or(self.title.clone()).or(self.first.clone())?;
        let id = path.file_stem()?.to_string_lossy().into_owned();
        let gone = !cwd.is_dir();
        Some(Found {
            id,
            kind: KIND,
            source: "claude-code",
            title: one_line(&title),
            resumable: !gone,
            note: gone.then(|| "its folder is gone, so it can't be started here".to_owned()),
            cwd,
            updated,
            open_elsewhere: false,
            elsewhere: None,
            path: Some(path.to_path_buf()),
            terminal: terminal(self.entrypoint.as_deref()),
            ran_in: None,
        })
    }
}

/// From each file only its first and last 64 KB are read: the folder (`cwd`), the first prompt, and
/// the newest `custom-title` / `ai-title`.
fn read_one(path: &Path, updated: i64) -> Option<Found> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut head = vec![0u8; HEAD.min(len) as usize];
    f.read_exact(&mut head).ok()?;
    let mut tail = Vec::new();
    if len > HEAD {
        let from = len.saturating_sub(TAIL).max(HEAD);
        f.seek(SeekFrom::Start(from)).ok()?;
        f.take(TAIL).read_to_end(&mut tail).ok()?;
    }
    let mut row = Row::default();
    let mut scan = |bytes: &[u8], skip_first: bool| {
        let text = String::from_utf8_lossy(bytes);
        for (i, line) in text.lines().enumerate() {
            if skip_first && i == 0 {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
            row.line(&v);
        }
    };
    scan(&head, false);
    scan(&tail, true);
    row.found(path, updated)
}

/// A Recent row: from the index when it has the whole file (`agent-file-index`: its newest title wherever it is in
/// the file), else today's first and last 64 KB. The second says whether the row was read without the index while it
/// is on (asked again at the next scan).
fn row_of(h: &Home, path: &Path, updated: i64) -> (Option<Found>, bool) {
    match h.index.ask(path, Some(&FOLD), std::time::Duration::ZERO) {
        Some(i) if i.whole => (i.get::<State>().and_then(|s| s.row.found(path, updated)), false),
        _ => (read_one(path, updated), h.index.is_store()),
    }
}

/// Top-level transcripts (sub-agent files live in `<session>/subagents/`), re-read only when changed.
fn scan(h: &Home, cache: &mut SourceCache, _scratch: &Path) -> Vec<Found> {
    let mut seen = std::collections::HashSet::new();
    if let Ok(projects) = list(h, "projects") {
        for proj in projects.flatten() {
            let Ok(files) = std::fs::read_dir(proj.path()) else { continue };
            for f in files.flatten() {
                let p = f.path();
                let name = f.file_name().to_string_lossy().into_owned();
                if !name.ends_with(".jsonl") || name.starts_with("agent-") || !f.file_type().is_ok_and(|t| t.is_file()) {
                    continue;
                }
                let Some(st) = stamp(&p) else { continue };
                seen.insert(p.clone());
                if cache.files.get(&p).is_some_and(|(s, _)| *s == st) && !cache.pending.contains(&p) {
                    continue;
                }
                let (found, pending) = row_of(h, &p, st.1);
                if pending {
                    cache.pending.insert(p.clone());
                } else {
                    cache.pending.remove(&p);
                }
                cache.files.insert(p, (st, found));
            }
        }
    }
    cache.files.retain(|p, _| seen.contains(p));
    cache.pending.retain(|p| seen.contains(p));
    cache.files.values().filter_map(|(_, f)| f.clone()).collect()
}

// ---- History without starting ----

/// A Claude Code session's file: `projects/*/<id>.jsonl` (the id is checked to be a plain name, so
/// it can't reach outside that folder).
pub fn file(h: &Home, id: &str) -> Option<PathBuf> {
    own_files::chat(h, id)
}

fn history_file(h: &Home, id: &str, _: Option<&Found>) -> Option<PathBuf> {
    file(h, id)
}

/// Step 5: a conversation's history, opened at a point in its session file.
fn open(h: &Home, id: &str, _: Option<&Found>, from: history::From) -> Option<HistoryAt> {
    history::open_file_in(&h.index, Some(&FOLD), file(h, id)?, from, false)
}

/// Step 5: its file followed from a place, each line checked and read (a sub-agent's with its side lines).
fn follow(at: HistoryAt) -> history::Stream {
    history::follow_lines(at, line, check)
}

/// The shape every line of its files was written for (the format check, step 5): an object with a string `type`, and
/// for a person's or the agent's line its `message` as an object. Line types it doesn't draw pass: only a shape it
/// would misread makes it step aside.
pub(crate) fn check(v: &Value) -> Result<(), String> {
    let Some(t) = v.get("type").and_then(|t| t.as_str()) else { return Err("a line with no type".into()) };
    if matches!(t, "user" | "assistant") && !v.get("message").is_some_and(|m| m.is_object()) {
        return Err(format!("a {t} line with no message"));
    }
    Ok(())
}

/// One line of a Claude file. A main conversation's side-conversation lines are skipped (`side`
/// false); a sub-agent's file is read with them (`side` true).
pub(crate) fn line(v: &Value, side: bool, open_turn: &mut bool, out: &mut Vec<Ev>) {
    use agent_client_protocol_schema::v1::{SessionUpdate, StopReason, ToolCall, ToolCallStatus};
    if (!side && v.get("isSidechain").and_then(|x| x.as_bool()) == Some(true)) || v.get("isMeta").and_then(|x| x.as_bool()) == Some(true) {
        return;
    }
    let at = at_of(v);
    let content = v.pointer("/message/content");
    match v.get("type").and_then(|t| t.as_str()) {
        Some("user") => {
            let words: Vec<String> = match content {
                Some(Value::String(s)) => vec![s.clone()],
                Some(Value::Array(a)) => a
                    .iter()
                    .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
                    .filter_map(|b| b.get("text").and_then(|t| t.as_str()).map(str::to_owned))
                    .collect(),
                _ => vec![],
            };
            let words: Vec<String> = words.into_iter().filter(|w| spoken(w)).collect();
            if words.is_empty() {
                return;
            }
            if *open_turn {
                out.push(Ev::TurnEnd(StopReason::EndTurn));
            }
            for w in words {
                out.push(Ev::Update(SessionUpdate::UserMessageChunk(text(&w)), at));
            }
            *open_turn = true;
        }
        Some("assistant") => {
            let Some(Value::Array(blocks)) = content else { return };
            for b in blocks {
                match b.get("type").and_then(|t| t.as_str()) {
                    Some("text") => {
                        if let Some(t) = b.get("text").and_then(|t| t.as_str()).filter(|t| !t.trim().is_empty()) {
                            out.push(Ev::Update(SessionUpdate::AgentMessageChunk(text(t)), at));
                        }
                    }
                    Some("thinking") => {
                        if let Some(t) = b.get("thinking").and_then(|t| t.as_str()).filter(|t| !t.trim().is_empty()) {
                            out.push(Ev::Update(SessionUpdate::AgentThoughtChunk(text(t)), at));
                        }
                    }
                    Some("tool_use") => {
                        let id = b.get("id").and_then(|x| x.as_str()).unwrap_or("call").to_owned();
                        let name = b.get("name").and_then(|x| x.as_str()).unwrap_or("tool").to_owned();
                        let call = ToolCall::new(id, name).status(ToolCallStatus::Completed).raw_input(b.get("input").cloned());
                        out.push(Ev::Update(SessionUpdate::ToolCall(call), at));
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

// ---- Sub-agent records ----

/// A Claude sub-agent's own file, found in its parent conversation's own folder
/// (`projects/<folder>/<parent>/subagents/`), and what Claude wrote beside it.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeSub {
    pub path: PathBuf,
    /// Claude's agent id (`agent-<id>.jsonl`).
    pub agent_id: String,
    /// The parent's tool call that started it (`agent-<id>.meta.json`, `toolUseId`): the one name
    /// both ways of naming it share.
    pub tool_use_id: Option<String>,
    /// Its short title, as the parent's tool call gave it (the meta file's `description`).
    pub description: Option<String>,
}

/// The tool call a sub-agent id names, if it names one: `…:replay-subagent:toolu_…` (the adapter's
/// name for a sub-agent replayed from the parent's record) or `toolu_…` itself.
fn tool_use_of(child: &str) -> Option<&str> {
    let last = child.rsplit(':').next()?;
    (last.starts_with("toolu_") && plain(last)).then_some(last)
}

/// A Claude sub-agent of `parent`, named by Claude's agent id or by the tool call that started it.
pub fn subagent(h: &Home, parent: &str, child: &str) -> Option<ClaudeSub> {
    let parent_file = file(h, parent)?;
    let dir = parent_file.parent()?.join(parent).join("subagents");
    let meta_of = |agent: &str| -> (Option<String>, Option<String>) {
        let v = std::fs::read_to_string(dir.join(format!("agent-{agent}.meta.json"))).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
        let get = |k: &str| v.as_ref().and_then(|v| v.get(k)).and_then(|x| x.as_str()).map(str::to_owned);
        (get("toolUseId"), get("description"))
    };
    if let Some(tool) = tool_use_of(child) {
        // By the tool call: the meta file that names it.
        for e in std::fs::read_dir(&dir).ok()?.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(agent) = name.strip_prefix("agent-").and_then(|n| n.strip_suffix(".meta.json")) else { continue };
            let (t, description) = meta_of(agent);
            if t.as_deref() == Some(tool) && plain(agent) {
                let path = dir.join(format!("agent-{agent}.jsonl"));
                return path.is_file().then(|| ClaudeSub { path, agent_id: agent.to_owned(), tool_use_id: t, description });
            }
        }
        return None;
    }
    let agent = child.strip_prefix("agent-").unwrap_or(child);
    if !plain(agent) {
        return None;
    }
    let path = dir.join(format!("agent-{agent}.jsonl"));
    if !path.is_file() {
        return None;
    }
    let (tool_use_id, description) = meta_of(agent);
    Some(ClaudeSub { path, agent_id: agent.to_owned(), tool_use_id, description })
}

/// The one name a Claude sub-agent has however it was named (the tool call that started it), so
/// it is listed once.
pub fn subagent_key(h: &Home, parent: &str, child: &str) -> Option<String> {
    tool_use_of(child).map(str::to_owned).or_else(|| subagent(h, parent, child)?.tool_use_id)
}

/// The parent's entry for a sub-agent: the tool call that started it, read from the parent's own
/// file (its `description` and `prompt`). Answered from the parent file's index ([`tasks`]): the file is read once,
/// whole, per change of its length or time, never once per sub-agent (the test start stall: a 503 MB parent
/// read once for each of its sub-agents).
///
/// With `agent-file-index` on, asked of the index instead (the parent's file folded once, kept current by what is
/// appended): this crate's own index of tasks is never used then, so no file has two indexes. A parent not folded far
/// enough within the wait answers none (its title then comes from the sub-agent's own meta file), never a read of its
/// own.
pub fn task(h: &Home, parent: &str, tool_use_id: &str) -> Option<(Option<String>, String)> {
    let path = file(h, parent)?;
    if h.index.is_store() {
        let i = h.index.ask(&path, Some(&FOLD), TASK_WAIT)?;
        return i.get::<State>()?.tasks.get(tool_use_id).cloned();
    }
    tasks(&path)?.get(tool_use_id).cloned()
}

/// How long a sub-agent's title and task wait for its parent's file to be folded (inside the sub-agents slot's
/// 5 s limit): a parent of hundreds of MB is folded in a few seconds the first time, then never again.
const TASK_WAIT: std::time::Duration = std::time::Duration::from_secs(4);

/// One parent file's tool calls that can start a sub-agent, by their id: (`description`, `prompt`), as the file
/// stood at `len` bytes and time `mtime`. Only calls named `Agent` or `Task` (the tools that start sub-agents), or
/// whose input has a `prompt`, are kept, so the index holds the sub-agents' tasks, not every command's words; the
/// first call of an id wins, as the line-by-line read had it.
#[derive(Debug, Default)]
struct Tasks {
    len: u64,
    mtime: Option<std::time::SystemTime>,
    calls: std::collections::HashMap<String, (Option<String>, String)>,
    /// How many times the file was read for its index so far (one per change of its length or time).
    reads: u64,
}

impl Tasks {
    /// The tool call `id`'s (`description`, `prompt`), if it is one that can start a sub-agent.
    fn get(&self, id: &str) -> Option<&(Option<String>, String)> {
        self.calls.get(id)
    }
}

/// At most this many parent files keep an index; the least recently asked goes first.
const TASKS_KEPT: usize = 64;

type TaskCell = std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<Tasks>>>>;

/// Every parent file's index, and when each was last asked for (a count of asks).
#[derive(Default)]
struct TaskCache {
    asks: u64,
    files: std::collections::HashMap<PathBuf, (TaskCell, u64)>,
}

fn task_cache() -> &'static std::sync::Mutex<TaskCache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<TaskCache>> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The index of `path`'s sub-agent tool calls: kept by (path, length, time), and read again, in one pass, only when
/// its length or time changed. Callers for the same file wait for that one read; other files are not held up.
fn tasks(path: &Path) -> Option<std::sync::Arc<Tasks>> {
    let meta = std::fs::metadata(path).ok()?;
    let (len, mtime) = (meta.len(), meta.modified().ok());
    let cell = {
        let mut c = task_cache().lock().unwrap_or_else(|p| p.into_inner());
        c.asks += 1;
        let ask = c.asks;
        if !c.files.contains_key(path) && c.files.len() >= TASKS_KEPT {
            if let Some(oldest) = c.files.iter().min_by_key(|(_, (_, at))| *at).map(|(p, _)| p.clone()) {
                c.files.remove(&oldest);
            }
        }
        let e = c.files.entry(path.to_path_buf()).or_default();
        e.1 = ask;
        e.0.clone()
    };
    let mut held = cell.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(t) = held.as_ref().filter(|t| t.len == len && t.mtime == mtime) {
        return Some(t.clone());
    }
    let reads = held.as_ref().map_or(0, |t| t.reads) + 1;
    let calls = task_calls(std::fs::File::open(path).ok()?);
    let t = std::sync::Arc::new(Tasks { len, mtime, calls, reads });
    *held = Some(t.clone());
    Some(t)
}

/// One pass over a parent file: each tool call that can start a sub-agent (see [`Tasks`]), by its id. Only lines
/// naming a tool call are parsed (a parent's file can be hundreds of MB).
fn task_calls(f: std::fs::File) -> std::collections::HashMap<String, (Option<String>, String)> {
    let mut out = std::collections::HashMap::new();
    for line in std::io::BufReader::with_capacity(1 << 20, f).split(b'\n').map_while(Result::ok) {
        if !agent_slots::index::contains(&line, TOOL_USE) {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&line) else { continue };
        task_line(&mut out, &v, usize::MAX);
    }
    out
}

/// Only a line naming a tool call is parsed for its tasks.
const TOOL_USE: &[u8] = b"\"tool_use\"";

/// One line's tool calls that can start a sub-agent, into `out` (the first call of an id wins); each task kept to at
/// most `cap` characters.
fn task_line(out: &mut std::collections::HashMap<String, (Option<String>, String)>, v: &Value, cap: usize) {
    for b in v.pointer("/message/content").and_then(|c| c.as_array()).into_iter().flatten() {
        if b.get("type").and_then(|t| t.as_str()) != Some("tool_use") {
            continue;
        }
        let Some(id) = b.get("id").and_then(|t| t.as_str()) else { continue };
        let input = b.get("input");
        let get = |k: &str| input.and_then(|i| i.get(k)).and_then(|x| x.as_str()).map(str::to_owned);
        let starts = matches!(b.get("name").and_then(|n| n.as_str()), Some("Agent" | "Task")) || get("prompt").is_some();
        if starts && !out.contains_key(id) {
            let mut task = get("prompt").unwrap_or_default();
            if task.chars().count() > cap {
                task = task.chars().take(cap - 1).chain(std::iter::once('…')).collect();
            }
            out.insert(id.to_owned(), (get("description"), task));
        }
    }
}

// ---- One index per conversation file (`agent-file-index`) ----

/// Its folded state of one conversation file: its Recent row, its sub-agents' tasks by the tool call that started
/// each, and its time stamps. No events and no message text but the first prompt's title and the tasks (each capped).
#[derive(Debug, Clone, Default, PartialEq)]
struct State {
    row: Row,
    tasks: std::collections::HashMap<String, (Option<String>, String)>,
    stamps: agent_slots::index::Stamps,
}

/// A sub-agent's task is kept to at most this many characters in the index (one longer ends with "…").
const TASK_CAP: usize = 16 * 1024;

impl agent_slots::index::Folded for State {
    fn fold(&mut self, line: &[u8], at: u64) {
        self.stamps.line(line, at);
        let (row, tool) = (self.row.wants(line), agent_slots::index::contains(line, TOOL_USE));
        if !(row || tool) {
            return;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else { return };
        if row {
            self.row.line(&v);
        }
        if tool {
            task_line(&mut self.tasks, &v, TASK_CAP);
        }
    }

    fn save(&self) -> Value {
        let r = &self.row;
        let tasks: serde_json::Map<String, Value> = self.tasks.iter().map(|(k, (d, p))| (k.clone(), serde_json::json!([d, p]))).collect();
        serde_json::json!({
            "cwd": r.cwd, "first": r.first, "title": r.title, "custom": r.custom, "sidechain": r.sidechain, "entrypoint": r.entrypoint,
            "tasks": tasks, "stamps": self.stamps,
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
    let text = |k: &str| -> Option<Option<String>> {
        match v.get(k)? {
            Value::Null => Some(None),
            Value::String(s) => Some(Some(s.clone())),
            _ => None,
        }
    };
    let row = Row {
        cwd: text("cwd")?.map(PathBuf::from),
        first: text("first")?,
        title: text("title")?,
        custom: text("custom")?,
        sidechain: v.get("sidechain")?.as_bool()?,
        entrypoint: text("entrypoint")?,
    };
    let mut tasks = std::collections::HashMap::new();
    for (k, t) in v.get("tasks")?.as_object()? {
        let d = match t.get(0)? {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            _ => return None,
        };
        tasks.insert(k.clone(), (d, t.get(1)?.as_str()?.to_owned()));
    }
    let stamps = serde_json::from_value(v.get("stamps")?.clone()).ok()?;
    Some(Box::new(State { row, tasks, stamps }))
}

/// How its conversation files fold into the index.
pub static FOLD: agent_slots::index::Fold = agent_slots::index::Fold { id: "claude", version: 1, start: || Box::new(State::default()), load };

/// Its title and task from the tool call that started it, else what Claude wrote beside its file.
fn subagent_about(h: &Home, parent: &str, child: &str) -> Option<SubagentAbout> {
    let sub = subagent(h, parent, child);
    let tool = tool_use_of(child).map(str::to_owned).or_else(|| sub.as_ref()?.tool_use_id.clone())?;
    let (title, task) = task(h, parent, &tool).unwrap_or_default();
    let title = title.or_else(|| sub.as_ref()?.description.clone());
    (title.is_some() || !task.is_empty()).then(|| SubagentAbout { title, task: (!task.is_empty()).then_some(task) })
}

fn subagent_file(h: &Home, parent: &str, child: &str) -> Option<PathBuf> {
    subagent(h, parent, child).map(|s| s.path)
}

/// Step 5: a sub-agent whole, by either of its names: its key, title and task, and its own file from the start.
fn child(h: &Home, parent: &str, name: &str) -> Option<Child> {
    let sub = subagent(h, parent, name)?;
    Some(Child {
        key: subagent_key(h, parent, name),
        about: subagent_about(h, parent, name),
        at: HistoryAt { source: sub.path, offset: 0, open_turn: false, child: true },
    })
}

// ---- Running elsewhere ----

/// Claude Code writes one file per running process: its pid and session.
fn probe(procs: &Procs, h: &Home) -> Elsewhere {
    let mut out = Elsewhere::default();
    let Ok(files) = list(h, "sessions") else { return out };
    for f in files.flatten() {
        if f.path().extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Ok(v) = std::fs::read_to_string(f.path()).map(|t| serde_json::from_str::<Value>(&t).unwrap_or_default()) else { continue };
        let (Some(pid), Some(sid)) = (v.get("pid").and_then(|p| p.as_u64()), v.get("sessionId").and_then(|s| s.as_str())) else { continue };
        let pid = pid as u32;
        if procs.own.contains(&pid) || !Path::new(&format!("/proc/{pid}")).exists() {
            continue;
        }
        let cmd = agent_slots::machine::cmdline(pid);
        if !cmd.contains("claude") {
            continue; // the pid was reused
        }
        let app = if v.get("entrypoint").and_then(|e| e.as_str()) == Some("cli") { "Claude Code".to_owned() } else { app_label(pid, &cmd, APPS, procs) };
        out.ids.insert(sid.to_owned(), app);
    }
    out
}

/// Step 5: the same probe with its format check. A live-session file is `{"pid": <number>, "sessionId": <text>, …}`;
/// one in another shape can't say which chat it holds, so the answer is "can't tell" (held closed by the guard), never
/// "free".
fn checked(procs: &Procs, h: &Home) -> Elsewhere {
    let mut out = probe(procs, h);
    let Ok(files) = list(h, "sessions") else { return out };
    for f in files.flatten() {
        if f.path().extension().is_none_or(|x| x != "json") {
            continue;
        }
        let v = std::fs::read_to_string(f.path()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
        let known = v.as_ref().is_some_and(|v| v.get("pid").and_then(|p| p.as_u64()).is_some() && v.get("sessionId").and_then(|s| s.as_str()).is_some());
        // A file that went between listing and reading is not a shape.
        if !known && f.path().exists() {
            out.cant_tell = true;
        }
    }
    out
}

// ---- "Always" answers ----

fn settings(folder: &Path) -> PathBuf {
    folder.join(".claude/settings.local.json")
}

/// Claude writes them into the folder's own Claude settings (`permissions.allow` /
/// `permissions.deny`); they hold in that folder.
fn rules(_: &Home, folder: &Path) -> Vec<AgentRule> {
    let mut out = Vec::new();
    let file = settings(folder);
    if let Some(v) = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
        for (key, decision) in [("allow", Decision::Allow), ("deny", Decision::Reject)] {
            for entry in v.pointer(&format!("/permissions/{key}")).and_then(|a| a.as_array()).into_iter().flatten() {
                if let Some(e) = entry.as_str() {
                    out.push(AgentRule {
                        id: format!("claude:{}:{key}:{e}", file.display()),
                        kind: KIND,
                        decision,
                        text: e.to_owned(),
                        every_folder: false,
                        source: file.display().to_string(),
                    });
                }
            }
        }
    }
    out
}

/// claude:<file>:<allow|deny>:<entry>
fn revoke(id: &str) -> Result<bool, String> {
    let rest = id.strip_prefix("claude:").ok_or("bad rule id")?;
    for key in ["allow", "deny"] {
        if let Some((file, entry)) = rest.split_once(&format!(":{key}:")) {
            let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
            let mut v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
            let Some(list) = v.pointer_mut(&format!("/permissions/{key}")).and_then(|a| a.as_array_mut()) else {
                return Ok(false);
            };
            let before = list.len();
            list.retain(|e| e.as_str() != Some(entry));
            let found = list.len() != before;
            if found {
                std::fs::write(file, serde_json::to_string_pretty(&v).unwrap_or_default() + "\n").map_err(|e| e.to_string())?;
            }
            return Ok(found);
        }
    }
    Ok(false)
}

/// Memory's send lock (AH-H21, step 6; moved from the Gateway's `memory.rs`): one key per session whichever of its
/// files is sent. Its sub-agents and side files are its session (`<uuid>/subagents/…`, `<uuid>/tool-results/…`); a
/// project's `memory/` files are the project's.
fn lock_key(path: &Path) -> String {
    let name = |a: &Path| a.file_name().and_then(|n| n.to_str()).unwrap_or("").to_owned();
    let parent_name = |a: &Path| a.parent().map(|p| name(p)).unwrap_or_default();
    // A child: under its session's `subagents` (workflows sit inside it), as the client finds it.
    if let Some(a) = path.ancestors().skip(1).find(|a| name(a) == "subagents") {
        return format!("claude:{}", parent_name(a));
    }
    if let Some(a) = path.ancestors().skip(1).find(|a| matches!(name(a).as_str(), "tool-results" | "session-memory" | "workflows")) {
        return format!("claude:{}", parent_name(a));
    }
    if let Some(a) = path.ancestors().skip(1).find(|a| name(a) == "memory") {
        return format!("claude-memory:{}", parent_name(a));
    }
    format!("claude:{}", path.file_stem().and_then(|n| n.to_str()).unwrap_or(""))
}

/// The sweep's question (`memory-sweep-every-agent`): its top-level conversations, `projects/<project>/<session>.jsonl`,
/// from a listing of its own folder as Recent lists them, or with `agent-file-index` on from the index's records of
/// them. Never a sub-agent's file (`<session>/subagents/`, or an older `agent-*.jsonl`) nor a side file: memory's
/// client expands each conversation into its pieces. And its projects root once, as its one folder entry
/// ([`agent_slots::memory::Conversation`]). No file is opened.
fn conversations(h: &Home, _: &dyn agent_slots::memory::Spools) -> Vec<agent_slots::memory::Conversation> {
    let Some(projects) = under(h, "projects") else { return Vec::new() };
    let top = |p: &Path| {
        p.parent().and_then(|d| d.parent()) == Some(projects.as_path())
            && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(".jsonl") && !n.starts_with("agent-") && !n.starts_with('.'))
    };
    let listed: Vec<PathBuf> = agent_slots::memory::files_under(&projects, 1, |n| n.ends_with(".jsonl")).into_iter().filter(|p| top(p)).collect();
    let mut out: Vec<agent_slots::memory::Conversation> = agent_slots::memory::from_index(h, Some(&FOLD), &listed, top, |_, _| true)
        .unwrap_or(listed)
        .into_iter()
        .map(|path| agent_slots::memory::Conversation { host: MEMORY_HOST.into(), path })
        .collect();
    // Its one folder entry: the folder it keeps its conversations in, for what no chat file leads to (a session whose
    // chat file is gone, `<project>/memory/**`). Memory's client reads it (M1) and gives memory files back under the
    // label `side`, keyed `claude-memory:<project>` as today.
    if projects.is_dir() {
        out.push(agent_slots::memory::Conversation { host: MEMORY_HOST.into(), path: projects });
    }
    out
}

/// The memory client's host for its conversation files.
const MEMORY_HOST: &str = "claude-code";

agent_slots::built_for!(4);

pub static CLAUDE: AgentDef = AgentDef {
    id: "claude",
    interface: BUILT_FOR,
    kind: KIND,
    label: "claude",
    launch: Launch { argv, per_folder: None, source: || agent_slots::source_of(claude_acp()) },
    modes: Vec::new,
    learns_options: true,
    reviews: false,
    quirks: Quirks { says: "none: a plain ACP client (sub-agents in the protocol's form, the terminal display)", shows_pages: false, pages: None, mcp_bounded_approval: false },
    steering: Offered::Yes("told to the running turn"),
    steer_route: agent_slots::SteerRoute::Prompt,
    instruction_route: agent_slots::InstructionRoute::Standard,
    // Its login and its own command, for its sign-in as it answers over ACP (step 7). A real
    // difference: ACP names no command (exceptions.toml, `signs_in`, stated).
    signs_in: Some(SignsIn { what: "Claude login", how: "claude, then /login", retry_env: &[] }),
    // Its API takes at most 10 MB of base64 per image.
    // No file bytes (`blobs: false`), still real (exceptions audit E12,; checks/fixtures/agent-probes/
    // claude-0.106.0-20261207.json): its pinned adapter advertises embeddedContext and turns a PDF's bytes into a
    // document (images and text types too), but drops any other type's bytes without a word (a ZIP, a .docx or
    // octet-stream leaves the message with no trace of the file). `blobs` says yes or no for every type, so a yes here
    // would lose those files; it stays no until the entry can name the types it takes.
    media: Media { images: true, files: true, blobs: false, image_limit: Some(10 * 1024 * 1024), says: "images and text files; other files go as links" },
    sessions: Some(SessionsSlot { source: "claude-code", label: "Claude Code", scan, read_only: None, read_only_text: None, bring_in: true, says: "its project files", running_note: None }),
    history: Some(HistorySlot { file: history_file, needs_index: false, line, says: "its session file, followed as it grows", open, follow }),
    // Open at once (exceptions audit E08,; checks/fixtures/agent-probes/claude-0.106.0-20261207.json): its pinned
    // adapter's session/fork copies the conversation and starts the new session itself (its modes and options in the
    // answer, a set_mode on it taken with no load); the session/load it had after only replayed the history again.
    fork: Some(ForkSlot {
        then_load: false,
        says: "natively: its adapter's session/fork (the Agent SDK's forkSession writes the conversation under a new id, marked forkedFrom), open at once",
    }),
    rewind: Some(RewindSlot {
        point: RewindPoint::LastMessageBefore,
        says: "rewinds natively: its adapter's session/fork from the message before (the Agent SDK's upToMessageId), open at once",
    }),
    subagents: Some(SubagentSlot {
        file: subagent_file,
        about: subagent_about,
        key: Some(subagent_key),
        says: "live; finished ones from their own sub-agent files",
        child,
        follow,
    }),
    elsewhere: Some(ElsewhereSlot { probe, checked, run_row: None, says: "its live-session files" }),
    rules: RulesSource::Files {
        read: rules,
        prefix: "claude:",
        revoke: Some(revoke),
        says: "each folder's own Claude settings",
        here: RulesHere {
            source: "folder",
            none: "none in this folder's Claude settings",
            some: "{n} in this folder's Claude settings",
            every_folder: false,
            shared: true,
            shared_title: "",
        },
    },
    memory: MemoryRoute::Host { says: "this app, labelled claude-code: its session file after each turn here, and the sweep for the rest; nothing is stored twice", label: "claude-code" },
    look: Look {
        name: "Claude",
        short: "claude",
        icon: "star",
        colour: "agent-claude",
        hex: "#ff9e64",
        path: "M8 3.3v9.4M3.3 8h9.4M4.7 4.7l6.6 6.6M11.3 4.7l-6.6 6.6",
    },
    why_not: &[],
    // The person's own Claude Code (claude-agent-acp starts `CLAUDE_CODE_EXECUTABLE`, else the Agent SDK's
    // bundled copy). 0.101.0 turns the CLI's predicted next prompt on (one more call per turn) unless
    // this says no: nothing here uses it.
    own: Some(agent_slots::own::OwnAgent { program: "claude", setting: "agents.claude.executable", hand: agent_slots::own::Hand::Env("CLAUDE_CODE_EXECUTABLE"), extra_env: &[("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION", "false")] }),
    // claude-agent-acp keeps a resumed or loaded session's own permission mode (its transcript's last one).
    saved_mode: None,
    // Claude Code's documented CLAUDE_CONFIG_DIR, which claude-agent-acp passes on (its .claude.json and
    // .credentials.json move with it).
    folder: Some(agent_slots::folder::Move { env: &[("CLAUDE_CONFIG_DIR", "{dir}")], args: &[], make: &[] }),
    records: agent_slots::Records::Folder { var: FOLDER, under_home: ".claude" },
    // Its own files, sent under the memory client's hosts for them (its side files as `side`).
    // Declared (`agents-declare-route-and-label`): memory's client reads its own files, under its label.
    memory_keys: agent_slots::MemoryKeys { hosts: &[MEMORY_HOST, "side"], lock: Some(lock_key), conversations: Some(conversations), capture: Some(agent_slots::Capture::OwnFiles { label: MEMORY_HOST }), ..agent_slots::MemoryKeys::BASE },
    fold: Some(&FOLD),
    // Its adapter's steering takes content blocks as a prompt does.
    steer_attachments: true,
    copies: Some(agent_slots::Copies { under: "/.claude/worktrees/", by: "Claude Code" }),
    pin: Some(PIN),
    // Its saved chats, read for memory in memory's one format (`memory_reader`): nothing calls it yet.
    history_reader: Some(&memory_reader::READER),
    footprint: agent_slots::RuntimeFootprint {
        home_rw: &[".claude", ".claude.json"],
        env_override: Some("CLAUDE_CONFIG_DIR"),
        shared_ro: &[".agents", ".config/dt"],
        ..agent_slots::RuntimeFootprint::EMPTY
    },
    ..AgentDef::BASE
};

#[cfg(test)]
mod tests {
    use super::*;

    ///  (moved from the Gateway's `mirror.rs` with the crate split): an invented Claude parent and its
    /// sub-agent, laid out as Claude keeps them, in a throwaway Claude home. Its meta file names the parent's tool
    /// call. Read by agent id and by tool call, it is the same record. (How its lines read is tested in the Gateway,
    /// through this entry, on the same files.)
    #[test]
    fn a_claude_subagent_is_found_by_agent_id_or_tool_call() {
        let home = std::env::temp_dir().join(format!("agent-claude-home-{}", std::process::id()));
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
        let h = Home::env(&[&CLAUDE]).with_dir(FOLDER, &home);
        let claude_subagent = |p: &str, c: &str| subagent(&h, p, c);
        let claude_subagent_key = |p: &str, c: &str| subagent_key(&h, p, c);

        let by_agent = claude_subagent(parent, "a0invented01").expect("by agent id");
        let by_tool = claude_subagent(parent, &format!("{parent}:replay-subagent:toolu_01Invented")).expect("by tool call");
        assert_eq!(by_agent, by_tool);
        assert_eq!(by_agent.tool_use_id.as_deref(), Some("toolu_01Invented"));
        assert_eq!(claude_subagent_key(parent, "a0invented01"), claude_subagent_key(parent, &format!("{parent}:replay-subagent:toolu_01Invented")));
        // Title and task from the parent's entry, either way it is named.
        let about = subagent_about(&h, parent, "a0invented01").unwrap();
        assert_eq!(about.title.as_deref(), Some("Find greet"));
        assert_eq!(about.task.as_deref(), Some("Find which file defines greet.\nSay what it returns."));
        assert_eq!(subagent_about(&h, parent, &format!("{parent}:replay-subagent:toolu_01Invented")), Some(about));
        // Names that are not plain, or of another parent, find nothing.
        assert_eq!(claude_subagent(parent, "../../x"), None);
        assert_eq!(claude_subagent(parent, &format!("{parent}:replay-subagent:toolu_../x")), None);
        assert_eq!(claude_subagent("other", "a0invented01"), None);
        assert_eq!(subagent_file(&h, parent, "a0invented01"), Some(by_agent.path));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The test start stall: a parent's file is read once for all its sub-agents' tasks, read again only when
    /// it changed (its length or time), and a change is seen.
    #[test]
    fn a_parent_file_is_read_once_per_change_for_its_tasks() {
        let home = std::env::temp_dir().join(format!("agent-claude-tasks-{}", std::process::id()));
        let proj = home.join("projects/-tmp-tasks");
        std::fs::create_dir_all(&proj).unwrap();
        let parent = "22222222-3333-4444-5555-666666666666";
        let path = proj.join(format!("{parent}.jsonl"));
        let call = |id: &str, name: &str, d: &str, p: &str| format!(r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"{id}","name":"{name}","input":{{"description":"{d}","prompt":"{p}"}}}}]}}}}"#);
        let bash = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_bash","name":"Bash","input":{"command":"ls","description":"List"}}]}}"#;
        std::fs::write(&path, [call("toolu_a", "Agent", "First", "Do a"), call("toolu_b", "Task", "Second", "Do b"), bash.into(), call("toolu_a", "Agent", "Again", "later"), String::new()].join("\n")).unwrap();
        let h = Home::env(&[&CLAUDE]).with_dir(FOLDER, &home);
        assert_eq!(task(&h, parent, "toolu_a"), Some((Some("First".into()), "Do a".into())), "the first call of an id");
        assert_eq!(task(&h, parent, "toolu_b"), Some((Some("Second".into()), "Do b".into())));
        assert_eq!(task(&h, parent, "toolu_bash"), None, "a command's words are not kept");
        assert_eq!(task(&h, parent, "toolu_none"), None);
        assert_eq!(tasks(&path).unwrap().reads, 1, "four asks, one read: the file did not change");
        // It grows: read again, once, and the new call is found.
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut f, format!("{}\n", call("toolu_c", "Agent", "Third", "Do c")).as_bytes()).unwrap();
        drop(f);
        assert_eq!(task(&h, parent, "toolu_c"), Some((Some("Third".into()), "Do c".into())));
        assert_eq!(task(&h, parent, "toolu_a"), Some((Some("First".into()), "Do a".into())));
        assert_eq!(tasks(&path).unwrap().reads, 2, "changed once, read once more");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// `agent-file-index`'s one expected difference: Recent shows the newest title even where it sits outside the
    /// first and last 64 KB (today's reader shows the older one); with no title in the middle the two agree, and the
    /// first prompt's title, folder and run marker are the same either way.
    #[test]
    fn indexed_recent_shows_the_newest_title_wherever_it_is() {
        let home = std::env::temp_dir().join(format!("agent-claude-title-{}", std::process::id()));
        let proj = home.join("projects/-tmp");
        std::fs::create_dir_all(&proj).unwrap();
        let pad = format!("{}\n", serde_json::json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "x".repeat(100_000) }] } }));
        let title = |t: &str| format!("{}\n", serde_json::json!({ "type": "ai-title", "aiTitle": t }));
        let user = format!("{}\n", serde_json::json!({ "type": "user", "cwd": "/tmp", "entrypoint": "sdk-cli", "message": { "content": "the first prompt" } }));
        let file = proj.join("11111111-0000-4000-8000-000000000003.jsonl");
        std::fs::write(&file, [user.clone(), title("Old title"), pad.clone(), title("Newest title"), pad.clone(), pad.clone()].concat()).unwrap();
        let other = proj.join("22222222-0000-4000-8000-000000000004.jsonl");
        std::fs::write(&other, [user, title("Only title"), pad.clone(), pad].concat()).unwrap();
        let h = Home::env(&[&CLAUDE]).with_dir(FOLDER, &home);
        let indexed = h.clone().with_index(agent_slots::index::Index::of(std::sync::Arc::new(agent_slots::index::Folding)));
        let rows = |h: &Home| {
            let mut r: Vec<(String, String, Option<&str>, PathBuf)> = scan(h, &mut SourceCache::default(), &home).into_iter().map(|f| (f.id, f.title, f.terminal, f.cwd)).collect();
            r.sort();
            r
        };
        let (today, new) = (rows(&h), rows(&indexed));
        assert_eq!(today[0].1, "Old title");
        assert_eq!(new[0].1, "Newest title");
        assert_eq!((&today[1], &today[0].2, &today[0].3), (&new[1], &new[0].2, &new[0].3), "only the title differs");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The behaviour suite (`agent-slots`, step 2 of "Agent readers: the existing slots made general"), the same for
    /// every agent, on this crate's own samples (`samples/`, invented records laid out as it keeps them).
    #[test]
    fn behaves_as_the_interface_says_on_its_samples() {
        let s = agent_slots::behaviour::Samples::copy(&Path::new(env!("CARGO_MANIFEST_DIR")).join("samples"), &[&CLAUDE]);
        agent_slots::behaviour::run(&CLAUDE, &s);
    }

    #[test]
    fn a_claude_file_is_only_found_by_a_plain_id() {
        let h = Home::env(&[&CLAUDE]);
        assert_eq!(file(&h, "../../etc/passwd"), None);
        assert_eq!(file(&h, ""), None);
    }

    /// Moved from the Gateway's `machine.rs` with the crate split.
    #[test]
    fn terminal_runs_by_their_own_markers() {
        assert_eq!(terminal(Some("sdk-cli")), Some("claude -p"));
        assert_eq!(terminal(Some("sdk-py")), Some("claude Python SDK"));
        for interactive in [Some("cli"), Some("sdk-ts"), None] {
            assert_eq!(terminal(interactive), None);
        }
    }
}
