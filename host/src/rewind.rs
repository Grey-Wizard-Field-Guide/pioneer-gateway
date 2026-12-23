//! Rewind a chat: the chat goes on, in place, from one of the person's earlier
//! messages, as Claude.ai, ChatGPT and Codex's Esc Esc do. The rules that are the same for every agent;
//! how an agent names the point its fork ends at is its own (its entry's `rewind` slot, `agent/mod.rs`),
//! and the host keeps the chat's entry (`HostState::rewind`).
//!
//! - **Underneath:** the agent forks the chat's conversation from just before that message
//!   (`session/fork` with `_meta.jetbrains.air.fork`), and the fork becomes the chat's continuation: the
//!   chat keeps its id, row, name, place and panes; its entry's `agent_session` names the fork, and what
//!   the host asks its agent goes there (`agents::Alias`).
//! - **What came after** is the chat's earlier branch (`SessionEntry.branches`): its agent's session as it
//!   was (never deleted), and the host's record of the whole chat then, `<chat>~<n>`, read only.
//! - **The memory** gets both as any conversation: the earlier branch is sent when the chat is rewound,
//!   the continuation at its turns' ends (never held back; the store fingerprints what it holds).
//! - Nothing is sent to the agent's model: the page sends the message itself once the chat is rewound.

use agent_client_protocol_schema::v1::{ContentBlock, SessionUpdate, StopReason};
use serde_json::{Value, json};
use wire::HistoryEvent;

use crate::agent::RewindPoint;

fn is_user(e: &HistoryEvent) -> bool {
    e.update.as_ref().is_some_and(|n| matches!(n.update, SessionUpdate::UserMessageChunk(_)) && !wire::mid_turn_of(n))
}

/// The events of the chat's record before the person's message numbered `seq`, if that is where one
/// of the person's messages starts (not one told mid-turn).
fn before(events: &[HistoryEvent], seq: u64) -> Result<&[HistoryEvent], String> {
    let i = events.iter().position(|e| e.seq == seq).ok_or("that message is not in the chat's record")?;
    if !is_user(&events[i]) || (i > 0 && is_user(&events[i - 1])) {
        return Err("a chat is rewound to one of your messages".into());
    }
    Ok(&events[..i])
}

/// Where each turn starts among `events` (the person's message that began it), with how it ended.
fn turns(events: &[HistoryEvent]) -> Vec<Option<StopReason>> {
    let mut out: Vec<Option<StopReason>> = Vec::new();
    for (i, e) in events.iter().enumerate() {
        if is_user(e) && (i == 0 || !is_user(&events[i - 1])) {
            out.push(None);
        } else if let (Some(r), Some(last)) = (e.turn_end, out.last_mut()) {
            last.get_or_insert(r);
        }
    }
    out
}

/// The fork point for rewinding to the person's message numbered `seq`: the `_meta.jetbrains.air.fork`
/// object the agent reads (`version: 1`, `messageId`), or `None` when nothing came before it (the first
/// message: the chat goes on in a new session). `Err` says why it can't be rewound there.
pub fn fork_point(events: &[HistoryEvent], seq: u64, point: RewindPoint) -> Result<Option<Value>, String> {
    let earlier = before(events, seq)?;
    match point {
        RewindPoint::LastMessageBefore => {
            let id = earlier.iter().rev().find_map(|e| match e.update.as_ref().map(|n| &n.update) {
                Some(SessionUpdate::AgentMessageChunk(c) | SessionUpdate::AgentThoughtChunk(c)) => c.message_id.as_ref().map(|m| m.0.to_string()),
                _ => None,
            });
            match id {
                Some(id) => {
                    let mut point = json!({ "version": 1, "messageId": id });
                    // Also the message by its words, as both adapters take it when an id isn't in the
                    // conversation they read back: the SHA-256 of the agent's last message's text, and
                    // which one of the messages with those words it is (1 = the first).
                    if let Some((text, occurrence)) = last_message_words(earlier) {
                        point["messageFingerprint"] = json!(fingerprint(&text));
                        point["messageOccurrence"] = json!(occurrence);
                    }
                    Ok(Some(point))
                }
                None if turns(earlier).is_empty() => Ok(None),
                None => Err("its agent's messages before that one carry no ids in this chat's record (they were said before the chat recorded them), so its agent can't be told where to go back to".into()),
            }
        }
        RewindPoint::TurnsBefore => {
            // The turns its agent kept: those that ended (a stopped or failed turn is not kept).
            let kept = turns(earlier).into_iter().filter(|r| matches!(r, Some(StopReason::EndTurn | StopReason::MaxTokens | StopReason::Refusal))).count();
            Ok(Some(json!({ "version": 1, "messageId": format!("turn:{kept}") })))
        }
    }
}

/// The agent's words, message by message (by `messageId`, in order), among `events`.
fn agent_messages(events: &[HistoryEvent]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for e in events {
        if let Some(SessionUpdate::AgentMessageChunk(c)) = e.update.as_ref().map(|n| &n.update) {
            let (Some(id), ContentBlock::Text(t)) = (c.message_id.as_ref(), &c.content) else { continue };
            match out.iter_mut().rev().find(|(i, _)| i.as_str() == id.0.as_ref()) {
                Some((_, text)) => text.push_str(&t.text),
                None => out.push((id.0.to_string(), t.text.clone())),
            }
        }
    }
    out
}

