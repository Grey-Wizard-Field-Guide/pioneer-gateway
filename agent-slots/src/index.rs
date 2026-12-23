//! One index per conversation file (agent-parity design; the design rule,: no feature reads an agent's raw
//! conversation file to answer a question; each file is read once into one shared index, kept current by reading only
//! what was appended, built again only if the file shrinks or is replaced; every reader asks the index).
//!
//! The interface only: [`FileIndex`], handed to the slots in [`Home::index`](crate::Home::index) the way the home
//! itself is; [`Fold`], an agent's own way of folding its file's lines into a state of its own ([`Folded`], private
//! to its crate: answers leave only as today's answer types); and [`Stamps`], the shared time-to-offset helper. The
//! store behind it is the Gateway's (`host/src/agent/index.rs`), behind the `agent-file-index` flag; with the flag
//! off the Gateway hands in the pass-through ([`Index::default`]), which answers nothing, and every reader reads its
//! file exactly as before.

use std::{
    any::Any,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How long a reader inside a slot waits for the index to catch up with a file before it answers as it did without
/// one: well inside the shortest slot's limit ([`Slot::limit`](crate::Slot::limit), 5 s).
pub const ASK_WAIT: Duration = Duration::from_secs(2);

/// An agent's folded state of one file: what its readers need, never its events or message text, only ever read by
/// its own crate (downcast through [`Indexed::get`]).
pub trait Folded: Any + Send + Sync {
    /// One complete line of the file, its bytes without the newline, starting `at` bytes into the file. Lines come in
    /// file order, each once; a line still being written never comes.
    fn fold(&mut self, line: &[u8], at: u64);
    /// What is kept on disk for it, in its own shape ([`Fold::load`] reads it back).
    fn save(&self) -> Value;
    /// A copy, to publish while folding goes on.
    fn copy(&self) -> Box<dyn Folded>;
    fn as_any(&self) -> &dyn Any;
    /// Its time stamps, where it keeps them: history from a time ([`crate::history::offset_after_in`]).
    fn stamps(&self) -> Option<&Stamps> {
        None
    }
}

/// An agent's way of folding its conversation files (its entry's [`AgentDef::fold`](crate::AgentDef::fold)): the one
/// field the index needs, an optional field with a default, so no slot changes shape (the interface stays at 3).
pub struct Fold {
    /// Whose it is (its entry's kind): a record folded by another is never this one's.
    pub id: &'static str,
    /// Its state's shape: a record of another version is folded again from the start.
    pub version: u32,
    /// A state with nothing folded yet.
    pub start: fn() -> Box<dyn Folded>,
    /// A state from what [`Folded::save`] kept (`None`: it does not read; folded again from the start).
    pub load: fn(&Value) -> Option<Box<dyn Folded>>,
}

/// What the index answers for one file.
#[derive(Clone)]
pub struct Indexed {
    pub state: Arc<dyn Folded>,
    /// How far into the file it is folded (just after the last complete line folded).
    pub offset: u64,
    /// Folded through every complete line the file holds now. `false`: a first part only, while it is being folded.
    pub whole: bool,
}

impl Indexed {
    /// The state as its agent's own type.
    pub fn get<T: 'static>(&self) -> Option<&T> {
        self.state.as_any().downcast_ref::<T>()
    }
}

/// One index per conversation file: the agent's folded state of `path`, as `fold` folds it.
pub trait FileIndex: Send + Sync {
    /// The state of `path` as far as it is folded, brought up to the file's end if that can be done within `wait`
    /// (never by the asker: the index's own worker reads). `None`: it has none of this file that can be trusted now
    /// (not folded yet, or its fold failed); the reader answers as it did without an index.
    fn ask(&self, path: &Path, fold: &'static Fold, wait: Duration) -> Option<Indexed>;

    /// Every file it holds a record of for `fold` that is still there, with what its record holds (`whole`: of the file
    /// as it stands now), from its records only: no conversation file is opened (the sweep's question,
    /// `memory-sweep-every-agent`, with `agent-file-index` on). `None`: it keeps no records; the asker lists its folder.
    fn records(&self, _fold: &'static Fold) -> Option<Vec<(PathBuf, Indexed)>> {
        None
    }
}

/// The index a reader is handed in its [`Home`](crate::Home): the store, or the pass-through (the default: every
/// reader reads its file as before).
#[derive(Clone, Default)]
pub struct Index(Option<Arc<dyn FileIndex>>);

impl Index {
    pub fn of(index: Arc<dyn FileIndex>) -> Self {
        Self(Some(index))
    }

    /// The pass-through: answers nothing.
    pub fn pass_through() -> Self {
        Self(None)
    }

    /// Whether this is a store (the flag on), not the pass-through.
    pub fn is_store(&self) -> bool {
        self.0.is_some()
    }

