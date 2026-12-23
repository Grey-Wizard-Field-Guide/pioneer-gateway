//! The workspaces, kept in `state/workspace.json`: the projects every page shares, and each browser
//! window's own tabs and layouts (a window is like a monitor of its own).
//!
//! Projects change by operations ([`wire::ProjectOp`]), applied here once, so two pages never
//! overwrite each other's changes. A window's layout is saved whole, by that window only. A window
//! the host has not seen starts from the most recently used layout (or Everything alone). Windows
//! not seen for 30 days are dropped.

use std::{collections::HashMap, path::PathBuf};

use serde::{Deserialize, Serialize};
use wire::{Project, ProjectOp, Workspace, WorkspaceTab};

/// Windows not seen for this long are dropped.
pub const KEEP_MS: u64 = 30 * 24 * 60 * 60 * 1000;

/// One window's tabs and layouts.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct WindowEntry {
    pub tabs: Vec<WorkspaceTab>,
    pub active: String,
    /// When its layout last changed (unix ms): the most recent one is what a new window starts from.
    #[serde(default)]
    pub used: u64,
    /// When a page of this window last connected or saved (unix ms): for tidying up.
    #[serde(default)]
    pub seen: u64,
    /// Safe-Share: this window's switch (off for a window not seen before; turned on only in it).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub safe_share: bool,
}

/// The file's shape.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Store {
    #[serde(default)]
    pub projects: Vec<Project>,
    #[serde(default)]
    pub windows: HashMap<String, WindowEntry>,
    /// Projects deleted, so a page that has not heard yet can't make one again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deleted: Vec<String>,
}

/// The file before windows (one workspace for every page).
#[derive(Deserialize)]
struct Before {
    #[serde(default)]
    projects: Vec<Project>,
    #[serde(default)]
    tabs: Vec<WorkspaceTab>,
    #[serde(default)]
    active: String,
}

impl Store {
    /// From the file's text: the current shape, or the shape before windows (its tabs become the
    /// layout new windows start from).
    pub fn parse(text: &str, now: u64) -> Self {
        let v: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
        if v.get("windows").is_some() {
            return serde_json::from_value(v).unwrap_or_default();
        }
        match serde_json::from_value::<Before>(v) {
            Ok(b) => {
                let mut s = Store { projects: b.projects, windows: HashMap::new(), deleted: vec![] };
                if !b.tabs.is_empty() {
                    s.windows.insert("before-windows".into(), WindowEntry { tabs: b.tabs, active: b.active, used: now, seen: now, safe_share: false });
                }
                s
            }
            Err(_) => Store::default(),
        }
    }

    /// Apply one project change. Returns whether anything changed. `places(chat)` is where a chat
    /// lives (its folder, and its repository's main folder when it is a copy), for the two changes that
    /// ask: a folder taken off (P3a) and a chat added (its folder joins when the project lacks it).
    pub fn apply(&mut self, op: &ProjectOp, places: &dyn Fn(&str) -> Vec<String>) -> bool {
        let find = |s: &mut Self, id: &str| s.projects.iter().position(|p| p.id == id);
        match op {
            ProjectOp::Create { project } => {
                if self.projects.iter().any(|p| p.id == project.id) || self.deleted.contains(&project.id) {
                    return false;
                }
                // A new project's folders bring no chat in (P6); it has nothing to review.
                let mut p = project.clone();
                p.review.clear();
                self.projects.push(p);
                true
            }
            ProjectOp::Rename { id, name } => match self.projects.iter_mut().find(|p| &p.id == id) {
                Some(p) if &p.name != name => {
                    p.name = name.clone();
                    true
                }
                _ => false,
            },
            ProjectOp::AddFolder { id, path } => match find(self, id) {
                Some(i) => self.projects[i].add_folder(path),
                None => false,
            },
            ProjectOp::RemoveFolder { id, path } => match find(self, id) {
                Some(i) => self.projects[i].remove_folder(path, places),
                None => false,
            },
            ProjectOp::AddChat { id, session_id, folder } => match find(self, id) {
                Some(i) => {
                    let mut at = places(session_id);
                    if !folder.is_empty() && !at.contains(folder) {
                        at.insert(0, folder.clone());
                    }
                    if folder.is_empty() {
                        // Added from the page's own list (its folder is the project's already, or the
                        // page sent it on its own): no folder joins from here.
                        at.clear();
                    }
                    self.projects[i].add_chat(session_id, &at)
                }
                None => false,
            },
            ProjectOp::RemoveChat { id, session_id } => match find(self, id) {
                Some(i) => self.projects[i].remove_chat(session_id),
                None => false,
            },
            ProjectOp::KeepReview { id } => match find(self, id) {
                Some(i) => self.projects[i].keep_review(),
                None => false,
            },
            // The project only: its tabs close in every window's saved layout too.
            ProjectOp::SetPrivate { id, private } => match self.projects.iter_mut().find(|p| &p.id == id) {
                Some(p) if p.private != *private => {
                    p.private = *private;
                    true
                }
                _ => false,
            },
            ProjectOp::SetPorts { id, ports } => match self.projects.iter_mut().find(|p| &p.id == id) {
                Some(p) if &p.ports != ports => {
                    p.ports = ports.clone();
                    true
                }
                _ => false,
            },
            ProjectOp::Delete { id, .. } => {
                let before = self.projects.len();
                self.projects.retain(|p| &p.id != id);
                if before == self.projects.len() {
                    return false;
                }
                self.deleted.push(id.clone());
                for w in self.windows.values_mut() {
                    w.tabs.retain(|t| t.project.as_ref() != Some(id));
                    if !w.tabs.iter().any(|t| t.id == w.active) {
                        w.active = w.tabs.first().map(|t| t.id.clone()).unwrap_or_default();
                    }
                }
                true
            }
        }
    }

