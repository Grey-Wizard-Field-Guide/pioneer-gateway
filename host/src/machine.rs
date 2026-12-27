//! Recent conversations on this machine, from the agents' own records, read only.
//!
//! Each agent's entry (`agent/`) says where its past conversations are and how to read them
//! (its sessions slot: Claude Code's project files, Codex's index from a copy, our harness's talk
//! records), and which of them another program runs now (its running-elsewhere probe). This index
//! asks every entry, keeps each one's cache between scans, and adds the read-only sources that are not agents, each by
//! its own entry in the generated list (`agents::SOURCES`, B8: Zed's own agent's threads, from a copy; they cannot be
//! continued over ACP).
//!
//! **Terminal runs** are conversations nobody sat at: launched from a terminal, non-interactive.
//! Each agent's own marker says so. The host never sends them to the page ("they
//! just confuse things"); they are still indexed here, so they can be left out.
//!
//! **Running elsewhere** checks are read-only; no other process is ever signalled. The host's own
//! agents (its descendants) never count.
//!
//! The index is built once and refreshed on demand at most every 15 s. Nothing in any agent's home
//! or Zed's store is written.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Instant, SystemTime},
};

use crate::agent::{AgentDef, Home, Slot, SlotGuard, SourceCache};

use wire::{AgentKind, Folder, HistoryEvent, RecentRow};

const REFRESH_SECS: u64 = 15;

// A conversation found on the machine and the small readers the agents share live in `agent-slots` (the
// crate split); each read-only source's in its own crate.
pub use agent_slots::machine::Found;

#[derive(Default)]
pub struct MachineIndex {
    /// Each agent's past conversations between scans, by its Recent source.
    caches: HashMap<&'static str, crate::agent::SourceCache>,
    /// Each read-only source's rows and the stamp they were read at, between scans, in [`crate::agent::SOURCES`]'s order.
    sources: Vec<(Option<i64>, Vec<Found>)>,
    refreshed: Option<Instant>,
    /// What ran elsewhere at the last refresh.
    pub live: Live,
    sorted: Vec<Found>,
    /// Where copies of the agents' databases go.
    scratch: PathBuf,
    repo: PathBuf,
    /// Each recorded folder's real path, so a found conversation's folder is the same
    /// string as a project's or a chat's (`~/Projects` is a link here).
    canon: HashMap<PathBuf, PathBuf>,
    /// Every call into an agent's slots goes through it (step 4, `agent-slots-guarded`).
    guard: Arc<SlotGuard>,
    /// The guard's count of changes in what the agents list over ACP at the last refresh (step 8).
    lists_seen: u64,
    /// Each source's own scan of a chat's own folders between asks, by (those folders, source), so a second
    /// ask reads only what changed (C8), at most [`OTHER_HOMES`] of them.
    other: HashMap<(Vec<(&'static str, PathBuf)>, &'static str), crate::agent::SourceCache>,
}

/// How many (folders, source) caches [`MachineIndex::get_in`] keeps; past it they start again empty.
const OTHER_HOMES: usize = 32;

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// What runs on the machine outside this host, by each agent's own probe: its
/// conversations by id → the app; and terminal runs, listed on their own.
#[derive(Default)]
pub struct Live {
    pub ids: HashMap<AgentKind, HashMap<String, String>>,
    pub runs: Vec<(AgentKind, crate::agent::Run)>,
    /// The agents whose probe couldn't tell (said so, timed out or panicked; only with `agent-slots-guarded` on): why.
    /// Every one of their conversations counts as held elsewhere (fails closed, step 4).
    pub held: HashMap<AgentKind, String>,
}

impl Live {
    /// The app running this agent's conversation now, if one is; for an agent whose probe couldn't tell, every one
    /// of its conversations, held by an app Pioneer can't see ([`agent_slots::guard::HELD`]).
    pub fn get(&self, kind: AgentKind, id: &str) -> Option<String> {
        if self.held.contains_key(&kind) {
            return Some(agent_slots::guard::HELD.to_owned());
        }
        self.ids.get(&kind).and_then(|m| m.get(id)).cloned()
    }

