//! File heat: how much each file has changed, for Code's tree, Git's changed files and the
//! review.
//!
//! Two kinds, the design rule:
//! - **since the check-in**: every file that differs from `HEAD` (staged or not, and new files), with
//!   its lines added and removed (`git diff HEAD --numstat`; a new file's lines all added);
//! - **recent activity**: the lines each edit changed, as the host sees the file change between two
//!   looks, each edit fading from its full count to nothing over `fade` (a few minutes).
//!
//! The host looks when a view asks (`host/git` `Heat`, every few seconds while one shows). A file
//! seen for the first time counts as one edit of its lines since the check-in, at its time on disk
//! (if that is within `fade`): it was clean before, or nobody was looking. A file back to its
//! check-in state (committed, or put back) is plain at once, in both kinds, and forgotten.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use wire::{FileHeat, FolderHeat};

/// A file larger than this is not read for its lines (its edits count by git's numbers).
const MAX_TEXT: u64 = 512 * 1024;
/// An untracked folder with more files than this is not heat (build output or data nobody ignored).
const MAX_NEW_DIR: usize = 200;

/// The default fade: five minutes, the owner's "last few minutes".
pub const FADE_SECS: u32 = 300;

#[derive(Default)]
struct Tracked {
    /// What the file was at the last look: its size, time on disk, and text (if it is small text).
    len: u64,
    mtime_ms: u64,
    text: Option<String>,
    /// The lines it had changed since the check-in at the last look.
    lines: u32,
    /// Recent edits: when (ms) and how many lines.
    edits: Vec<(u64, f64)>,
}

/// One repository's book: its changed files as last seen, and its untracked folders found too big
/// (with their time on disk then).
#[derive(Default)]
struct Repo {
    files: HashMap<String, Tracked>,
    big: HashMap<String, u64>,
}

/// Every watched repository's book (by its top folder), each behind its own lock: a look at
/// one repository waits only for another look at the same one, never for another repository's (a big
/// repository's look takes seconds, and a small one's Code tree and colours waited behind it).
pub struct Book {
    fade_ms: u64,
    repos: Mutex<HashMap<PathBuf, Arc<Mutex<Repo>>>>,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn meta(p: &Path) -> (u64, u64) {
    std::fs::metadata(p)
        .map(|m| (m.len(), m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0)))
        .unwrap_or((0, 0))
}

fn text_of(p: &Path, len: u64) -> Option<String> {
    if len > MAX_TEXT {
        return None;
    }
    let b = std::fs::read(p).ok()?;
    if b.iter().take(8000).any(|x| *x == 0) {
        return None;
    }
    Some(String::from_utf8_lossy(&b).into_owned())
}

/// `--numstat` lines: (path, added, removed); a binary file's `-` counts as one line changed.
fn numstat(text: &str) -> Vec<(String, u32, u32)> {
    text.lines()
        .filter_map(|l| {
            let mut it = l.splitn(3, '\t');
            let (a, r) = (it.next()?, it.next()?);
            let path = it.next()?.to_owned();
            let n = |x: &str| if x == "-" { 1 } else { x.parse().unwrap_or(0) };
            Some((path, n(a), if a == "-" { 0 } else { n(r) }))
        })
        .collect()
}

