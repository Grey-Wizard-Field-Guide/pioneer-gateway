//! The behaviour suite (Crates, audit 2; step 2 of "Agent readers: the existing slots made general"): the declaration
//! test proves every slot is filled or explained; this proves a filled slot behaves. One suite, the same for every
//! agent: each agent crate calls [`run`] from its own tests with its own sample files (`samples/` in its crate folder),
//! so only the samples differ. Built only with the `suite` feature, which the agent crates take as a dev-dependency.
//!
//! Step 2's cases are what today's slots can show: the entry declares every slot; its past conversations are listed
//! the same from a fresh cache and from a kept one; a listed conversation's own file is found and reads into events,
//! the same each time, and a name that is not plain finds no file; a finished sub-agent's file, title and key are the
//! same on every call; with nothing else running, nothing is running elsewhere; its "always" answers read the same
//! each time, under its prefix. Step 4 adds: its Running elsewhere, called through the guard, is held closed when it
//! says "can't tell", panics or overruns its limit, and passes its answer through unchanged when it can tell. Step 5
//! adds the answer-shaped slots (interface 2): a history stream reads the same events as today's line reader, ends
//! where it caught up, and opened again from there gives only what was added, holding back a line still being written
//! and starting again on a file that was replaced; a line in a changed format makes it step aside, never answer
//! wrongly, and the place stays before it; a sub-agent answered whole is today's key, title, task and events; running
//! elsewhere with its format check answers as today on the samples, and "can't tell" on a record in a changed shape
//! (`samples/changed/`, where the agent has one). Step 6 (interface 3) adds: memory's lock key of a conversation's own file
//! the same on every call and across a restart (a fresh home over the same files), a finished sub-agent's the same as
//! its parent's; and every reader answering the same when handed only its own folder ([`Home::only`]).
//!
//! One index per conversation file (`agent-file-index`, still interface 3) adds, for an agent with a fold
//! ([`AgentDef::fold`]): folding a whole file gives the same state as folding any first part of it and then the rest,
//! and as keeping a first part's state on disk and reading it back before the rest; and every reader handed an index
//! ([`index::Folding`]) answers as today's reader of the file: its past conversations, history from any of its times, its
//! finished sub-agents, its saved settings and its lock keys.
//!
//! The sweep asks every agent (`memory-sweep-every-agent`, still interface 3) adds, for an agent that answers which
//! conversations it has ([`crate::MemoryKeys::conversations`]): only its top-level conversations (every listed
//! conversation's own file, never a finished sub-agent's), the same list on every call and across a restart, and only
//! from its own folder (the same answer handed only its own folder; each document in that folder, or one of the spool
//! documents it was handed), with no conversation file opened to answer (every one made unreadable, the same answer).
//!
//! Pages from the chat's own agent (B14; its `page_marker` part of interface 4) adds what
//! an entry says of the pages it shows: a page marker or a folder of pages only from an agent that shows pages
//! ([`AgentDef::BASE`] shows none), each well formed ([`pages`]).
//!
//! Each agent names the folders its start is handed (`agents-get-only-their-folders`, interface 4; B15) adds
//! [`start_folders`]: it gets each folder its entry names and nothing else, and its start uses exactly those.
//!
//! Each agent declares its route and its label (`agents-declare-route-and-label`, interface 4) adds: every entry
//! declares how its chats reach memory and the label they go under ([`crate::MemoryKeys::capture`]), a label memory's
//! client takes; one memory reads the own files of has a history slot to find its file by, and its label is one its
//! files are sent under; one sent from this app's record has words for memory's reports; and the route it declares is
//! the one the Gateway worked out from its shape before (so turning the flag on moves no chat). [`AgentDef::BASE`]
//! declares none: not captured.
//!
//! The samples are invented records laid out the way the agent keeps them (as `checks/regress.py` lays out its own;
//! `ADDING-AN-AGENT.md`: "Never copy a real record"). A database is kept as its SQL text (`*.sql`, no binaries in
//! git) and built in the copy with `sqlite3`, `{ROOT}` in it standing for the copy's folder.

use std::{
    collections::HashSet,
    io::BufRead,
    path::{Path, PathBuf},
};

use crate::{
    index,
    AgentDef, Elsewhere, Home, Procs, RulesSource, SourceCache, declares_every_slot, guard,
    history::{self, From, HistoryAt},
    mirror::Ev,
};

/// An agent crate's samples, copied into a throwaway folder (nothing in the crate is ever written), removed on drop.
///
/// Layout of `samples/`, every part optional: `home/` (`$HOME`: `.claude/`, `.codex/` under it), `repo/` (the harness
/// checkout, its `talks/`), `folder/` (a folder whose own "always" answers are read), `subagents.tsv` (one finished
/// sub-agent a line: the parent's id, a tab, the sub-agent as the agent names it), `changed/` (laid over the copy for
/// the changed-format cases of running elsewhere: a record of a running chat in a shape the reader does not know).
pub struct Samples {
    pub root: PathBuf,
    pub home: Home,
    pub scratch: PathBuf,
    pub folder: PathBuf,
    pub subagents: Vec<(String, String)>,
}

impl Samples {
    /// A fresh copy of `dir` (an agent crate's `samples/`; missing: no samples), its home made for the agents `defs`
    /// (each one's own folder as its entry declares it, under the samples' `home/`).
    pub fn copy(dir: &Path, defs: &[&AgentDef]) -> Self {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!("agent-samples-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("a throwaway folder");
        if dir.is_dir() {
            copy_dir(dir, &root);
        }
        let root = root.canonicalize().expect("the copy");
        build_databases(&root, &root);
        let home_dir = root.join("home");
        let home = Home::with_vars(defs, |k| (k == "HOME").then(|| home_dir.clone())).with_repo(&root.join("repo"));
        let subagents = std::fs::read_to_string(root.join("subagents.tsv"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .map(|(p, c)| (p.trim().to_owned(), c.trim().to_owned()))
            .collect();
        Self { scratch: root.join("scratch"), folder: root.join("folder"), home, subagents, root }
    }
}

impl Drop for Samples {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("a folder in the copy");
    for e in std::fs::read_dir(from).expect("the samples").flatten() {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            copy_dir(&src, &dst);
        } else {
            std::fs::copy(&src, &dst).expect("a sample file");
        }
    }
}

/// Each `<name>.sql` becomes the database `<name>` beside it (`state_5.sqlite.sql` → `state_5.sqlite`).
fn build_databases(dir: &Path, root: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            build_databases(&p, root);
        } else if p.extension().is_some_and(|x| x == "sql") {
            let sql = std::fs::read_to_string(&p).expect("a sample database's SQL").replace("{ROOT}", &root.display().to_string());
            let db = p.with_extension("");
            let ok = std::process::Command::new("sqlite3").arg(&db).arg(&sql).status().is_ok_and(|s| s.success());
            assert!(ok, "sqlite3 could not build {} from its SQL", db.display());
            std::fs::remove_file(&p).ok();
        }
    }
}