    /// Whether this agent's conversations are held only because its probe couldn't tell.
    pub fn held(&self, kind: AgentKind) -> bool {
        self.held.contains_key(&kind)
    }
}

pub fn live(g: &SlotGuard) -> Live {
    let mut out = Live::default();
    for (kind, e) in crate::agent::elsewhere(g, &crate::agent::home()) {
        match e {
            Ok(e) => {
                out.runs.extend(e.runs.into_iter().map(|r| (kind, r)));
                out.ids.insert(kind, e.ids);
            }
            Err(why) => {
                out.held.insert(kind, why);
            }
        }
    }
    out
}

/// One agent's past conversations through the guard: its cache goes in and comes back; a scan that fails (a panic, a
/// timeout) drops it, so its next scan starts from nothing, and lists none of its rows this time (step 4, Plugin
/// principles 3). The other agents' caches are kept.
pub fn scan_one(g: &SlotGuard, d: &'static AgentDef, cache: &mut SourceCache, home: &Home, scratch: &Path) -> Vec<Found> {
    let Some(slot) = d.sessions.as_ref() else { return Vec::new() };
    let scan = slot.scan;
    let (mut c, home, scratch) = (std::mem::take(cache), g.home(d, home), scratch.to_path_buf());
    match g.call(d, Slot::Sessions, move || (scan(&home, &mut c, &scratch), c)) {
        Ok((rows, c)) => {
            *cache = c;
            rows
        }
        Err(_) => Vec::new(),
    }
}

/// One agent's rows in Recent, through the seam of `agent-acp-first` (step 8, [`SlotGuard::first`]): its file reader's
/// scan, as before; or, once it has listed its conversations over ACP, ACP's rows, taking from its file reader only
/// what ACP doesn't give (`agent::acp::rows`). An agent with no file reader lists nothing until it has answered.
pub fn recent_of(g: &SlotGuard, d: &'static AgentDef, caches: &mut HashMap<&'static str, SourceCache>, home: &Home, scratch: &Path) -> Vec<Found> {
    let files = move || match d.sessions.as_ref() {
        Some(slot) => scan_one(g, d, caches.entry(slot.source).or_default(), home, scratch),
        None => Vec::new(),
    };
    g.first(d, files, |listed, mut files| crate::agent::acp::rows(d, listed, files()))
}

impl MachineIndex {
    pub fn new(scratch: PathBuf, repo: PathBuf, guard: Arc<SlotGuard>) -> Self {
        Self { scratch, repo, guard, ..Default::default() }
    }

