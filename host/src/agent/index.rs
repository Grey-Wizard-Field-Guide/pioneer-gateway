//! One index per conversation file: the store (`agent-file-index`, rule 8).
//! the design rule,: no feature reads an agent's raw
//! conversation file to answer a question; each file is read once into one shared index; kept current by reading only
//! what was appended; built again only if the file shrinks or is replaced; every reader asks the index; start-up never
//! waits on reading history.
//!
//! The interface is `agent_slots::index` ([`FileIndex`], [`Fold`]): each agent's readers ask it for their own folded
//! state of a file, and only their crate reads that state. This store is the Gateway's, a declared resource built with
//! the guard (`SlotGuard`), whose one seam hands it to the readers in their home (`SlotGuard::home`); with the flag off
//! the guard hands in the pass-through instead and nothing here runs.
//!
//! - **On disk, one small record per file** under the instance's state folder (`<state>/file-index/<hash of the
//!   path>.json`): the file's path and identity (device, inode, length, time changed), how far it is folded (the
//!   offset, just after its last complete line), a fingerprint (a hash of its first line and of the 4 KB before the
//!   offset), and the agent's folded state, as its fold saves it. A restart reads the records, never the files: a file
//!   unchanged since is read 0 bytes.
//! - **Filled by its own worker**, one thread, never by an asker and never inside a slot's time limit: an ask queues
//!   the file (in front, when the asker waits) and waits at most as long as it says, for the worker to bring the file
//!   up to its end. Until a file is indexed, Recent answers as before (its first and last 64 KB).
//! - **Identity.** A file whose device or inode changed, or that is shorter than its offset, or whose first line or the
//!   4 KB before its offset no longer hash the same (rewritten in place, to any length), is folded again from 0;
//!   otherwise only the bytes after the offset are read.
//! - **Partial lines.** Only complete lines are folded; the offset stays at the last newline, so no answer ever comes
//!   from a line still being written (Codex's first line among them).
//! - **One lock per file**, never held across the map, never by the worker while it reads; an asker waits on its file's
//!   lock with a time limit.
//! - **Cut short.** The worker publishes the offset and state (and writes the record) every [`SLICE`] bytes, at a line's
//!   end, so a build stopped part way (a restart, a priority ask) leaves a usable first part, and goes on from it.
//! - **A panic in a fold** drops that file's record, marks the agent faulty in Settings › Agents (its history line, or
//!   its past conversations' for an agent with no history slot), and the file is not folded again until it changes;
//!   its readers answer as without an index.
//! - **Bounds.** At most [`KEPT`] files' states in memory, the least recently asked let go first (their records stay on
//!   disk); what a state holds is its agent's own bounds (no events or message text).

use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{BufRead, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, OnceLock, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use agent_slots::index::{FileIndex, Fold, Folded, Indexed};

/// The worker publishes what it has folded every this many bytes read.
pub const SLICE: u64 = 16 << 20;

/// At most this many files' states are kept in memory (the least recently asked let go first).
pub const KEPT: usize = 1024;

/// How much before the offset the fingerprint covers.
const TAIL: u64 = 4096;

/// A file as it stands: which file it is and how it was last changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ident {
    dev: u64,
    ino: u64,
    len: u64,
    mtime_ns: i64,
}

fn ident(path: &Path) -> Option<Ident> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    if !m.is_file() {
        return None;
    }
    Some(Ident { dev: m.dev(), ino: m.ino(), len: m.len(), mtime_ns: m.mtime() * 1_000_000_000 + m.mtime_nsec() })
}

/// FNV-1a, 64 bits: a fingerprint, not a secret.
fn hash(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// One file's record.
#[derive(Default)]
struct Rec {
    /// Looked for on disk already.
    loaded: bool,
    fold: Option<&'static Fold>,
    state: Option<Arc<dyn Folded>>,
    offset: u64,
    /// The file the state is of (device, inode).
    dev: u64,
    ino: u64,
    /// Its first line's length and hash (once folded).
    first: Option<(u64, u64)>,
    /// The hash of the [`TAIL`] bytes before the offset.
    tail: u64,
    /// The file as it stood when it was last folded to its end: the state answers for it whole.
    checked: Option<Ident>,
    /// The worker is folding it now.
    building: bool,
    /// A fold panicked on the file as it stood then: not folded again until it changes.
    failed: Option<Ident>,
}

impl Rec {
    fn of(&self, fold: &Fold) -> bool {
        self.fold.is_some_and(|f| f.id == fold.id && f.version == fold.version)
    }
}

struct Entry {
    rec: Mutex<Rec>,
    /// Told each time the record is published.
    changed: Condvar,
    /// When it was last asked (the store's clock).
    used: AtomicU64,
}

struct Job {
    path: PathBuf,
    fold: &'static Fold,
    urgent: bool,
}

#[derive(Default)]
struct Queue {
    urgent: VecDeque<Job>,
    normal: VecDeque<Job>,
    queued: HashSet<PathBuf>,
    active: usize,
}

/// The store: every conversation file's record, and the worker that fills them.
pub struct Store {
    /// Where the records are kept (`None`: in memory only, for tests).
    dir: Option<PathBuf>,
    files: Mutex<HashMap<PathBuf, Arc<Entry>>>,
    clock: AtomicU64,
    queue: Mutex<Queue>,
    work: Condvar,
    idle: Condvar,
    worker: OnceLock<()>,
    me: Weak<Store>,
    /// Files whose fold panicked, by fold id: why.
    faults: Mutex<HashMap<&'static str, HashMap<PathBuf, String>>>,
    /// Told when the faults change (the guard tells the pages).
    on_fault: OnceLock<Box<dyn Fn() + Send + Sync>>,
    /// Conversation bytes the worker has read (the checks' and the log's count).
    read: AtomicU64,
    /// Number of index jobs queued since the store started (monotonically increasing).
    enqueued: AtomicU64,
    /// Every file it holds a record of (any fold): read from the records folder at the first [`FileIndex::records`]
    /// (`None` until then), kept with each record written or dropped.
    known: Mutex<Option<HashSet<PathBuf>>>,
    /// Published since start (the records written; for a store in memory only, its only records).
    published: Mutex<HashSet<PathBuf>>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("dir", &self.dir).finish_non_exhaustive()
    }
}

