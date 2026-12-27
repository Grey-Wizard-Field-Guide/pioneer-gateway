//! The transcript of record: every session's forwarded updates, the person's prompts and the turn
//! ends, one numbered event per line in `<state>/transcripts/<session>.jsonl`. A reload pages its
//! history from here; the memory capture reads it; a resumed session does not need the agent's replay.

use std::{
    collections::HashMap,
    io::{BufRead, Seek, Write},
    path::PathBuf,
    sync::Mutex,
};

use agent_client_protocol_schema::v1::{SessionNotification, StopReason};
use serde::{Deserialize, Serialize};
use wire::HistoryEvent;

#[derive(Serialize, Deserialize)]
struct Line {
    seq: u64,
    /// RFC 3339 UTC arrival timestamp stamped ONLY on live turns (`uniform-memory-capture`).
    /// `None` on undated ACP `session/load` replays and structural markers (`turn_end`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    update: Option<SessionNotification>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn_end: Option<StopReason>,
}

/// One complete newline-terminated line read incrementally from a transcript file (`O(delta)`).
#[derive(Debug, Clone)]
pub struct RecordedLine {
    pub seq: u64,
    pub at: Option<String>,
    pub update: Option<SessionNotification>,
    pub turn_end: Option<StopReason>,
    /// Byte offset immediately after this line's trailing `\n`.
    pub end_offset: u64,
}

/// Where each event starts in a session's file, so a page reads only its own lines.
#[derive(Default)]
struct Index {
    seqs: Vec<u64>,
    offsets: Vec<u64>,
    len: u64,
}

pub struct Transcripts {
    dir: PathBuf,
    /// Built on a session's first use by one pass over its file, then extended by each append.
    index: Mutex<HashMap<String, Index>>,
    /// Each session's events by their identity (a session exists once: every event is stored once),
    /// with the opening they were first stored in; read from the file the first time a session is written
    /// or opened, then kept up by each append.
    known: Mutex<HashMap<String, HashMap<u64, u32>>>,
    /// Openings of agent connections, counted: an event an agent sends that the record already holds from an
    /// earlier opening is history it is sending again, never stored twice.
    openings: std::sync::atomic::AtomicU32,
}

/// How an event is known: by the agent's own ids where it gives them (a message's `messageId`, a
/// card's `toolCallId`), else by its whole content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Identity {
    /// By the agent's id: the same message or card again is the same event, however it is cut into chunks.
    Id(u64),
    /// By its content: a message chunk the agent gives no id. Only checked against a history replay (while
    /// the chat starts), so the same short words said again later are not lost.
    Words(u64),
    /// By its content: any other update (a card's update, a plan, the commands, the mode, usage).
    Content(u64),
}

fn hash_of(parts: &[&str]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for p in parts {
        p.hash(&mut h);
    }
    h.finish()
}

/// The fields of an update its identity reads; the rest is skipped, not built.
#[derive(Deserialize)]
struct Ids<'a> {
    #[serde(rename = "sessionUpdate", borrow)]
    kind: Option<std::borrow::Cow<'a, str>>,
    #[serde(rename = "messageId", borrow, default)]
    message_id: Option<std::borrow::Cow<'a, str>>,
    #[serde(rename = "toolCallId", borrow, default)]
    tool_call_id: Option<std::borrow::Cow<'a, str>>,
}

/// An event's identity, from its update as written (`text`: the update's JSON, as the record holds it).
pub fn identity_of(session: &str, text: &str) -> Option<Identity> {
    let ids: Ids = serde_json::from_str(text).ok()?;
    let kind = ids.kind?;
    let kind = kind.as_ref();
    Some(match kind {
        "agent_message_chunk" | "agent_thought_chunk" | "user_message_chunk" => match ids.message_id.as_deref() {
            Some(id) => Identity::Id(hash_of(&[session, kind, id])),
            None => Identity::Words(hash_of(&[session, kind, text])),
        },
        "tool_call" => match ids.tool_call_id.as_deref() {
            Some(id) => Identity::Id(hash_of(&[session, kind, id])),
            None => Identity::Content(hash_of(&[session, text])),
        },
        _ => Identity::Content(hash_of(&[session, text])),
    })
}