/// The files in an untracked folder (relative to the top), if it holds no more than `MAX_NEW_DIR`;
/// `None` for a bigger one (read no further than that).
fn small_new_folder(top: &Path, dir: &str) -> Option<Vec<String>> {
    use std::io::{BufRead, BufReader};
    let mut child = crate::git::hardened_git(top)
        .args(["ls-files", "--others", "--exclude-standard", "--full-name", "--", dir])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut out = Vec::new();
    let mut big = false;
    if let Some(o) = child.stdout.take() {
        for l in BufReader::new(o).lines() {
            let Ok(l) = l else { break };
            if out.len() >= MAX_NEW_DIR {
                big = true;
                break;
            }
            out.push(l);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    (!big).then_some(out)
}

/// Every file changed since the check-in, relative to the repository's top: (path, Some((added,
/// removed))) for a tracked file, `None` for a new one (its lines are counted by the caller, who
/// keeps them). New files as `git status` finds them: an untracked folder is looked into only when
/// it is small (a folder of build output or data nobody ignored is not heat).
fn since_checkin(top: &Path, big: &mut HashMap<String, u64>) -> Vec<(String, Option<(u32, u32)>)> {
    let g = |args: &[&str]| crate::git::git(top, args).unwrap_or_default();
    let has_head = crate::git::git(top, &["rev-parse", "--verify", "-q", "HEAD"]).is_ok();
    let tracked = if has_head { g(&["diff", "HEAD", "--numstat", "--no-renames"]) } else { g(&["diff", "--cached", "--numstat", "--no-renames"]) };
    let mut out: Vec<(String, Option<(u32, u32)>)> = numstat(&tracked).into_iter().map(|(p, a, r)| (p, Some((a, r)))).collect();
    for l in g(&["status", "--porcelain=v1", "--untracked-files=normal"]).lines() {
        let Some(path) = l.strip_prefix("?? ") else { continue };
        let path = path.trim_matches('"');
        if let Some(dir) = path.strip_suffix('/') {
            // A folder found too big is not listed again until its own entries change.
            let stamp = meta(&top.join(dir)).1;
            if big.get(dir) == Some(&stamp) {
                continue;
            }
            match small_new_folder(top, dir) {
                Some(files) => out.extend(files.into_iter().map(|f| (f, None))),
                None => {
                    big.insert(dir.to_owned(), stamp);
                }
            }
        } else {
            out.push((path.to_owned(), None));
        }
    }
    out
}

impl Book {
    pub fn new(fade_secs: u32) -> Self {
        Self { fade_ms: fade_secs.max(1) as u64 * 1000, repos: Mutex::default() }
    }

    /// The fade from `AGENT_CHAT_HEAT_FADE_SECS` (the checks shorten it), else five minutes.
    pub fn from_env() -> Self {
        Self::new(std::env::var("AGENT_CHAT_HEAT_FADE_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(FADE_SECS))
    }

    pub fn scan(&self, folder: &Path) -> FolderHeat {
        self.scan_at(folder, now_ms())
    }

    pub fn scan_at(&self, folder: &Path, now: u64) -> FolderHeat {
        let fade_secs = (self.fade_ms / 1000) as u32;
        let Some(top) = crate::git::git(folder, &["rev-parse", "--show-toplevel"]).ok().map(|s| PathBuf::from(s.trim())).filter(|p| p.is_dir()) else {
            return FolderHeat { repo: false, top: String::new(), fade_secs, files: vec![] };
        };
        let repo = self.repos.lock().unwrap().entry(top.clone()).or_default().clone();
        let mut repo = repo.lock().unwrap();
        let changed = since_checkin(&top, &mut repo.big);
        let seen = &mut repo.files;
        // Back to the check-in: plain, and forgotten.
        let now_changed: std::collections::HashSet<&str> = changed.iter().map(|c| c.0.as_str()).collect();
        seen.retain(|p, _| now_changed.contains(p.as_str()));
        let mut files = Vec::with_capacity(changed.len());
        for (path, counts) in changed {
            let abs = top.join(&path);
            let (len, mtime) = meta(&abs);
            // A new file: all its lines added (a binary one counts one), from what was kept when unchanged.
            let (added, removed) = counts.unwrap_or_else(|| match seen.get(&path) {
                Some(t) if t.len == len && t.mtime_ms == mtime => (t.lines, 0),
                _ => (text_of(&abs, len).map(|t| t.lines().count() as u32).unwrap_or(1), 0),
            });
            let lines = added + removed;
            let at = if mtime == 0 { now } else { mtime.min(now) };
            match seen.get_mut(&path) {
                None => {
                    let mut t = Tracked { len, mtime_ms: mtime, text: text_of(&abs, len), lines, edits: vec![] };
                    if now.saturating_sub(at) < self.fade_ms && lines > 0 {
                        t.edits.push((at, lines as f64));
                    }
                    seen.insert(path.clone(), t);
                }
                Some(t) if t.len != len || t.mtime_ms != mtime || t.lines != lines => {
                    let text = text_of(&abs, len);
                    let n = match (&t.text, &text) {
                        (Some(a), Some(b)) => {
                            let (x, y) = wire::diff::counts(a, b);
                            (x + y) as f64
                        }
                        // Not text, or too big: git's numbers moved this much (at least one line).
                        _ => (lines as i64 - t.lines as i64).unsigned_abs().max(1) as f64,
                    };
                    if n > 0.0 {
                        t.edits.push((at, n));
                    }
                    *t = Tracked { len, mtime_ms: mtime, text, lines, edits: std::mem::take(&mut t.edits) };
                }
                Some(_) => {}
            }
            let t = seen.get_mut(&path).expect("tracked above");
            let fade = self.fade_ms;
            t.edits.retain(|(at, _)| now.saturating_sub(*at) < fade);
            let recent = t.edits.iter().map(|(at, n)| n * (1.0 - now.saturating_sub(*at) as f64 / fade as f64)).sum::<f64>();
            files.push(FileHeat { path, added, removed, recent: (recent * 100.0).round() / 100.0 });
        }
        FolderHeat { repo: true, top: top.display().to_string(), fade_secs, files }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn repo(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pioneer-chat-heat-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("src")).unwrap();
        let git = |a: &[&str]| assert!(Command::new("git").arg("-C").arg(&d).args(a).output().unwrap().status.success(), "{a:?}");
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(d.join("src/a.rs"), (1..=10).map(|i| format!("line {i}\n")).collect::<String>()).unwrap();
        std::fs::write(d.join("b.txt"), "one\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "init"]);
        d
    }

    fn find<'a>(h: &'a FolderHeat, p: &str) -> Option<&'a FileHeat> {
        h.files.iter().find(|f| f.path == p)
    }

    #[test]
    fn a_look_at_one_repository_never_waits_for_another() {
        let (slow, fast) = (repo("lock-slow"), repo("lock-fast"));
        let book = std::sync::Arc::new(Book::new(300));
        book.scan(&slow);
        std::fs::write(fast.join("b.txt"), "one\ntwo\n").unwrap();
        // A look at `slow` in progress: its book held, as git reading a big repository holds it.
        let top = PathBuf::from(crate::git::git(&slow, &["rev-parse", "--show-toplevel"]).unwrap().trim());
        let held = book.repos.lock().unwrap().get(&top).unwrap().clone();
        let _busy = held.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let (b, f) = (book.clone(), fast.clone());
        std::thread::spawn(move || tx.send(b.scan(&f)).unwrap());
        let h = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("the other repository's look waited");
        assert_eq!(find(&h, "b.txt").map(|f| (f.added, f.removed)), Some((1, 0)));
    }

    #[test]
    fn since_the_check_in_counts_every_changed_and_new_file() {
        let d = repo("checkin");
        let book = Book::new(300);
        assert!(book.scan(&d).files.is_empty(), "a clean repository has no heat");
        std::fs::write(d.join("src/a.rs"), "line 1\nchanged\n").unwrap();
        std::fs::write(d.join("src/new.rs"), "x\ny\nz\n").unwrap();
        let h = book.scan(&d);
        let a = find(&h, "src/a.rs").unwrap();
        assert_eq!((a.added, a.removed), (1, 9));
        let n = find(&h, "src/new.rs").unwrap();
        assert_eq!((n.added, n.removed), (3, 0));
        assert!(find(&h, "b.txt").is_none());
        // Seen for the first time, just written: recent at its full count.
        assert!((a.recent - 10.0).abs() < 0.2, "{}", a.recent);
        // Committed: plain at once, both kinds.
        let git = |a: &[&str]| Command::new("git").arg("-C").arg(&d).args(a).output().unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "two"]);
        assert!(book.scan(&d).files.is_empty());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_small_new_folder_is_heat_a_big_one_is_not() {
        let d = repo("newdirs");
        std::fs::create_dir_all(d.join("new/inner")).unwrap();
        std::fs::write(d.join("new/a.rs"), "a\nb\n").unwrap();
        std::fs::write(d.join("new/inner/b.rs"), "c\n").unwrap();
        std::fs::create_dir_all(d.join("data")).unwrap();
        for i in 0..(MAX_NEW_DIR + 5) {
            std::fs::write(d.join(format!("data/{i}.txt")), "x\n").unwrap();
        }
        let h = Book::new(300).scan(&d);
        let mut paths: Vec<_> = h.files.iter().map(|f| (f.path.as_str(), f.added)).collect();
        paths.sort();
        assert_eq!(paths, [("new/a.rs", 2), ("new/inner/b.rs", 1)]);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn recent_activity_counts_each_edit_and_fades() {
        let d = repo("recent");
        let book = Book::new(100);
        std::fs::write(d.join("b.txt"), "one\ntwo\n").unwrap();
        let t0 = now_ms();
        let h = book.scan_at(&d, t0);
        assert!((find(&h, "b.txt").unwrap().recent - 1.0).abs() < 0.05);
        // The same line changed again: since the check-in still +1, recent counts the new edit too.
        std::thread::sleep(std::time::Duration::from_millis(5));
        std::fs::write(d.join("b.txt"), "one\nTWO\n").unwrap();
        let h = book.scan_at(&d, t0 + 1);
        let b = find(&h, "b.txt").unwrap();
        assert_eq!((b.added, b.removed), (1, 0));
        assert!(b.recent > 2.5, "two lines for the second edit: {}", b.recent);
        // Half the fade later, half as hot; after the fade, cold (still changed since the check-in).
        let half = book.scan_at(&d, t0 + 50_000);
        assert!((find(&half, "b.txt").unwrap().recent - b.recent / 2.0).abs() < 0.1, "{}", find(&half, "b.txt").unwrap().recent);
        let cold = book.scan_at(&d, t0 + 101_000);
        let c = find(&cold, "b.txt").unwrap();
        assert_eq!((c.added, c.recent), (1, 0.0));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn not_a_repository_has_no_heat() {
        let home = PathBuf::from(std::env::var("HOME").unwrap());
        let d = home.join(format!(".cache/pioneer-chat-heat-norepo-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let h = Book::new(300).scan(&d);
        assert!(!h.repo && h.files.is_empty());
        std::fs::remove_dir_all(&d).ok();
    }
}