    /// [`FileIndex::ask`], `None` from the pass-through or for an agent with no fold.
    pub fn ask(&self, path: &Path, fold: Option<&'static Fold>, wait: Duration) -> Option<Indexed> {
        self.0.as_ref()?.ask(path, fold?, wait)
    }

    /// [`FileIndex::records`], `None` from the pass-through or for an agent with no fold.
    pub fn records(&self, fold: Option<&'static Fold>) -> Option<Vec<(PathBuf, Indexed)>> {
        self.0.as_ref()?.records(fold?)
    }
}

impl std::fmt::Debug for Index {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() { "Index(store)" } else { "Index(pass-through)" })
    }
}

impl PartialEq for Index {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b)),
            _ => false,
        }
    }
}

/// Every stamped line's time, kept sparse: one mark per minute the latest time so far first reaches, at the line that
/// reaches it. History from a time starts reading at the mark of that time's minute and reads forward to the exact
/// line, so its answer is the same as reading from the start ([`crate::history::offset_after`]); a list per turn
/// would give earlier offsets and repeat history.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Stamps {
    /// The latest time stamped so far (ms).
    max: Option<f64>,
    /// (minute, the offset of the first line whose latest-so-far time reaches it), in file order, minutes rising.
    marks: Vec<(i64, u64)>,
}

/// One mark per this many milliseconds.
const BUCKET_MS: f64 = 60_000.0;

impl Stamps {
    /// The line starting at `at` was stamped `t` (ms).
    pub fn note(&mut self, t: f64, at: u64) {
        if self.max.is_some_and(|m| t <= m) || !t.is_finite() {
            return;
        }
        let b = (t / BUCKET_MS).floor() as i64;
        if self.max.map(|m| (m / BUCKET_MS).floor() as i64) != Some(b) {
            self.marks.push((b, at));
        }
        self.max = Some(t);
    }

    /// One line's stamp as the history reader reads it ([`crate::mirror::at_of`] on the line parsed whole), noted.
    pub fn line(&mut self, line: &[u8], at: u64) {
        if let Some(t) = stamp_of(line) {
            self.note(t, at);
        }
    }

    /// Where to start reading for the first line stamped after `ms`: no line before it is.
    pub fn start(&self, ms: f64) -> u64 {
        let b = (ms / BUCKET_MS).floor() as i64;
        match self.marks.partition_point(|(m, _)| *m <= b) {
            0 => 0,
            i => self.marks[i - 1].1,
        }
    }
}

/// A line's time stamp, as [`crate::mirror::at_of`] reads it from the line parsed whole (its last top-level
/// `timestamp`, a string), without building the rest of the line.
fn stamp_of(line: &[u8]) -> Option<f64> {
    struct Stamp(Option<String>);
    impl<'de> Deserialize<'de> for Stamp {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> serde::de::Visitor<'de> for V {
                type Value = Stamp;
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("an object")
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(self, mut m: A) -> Result<Stamp, A::Error> {
                    let mut t = None;
                    while let Some(k) = m.next_key::<std::borrow::Cow<'de, str>>()? {
                        if k == "timestamp" {
                            t = m.next_value::<Value>()?.as_str().map(str::to_owned);
                        } else {
                            m.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                    Ok(Stamp(t))
                }
                // Anything but an object has no `timestamp` (`Value::get` answers none).
                fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut s: A) -> Result<Stamp, A::Error> {
                    while s.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                    Ok(Stamp(None))
                }
                fn visit_str<E>(self, _: &str) -> Result<Stamp, E> {
                    Ok(Stamp(None))
                }
                fn visit_bool<E>(self, _: bool) -> Result<Stamp, E> {
                    Ok(Stamp(None))
                }
                fn visit_i64<E>(self, _: i64) -> Result<Stamp, E> {
                    Ok(Stamp(None))
                }
                fn visit_u64<E>(self, _: u64) -> Result<Stamp, E> {
                    Ok(Stamp(None))
                }
                fn visit_f64<E>(self, _: f64) -> Result<Stamp, E> {
                    Ok(Stamp(None))
                }
                fn visit_unit<E>(self) -> Result<Stamp, E> {
                    Ok(Stamp(None))
                }
            }
            d.deserialize_any(V)
        }
    }
    serde_json::from_slice::<Stamp>(line).ok()?.0.as_deref().and_then(crate::mirror::at_of_str)
}

/// Whether `hay` holds `needle` (a reader's look at a line's bytes before it parses the line).
pub fn contains(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}

/// An index that folds the whole file at every ask, with no store and no worker: the behaviour suite's and the agent
/// crates' tests' stand-in for the Gateway's store (the same answers, none of its keeping).
#[cfg(any(test, feature = "suite"))]
pub struct Folding;

#[cfg(any(test, feature = "suite"))]
impl FileIndex for Folding {
    fn ask(&self, path: &Path, fold: &'static Fold, _: Duration) -> Option<Indexed> {
        let bytes = std::fs::read(path).ok()?;
        let mut state = (fold.start)();
        let offset = fold_bytes(state.as_mut(), &bytes, 0);
        Some(Indexed { state: Arc::from(state), offset, whole: true })
    }
}