/// A notification's identity: its update written as the record writes it.
fn identity_of_update(n: &SessionNotification) -> Option<Identity> {
    let text = serde_json::to_string(&n.update).ok()?;
    identity_of(n.session_id.0.as_ref(), &text)
}

/// A record's line as far as its identity goes: its update's own JSON, as written, not built.
#[derive(Deserialize)]
struct RawLine<'a> {
    #[serde(borrow, default)]
    update: Option<RawNote<'a>>,
}

#[derive(Deserialize)]
struct RawNote<'a> {
    #[serde(borrow)]
    update: &'a serde_json::value::RawValue,
}

fn key_of(i: Identity) -> u64 {
    match i {
        Identity::Id(k) | Identity::Words(k) | Identity::Content(k) => k,
    }
}

fn safe(session: &str) -> String {
    session.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.:".contains(c) { c } else { '_' }).collect()
}

/// A line's `seq` without parsing the rest (lines start `{"seq":N`); any other shape is parsed whole.
fn seq_of_line(l: &[u8]) -> Option<u64> {
    if let Some(rest) = l.strip_prefix(b"{\"seq\":") {
        let rest = &rest[rest.iter().position(|b| *b != b' ')?..];
        let end = rest.iter().position(|b| !b.is_ascii_digit())?;
        if let Some(n) = std::str::from_utf8(&rest[..end]).ok().and_then(|t| t.parse().ok()) {
            return Some(n);
        }
    }
    serde_json::from_slice::<Line>(l).ok().map(|x| x.seq)
}

/// One line of a chat's record as far as "was it ever answered" goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Said {
    /// A turn ended (the agent took a prompt and finished it).
    TurnEnd,
    /// The person's message (or mail put in as one).
    Person,
    /// Anything else: what the agent sent, or a card the Gateway made for it.
    Other,
}

/// Whether a chat was never spoken in: the Gateway's own record holds no turn's end and nothing after the
/// person's first message, only what the agent announced when the session was made (its commands, its tool servers
/// starting) and at most a message it never answered. An agent may keep nothing of such a session (Codex writes a
/// thread only once it takes a first message), so there is nothing to reopen. The same for every agent: it reads
/// only the Gateway's record, never an agent's files.
pub fn never_answered(lines: impl IntoIterator<Item = Said>) -> bool {
    let mut person = false;
    for l in lines {
        match l {
            Said::TurnEnd => return false,
            Said::Person => person = true,
            Said::Other if person => return false,
            Said::Other => {}
        }
    }
    true
}

/// A record line, read only as far as [`Said`] needs.
#[derive(Deserialize)]
struct SaidLine {
    #[serde(default)]
    update: Option<SaidNote>,
    #[serde(default)]
    turn_end: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct SaidNote {
    update: SaidKind,
}

#[derive(Deserialize)]
struct SaidKind {
    #[serde(rename = "sessionUpdate")]
    kind: String,
}

impl Transcripts {
    pub fn new(dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        Self { dir, index: Mutex::new(HashMap::new()), known: Mutex::new(HashMap::new()), openings: std::sync::atomic::AtomicU32::new(1) }
    }

    /// A new opening of an agent connection: what the record holds from before it is history.
    pub fn next_opening(&self) -> u32 {
        self.openings.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
    }

