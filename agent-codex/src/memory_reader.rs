//! Codex's saved chats, read for memory: its exception ([`agent_slots::AgentDef::history_reader`]), moved out of `dt`
//! (`dt/hosts/codex.py`, `dt/hosts/__init__.py`, `dt/disk.py`) with every id, kind and row exactly as `dt` builds them
//! today (proven by `checks/memory_readers_equal.py`).
//!
//! ```text
//!   sessions/YYYY/MM/DD/rollout-*.jsonl     conversation | nothing-said | spawned-thread | sdk-run
//! ```
//!
//! A guardian thread is never a piece; a scripted run (`codex exec`) is an sdk-run. An id is the path below
//! `sessions` with `/` as `__` and `.jsonl` dropped; a spawned thread's parent is the session whose file name ends in
//! its `parent_thread_id`. It reads the model's own stream, not its display mirror (`event_msg`).

use std::path::{Path, PathBuf};

use agent_slots::memory_rows::{
    self as rows, Chat, Document, HistoryReader, Messages, Piece, Py, all_under, check_id, created, files_under, get_or,
    py_with_suffix,
};

pub const WRITER: &str = "codex";

pub static READER: HistoryReader = HistoryReader { writer: WRITER, root, pieces, read };

fn root(h: &agent_slots::Home) -> Option<PathBuf> {
    super::own_files::root(h)
}

fn name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The first `session_meta` payload of a transcript (its first line, in practice); `{}` when it has none.
pub fn meta(transcript: &Path) -> Result<Py, String> {
    let bytes = std::fs::read(transcript).map_err(|e| e.to_string())?;
    // Read as far as the first session_meta line, as Python's line-by-line read does.
    let mut start = 0;
    while start < bytes.len() {
        let end = bytes[start..].iter().position(|b| *b == b'\n' || *b == b'\r').map(|i| start + i).unwrap_or(bytes.len());
        let line = std::str::from_utf8(&bytes[start..end]).map_err(|e| format!("not UTF-8 ({e})"))?;
        start = end + 1;
        if rows::py_blank(line) {
            continue;
        }
        let event = rows::loads(line)?;
        if get_or(&event, "type", &Py::None)?.is("session_meta") {
            let p = event.get("payload").cloned().unwrap_or(Py::None);
            return Ok(if p.truthy() { p } else { Py::Dict(Vec::new()) });
        }
    }
    Ok(Py::Dict(Vec::new()))
}

fn mentions_guardian(v: &Py) -> bool {
    match v {
        Py::Str(s) => s == "guardian",
        Py::Dict(d) => d.iter().any(|(k, x)| k == "guardian" || mentions_guardian(x)),
        _ => false,
    }
}

/// A guardian thread: `source` "guardian", or a sub-agent source naming it anywhere, or `thread_source`
/// "guardian_review".
pub fn is_guardian(meta: &Py) -> Result<bool, String> {
    Ok(mentions_guardian(get_or(meta, "source", &Py::None)?) || get_or(meta, "thread_source", &Py::None)?.is("guardian_review"))
}

/// A run started by a program (`codex exec`): an sdk-run, never narrated.
fn is_scripted(meta: &Py) -> Result<bool, String> {
    Ok(get_or(meta, "originator", &Py::None)?.is("codex_exec") || get_or(meta, "source", &Py::None)?.is("exec"))
}

/// A spawned thread's parent thread id, or `None` when it is not a spawned thread.
fn spawned_parent(meta: &Py) -> Result<Option<Py>, String> {
    let source = get_or(meta, "source", &Py::None)?;
    let marker = if source.is_dict() { source.get("subagent").unwrap_or(&Py::None) } else { &Py::None };
    if let Some(spawn @ Py::Dict(_)) = marker.get("thread_spawn") {
        for v in [spawn.get("parent_thread_id"), meta.get("parent_thread_id")].into_iter().flatten() {
            if v.truthy() {
                return Ok(Some(v.clone()));
            }
        }
        return Ok(Some(Py::Str(String::new())));
    }
    Ok(None)
}

