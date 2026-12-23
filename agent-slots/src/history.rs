//! A chat's history as an answer, not a file (step 5 of "Agent readers: the existing slots made general"; the
//! Gateway calls these only with `agent-slots-general` on): the agent opens its own record at a point ([`From`]) and
//! answers where that is ([`HistoryAt`]); following it is a stream of its records' events ([`Next`]), each with the
//! place after it, ending with where it caught up. Opened again from that place it goes on from there, as the
//! Gateway's `read_new` does today (`host/src/mirror.rs`). Which file, and whether it is a file at all, is the agent's.
//!
//! Each reader carries a format check: a record in a shape it was not written for makes it step aside
//! ([`Next::Aside`], why), never answer wrongly; the place stays before that record, so that chat's history goes
//! quiet until the reader is brought up to date, and the Gateway says so in Settings › Agents.
//!
//! The shared reader of append-only JSON lines ([`follow_lines`], [`open_file`]) lives here because Claude's and
//! Codex's records are both such files; only the line reader and the format check are each agent's.

use std::{
    io::{BufRead, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use serde_json::Value;

use crate::mirror::{Ev, at_of};

/// Where a history stream has got to, in the agent's own terms: its record (`source`), how far into it (`offset`),
/// and whether the person spoke since the last turn end (`open_turn`; a record with no turn-end line of its own). The
/// Gateway keeps it with the chat (`state/mirrors.json`) and hands it back to go on from there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryAt {
    pub source: PathBuf,
    pub offset: u64,
    pub open_turn: bool,
    /// A sub-agent's own record: read with what the parent's history leaves out (Claude's side lines).
    pub child: bool,
}

/// Where to open a chat's history.
#[derive(Debug, Clone, PartialEq)]
pub enum From {
    /// From its first record.
    Start,
    /// From the first record stamped after this moment (ms): what was said since a chat that ran here last recorded.
    After(f64),
    /// At its end now: nothing of it is read.
    End,
}

/// One answer of a history stream.
#[derive(Debug, Clone, PartialEq)]
pub enum Next {
    /// One record's events (none, for a record the thread doesn't draw), and the place after it.
    Line(Vec<Ev>, HistoryAt),
    /// Caught up: nothing more now, and where it stopped. A stream may end here, or wait for more (the Gateway
    /// closes one that stays quiet past its idle limit and opens it again from this place).
    Caught(HistoryAt),
    /// A record in a shape this reader was not written for (why): it steps aside, and the place stays before it.
    Aside(String),
}

/// A history stream: each next answer of an agent's own record.
pub type Stream = Box<dyn Iterator<Item = Next> + Send>;

/// A sub-agent, answered whole (step 5): the one name it has however it was named (`None`: the agent names each
/// once), its title and task, and where its own events start.
#[derive(Debug, Clone, PartialEq)]
pub struct Child {
    pub key: Option<String>,
    pub about: Option<agent_types::SubagentAbout>,
    pub at: HistoryAt,
}

/// One line of a record into events (`side`: keep side-conversation lines; `open_turn` carried line to line).
pub type LineFn = fn(&Value, bool, &mut bool, &mut Vec<Ev>);

/// A line's format check: `Err` (why) when its shape is not the one the reader was written for.
pub type CheckFn = fn(&Value) -> Result<(), String>;

/// The place in a record of append-only JSON lines for `from` (`None`: no such file).
pub fn open_file(path: PathBuf, from: From, child: bool) -> Option<HistoryAt> {
    if !path.is_file() {
        return None;
    }
    let offset = match from {
        From::Start => 0,
        From::After(ms) => offset_after(&path, ms),
        From::End => std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0),
    };
    Some(HistoryAt { source: path, offset, open_turn: false, child })
}

/// [`open_file`], its place for a time asked of the index (`agent-file-index`; [`offset_after_in`]).
pub fn open_file_in(index: &crate::index::Index, fold: Option<&'static crate::index::Fold>, path: PathBuf, from: From, child: bool) -> Option<HistoryAt> {
    match from {
        From::After(ms) if path.is_file() => {
            let offset = offset_after_in(index, fold, &path, ms);
            Some(HistoryAt { source: path, offset, open_turn: false, child })
        }
        from => open_file(path, from, child),
    }
}