    /// Bring the index up to date (at most every 15 s unless forced).
    pub fn refresh(&mut self, force: bool) {
        // What an agent lists over ACP changed since (step 8; never with `agent-acp-first` off): read again now.
        let force = force || self.guard.lists_seen() != self.lists_seen;
        if !force && self.refreshed.is_some_and(|t| t.elapsed().as_secs() < REFRESH_SECS) {
            return;
        }
        let h = home();
        let agents = crate::agent::home().with_repo(&self.repo);
        let live = live(&self.guard);
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        // Each agent's past conversations, by its own scan of its own records.
        let mut found: Vec<Found> = Vec::new();
        for d in crate::agent::families() {
            for mut f in recent_of(&self.guard, d, &mut self.caches, &agents, &self.scratch) {
                f.ran_in = crate::agent::of_kind(f.kind).and_then(crate::agent::folder::found_in);
                f.elsewhere = live.get(f.kind, &f.id);
                f.open_elsewhere = f.elsewhere.is_some();
                found.push(f);
            }
        }
        self.lists_seen = self.guard.lists_seen();
        // Runs going now, as their agent lists them (a terminal run of an agent that runs from a checkout only while
        // it is offered: its checkout configured).
        let runs: Vec<Found> = live
            .runs
            .iter()
            .filter(|(kind, _)| crate::agent::of_kind(*kind).is_none_or(|d| d.checkout.is_none()) || !self.repo.as_os_str().is_empty())
            .filter_map(|(kind, r)| {
                let d = crate::agent::of_kind(*kind)?;
                let (run_row, r) = (d.elsewhere.as_ref()?.run_row?, r.clone());
                self.guard.call(d, Slot::Elsewhere, move || run_row(&r, now)).ok()
            })
            .collect();
        self.live = live;
        // Each read-only source that is not an agent, by its entry, from a copy.
        self.sources.resize_with(crate::agent::SOURCES.len(), Default::default);
        for (s, (stamp, rows)) in crate::agent::SOURCES.iter().zip(self.sources.iter_mut()) {
            (s.scan)(&h, stamp, rows, &self.scratch);
        }
        let mut all: Vec<Found> = found.into_iter().chain(self.sources.iter().flat_map(|(_, rows)| rows.iter().cloned())).chain(runs).collect();
        for f in all.iter_mut() {
            let real = self.canon.entry(f.cwd.clone()).or_insert_with(|| f.cwd.canonicalize().unwrap_or_else(|_| f.cwd.clone()));
            f.cwd = real.clone();
        }
        all.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
        self.sorted = all;
        self.refreshed = Some(Instant::now());
    }

    pub fn all(&self) -> &[Found] {
        &self.sorted
    }

    pub fn scratch(&self) -> &Path {
        &self.scratch
    }

    pub fn get(&self, source: &str, id: &str) -> Option<Found> {
        self.sorted.iter().find(|f| f.source == source && f.id == id).cloned()
    }

    #[cfg(test)]
    pub fn set_found_for_test(&mut self, found: Vec<Found>) {
        self.sorted = found;
        self.refreshed = Some(Instant::now());
    }

    /// A conversation as its agent lists it in the records of `home` (a chat's own folder, [`HostState::
    /// home_for`]): the index when `home` is the folder in use now (always, with the flag off), else that source's
    /// own scan of `home`, with a cache kept per (folders, source) so a second ask reads only what changed.
    ///
    /// [`HostState::home_for`]: crate::server::HostState::home_for
    pub fn get_in(&mut self, home: &crate::agent::Home, source: &str, id: &str) -> Option<Found> {
        let now = crate::agent::home();
        if home.folders == now.folders {
            return self.get(source, id);
        }
        let d = crate::agent::families().find(|d| d.sessions.as_ref().is_some_and(|s| s.source == source))?;
        let home_ = home.clone().with_repo(&self.repo);
        let key = (home.folders.clone(), d.sessions.as_ref()?.source);
        if !self.other.contains_key(&key) && self.other.len() >= OTHER_HOMES {
            self.other.clear();
        }
        let cache = self.other.entry(key).or_default();
        scan_one(&self.guard, d, cache, &home_, &self.scratch).into_iter().find(|f| f.id == id)
    }
}

/// What a row open in another app says, everywhere it is shown.
pub fn open_elsewhere_note(app: &str) -> String {
    format!("Live in {app} — Start here once it lets go")
}

/// A folder for a row (no git call: a branch per row would cost a process each).
pub fn row_folder(cwd: &Path) -> Folder {
    Folder {
        path: cwd.display().to_string(),
        name: cwd.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| cwd.display().to_string()),
        display: crate::home_relative(cwd),
        branch: None,
    }
}

