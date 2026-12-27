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

/// Stable project id for the seeded normal Default project under `project-first-workspaces`.
pub const DEFAULT_PROJECT_ID: &str = "proj-default";

/// Default display name for the seeded Default project.
pub const DEFAULT_PROJECT_NAME: &str = "Default";

/// Tab id used when opening the seeded Default project automatically.
pub const DEFAULT_TAB_ID: &str = "tab-proj-default";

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
    /// One-shot guard for initial Default project seeding under `project-first-workspaces`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default_seeded: bool,
    /// Set once the owner renames `proj-default`, preventing future external sessions from
    /// attaching to it as a catch-all.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default_renamed: bool,
}

/// One chat snapshot passed into one-shot Default project seeding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeedChat {
    pub id: String,
    pub folder: String,
    /// All places this chat lives (its folder plus its main repository root for a worktree).
    pub places: Vec<String>,
    pub archived: bool,
}

/// Whether `folder` is equal to or an ancestor of any folder owned by a `private: true` project.
/// Adding such a folder to a public project would cause prefix-based `Project::holds` to match
/// private sub-repositories.
pub fn is_ancestor_of_private_folder(projects: &[Project], folder: &str) -> bool {
    if folder.is_empty() {
        return false;
    }
    projects
        .iter()
        .filter(|p| p.private)
        .flat_map(|p| p.folders.iter())
        .any(|pf| !pf.is_empty() && wire::folder_within(pf, folder))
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
                let mut s = Store {
                    projects: b.projects,
                    windows: HashMap::new(),
                    deleted: vec![],
                    default_seeded: false,
                    default_renamed: false,
                };
                if !b.tabs.is_empty() {
                    s.windows.insert("before-windows".into(), WindowEntry { tabs: b.tabs, active: b.active, used: now, seen: now, safe_share: false });
                }
                s
            }
            Err(_) => Store::default(),
        }
    }

    /// Apply one project change with default (legacy) tab-fallback behavior.
    pub fn apply(&mut self, op: &ProjectOp, places: &dyn Fn(&str) -> Vec<String>) -> bool {
        self.apply_for(op, places, false)
    }

    /// Apply one project change. Returns whether anything changed. `places(chat)` is where a chat
    /// lives (its folder, and its repository's main folder when it is a copy), for the two changes that
    /// ask: a folder taken off and a chat added (its folder joins when the project lacks it).
    /// When `project_first` is true, deleting a project selects the first remaining real project tab
    /// (`t.project.is_some()`) instead of dormant index `0`.
    pub fn apply_for(&mut self, op: &ProjectOp, places: &dyn Fn(&str) -> Vec<String>, project_first: bool) -> bool {
        let find = |s: &mut Self, id: &str| s.projects.iter().position(|p| p.id == id);
        match op {
            ProjectOp::Create { project } => {
                if self.projects.iter().any(|p| p.id == project.id) || self.deleted.contains(&project.id) {
                    return false;
                }
                // A new project's folders bring no chat in; it has nothing to review.
                let mut p = project.clone();
                p.review.clear();
                self.projects.push(p);
                true
            }
            ProjectOp::Rename { id, name } => match self.projects.iter_mut().find(|p| &p.id == id) {
                Some(p) if &p.name != name => {
                    p.name = name.clone();
                    if id == DEFAULT_PROJECT_ID {
                        self.default_renamed = true;
                    }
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
                if !self.deleted.contains(id) {
                    self.deleted.push(id.clone());
                }
                for w in self.windows.values_mut() {
                    w.tabs.retain(|t| t.project.as_ref() != Some(id));
                    if !w.tabs.iter().any(|t| t.id == w.active) {
                        w.active = if project_first {
                            w.tabs
                                .iter()
                                .find(|t| t.project.is_some())
                                .map(|t| t.id.clone())
                                .unwrap_or_default()
                        } else {
                            w.tabs.first().map(|t| t.id.clone()).unwrap_or_default()
                        };
                    }
                }
                true
            }
        }
    }

    /// One-shot idempotent Default project seeding for `project-first-workspaces`.
    /// Returns whether the store was mutated.
    pub fn seed_default_project(&mut self, chats: &[SeedChat], listed_folders: &[String]) -> bool {
        if self.default_seeded || self.deleted.iter().any(|d| d == DEFAULT_PROJECT_ID) {
            return false;
        }
        if self.projects.iter().any(|p| p.id == DEFAULT_PROJECT_ID) {
            self.default_seeded = true;
            return true;
        }

        let was_empty = self.projects.is_empty() && self.deleted.is_empty();

        // 1. Unified unassigned-chat sweep across both empty and populated project lists.
        let unassigned: Vec<&SeedChat> = chats
            .iter()
            .filter(|c| !c.archived)
            .filter(|c| {
                !self
                    .projects
                    .iter()
                    .any(|p| p.has(&c.id) || p.review.iter().any(|r| r == &c.id))
            })
            .collect();

        // 2. Partition via `wire::safeshare::private_of`: chats in private folders or worktrees
        //    never enter public Default; they attach to their private project's review list.
        let mut public_unassigned: Vec<&SeedChat> = Vec::new();
        for c in unassigned {
            let place_refs: Vec<&str> = if c.places.is_empty() {
                if c.folder.is_empty() {
                    vec![]
                } else {
                    vec![c.folder.as_str()]
                }
            } else {
                c.places.iter().map(String::as_str).collect()
            };
            if wire::safeshare::private_of(&self.projects, Some(&c.id), &place_refs) {
                if let Some(priv_proj) = self.projects.iter_mut().find(|p| {
                    p.private
                        && place_refs.iter().any(|f| {
                            !f.is_empty()
                                && (p.holds(f)
                                    || wire::safeshare::copy_root(f).is_some_and(|r| p.holds(r)))
                        })
                }) {
                    if !priv_proj.has(&c.id) {
                        priv_proj.chats.push(c.id.clone());
                    }
                    if !priv_proj.review.iter().any(|r| r == &c.id) {
                        priv_proj.review.push(c.id.clone());
                    }
                }
            } else {
                public_unassigned.push(c);
            }
        }

        // 3. Build public Default chat list and safe folders (ancestor-folder guard skips any
        //    folder that is an ancestor of a `private: true` project's folder).
        let mut public_ids: Vec<String> = Vec::new();
        let mut safe_folders: Vec<String> = Vec::new();
        for c in &public_unassigned {
            if !public_ids.contains(&c.id) {
                public_ids.push(c.id.clone());
            }
            if !c.folder.is_empty()
                && !is_ancestor_of_private_folder(&self.projects, &c.folder)
                && !safe_folders.contains(&c.folder)
            {
                safe_folders.push(c.folder.clone());
            }
        }
        for f in listed_folders {
            if !f.is_empty()
                && !self.projects.iter().any(|p| p.holds(f))
                && !wire::safeshare::private_of(&self.projects, None, &[f.as_str()])
                && !is_ancestor_of_private_folder(&self.projects, f)
                && !safe_folders.contains(f)
            {
                safe_folders.push(f.clone());
            }
        }

        // 4. Seed decision: create Default on empty/clean installs (carrying saved Everything
        //    panes directly into Default with zero banner) or when non-private strays exist.
        if was_empty {
            self.projects.push(Project {
                id: DEFAULT_PROJECT_ID.into(),
                name: DEFAULT_PROJECT_NAME.into(),
                folders: safe_folders,
                chats: public_ids,
                review: vec![],
                ports: vec![],
                private: false,
            });
            for w in self.windows.values_mut() {
                if !w.tabs.iter().any(|t| t.project.as_deref() == Some(DEFAULT_PROJECT_ID)) {
                    let (layout, focused, floats) = w
                        .tabs
                        .iter()
                        .find(|t| t.project.is_none())
                        .map(|t| rekey_tab_panes(&t.layout, &t.focused, &t.floats, "default-"))
                        .unwrap_or_else(|| {
                            (
                                wire::Layout::Pane {
                                    id: "pane-default".into(),
                                    session: None,
                                    widget: None,
                                    locked: false,
                                },
                                "pane-default".into(),
                                vec![],
                            )
                        });
                    w.tabs.push(WorkspaceTab {
                        id: DEFAULT_TAB_ID.into(),
                        project: Some(DEFAULT_PROJECT_ID.into()),
                        layout,
                        focused,
                        floats,
                    });
                    let active_is_real = w
                        .tabs
                        .iter()
                        .find(|t| t.id == w.active)
                        .is_some_and(|t| t.project.is_some());
                    if !active_is_real {
                        w.active = DEFAULT_TAB_ID.into();
                    }
                }
            }
        } else if !public_ids.is_empty() || !safe_folders.is_empty() {
            self.projects.push(Project {
                id: DEFAULT_PROJECT_ID.into(),
                name: DEFAULT_PROJECT_NAME.into(),
                folders: safe_folders,
                chats: public_ids,
                review: vec![],
                ports: vec![],
                private: false,
            });
            for w in self.windows.values_mut() {
                if w.tabs.iter().all(|t| t.project.is_none()) {
                    w.tabs.push(WorkspaceTab {
                        id: DEFAULT_TAB_ID.into(),
                        project: Some(DEFAULT_PROJECT_ID.into()),
                        layout: wire::Layout::Pane {
                            id: "pane-default".into(),
                            session: None,
                            widget: None,
                            locked: false,
                        },
                        focused: "pane-default".into(),
                        floats: vec![],
                    });
                    w.active = DEFAULT_TAB_ID.into();
                }
            }
        }

        self.default_seeded = true;
        true
    }

    /// Attach a newly discovered external or CLI session in priority order:
    /// (a) holding project's `review` list (private projects checked first via `private_of` / `places`);
    /// (b) `proj-default` only while it exists, `!default_renamed`, and `private == false` (respecting
    ///     the ancestor-folder guard);
    /// (c) otherwise leave unattached.
    pub fn attach_discovered_session(&mut self, session_id: &str, folder: &str, places: &[String]) -> bool {
        if session_id.is_empty()
            || self
                .projects
                .iter()
                .any(|p| p.has(session_id) || p.review.iter().any(|r| r == session_id))
        {
            return false;
        }
        let place_refs: Vec<&str> = if places.is_empty() {
            if folder.is_empty() {
                vec![]
            } else {
                vec![folder]
            }
        } else {
            places.iter().map(String::as_str).collect()
        };

        // (a) Holding project's review list: private projects first so private chats never leak.
        let holds_any = |p: &Project| {
            place_refs.iter().any(|f| {
                !f.is_empty()
                    && (p.holds(f) || wire::safeshare::copy_root(f).is_some_and(|r| p.holds(r)))
            })
        };
        if wire::safeshare::private_of(&self.projects, Some(session_id), &place_refs) {
            if let Some(p) = self.projects.iter_mut().find(|p| p.private && holds_any(p)) {
                if !p.has(session_id) {
                    p.chats.push(session_id.to_owned());
                }
                if !p.review.iter().any(|r| r == session_id) {
                    p.review.push(session_id.to_owned());
                }
                return true;
            }
        }
        if let Some(p) = self.projects.iter_mut().find(|p| !p.private && holds_any(p)) {
            if !p.has(session_id) {
                p.chats.push(session_id.to_owned());
            }
            if !p.review.iter().any(|r| r == session_id) {
                p.review.push(session_id.to_owned());
            }
            return true;
        }

        // (b) Public, unrenamed `proj-default` fallback (respecting ancestor-folder guard).
        if !self.default_renamed {
            let allow_folder =
                !folder.is_empty() && !is_ancestor_of_private_folder(&self.projects, folder);
            if let Some(p) = self
                .projects
                .iter_mut()
                .find(|p| p.id == DEFAULT_PROJECT_ID && !p.private)
            {
                if allow_folder {
                    p.add_folder(folder);
                }
                if !p.has(session_id) {
                    p.chats.push(session_id.to_owned());
                }
                return true;
            }
        }

        // (c) Leave unattached.
        false
    }

    /// A fork goes where the original is: into every project the original is on the list of.
    /// Returns whether anything changed.
    pub fn fork_joins(&mut self, original: &str, fork: &str) -> bool {
        let mut changed = false;
        for p in self.projects.iter_mut().filter(|p| p.has(original)) {
            changed |= p.add_chat(fork, &[]);
        }
        changed
    }

    /// What a page of `window` is sent on connect (legacy mode).
    pub fn connect(&mut self, window: &str, now: u64) -> Workspace {
        self.connect_for(window, now, false)
    }

    /// What a page of `window` is sent on connect. A window not seen before starts from the most
    /// recently used layout (or opens `Default` on a clean `project-first-workspaces` install).
    /// When `project_first` is true, dormant `project: None` tabs stay on disk but are omitted
    /// from the live returned `Workspace`.
    pub fn connect_for(&mut self, window: &str, now: u64, project_first: bool) -> Workspace {
        self.tidy(now);
        if !self.windows.contains_key(window) {
            // Its layout starts from the window used last; its Safe-Share switch starts off, always.
            let mut start = self
                .windows
                .values()
                .max_by_key(|w| w.used)
                .map(|w| WindowEntry {
                    tabs: w.tabs.clone(),
                    active: w.active.clone(),
                    used: 0,
                    seen: now,
                    safe_share: false,
                })
                .unwrap_or_default();
            if project_first
                && start.tabs.iter().all(|t| t.project.is_none())
                && self.projects.iter().any(|p| p.id == DEFAULT_PROJECT_ID)
            {
                start.tabs.push(WorkspaceTab {
                    id: DEFAULT_TAB_ID.into(),
                    project: Some(DEFAULT_PROJECT_ID.into()),
                    layout: wire::Layout::Pane {
                        id: "pane-default".into(),
                        session: None,
                        widget: None,
                        locked: false,
                    },
                    focused: "pane-default".into(),
                    floats: vec![],
                });
                start.active = DEFAULT_TAB_ID.into();
            }
            self.windows.insert(window.to_owned(), start);
        }
        let w = self.windows.get_mut(window).expect("inserted above");
        w.seen = now;
        if project_first {
            let tabs: Vec<WorkspaceTab> = w
                .tabs
                .iter()
                .filter(|t| t.project.is_some())
                .cloned()
                .collect();
            let active = if tabs.iter().any(|t| t.id == w.active) {
                w.active.clone()
            } else {
                tabs.first().map(|t| t.id.clone()).unwrap_or_default()
            };
            Workspace {
                projects: self.projects.clone(),
                tabs,
                active,
                safe_share: w.safe_share,
            }
        } else {
            Workspace {
                projects: self.projects.clone(),
                tabs: w.tabs.clone(),
                active: w.active.clone(),
                safe_share: w.safe_share,
            }
        }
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

    /// One window's layout, as its page saved it (legacy mode).
    pub fn save_layout(&mut self, window: &str, tabs: Vec<WorkspaceTab>, active: String, now: u64) {
        self.save_layout_for(window, tabs, active, now, false);
    }

    /// One window's layout, as its page saved it.
    /// When `project_first` is true: drops any incoming `project: None` tabs from stale/cached
    /// pages and preserves existing on-disk `project: None` tabs verbatim so toggling the flag
    /// back off restores the exact pre-flag layout.
    pub fn save_layout_for(
        &mut self,
        window: &str,
        tabs: Vec<WorkspaceTab>,
        active: String,
        now: u64,
        project_first: bool,
    ) {
        let w = self.windows.entry(window.to_owned()).or_default();
        let (next_tabs, next_active) = if project_first {
            let preserved: Vec<WorkspaceTab> = w
                .tabs
                .iter()
                .filter(|t| t.project.is_none())
                .cloned()
                .collect();
            let incoming_projects: Vec<WorkspaceTab> = tabs
                .into_iter()
                .filter(|t| t.project.is_some())
                .collect();
            let resolved_active = if incoming_projects.iter().any(|t| t.id == active) {
                active
            } else {
                incoming_projects
                    .first()
                    .map(|t| t.id.clone())
                    .unwrap_or_default()
            };
            let mut merged = preserved;
            merged.extend(incoming_projects);
            (merged, resolved_active)
        } else if !tabs.iter().any(|t| t.project.is_none())
            && w.tabs.iter().any(|t| t.project.is_none())
        {
            // A page that still holds project-only tabs right after the prototype is toggled off
            // must never wipe the stored `Everything` tab on disk.
            let mut merged: Vec<WorkspaceTab> = w
                .tabs
                .iter()
                .filter(|t| t.project.is_none())
                .cloned()
                .collect();
            merged.extend(tabs);
            (merged, active)
        } else {
            (tabs, active)
        };
        if w.tabs != next_tabs || w.active != next_active {
            w.used = now;
        }
        w.tabs = next_tabs;
        w.active = next_active;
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

/// What one project held before the specification (shape): when each folder joined, the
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

    /// One-shot idempotent Default project seeding with atomic pre-seeding backup to
    /// `workspace.before-project-first.json` in the exact same directory and with matching
    /// permissions set at creation time.
    pub fn seed_default_project(&mut self, chats: &[SeedChat], listed_folders: &[String]) -> bool {
        if self.store.default_seeded
            || self.store.deleted.iter().any(|d| d == DEFAULT_PROJECT_ID)
        {
            return false;
        }
        let backup = self.path.with_file_name("workspace.before-project-first.json");
        if !backup.exists() {
            if let Some(parent) = backup.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let (content, mode) = if self.path.exists() {
                let Ok(text) = std::fs::read_to_string(&self.path) else {
                    eprintln!("projects: could not read {} before seeding", self.path.display());
                    return false;
                };
                #[cfg(unix)]
                let mode = {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::metadata(&self.path)
                        .ok()
                        .map(|m| m.permissions().mode() & 0o777)
                        .unwrap_or(0o600)
                };
                #[cfg(not(unix))]
                let mode = 0o600u32;
                (text, mode)
            } else {
                let pre = serde_json::to_string_pretty(&self.store).unwrap_or_default();
                (pre, 0o600u32)
            };
            if write_file_atomic_with_mode(&backup, content.as_bytes(), mode).is_err() {
                eprintln!("projects: could not keep {}; not seeded", backup.display());
                return false;
            }
        }
        let changed = self.store.seed_default_project(chats, listed_folders);
        if changed {
            self.save();
        }
        changed
    }

    /// Written whole, through a temporary file, so a crash never leaves half a file.
    pub fn save(&self) {
        let tmp = self.path.with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::to_string_pretty(&self.store).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

/// Clone a tab's layout, focused pane id, and floats with freshly prefixed pane ids so copying
/// `Everything` into `Default` never produces duplicate pane ids if both tabs are later live.
fn rekey_tab_panes(
    layout: &wire::Layout,
    focused: &str,
    floats: &[wire::Float],
    prefix: &str,
) -> (wire::Layout, String, Vec<wire::Float>) {
    fn rekey_layout(node: &wire::Layout, prefix: &str) -> wire::Layout {
        match node {
            wire::Layout::Pane {
                id,
                session,
                widget,
                locked,
            } => wire::Layout::Pane {
                id: format!("{prefix}{id}"),
                session: session.clone(),
                widget: widget.clone(),
                locked: *locked,
            },
            wire::Layout::Split { dir, ratio, a, b } => wire::Layout::Split {
                dir: *dir,
                ratio: *ratio,
                a: Box::new(rekey_layout(a, prefix)),
                b: Box::new(rekey_layout(b, prefix)),
            },
        }
    }
    let next_layout = rekey_layout(layout, prefix);
    let next_focused = if focused.is_empty() {
        String::new()
    } else {
        format!("{prefix}{focused}")
    };
    let next_floats = floats
        .iter()
        .map(|f| {
            let mut copy = f.clone();
            copy.id = format!("{prefix}{}", f.id);
            copy.layout = rekey_layout(&f.layout, prefix);
            if let Some(ref mut from) = copy.from {
                from.beside = from.beside.iter().map(|id| format!("{prefix}{id}")).collect();
            }
            copy
        })
        .collect();
    (next_layout, next_focused, next_floats)
}

/// Write `bytes` atomically to `dest` via a sibling temp file created with `mode`, synced before rename.
fn write_file_atomic_with_mode(dest: &std::path::Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = dest.with_file_name(format!(
        "{}.tmp.{}",
        dest.file_name().and_then(|n| n.to_str()).unwrap_or("backup"),
        std::process::id()
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut file = opts.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode));
    }
    std::fs::rename(&tmp, dest)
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

    fn seed_chat(id: &str, folder: &str, places: &[&str], archived: bool) -> SeedChat {
        SeedChat {
            id: id.into(),
            folder: folder.into(),
            places: places.iter().map(|s| (*s).to_owned()).collect(),
            archived,
        }
    }

    #[test]
    fn seeding_zero_projects_zero_chats_creates_clean_default_and_is_idempotent() {
        let mut s = Store::default();
        assert!(s.seed_default_project(&[], &[]));
        assert!(s.default_seeded);
        assert_eq!(s.projects.len(), 1);
        assert_eq!(s.projects[0].id, DEFAULT_PROJECT_ID);
        assert_eq!(s.projects[0].name, DEFAULT_PROJECT_NAME);
        assert!(!s.projects[0].private);
        assert!(s.projects[0].chats.is_empty());
        assert!(s.projects[0].folders.is_empty());
        // Fresh unseen window opens Default automatically.
        let w = s.connect_for("win-1", 100, true);
        assert_eq!(w.tabs.len(), 1);
        assert_eq!(w.tabs[0].project.as_deref(), Some(DEFAULT_PROJECT_ID));
        assert_eq!(w.active, w.tabs[0].id);
        // Running again is a no-op.
        assert!(!s.seed_default_project(&[seed_chat("late", "/x", &["/x"], false)], &[]));
    }

    #[test]
    fn seeding_everything_only_upgrader_carries_panes_folders_and_chats_into_default() {
        let mut s = Store::default();
        let split = Layout::Split {
            dir: wire::SplitDir::Row,
            ratio: 0.5,
            a: Box::new(Layout::Pane { id: "p1".into(), session: Some("c1".into()), widget: None, locked: false }),
            b: Box::new(Layout::Pane { id: "p2".into(), session: Some("c2".into()), widget: None, locked: true }),
        };
        s.windows.insert(
            "w1".into(),
            WindowEntry {
                tabs: vec![WorkspaceTab { id: "everything".into(), project: None, layout: split.clone(), focused: "p2".into(), floats: vec![] }],
                active: "everything".into(),
                used: 10,
                seen: 10,
                safe_share: false,
            },
        );
        let chats = vec![
            seed_chat("c1", "/repo/a", &["/repo/a"], false),
            seed_chat("c2", "/repo/b", &["/repo/b"], false),
            seed_chat("c-arch", "/repo/arch", &["/repo/arch"], true),
        ];
        assert!(s.seed_default_project(&chats, &[]));
        assert_eq!(s.projects.len(), 1);
        assert_eq!(s.projects[0].id, DEFAULT_PROJECT_ID);
        assert_eq!(s.projects[0].chats, vec!["c1", "c2"]);
        assert_eq!(s.projects[0].folders, vec!["/repo/a", "/repo/b"]);
        // Live workspace omits Everything and carries the saved split panes into Default with fresh pane IDs.
        let live = s.connect_for("w1", 20, true);
        assert_eq!(live.tabs.len(), 1);
        assert_eq!(live.tabs[0].project.as_deref(), Some(DEFAULT_PROJECT_ID));
        let (expected_default_layout, expected_default_focus, expected_floats) =
            rekey_tab_panes(
                &split,
                "p2",
                &[wire::Float {
                    id: "f1".into(),
                    layout: wire::Layout::Pane {
                        id: "fp1".into(),
                        session: None,
                        widget: None,
                        locked: false,
                    },
                    x: 0.1,
                    y: 0.1,
                    w: 0.4,
                    h: 0.4,
                    z: 1,
                    from: Some(wire::FloatFrom {
                        beside: vec!["p1".into(), "p2".into()],
                        dir: wire::SplitDir::Row,
                        first: false,
                        ratio: 0.5,
                    }),
                }],
                "default-",
            );
        assert_eq!(
            expected_floats[0].from.as_ref().unwrap().beside,
            vec!["default-p1", "default-p2"]
        );
        assert_eq!(live.tabs[0].layout, expected_default_layout);
        assert_eq!(live.tabs[0].focused, expected_default_focus);
        // Dormant Everything stays untouched on disk for Flag-OFF reversibility.
        let legacy = s.connect_for("w1", 30, false);
        assert_eq!(legacy.tabs[0].id, "everything");
        assert_eq!(legacy.tabs[0].layout, split);
    }

    #[test]
    fn seeding_existing_projects_with_zero_strays_creates_no_default() {
        let mut s = Store::default();
        s.apply_(&ProjectOp::Create {
            project: Project { id: "p1".into(), name: "Alpha".into(), folders: vec!["/a".into()], chats: vec!["c1".into()], ..Default::default() },
        });
        let chats = vec![
            seed_chat("c1", "/a", &["/a"], false),
            seed_chat("c-arch", "/other", &["/other"], true),
        ];
        assert!(s.seed_default_project(&chats, &[]));
        assert!(s.default_seeded);
        assert_eq!(s.projects.len(), 1);
        assert_eq!(s.projects[0].id, "p1");
    }

    #[test]
    fn seeding_protects_private_folders_worktrees_and_ancestor_folders() {
        let mut s = Store::default();
        s.apply_(&ProjectOp::Create {
            project: Project {
                id: "priv".into(),
                name: "Secret".into(),
                folders: vec!["/home/u/work/secret".into()],
                chats: vec![],
                private: true,
                ..Default::default()
            },
        });
        let chats = vec![
            // Direct private folder chat -> private project's review, NEVER Default.
            seed_chat("c-priv-direct", "/home/u/work/secret", &["/home/u/work/secret"], false),
            // Subdirectory of private folder -> private project's review.
            seed_chat("c-priv-sub", "/home/u/work/secret/sub", &["/home/u/work/secret/sub"], false),
            // Worktree of private folder (via places AND -worktrees/) -> private project's review.
            seed_chat("c-priv-wt", "/tmp/wt-secret", &["/tmp/wt-secret", "/home/u/work/secret"], false),
            seed_chat("c-priv-wt2", "/home/u/work/secret-worktrees/fix", &["/home/u/work/secret-worktrees/fix"], false),
            // Ancestor folder of private project -> chat ID in Default.chats, ancestor NOT in Default.folders!
            seed_chat("c-ancestor", "/home/u/work", &["/home/u/work"], false),
            // Safe public stray -> both chat and folder in Default.
            seed_chat("c-pub", "/home/u/public-app", &["/home/u/public-app"], false),
        ];
        assert!(s.seed_default_project(&chats, &["/home/u/work".into()]));

        let priv_p = s.projects.iter().find(|p| p.id == "priv").unwrap();
        for id in ["c-priv-direct", "c-priv-sub", "c-priv-wt", "c-priv-wt2"] {
            assert!(priv_p.has(id), "{id} must be attached to private project");
            assert!(priv_p.review.iter().any(|r| r == id), "{id} must be in private project's review list");
        }

        let def_p = s.projects.iter().find(|p| p.id == DEFAULT_PROJECT_ID).unwrap();
        assert!(!def_p.private);
        assert_eq!(def_p.chats, vec!["c-ancestor", "c-pub"]);
        assert_eq!(def_p.folders, vec!["/home/u/public-app"]);
        assert!(!def_p.holds("/home/u/work/secret"), "Default must never hold a private sub-repo");
    }

    #[test]
    fn delete_default_records_deleted_prevents_resurrection_and_selects_real_tab() {
        let mut s = Store::default();
        s.apply_(&ProjectOp::Create { project: Project { id: DEFAULT_PROJECT_ID.into(), name: "Default".into(), ..Default::default() } });
        s.apply_(&ProjectOp::Create { project: Project { id: "p2".into(), name: "Second".into(), ..Default::default() } });
        s.windows.insert(
            "w1".into(),
            WindowEntry {
                tabs: vec![
                    tab("everything", None, "e", None),
                    tab("t-def", Some(DEFAULT_PROJECT_ID), "p1", None),
                    tab("t-p2", Some("p2"), "p2", None),
                ],
                active: "t-def".into(),
                used: 1,
                seen: 1,
                safe_share: false,
            },
        );
        assert!(s.apply_for(&ProjectOp::Delete { id: DEFAULT_PROJECT_ID.into(), stop_services: false }, &|_| vec![], true));
        assert!(s.deleted.contains(&DEFAULT_PROJECT_ID.to_owned()));
        // Must select first real Project tab ("t-p2"), NOT index 0 ("everything")!
        assert_eq!(s.windows["w1"].active, "t-p2");
        // Never resurrected by future seeding.
        assert!(!s.seed_default_project(&[seed_chat("x", "/x", &["/x"], false)], &[]));
        assert!(!s.projects.iter().any(|p| p.id == DEFAULT_PROJECT_ID));

        // Deleting the last remaining real Project leaves active empty under project-first.
        assert!(s.apply_for(&ProjectOp::Delete { id: "p2".into(), stop_services: false }, &|_| vec![], true));
        assert_eq!(s.windows["w1"].active, "");
    }

    #[test]
    fn future_discovered_sessions_respect_priority_default_renamed_and_private() {
        let mut s = Store::default();
        s.apply_(&ProjectOp::Create { project: Project { id: "priv".into(), name: "Priv".into(), folders: vec!["/work/priv".into()], private: true, ..Default::default() } });
        s.apply_(&ProjectOp::Create { project: Project { id: "pub".into(), name: "Pub".into(), folders: vec!["/work/pub".into()], private: false, ..Default::default() } });
        s.apply_(&ProjectOp::Create { project: Project { id: DEFAULT_PROJECT_ID.into(), name: "Default".into(), private: false, ..Default::default() } });

        // (a) Holding private project (worktree) -> private review list.
        assert!(s.attach_discovered_session("s-priv", "/tmp/wt", &["/tmp/wt".into(), "/work/priv".into()]));
        assert!(s.projects[0].review.contains(&"s-priv".to_owned()));
        assert!(!s.projects[2].has("s-priv"));

        // (a) Holding public project -> public project's review list.
        assert!(s.attach_discovered_session("s-pub", "/work/pub/sub", &["/work/pub/sub".into()]));
        assert!(s.projects[1].review.contains(&"s-pub".to_owned()));

        // (b) Unheld folder that is ancestor of private -> Default.chats ONLY, not Default.folders.
        assert!(s.attach_discovered_session("s-anc", "/work", &["/work".into()]));
        assert!(s.projects[2].has("s-anc"));
        assert!(!s.projects[2].folders.contains(&"/work".to_owned()));

        // (b) Unheld safe folder -> Default.chats and Default.folders.
        assert!(s.attach_discovered_session("s-stray", "/other/app", &["/other/app".into()]));
        assert!(s.projects[2].has("s-stray"));
        assert!(s.projects[2].folders.contains(&"/other/app".to_owned()));

        // Once Default is marked private, it stops absorbing new stray sessions.
        assert!(s.apply_(&ProjectOp::SetPrivate { id: DEFAULT_PROJECT_ID.into(), private: true }));
        assert!(!s.attach_discovered_session("s-after-priv", "/other/two", &["/other/two".into()]));
        assert!(s.apply_(&ProjectOp::SetPrivate { id: DEFAULT_PROJECT_ID.into(), private: false }));

        // Once Default is renamed, `default_renamed = true` and it stops absorbing new stray sessions.
        assert!(s.apply_(&ProjectOp::Rename { id: DEFAULT_PROJECT_ID.into(), name: "My Scratch".into() }));
        assert!(s.default_renamed);
        assert!(!s.attach_discovered_session("s-after-rename", "/other/three", &["/other/three".into()]));
    }

    #[test]
    fn toggle_on_then_off_keeps_unique_pane_ids_and_preserves_everything_on_stale_save() {
        let mut s = Store::default();
        let split_layout = Layout::Split {
            dir: wire::SplitDir::Row,
            ratio: 0.5,
            a: Box::new(Layout::Pane { id: "p-left".into(), session: Some("c1".into()), widget: None, locked: false }),
            b: Box::new(Layout::Pane { id: "p-right".into(), session: Some("c2".into()), widget: None, locked: false }),
        };
        s.save_layout_for(
            "w1",
            vec![WorkspaceTab {
                id: "everything".into(),
                project: None,
                layout: split_layout.clone(),
                focused: "p-left".into(),
                floats: vec![],
            }],
            "everything".into(),
            100,
            false,
        );

        // Turn prototype ON and seed Default from split Everything layout.
        assert!(s.seed_default_project(&[seed_chat("c1", "/app", &["/app"], false)], &[]));
        let on_ws = s.connect_for("w1", 200, true);
        assert_eq!(on_ws.tabs.len(), 1);
        assert_eq!(on_ws.tabs[0].id, DEFAULT_TAB_ID);
        assert_eq!(on_ws.tabs[0].focused, "default-p-left");

        // Turn prototype OFF: both Everything and Default are live and MUST share zero pane IDs.
        let off_ws = s.connect_for("w1", 300, false);
        assert_eq!(off_ws.tabs.len(), 2);
        let mut all_ids = Vec::new();
        fn collect_ids(node: &Layout, out: &mut Vec<String>) {
            match node {
                Layout::Pane { id, .. } => out.push(id.clone()),
                Layout::Split { a, b, .. } => {
                    collect_ids(a, out);
                    collect_ids(b, out);
                }
            }
        }
        for t in &off_ws.tabs {
            collect_ids(&t.layout, &mut all_ids);
        }
        let unique: std::collections::HashSet<&String> = all_ids.iter().collect();
        assert_eq!(all_ids.len(), 4);
        assert_eq!(unique.len(), 4, "Default copy and Everything must never share pane IDs: {all_ids:?}");

        // Stale page still holding project-only tabs saves right after toggle-OFF: Everything MUST survive!
        s.save_layout_for("w1", on_ws.tabs.clone(), DEFAULT_TAB_ID.into(), 400, false);
        let after_stale = s.connect_for("w1", 500, false);
        let ev = after_stale.tabs.iter().find(|t| t.project.is_none()).expect("Everything tab must survive stale save");
        assert_eq!(ev.layout, split_layout);
    }

    #[test]
    fn reversible_save_layout_preserves_everything_across_windows_and_drops_stale_none_tabs() {
        let mut s = Store::default();
        s.apply_(&ProjectOp::Create { project: Project { id: "p1".into(), name: "P1".into(), ..Default::default() } });
        let ev_a = tab("everything", None, "ea", Some("sa"));
        let ev_b = tab("everything", None, "eb", Some("sb"));
        s.save_layout("A", vec![ev_a.clone(), tab("tp1", Some("p1"), "p1a", Some("s1"))], "everything".into(), 10);
        s.save_layout("B", vec![ev_b.clone(), tab("tp1", Some("p1"), "p1b", Some("s2"))], "tp1".into(), 20);

        // Under project-first ON, connect omits Everything; edits + stale incoming project: None tab are handled safely.
        assert_eq!(s.connect_for("A", 30, true).tabs.len(), 1);
        let stale_everything = tab("everything", None, "stale", Some("wrong"));
        let edited_p1a = tab("tp1", Some("p1"), "p1a-edited", Some("s1-new"));
        s.save_layout_for("A", vec![stale_everything, edited_p1a.clone()], "everything".into(), 40, true);
        let edited_p1b = tab("tp1", Some("p1"), "p1b-edited", Some("s2-new"));
        s.save_layout_for("B", vec![edited_p1b.clone()], "tp1".into(), 50, true);

        // Flag OFF restores each window's EXACT pre-flag Everything layout verbatim alongside edited project tabs.
        let off_a = s.connect_for("A", 60, false);
        assert_eq!(off_a.tabs, vec![ev_a, edited_p1a]);
        let off_b = s.connect_for("B", 70, false);
        assert_eq!(off_b.tabs, vec![ev_b, edited_p1b]);
    }

    #[test]
    fn workspace_file_seed_backs_up_once_with_same_permissions() {
        let dir = std::env::temp_dir().join(format!("ws-seed-backup-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ws_path = dir.join("workspace.json");
        let original = r#"{"projects":[],"windows":{}}"#;
        std::fs::write(&ws_path, original).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&ws_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let mut wf = WorkspaceFile::load(ws_path.clone());
        assert!(wf.seed_default_project(&[], &[]));
        let backup = dir.join("workspace.before-project-first.json");
        assert!(backup.exists(), "backup must be created beside workspace.json");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let orig_mode = std::fs::metadata(&ws_path).unwrap().permissions().mode() & 0o777;
            let bak_mode = std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777;
            assert_eq!(bak_mode, 0o600);
            let _ = orig_mode;
        }
        // Second call is idempotent and does not overwrite backup.
        assert!(!wf.seed_default_project(&[], &[]));
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