    /// A fork goes where the original is (P2): into every project the original is on the list of.
    /// Returns whether anything changed.
    pub fn fork_joins(&mut self, original: &str, fork: &str) -> bool {
        let mut changed = false;
        for p in self.projects.iter_mut().filter(|p| p.has(original)) {
            changed |= p.add_chat(fork, &[]);
        }
        changed
    }

    /// What a page of `window` is sent on connect. A window not seen before starts from the most
    /// recently used layout, or from none (the page adds Everything).
    pub fn connect(&mut self, window: &str, now: u64) -> Workspace {
        self.tidy(now);
        if !self.windows.contains_key(window) {
            // Its layout starts from the window used last; its Safe-Share switch starts off, always.
            let start = self.windows.values().max_by_key(|w| w.used).map(|w| WindowEntry { tabs: w.tabs.clone(), active: w.active.clone(), used: 0, seen: now, safe_share: false }).unwrap_or_default();
            self.windows.insert(window.to_owned(), start);
        }
        let w = self.windows.get_mut(window).expect("inserted above");
        w.seen = now;
        Workspace { projects: self.projects.clone(), tabs: w.tabs.clone(), active: w.active.clone(), safe_share: w.safe_share }
    }

    /// Safe-Share: one window's switch. Returns whether it changed.
    pub fn set_safe_share(&mut self, window: &str, on: bool, now: u64) -> bool {
        let w = self.windows.entry(window.to_owned()).or_default();
        w.seen = now;
        let changed = w.safe_share != on;
        w.safe_share = on;
        changed
    }

    /// Whether a window is on.
    pub fn safe_share_on(&self, window: &str) -> bool {
        self.windows.get(window).is_some_and(|w| w.safe_share)
    }

    /// One window's layout, as its page saved it.
    pub fn save_layout(&mut self, window: &str, tabs: Vec<WorkspaceTab>, active: String, now: u64) {
        let w = self.windows.entry(window.to_owned()).or_default();
        if w.tabs != tabs || w.active != active {
            w.used = now;
        }
        w.tabs = tabs;
        w.active = active;
        w.seen = now;
        self.tidy(now);
    }

    /// Drop windows not seen for 30 days.
    pub fn tidy(&mut self, now: u64) {
        self.windows.retain(|_, w| now.saturating_sub(w.seen) < KEEP_MS);
    }
}

/// One chat as the move-over sees it: its id, folder, last activity (seconds) and whether archived.
pub struct Seen<'a> {
    pub id: &'a str,
    pub folder: &'a str,
    pub updated: Option<i64>,
    pub archived: bool,
}

/// What one project held before the specification (turn 41's shape): when each folder joined, the
/// chats brought in and the chats left out.
#[derive(Deserialize, Default)]
struct Before41 {
    #[serde(default)]
    since: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    brought: Vec<String>,
    #[serde(default)]
    left_out: Vec<String>,
}