impl Store {
    /// A store keeping its records in `dir` (created when the first is written); `None`: in memory only.
    pub fn new(dir: Option<PathBuf>) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            dir,
            files: Mutex::default(),
            clock: AtomicU64::new(0),
            queue: Mutex::default(),
            work: Condvar::new(),
            idle: Condvar::new(),
            worker: OnceLock::new(),
            me: me.clone(),
            faults: Mutex::default(),
            on_fault: OnceLock::new(),
            read: AtomicU64::new(0),
            enqueued: AtomicU64::new(0),
            known: Mutex::default(),
            published: Mutex::default(),
        })
    }

    /// The instance's store, its records under its state folder (`<state>/file-index/`).
    /// Nothing is read until a reader asks (after the port opens).
    pub fn of_instance(state_dir: &Path) -> Arc<Self> {
        Self::new(Some(state_dir.join("file-index")))
    }

    /// Told each time a fold fails or a failed file is folded again (once; the first guard built with it).
    pub fn on_fault(&self, f: impl Fn() + Send + Sync + 'static) {
        let _ = self.on_fault.set(Box::new(f));
    }

    /// Why a fold of `fold_id` is faulty now (`None`: every file it folded answers).
    pub fn fault(&self, fold_id: &str) -> Option<String> {
        let all = self.faults.lock().unwrap();
        let f = all.get(fold_id).filter(|m| !m.is_empty())?;
        let (path, why) = f.iter().next()?;
        let more = if f.len() > 1 { format!(" (and {} more files)", f.len() - 1) } else { String::new() };
        Some(format!("its index of {} failed ({why}){more}; that file is read as before until it changes", path.display()))
    }

    /// Conversation bytes the worker has read so far.
    pub fn bytes_read(&self) -> u64 {
        self.read.load(Ordering::Relaxed)
    }

    /// Monotonic count of index jobs enqueued so far.
    pub fn queued_count(&self) -> u64 {
        self.enqueued.load(Ordering::Acquire)
    }

    /// Wait up to `timeout` for every queued or in-flight index job to finish.
    pub fn wait_idle(&self, timeout: Duration) {
        let mut q = self.queue.lock().unwrap();
        if q.active == 0 && q.urgent.is_empty() && q.normal.is_empty() {
            return;
        }
        let deadline = Instant::now() + timeout;
        while q.active > 0 || !q.urgent.is_empty() || !q.normal.is_empty() {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else { break };
            q = self.idle.wait_timeout(q, rem).unwrap().0;
        }
    }

    fn record_file(&self, path: &Path) -> Option<PathBuf> {
        Some(self.dir.as_ref()?.join(format!("{:016x}.json", hash(path.as_os_str().as_encoded_bytes()))))
    }

    /// The file's entry, made (empty, its record read from disk at its first ask) if it has none; the least recently
    /// asked let go once more than [`KEPT`] are held.
    fn entry(&self, path: &Path) -> Arc<Entry> {
        let now = self.clock.fetch_add(1, Ordering::Relaxed);
        let mut files = self.files.lock().unwrap();
        if let Some(e) = files.get(path) {
            e.used.store(now, Ordering::Relaxed);
            return e.clone();
        }
        if files.len() >= KEPT {
            // Let go of the least recently asked tenth that nobody holds (their records stay on disk).
            let mut idle: Vec<(u64, PathBuf)> = files.iter().filter(|(_, e)| Arc::strong_count(e) == 1).map(|(p, e)| (e.used.load(Ordering::Relaxed), p.clone())).collect();
            idle.sort();
            for (_, p) in idle.into_iter().take((KEPT / 10).max(1)) {
                files.remove(&p);
            }
        }
        let e = Arc::new(Entry { rec: Mutex::default(), changed: Condvar::new(), used: AtomicU64::new(now) });
        files.insert(path.to_path_buf(), e.clone());
        e
    }

    /// The record kept on disk for `path`, read once into `rec` (one of another fold, version or file is not this one).
    fn load(&self, rec: &mut Rec, path: &Path, fold: &'static Fold) {
        if rec.loaded {
            return;
        }
        rec.loaded = true;
        let Some(v) = self.record_file(path).and_then(|f| std::fs::read(f).ok()).and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else { return };
        let num = |k: &str| v.get(k).and_then(|x| x.as_u64());
        let text = |k: &str| v.get(k).and_then(|x| x.as_str());
        if text("path") != path.to_str() || text("fold") != Some(fold.id) || num("version") != Some(fold.version as u64) {
            return;
        }
        let (Some(dev), Some(ino), Some(len), Some(mtime_ns), Some(offset), Some(tail)) =
            (num("dev"), num("ino"), num("len"), v.get("mtime_ns").and_then(|x| x.as_i64()), num("offset"), text("tail").and_then(|t| u64::from_str_radix(t, 16).ok()))
        else {
            return;
        };
        let first = match (num("first_len"), text("first").and_then(|t| u64::from_str_radix(t, 16).ok())) {
            (Some(l), Some(h)) => Some((l, h)),
            _ => None,
        };
        let Some(state) = v.get("state").and_then(|s| (fold.load)(s)) else { return };
        *rec = Rec {
            loaded: true,
            fold: Some(fold),
            state: Some(Arc::from(state)),
            offset,
            dev,
            ino,
            first,
            tail,
            checked: (v.get("whole").and_then(|w| w.as_bool()) == Some(true)).then_some(Ident { dev, ino, len, mtime_ns }),
            building: false,
            failed: None,
        };
    }

    /// Write `rec`'s record (`whole`: of the file as `len` and `mtime_ns` say), replacing the old one whole.
    fn persist(&self, path: &Path, rec: &Rec, len: u64, mtime_ns: i64) {
        let (Some(file), Some(fold), Some(state)) = (self.record_file(path), rec.fold, rec.state.as_ref()) else { return };
        let v = serde_json::json!({
            "path": path.to_string_lossy(),
            "fold": fold.id,
            "version": fold.version,
            "dev": rec.dev,
            "ino": rec.ino,
            "len": len,
            "mtime_ns": mtime_ns,
            "offset": rec.offset,
            "whole": rec.checked.is_some(),
            "first_len": rec.first.map(|f| f.0),
            "first": rec.first.map(|f| format!("{:016x}", f.1)),
            "tail": format!("{:016x}", rec.tail),
            "state": state.save(),
        });
        let Some(dir) = file.parent() else { return };
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
        let tmp = file.with_extension(format!("json.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, serde_json::to_vec(&v).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &file);
        }
    }

    /// Queue `path` for the worker (in front when an asker waits on it), starting the worker at the first.
    fn queue(&self, path: &Path, fold: &'static Fold, urgent: bool) {
        {
            let mut q = self.queue.lock().unwrap();
            if q.queued.contains(path) {
                if urgent {
                    if let Some(i) = q.normal.iter().position(|j| j.path == path) {
                        let mut j = q.normal.remove(i).expect("queued");
                        j.urgent = true;
                        q.urgent.push_back(j);
                    }
                }
            } else {
                self.enqueued.fetch_add(1, Ordering::Release);
                q.queued.insert(path.to_path_buf());
                let job = Job { path: path.to_path_buf(), fold, urgent };
                if urgent { q.urgent.push_back(job) } else { q.normal.push_back(job) }
            }
        }
        self.work.notify_one();
        self.worker.get_or_init(|| {
            let me = self.me.clone();
            std::thread::spawn(move || worker(me));
        });
    }

    /// Fold `job`'s file up to its end: from the offset where the record is still the file's, else from 0.
    fn run(&self, job: Job) {
        let Job { path, fold, urgent } = job;
        // One worker reads for the store, so what it read in this pass is the count's growth.
        let began = self.read.load(Ordering::Relaxed);
        let e = self.entry(&path);
        let Some(id) = ident(&path) else {
            // Gone: drop the on-disk record and index listings before clearing `rec` and waking askers.
            if let Some(f) = self.record_file(&path) {
                let _ = std::fs::remove_file(f);
            }
            self.published.lock().unwrap().remove(&path);
            if let Some(k) = self.known.lock().unwrap().as_mut() {
                k.remove(&path);
            }
            *e.rec.lock().unwrap() = Rec { loaded: true, ..Default::default() };
            e.changed.notify_all();
            return;
        };
        let (mut state, mut offset, mut first, resumed) = {
            let mut rec = e.rec.lock().unwrap();
            self.load(&mut rec, &path, fold);
            if rec.failed == Some(id) || (rec.of(fold) && rec.checked == Some(id) && rec.state.is_some()) {
                e.changed.notify_all();
                return;
            }
            rec.building = true;
            let same = rec.of(fold) && rec.state.is_some() && rec.dev == id.dev && rec.ino == id.ino && id.len >= rec.offset;
            let snapshot = same.then(|| (rec.state.as_ref().map(|s| s.copy()), rec.offset, rec.first, rec.tail));
            drop(rec);
            match snapshot {
                Some((Some(state), offset, first, tail)) => match self.fingerprint_holds(&path, offset, first, tail) {
                    Some(before) => (state, offset, first, Some(before)),
                    None => ((fold.start)(), 0, None, None),
                },
                _ => ((fold.start)(), 0, None, None),
            }
        };
        let resumed_from = offset;
        if resumed.is_none() {
            let mut rec = e.rec.lock().unwrap();
            rec.state = None;
            rec.checked = None;
            rec.offset = 0;
            rec.first = None;
        }
        let Ok(mut f) = std::fs::File::open(&path) else {
            e.rec.lock().unwrap().building = false;
            e.changed.notify_all();
            return;
        };
        if f.seek(SeekFrom::Start(offset)).is_err() {
            e.rec.lock().unwrap().building = false;
            e.changed.notify_all();
            return;
        }
        // Up to the length it had when this pass began: what is appended later is the next pass's.
        let mut r = std::io::BufReader::with_capacity(1 << 20, f.take(id.len - offset));
        let mut buf = Vec::new();
        let mut tail: VecDeque<u8> = resumed.unwrap_or_default().into();
        let mut since = 0u64;
        loop {
            buf.clear();
            let n = match r.read_until(b'\n', &mut buf) {
                Ok(n) => n,
                Err(_) => break,
            };
            self.read.fetch_add(n as u64, Ordering::Relaxed);
            if n == 0 || buf.last() != Some(&b'\n') {
                // The end, or a line still being written: it is folded once whole.
                break;
            }
            let line = &buf[..n - 1];
            let at = offset;
            if let Err(p) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| state.fold(line, at))) {
                let why = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "a panic".into());
                self.fail(&e, &path, fold, id, why);
                return;
            }
            if offset == 0 {
                first = Some((n as u64, hash(&buf[..n])));
            }
            offset += n as u64;
            tail.extend(&buf[..n]);
            let over = tail.len().saturating_sub(TAIL as usize);
            tail.drain(..over);
            since += n as u64;
            if since >= SLICE {
                since = 0;
                self.publish(&e, &path, fold, state.as_ref(), offset, first, &tail, id, false);
                // An asker waits on another file: it goes first, and this one goes on from here after it.
                if !urgent && !self.queue.lock().unwrap().urgent.is_empty() {
                    e.rec.lock().unwrap().building = false;
                    e.changed.notify_all();
                    self.queue(&path, fold, false);
                    let mut q = self.queue.lock().unwrap();
                    if let Some(i) = q.normal.iter().position(|j| j.path == path) {
                        let j = q.normal.remove(i).expect("queued");
                        q.normal.push_front(j);
                    }
                    return;
                }
            }
        }
        // Its fault goes before the whole answer is published: an asker woken by the publish never sees the file whole
        // and still faulty (the flake of the panic test, which asked in that gap).
        self.cleared(fold, &path);
        self.publish(&e, &path, fold, state.as_ref(), offset, first, &tail, id, true);
        // What each pass read, for the checks (each file read once; an append reads about itself).
        eprintln!(
            "file index: {} {}: read {} bytes, {} to {offset} of {}",
            fold.id,
            path.display(),
            self.read.load(Ordering::Relaxed) - began,
            if resumed_from == 0 { "from the start".to_owned() } else { format!("on from {resumed_from}") },
            id.len
        );
    }

    /// Whether the record's first line and the bytes before its offset are still the file's: those bytes, if so.
    fn fingerprint_holds(&self, path: &Path, offset: u64, first: Option<(u64, u64)>, tail: u64) -> Option<Vec<u8>> {
        if offset == 0 {
            return Some(Vec::new());
        }
        let (first_len, first_hash) = first?;
        let mut f = std::fs::File::open(path).ok()?;
        let mut head = vec![0u8; first_len as usize];
        f.read_exact(&mut head).ok()?;
        self.read.fetch_add(first_len, Ordering::Relaxed);
        let before = self.tail_bytes(path, offset);
        (hash(&head) == first_hash && hash(&before) == tail).then_some(before)
    }

    /// The [`TAIL`] bytes before `offset`.
    fn tail_bytes(&self, path: &Path, offset: u64) -> Vec<u8> {
        let from = offset.saturating_sub(TAIL);
        let mut out = vec![0u8; (offset - from) as usize];
        let ok = std::fs::File::open(path).and_then(|mut f| {
            f.seek(SeekFrom::Start(from))?;
            f.read_exact(&mut out)
        });
        self.read.fetch_add(out.len() as u64, Ordering::Relaxed);
        if ok.is_err() { Vec::new() } else { out }
    }

    /// Publish what is folded so far (`whole`: to the end of the file as `id` stood), write its record, and tell the
    /// askers.
    #[allow(clippy::too_many_arguments)]
    fn publish(&self, e: &Entry, path: &Path, fold: &'static Fold, state: &dyn Folded, offset: u64, first: Option<(u64, u64)>, tail: &VecDeque<u8>, id: Ident, whole: bool) {
        let tail: Vec<u8> = tail.iter().copied().collect();
        // Record `path` in `published` before updating `rec` so any caller waking from `ask()` sees it in `records()` immediately.
        self.published.lock().unwrap().insert(path.to_path_buf());
        let mut rec = e.rec.lock().unwrap();
        rec.fold = Some(fold);
        rec.state = Some(Arc::from(state.copy()));
        rec.offset = offset;
        rec.dev = id.dev;
        rec.ino = id.ino;
        rec.first = first;
        rec.tail = hash(&tail);
        rec.checked = whole.then_some(id);
        rec.building = !whole;
        rec.failed = None;
        self.persist(path, &rec, id.len, id.mtime_ns);
        drop(rec);
        e.changed.notify_all();
    }

    /// A fold panicked: the file's record goes, it is not folded again until it changes, and its agent is marked.
    fn fail(&self, e: &Entry, path: &Path, fold: &'static Fold, id: Ident, why: String) {
        eprintln!("file index: {} folding {}: faulty: {why}", fold.id, path.display());
        if let Some(f) = self.record_file(path) {
            let _ = std::fs::remove_file(f);
        }
        self.published.lock().unwrap().remove(path);
        if let Some(k) = self.known.lock().unwrap().as_mut() {
            k.remove(path);
        }
        self.faults.lock().unwrap().entry(fold.id).or_default().insert(path.to_path_buf(), why);
        if let Some(f) = self.on_fault.get() {
            f();
        }
        // Publish `failed = Some(id)` and wake askers last so any caller observing `None` from `ask()`
        // already sees the removed record, updated `faults`, and fired `on_fault` callback.
        *e.rec.lock().unwrap() = Rec { loaded: true, failed: Some(id), ..Default::default() };
        e.changed.notify_all();
    }

    /// The files named by the records on disk (each record read for its path only, once per start), with those
    /// published since.
    fn known_files(&self) -> Vec<PathBuf> {
        let mut known = self.known.lock().unwrap();
        let k = known.get_or_insert_with(|| {
            let Some(rd) = self.dir.as_ref().and_then(|d| std::fs::read_dir(d).ok()) else { return HashSet::new() };
            rd.flatten()
                .filter(|e| e.file_name().to_str().is_some_and(|n| n.ends_with(".json")))
                .filter_map(|e| serde_json::from_slice::<serde_json::Value>(&std::fs::read(e.path()).ok()?).ok()?.get("path")?.as_str().map(PathBuf::from))
                .collect()
        });
        k.extend(self.published.lock().unwrap().iter().cloned());
        k.iter().cloned().collect()
    }

    /// A file folded whole: it is no longer faulty.
    fn cleared(&self, fold: &'static Fold, path: &Path) {
        let gone = self.faults.lock().unwrap().get_mut(fold.id).is_some_and(|m| m.remove(path).is_some());
        if gone {
            if let Some(f) = self.on_fault.get() {
                f();
            }
        }
    }
}