fn sessions_of(transcript: &Path) -> Option<&Path> {
    transcript.ancestors().skip(1).find(|a| name(a) == "sessions")
}

fn session_id(transcript: &Path) -> Result<String, String> {
    let sessions = sessions_of(transcript).ok_or("Codex transcript needs an ancestor named sessions or explicit --session")?;
    let rel = py_with_suffix(transcript.strip_prefix(sessions).map_err(|e| e.to_string())?, "");
    Ok(rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("__"))
}

/// The id of the session whose file name ends in `thread` (the first, sorted), or "".
fn parent_id(transcript: &Path, thread: &Py) -> Result<String, String> {
    let Some(sessions) = sessions_of(transcript) else { return Ok(String::new()) };
    if !thread.truthy() {
        return Ok(String::new());
    }
    let suffix = format!("-{}.jsonl", thread.py_str()?);
    let found = all_under(sessions).into_iter().find(|p| {
        let n = name(p);
        n.len() >= "rollout-".len() + suffix.len() && n.starts_with("rollout-") && n.ends_with(&suffix)
    });
    found.map(|p| session_id(&p)).transpose().map(Option::unwrap_or_default)
}

/// Every transcript under `sessions`, but a guardian's.
pub fn pieces(root: &Path) -> Vec<Piece> {
    files_under(root, &|n: &str| n.ends_with(".jsonl"))
        .into_iter()
        .filter(|p| !meta(p).ok().map(|m| is_guardian(&m).unwrap_or(false)).unwrap_or(false))
        .map(|path| Piece { path, parent: None, side: false })
        .collect()
}

pub fn read(piece: &Piece) -> Result<Option<Document>, String> {
    let path = &piece.path;
    let meta = meta(path)?;
    if is_guardian(&meta)? {
        return Ok(None);
    }
    let thread = spawned_parent(&meta)?;
    let messages = messages(path)?;
    let mut forked_from = String::new();
    let (kind, parent) = if let Some(thread) = &thread {
        ("spawned-thread", parent_id(path, thread)?)
    } else if is_scripted(&meta)? {
        ("sdk-run", String::new())
    } else {
        let done = rows::read_text(path)?.contains("\"task_complete\"");
        (if done { "conversation" } else { "nothing-said" }, String::new())
    };
    if thread.is_none() {
        let from = get_or(&meta, "forked_from_id", &Py::None)?;
        if from.truthy() {
            forked_from = parent_id(path, from)?;
        }
    }
    let id = session_id(path)?;
    check_id(&id)?;
    Ok(Some(Document::Chat(Chat {
        id,
        writer: WRITER.into(),
        kind: kind.into(),
        parent,
        title: String::new(),
        project: String::new(),
        created: created(&messages),
        forked_from,
        messages,
    })))
}

const INJECTED: &[&str] = &[
    "environment_context",
    "turn_aborted",
    "codex_internal_context",
    "subagent_notification",
    "recommended_plugins",
    "permissions_instructions",
    "user_instructions",
];

/// `^<(environment_context|…)(?=\s|>)`.
fn injected(value: &str) -> bool {
    let Some(rest) = value.strip_prefix('<') else { return false };
    INJECTED.iter().any(|tag| rest.strip_prefix(tag).and_then(|r| r.chars().next()).is_some_and(|c| c == '>' || rows::py_space(c)))
}