/// Every case, on these samples; a failure panics naming the agent and the case.
pub fn run(def: &AgentDef, s: &Samples) {
    declares(def);
    let rows = past_conversations(def, s);
    history(def, s, &rows);
    streams(def, s, &rows);
    subagents(def, s);
    children(def, s);
    elsewhere(def, s);
    held_closed(def, s);
    elsewhere_checked(def, s);
    rules(def, s);
    lock_keys(def, s, &rows);
    own_folder_only(def, s, &rows);
    folds_in_parts(def, s, &rows);
    index_answers_as_today(def, s, &rows);
    conversations(def, s, &rows);
    pages(def);
    captures(def, s);
    start_folders(def);
}

/// The folders its start is handed (B15, `agents-get-only-their-folders`, interface 4): found where the Gateway keeps
/// them, it gets each folder its entry names and nothing else ([`AgentDef::BASE`] names none, so gets none); and what
/// its start uses, it names: its program and its folder's arguments, given every folder the Gateway keeps, carry only
/// the ones it names, and given only its own, carry each of those.
pub fn start_folders(def: &AgentDef) {
    use crate::{FoldersAt, GivenFolders, LaunchCtx, StartFolders};
    let id = def.id;
    assert_eq!(AgentDef::BASE.start_folders, StartFolders::NONE, "start_folders: BASE names a folder");
    let at = FoldersAt { app: PathBuf::from("/$APP"), state: PathBuf::from("/$STATE"), review: PathBuf::from("/$REVIEW") };
    assert_eq!(StartFolders::NONE.find(&at), GivenFolders::default(), "start_folders: naming none finds one");
    let f = def.start_folders;
    let given = f.find(&at);
    assert_eq!(given.program.is_some(), f.program.is_some(), "{id}: start_folders: its program's folder");
    assert_eq!(given.sessions.is_some(), f.sessions.is_some(), "{id}: start_folders: its sessions folder");
    assert_eq!(given.review.is_some(), f.review, "{id}: start_folders: the review folder");
    for (what, p, under) in [("program", &given.program, &at.app), ("sessions", &given.sessions, &at.state)] {
        if let Some(p) = p {
            assert!(p.starts_with(under) && p != under, "{id}: start_folders: its {what} folder {} is not one in {}", p.display(), under.display());
            assert!(!p.components().any(|c| matches!(c, std::path::Component::ParentDir)), "{id}: start_folders: its {what} folder {} leaves {}", p.display(), under.display());
        }
    }
    assert!(given.review.as_ref().is_none_or(|r| r == &at.review), "{id}: start_folders: the review folder is the Gateway's");
    // Its start, handed every folder the Gateway keeps (as before the flag): only the ones it names appear.
    let every = GivenFolders { program: Some(at.app.join("$ANY")), sessions: Some(at.state.join("$ANY")), review: Some(at.review.clone()) };
    let start = |g: &GivenFolders| {
        let mut out = def.launch_argv(g.program());
        if let Some(pf) = def.launch.per_folder {
            out.extend(pf(&LaunchCtx { folder: "/$FOLDER", mode: "$MODE".into(), review_dir: g.review(), session_dir: g.sessions() }));
        }
        out.join("\n")
    };
    let all = start(&every);
    for (what, named, p) in [("program", f.program.is_some(), &every.program), ("sessions", f.sessions.is_some(), &every.sessions), ("review", f.review, &every.review)] {
        let p = p.as_ref().unwrap().display().to_string();
        assert!(named || !all.contains(&p), "{id}: start_folders: its start uses the {what} folder but its entry doesn't name it");
    }
    // Handed only its own: each one it names is in its start.
    let own = start(&given);
    for p in [&given.program, &given.sessions, &given.review].into_iter().flatten() {
        assert!(own.contains(&p.display().to_string()), "{id}: start_folders: it names {} but its start doesn't use it", p.display());
    }
}

/// What it says of the pages it shows (B14, interface 4): an older page marker or a
/// folder of pages only from an agent that shows pages ([`AgentDef::BASE`]: shows none, so none of either); a marker is
/// an opening the older reference's `file="…"}` follows, never empty, never the current form's private-use opening, never
/// spanning a line; a folder is under `$HOME`, relative, never leaving it.
pub fn pages(def: &AgentDef) {
    let id = def.id;
    let q = &def.quirks;
    if !q.shows_pages {
        assert!(def.page_marker.is_none(), "{id}: pages: a page marker, but it shows no pages");
        assert!(q.pages.is_none(), "{id}: pages: a folder of pages, but it shows no pages");
        return;
    }
    if let Some(m) = def.page_marker {
        assert!(!m.trim().is_empty() && m.trim() == m, "{id}: pages: its marker {m:?} is empty or padded");
        assert!(!m.contains('\n') && !m.contains('\u{e200}') && !m.contains('"'), "{id}: pages: its marker {m:?} can't open a reference");
        assert!(m.ends_with('{'), "{id}: pages: its marker {m:?} doesn't open the `file=\"…\"}}` that follows it");
    }
    if let Some(p) = q.pages {
        let path = Path::new(p);
        assert!(!p.is_empty() && path.is_relative(), "{id}: pages: its folder {p:?} isn't under $HOME");
        assert!(!path.components().any(|c| matches!(c, std::path::Component::ParentDir)), "{id}: pages: its folder {p:?} leaves $HOME");
    }
}

