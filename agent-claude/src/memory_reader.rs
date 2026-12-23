//! Claude Code's saved chats, read for memory: its exception ([`agent_slots::AgentDef::history_reader`]), moved out of
//! `dt` (`dt/hosts/claude_code.py`, `dt/hosts/__init__.py`, `dt/hosts/side.py`, `dt/disk.py`) with every id, kind and
//! row exactly as `dt` builds them today (proven by `checks/memory_readers_equal.py`).
//!
//! ```text
//!   <project>/<uuid>.jsonl                          conversation | sdk-run | nothing-said
//!   <project>/<uuid>/subagents/**/*.jsonl           sub-agent | compaction | side-question | workflow
//!   <project>/<uuid>/{tool-results,session-memory,workflows}/**, <project>/memory/**    side-file
//! ```
//!
//! An id is the path below the projects folder with `/` as `__` and `.jsonl` dropped (a side file keeps its whole
//! name); a child's parent is the session whose folder it is in.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use agent_slots::memory_rows::{
    self as rows, Chat, Document, HistoryReader, Messages, Piece, Py, check_id, created, files_under, get_or, py_stem,
    py_with_suffix,
};

pub const WRITER: &str = "claude-code";
const SIDE_FOLDERS: &[&str] = &["tool-results", "session-memory", "workflows"];

pub static READER: HistoryReader = HistoryReader { writer: WRITER, root, pieces, read };

fn root(h: &agent_slots::Home) -> Option<PathBuf> {
    super::own_files::root(h)
}

fn name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The `<uuid>` folder a child sits under (the parent of its nearest `subagents`).
fn session_folder(transcript: &Path) -> Option<&Path> {
    transcript.ancestors().skip(1).find(|a| name(a) == "subagents").and_then(|a| a.parent())
}

// ---- what is on disk (dt/disk.py) ---------------------------------------------------------------------------------

fn family(main: &Path, out: &mut Vec<Piece>) {
    let folder = py_with_suffix(main, "");
    if main.is_file() {
        out.push(Piece { path: main.to_path_buf(), parent: None, side: false });
    }
    for p in files_under(&folder.join("subagents"), &|n: &str| n.ends_with(".jsonl")) {
        let parent = session_folder(&p).map(|f| py_with_suffix(f, ".jsonl"));
        out.push(Piece { path: p, parent, side: false });
    }
    for f in SIDE_FOLDERS {
        out.extend(files_under(&folder.join(f), &|_: &str| true).into_iter().map(|path| Piece { path, parent: None, side: true }));
    }
}

/// Every piece under the projects folder: each session's transcript, children and side files (also of a session
/// whose transcript is gone), and each project's memory notes.
pub fn pieces(root: &Path) -> Vec<Piece> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else { return out };
    let mut projects: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    projects.sort();
    for project in projects {
        let Ok(entries) = std::fs::read_dir(&project) else { continue };
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.sort();
        let mains: Vec<&PathBuf> = children.iter().filter(|p| name(p).ends_with(".jsonl")).collect();
        let stems: HashSet<String> = mains.iter().map(|p| py_stem(p)).collect();
        for main in &mains {
            family(main, &mut out);
        }
        for folder in children.iter().filter(|p| p.is_dir() && !stems.contains(&name(p)) && name(p) != "memory") {
            family(&py_with_suffix(folder, ".jsonl"), &mut out);
        }
        out.extend(files_under(&project.join("memory"), &|_: &str| true).into_iter().map(|path| Piece { path, parent: None, side: true }));
    }
    out
}

// ---- ids (dt/hosts/__init__.py, side.py) --------------------------------------------------------------------------

fn session_id(transcript: &Path, parent: Option<&Path>) -> Result<String, String> {
    if let Some(folder) = session_folder(transcript) {
        let main = match parent {
            Some(p) => p.to_path_buf(),
            None => {
                let m = py_with_suffix(folder, ".jsonl");
                if !m.exists() {
                    return Err("sub-agent transcript needs its parent transcript path".into());
                }
                m
            }
        };
        let rel = transcript.strip_prefix(py_with_suffix(&main, "")).map_err(|e| e.to_string())?;
        let rel = py_with_suffix(rel, "");
        let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        return Ok(format!("{}__{}", session_id(&main, None)?, parts.join("__")));
    }
    let project = transcript.parent().map(name).unwrap_or_default();
    Ok(format!("{project}__{}", py_stem(transcript)))
}