pub fn row(f: &Found) -> RecentRow {
    RecentRow {
        id: f.id.clone(),
        kind: f.kind,
        source: f.source.to_owned(),
        title: f.title.clone(),
        folder: row_folder(&f.cwd),
        updated_at: crate::rfc3339(f.updated),
        entry: None,
        resumable: f.resumable && !f.open_elsewhere,
        note: match &f.elsewhere {
            // What its agent's row says while another app runs it, else "Live in …".
            Some(app) => Some(match running_note(f) {
                Some(note) => note.replace("{app}", app),
                None => crate::machine::open_elsewhere_note(app),
            }),
            None => f.note.clone(),
        },
        open_elsewhere: f.open_elsewhere,
        terminal_run: f.terminal.map(str::to_owned),
    }
}

/// What a found conversation's row says while another app runs it, from its agent's past conversations' slot (the
/// entry listing it under its source).
fn running_note(f: &Found) -> Option<&'static str> {
    crate::agent::families().find_map(|d| d.sessions.as_ref().filter(|s| s.source == f.source)?.running_note)
}

/// A read-only conversation as numbered events the thread draws: a read-only source's row (by its entry), or a talk record. With
/// `agent-file-index` on, an entry that reads its events from the record's text is handed the text `talks` kept, read
/// on from where it was (C10): a record opened again reads only what was appended.
pub fn read_only(g: &SlotGuard, found: &Found, scratch: &Path, talks: &Talks) -> Vec<HistoryEvent> {
    match crate::agent::source(found.source) {
        // A read-only source that is not an agent (B8), by its entry.
        Some(s) => return (s.read_only)(found, &home(), scratch),
        // Another agent's read-only conversation, by its entry (a talk record).
        None => {
            let d = crate::agent::of_kind(found.kind);
            let Some((d, s)) = d.and_then(|d| Some((d, d.sessions.as_ref()?))) else { return Vec::new() };
            if let (Some(text_of), Some(path)) = (s.read_only_text, found.path.as_ref()) {
                let Some(text) = talks.text(path) else { return Vec::new() };
                let found = found.clone();
                return g.call(d, Slot::Sessions, move || text_of(&found, &text)).unwrap_or_default();
            }
            if let Some(read) = s.read_only {
                let found = found.clone();
                return g.call(d, Slot::Sessions, move || read(&found)).unwrap_or_default();
            }
        }
    }
    Vec::new()
}

/// How many records [`Talks`] keeps; past it the one used longest ago goes.
const TALKS: usize = 32;
/// The bytes at each end of what was kept that must still be the file's for it to be read on from there.
const TALK_CHECK: usize = 4096;

/// What was read of each read-only record (a talk record) while the host runs (C10, `agent-file-index`): its bytes and
/// the file's identity, so it is read on from its end. A file that shrank, was replaced (another dev/ino) or no longer
/// starts or ends (at the kept length) with the kept bytes is read again from its start.
#[derive(Default)]
pub struct Talks(std::sync::Mutex<(HashMap<PathBuf, (u64, u64, Vec<u8>, u64)>, u64)>);