/// Whether `label` has the shape of a label memory's client takes (`^[a-z0-9][a-z0-9_-]{0,63}$`).
fn a_label(label: &str) -> bool {
    let mut c = label.chars();
    c.next().is_some_and(|f| f.is_ascii_lowercase() || f.is_ascii_digit()) && c.all(|x| x.is_ascii_lowercase() || x.is_ascii_digit() || x == '-' || x == '_') && label.len() <= 64
}

/// Its route and label, declared (interface 4): see the module's words. [`AgentDef::BASE`] declares none.
pub fn captures(def: &AgentDef, _s: &Samples) {
    use crate::{Capture, MemoryRoute};
    let id = def.id;
    assert_eq!(AgentDef::BASE.memory_keys.capture, None, "captures: BASE declares no route (not captured)");
    let Some(c) = def.memory_keys.capture else { panic!("captures: {id} declares no route and label") };
    assert!(a_label(c.label()), "captures: {id}: its label {:?} is not one memory's client takes", c.label());
    match c {
        Capture::OwnFiles { label } => {
            assert!(def.history.is_some(), "captures: {id}: memory reads its own files, but it has no history slot to find one by");
            assert!(def.memory_keys.hosts.contains(&label), "captures: {id}: its label {label} is not one its files are sent under");
            assert_eq!(def.memory.label(), Some(label), "captures: {id}: its route's label");
        }
        Capture::Record { called, .. } => {
            assert!(!called.trim().is_empty(), "captures: {id}: no words for memory's reports");
            assert!(def.history.is_none() && matches!(def.memory, MemoryRoute::Host { .. }), "captures: {id}: declared sent from this app's record, but its shape said otherwise before");
        }
    }
}

/// The entry declares every slot, filled or not offered in words, for this interface.
pub fn declares(def: &AgentDef) {
    if let Err(e) = declares_every_slot(def) {
        panic!("declares: {e}");
    }
}

fn ids(rows: &[crate::machine::Found]) -> Vec<String> {
    let mut v: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
    v.sort();
    v
}

/// Its past conversations: listed from the samples, each under its own source and kind, once; the same from a kept
/// cache and from a fresh one. A conversation that can't be continued reads into numbered events, the same each time.
pub fn past_conversations(def: &AgentDef, s: &Samples) -> Vec<crate::machine::Found> {
    let Some(slot) = &def.sessions else { return vec![] };
    let mut cache = SourceCache::default();
    let rows = (slot.scan)(&s.home, &mut cache, &s.scratch);
    let id = def.id;
    assert!(!rows.is_empty(), "{id}: past conversations: the samples hold none it lists");
    for r in &rows {
        assert!(r.source == slot.source && r.kind == def.kind, "{id}: past conversations: {} is listed as {} / {:?}", r.id, r.source, r.kind);
    }
    assert_eq!(ids(&rows).len(), rows.iter().map(|r| &r.id).collect::<HashSet<_>>().len(), "{id}: past conversations: one listed twice");
    assert_eq!(ids(&(slot.scan)(&s.home, &mut cache, &s.scratch)), ids(&rows), "{id}: past conversations: a kept cache lists others");
    assert_eq!(ids(&(slot.scan)(&s.home, &mut SourceCache::default(), &s.scratch)), ids(&rows), "{id}: past conversations: a fresh cache lists others");
    if let Some(read_only) = slot.read_only {
        let mut any = false;
        for r in &rows {
            let evs = read_only(r);
            assert!(evs.iter().enumerate().all(|(i, e)| e.seq == i as u64), "{id}: read-only {}: events not numbered in order", r.id);
            assert_eq!(read_only(r), evs, "{id}: read-only {}: reads differently a second time", r.id);
            // From its text handed in (C10): the same events.
            if let (Some(text_of), Some(text)) = (slot.read_only_text, r.path.as_ref().and_then(|p| std::fs::read_to_string(p).ok())) {
                assert_eq!(text_of(r, &text), evs, "{id}: read-only {}: reads differently from its text handed in", r.id);
            }
            any |= !evs.is_empty();
        }
        assert!(any, "{id}: read-only: no listed conversation reads into events");
    }
    rows
}

/// Every line of `file` through the entry's line reader (`side`: a sub-agent's own file).
fn read_file(def: &AgentDef, file: &Path, side: bool) -> Vec<Ev> {
    let line = def.history.as_ref().expect("a history slot").line;
    let (mut open_turn, mut out) = (false, Vec::new());
    let f = std::fs::File::open(file).unwrap_or_else(|e| panic!("{}: {}: {e}", def.id, file.display()));
    for l in std::io::BufReader::new(f).lines().map_while(Result::ok) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&l) {
            line(&v, side, &mut open_turn, &mut out);
        }
    }
    out
}

/// Reading without starting: the listed conversations' own files are found among the samples and read into events,
/// the same each time; a name that is not plain finds no file.
pub fn history(def: &AgentDef, s: &Samples, rows: &[crate::machine::Found]) {
    let Some(slot) = &def.history else { return };
    let id = def.id;
    assert!(!slot.needs_index || def.sessions.is_some(), "{id}: history: found through Recent's index, but it lists none");
    for bad in ["../../etc/passwd", "", "a/../../b"] {
        assert_eq!((slot.file)(&s.home, bad, None), None, "{id}: history: {bad:?} finds a file");
    }
    // A listed conversation may have no file of its own (an index row naming none); every one that has reads.
    let mut any = false;
    for r in rows {
        let Some(file) = (slot.file)(&s.home, &r.id, slot.needs_index.then_some(r)) else { continue };
        assert!(file.is_file() && file.starts_with(&s.root), "{id}: history: {} is not a sample file", file.display());
        let evs = read_file(def, &file, false);
        assert_eq!(read_file(def, &file, false), evs, "{id}: history {}: reads differently a second time", r.id);
        any |= !evs.is_empty();
    }
    assert!(any, "{id}: history: no listed conversation reads into events");
}