/// Seconds since the epoch of an RFC 3339 time (UTC, as every time in the state is written).
pub fn secs(s: &str) -> Option<i64> {
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, m, d, hh, mm, ss) = (n(0, 4)?, n(5, 7)?, n(8, 10)?, n(11, 13)?, n(14, 16)?, n(17, 19)?);
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// Today's rule, once more, for the move-over only: a chat showed in a project's view when it was not
/// left out, was in one of the project's folders, and was brought in, or its folder had no join time
/// (joined before), or it was active since the folder joined.
fn showed(b: &Before41, folders: &[String], c: &Seen) -> bool {
    if b.left_out.iter().any(|x| x == c.id) || !folders.iter().any(|f| f == c.folder) {
        return false;
    }
    if b.brought.iter().any(|x| x == c.id) {
        return true;
    }
    match b.since.get(c.folder).and_then(|s| secs(s)) {
        None => true,
        Some(since) => c.updated.is_some_and(|u| u >= since),
    }
}

/// The move-over (the specification's "Moving today's projects over"): every project saved in today's
/// shape (no `chats` yet) gets its list, exactly the chats it shows today (the list's Folders: not
/// archived; an archived chat only if it was brought in by hand), and its review, the ones there only
/// by today's guessing (shown, not brought in). Projects already in the new shape are left alone, so it
/// runs once. Returns each moved project's (name, chats shown, archived chats on the list, to review);
/// the caller saves and backs up.
pub fn move_over(text: &str, store: &mut Store, chats: &[Seen]) -> Vec<(String, usize, usize, usize)> {
    let v: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
    let raw = v.get("projects").and_then(|p| p.as_array()).cloned().unwrap_or_default();
    let mut moved = Vec::new();
    for r in raw {
        if r.get("chats").is_some() {
            continue;
        }
        let Some(id) = r.get("id").and_then(|x| x.as_str()) else { continue };
        let Some(p) = store.projects.iter_mut().find(|p| p.id == id) else { continue };
        let b: Before41 = serde_json::from_value(r.clone()).unwrap_or_default();
        let list: Vec<&Seen> = chats.iter().filter(|c| showed(&b, &p.folders, c) && (!c.archived || b.brought.iter().any(|x| x == c.id))).collect();
        p.chats = list.iter().map(|c| c.id.to_owned()).collect();
        p.review = list.iter().filter(|c| !c.archived && !b.brought.iter().any(|x| x == c.id)).map(|c| c.id.to_owned()).collect();
        let archived = list.iter().filter(|c| c.archived).count();
        moved.push((p.name.clone(), p.chats.len() - archived, archived, p.review.len()));
    }
    moved
}

/// The store and its file.
pub struct WorkspaceFile {
    path: PathBuf,
    pub store: Store,
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

impl WorkspaceFile {
    pub fn load(path: PathBuf) -> Self {
        let store = std::fs::read_to_string(&path).map(|t| Store::parse(&t, now_ms())).unwrap_or_default();
        Self { path, store }
    }

    /// The move-over, once, at the host's start (see [`move_over`]): today's file is kept first as
    /// `workspace.before-projects.json` beside it (never overwritten), then the lists are saved.
    pub fn move_over(&mut self, chats: &[Seen]) -> Vec<(String, usize, usize, usize)> {
        let Ok(text) = std::fs::read_to_string(&self.path) else { return vec![] };
        let moved = move_over(&text, &mut self.store, chats);
        if !moved.is_empty() {
            let backup = self.path.with_file_name("workspace.before-projects.json");
            if !backup.exists() && std::fs::write(&backup, &text).is_err() {
                eprintln!("projects: could not keep {}; not moved over", backup.display());
                self.store = Store::parse(&text, now_ms());
                return vec![];
            }
            self.save();
            for (name, shown, archived, review) in &moved {
                eprintln!("projects: moved over {name}: {shown} chats shown ({review} there only by the old rule, to review), {archived} archived");
            }
        }
        moved
    }