    /// Read a session's identities from its file now (one pass, one line at a time), so the first event of
    /// an opening doesn't wait on it. Opening 0: everything recorded before this run.
    pub fn learn(&self, session: &str) {
        if self.known.lock().unwrap().contains_key(session) {
            return;
        }
        let mut keys: HashMap<u64, u32> = HashMap::new();
        if let Ok(f) = std::fs::File::open(self.file(session)) {
            let mut r = std::io::BufReader::new(f);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match r.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let Ok(l) = serde_json::from_slice::<RawLine>(&buf) else { continue };
                if let Some(i) = l.update.and_then(|n| identity_of(session, n.update.get())) {
                    keys.entry(key_of(i)).or_insert(0);
                }
            }
        }
        self.known.lock().unwrap().entry(session.to_owned()).or_insert(keys);
    }

    /// Forget a session's identities (its agent stopped): read again from the file when it next opens.
    pub fn forget(&self, session: &str) {
        self.known.lock().unwrap().remove(session);
    }

    /// Whether the record already holds this event from an opening before `opening` (`history`: the chat is
    /// starting, so even an event its agent gives no id for is checked by its words). Notes it as held now.
    fn held_before(&self, session: &str, id: Identity, opening: u32, history: bool) -> bool {
        self.learn(session);
        let mut all = self.known.lock().unwrap();
        let keys = all.entry(session.to_owned()).or_default();
        let k = key_of(id);
        match keys.get(&k) {
            Some(first) if *first < opening => matches!(id, Identity::Id(_) | Identity::Content(_)) || history,
            Some(_) => false,
            None => {
                keys.insert(k, opening);
                false
            }
        }
    }

    fn file(&self, session: &str) -> PathBuf {
        self.dir.join(format!("{}.jsonl", safe(session)))
    }

    /// The record's file (the host reads what a chat's agent named from it).
    pub fn path(&self, session: &str) -> PathBuf {
        self.file(session)
    }

    pub fn exists(&self, session: &str) -> bool {
        self.file(session).is_file()
    }

    /// Make a chat's record, empty, if it has none yet (a chat the Gateway starts holds a record from its start).
    pub fn begin(&self, session: &str) {
        let _ = std::fs::OpenOptions::new().create(true).append(true).open(self.file(session));
    }

    /// [`never_answered`] for a chat's record, read from the start and only until it is answered. `false` when the
    /// Gateway holds no record of it (a chat brought in from another app: its agent holds the conversation).
    pub fn never_answered(&self, session: &str) -> bool {
        let Ok(f) = std::fs::File::open(self.file(session)) else { return false };
        let lines = std::io::BufReader::new(f).split(b'\n').map_while(Result::ok).filter_map(|l| serde_json::from_slice::<SaidLine>(&l).ok()).map(|l| match l {
            SaidLine { turn_end: Some(_), .. } => Said::TurnEnd,
            SaidLine { update: Some(n), .. } if n.update.kind == "user_message_chunk" => Said::Person,
            _ => Said::Other,
        });
        never_answered(lines)
    }

    /// The session's index, scanning its file the first time.
    fn with_index<R>(&self, session: &str, f: impl FnOnce(&mut Index) -> R) -> R {
        let mut all = self.index.lock().unwrap();
        let ix = all.entry(session.to_owned()).or_insert_with(|| {
            let mut ix = Index::default();
            if let Ok(file) = std::fs::File::open(self.file(session)) {
                let mut r = std::io::BufReader::new(file);
                let mut buf = Vec::new();
                let mut at = 0u64;
                loop {
                    buf.clear();
                    let Ok(n) = r.read_until(b'\n', &mut buf) else { break };
                    if n == 0 {
                        break;
                    }
                    if let Some(seq) = seq_of_line(&buf) {
                        ix.seqs.push(seq);
                        ix.offsets.push(at);
                    }
                    at += n as u64;
                }
                ix.len = at;
            }
            ix
        });
        f(ix)
    }