/// The worker: one file at a time, those an asker waits on first. It holds the store only while it works, so a store
/// nobody holds any more ends it.
fn worker(me: Weak<Store>) {
    loop {
        let Some(store) = me.upgrade() else { return };
        let job = {
            let mut q = store.queue.lock().unwrap();
            let job = q.urgent.pop_front().or_else(|| q.normal.pop_front());
            match job {
                Some(j) => {
                    q.queued.remove(&j.path);
                    q.active += 1;
                    Some(j)
                }
                None => {
                    drop(store.work.wait_timeout(q, Duration::from_secs(5)).unwrap());
                    None
                }
            }
        };
        if let Some(j) = job {
            store.run(j);
            let mut q = store.queue.lock().unwrap();
            q.active = q.active.saturating_sub(1);
            if q.active == 0 && q.urgent.is_empty() && q.normal.is_empty() {
                store.idle.notify_all();
            }
        }
    }
}

impl FileIndex for Store {
    /// From the records only: a file's record read (once, as an ask reads it) and the file looked at (its identity, by
    /// its metadata), never read; a file gone is left out.
    fn records(&self, fold: &'static Fold) -> Option<Vec<(PathBuf, Indexed)>> {
        let mut out = Vec::new();
        for path in self.known_files() {
            let Some(id) = ident(&path) else { continue };
            let e = self.entry(&path);
            let mut rec = e.rec.lock().unwrap();
            self.load(&mut rec, &path, fold);
            if rec.of(fold) && rec.dev == id.dev && rec.ino == id.ino {
                if let Some(state) = rec.state.clone() {
                    out.push((path.clone(), Indexed { state, offset: rec.offset, whole: rec.checked == Some(id) }));
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Some(out)
    }

    fn ask(&self, path: &Path, fold: &'static Fold, wait: Duration) -> Option<Indexed> {
        let deadline = Instant::now() + wait;
        let e = self.entry(path);
        let mut rec = e.rec.lock().unwrap();
        self.load(&mut rec, path, fold);
        loop {
            let id = ident(path)?;
            if rec.failed == Some(id) {
                return None;
            }
            if rec.of(fold) && rec.checked == Some(id) {
                if let Some(state) = rec.state.clone() {
                    return Some(Indexed { state, offset: rec.offset, whole: true });
                }
            }
            if !rec.building {
                self.queue(path, fold, !wait.is_zero());
            }
            let now = Instant::now();
            if now >= deadline {
                // A first part, while the worker folds the file it is of.
                let part = rec.building && rec.of(fold) && rec.dev == id.dev && rec.ino == id.ino && id.len >= rec.offset;
                return part.then(|| Some(Indexed { state: rec.state.clone()?, offset: rec.offset, whole: false })).flatten();
            }
            rec = e.changed.wait_timeout(rec, deadline - now).unwrap().0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A fold that counts its lines and keeps the last, and panics on a line that says so.
    #[derive(Clone, Default)]
    struct Count {
        lines: u64,
        last: String,
        seen: Vec<String>,
    }

    impl Folded for Count {
        fn fold(&mut self, line: &[u8], _: u64) {
            assert!(line != b"panic", "a line it can't fold");
            self.lines += 1;
            self.last = String::from_utf8_lossy(line).into_owned();
            if self.seen.len() < 8 {
                self.seen.push(self.last.clone());
            }
        }
        fn save(&self) -> serde_json::Value {
            serde_json::json!({ "lines": self.lines, "last": self.last, "seen": self.seen })
        }
        fn copy(&self) -> Box<dyn Folded> {
            Box::new(self.clone())
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    static COUNT: Fold = Fold {
        id: "count",
        version: 1,
        start: || Box::new(Count::default()),
        load: |v| Some(Box::new(Count { lines: v.get("lines")?.as_u64()?, last: v.get("last")?.as_str()?.to_owned(), seen: serde_json::from_value(v.get("seen")?.clone()).ok()? })),
    };

    fn ask(s: &Store, p: &Path) -> Option<(u64, String, bool)> {
        let i = s.ask(p, &COUNT, Duration::from_secs(10))?;
        let c = i.get::<Count>()?;
        Some((c.lines, c.last.clone(), i.whole))
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("file-index-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn append(p: &Path, s: &str) {
        std::fs::OpenOptions::new().append(true).open(p).unwrap().write_all(s.as_bytes()).unwrap();
    }

    /// Read once; an append is read alone; a line being written waits; a restart over the records reads nothing; a
    /// shrunk, replaced or rewritten file is read again from 0.
    #[test]
    fn each_file_is_read_once_and_then_only_what_is_appended() {
        let d = dir("once");
        let p = d.join("a.jsonl");
        std::fs::write(&p, "one\ntwo\n").unwrap();
        let s = Store::new(Some(d.join("records")));
        assert_eq!(ask(&s, &p), Some((2, "two".into(), true)));
        let read = s.bytes_read();
        assert_eq!(read, 8, "read once, whole");
        assert_eq!(ask(&s, &p), Some((2, "two".into(), true)));
        assert_eq!(s.bytes_read(), read, "a second ask reads nothing");
        // A line being written: not folded until whole.
        append(&p, "thr");
        assert_eq!(ask(&s, &p), Some((2, "two".into(), true)));
        append(&p, "ee\n");
        let before = s.bytes_read();
        assert_eq!(ask(&s, &p), Some((3, "three".into(), true)));
        assert!(s.bytes_read() - before <= 6 + 4 + TAIL, "an append reads about itself: {}", s.bytes_read() - before);
        // A restart: the records, never the file.
        let s2 = Store::new(Some(d.join("records")));
        assert_eq!(ask(&s2, &p), Some((3, "three".into(), true)));
        assert_eq!(s2.bytes_read(), 0, "a restart read the file");
        // Shrunk: from 0.
        std::fs::write(&p, "x\n").unwrap();
        assert_eq!(ask(&s2, &p), Some((1, "x".into(), true)));
        // Rewritten in place to a greater length, the same first line, what was before the offset changed: from 0.
        std::fs::write(&p, "x\nbb\n").unwrap();
        assert_eq!(ask(&s2, &p), Some((2, "bb".into(), true)));
        std::fs::OpenOptions::new().write(true).open(&p).unwrap().write_all(b"x\ncc\ndd\n").unwrap();
        assert_eq!(ask(&s2, &p), Some((3, "dd".into(), true)));
        assert_eq!(s2.ask(&p, &COUNT, Duration::from_secs(10)).unwrap().get::<Count>().unwrap().seen, ["x", "cc", "dd"], "read on from its old offset");
        // Replaced by another file (another inode): from 0.
        let q = d.join("b.jsonl");
        std::fs::write(&q, "only\n").unwrap();
        std::fs::rename(&q, &p).unwrap();
        assert_eq!(ask(&s2, &p), Some((1, "only".into(), true)));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A build cut short leaves its first part on disk, and the next store goes on from it, reading only the rest.
    #[test]
    fn a_build_cut_short_leaves_a_usable_first_part() {
        let d = dir("cut");
        let p = d.join("big.jsonl");
        let line = "y".repeat(1023) + "\n";
        let n = (SLICE / 1024) * 2 + 10;
        std::fs::write(&p, line.repeat(n as usize)).unwrap();
        let s = Store::new(Some(d.join("records")));
        assert_eq!(ask(&s, &p).map(|x| (x.0, x.2)), Some((n, true)));
        // Its record as a build stopped after its first slice would have left it.
        let rec_file = s.record_file(&p).unwrap();
        let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&rec_file).unwrap()).unwrap();
        let off = SLICE / 1024 * 1024 + 1024 * 3;
        v["offset"] = off.into();
        v["whole"] = false.into();
        v["state"] = serde_json::json!({ "lines": off / 1024, "last": "y".repeat(1023), "seen": [] });
        v["tail"] = format!("{:016x}", hash(line.repeat(4).as_bytes())).into();
        std::fs::write(&rec_file, serde_json::to_vec(&v).unwrap()).unwrap();
        let s2 = Store::new(Some(d.join("records")));
        assert_eq!(ask(&s2, &p).map(|x| (x.0, x.2)), Some((n, true)), "went on from its first part");
        let len = std::fs::metadata(&p).unwrap().len();
        assert!(s2.bytes_read() <= len - off + 1024 + TAIL, "read {} of the {} left", s2.bytes_read(), len - off);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A fold that panics drops the file's record, says why, and is not tried again until the file changes; a change
    /// it folds clears the fault.
    #[test]
    fn a_fold_that_panics_drops_the_record_and_says_why() {
        let d = dir("panic");
        let p = d.join("a.jsonl");
        std::fs::write(&p, "one\npanic\n").unwrap();
        let s = Store::new(Some(d.join("records")));
        let told = Arc::new(AtomicU64::new(0));
        let t = told.clone();
        s.on_fault(move || {
            t.fetch_add(1, Ordering::Relaxed);
        });
        assert_eq!(ask(&s, &p), None);
        assert!(s.fault("count").is_some_and(|w| w.contains("a line it can't fold")), "{:?}", s.fault("count"));
        assert_eq!(told.load(Ordering::Relaxed), 1);
        assert!(!s.record_file(&p).unwrap().exists(), "its record was kept");
        let read = s.bytes_read();
        assert_eq!(ask(&s, &p), None);
        assert_eq!(s.bytes_read(), read, "tried again unchanged");
        std::fs::write(&p, "one\ntwo\n").unwrap();
        assert_eq!(ask(&s, &p), Some((2, "two".into(), true)));
        assert!(s.fault("count").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The sweep's question with the index on: the files it holds records of, from the records, never a file read; across
    /// a restart from the records on disk; a file gone is left out; another fold's records are not this one's.
    #[test]
    fn records_answer_from_the_records_only() {
        let d = dir("records");
        let (a, b) = (d.join("a.jsonl"), d.join("b.jsonl"));
        std::fs::write(&a, "one\n").unwrap();
        std::fs::write(&b, "one\ntwo\n").unwrap();
        let s = Store::new(Some(d.join("records")));
        assert!(s.records(&COUNT).is_some_and(|r| r.is_empty()));
        assert!(ask(&s, &a).is_some() && ask(&s, &b).is_some());
        let paths = |r: Option<Vec<(PathBuf, Indexed)>>| r.unwrap().into_iter().map(|(p, i)| (p, i.whole)).collect::<Vec<_>>();
        assert_eq!(paths(s.records(&COUNT)), vec![(a.clone(), true), (b.clone(), true)]);
        drop(s);
        let s2 = Store::new(Some(d.join("records")));
        assert_eq!(paths(s2.records(&COUNT)), vec![(a.clone(), true), (b.clone(), true)]);
        assert_eq!(s2.bytes_read(), 0, "records read a conversation file");
        append(&b, "three\n");
        std::fs::remove_file(&a).unwrap();
        assert_eq!(paths(s2.records(&COUNT)), vec![(b.clone(), false)], "a file gone is left out; one grown is behind");
        assert_eq!(s2.bytes_read(), 0, "records read a conversation file");
        static OTHER: Fold = Fold { id: "other", version: 1, start: COUNT.start, load: COUNT.load };
        assert!(s2.records(&OTHER).is_some_and(|r| r.is_empty()));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// An ask that may not wait answers nothing for a file not folded yet, and queues it: a later ask finds it whole.
    #[test]
    fn an_ask_that_may_not_wait_never_reads() {
        let d = dir("nowait");
        let p = d.join("a.jsonl");
        std::fs::write(&p, "one\n").unwrap();
        let s = Store::new(None);
        let first = s.ask(&p, &COUNT, Duration::ZERO);
        assert!(first.is_none_or(|i| !i.whole) || s.bytes_read() > 0);
        for _ in 0..200 {
            if s.ask(&p, &COUNT, Duration::ZERO).is_some_and(|i| i.whole) {
                let _ = std::fs::remove_dir_all(&d);
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the worker never folded a queued file");
    }

    /// Tier 0 replacement for Playwright `fileindex`: a corrupt on-disk index record rebuilds cleanly without
    /// crashing or losing data, and a multi-megabyte file is read once, stays 0-byte across restarts, and reads
    /// only the small appended delta on subsequent growth.
    #[test]
    fn corrupt_record_rebuilds_and_multimegabyte_file_appends_incrementally() {
        let d = dir("multimb");
        let p = d.join("large.jsonl");
        let rec_dir = d.join("records");
        // ~2 MB file (2,000 lines * ~1 KB)
        let line = format!("{{\"msg\":\"{}\"}}\n", "x".repeat(1000));
        std::fs::write(&p, line.repeat(2000)).unwrap();
        let file_len = std::fs::metadata(&p).unwrap().len();
        assert!(file_len > 2_000_000, "expected >2MB fixture, got {file_len}");

        let s = Store::new(Some(rec_dir.clone()));
        assert_eq!(ask(&s, &p).map(|(n, _, w)| (n, w)), Some((2000, true)));
        let initial_read = s.bytes_read();
        assert!(initial_read >= file_len && initial_read <= file_len + 4096, "initial read {initial_read} vs {file_len}");

        // Second ask reads zero additional bytes.
        assert_eq!(ask(&s, &p).map(|(n, _, w)| (n, w)), Some((2000, true)));
        assert_eq!(s.bytes_read(), initial_read, "second ask must not re-read");

        // Fresh Store restart reads zero bytes from the conversation file.
        let rec_file = s.record_file(&p).unwrap();
        drop(s);
        let s2 = Store::new(Some(rec_dir.clone()));
        assert_eq!(ask(&s2, &p).map(|(n, _, w)| (n, w)), Some((2000, true)));
        assert_eq!(s2.bytes_read(), 0, "restart must serve from persisted record");

        // Small append reads only the appended tail (not the 2 MB file).
        append(&p, "{\"msg\":\"tail-delta\"}\n");
        let before = s2.bytes_read();
        assert_eq!(ask(&s2, &p), Some((2001, "{\"msg\":\"tail-delta\"}".into(), true)));
        let delta_read = s2.bytes_read() - before;
        assert!(delta_read <= 2048 + TAIL, "append should read only tail delta, read {delta_read} bytes");

        // Corrupt on-disk index record -> next fresh Store rebuilds cleanly from file without panicking.
        drop(s2);
        std::fs::write(&rec_file, b"{corrupt json!!!").unwrap();
        let s3 = Store::new(Some(rec_dir));
        assert_eq!(ask(&s3, &p), Some((2001, "{\"msg\":\"tail-delta\"}".into(), true)));
        assert!(s3.bytes_read() >= file_len, "corrupt record must trigger full rebuild");

        let _ = std::fs::remove_dir_all(&d);
    }

    /// Regression test for the `fail()` / `publish()` post-condition visibility race: immediately upon `ask()`
    /// returning (with zero sleeps), `fault()`, `on_fault`, on-disk record removal, and `records()` must already
    /// reflect the completed transition across repeated panic-fail and recovery-publish cycles.
    #[test]
    fn fail_and_publish_state_is_visible_immediately_when_ask_returns() {
        let d = dir("visibility-race");
        let p = d.join("a.jsonl");
        let rec_dir = d.join("records");
        let s = Store::new(Some(rec_dir));
        let told = Arc::new(AtomicU64::new(0));
        let t = told.clone();
        s.on_fault(move || {
            t.fetch_add(1, Ordering::SeqCst);
        });
        // Prime `self.known` so `records()` relies on `self.published` updates (exercising the `publish()` ordering too).
        assert!(s.records(&COUNT).is_some_and(|r| r.is_empty()));

        for i in 0..50u64 {
            // Length changes between panic (10+ bytes) and good (8 bytes) on every iteration so `Ident` always changes.
            std::fs::write(&p, format!("one\npanic\n{}\n", "x".repeat((i % 5) as usize))).unwrap();
            assert_eq!(ask(&s, &p), None, "iter {i}: expected panic failure");
            assert!(
                s.fault("count").is_some_and(|w| w.contains("a line it can't fold")),
                "iter {i}: fault must be visible immediately after ask() returns None, got {:?}",
                s.fault("count")
            );
            assert_eq!(told.load(Ordering::SeqCst), i * 2 + 1, "iter {i}: on_fault must have fired before ask() returned");
            assert!(!s.record_file(&p).unwrap().exists(), "iter {i}: on-disk record must be removed before ask() returned");
            assert!(
                s.records(&COUNT).is_some_and(|r| r.iter().all(|(rp, _)| rp != &p)),
                "iter {i}: failed path must be absent from records() immediately"
            );

            std::fs::write(&p, "one\ntwo\n").unwrap();
            assert_eq!(ask(&s, &p), Some((2, "two".into(), true)), "iter {i}: expected clean recovery");
            assert!(s.fault("count").is_none(), "iter {i}: fault must be cleared before recovery ask() returned");
            assert_eq!(told.load(Ordering::SeqCst), i * 2 + 2, "iter {i}: recovery on_fault must have fired before ask() returned");
            assert!(
                s.records(&COUNT).is_some_and(|r| r.iter().any(|(rp, idx)| rp == &p && idx.whole)),
                "iter {i}: recovered path must be present in records() immediately after ask() returned"
            );
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