/// Every event of a stream until it catches up or steps aside (unguarded: the suite reads the agent itself).
fn follow_all(follow: fn(HistoryAt) -> history::Stream, at: HistoryAt) -> (Vec<Ev>, Result<Option<HistoryAt>, String>) {
    history::read_all(follow(at))
}

fn append(file: &std::path::Path, text: &[u8]) {
    use std::io::Write;
    std::fs::OpenOptions::new().append(true).open(file).and_then(|mut f| f.write_all(text)).expect("a sample file to append to");
}

/// Step 5: history answer-shaped. Opened from the start, the stream reads the same events as today's line reader and
/// ends where it caught up (the file's end); opened at its end, nothing; opened again from where it stopped, only what
/// was added: a line still being written waits, and once whole is read; a file replaced by a shorter one is read again
/// from its start. A line in a changed format makes it step aside with nothing wrong read, and the place stays before
/// that line. A name that is not plain opens nothing.
pub fn streams(def: &AgentDef, s: &Samples, rows: &[crate::machine::Found]) {
    let Some(slot) = &def.history else { return };
    let id = def.id;
    for bad in ["../../etc/passwd", "", "a/../../b"] {
        assert_eq!((slot.open)(&s.home, bad, None, From::Start), None, "{id}: streams: {bad:?} opens a history");
    }
    let mut any = false;
    for r in rows {
        let found = slot.needs_index.then_some(r);
        let Some(at) = (slot.open)(&s.home, &r.id, found, From::Start) else { continue };
        let file = (slot.file)(&s.home, &r.id, found).unwrap_or_else(|| panic!("{id}: streams: {} opens a history but has no file", r.id));
        assert_eq!((at.offset, at.child), (0, false), "{id}: streams {}: opened from the start at {at:?}", r.id);
        // Put back as it was once this case is done: the other cases read the same samples.
        let original = std::fs::read(&file).unwrap();
        // The same events as today's reader, and caught up at the end.
        let (evs, end) = follow_all(slot.follow, at);
        assert_eq!(evs, read_file(def, &file, false), "{id}: streams {}: reads other events than today's reader", r.id);
        let end = end.unwrap_or_else(|why| panic!("{id}: streams {}: stepped aside on its own sample ({why})", r.id)).expect("a place");
        let len = std::fs::metadata(&file).unwrap().len();
        assert_eq!(end.offset, len, "{id}: streams {}: caught up short of the end", r.id);
        // Opened at its end: nothing.
        let at_end = (slot.open)(&s.home, &r.id, found, From::End).expect("opened at its end");
        assert_eq!((at_end.offset, follow_all(slot.follow, at_end.clone()).0.len()), (len, 0), "{id}: streams {}: at its end reads something", r.id);
        // Resumed: what is added, and a half-written line waits.
        let last = std::fs::read_to_string(&file).unwrap().lines().filter(|l| !l.trim().is_empty()).last().unwrap().to_owned();
        append(&file, last.as_bytes());
        let (half, stop) = follow_all(slot.follow, end.clone());
        assert!(half.is_empty() && stop.as_ref().ok() == Some(&Some(end.clone())), "{id}: streams {}: a half-written line was read", r.id);
        append(&file, b"\n");
        let (again, stop) = follow_all(slot.follow, end.clone());
        let mut one = Vec::new();
        (def.history.as_ref().unwrap().line)(&serde_json::from_str(&last).unwrap(), false, &mut end.open_turn.clone(), &mut one);
        assert_eq!(again, one, "{id}: streams {}: resumed, it reads other than the line added", r.id);
        assert_eq!(stop.unwrap().map(|a| a.offset), Some(std::fs::metadata(&file).unwrap().len()), "{id}: streams {}: resumed, it stopped short", r.id);
        // A line in a changed format: it steps aside before it, reading nothing of it.
        let before = std::fs::metadata(&file).unwrap().len();
        let at_before = HistoryAt { offset: before, ..end.clone() };
        append(&file, b"{\"unknown\":\"shape\"}\n");
        append(&file, (last.clone() + "\n").as_bytes());
        let (read, stop) = follow_all(slot.follow, at_before.clone());
        assert!(read.is_empty() && stop.is_err(), "{id}: streams {}: a changed format was read ({read:?}, {stop:?})", r.id);
        let (read, stop) = follow_all(slot.follow, at_before);
        assert!(read.is_empty() && stop.is_err(), "{id}: streams {}: stepping aside moved its place", r.id);
        // Replaced by a shorter file: read again from its start.
        std::fs::write(&file, last.clone() + "\n").unwrap();
        let (fresh, _) = follow_all(slot.follow, HistoryAt { offset: before, ..end });
        assert_eq!(fresh, one, "{id}: streams {}: a replaced file was not read from its start", r.id);
        std::fs::write(&file, original).unwrap();
        any = true;
    }
    assert!(any, "{id}: streams: no listed conversation opens");
}

/// A finished sub-agent: its own file found, read (with its side lines) into events where the agent reads history;
/// its title and task, and its one key, the same on every call; a name that is not plain finds no file.
pub fn subagents(def: &AgentDef, s: &Samples) {
    let Some(slot) = &def.subagents else { return };
    let id = def.id;
    assert!(!s.subagents.is_empty(), "{id}: sub-agents: the samples hold no finished sub-agent (subagents.tsv)");
    for (parent, child) in &s.subagents {
        let file = (slot.file)(&s.home, parent, child).unwrap_or_else(|| panic!("{id}: sub-agents: no file for {child} of {parent}"));
        assert!(file.is_file() && file.starts_with(&s.root), "{id}: sub-agents: {} is not a sample file", file.display());
        if def.history.is_some() {
            assert!(!read_file(def, &file, true).is_empty(), "{id}: sub-agents: {child} reads into no events");
        }
        assert_eq!((slot.about)(&s.home, parent, child), (slot.about)(&s.home, parent, child), "{id}: sub-agents: {child}'s title and task change");
        if let Some(key) = slot.key {
            let k = key(&s.home, parent, child);
            assert!(k.is_some(), "{id}: sub-agents: {child} has no key");
            assert_eq!(key(&s.home, parent, child), k, "{id}: sub-agents: {child}'s key changes");
        }
        assert_eq!((slot.file)(&s.home, parent, "../../x"), None, "{id}: sub-agents: a name that is not plain finds a file");
    }
}

