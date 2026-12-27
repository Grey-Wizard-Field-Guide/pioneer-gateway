//! Per-frame coalescing buffer for streamed text and thought chunks.
//!
//! Rapid `AgentMessageChunk` and `AgentThoughtChunk` frames arriving faster than a paint frame
//! are merged per session into a single update while preserving exact `(first_seq, last_seq)` and
//! `(first_at, last_at)` spans, `message_id` boundaries, and strict FIFO ordering relative to any
//! non-chunk event (tool calls, permission gates, turn ends, history loads, rewinds).

use agent_client_protocol_schema::v1::{ContentBlock, SessionId, SessionUpdate};

/// One coalesced chunk update ready to apply to a session's log.
#[derive(Debug, Clone)]
pub struct PendingChunk {
    pub session_id: SessionId,
    pub update: SessionUpdate,
    pub first_seq: Option<u64>,
    pub last_seq: Option<u64>,
    pub first_at: Option<f64>,
    pub last_at: Option<f64>,
    pub mid: bool,
}

/// Pure-Rust FIFO coalescer for streamed agent text and thought chunks.
#[derive(Debug, Default)]
pub struct StreamBatcher {
    queue: Vec<PendingChunk>,
}

impl StreamBatcher {
    /// Whether `update` is a plain text chunk that can safely be coalesced across frames.
    pub fn is_coalescable(update: &SessionUpdate) -> bool {
        matches!(
            update,
            SessionUpdate::AgentMessageChunk(c) | SessionUpdate::AgentThoughtChunk(c)
                if matches!(c.content, ContentBlock::Text(_))
        )
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// Enqueue a coalescable chunk, merging into the tail chunk for `session_id` when the variant,
    /// `message_id`, and `mid` flag all match.
    pub fn push(
        &mut self,
        session_id: SessionId,
        update: SessionUpdate,
        seq: Option<u64>,
        at: Option<f64>,
        mid: bool,
    ) {
        if let Some(prev) = self.queue.iter_mut().rev().find(|p| p.session_id == session_id) {
            if prev.mid == mid && merge_into(&mut prev.update, &update) {
                if prev.first_seq.is_none() {
                    prev.first_seq = seq;
                }
                if let Some(s) = seq {
                    prev.last_seq = Some(prev.last_seq.map_or(s, |cur| cur.max(s)));
                }
                if prev.first_at.is_none() {
                    prev.first_at = at;
                }
                if let Some(t) = at {
                    prev.last_at = Some(prev.last_at.map_or(t, |cur| cur.max(t)));
                }
                return;
            }
        }
        self.queue.push(PendingChunk {
            session_id,
            update,
            first_seq: seq,
            last_seq: seq,
            first_at: at,
            last_at: at,
            mid,
        });
    }

    /// Drain all buffered chunks belonging to `session_id` in FIFO order, leaving other sessions
    /// batched. Call this before applying any non-chunk event for `session_id`.
    pub fn drain_session(&mut self, session_id: &SessionId) -> Vec<PendingChunk> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.queue.len() {
            if self.queue[i].session_id == *session_id {
                out.push(self.queue.remove(i));
            } else {
                i += 1;
            }
        }
        out
    }

    /// Drain all buffered chunks across every session in FIFO order.
    pub fn drain_all(&mut self) -> Vec<PendingChunk> {
        std::mem::take(&mut self.queue)
    }
}

fn merge_into(dst: &mut SessionUpdate, src: &SessionUpdate) -> bool {
    match (dst, src) {
        (
            SessionUpdate::AgentMessageChunk(d),
            SessionUpdate::AgentMessageChunk(s),
        ) if d.message_id == s.message_id => {
            if let (ContentBlock::Text(dt), ContentBlock::Text(st)) = (&mut d.content, &s.content) {
                dt.text.push_str(&st.text);
                return true;
            }
            false
        }
        (
            SessionUpdate::AgentThoughtChunk(d),
            SessionUpdate::AgentThoughtChunk(s),
        ) if d.message_id == s.message_id => {
            if let (ContentBlock::Text(dt), ContentBlock::Text(st)) = (&mut d.content, &s.content) {
                dt.text.push_str(&st.text);
                return true;
            }
            false
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol_schema::v1::{ContentChunk, TextContent};

    fn msg_chunk(text: &str, message_id: Option<&str>) -> SessionUpdate {
        let mut c = ContentChunk::new(ContentBlock::Text(TextContent::new(text)));
        c.message_id = message_id.map(|s| s.to_owned().into());
        SessionUpdate::AgentMessageChunk(c)
    }

    fn thought_chunk(text: &str) -> SessionUpdate {
        SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(text))))
    }

    fn text_of(u: &SessionUpdate) -> &str {
        match u {
            SessionUpdate::AgentMessageChunk(c) | SessionUpdate::AgentThoughtChunk(c) => match &c.content {
                ContentBlock::Text(t) => t.text.as_str(),
                _ => "",
            },
            _ => "",
        }
    }

    #[test]
    fn coalesces_same_session_and_preserves_seq_and_time_spans() {
        let mut b = StreamBatcher::default();
        let s1 = SessionId::new("s1");
        b.push(s1.clone(), msg_chunk("Hello", Some("m1")), Some(10), Some(100.0), false);
        b.push(s1.clone(), msg_chunk(" ", Some("m1")), Some(11), Some(105.0), false);
        b.push(s1.clone(), msg_chunk("world", Some("m1")), Some(12), Some(112.0), false);
        assert_eq!(b.len(), 1);
        let out = b.drain_all();
        assert_eq!(out.len(), 1);
        assert_eq!(text_of(&out[0].update), "Hello world");
        assert_eq!(out[0].first_seq, Some(10));
        assert_eq!(out[0].last_seq, Some(12));
        assert_eq!(out[0].first_at, Some(100.0));
        assert_eq!(out[0].last_at, Some(112.0));
    }

    #[test]
    fn preserves_message_id_and_kind_boundaries() {
        let mut b = StreamBatcher::default();
        let s1 = SessionId::new("s1");
        b.push(s1.clone(), thought_chunk("plan "), Some(1), Some(10.0), false);
        b.push(s1.clone(), thought_chunk("step"), Some(2), Some(11.0), false);
        b.push(s1.clone(), msg_chunk("A", Some("m1")), Some(3), Some(12.0), false);
        b.push(s1.clone(), msg_chunk("B", Some("m2")), Some(4), Some(13.0), false);
        let out = b.drain_all();
        assert_eq!(out.len(), 3);
        assert_eq!(text_of(&out[0].update), "plan step");
        assert_eq!(text_of(&out[1].update), "A");
        assert_eq!(text_of(&out[2].update), "B");
    }

    #[test]
    fn drain_session_flushes_only_target_session() {
        let mut b = StreamBatcher::default();
        let s1 = SessionId::new("s1");
        let s2 = SessionId::new("s2");
        b.push(s1.clone(), msg_chunk("one ", None), Some(1), Some(1.0), false);
        b.push(s2.clone(), msg_chunk("two ", None), Some(1), Some(2.0), false);
        b.push(s1.clone(), msg_chunk("more", None), Some(2), Some(3.0), false);
        b.push(s2.clone(), msg_chunk("again", None), Some(2), Some(4.0), false);

        let d1 = b.drain_session(&s1);
        assert_eq!(d1.len(), 1);
        assert_eq!(text_of(&d1[0].update), "one more");
        assert_eq!(b.len(), 1);

        let d2 = b.drain_all();
        assert_eq!(d2.len(), 1);
        assert_eq!(text_of(&d2[0].update), "two again");
        assert!(b.is_empty());
    }
}