/// The transcript's messages (`dt/hosts/codex.py`): the model's own response stream.
pub fn messages(transcript: &Path) -> Result<Vec<rows::Message>, String> {
    let mut m = Messages::default();
    let events = rows::read_events(transcript)?;
    let first_meta = match events.iter().find(|e| e.get("type").is_some_and(|t| t.is("session_meta"))) {
        Some(e) => e.get("payload").cloned().ok_or("KeyError: 'payload'")?,
        None => Py::Dict(Vec::new()),
    };
    if is_guardian(&first_meta)? {
        return Ok(Vec::new());
    }
    let unknown = Py::Str("unknown".into());
    let blank = Py::Str(String::new());
    let empty = Py::Dict(Vec::new());
    let no_list = Py::List(Vec::new());
    for e in &events {
        let typ = e.get("type").unwrap_or(&unknown);
        let p = e.get("payload").unwrap_or(&empty);
        let ts = e.get("timestamp").unwrap_or(&blank);
        if typ.is("event_msg") {
            continue;
        }
        if typ.is("session_meta") {
            let v = text(&mut m, get_or(p, "base_instructions", &blank)?)?;
            m.emit_s("system", "injected_context", v, ts, false)?;
        } else if typ.is("compacted") {
            let v = text(&mut m, get_or(p, "message", &blank)?)?;
            m.emit_s("system", "compaction_summary", v, ts, false)?;
        } else if typ.is("turn_context") {
            let cwd = get_or(p, "cwd", &blank)?.py_str()?;
            let date = get_or(p, "current_date", &blank)?.py_str()?;
            let sandbox = get_or(get_or(p, "sandbox_policy", &empty)?, "type", &blank)?.py_str()?;
            let v = text(&mut m, &Py::Str(format!("cwd={cwd} date={date} sandbox={sandbox}")))?;
            m.emit_s("meta", "turn_context", v, ts, false)?;
        } else if !typ.is("response_item") {
            let d = m.parts.dump(p)?;
            let v = text(&mut m, &Py::Str(rows::py_prefix(&d, 4000).into()))?;
            m.emit("meta", typ, v, ts, false)?;
        } else {
            let pt = get_or(p, "type", &unknown)?;
            if pt.is("message") {
                let role = get_or(p, "role", &blank)?;
                let content = get_or(p, "content", &no_list)?;
                if role.is("user") {
                    let parts = match content {
                        Py::Str(_) => vec![Py::Dict(vec![("type".into(), Py::Str("input_text".into())), ("text".into(), content.clone())])],
                        other => other.iter_py()?,
                    };
                    for part in &parts {
                        let value = text(&mut m, part)?;
                        if part.is_dict() && part.get("type").is_some_and(|t| t.is("input_image")) {
                            let v = if value.contains("sha256:") { value } else { String::new() };
                            let v = text(&mut m, &Py::Str(v))?;
                            m.emit_s("user", "message", v, ts, true)?;
                        } else if injected(&value) || value.starts_with("# AGENTS.md instructions") {
                            let v = text(&mut m, &Py::Str(value))?;
                            m.emit_s("system", "injected_context", v, ts, false)?;
                        } else if value.starts_with("<user_shell_command") {
                            let v = text(&mut m, &Py::Str(value))?;
                            m.emit_s("meta", "command", v, ts, false)?;
                        } else {
                            let v = text(&mut m, &Py::Str(value))?;
                            m.emit_s("user", "message", v, ts, false)?;
                        }
                    }
                } else {
                    let (rr, kind) = match role.as_str() {
                        Some("assistant") => ("assistant", "response".to_string()),
                        Some("developer") => ("system", "injected_context".to_string()),
                        _ => ("meta", format!("message:{}", role.py_str()?)),
                    };
                    let v = text(&mut m, content)?;
                    m.emit_s(rr, &kind, v, ts, false)?;
                }
            } else if pt.is("reasoning") {
                let v = text(&mut m, get_or(p, "summary", &no_list)?)?;
                m.emit_s("assistant", "thinking", v, ts, true)?;
            } else if pt.is("function_call") || pt.is("custom_tool_call") {
                let args = match p.get("arguments") {
                    Some(a) => a,
                    None => p.get("input").unwrap_or(&Py::None),
                };
                let name = get_or(p, "name", &blank)?;
                let value = if *args != Py::None && !args.is("") {
                    let Py::Str(name) = name else { return Err(format!("a tool call's name must be a string, not {}", rows::type_name(name))) };
                    let a = if let Py::Str(_) = args { text(&mut m, args)? } else { m.parts.dump(args)? };
                    Py::Str(format!("{name}: {a}"))
                } else {
                    name.clone()
                };
                let v = text(&mut m, &value)?;
                m.emit_s("assistant", "tool_call", v, ts, false)?;
            } else if pt.is("function_call_output") || pt.is("custom_tool_call_output") {
                let v = text(&mut m, get_or(p, "output", &blank)?)?;
                m.emit_s("tool", "result", v, ts, false)?;
            } else if pt.is("web_search_call") || pt.is("tool_search_call") {
                let queries = get_or(get_or(p, "action", &empty)?, "queries", &Py::None)?;
                let value = if *queries != Py::None { Py::Str(m.parts.dump(queries)?) } else { get_or(p, "arguments", &blank)?.clone() };
                let value = if let Py::Str(_) = value { value } else { Py::Str(m.parts.dump(&value)?) };
                let v = text(&mut m, &value)?;
                m.emit_s("assistant", "tool_call", v, ts, false)?;
            } else if pt.is("tool_search_output") {
                let d = m.parts.dump(get_or(p, "tools", &no_list)?)?;
                let v = text(&mut m, &Py::Str(rows::py_prefix(&d, 4000).into()))?;
                m.emit_s("tool", "result", v, ts, false)?;
            } else if pt.is("agent_message") {
                let v = text(&mut m, get_or(p, "content", &blank)?)?;
                m.emit("meta", pt, v, ts, false)?;
            } else {
                let d = m.parts.dump(p)?;
                let v = text(&mut m, &Py::Str(rows::py_prefix(&d, 4000).into()))?;
                m.emit("meta", pt, v, ts, false)?;
            }
        }
    }
    Ok(m.out)
}