    /// Written whole, through a temporary file, so a crash never leaves half a file.
    pub fn save(&self) {
        let tmp = self.path.with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::to_string_pretty(&self.store).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wire::Layout;

    fn tab(id: &str, project: Option<&str>, pane: &str, session: Option<&str>) -> WorkspaceTab {
        WorkspaceTab {
            id: id.into(),
            project: project.map(str::to_owned),
            layout: Layout::Pane { id: pane.into(), session: session.map(str::to_owned), widget: None, locked: false },
            focused: pane.into(),
            floats: vec![],
        }
    }

    impl Store {
        fn apply_(&mut self, op: &ProjectOp) -> bool {
            self.apply(op, &|_| vec![])
        }
    }

    #[test]
    fn the_move_over_keeps_what_each_project_shows_and_reviews_the_guessed_ones() {
        // Today's shape: alpha joined Old at 10:00; a2 brought in; out left out.
        let text = r#"{"projects":[
            {"id":"old","name":"Old","folders":["/a"],"since":{"/a":"2026-11-04T10:00:00Z"},"brought":["a2","arch2"],"left_out":["out"]},
            {"id":"legacy","name":"Legacy","folders":["/b"]},
            {"id":"video","name":"Video","folders":[]},
            {"id":"new","name":"New","folders":["/a"],"chats":["z"]}],"windows":{}}"#;
        let mut s = Store::parse(text, 1);
        let t = |x: &str| secs(x);
        let chats = [
            Seen { id: "a1", folder: "/a", updated: t("2026-11-04T11:00:00Z"), archived: false },
            Seen { id: "a2", folder: "/a", updated: t("2026-11-01T11:00:00Z"), archived: false },
            Seen { id: "old1", folder: "/a", updated: t("2026-11-01T11:00:00Z"), archived: false },
            Seen { id: "out", folder: "/a", updated: t("2026-11-04T12:00:00Z"), archived: false },
            Seen { id: "arch", folder: "/a", updated: t("2026-11-04T12:00:00Z"), archived: true },
            Seen { id: "arch2", folder: "/a", updated: t("2026-11-01T12:00:00Z"), archived: true },
            Seen { id: "inner", folder: "/a/i", updated: t("2026-11-04T12:00:00Z"), archived: false },
            Seen { id: "b1", folder: "/b", updated: t("2020-01-01T00:00:00Z"), archived: false },
        ];
        let moved = move_over(text, &mut s, &chats);
        assert_eq!(moved, vec![("Old".to_string(), 2, 1, 1), ("Legacy".to_string(), 1, 0, 1), ("Video".to_string(), 0, 0, 0)]);
        let p = |id: &str| s.projects.iter().find(|p| p.id == id).unwrap().clone();
        assert_eq!(p("old").chats, vec!["a1", "a2", "arch2"]);
        assert_eq!(p("old").review, vec!["a1"]);
        assert_eq!(p("legacy").chats, vec!["b1"]);
        assert!(p("video").chats.is_empty());
        // A project already in the new shape is left alone, and run again nothing moves.
        assert_eq!(p("new").chats, vec!["z"]);
        let again = serde_json::to_string(&s).unwrap();
        assert!(!again.contains("since") && !again.contains("brought") && !again.contains("left_out"));
        let mut s2 = Store::parse(&again, 2);
        assert!(move_over(&again, &mut s2, &chats).is_empty());
        assert_eq!(s2.projects, s.projects);
    }

    /// Safe-Share: a window's switch is its own, kept through a reload, off for a new window (even one that
    /// starts from an on window's layout); a project's private mark is one operation, applied once.
    #[test]
    fn safe_share_is_per_window_and_private_is_on_the_project() {
        let mut s = Store::default();
        s.connect("shared", 1);
        s.save_layout("shared", vec![tab("t1", None, "p1", None)], "t1".into(), 2);
        assert!(!s.connect("shared", 3).safe_share);
        assert!(s.set_safe_share("shared", true, 4));
        assert!(!s.set_safe_share("shared", true, 5));
        assert!(s.connect("shared", 6).safe_share, "kept through a reload");
        let own = s.connect("own", 7);
        assert!(!own.safe_share, "a new window starts off");
        assert_eq!(own.tabs.len(), 1, "its layout starts from the one used last");
        let back = Store::parse(&serde_json::to_string(&s).unwrap(), 8);
        assert!(back.safe_share_on("shared") && !back.safe_share_on("own"));
        s.apply_(&ProjectOp::Create { project: Project { id: "r".into(), name: "Riley".into(), ..Default::default() } });
        assert!(s.apply_(&ProjectOp::SetPrivate { id: "r".into(), private: true }));
        assert!(!s.apply_(&ProjectOp::SetPrivate { id: "r".into(), private: true }));
        assert!(s.projects[0].private);
        assert!(s.apply_(&ProjectOp::SetPrivate { id: "r".into(), private: false }));
        assert!(!s.projects[0].private);
    }