/// Step 5: a sub-agent answered whole is today's: the same key and title and task, and its stream reads the same
/// events as today's reader of its file, catching up at its end; a name that is not plain finds none.
pub fn children(def: &AgentDef, s: &Samples) {
    let Some(slot) = &def.subagents else { return };
    let id = def.id;
    for (parent, name) in &s.subagents {
        let c = (slot.child)(&s.home, parent, name).unwrap_or_else(|| panic!("{id}: children: no answer for {name} of {parent}"));
        assert_eq!(c.about, (slot.about)(&s.home, parent, name), "{id}: children: {name}'s title and task differ from today's");
        assert_eq!(c.key, slot.key.and_then(|k| k(&s.home, parent, name)), "{id}: children: {name}'s key differs from today's");
        assert_eq!((slot.child)(&s.home, parent, name), Some(c.clone()), "{id}: children: {name} answers differently a second time");
        let file = (slot.file)(&s.home, parent, name).expect("today's file");
        assert!(c.at.child && c.at.offset == 0 && c.at.source == file, "{id}: children: {name} starts at {:?}", c.at);
        let (evs, end) = follow_all(slot.follow, c.at.clone());
        if def.history.is_some() {
            assert_eq!(evs, read_file(def, &file, true), "{id}: children: {name} reads other events than today's reader");
        }
        assert!(!evs.is_empty(), "{id}: children: {name} reads into no events");
        assert_eq!(end.ok().flatten().map(|a| a.offset), Some(std::fs::metadata(&file).unwrap().len()), "{id}: children: {name} caught up short of its end");
        assert_eq!((slot.child)(&s.home, parent, "../../x"), None, "{id}: children: a name that is not plain finds one");
    }
}

/// Running elsewhere: with nothing else running, none of its conversations is running elsewhere and no run is
/// listed; a run, where it lists them, is its own row, open elsewhere.
pub fn elsewhere(def: &AgentDef, s: &Samples) {
    let Some(slot) = &def.elsewhere else { return };
    let id = def.id;
    let none = Procs::default();
    let e = (slot.probe)(&none, &s.home);
    assert!(e.ids.is_empty() && e.runs.is_empty(), "{id}: elsewhere: with nothing running, {:?} / {:?}", e.ids, e.runs);
    if let Some(run_row) = slot.run_row {
        let r = run_row(&(1, s.root.clone(), "agent".into(), false), 0);
        assert!(r.kind == def.kind && r.open_elsewhere, "{id}: elsewhere: a run's row is not its own, open elsewhere");
        if let Some(sessions) = &def.sessions {
            assert_eq!(r.source, sessions.source, "{id}: elsewhere: a run's row is listed under another source");
        }
    }
}

/// Running elsewhere fails closed through the guard (step 4; audit, 1): the agent's own answer, given in time, passes
/// through as it is; the same answer marked "can't tell", a probe that panics and one that overruns the slot's limit
/// are each held closed, never counted free. The guard holds it, not the reader: the reader here is the agent's own,
/// made to fail around its own answer.
pub fn held_closed(def: &AgentDef, s: &Samples) {
    let Some(slot) = &def.elsewhere else { return };
    let id = def.id;
    let probe = slot.probe;
    let ask = |f: fn(fn(&Procs, &Home) -> Elsewhere, &Home) -> Elsewhere, limit: std::time::Duration| {
        let home = s.home.clone();
        guard::elsewhere(guard::run(limit, move || f(probe, &home)))
    };
    let none = || Procs::default();
    let limit = crate::Slot::Elsewhere.limit();
    let plain = probe(&none(), &s.home);
    let told = ask(|p, h| p(&Procs::default(), h), limit).unwrap_or_else(|why| panic!("{id}: held closed: its own answer was held ({why})"));
    assert_eq!((told.ids, told.runs), (plain.ids, plain.runs), "{id}: held closed: the guard changed its answer");
    let cant_tell = ask(|p, h| Elsewhere { cant_tell: true, ..p(&Procs::default(), h) }, limit);
    assert!(cant_tell.is_err(), "{id}: held closed: \"can't tell\" counted as free");
    let panicked = ask(|p, h| {
        let _ = p(&Procs::default(), h);
        panic!("a reader that fails")
    }, limit);
    assert!(panicked.is_err(), "{id}: held closed: a panic counted as free");
    let late = ask(|p, h| {
        std::thread::sleep(std::time::Duration::from_millis(300));
        p(&Procs::default(), h)
    }, std::time::Duration::from_millis(20));
    assert!(late.is_err(), "{id}: held closed: a call past its limit counted as free");
}

/// Step 5: running elsewhere with its format check answers as today's probe on the samples (with nothing else
/// running; the machine's own processes are never read here); with a record of a running chat in a changed shape (`samples/changed/`, laid
/// over the copy), it says "can't tell", which the guard holds closed.
pub fn elsewhere_checked(def: &AgentDef, s: &Samples) {
    let Some(slot) = &def.elsewhere else { return };
    let id = def.id;
    let none = Procs::default();
    let (old, new) = ((slot.probe)(&none, &s.home), (slot.checked)(&none, &s.home));
    assert_eq!((&new.ids, &new.runs, new.cant_tell), (&old.ids, &old.runs, false), "{id}: elsewhere checked: answers other than today's on its samples");
    let changed = s.root.join("changed");
    if changed.is_dir() {
        copy_dir(&changed, &s.root);
        let e = (slot.checked)(&Procs::default(), &s.home);
        assert!(e.cant_tell, "{id}: elsewhere checked: a record in a changed shape counted as free");
        assert!(guard::elsewhere(Ok(e)).is_err(), "{id}: elsewhere checked: the guard let a changed shape through");
    }
}