/// A value as a message's text: its marker, a string itself, a list's parts on lines, a part's `text`, else its JSON.
fn text(m: &mut Messages, value: &Py) -> Result<String, String> {
    if let Some(marker) = m.parts.byte_marker(value)? {
        return Ok(marker);
    }
    match value {
        Py::Str(s) => Ok(s.clone()),
        Py::List(l) => Ok(l.iter().map(|p| text(m, p)).collect::<Result<Vec<_>, _>>()?.join("\n")),
        Py::Dict(_) => match value.get("text") {
            Some(t) => {
                let t = t.clone();
                text(m, &t)
            }
            None => m.parts.dump(value),
        },
        Py::None => Ok(String::new()),
        other => m.parts.dump(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("memory-reader-codex-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn fixture(dir: &Path, rel: &str, lines: &[&str]) -> PathBuf {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        p
    }

    fn chat(doc: Option<Document>) -> Chat {
        match doc.unwrap() {
            Document::Chat(c) => c,
            other => panic!("not a chat: {other:?}"),
        }
    }

    #[test]
    fn a_conversation_a_spawned_thread_and_a_guardian() {
        let root = tmp("family").join("sessions");
        let main = fixture(&root, "2026/01/02/rollout-2026-01-02T00-00-00-T1.jsonl", &[
            r#"{"timestamp":"2026-01-02T00:00:00Z","type":"session_meta","payload":{"id":"T1","base_instructions":"be good"}}"#,
            r#"{"timestamp":"2026-01-02T00:00:01Z","type":"turn_context","payload":{"cwd":"/w","current_date":"2026-01-02","sandbox_policy":{"type":"read-only"}}}"#,
            r#"{"timestamp":"2026-01-02T00:00:02Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>x</environment_context>"},{"type":"input_text","text":"hi"},{"type":"input_image","image_url":"data:image/png;base64,QUJD"}]}}"#,
            r#"{"timestamp":"2026-01-02T00:00:03Z","type":"event_msg","payload":{"type":"user_message","message":"hi"}}"#,
            r#"{"timestamp":"2026-01-02T00:00:04Z","type":"response_item","payload":{"type":"reasoning","summary":[]}}"#,
            r#"{"timestamp":"2026-01-02T00:00:05Z","type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"cmd\":\"ls\"}"}}"#,
            r#"{"timestamp":"2026-01-02T00:00:06Z","type":"response_item","payload":{"type":"function_call_output","output":"a b"}}"#,
            r#"{"timestamp":"2026-01-02T00:00:07Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}}"#,
            r#"{"timestamp":"2026-01-02T00:00:08Z","type":"event_msg","payload":{"type":"task_complete"}}"#,
        ]);
        let spawned = fixture(&root, "2026/01/02/rollout-2026-01-02T00-01-00-T2.jsonl", &[
            r#"{"timestamp":"2026-01-02T00:01:00Z","type":"session_meta","payload":{"id":"T2","source":{"subagent":{"thread_spawn":{"parent_thread_id":"T1"}}}}}"#,
        ]);
        fixture(&root, "2026/01/02/rollout-2026-01-02T00-02-00-T3.jsonl", &[
            r#"{"type":"session_meta","payload":{"id":"T3","source":{"subagent":{"other":"guardian"}}}}"#,
        ]);

        let found = pieces(&root);
        assert_eq!(found.iter().map(|p| p.path.clone()).collect::<Vec<_>>(), vec![main.clone(), spawned.clone()]);
        let c = chat(read(&found[0]).unwrap());
        assert_eq!((c.id.as_str(), c.kind.as_str(), c.created.as_str()), ("2026__01__02__rollout-2026-01-02T00-00-00-T1", "conversation", "2026-01-02T00:00:00Z"));
        let marker = format!("[image sha256:{}]", rows::sha256_hex(b"ABC"));
        let said: Vec<(&str, &str, &str)> = c.messages.iter().map(|m| (m.role.as_str(), m.kind.as_str(), m.text.as_str())).collect();
        assert_eq!(said, vec![
            ("system", "injected_context", "be good"),
            ("meta", "turn_context", "cwd=/w date=2026-01-02 sandbox=read-only"),
            ("system", "injected_context", "<environment_context>x</environment_context>"),
            ("user", "message", "hi"),
            ("user", "message", marker.as_str()),
            ("assistant", "thinking", ""),
            ("assistant", "tool_call", "shell: {\"cmd\":\"ls\"}"),
            ("tool", "result", "a b"),
            ("assistant", "response", "done"),
        ]);
        assert_eq!(c.messages[4].assets.len(), 1);

        let s = chat(read(&found[1]).unwrap());
        assert_eq!((s.kind.as_str(), s.parent.as_str(), s.messages.len()), ("spawned-thread", c.id.as_str(), 0));
        let g = Piece { path: root.join("2026/01/02/rollout-2026-01-02T00-02-00-T3.jsonl"), parent: None, side: false };
        assert_eq!(read(&g).unwrap(), None);
        std::fs::remove_dir_all(root.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_scripted_run_an_unfinished_one_and_a_cut_off_image() {
        let root = tmp("kinds").join("sessions");
        let exec = fixture(&root, "2026/01/03/rollout-a-E.jsonl", &[r#"{"type":"session_meta","payload":{"originator":"codex_exec"}}"#]);
        assert_eq!(chat(read(&Piece { path: exec, parent: None, side: false }).unwrap()).kind, "sdk-run");
        let quiet = fixture(&root, "2026/01/03/rollout-b-Q.jsonl", &[r#"{"type":"session_meta","payload":{}}"#]);
        assert_eq!(chat(read(&Piece { path: quiet, parent: None, side: false }).unwrap()).kind, "nothing-said");
        let cut = fixture(&root, "2026/01/03/rollout-c-C.jsonl", &[
            r#"{"type":"response_item","payload":{"type":"function_call_output","output":"data:image/png;base64,QUJ"}}"#,
        ]);
        assert!(read(&Piece { path: cut, parent: None, side: false }).is_err());
        std::fs::remove_dir_all(root.parent().unwrap()).unwrap();
    }
}