/// (project folder, session folder) of a side file.
fn side_place(path: &Path) -> Option<(PathBuf, Option<PathBuf>)> {
    for a in path.ancestors().skip(1) {
        let n = name(a);
        if SIDE_FOLDERS.contains(&n.as_str()) && a.parent().map(name).as_deref() != Some("subagents") {
            let session = a.parent()?;
            return Some((session.parent()?.to_path_buf(), Some(session.to_path_buf())));
        }
        if n == "memory" {
            return Some((a.parent()?.to_path_buf(), None));
        }
    }
    None
}

fn side_ids(path: &Path) -> Result<(String, String), String> {
    let (project, session) = side_place(path).ok_or_else(|| format!("not a side file: {}", path.display()))?;
    let rel = path.strip_prefix(&project).map_err(|e| e.to_string())?;
    let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    let id = format!("{}__{}", name(&project), parts.join("__"));
    let parent = session.map(|s| format!("{}__{}", name(&project), name(&s))).unwrap_or_default();
    Ok((id, parent))
}

fn child_kind(transcript: &Path) -> &'static str {
    if let Some(folder) = session_folder(transcript)
        && transcript.strip_prefix(folder).map(|r| r.components().any(|c| c.as_os_str() == "workflows")).unwrap_or(false)
    {
        return "workflow";
    }
    let n = name(transcript);
    if n.starts_with("agent-acompact-") {
        "compaction"
    } else if n.starts_with("agent-aside_question-") {
        "side-question"
    } else {
        "sub-agent"
    }
}

fn entrypoint(transcript: &Path) -> Result<Py, String> {
    let text = rows::read_text(transcript)?;
    for line in text.split('\n') {
        if line.contains("\"entrypoint\"") {
            let Ok(v) = rows::loads(line) else { continue };
            let found = get_or(&v, "entrypoint", &Py::None)?;
            if found.truthy() {
                return Ok(found.clone());
            }
        }
    }
    Ok(Py::Str(String::new()))
}

// ---- one piece ----------------------------------------------------------------------------------------------------

pub fn read(piece: &Piece) -> Result<Option<Document>, String> {
    if piece.side {
        let (id, parent) = side_ids(&piece.path)?;
        check_id(&id)?;
        return Ok(Some(Document::SideFile { id, writer: WRITER.into(), parent, path: piece.path.clone() }));
    }
    let messages = messages(&piece.path)?;
    let (kind, parent) = match session_folder(&piece.path) {
        Some(folder) => {
            let main = piece.parent.clone().unwrap_or_else(|| py_with_suffix(folder, ".jsonl"));
            (child_kind(&piece.path), session_id(&main, None)?)
        }
        None => {
            let e = entrypoint(&piece.path)?;
            let kind = if e.is("sdk-py") || e.is("sdk-cli") {
                "sdk-run"
            } else if messages.iter().any(|m| m.role == "assistant") {
                "conversation"
            } else {
                "nothing-said"
            };
            (kind, String::new())
        }
    };
    let id = session_id(&piece.path, piece.parent.as_deref())?;
    check_id(&id)?;
    Ok(Some(Document::Chat(Chat {
        id,
        writer: WRITER.into(),
        kind: kind.into(),
        parent,
        title: String::new(),
        project: String::new(),
        created: created(&messages),
        forked_from: String::new(),
        messages,
    })))
}