    /// Append a line under the index lock, so its seq and offset are the next ones.
    fn append(&self, session: &str, make: impl FnOnce(u64) -> Line) -> u64 {
        let file = self.file(session);
        self.with_index(session, |ix| {
            let seq = ix.seqs.last().map(|s| s + 1).unwrap_or(0);
            let mut text = crate::build_queue::redact_build_slot_tokens(
                &serde_json::to_string(&make(seq)).unwrap_or_default(),
            );
            text.push('\n');
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&file) {
                if f.write_all(text.as_bytes()).is_ok() {
                    ix.seqs.push(seq);
                    ix.offsets.push(ix.len);
                    ix.len += text.len() as u64;
                }
            }
            seq
        })
    }

    /// Record an update; returns its sequence number. Its identity is noted, so its agent sending it again
    /// later is known (`update_from_agent`).
    pub fn update(&self, n: &SessionNotification) -> u64 {
        self.update_at(n, None)
    }

    /// Like [`Transcripts::update`], attaching an explicit RFC 3339 UTC arrival timestamp when live.
    pub fn update_at(&self, n: &SessionNotification, at: Option<String>) -> u64 {
        let session = n.session_id.0.to_string();
        // Noted only where the session's identities are in memory already; otherwise they are read from the
        // file, this line with them, when its agent next opens.
        if self.known.lock().unwrap().contains_key(&session) {
            if let Some(id) = identity_of_update(n) {
                let opening = self.openings.load(std::sync::atomic::Ordering::SeqCst);
                self.known.lock().unwrap().entry(session.clone()).or_default().entry(key_of(id)).or_insert(opening);
            }
        }
        self.append(&session, |seq| Line { seq, at, update: Some(n.clone()), turn_end: None })
    }

    /// Whether an update an agent sent in its opening `opening` is new to the record (every event is
    /// stored once, whatever arrives): `false` when the record already holds it from an earlier opening; it is
    /// then neither recorded nor drawn. `history`: its chat is starting, so whatever comes is history. Noted
    /// as held; the caller records it with [`Transcripts::record`].
    pub fn admit(&self, n: &SessionNotification, opening: u32, history: bool) -> bool {
        let session = n.session_id.0.to_string();
        match identity_of_update(n) {
            Some(id) => !self.held_before(&session, id, opening, history),
            None => true,
        }
    }

    /// Record an update [`Transcripts::admit`] let in; returns its sequence number.
    pub fn record(&self, n: &SessionNotification) -> u64 {
        self.record_at(n, None)
    }

    /// Like [`Transcripts::record`], attaching an explicit RFC 3339 UTC arrival timestamp when live
    /// (`None` on undated ACP `session/load` replay).
    pub fn record_at(&self, n: &SessionNotification, at: Option<String>) -> u64 {
        let session = n.session_id.0.to_string();
        self.append(&session, |seq| Line { seq, at, update: Some(n.clone()), turn_end: None })
    }

    pub fn turn_end(&self, session: &str, reason: StopReason) -> u64 {
        self.append(session, |seq| Line { seq, at: None, update: None, turn_end: Some(reason) })
    }

    /// Current file size in bytes (0 if absent), for stat-first `O(1)` incremental catch-up checks.
    pub fn file_len(&self, session: &str) -> u64 {
        std::fs::metadata(self.file(session)).map(|m| m.len()).unwrap_or(0)
    }

    /// Seek directly to `byte_offset` and read all complete newline-terminated lines appended since then
    /// (`O(delta)`). Returns `(lines, file_len, was_truncated)`.
    ///
    /// - If `file_len < byte_offset` (e.g. transcript was rewound or truncated), returns `(vec![], file_len, true)`.
    /// - Any incomplete trailing line lacking a terminating `\n` (e.g. mid-write crash) is NOT returned so
    ///   `end_offset` always lands on an exact line boundary.
    pub fn read_from_offset(&self, session: &str, byte_offset: u64) -> std::io::Result<(Vec<RecordedLine>, u64, bool)> {
        let path = self.file(session);
        let mut f = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), 0, byte_offset > 0)),
            Err(e) => return Err(e),
        };
        let file_len = f.metadata()?.len();
        if file_len < byte_offset {
            return Ok((Vec::new(), file_len, true));
        }
        if file_len == byte_offset {
            return Ok((Vec::new(), file_len, false));
        }
        f.seek(std::io::SeekFrom::Start(byte_offset))?;
        let mut r = std::io::BufReader::new(f);
        let mut buf = Vec::new();
        let mut pos = byte_offset;
        let mut out = Vec::new();
        loop {
            buf.clear();
            let n = r.read_until(b'\n', &mut buf)?;
            if n == 0 {
                break;
            }
            if !buf.ends_with(b"\n") {
                // Incomplete trailing line (unflushed/crashed write): stop before it.
                break;
            }
            pos += n as u64;
            if let Ok(l) = serde_json::from_slice::<Line>(&buf) {
                out.push(RecordedLine {
                    seq: l.seq,
                    at: l.at,
                    update: l.update,
                    turn_end: l.turn_end,
                    end_offset: pos,
                });
            }
        }
        Ok((out, file_len, false))
    }

    /// Lines `lo..hi` of the index, read from their offset only.
    fn lines(&self, session: &str, lo: usize, hi: usize) -> Vec<HistoryEvent> {
        if lo >= hi {
            return vec![];
        }
        let Some(start) = self.with_index(session, |ix| ix.offsets.get(lo).copied()) else { return vec![] };
        let Ok(mut f) = std::fs::File::open(self.file(session)) else { return vec![] };
        if f.seek(std::io::SeekFrom::Start(start)).is_err() {
            return vec![];
        }
        std::io::BufReader::new(f)
            .lines()
            .take(hi - lo)
            .map_while(Result::ok)
            .filter_map(|l| serde_json::from_str::<Line>(&l).ok())
            .map(|l| HistoryEvent { seq: l.seq, update: l.update, turn_end: l.turn_end })
            .collect()
    }

    /// Every event from `from` on, oldest first (the memory capture's delta).
    pub fn since(&self, session: &str, from: u64) -> Vec<HistoryEvent> {
        let (lo, hi) = self.with_index(session, |ix| (ix.seqs.partition_point(|s| *s < from), ix.seqs.len()));
        self.lines(session, lo, hi)
    }

    /// When the newest recorded update happened (ms), from its `_meta.agentChat.at`.
    pub fn last_at(&self, session: &str) -> Option<f64> {
        let (events, _) = self.page(session, None, None, 64);
        events.iter().rev().filter_map(|e| e.update.as_ref().and_then(wire::at_of)).next()
    }

    /// A fork's history: every event of `from`, its numbers kept, recorded under `to` (each
    /// update now names `to`). Returns the next number, where the fork's own events start. Written
    /// before the fork's own first event, so nothing is interleaved.
    pub fn copy(&self, from: &str, to: &str) -> u64 {
        // One line at a time (never a whole record in memory), preserving `Line.at`.
        let mut next = 0;
        let to_sid = agent_client_protocol_schema::v1::SessionId::new(to.to_owned());
        if let (Ok(src), Ok(out)) = (std::fs::File::open(self.file(from)), std::fs::File::create(self.file(to))) {
            let mut r = std::io::BufReader::new(src);
            let mut w = std::io::BufWriter::new(out);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match r.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if let Ok(mut l) = serde_json::from_slice::<Line>(&buf) {
                    if let Some(u) = l.update.as_mut() {
                        u.session_id = to_sid.clone();
                    }
                    next = l.seq + 1;
                    let mut text = crate::build_queue::redact_build_slot_tokens(
                        &serde_json::to_string(&l).unwrap_or_default(),
                    );
                    text.push('\n');
                    let _ = w.write_all(text.as_bytes());
                }
            }
            let _ = w.flush();
        }
        // Indexed from the file on its next use.
        self.index.lock().unwrap().remove(to);
        self.known.lock().unwrap().remove(to);
        next
    }

    /// Every event of a session, oldest first, one at a time: what reads a whole record without holding it.
    pub fn for_each(&self, session: &str, mut f: impl FnMut(HistoryEvent)) {
        self.for_each_line(session, |_| true, &mut f);
    }

    /// The events whose line `keep` takes (looked at as text, before it is parsed), oldest first, one at a time.
    pub fn for_each_line(&self, session: &str, keep: impl Fn(&[u8]) -> bool, f: &mut impl FnMut(HistoryEvent)) {
        let Ok(file) = std::fs::File::open(self.file(session)) else { return };
        let mut r = std::io::BufReader::new(file);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match r.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            if !keep(&buf) {
                continue;
            }
            if let Ok(l) = serde_json::from_slice::<Line>(&buf) {
                f(HistoryEvent { seq: l.seq, update: l.update, turn_end: l.turn_end });
            }
        }
    }

    /// Only the events a rule about messages needs (the person's and the agent's words, each card's opening
    /// and each turn's end), the rest (cards' updates, their output: most of a record's size) not parsed or held.
    pub fn read_messages(&self, session: &str) -> Vec<HistoryEvent> {
        let mut out = Vec::new();
        let keep = |l: &[u8]| {
            let has = |w: &[u8]| l.windows(w.len()).any(|x| x == w);
            has(b"\"turn_end\"") || has(b"_message_chunk\"") || has(b"\"agent_thought_chunk\"") || has(b"\"tool_call\"")
        };
        self.for_each_line(session, keep, &mut |e| out.push(e));
        out
    }

    /// A chat rewound in place: its whole record is kept as `record` (its earlier branch, the
    /// file copied as it is), and the chat's own record keeps only its events numbered below `cut`, so
    /// what it says next is numbered from `cut` on. Written before the chat's next event of its own.
    /// Returns how many events the earlier branch holds.
    pub fn rewind(&self, chat: &str, record: &str, cut: u64) -> std::io::Result<usize> {
        let from = self.file(chat);
        std::fs::copy(&from, self.file(record))?;
        // One line at a time, by its number only (never a whole record in memory).
        let tmp = from.with_extension("jsonl.rewind");
        let mut all = 0;
        {
            let mut r = std::io::BufReader::new(std::fs::File::open(&from)?);
            let mut w = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                if r.read_until(b'\n', &mut buf)? == 0 {
                    break;
                }
                let Some(seq) = seq_of_line(&buf) else { continue };
                all += 1;
                if seq < cut {
                    w.write_all(&buf)?;
                    if !buf.ends_with(b"\n") {
                        w.write_all(b"\n")?;
                    }
                }
            }
            w.flush()?;
        }
        std::fs::rename(&tmp, &from)?;
        // Both indexed from their files on their next use.
        let mut ix = self.index.lock().unwrap();
        ix.remove(chat);
        ix.remove(record);
        let mut k = self.known.lock().unwrap();
        k.remove(chat);
        k.remove(record);
        Ok(all)
    }

    /// A rewind that did not happen (its agent failed to open the fork): the chat's whole record
    /// back from its earlier branch's copy, which goes.
    pub fn unrewind(&self, chat: &str, record: &str) {
        if self.file(record).is_file() {
            let _ = std::fs::rename(self.file(record), self.file(chat));
        }
        let mut ix = self.index.lock().unwrap();
        ix.remove(chat);
        ix.remove(record);
        let mut k = self.known.lock().unwrap();
        k.remove(chat);
        k.remove(record);
    }

    /// Every event of a session, oldest first.
    pub fn read(&self, session: &str) -> Vec<HistoryEvent> {
        self.since(session, 0)
    }

    /// A page: the newest `limit`, the `limit` before `before`, or `limit` from `from`. Reads only
    /// the page's lines (rule 6: never O(session) per fetch).
    pub fn page(&self, session: &str, before: Option<u64>, from: Option<u64>, limit: usize) -> (Vec<HistoryEvent>, bool) {
        let (lo, hi) = self.with_index(session, |ix| {
            let n = ix.seqs.len();
            match (before, from) {
                (_, Some(f)) => {
                    let lo = ix.seqs.partition_point(|s| *s < f);
                    (lo, (lo + limit).min(n))
                }
                (Some(b), None) => {
                    let hi = ix.seqs.partition_point(|s| *s < b);
                    (hi.saturating_sub(limit), hi)
                }
                (None, None) => (n.saturating_sub(limit), n),
            }
        });
        (self.lines(session, lo, hi), lo > 0)
    }
}