/// "Always" answers kept in its own files: read the same each time, each under its prefix.
pub fn rules(def: &AgentDef, s: &Samples) {
    let RulesSource::Files { read, prefix, .. } = &def.rules else { return };
    let id = def.id;
    let got = read(&s.home, &s.folder);
    assert!(!got.is_empty(), "{id}: rules: the samples hold no answer it reads");
    assert!(got.iter().all(|r| r.id.starts_with(prefix) && r.kind == def.kind), "{id}: rules: an answer outside {prefix}");
    assert_eq!(read(&s.home, &s.folder), got, "{id}: rules: read differently a second time");
}

/// Step 6: memory's lock key of each listed conversation's own file (the file memory's client is given) is the same on
/// every call and across a restart (a home made afresh over the same files); a finished sub-agent's is its parent's,
/// so one sender at a time sends the whole session. An agent memory keys nothing of its own has nothing to check.
pub fn lock_keys(def: &AgentDef, s: &Samples, rows: &[crate::machine::Found]) {
    let (Some(lock), Some(slot)) = (def.memory_keys.lock, &def.history) else { return };
    let id = def.id;
    assert!(!def.memory_keys.hosts.is_empty(), "{id}: lock keys: keyed, but sent under no host");
    let restarted = Home::with_vars(&[def], |k| match k {
        "HOME" => Some(s.home.home.clone()),
        k => s.home.dir(k).map(Path::to_path_buf),
    })
    .with_repo(&s.home.repo);
    let mut any = false;
    for r in rows {
        let found = slot.needs_index.then_some(r);
        let Some(file) = (slot.file)(&s.home, &r.id, found) else { continue };
        let k = lock(&file);
        assert!(!k.is_empty(), "{id}: lock keys: {} has none", r.id);
        assert_eq!(lock(&file), k, "{id}: lock keys: {}'s changes from one call to the next", r.id);
        let again = (slot.file)(&restarted, &r.id, found).unwrap_or_else(|| panic!("{id}: lock keys: {} has no file after a restart", r.id));
        assert_eq!(lock(&again), k, "{id}: lock keys: {}'s changes across a restart", r.id);
        any = true;
    }
    assert!(any, "{id}: lock keys: no listed conversation has a file memory keys");
    if let Some(sub) = &def.subagents {
        for (parent, child) in &s.subagents {
            let (Some(cf), Some(pf)) = ((sub.file)(&s.home, parent, child), (slot.file)(&s.home, parent, None)) else { continue };
            assert_eq!(lock(&cf), lock(&pf), "{id}: lock keys: sub-agent {child}'s is not its parent's");
        }
    }
}

/// Step 6 (Plugin principles 3; audit, 4): handed only its own folder ([`Home::only`]: no other agent's, not the rest
/// of `$HOME`), every reader answers as with the whole home: its sign-in, its past conversations, each one's own file,
/// its finished sub-agents, running elsewhere and its "always" answers.
pub fn own_folder_only(def: &AgentDef, s: &Samples, rows: &[crate::machine::Found]) {
    let id = def.id;
    let mine = s.home.only(def);
    assert!(mine.home.as_os_str().is_empty(), "{id}: own folder: handed $HOME");
    if let Some(slot) = &def.sessions {
        assert_eq!(ids(&(slot.scan)(&mine, &mut SourceCache::default(), &s.scratch)), ids(rows), "{id}: own folder: its past conversations differ");
    }
    if let Some(h) = &def.history {
        for r in rows {
            let found = h.needs_index.then_some(r);
            assert_eq!((h.file)(&mine, &r.id, found), (h.file)(&s.home, &r.id, found), "{id}: own folder: {}'s file differs", r.id);
        }
    }
    if let Some(sub) = &def.subagents {
        for (parent, child) in &s.subagents {
            assert_eq!((sub.file)(&mine, parent, child), (sub.file)(&s.home, parent, child), "{id}: own folder: {child}'s file differs");
            assert_eq!((sub.about)(&mine, parent, child), (sub.about)(&s.home, parent, child), "{id}: own folder: {child}'s title and task differ");
        }
    }
    if let Some(e) = &def.elsewhere {
        let none = || Procs::default();
        let (a, b) = ((e.probe)(&none(), &mine), (e.probe)(&none(), &s.home));
        assert_eq!((a.ids, a.runs, a.cant_tell), (b.ids, b.runs, b.cant_tell), "{id}: own folder: running elsewhere differs");
    }
    if let RulesSource::Files { read, .. } = &def.rules {
        assert_eq!(read(&mine, &s.folder), read(&s.home, &s.folder), "{id}: own folder: its \"always\" answers differ");
    }
}

/// The files its fold is for: each listed conversation's own file.
fn folded_files(rows: &[crate::machine::Found]) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = rows.iter().filter_map(|r| r.path.clone()).filter(|p| p.is_file()).collect();
    v.sort();
    v.dedup();
    v
}

/// `agent-file-index`: folding a whole file gives the same state as folding any first part of it (cut at any line's
/// end) and then the rest, and as keeping that first part's state on disk ([`index::Folded::save`], [`index::Fold::load`]) and
/// folding the rest onto what was read back.
pub fn folds_in_parts(def: &AgentDef, _s: &Samples, rows: &[crate::machine::Found]) {
    let Some(fold) = def.fold else { return };
    let id = def.id;
    let files = folded_files(rows);
    assert!(!files.is_empty(), "{id}: folds: no listed conversation has a file to fold");
    for file in files {
        let bytes = std::fs::read(&file).unwrap();
        let mut whole = (fold.start)();
        let end = index::fold_bytes(whole.as_mut(), &bytes, 0);
        let want = whole.save();
        let ends: Vec<usize> = bytes.iter().enumerate().filter(|(_, b)| **b == b'\n').map(|(i, _)| i + 1).collect();
        for cut in std::iter::once(0).chain(ends) {
            let mut part = (fold.start)();
            let at = index::fold_bytes(part.as_mut(), &bytes[..cut], 0);
            assert_eq!(at, cut as u64, "{id}: folds {}: a first part of {cut} bytes folded to {at}", file.display());
            let mut kept = (fold.load)(&part.save()).unwrap_or_else(|| panic!("{id}: folds {}: a kept state does not read back", file.display()));
            assert_eq!(index::fold_bytes(part.as_mut(), &bytes[cut..], at), end, "{id}: folds {}: the rest folded short", file.display());
            assert_eq!(part.save(), want, "{id}: folds {}: cut at byte {cut}, the parts fold to another state", file.display());
            index::fold_bytes(kept.as_mut(), &bytes[cut..], at);
            assert_eq!(kept.save(), want, "{id}: folds {}: kept on disk at byte {cut}, it folds to another state", file.display());
        }
    }
}