/// The transcript's messages in append order (`dt/hosts/claude_code.py`): its event tree, a prompt's abandoned
/// branches (an earlier prompt under the same parent, edited and sent again) left out.
pub fn messages(transcript: &Path) -> Result<Vec<rows::Message>, String> {
    let mut m = Messages::default();
    let empty = Py::Dict(Vec::new());
    let blank = Py::Str(String::new());

    let mut events = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for event in rows::read_events(transcript)? {
        if let Some(uid) = event.get("uuid").filter(|u| **u != Py::None) {
            if !seen.insert(rows::dumps(uid)) {
                continue;
            }
        }
        events.push(event);
    }

    let key = |v: Option<&Py>| v.map(rows::dumps).unwrap_or_else(|| "null".into());
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    let mut prompts: Vec<(String, Vec<String>)> = Vec::new();
    for e in &events {
        let Some(uid) = e.get("uuid").filter(|u| **u != Py::None) else { continue };
        let uid = rows::dumps(uid);
        let parent = e.get("parentUuid");
        let pkey = key(parent);
        children.entry(pkey.clone()).or_default().push(uid.clone());
        let content = get_or(get_or(e, "message", &empty)?, "content", &Py::None)?;
        let parent_seen = parent.is_some_and(|p| *p != Py::None) && seen.contains(&pkey);
        if parent_seen
            && e.get("type").is_some_and(|t| t.is("user"))
            && !e.get("isMeta").is_some_and(Py::truthy)
            && content.as_str().is_some_and(|c| !c.is_empty() && !c.starts_with("<command-name>"))
        {
            match prompts.iter_mut().find(|(k, _)| *k == pkey) {
                Some((_, v)) => v.push(uid),
                None => prompts.push((pkey, vec![uid])),
            }
        }
    }
    let mut abandoned: HashSet<String> = HashSet::new();
    let mut pending: Vec<String> = prompts.iter().flat_map(|(_, s)| s[..s.len() - 1].to_vec()).collect();
    while let Some(uid) = pending.pop() {
        if abandoned.insert(uid.clone()) {
            pending.extend(children.get(&uid).cloned().unwrap_or_default());
        }
    }

    for e in &events {
        if let Some(uid) = e.get("uuid").filter(|u| **u != Py::None)
            && abandoned.contains(&rows::dumps(uid))
        {
            continue;
        }
        let unknown = Py::Str("unknown".into());
        let typ = e.get("type").unwrap_or(&unknown);
        let ts = e.get("timestamp").unwrap_or(&blank);
        let content = get_or(get_or(e, "message", &empty)?, "content", &blank)?;
        if typ.is("ai-title") || typ.is("custom-title") {
            continue;
        }
        if typ.is("user") && let Py::Str(c) = content {
            let (mut role, mut kind) = ("user", "message");
            if c.starts_with("<command-name>") {
                (role, kind) = ("meta", "command");
            }
            if e.get("isMeta").is_some_and(Py::truthy) {
                (role, kind) = ("system", "injected_context");
            }
            if e.get("isCompactSummary").is_some_and(Py::truthy) {
                (role, kind) = ("system", "compaction_summary");
            }
            let v = text(&mut m, content)?;
            m.emit_s(role, kind, v, ts, false)?;
        } else if typ.is("user") || typ.is("assistant") {
            let user = typ.is("user");
            let is_meta = e.get("isMeta").is_some_and(Py::truthy);
            for p in content.iter_py()? {
                if let Py::Str(_) = p {
                    let v = text(&mut m, &p)?;
                    m.emit_s(if user { "user" } else { "assistant" }, if user { "message" } else { "response" }, v, ts, false)?;
                    continue;
                }
                let pt = get_or(&p, "type", &unknown)?.clone();
                let marker = m.parts.byte_marker(&p)?;
                let or = |marker: &Option<String>, v: &Py| marker.clone().map(Py::Str).unwrap_or_else(|| v.clone());
                if user && pt.is("text") {
                    let v = text(&mut m, &or(&marker, get_or(&p, "text", &blank)?))?;
                    m.emit_s(if is_meta { "system" } else { "user" }, if is_meta { "injected_context" } else { "message" }, v, ts, false)?;
                } else if user && pt.is("tool_result") {
                    let v = text(&mut m, &or(&marker, get_or(&p, "content", &blank)?))?;
                    m.emit_s("tool", "result", v, ts, false)?;
                } else if user && pt.is("image") {
                    let v = text(&mut m, &Py::Str(marker.unwrap_or_default()))?;
                    m.emit_s("user", "message", v, ts, true)?;
                } else if !user && (pt.is("thinking") || pt.is("text")) {
                    let field = pt.as_str().unwrap();
                    let v = text(&mut m, &or(&marker, get_or(&p, field, &blank)?))?;
                    m.emit_s("assistant", if field == "thinking" { "thinking" } else { "response" }, v, ts, false)?;
                } else if !user && pt.is("tool_use") {
                    let v = match marker {
                        Some(mk) => mk,
                        None => {
                            let name = get_or(&p, "name", &blank)?.py_str()?;
                            let input = m.parts.dump(get_or(&p, "input", &empty)?)?;
                            format!("{name}: {input}")
                        }
                    };
                    let v = text(&mut m, &Py::Str(v))?;
                    m.emit_s("assistant", "tool_call", v, ts, false)?;
                } else {
                    let v = match marker {
                        Some(mk) => mk,
                        None => m.parts.dump(&p)?,
                    };
                    let v = text(&mut m, &Py::Str(v))?;
                    m.emit("meta", &pt, v, ts, false)?;
                }
            }
        } else if typ.is("system") {
            let sys = Py::Str("system".into());
            let subtype = e.get("subtype").unwrap_or(&sys);
            let (role, kind) = match subtype.as_str() {
                Some("compact_boundary") => ("system", Py::Str("compaction_summary".into())),
                Some("memory_saved") => ("system", Py::Str("memory".into())),
                Some("local_command") => ("meta", Py::Str("command".into())),
                _ => ("meta", subtype.clone()),
            };
            let mut value = match e.get("content") {
                Some(v) => v.clone(),
                None => e.get("text").cloned().unwrap_or(Py::Str(String::new())),
            };
            if subtype.is("compact_boundary") && !value.truthy() {
                value = Py::Str("Conversation compacted".into());
            }
            let v = text(&mut m, &value)?;
            m.emit(role, &kind, v, ts, false)?;
        } else if typ.is("attachment") {
            let v = get_or(get_or(e, "attachment", &empty)?, "content", &blank)?.clone();
            let v = text(&mut m, &v)?;
            m.emit_s("system", "injected_context", v, ts, false)?;
        } else {
            let d = m.parts.dump(e)?;
            let v = text(&mut m, &Py::Str(rows::py_prefix(&d, 4000).to_string()))?;
            m.emit("meta", typ, v, ts, false)?;
        }
    }
    Ok(m.out)
}

