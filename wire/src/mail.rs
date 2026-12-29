//! Mail run by the Gateway Service: what the page and the Gateway Service say
//! about mailboxes, the mail in them, and the permissions gate.
//!
//! The carrier in 0.1 is the mailbox folder (its shape is the messaging session's): a `to-<name>/` folder per
//! mailbox, one file per message named `YYYYMMDD-HHMM-<from>-<slug>.md`, six header lines (from, to, type,
//! re, needs-reply, touches), then the words; `done/` for handled mail.

use serde::{Deserialize, Serialize};

/// A message's six header lines. A line that is missing is empty.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailHeader {
    pub from: String,
    pub to: String,
    /// `type:` (request, answer, info, heads-up, claim, release).
    pub kind: String,
    pub re: String,
    pub needs_reply: String,
    pub touches: String,
}

impl MailHeader {
    /// The header lines and the words after them. A file without a header is all words.
    pub fn parse(text: &str) -> (Self, String) {
        let mut h = MailHeader::default();
        let mut rest = 0usize;
        let mut seen = 0;
        for line in text.split_inclusive('\n') {
            let t = line.trim();
            let Some((k, v)) = t.split_once(':') else { break };
            let v = v.trim().to_owned();
            match k.trim().to_ascii_lowercase().as_str() {
                "from" => h.from = v,
                "to" => h.to = v,
                "type" => h.kind = v,
                "re" => h.re = v,
                "needs-reply" => h.needs_reply = v,
                "touches" => h.touches = v,
                _ => break,
            }
            seen += 1;
            rest += line.len();
        }
        if seen == 0 {
            return (h, text.trim().to_owned());
        }
        (h, text[rest..].trim().to_owned())
    }

    /// The header as it is written in the file.
    pub fn lines(&self) -> String {
        format!(
            "from: {}\nto: {}\ntype: {}\nre: {}\nneeds-reply: {}\ntouches: {}",
            self.from, self.to, self.kind, self.re, self.needs_reply, self.touches
        )
    }

    /// Whether it asks for a reply (`needs-reply: yes`).
    pub fn needs_reply(&self) -> bool {
        self.needs_reply.eq_ignore_ascii_case("yes")
    }
}

/// One delivered message, as its card in the thread draws it (`_meta.agentChatMail` on the chunk the
/// Gateway Service records; also the chip's in the queue).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailMeta {
    /// The mailbox it came to (the name it was sent to: the current one or an old one).
    pub mailbox: String,
    /// Its file's name.
    pub file: String,
    /// Its file's path where the agent can read it.
    pub path: String,
    pub header: MailHeader,
    pub words: String,
    /// The sender's project, when its chat has one (its name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The sending chat, when a chat holds the sender's mailbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_chat: Option<String>,
}

/// Where a chat's mailbox stands, for its mail button.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailboxInfo {
    pub name: String,
    pub session_id: String,
    /// Earlier names: mail sent to them still reaches this chat.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// Mail let through and waiting to go in: queued for the turn's end, or waiting for the chat's
    /// project to open or the chat to be restored.
    pub waiting: u32,
    /// Mail held for the owner by the gate.
    pub held: u32,
}

/// One grant: two projects may hear each other, both ways (the user's click in the mail view).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailGrant {
    pub id: String,
    pub a: String,
    pub b: String,
    pub at: String,
}

/// One message the gate holds for the owner.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeldMail {
    pub id: String,
    /// The receiving mailbox (as it was sent to) and the chat holding it.
    pub mailbox: String,
    pub session_id: String,
    pub file: String,
    pub path: String,
    pub header: MailHeader,
    pub words: String,
    /// The sender's project (its id), when its chat is in one: the project a Grant would grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_project: Option<String>,
    /// Why it is held, in plain words ("The Omni-Creator · not granted with Pioneer chat").
    pub why: String,
    pub at: String,
}

/// A message with nobody to return it to or reply to (`mail-signed-by-its-mailbox`): its `from:` names no mailbox,
/// or it has none. Listed in the mail view until the owner dismisses it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoSenderMail {
    /// Its place in the folder (`to-<name>/<file>`): what Dismiss names.
    pub key: String,
    pub file: String,
    pub path: String,
    pub header: MailHeader,
    pub words: String,
    /// Why nobody can be answered, in plain words.
    pub why: String,
}

/// Everything about mail every page shares (`host/mail_state`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailState {
    /// Whether this instance delivers into chats (production does; test never does).
    pub delivers: bool,
    /// Why it does not, when it does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_not: Option<String>,
    /// The mailbox folder, and where that came from.
    pub folder: String,
    pub folder_from: String,
    pub mailboxes: Vec<MailboxInfo>,
    pub grants: Vec<MailGrant>,
    pub held: Vec<HeldMail>,
    /// Mail with nobody to return it to, not dismissed. Empty with `mail-signed-by-its-mailbox` off.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub no_sender: Vec<NoSenderMail>,
    /// The ledger's revision: changes with any mail's state or reason, so an open mail view lists again
    /// (a start that failed changed only the reason, and the In list kept "waiting for this turn").
    #[serde(default)]
    pub ledger_rev: u64,
}

impl MailState {
    pub fn of_chat(&self, session_id: &str) -> Option<&MailboxInfo> {
        self.mailboxes.iter().find(|m| m.session_id == session_id)
    }
}