/// `agent-file-index`: every reader handed an index answers as today's reader of the file (the pass-through, which
/// is today's): its past conversations, history from each time its files hold (and just before and after it), its
/// finished sub-agents (key, title and task, whole), its saved settings and its lock keys, byte for byte.
pub fn index_answers_as_today(def: &AgentDef, s: &Samples, rows: &[crate::machine::Found]) {
    if def.fold.is_none() {
        return;
    }
    let id = def.id;
    let today = &s.home;
    let indexed = s.home.clone().with_index(index::Index::of(std::sync::Arc::new(index::Folding)));
    let show = |v: Vec<crate::machine::Found>| {
        let mut v: Vec<String> = v.iter().map(|f| format!("{f:?}")).collect();
        v.sort();
        v
    };
    if let Some(slot) = &def.sessions {
        let mut cache = SourceCache::default();
        assert_eq!(show((slot.scan)(&indexed, &mut cache, &s.scratch)), show((slot.scan)(today, &mut SourceCache::default(), &s.scratch)), "{id}: indexed: its past conversations differ from today's");
        assert!(cache.pending.is_empty(), "{id}: indexed: a row read without the index");
    }
    if let Some(slot) = &def.history {
        for r in rows {
            let found = slot.needs_index.then_some(r);
            let Some(file) = (slot.file)(today, &r.id, found) else { continue };
            let mut times = vec![0.0, f64::MAX];
            for l in std::io::BufReader::new(std::fs::File::open(&file).unwrap()).lines().map_while(Result::ok) {
                if let Some(t) = serde_json::from_str::<serde_json::Value>(&l).ok().as_ref().and_then(crate::mirror::at_of) {
                    times.extend([t - 1.0, t, t + 1.0]);
                }
            }
            for t in times {
                let at = |h: &Home| (slot.open)(h, &r.id, found, From::After(t));
                assert_eq!(at(&indexed), at(today), "{id}: indexed: {}'s history after {t} starts elsewhere", r.id);
            }
            for from in [From::Start, From::End] {
                assert_eq!((slot.open)(&indexed, &r.id, found, from.clone()), (slot.open)(today, &r.id, found, from), "{id}: indexed: {} opens elsewhere", r.id);
            }
            if let Some(lock) = def.memory_keys.lock {
                let again = (slot.file)(&indexed, &r.id, found).expect("its file, indexed");
                assert_eq!(lock(&again), lock(&file), "{id}: indexed: {}'s lock key differs", r.id);
                // Through the index (C7): byte-identical to today's, indexed and not.
                if let Some(lock_in) = def.memory_keys.lock_in {
                    assert_eq!(lock_in(&indexed, &file), lock(&file), "{id}: indexed: {}'s lock key through the index differs", r.id);
                    assert_eq!(lock_in(today, &file), lock(&file), "{id}: {}'s lock key through a plain home differs", r.id);
                }
            }
        }
    }
    if let Some(sub) = &def.subagents {
        for (parent, child) in &s.subagents {
            assert_eq!((sub.about)(&indexed, parent, child), (sub.about)(today, parent, child), "{id}: indexed: {child}'s title and task differ");
            assert_eq!(sub.key.map(|k| k(&indexed, parent, child)), sub.key.map(|k| k(today, parent, child)), "{id}: indexed: {child}'s key differs");
            assert_eq!((sub.child)(&indexed, parent, child), (sub.child)(today, parent, child), "{id}: indexed: {child} whole differs");
        }
    }
    if let Some(saved) = def.saved_mode {
        for r in rows {
            assert_eq!(saved(&indexed, &r.id), saved(today, &r.id), "{id}: indexed: {}'s saved settings differ", r.id);
        }
    }
}

/// The Gateway's spool documents for one agent, as the suite hands them in.
struct Handed(Vec<crate::memory::Conversation>);

impl crate::memory::Spools for Handed {
    fn documents(&self) -> Vec<crate::memory::Conversation> {
        self.0.clone()
    }
}

/// Every file under `dir` whose name ends with one of `ends`, hidden folders too (an agent's home is one).
fn every_file(dir: &Path, ends: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(t) if t.is_file() && ends.iter().any(|x| e.file_name().to_string_lossy().ends_with(x)) => out.push(e.path()),
                _ => {}
            }
        }
    }
    out.sort();
    out
}

/// Every file under `dir` whose name ends with one of `ends`, with its permissions, made unreadable; given back by
/// [`readable_again`].
fn unreadable(dir: &Path, ends: &[&str]) -> Vec<(PathBuf, std::fs::Permissions)> {
    use std::os::unix::fs::PermissionsExt;
    let mut out = Vec::new();
    for p in every_file(dir, ends) {
        let Ok(m) = std::fs::metadata(&p) else { continue };
        if std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0)).is_ok() {
            out.push((p, m.permissions()));
        }
    }
    out
}

fn readable_again(files: Vec<(PathBuf, std::fs::Permissions)>) {
    for (p, perm) in files {
        let _ = std::fs::set_permissions(&p, perm);
    }
}

