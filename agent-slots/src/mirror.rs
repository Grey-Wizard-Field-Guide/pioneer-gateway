//! What a line of an agent's own file reads as, and the small readers the agents' line readers share (moved from the
//! Gateway's `mirror.rs`, which keeps the following of each chat's file and re-exports these).

use agent_client_protocol_schema::v1::{ContentBlock, ContentChunk, SessionUpdate, StopReason};

/// One thing the thread draws, read from a line, and when it happened (ms).
#[derive(Debug, Clone, PartialEq)]
pub enum Ev {
    Update(SessionUpdate, Option<f64>),
    TurnEnd(StopReason),
}

pub fn at_of(v: &serde_json::Value) -> Option<f64> {
    at_of_str(v.get("timestamp")?.as_str()?)
}

/// A line's `timestamp` text as milliseconds (`None`: not a time).
pub fn at_of_str(t: &str) -> Option<f64> {
    let secs = crate::machine::parse_secs(t);
    (secs > 0).then(|| {
        // Milliseconds, when the stamp has them (`…:51.532Z`).
        let ms = t.get(20..23).and_then(|x| x.parse::<f64>().ok()).filter(|_| t.as_bytes().get(19) == Some(&b'.')).unwrap_or(0.0);
        secs as f64 * 1000.0 + ms
    })
}

pub fn text(t: &str) -> ContentChunk {
    ContentChunk::new(ContentBlock::from(t.to_owned()))
}

/// A person's words, not a command echo, a caveat or a meta line.
pub fn spoken(t: &str) -> bool {
    let t = t.trim();
    !t.is_empty() && !t.starts_with('<') && !t.starts_with("Caveat:")
}