    #[test]
    fn the_ways_in_and_out_and_nothing_else() {
        let places = |c: &str| -> Vec<String> { match c { "a1" | "a2" | "f1" => vec!["/a".into()], "ai" => vec!["/a/i".into()], "b1" => vec!["/b".into()], _ => vec![] } };
        let mut s = Store::default();
        for id in ["p", "q"] {
            s.apply(&ProjectOp::Create { project: Project { id: id.into(), name: id.into(), folders: vec!["/a".into()], ..Default::default() } }, &places);
        }
        // A folder brings nothing; a chat is added with its folder (beta joins p, clean).
        assert!(s.apply(&ProjectOp::AddChat { id: "p".into(), session_id: "b1".into(), folder: "/b".into() }, &places));
        assert!(s.apply(&ProjectOp::AddChat { id: "p".into(), session_id: "a1".into(), folder: "/a".into() }, &places));
        assert!(s.apply(&ProjectOp::AddChat { id: "p".into(), session_id: "ai".into(), folder: "/a/i".into() }, &places));
        assert_eq!(s.projects[0].folders, vec!["/a".to_string(), "/b".to_string()]);
        assert_eq!(s.projects[0].chats, vec!["b1", "a1", "ai"]);
        assert!(s.projects[1].chats.is_empty());
        // A fork goes into every project the original is in.
        s.apply(&ProjectOp::AddChat { id: "q".into(), session_id: "a1".into(), folder: String::new() }, &places);
        assert!(s.fork_joins("a1", "f1"));
        assert!(s.projects.iter().all(|p| p.has("f1")));
        assert!(!s.fork_joins("zz", "f2"));
        // Remove from one project: the other keeps it (P5).
        assert!(s.apply(&ProjectOp::RemoveChat { id: "q".into(), session_id: "a1".into() }, &places));
        assert!(!s.projects[1].has("a1") && s.projects[0].has("a1"));
        // A folder off takes its chats (and the inner folder's) off; back on, clean (P3a).
        assert!(s.apply(&ProjectOp::RemoveFolder { id: "p".into(), path: "/a".into() }, &places));
        assert_eq!(s.projects[0].chats, vec!["b1"]);
        assert!(s.apply(&ProjectOp::AddFolder { id: "p".into(), path: "/a".into() }, &places));
        assert_eq!(s.projects[0].chats, vec!["b1"]);
        // Saved and read back as written (P10).
        let back = Store::parse(&serde_json::to_string(&s).unwrap(), 3);
        assert_eq!(back.projects, s.projects);
        // The review: Keep all once.
        s.projects[0].review = vec!["b1".into()];
        assert!(s.apply(&ProjectOp::KeepReview { id: "p".into() }, &places));
        assert!(!s.apply(&ProjectOp::KeepReview { id: "p".into() }, &places));
        assert!(s.projects[0].has("b1"));
    }