/// An index that keeps records, as the Gateway's store does, of the files it is [`filled`](Recorded::fill) with, and
/// answers from them without reading any file: an ask for a file it has no record of queues it
/// ([`Recorded::queued`]) and answers nothing. The behaviour suite's stand-in for the store's records.
#[cfg(any(test, feature = "suite"))]
#[derive(Default)]
pub struct Recorded {
    records: std::sync::Mutex<std::collections::BTreeMap<PathBuf, (&'static str, Indexed)>>,
    queued: std::sync::Mutex<Vec<PathBuf>>,
}

#[cfg(any(test, feature = "suite"))]
impl Recorded {
    /// A record of `path` as `fold` folds it whole (read here, once, as the store's worker would).
    pub fn fill(&self, path: &Path, fold: &'static Fold) {
        if let Some(i) = Folding.ask(path, fold, Duration::ZERO) {
            self.records.lock().unwrap().insert(path.to_path_buf(), (fold.id, i));
        }
    }

    /// Its record of `path` let go.
    pub fn forget(&self, path: &Path) {
        self.records.lock().unwrap().remove(path);
    }

    /// The files asked for that it had no record of, in order.
    pub fn queued(&self) -> Vec<PathBuf> {
        self.queued.lock().unwrap().clone()
    }
}

#[cfg(any(test, feature = "suite"))]
impl FileIndex for Recorded {
    fn ask(&self, path: &Path, fold: &'static Fold, _: Duration) -> Option<Indexed> {
        let got = self.records.lock().unwrap().get(path).filter(|(id, _)| *id == fold.id).map(|(_, i)| i.clone());
        if got.is_none() {
            self.queued.lock().unwrap().push(path.to_path_buf());
        }
        got
    }

    fn records(&self, fold: &'static Fold) -> Option<Vec<(PathBuf, Indexed)>> {
        let all = self.records.lock().unwrap();
        Some(all.iter().filter(|(p, (id, _))| *id == fold.id && std::fs::symlink_metadata(p).is_ok()).map(|(p, (_, i))| (p.clone(), i.clone())).collect())
    }
}

/// Every complete line of `bytes` (which start `at` bytes into the file) into `state`; how far that folded.
pub fn fold_bytes(state: &mut dyn Folded, bytes: &[u8], at: u64) -> u64 {
    let mut off = at;
    let mut rest = bytes;
    while let Some(n) = rest.iter().position(|b| *b == b'\n') {
        state.fold(&rest[..n], off);
        off += n as u64 + 1;
        rest = &rest[n + 1..];
    }
    off
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line's stamp read without building the line is the history reader's, on every shape a line can take.
    #[test]
    fn a_stamp_read_without_the_whole_line_is_the_readers() {
        let lines: &[&[u8]] = &[
            br#"{"type":"user","timestamp":"2026-10-14T10:00:00.250Z","message":{"content":"x"}}"#,
            br#"{"timestamp":"2026-10-14T10:00:00Z"}"#,
            br#"{"message":{"timestamp":"2026-10-14T10:00:00Z"}}"#,
            br#"{"timestamp":12}"#,
            br#"{"timestamp":"2026-10-14T10:00:00Z","timestamp":"2026-10-14T11:00:00Z"}"#,
            br#"[1,2]"#,
            br#""text""#,
            br#"{"timestamp":"not a time"}"#,
            br#"{"timestamp":"2026-10-14T10:00:00Z"} trailing"#,
            br#"{"timestamp":"2026-10-14T10:00:00Z""#,
        ];
        for l in lines {
            let whole = serde_json::from_slice::<Value>(l).ok().and_then(|v| crate::mirror::at_of(&v));
            assert_eq!(stamp_of(l), whole, "{}", String::from_utf8_lossy(l));
        }
    }

    /// The start for a time is never after the first line stamped after it, whatever order the stamps come in.
    #[test]
    fn the_start_for_a_time_is_never_past_its_line() {
        let times = [5.0, 70_000.0, 65_000.0, 300_000.0, 120_000.0, 301_000.0, 900_000.0, 899_000.0, 2_000_000.0];
        let mut s = Stamps::default();
        for (i, t) in times.iter().enumerate() {
            s.note(*t, i as u64 * 10);
        }
        for q in [0.0, 4.0, 5.0, 60_000.0, 66_000.0, 70_000.0, 119_999.0, 300_500.0, 950_000.0, 3_000_000.0] {
            let first = times.iter().position(|t| *t > q).map_or(times.len() as u64 * 10, |i| i as u64 * 10);
            assert!(s.start(q) <= first, "{q}: starts at {} past {first}", s.start(q));
        }
        assert_eq!(s.marks.len(), 5, "one mark per minute reached: {:?}", s.marks);
    }
}