#[cfg(test)]
mod tests {
    /// A chat never spoken in is told by the Gateway's own record alone.
    #[test]
    fn a_chat_never_answered_is_told_by_its_record() {
        use super::{Said::*, never_answered};
        assert!(never_answered([]));
        // What the agent announced at session/new, and the person's message it never answered.
        assert!(never_answered([Other, Other]));
        assert!(never_answered([Other, Other, Person]));
        assert!(never_answered([Person, Person]));
        // Anything after the person's message, or a turn's end, is an answer.
        assert!(!never_answered([Other, Person, Other]));
        assert!(!never_answered([Person, TurnEnd]));
        assert!(!never_answered([TurnEnd]));

        use agent_client_protocol_schema::v1::{AvailableCommandsUpdate, ContentBlock, ContentChunk, SessionNotification, SessionUpdate, StopReason};
        let dir = std::env::temp_dir().join(format!("agent-chat-transcript-unanswered-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let t = super::Transcripts::new(dir.clone());
        assert!(!t.never_answered("none"), "no record: a chat brought in from elsewhere, its agent holds it");
        // A chat the Gateway started holds a record from its start, empty while its agent announces nothing.
        t.begin("e");
        assert!(t.never_answered("e"));
        let n = |u| SessionNotification::new("c".to_owned(), u);
        t.update(&n(SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(vec![]))));
        assert!(t.never_answered("c"));
        t.update(&n(SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::from("hello")))));
        assert!(t.never_answered("c"));
        t.update(&n(SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from("hi")))));
        assert!(!t.never_answered("c"));
        t.turn_end("d", StopReason::Cancelled);
        assert!(!t.never_answered("d"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn seq_prefix() {
        assert_eq!(super::seq_of_line(b"{\"seq\":12,\"turn_end\":\"end_turn\"}\n"), Some(12));
        assert_eq!(super::seq_of_line(b"{\"seq\": 7, \"turn_end\": \"end_turn\"}\n"), Some(7));
    }

    #[test]
    fn pages_read_their_lines() {
        let dir = std::env::temp_dir().join(format!("agent-chat-transcript-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let t = super::Transcripts::new(dir.clone());
        for _ in 0..10 {
            t.turn_end("s", agent_client_protocol_schema::v1::StopReason::EndTurn);
        }
        let (newest, more) = t.page("s", None, None, 3);
        assert_eq!(newest.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![7, 8, 9]);
        assert!(more);
        let (older, _) = t.page("s", Some(7), None, 3);
        assert_eq!(older.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![4, 5, 6]);
        let (span, _) = t.page("s", None, Some(2), 2);
        assert_eq!(span.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![2, 3]);
        // A fresh reader indexes the file from disk.
        let u = super::Transcripts::new(dir.clone());
        assert_eq!(u.since("s", 8).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A rewound chat: the earlier branch is the whole record as it was; the chat keeps what came
    /// before the message rewound to, and its next event is numbered where that message was.
    #[test]
    fn a_rewound_chat_keeps_its_record_up_to_the_message_and_the_rest_as_a_branch() {
        use agent_client_protocol_schema::v1::StopReason;
        let dir = std::env::temp_dir().join(format!("agent-chat-transcript-rewind-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let t = super::Transcripts::new(dir.clone());
        for _ in 0..6 {
            t.turn_end("c", StopReason::EndTurn);
        }
        // The index is built (a page was read) before the rewind.
        assert_eq!(t.page("c", None, None, 10).0.len(), 6);
        assert_eq!(t.rewind("c", "c~1", 3).unwrap(), 6);
        assert_eq!(t.read("c").iter().map(|e| e.seq).collect::<Vec<_>>(), vec![0, 1, 2]);
        assert_eq!(t.read("c~1").iter().map(|e| e.seq).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(t.turn_end("c", StopReason::EndTurn), 3);
        assert_eq!(t.read("c~1").len(), 6);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fork's history is the original's, its numbers kept and its updates naming the fork; the fork's
    /// own events come after it, and the original is unchanged.
    #[test]
    fn a_fork_takes_a_copy_of_the_history() {
        use agent_client_protocol_schema::v1::{ContentBlock, ContentChunk, SessionNotification, SessionUpdate, StopReason, TextContent};
        let dir = std::env::temp_dir().join(format!("agent-chat-transcript-fork-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let t = super::Transcripts::new(dir.clone());
        let said = |s: &str| SessionNotification::new(s.to_owned(), SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new("hello")))));
        t.update(&said("o"));
        t.turn_end("o", StopReason::EndTurn);
        assert_eq!(t.copy("o", "f"), 2);
        let f = t.read("f");
        assert_eq!(f.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![0, 1]);
        assert_eq!(f[0].update.as_ref().unwrap().session_id.0.as_ref(), "f");
        assert_eq!(t.update(&said("f")), 2);
        assert_eq!(t.read("o").len(), 2);
        assert_eq!(t.read("o")[0].update.as_ref().unwrap().session_id.0.as_ref(), "o");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// a session exists once: every event is stored once. What an agent sends again in a later opening
    /// (a load's replay, a current state, the same commands) is never recorded twice, whether the record was
    /// written in this run or read back from its file; a message streamed in chunks in one opening is kept
    /// whole; words the agent gives no id are checked only while the chat starts.
    #[test]
    fn every_event_is_stored_once() {
        use agent_client_protocol_schema::v1::{ContentBlock, ContentChunk, SessionNotification, SessionUpdate, TextContent, ToolCall};
        let dir = std::env::temp_dir().join(format!("agent-chat-transcript-once-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let t = super::Transcripts::new(dir.clone());
        let chunk = |id: Option<&str>, text: &str| {
            let mut c = ContentChunk::new(ContentBlock::Text(TextContent::new(text)));
            if let Some(id) = id {
                c = c.message_id(id);
            }
            SessionNotification::new("s".to_owned(), SessionUpdate::AgentMessageChunk(c))
        };
        let card = SessionNotification::new("s".to_owned(), SessionUpdate::ToolCall(ToolCall::new("call_1", "Read notes.md")));
        let first = t.next_opening();
        // One message in three chunks (two the same), a card, an unnamed chunk: all kept.
        for n in [chunk(Some("m1"), "Hel"), chunk(Some("m1"), "lo"), chunk(Some("m1"), "lo"), card.clone(), chunk(None, "ok")] {
            assert!(t.admit(&n, first, false));
            t.record(&n);
        }
        assert_eq!(t.read("s").len(), 5);
        // The next opening: the agent replays the message whole, the card, the unnamed words, while starting.
        let second = t.next_opening();
        assert!(!t.admit(&chunk(Some("m1"), "Hello"), second, true));
        assert!(!t.admit(&card, second, true));
        assert!(!t.admit(&chunk(None, "ok"), second, true));
        // After it has started, the same short words said again are kept; a new message is kept.
        assert!(t.admit(&chunk(None, "ok"), second, false));
        assert!(t.admit(&chunk(Some("m2"), "new"), second, false));
        // Read back from the file by a new run: the replay is still known.
        let u = super::Transcripts::new(dir.clone());
        let third = u.next_opening();
        u.learn("s");
        assert!(!u.admit(&chunk(Some("m1"), "Hello"), third, true));
        assert!(!u.admit(&card, third, true));
        assert!(u.admit(&chunk(Some("m3"), "more"), third, false));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