/// [`offset_after`], asking the index where to start (`agent-file-index`): its stamps say no line before that point is
/// stamped after `after_ms`, so reading forward from there to the exact line gives the same answer, reading at most a
/// minute's lines. The pass-through, or a file the index has nothing of yet: read from the start, as before.
pub fn offset_after_in(index: &crate::index::Index, fold: Option<&'static crate::index::Fold>, path: &Path, after_ms: f64) -> u64 {
    match index.ask(path, fold, crate::index::ASK_WAIT) {
        Some(i) => offset_after_from(path, i.state.stamps().map_or(0, |s| s.start(after_ms)), after_ms),
        None => offset_after(path, after_ms),
    }
}

/// The byte offset of the first line stamped after `after_ms` (the file's end if none is).
pub fn offset_after(path: &Path, after_ms: f64) -> u64 {
    offset_after_from(path, 0, after_ms)
}

/// [`offset_after`], reading from `from` (a line's start, before which no line is stamped after `after_ms`).
pub fn offset_after_from(path: &Path, from: u64, after_ms: f64) -> u64 {
    let Ok(mut f) = std::fs::File::open(path) else { return 0 };
    if from > 0 && f.seek(SeekFrom::Start(from)).is_err() {
        return 0;
    }
    let mut r = std::io::BufReader::new(f);
    let mut at = from;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let Ok(n) = r.read_until(b'\n', &mut buf) else { break };
        if n == 0 || buf.last() != Some(&b'\n') {
            break;
        }
        if let Ok(v) = serde_json::from_slice::<Value>(&buf) {
            if at_of(&v).is_some_and(|t| t > after_ms) {
                return at;
            }
        }
        at += n as u64;
    }
    at
}

/// Follow a record of append-only JSON lines from `at`: each complete line after it, checked and read, then where it
/// caught up. A line still being written stays for the next time; a file shorter than the place was replaced, and is
/// read again from its start; a line that is not JSON, or fails `check`, makes it step aside before that line.
pub fn follow_lines(at: HistoryAt, line: LineFn, check: CheckFn) -> Stream {
    Box::new(Lines { at, line, check, open: None, done: false })
}

struct Lines {
    at: HistoryAt,
    line: LineFn,
    check: CheckFn,
    /// The file and the bytes left to read of it now.
    open: Option<std::io::BufReader<std::io::Take<std::fs::File>>>,
    done: bool,
}

impl Iterator for Lines {
    type Item = Next;

    fn next(&mut self) -> Option<Next> {
        if self.done {
            return None;
        }
        if self.open.is_none() {
            let Ok(mut f) = std::fs::File::open(&self.at.source) else {
                self.done = true;
                return Some(Next::Caught(self.at.clone()));
            };
            let len = f.metadata().map(|m| m.len()).unwrap_or(0);
            if len < self.at.offset {
                // The file was replaced: read it again from the start.
                self.at.offset = 0;
            }
            if len == self.at.offset || f.seek(SeekFrom::Start(self.at.offset)).is_err() {
                self.done = true;
                return Some(Next::Caught(self.at.clone()));
            }
            self.open = Some(std::io::BufReader::new(f.take(len - self.at.offset)));
        }
        let r = self.open.as_mut()?;
        let mut buf = Vec::new();
        let n = r.read_until(b'\n', &mut buf).unwrap_or(0);
        if n == 0 || buf.last() != Some(&b'\n') {
            // The end, or a line still being written: it stays for the next time.
            self.done = true;
            return Some(Next::Caught(self.at.clone()));
        }
        let shape = serde_json::from_slice::<Value>(&buf).map_err(|e| format!("a line that is not JSON ({e})")).and_then(|v| (self.check)(&v).map(|_| v));
        let v = match shape {
            Ok(v) => v,
            Err(why) => {
                self.done = true;
                return Some(Next::Aside(format!("{why}, at byte {} of {}", self.at.offset, self.at.source.display())));
            }
        };
        let mut out = Vec::new();
        (self.line)(&v, self.at.child, &mut self.at.open_turn, &mut out);
        self.at.offset += n as u64;
        Some(Next::Line(out, self.at.clone()))
    }
}

/// Every answer of a stream until it catches up, steps aside or ends, unguarded (the behaviour suite's reader; the
/// Gateway reads through its guard). The events, and how it ended: `Ok(place)` caught up there, `Err(why)` stepped
/// aside (the place before that record is the last line's, or where it was opened).
pub fn read_all(s: Stream) -> (Vec<Ev>, Result<Option<HistoryAt>, String>) {
    let mut evs = Vec::new();
    let mut last = None;
    for n in s {
        match n {
            Next::Line(e, at) => {
                evs.extend(e);
                last = Some(at);
            }
            Next::Caught(at) => return (evs, Ok(Some(at))),
            Next::Aside(why) => return (evs, Err(why)),
        }
    }
    (evs, Ok(last))
}