impl Talks {
    /// The record's whole text (`None`: unreadable, or not UTF-8, as a whole read would say).
    pub fn text(&self, path: &Path) -> Option<String> {
        use std::io::{Read, Seek, SeekFrom};
        use std::os::unix::fs::MetadataExt;
        let mut f = std::fs::File::open(path).ok()?;
        let m = f.metadata().ok()?;
        let kept = self.0.lock().unwrap_or_else(|e| e.into_inner()).0.remove(path);
        let mut bytes = match kept {
            Some((dev, ino, b, _)) if dev == m.dev() && ino == m.ino() && m.len() >= b.len() as u64 => {
                let n = b.len();
                let head = n.min(TALK_CHECK);
                let mut start = vec![0u8; head];
                let mut end = vec![0u8; head];
                let same = f.read_exact(&mut start).is_ok()
                    && f.seek(SeekFrom::Start((n - head) as u64)).is_ok()
                    && f.read_exact(&mut end).is_ok()
                    && start == b[..head]
                    && end == b[n - head..];
                if same { b } else { Vec::new() }
            }
            _ => Vec::new(),
        };
        f.seek(SeekFrom::Start(bytes.len() as u64)).ok()?;
        f.read_to_end(&mut bytes).ok()?;
        let text = String::from_utf8(bytes.clone()).ok();
        let mut k = self.0.lock().unwrap_or_else(|e| e.into_inner());
        k.1 += 1;
        let used = k.1;
        if k.0.len() >= TALKS {
            if let Some(old) = k.0.iter().min_by_key(|(_, v)| v.3).map(|(p, _)| p.clone()) {
                k.0.remove(&old);
            }
        }
        k.0.insert(path.to_path_buf(), (m.dev(), m.ino(), bytes, used));
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// C8: a chat's own folders are scanned with a cache kept per (folders, source), so asking again reads only what
    /// changed; the answer is the same as a fresh scan's.
    #[test]
    fn a_chats_own_folders_keep_their_scan_between_asks() {
        let dir = std::env::temp_dir().join(format!("pc-getin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let proj = dir.join("claude/projects/-work");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(dir.join("work")).unwrap();
        let cwd = dir.join("work").display().to_string();
        std::fs::write(proj.join("s1.jsonl"), format!("{{\"type\":\"user\",\"cwd\":{cwd:?},\"message\":{{\"content\":\"Hello there\"}}}}\n")).unwrap();
        let home = crate::agent::home().with_dir("CLAUDE_CONFIG_DIR", &dir.join("claude"));
        let on = SlotGuard::new_with(Some(crate::agent::index::Store::new(None)));
        let mut m = MachineIndex::new(dir.join("scratch"), PathBuf::new(), on);
        let first = m.get_in(&home, "claude-code", "s1").expect("listed");
        assert_eq!(first.title, "Hello there");
        let key = (home.folders.clone(), "claude-code");
        assert_eq!(m.other.len(), 1);
        assert!(m.other[&key].files.contains_key(&proj.join("s1.jsonl")));
        // Asked again: the same cache, the same answer.
        assert_eq!(format!("{:?}", m.get_in(&home, "claude-code", "s1")), format!("{:?}", Some(first)));
        assert_eq!(m.other.len(), 1);
        // Past the cap they start again empty.
        for i in 0..OTHER_HOMES {
            let h = crate::agent::home().with_dir("CLAUDE_CONFIG_DIR", &dir.join(format!("none{i}")));
            let _ = m.get_in(&h, "claude-code", "s1");
        }
        assert!(m.other.len() <= OTHER_HOMES);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// C10: a record read again is read on from what was kept: the same text as a whole read after an append, a
    /// shrink, a replacement and an in-place rewrite.
    #[test]
    fn a_talk_record_read_again_goes_on_from_what_was_kept() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("pc-talks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("talk.md");
        let whole = |p: &Path| std::fs::read_to_string(p).ok();
        let t = Talks::default();
        std::fs::write(&p, "# talk\n**you:** hello\n").unwrap();
        assert_eq!(t.text(&p), whole(&p));
        assert_eq!(t.text(&p), whole(&p));
        std::fs::OpenOptions::new().append(true).open(&p).unwrap().write_all(b"**builder:** hi\n").unwrap();
        assert_eq!(t.text(&p), whole(&p));
        std::fs::write(&p, "# talk\n").unwrap();
        assert_eq!(t.text(&p), whole(&p));
        std::fs::write(&p, "# talk\n**you:** again, rewritten\n").unwrap();
        assert_eq!(t.text(&p), whole(&p));
        // The same length, rewritten in place.
        let mut f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
        f.write_all(b"# TALK").unwrap();
        drop(f);
        assert_eq!(t.text(&p), whole(&p));
        let other = dir.join("other.md");
        std::fs::write(&other, "# another\n").unwrap();
        std::fs::rename(&other, &p).unwrap();
        assert_eq!(t.text(&p), whole(&p));
        std::fs::write(&p, [0xffu8, 0xfe]).unwrap();
        assert_eq!(t.text(&p), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