/// A value as a message's text: its marker, a string itself, a list's parts on lines, a text part's text, else its
/// JSON.
fn text(m: &mut Messages, value: &Py) -> Result<String, String> {
    if let Some(marker) = m.parts.byte_marker(value)? {
        return Ok(marker);
    }
    match value {
        Py::Str(s) => Ok(s.clone()),
        Py::List(l) => Ok(l.iter().map(|p| text(m, p)).collect::<Result<Vec<_>, _>>()?.join("\n")),
        Py::Dict(_) if value.get("type").is_some_and(|t| t.is("text")) => {
            let t = value.get("text").cloned().unwrap_or(Py::Str(String::new()));
            text(m, &t)
        }
        Py::None => Ok(String::new()),
        other => m.parts.dump(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(dir: &Path, rel: &str, lines: &[&str]) -> PathBuf {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        p
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("memory-reader-claude-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn chat(doc: Option<Document>) -> Chat {
        match doc.unwrap() {
            Document::Chat(c) => c,
            other => panic!("not a chat: {other:?}"),
        }
    }

    #[test]
    fn a_conversation_its_children_and_side_files() {
        let root = tmp("family");
        let main = fixture(&root, "-proj/s1.jsonl", &[
            r#"{"type":"user","uuid":"a","parentUuid":null,"timestamp":"2026-01-01T00:00:02Z","message":{"role":"user","content":"hello"}}"#,
            r#"{"type":"assistant","uuid":"b","parentUuid":"a","timestamp":"2026-01-01T00:00:03Z","message":{"content":[{"type":"thinking","thinking":"hm"},{"type":"text","text":"hi"},{"type":"tool_use","name":"Read","input":{"path":"x","n":1.0}}]}}"#,
            r#"{"type":"user","uuid":"c","parentUuid":"b","timestamp":"2026-01-01T00:00:04Z","message":{"content":[{"type":"tool_result","content":[{"type":"text","text":"ok"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"QUJD"}}]}]}}"#,
            r#"{"type":"ai-title","title":"t"}"#,
            r#"{"type":"system","subtype":"compact_boundary","timestamp":"2026-01-01T00:00:01Z"}"#,
            r#"{"type":"weird","x":[1e-05]}"#,
        ]);
        fixture(&root, "-proj/s1/subagents/agent-acompact-1.jsonl", &[r#"{"type":"user","message":{"content":"sum"}}"#]);
        fixture(&root, "-proj/s1/subagents/agent-x.jsonl", &[r#"{"type":"user","message":{"content":"go"}}"#]);
        fixture(&root, "-proj/s1/tool-results/t.txt", &["spilled"]);
        fixture(&root, "-proj/memory/note.md", &["note"]);

        let found = pieces(&root);
        assert_eq!(found.len(), 5, "{found:?}");
        let c = chat(read(&found.iter().find(|p| p.path == main).unwrap().clone()).unwrap());
        assert_eq!((c.id.as_str(), c.kind.as_str(), c.created.as_str()), ("-proj__s1", "conversation", "2026-01-01T00:00:01Z"));
        let said: Vec<(&str, &str, &str)> = c.messages.iter().map(|m| (m.role.as_str(), m.kind.as_str(), m.text.as_str())).collect();
        let marker = format!("[image sha256:{}]", rows::sha256_hex(b"ABC"));
        assert_eq!(said, vec![
            ("user", "message", "hello"),
            ("assistant", "thinking", "hm"),
            ("assistant", "response", "hi"),
            ("assistant", "tool_call", "Read: {\"path\": \"x\", \"n\": 1.0}"),
            ("tool", "result", &*format!("ok\n{marker}")),
            ("system", "compaction_summary", "Conversation compacted"),
            ("meta", "weird", "{\"type\": \"weird\", \"x\": [1e-05]}"),
        ]);
        assert_eq!(c.messages[4].assets.len(), 1);
        let line = Document::Chat(c.clone()).to_line();
        assert!(line.contains(&format!(r#""assets":[{{"data_b64":"QUJD","kind":"image","marker":"{marker}","mime":"image/png"}}]"#)), "{line}");
        assert!(line.contains(r#"{"assets":[],"kind":"message","role":"user","text":"hello""#), "{line}");

        let kids: Vec<Chat> = found.iter().filter(|p| p.parent.is_some()).map(|p| chat(read(p).unwrap())).collect();
        assert_eq!(kids.iter().map(|k| (k.id.as_str(), k.kind.as_str(), k.parent.as_str())).collect::<Vec<_>>(), vec![
            ("-proj__s1__subagents__agent-acompact-1", "compaction", "-proj__s1"),
            ("-proj__s1__subagents__agent-x", "sub-agent", "-proj__s1"),
        ]);
        let sides: Vec<String> = found.iter().filter(|p| p.side).map(|p| read(p).unwrap().unwrap().to_line()).collect();
        assert!(sides[0].contains(r#""id":"-proj__s1__tool-results__t.txt""#) && sides[0].contains(r#""parent":"-proj__s1""#));
        assert!(sides[1].contains(r#""id":"-proj__memory__note.md""#) && sides[1].contains(r#""parent":"""#));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_edited_prompt_drops_its_old_branch_and_sdk_and_silent_runs() {
        let root = tmp("branch");
        let p = fixture(&root, "-p/s.jsonl", &[
            r#"{"type":"user","uuid":"r","parentUuid":null,"message":{"content":"start"}}"#,
            r#"{"type":"assistant","uuid":"a","parentUuid":"r","message":{"content":[{"type":"text","text":"ok"}]}}"#,
            r#"{"type":"user","uuid":"p1","parentUuid":"a","message":{"content":"first try"}}"#,
            r#"{"type":"assistant","uuid":"x","parentUuid":"p1","message":{"content":[{"type":"text","text":"old answer"}]}}"#,
            r#"{"type":"user","uuid":"p2","parentUuid":"a","message":{"content":"second try"}}"#,
        ]);
        let c = chat(read(&Piece { path: p, parent: None, side: false }).unwrap());
        assert_eq!(c.messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), vec!["start", "ok", "second try"]);

        let sdk = fixture(&root, "-p/k.jsonl", &[r#"{"type":"user","entrypoint":"sdk-cli","message":{"content":"x"}}"#, r#"{"type":"assistant","message":{"content":[{"type":"text","text":"y"}]}}"#]);
        assert_eq!(chat(read(&Piece { path: sdk, parent: None, side: false }).unwrap()).kind, "sdk-run");
        let quiet = fixture(&root, "-p/q.jsonl", &[r#"{"type":"user","message":{"content":"x"}}"#]);
        assert_eq!(chat(read(&Piece { path: quiet, parent: None, side: false }).unwrap()).kind, "nothing-said");
        std::fs::remove_dir_all(root).unwrap();
    }
}