/// The agent's last message before (its words), and which one of the messages with the same words it is.
fn last_message_words(earlier: &[HistoryEvent]) -> Option<(String, usize)> {
    let all = agent_messages(earlier);
    let (_, text) = all.last()?.clone();
    let occurrence = all.iter().filter(|(_, t)| *t == text).count();
    Some((text, occurrence))
}

/// `sha256:<hex>` of a message's text, as claude-agent-acp and codex-acp fingerprint one.
fn fingerprint(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let hex: String = Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// The person's message numbered `seq` as it reads: its first line, cut at 120 characters.
pub fn message_text(events: &[HistoryEvent], seq: u64) -> String {
    let text: String = events
        .iter()
        .skip_while(|e| e.seq != seq)
        .take_while(|e| is_user(e))
        .filter_map(|e| match e.update.as_ref().map(|n| &n.update) {
            Some(SessionUpdate::UserMessageChunk(c)) => match &c.content {
                ContentBlock::Text(t) => Some(t.text.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ");
    let first = text.lines().next().unwrap_or("").trim();
    if first.chars().count() > 120 { format!("{}…", first.chars().take(120).collect::<String>()) } else { first.to_owned() }
}

/// The next earlier branch's record: `<chat>~<n>`, n from 1.
pub fn record_name(chat: &str, earlier: usize) -> String {
    format!("{chat}~{}", earlier + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol_schema::v1::{ContentChunk, SessionNotification, TextContent};

    fn user(seq: u64, text: &str, mid: bool) -> HistoryEvent {
        let mut n = SessionNotification::new("c".to_owned(), SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(text)))));
        if mid {
            let mut m = serde_json::Map::new();
            m.insert("agentChat".into(), json!({ "midTurn": true }));
            n.meta = Some(m);
        }
        HistoryEvent { seq, update: Some(n), turn_end: None }
    }

    fn said(seq: u64, id: Option<&str>) -> HistoryEvent {
        let mut c = ContentChunk::new(ContentBlock::Text(TextContent::new("reply")));
        c.message_id = id.map(|i| i.to_owned().into());
        HistoryEvent { seq, update: Some(SessionNotification::new("c".to_owned(), SessionUpdate::AgentMessageChunk(c))), turn_end: None }
    }

    fn end(seq: u64, r: StopReason) -> HistoryEvent {
        HistoryEvent { seq, update: None, turn_end: Some(r) }
    }

    /// apple (answered msg_1), banana (stopped), told mid-turn, cherry (answered msg_3), damson.
    fn chat() -> Vec<HistoryEvent> {
        vec![
            user(0, "apple", false), said(1, Some("msg_1")), end(2, StopReason::EndTurn),
            user(3, "banana", false), said(4, Some("msg_2")), end(5, StopReason::Cancelled),
            user(6, "cherry", false), user(7, "and a picture", false), user(8, "told mid-turn", true), said(9, Some("msg_3")), end(10, StopReason::EndTurn),
            user(11, "damson\nsecond line", false),
        ]
    }

    #[test]
    fn claude_and_codex_fork_at_the_last_message_before() {
        let c = chat();
        let p = |seq| fork_point(&c, seq, RewindPoint::LastMessageBefore);
        // The id, and the words as a fallback: every reply here reads "reply", so msg_3 is the third.
        let fp = fingerprint("reply");
        assert_eq!(fp, "sha256:5782b18687e6cf8a482fc32d2db5b196d8821c458a0c069c6acf3953446e7bb5");
        assert_eq!(p(11).unwrap(), Some(json!({ "version": 1, "messageId": "msg_3", "messageFingerprint": fp, "messageOccurrence": 3 })));
        assert_eq!(p(6).unwrap(), Some(json!({ "version": 1, "messageId": "msg_2", "messageFingerprint": fp, "messageOccurrence": 2 })));
        assert_eq!(p(3).unwrap(), Some(json!({ "version": 1, "messageId": "msg_1", "messageFingerprint": fp, "messageOccurrence": 1 })));
        // The first message: nothing before, a new session.
        assert_eq!(p(0).unwrap(), None);
        // Not where one of the person's messages starts: an answer, a message's second chunk, one told mid-turn.
        assert!(p(1).is_err() && p(7).is_err() && p(8).is_err() && p(99).is_err());
        // Earlier messages whose replies carry no id (a record from before the adapters stamped them).
        let old = vec![user(0, "apple", false), said(1, None), end(2, StopReason::EndTurn), user(3, "banana", false)];
        assert!(fork_point(&old, 3, RewindPoint::LastMessageBefore).is_err());
    }

    #[test]
    fn our_harness_forks_at_the_turns_it_kept() {
        let c = chat();
        let p = |seq| fork_point(&c, seq, RewindPoint::TurnsBefore).unwrap().unwrap()["messageId"].as_str().unwrap().to_owned();
        // The stopped turn (banana) was never kept by harness-acp.
        assert_eq!(p(11), "turn:2");
        assert_eq!(p(6), "turn:1");
        assert_eq!(p(3), "turn:1");
        assert_eq!(p(0), "turn:0");
    }

    #[test]
    fn the_message_rewound_to_reads_as_its_first_line() {
        let c = chat();
        assert_eq!(message_text(&c, 6), "cherry and a picture");
        assert_eq!(message_text(&c, 11), "damson");
        assert_eq!(record_name("abc", 0), "abc~1");
    }
}