/// The sweep's question (`memory-sweep-every-agent`): which top-level conversations it has, as documents memory's client
/// reads. Only its top-level conversations (and at most one folder entry: its own folder, under its own label): every listed conversation's own file is in the answer, and never a finished
/// sub-agent's. The same list on every call and across a restart (a home made afresh over the same files). Only from
/// its own folder: handed only its own folder ([`Home::only`]), the same answer, and every document is in that folder
/// or is one of the spool documents it was handed. No conversation file is opened to answer: with every one (and every
/// spool document) unreadable, the answer is the same. An agent that answers nothing has nothing to check.
pub fn conversations(def: &AgentDef, s: &Samples, rows: &[crate::machine::Found]) {
    let Some(ask) = def.memory_keys.conversations else { return };
    let id = def.id;
    // Spool documents of its own chats, as the Gateway hands them in (written here, never read by the agent).
    let spools = s.root.join("spools");
    std::fs::create_dir_all(&spools).expect("a spool folder");
    let handed: Vec<crate::memory::Conversation> = (1..=2)
        .map(|n| {
            let path = spools.join(format!("{}__chat-s{n}.json", id.replace('/', "_")));
            std::fs::write(&path, "{}").expect("a spool document");
            crate::memory::Conversation { host: "pioneer".into(), path }
        })
        .collect();
    let given = Handed(handed.clone());
    let first = ask(&s.home, &given);
    assert_eq!(ask(&s.home, &given), first, "{id}: conversations: the list changes from one call to the next");
    let restarted = Home::with_vars(&[def], |k| match k {
        "HOME" => Some(s.home.home.clone()),
        k => s.home.dir(k).map(Path::to_path_buf),
    })
    .with_repo(&s.home.repo);
    assert_eq!(ask(&restarted, &given), first, "{id}: conversations: the list changes across a restart");
    let mine = s.home.only(def);
    assert_eq!(ask(&mine, &given), first, "{id}: conversations: handed only its own folder, it answers differently");
    let own: Vec<PathBuf> = mine.folders.iter().map(|(_, d)| d.clone()).chain((!mine.repo.as_os_str().is_empty()).then(|| mine.repo.clone())).collect();
    for c in &first {
        assert!(!c.host.trim().is_empty(), "{id}: conversations: {} has no label", c.path.display());
        assert!(
            handed.contains(c) || own.iter().any(|d| c.path.starts_with(d)),
            "{id}: conversations: {} is neither in its own folder nor a spool document it was handed",
            c.path.display()
        );
    }
    // Only top-level documents, apart from its one declared folder entry: at most one folder, in its own folder, under
    // one of its own labels.
    let folders: Vec<&crate::memory::Conversation> = first.iter().filter(|c| c.path.is_dir()).collect();
    assert!(folders.len() <= 1, "{id}: conversations: more than one folder entry: {folders:?}");
    for f in &folders {
        assert!(own.iter().any(|d| f.path.starts_with(d)), "{id}: conversations: its folder entry {} is not in its own folder", f.path.display());
        assert!(def.memory_keys.hosts.contains(&f.host.as_str()), "{id}: conversations: its folder entry is under {}, not a label of its own", f.host);
    }
    let listed: HashSet<&Path> = first.iter().map(|c| c.path.as_path()).collect();
    if let Some(h) = &def.history {
        for r in rows {
            let Some(file) = (h.file)(&s.home, &r.id, h.needs_index.then_some(r)) else { continue };
            assert!(listed.contains(file.as_path()), "{id}: conversations: {}'s own file {} is not listed", r.id, file.display());
        }
    }
    if let Some(sub) = &def.subagents {
        for (parent, child) in &s.subagents {
            if let Some(f) = (sub.file)(&s.home, parent, child) {
                assert!(!listed.contains(f.as_path()), "{id}: conversations: sub-agent {child}'s file {} is listed as a conversation", f.display());
            }
        }
    }
    if def.memory_keys.hosts.is_empty() {
        assert_eq!(first, { let mut h = handed.clone(); h.sort(); h }, "{id}: conversations: it keeps no files of its own, yet answers other than the spool documents it was handed");
    }
    let locked = unreadable(&s.root, &[".jsonl", ".json", ".md"]);
    assert!(first.iter().filter(|c| !c.path.is_dir()).all(|c| locked.iter().any(|(p, _)| *p == c.path)), "{id}: conversations: not every listed document was made unreadable for the check");
    let blind = ask(&s.home, &given);
    readable_again(locked);
    assert_eq!(blind, first, "{id}: conversations: it opens a conversation file to answer (with every one unreadable it answers differently)");
    conversations_from_the_index(def, s, &given, &first);
}

/// The sweep's question with `agent-file-index` on, for an agent whose files fold into the index: the answer comes
/// from the index's records, never from opening a file. With a record of every conversation file under its home
/// (sub-agents' among them), it answers as from its listing, and the same with every file unreadable. A listed file the
/// index has no record of is left out of that answer and queued for the index; with no records at all it lists none
/// of its own files.
fn conversations_from_the_index(def: &AgentDef, s: &Samples, given: &Handed, first: &[crate::memory::Conversation]) {
    let (Some(ask), Some(fold)) = (def.memory_keys.conversations, def.fold) else { return };
    let id = def.id;
    let recorded = std::sync::Arc::new(index::Recorded::default());
    for f in every_file(&s.root, &[".jsonl"]) {
        recorded.fill(&f, fold);
    }
    let indexed = s.home.clone().with_index(index::Index::of(recorded.clone()));
    assert_eq!(ask(&indexed, given), first, "{id}: conversations: from the index's records it answers other than from its listing");
    assert!(recorded.queued().is_empty(), "{id}: conversations: every file has a record, yet it asked for one it has none of");
    let locked = unreadable(&s.root, &[".jsonl", ".json", ".md"]);
    let blind = ask(&indexed, given);
    readable_again(locked);
    assert_eq!(blind, first, "{id}: conversations: with the index on it opens a conversation file to answer");
    let own: Vec<&crate::memory::Conversation> = first.iter().filter(|c| !given.0.contains(c) && !c.path.is_dir()).collect();
    if let Some(gone) = own.first() {
        recorded.forget(&gone.path);
        let without: Vec<crate::memory::Conversation> = first.iter().filter(|c| c.path != gone.path).cloned().collect();
        assert_eq!(ask(&indexed, given), without, "{id}: conversations: a file the index has no record of is still answered (the answer is not the index's)");
        assert!(recorded.queued().contains(&gone.path), "{id}: conversations: a listed file the index has no record of is not queued for it");
    }
    let empty = s.home.clone().with_index(index::Index::of(std::sync::Arc::new(index::Recorded::default())));
    let none = ask(&empty, given);
    assert!(none.iter().all(|c| given.0.contains(c) || c.path.is_dir()), "{id}: conversations: with no records it still answers files of its own: {none:?}");
}
