//! A chat's title is set once.
//!
//! What a chat shows: his name for it (`name`) if he gave one, else its title. The title starts as a
//! placeholder, its first message (the host's, shortened, until the agent says anything; then the agent's
//! own fallback, codex-acp's being the thread's first message), and is replaced by the agent's first real
//! title. After that no title from the agent changes it, whichever agent and whatever the reason: a rewind
//! goes on in a new conversation of the agent's, which titles itself after the message rewound to (
//! "Plan live streaming setup" became "Create compact GW logo"). Only his rename changes what is shown.
//!
//! A placeholder is a title that is one of his messages in the chat's own record (whitespace collapsed, its
//! first line, or a prefix of either cut with "…"); that is how the agents and the host make them, and how
//! a real title is told from one. `HostState::set_title` applies the rule; [`repair`] puts back, once at
//! start, a chat retitled before the rule.

use std::{
    io::BufRead,
    path::{Path, PathBuf},
};

use wire::SessionEntry;

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `title` is a placeholder made from one of `messages` (his messages in the chat, in order).
pub fn is_placeholder(title: &str, messages: &[String]) -> bool {
    let t = collapse(title);
    if t.is_empty() {
        return true;
    }
    let cut = t.strip_suffix('…').map(|p| p.trim_end().to_owned());
    messages.iter().any(|m| {
        let whole = collapse(m);
        let first = collapse(m.lines().find(|l| !l.trim().is_empty()).unwrap_or(""));
        match &cut {
            Some(p) => !p.is_empty() && (whole.starts_with(p.as_str()) || first.starts_with(p.as_str())),
            None => whole == t || first == t,
        }
    })
}

/// What a record holds that the rule needs: his messages (each text block, and each run of them joined) and
/// the agent's titles, in order. Only lines naming either are parsed.
pub struct Read {
    pub messages: Vec<String>,
    pub titles: Vec<String>,
}

pub fn read(record: &Path) -> Read {
    let mut out = Read { messages: vec![], titles: vec![] };
    let Ok(f) = std::fs::File::open(record) else { return out };
    let mut open: Option<Vec<String>> = None;
    for line in std::io::BufReader::new(f).lines() {
        let Ok(line) = line else { break };
        let user = line.contains("\"user_message_chunk\"");
        if !user {
            if let Some(m) = open.take() {
                out.messages.push(m.join(" "));
            }
            if !line.contains("\"session_info_update\"") || !line.contains("\"title\"") {
                continue;
            }
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
        let Some(u) = v.pointer("/update/update") else { continue };
        match u.get("sessionUpdate").and_then(|k| k.as_str()) {
            Some("user_message_chunk") => {
                let m = open.get_or_insert_with(Vec::new);
                if let Some(t) = u.pointer("/content/text").and_then(|t| t.as_str()) {
                    m.push(t.to_owned());
                    // Each block on its own too: two messages recorded back to back are read as both.
                    out.messages.push(t.to_owned());
                }
            }
            Some("session_info_update") => {
                if let Some(t) = u.get("title").and_then(|t| t.as_str()) {
                    out.titles.push(t.to_owned());
                }
            }
            _ => {}
        }
    }
    if let Some(m) = open.take() {
        out.messages.push(m.join(" "));
    }
    out
}

/// The agent's first real title in a record: its first title that is not a placeholder.
pub fn first_real(r: &Read) -> Option<&str> {
    r.titles.iter().map(String::as_str).find(|t| !is_placeholder(t, &r.messages))
}

/// The one-time repair at start: every chat he has not named whose title is not its agent's first real
/// title (its own record's) gets that title back. Logged per chat (id, from, to); run once (`marker`
/// written after the list is), and changing nothing when run again. Names and forks' names are never
/// touched. Returns the chats it changed.
pub fn repair(list: &mut [SessionEntry], record: impl Fn(&str) -> PathBuf, marker: &Path) -> Vec<(String, Option<String>, String)> {
    if marker.exists() {
        return vec![];
    }
    let mut changed = vec![];
    for e in list.iter_mut().filter(|e| e.name.is_none()) {
        let r = read(&record(e.session_id.0.as_ref()));
        let Some(first) = first_real(&r) else { continue };
        if e.title.as_deref() != Some(first) {
            eprintln!("titles: repaired {}: {:?} -> {:?}", e.session_id.0, e.title, first);
            changed.push((e.session_id.0.to_string(), e.title.clone(), first.to_owned()));
            e.title = Some(first.to_owned());
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn placeholders_are_his_messages() {
        let said = m(&["ok.. need to get rolling  with some live streaming.\nhelp me plan it.", "can you try the round logo"]);
        // codex-acp's fallback: the whole message, whitespace collapsed.
        assert!(is_placeholder("ok.. need to get rolling with some live streaming. help me plan it.", &said));
        // The host's: the first line, cut at 60 with "…".
        assert!(is_placeholder("ok.. need to get rolling  with some live…", &said));
        assert!(is_placeholder("ok.. need to get rolling  with some live streaming.", &said));
        // A later message (an agent that titled late, or a rewind's new conversation).
        assert!(is_placeholder("can you try the round logo", &said));
        assert!(is_placeholder("", &said));
        assert!(!is_placeholder("Plan live streaming setup", &said));
        assert!(!is_placeholder("…", &said));
    }

    #[test]
    fn the_first_real_title() {
        let r = Read {
            messages: m(&["ok go", "make a logo"]),
            titles: m(&["ok go", "Plan it", "make a logo", "Create a logo"]),
        };
        assert_eq!(first_real(&r), Some("Plan it"));
        let none = Read { messages: m(&["hi"]), titles: m(&["hi"]) };
        assert_eq!(first_real(&none), None);
    }
}