/// One line of the mail view's In or Out.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailItem {
    pub file: String,
    pub path: String,
    /// The sender (In) or the receiver (Out).
    pub who: String,
    pub kind: String,
    /// When, from the file's name (else its time), ms since the epoch.
    pub at: u64,
    pub first_line: String,
    /// Where it stands: "waiting for this turn", "in this turn", "answered", "read", "held for you",
    /// "waiting: project not open", "waiting: archived", "before the mailbox", "waiting", "a reply came".
    pub status: String,
}

/// The mail view's In and Out for one chat's mailbox (`host/mail` op `list`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailList {
    pub inbox: Vec<MailItem>,
    pub outbox: Vec<MailItem>,
}

/// `host/mail` (a request): one thing asked of the mail. Grants, deliveries and refusals are taken only
/// from a page the Editor rendered (the owner's real click); a script's are refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum MailOp {
    /// Give the chat a mailbox with this name.
    Create { session_id: String, name: String },
    /// Rename the chat's mailbox; the old name keeps reaching it.
    Rename { session_id: String, name: String },
    /// The chat's In and Out.
    List { session_id: String },
    /// Grant: the held message's sender's project with its receiver's (`held_id`), or `project` with
    /// the chat's own (`session_id`).
    Grant {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        held_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
    /// Take a grant back.
    TakeBack { grant_id: String },
    /// Deliver this one held message only.
    Deliver { held_id: String },
    /// Refuse a held message: the sending chat gets a short mail back.
    Refuse { held_id: String },
    /// A message's whole text (a click on its line in the view).
    Read { path: String },
    /// Take a message off the list of mail with nobody to return it to, for good (its `key`).
    Dismiss { key: String },
}

/// Reserved mailbox names that may never be claimed as a mailbox handle or alias.
pub const RESERVED_MAILBOX_NAMES: &[&str] = &[
    "done",
    "archived",
    "mailboxes",
    "roster",
    "all",
    "system",
    "none",
];

/// A mailbox name: lower-case letters, digits and `-`, starting with a letter or digit, at most 40,
/// and not `done` (the archive folder). Backward-compatible for reading/managing existing mailboxes.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name != "done"
        && !name.starts_with('-')
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Stricter check for claiming a brand-new mailbox handle or alias: also excludes reserved system
/// names (`archived`, `mailboxes`, `roster`, `all`, `system`, `none`) and the `to-` folder prefix.
pub fn valid_new_name(name: &str) -> bool {
    valid_name(name) && !RESERVED_MAILBOX_NAMES.contains(&name) && !name.starts_with("to-")
}

/// The name the dialog offers for a chat: its name in lower case, words joined by `-`.
pub fn name_for(chat: &str) -> String {
    let mut s = String::new();
    for c in chat.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            s.push(c);
        } else if !s.is_empty() && !s.ends_with('-') {
            s.push('-');
        }
    }
    let s: String = s.trim_end_matches('-').chars().take(40).collect();
    s.trim_end_matches('-').to_owned()
}

/// When a message was written, from its file's name (`YYYYMMDD-HHMM-…`), as ms since the epoch, in UTC
/// as written (the page shows it as is).
pub fn file_time(file: &str) -> Option<(u32, u32, u32, u32, u32)> {
    let b = file.as_bytes();
    if b.len() < 13 || b[8] != b'-' || !b[..8].iter().all(u8::is_ascii_digit) || !b[9..13].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let n = |r: std::ops::Range<usize>| file[r].parse::<u32>().ok();
    Some((n(0..4)?, n(4..6)?, n(6..8)?, n(9..11)?, n(11..13)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_parses_into_its_header_and_words() {
        let (h, w) = MailHeader::parse("from: packaging\nto: core\ntype: request\nre: -\nneeds-reply: yes\ntouches: settings\n\nPlease add a setting.\nThanks.\n");
        assert_eq!(h.from, "packaging");
        assert_eq!(h.kind, "request");
        assert!(h.needs_reply());
        assert_eq!(w, "Please add a setting.\nThanks.");
        let (h, w) = MailHeader::parse("just words\n");
        assert_eq!(h, MailHeader::default());
        assert_eq!(w, "just words");
    }

    #[test]
    fn names() {
        assert_eq!(name_for("Release archive"), "release-archive");
        assert_eq!(name_for("  Fix: the (big) one!  "), "fix-the-big-one");
        assert!(valid_name("core") && valid_name("a-sender") && !valid_name("done") && !valid_name("Core") && !valid_name("-x") && !valid_name(""));
        for reserved in ["done", "archived", "mailboxes", "roster", "all", "system", "none", "to-foo", ".hidden"] {
            assert!(!valid_new_name(reserved), "reserved new mailbox name '{reserved}' must be rejected");
        }
        assert!(valid_new_name("core") && valid_new_name("a-sender"));
        assert_eq!(file_time("20261112-1840-packaging-x.md"), Some((2026, 11, 12, 18, 40)));
        assert_eq!(file_time("notes.md"), None);
    }

    #[test]
    fn an_op_reads_as_the_page_sends_it() {
        let op: MailOp = serde_json::from_value(serde_json::json!({"op": "deliver", "heldId": "h1"})).unwrap();
        assert_eq!(op, MailOp::Deliver { held_id: "h1".into() });
        let op: MailOp = serde_json::from_value(serde_json::json!({"op": "create", "sessionId": "s", "name": "n"})).unwrap();
        assert_eq!(op, MailOp::Create { session_id: "s".into(), name: "n".into() });
    }
}