    #[test]
    fn deleting_a_project_closes_its_tabs_in_every_window_and_nothing_else() {
        let mut s = Store::default();
        s.apply_(&ProjectOp::Create { project: Project { id: "p".into(), name: "P".into(), folders: vec!["/a".into()], ..Default::default() } });
        s.apply_(&ProjectOp::Create { project: Project { id: "q".into(), name: "Q".into(), folders: vec!["/a".into()], ..Default::default() } });
        for w in ["w1", "w2"] {
            s.windows.insert(w.into(), WindowEntry { tabs: vec![tab("everything", None, "e", None), tab("tp", Some("p"), "x", Some("c1")), tab("tq", Some("q"), "y", None)], active: "tp".into(), used: 1, seen: 1, safe_share: false });
        }
        assert!(s.apply_(&ProjectOp::Delete { id: "p".into(), stop_services: false }));
        assert_eq!(s.projects.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), vec!["q"]);
        // The other project keeps the shared folder.
        assert_eq!(s.projects[0].folders, vec!["/a".to_string()]);
        for w in s.windows.values() {
            assert_eq!(w.tabs.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), vec!["everything", "tq"]);
            assert_eq!(w.active, "everything");
        }
        // Twice is a no-op; a page that had not heard can't make it again.
        assert!(!s.apply_(&ProjectOp::Delete { id: "p".into(), stop_services: false }));
        assert!(!s.apply_(&ProjectOp::Create { project: Project { id: "p".into(), name: "P".into(), folders: vec![], ..Default::default() } }));
        let back = Store::parse(&serde_json::to_string(&s).unwrap(), 2);
        assert_eq!(back.deleted, vec!["p".to_string()]);
    }

    #[test]
    fn project_changes_from_two_pages_both_land() {
        let mut s = Store::default();
        // Page A creates a project; page B, which never saw A's whole file, renames it and adds a folder.
        assert!(s.apply_(&ProjectOp::Create { project: Project { id: "p1".into(), name: "Pioneer".into(), folders: vec!["/a".into()], ..Default::default() } }));
        assert!(!s.apply_(&ProjectOp::Create { project: Project { id: "p1".into(), name: "again".into(), folders: vec![], ..Default::default() } }));
        assert!(s.apply_(&ProjectOp::Rename { id: "p1".into(), name: "Pioneer 2".into() }));
        assert!(s.apply_(&ProjectOp::AddFolder { id: "p1".into(), path: "/b".into() }));
        // A, meanwhile, creates another: nothing of B's is lost.
        assert!(s.apply_(&ProjectOp::Create { project: Project { id: "p2".into(), name: "Chat".into(), folders: vec![], ..Default::default() } }));
        assert_eq!(s.projects.len(), 2);
        assert_eq!(s.projects[0].name, "Pioneer 2");
        assert_eq!(s.projects[0].folders, vec!["/a".to_string(), "/b".to_string()]);
        // Applying the same change twice is harmless.
        assert!(!s.apply_(&ProjectOp::AddFolder { id: "p1".into(), path: "/b".into() }));
        assert!(s.apply_(&ProjectOp::RemoveFolder { id: "p1".into(), path: "/a".into() }));
        assert!(!s.apply_(&ProjectOp::RemoveFolder { id: "p1".into(), path: "/a".into() }));
        assert!(!s.apply_(&ProjectOp::Rename { id: "nope".into(), name: "x".into() }));
    }

    #[test]
    fn each_window_keeps_its_own_layout_and_new_ones_start_from_the_latest() {
        let mut s = Store::default();
        // The first window ever: no layout (the page adds Everything).
        let a = s.connect("A", 1_000);
        assert!(a.tabs.is_empty());
        s.save_layout("A", vec![tab("everything", None, "pa", Some("s1"))], "everything".into(), 2_000);
        // B starts from A's layout, then changes its own.
        let b = s.connect("B", 3_000);
        assert_eq!(b.tabs, vec![tab("everything", None, "pa", Some("s1"))]);
        s.save_layout("B", vec![tab("everything", None, "pb", Some("s2"))], "everything".into(), 4_000);
        // A reconnects (a reload): still its own.
        assert_eq!(s.connect("A", 5_000).tabs, vec![tab("everything", None, "pa", Some("s1"))]);
        assert_eq!(s.connect("B", 5_000).tabs, vec![tab("everything", None, "pb", Some("s2"))]);
        // A third window starts from the most recently changed layout (B's), not the last connected.
        assert_eq!(s.connect("C", 6_000).tabs, vec![tab("everything", None, "pb", Some("s2"))]);
        // Projects are the same for all.
        s.apply_(&ProjectOp::Create { project: Project { id: "p".into(), name: "P".into(), folders: vec![], ..Default::default() } });
        assert_eq!(s.connect("A", 7_000).projects.len(), 1);
        assert_eq!(s.connect("B", 7_000).projects.len(), 1);
    }

    #[test]
    fn windows_unseen_for_30_days_go_and_the_old_file_still_reads() {
        let mut s = Store::default();
        s.save_layout("old", vec![tab("everything", None, "p", None)], "everything".into(), 1_000);
        s.save_layout("new", vec![tab("everything", None, "q", None)], "everything".into(), KEEP_MS);
        s.tidy(KEEP_MS + 2_000);
        assert!(!s.windows.contains_key("old"));
        assert!(s.windows.contains_key("new"));
        // The file before windows: its projects stay shared, its tabs are where new windows start.
        let before = r#"{"projects":[{"id":"p1","name":"P","folders":["/a"]}],"tabs":[{"id":"everything","project":null,"layout":{"kind":"pane","id":"x","session":"s9"},"focused":"x"}],"active":"everything"}"#;
        let mut s = Store::parse(before, 10);
        assert_eq!(s.projects.len(), 1);
        let w = s.connect("fresh", 20);
        assert_eq!(w.tabs, vec![tab("everything", None, "x", Some("s9"))]);
        // And the current shape reads back as written.
        let text = serde_json::to_string(&s).unwrap();
        assert_eq!(Store::parse(&text, 30), s);
    }
}
