//! Workspaces: projects, the tab row and each tab's split layout, as pure operations on the wire's
//! `Workspace` (no signals here, so they are tested natively).

use wire::{PaneWidget, Layout, Project, SessionEntry, SessionState, SplitDir, Workspace, WorkspaceTab};

/// The least a pane may be (the message box and gates need it).
pub const MIN_W: f64 = 380.0;
pub const MIN_H: f64 = 240.0;
pub const EVERYTHING: &str = "everything";

/// A fresh id: a counter mixed with the time, unique enough for one page.
pub fn new_id(prefix: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(1);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let t = now_ms();
    format!("{prefix}-{t:x}{n:x}")
}

#[cfg(target_arch = "wasm32")]
fn now_ms() -> u64 {
    js_sys::Date::now() as u64
}

#[cfg(not(target_arch = "wasm32"))]
fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// The changes from the projects the host last sent (`known`) to the page's (`now`), as operations
/// the host applies once: new projects, renames, folders added and removed, chats put on a list or
/// taken off, a review answered. A project missing from `now` is not deleted (projects are never
/// deleted from a page).
pub fn project_ops(known: &[wire::Project], now: &[wire::Project]) -> Vec<wire::ProjectOp> {
    use wire::ProjectOp;
    let mut ops = Vec::new();
    for p in now {
        match known.iter().find(|k| k.id == p.id) {
            None => ops.push(ProjectOp::Create { project: p.clone() }),
            Some(k) => {
                if k.name != p.name {
                    ops.push(ProjectOp::Rename { id: p.id.clone(), name: p.name.clone() });
                }
                for f in p.folders.iter().filter(|f| !k.folders.contains(f)) {
                    ops.push(ProjectOp::AddFolder { id: p.id.clone(), path: f.clone() });
                }
                for f in k.folders.iter().filter(|f| !p.folders.contains(f)) {
                    ops.push(ProjectOp::RemoveFolder { id: p.id.clone(), path: f.clone() });
                }
                for c in p.chats.iter().filter(|c| !k.has(c)) {
                    ops.push(ProjectOp::AddChat { id: p.id.clone(), session_id: c.clone(), folder: String::new() });
                }
                for c in k.chats.iter().filter(|c| !p.has(c)) {
                    ops.push(ProjectOp::RemoveChat { id: p.id.clone(), session_id: c.clone() });
                }
                if !k.review.is_empty() && p.review.is_empty() {
                    ops.push(ProjectOp::KeepReview { id: p.id.clone() });
                }
                if k.private != p.private {
                    ops.push(ProjectOp::SetPrivate { id: p.id.clone(), private: p.private });
                }
            }
        }
    }
    ops
}

/// Whether the conversations found on the machine in a folder show in a view without being brought
/// in: never in a project (P1: only its list shows), and in Everything only in a folder added to its
/// list before.
pub fn found_shown(project: Option<&Project>, settings: &[wire::FolderSettings], folder: &str) -> bool {
    match project {
        Some(_) => false,
        None => settings.iter().find(|f| f.path == folder).is_none_or(|f| f.listed_since.is_none()),
    }
}

/// The host's projects (`incoming`) merged into the page's: the host's, with this page's own changes
/// the host has not confirmed yet laid back on top. Those are what the page changed since the host's
/// previous list (`before`), as the operations it sent. The host applies a save's operations one at a
/// time and sends the projects after each: "Add to this project" from Open… is a folder and
/// then a chat, and taking the first answer as it stood dropped the chat from the list until the
/// second came, the folder showing clean in between. A change another page made wins where this page
/// changed nothing.
pub fn merge_projects(before: &[wire::Project], incoming: &[wire::Project], now: &[wire::Project]) -> Vec<wire::Project> {
    use wire::ProjectOp;
    let mut out = incoming.to_vec();
    for op in project_ops(before, now) {
        let id = match &op {
            ProjectOp::Create { project } => {
                if !out.iter().any(|x| x.id == project.id) {
                    out.push(project.clone());
                }
                continue;
            }
            ProjectOp::Rename { id, .. } | ProjectOp::AddFolder { id, .. } | ProjectOp::RemoveFolder { id, .. }
            | ProjectOp::AddChat { id, .. } | ProjectOp::RemoveChat { id, .. } | ProjectOp::KeepReview { id } | ProjectOp::Delete { id, .. } | ProjectOp::SetPorts { id, .. } | ProjectOp::SetPrivate { id, .. } => id.clone(),
        };
        let Some(p) = out.iter_mut().find(|x| x.id == id) else { continue };
        match op {
            ProjectOp::Rename { name, .. } => p.name = name,
            ProjectOp::AddFolder { path, .. } => {
                p.add_folder(&path);
            }
            // The chats it took off go as their own operations.
            ProjectOp::RemoveFolder { path, .. } => {
                p.remove_folder(&path, &|_| vec![]);
            }
            ProjectOp::AddChat { session_id, .. } => {
                p.add_chat(&session_id, &[]);
            }
            ProjectOp::RemoveChat { session_id, .. } => {
                p.remove_chat(&session_id);
            }
            ProjectOp::KeepReview { .. } => {
                p.keep_review();
            }
            ProjectOp::SetPorts { ports, .. } => p.ports = ports,
            ProjectOp::SetPrivate { private, .. } => p.private = private,
            ProjectOp::Create { .. } | ProjectOp::Delete { .. } => {}
        }
    }
    out
}

/// Explicit scope selector for cross-project panels (Services and Recent).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PanelScope {
    #[default]
    CurrentProject,
    AllProjects,
}

impl PanelScope {
    pub fn label(self) -> &'static str {
        match self {
            PanelScope::CurrentProject => "Current project",
            PanelScope::AllProjects => "All projects",
        }
    }

    pub fn is_all(self) -> bool {
        matches!(self, PanelScope::AllProjects)
    }
}

/// A workspace with its Everything tab, whatever the host sent (missing or old).
pub fn normalised(w: Workspace) -> Workspace {
    normalised_for(w, false)
}

/// Normalize a workspace for either legacy mode (`project_first == false`, ensuring an Everything
/// tab exists at index 0) or project-first mode (`project_first == true`, omitting `project: None`
/// tabs and allowing zero tabs when no projects are open).
pub fn normalised_for(mut w: Workspace, project_first: bool) -> Workspace {
    let ids: Vec<String> = w.projects.iter().map(|p| p.id.clone()).collect();
    if project_first {
        w.tabs.retain(|t| t.project.as_ref().is_some_and(|p| ids.contains(p)));
        if !w.tabs.iter().any(|t| t.id == w.active) {
            w.active = w.tabs.first().map(|t| t.id.clone()).unwrap_or_default();
        }
    } else {
        if !w.tabs.iter().any(|t| t.project.is_none()) {
            let pane = new_id("pane");
            w.tabs.insert(
                0,
                WorkspaceTab {
                    id: EVERYTHING.into(),
                    project: None,
                    layout: Layout::Pane { id: pane.clone(), session: None, widget: None, locked: false },
                    focused: pane,
                    floats: vec![],
                },
            );
        }
        // Everything is always first.
        if let Some(i) = w.tabs.iter().position(|t| t.project.is_none()) {
            let t = w.tabs.remove(i);
            w.tabs.insert(0, t);
        }
        // Tabs of projects that no longer exist go.
        w.tabs.retain(|t| t.project.as_ref().is_none_or(|p| ids.contains(p)));
        if !w.tabs.iter().any(|t| t.id == w.active) {
            w.active = w.tabs[0].id.clone();
        }
    }
    for t in w.tabs.iter_mut() {
        if find(&*t, &t.focused).is_none() {
            t.focused = panes(&*t).first().map(|p| p.0.clone()).unwrap_or_default();
        }
    }
    w
}

/// Cross-project chat jump for `Ctrl+K` under `project-first-workspaces`:
/// If `session_id` belongs to a different visible project than `current_tab_id`, switches to (or
/// opens) that project's tab without modifying the previous tab, then focuses an existing pane
/// showing `session_id`, fills an unlocked empty pane, or splits beside the target tab's focused
/// pane so existing splits on both the previous and target tabs are preserved.
/// Returns `true` when handled as a cross-project jump.
pub fn open_chat_in_owning_project(
    w: &mut Workspace,
    session_id: &str,
    current_tab_id: Option<&str>,
    dir: Option<SplitDir>,
    project_absent: fn(Option<&str>) -> bool,
) -> bool {
    let current_project = current_tab_id
        .and_then(|tid| w.tabs.iter().find(|t| t.id == tid))
        .and_then(|t| t.project.as_deref());
    if let Some(cp) = current_project {
        if w.projects.iter().any(|p| p.id == cp && p.has(session_id)) {
            return false;
        }
    }
    let Some(target_pid) = w
        .projects
        .iter()
        .find(|p| !project_absent(Some(p.id.as_str())) && p.has(session_id))
        .map(|p| p.id.clone())
    else {
        return false;
    };

    if let Some(ti) = w.tabs.iter().position(|t| t.project.as_deref() == Some(target_pid.as_str())) {
        let tab_id = w.tabs[ti].id.clone();
        w.active = tab_id;
        let tab = &mut w.tabs[ti];
        if dir.is_none() {
            if let Some(existing) = pane_of(tab, session_id) {
                tab.focused = existing.clone();
                to_front(tab, &existing);
                return true;
            }
            let empty_unlocked = panes(tab)
                .into_iter()
                .find(|(p, s)| s.is_none() && widget_of(tab, p).flatten().is_none() && !locked(tab, p))
                .map(|(p, _)| p);
            if let Some(ep) = empty_unlocked {
                set_session(tab, &ep, Some(session_id.to_owned()));
                tab.focused = ep;
                return true;
            }
        }
        let anchor = if find(tab, &tab.focused).is_some() {
            tab.focused.clone()
        } else {
            panes(&tab.layout).first().map(|(p, _)| p.clone()).unwrap_or_default()
        };
        if !anchor.is_empty() {
            let split_dir = dir.unwrap_or(SplitDir::Row);
            if let Some(new_pane) = split(tab, &anchor, split_dir, Some(session_id.to_owned()), false) {
                tab.focused = new_pane;
            }
        }
        return true;
    }

    let pane = new_id("pane");
    let tab_id = new_id("tab");
    w.tabs.push(WorkspaceTab {
        id: tab_id.clone(),
        project: Some(target_pid),
        layout: Layout::Pane {
            id: pane.clone(),
            session: Some(session_id.to_owned()),
            widget: None,
            locked: false,
        },
        focused: pane,
        floats: vec![],
    });
    w.active = tab_id;
    true
}

/// Place a freshly rolled session into `tab`:
/// 1. If `old_sid` is open in one or more panes (even locked, including floats), swap those panes
///    in place to `new_sid`, preserving their lock state, and focus the swapped pane.
/// 2. Otherwise, if `new_sid` is already open in a pane, focus it.
/// 3. Otherwise, if the focused pane is unlocked (or empty), place `new_sid` in it.
/// 4. Otherwise (focused pane is locked on a different chat/widget), split beside it so the new
///    rolled session always opens cleanly without disturbing the locked pane.
pub fn open_rolled_session(tab: &mut WorkspaceTab, old_sid: Option<&str>, new_sid: &str) {
    if let Some(old) = old_sid {
        let matching: Vec<String> = panes(tab)
            .into_iter()
            .filter_map(|(pid, sess)| (sess.as_deref() == Some(old)).then_some(pid))
            .collect();
        if !matching.is_empty() {
            for pid in &matching {
                set_session(tab, pid, Some(new_sid.to_owned()));
            }
            let focus_pane = if matching.iter().any(|p| p == &tab.focused) {
                tab.focused.clone()
            } else {
                matching[0].clone()
            };
            tab.focused = focus_pane.clone();
            to_front(tab, &focus_pane);
            return;
        }
    }
    if let Some(existing) = pane_of(tab, new_sid) {
        tab.focused = existing.clone();
        to_front(tab, &existing);
        return;
    }
    let f = tab.focused.clone();
    let f_empty = find(tab, &f).flatten().is_none() && widget_of(tab, &f).flatten().is_none();
    if !locked(tab, &f) || f_empty {
        set_session(tab, &f, Some(new_sid.to_owned()));
    } else if let Some(n) = split(tab, &f, SplitDir::Row, Some(new_sid.to_owned()), false) {
        tab.focused = n;
    }
}

// ---------------------------------------------------------------------------------------------
// The trees a pane can be in: a tab's layout, then its floating panes in the order they were
// floated. Every lookup and change below walks them all through `Trees`, so each rule is written once
// and holds for a floating pane as for any other. A bare `Layout` is a tab with no floats.
// ---------------------------------------------------------------------------------------------

/// The trees holding a tab's panes, the layout first.
pub trait Trees {
    fn trees(&self) -> Vec<&Layout>;
}

/// The trees, to change them.
pub trait TreesMut: Trees {
    fn trees_mut(&mut self) -> Vec<&mut Layout>;
    /// A pane in tree `i` was split: a float grows to make room.
    fn grown(&mut self, _i: usize, _dir: SplitDir) {}
    /// `pane` is closing: when it is a float's only pane the float goes (true).
    fn close_alone(&mut self, _pane: &str) -> bool {
        false
    }
}

impl Trees for Layout {
    fn trees(&self) -> Vec<&Layout> {
        vec![self]
    }
}

impl TreesMut for Layout {
    fn trees_mut(&mut self) -> Vec<&mut Layout> {
        vec![self]
    }
}

impl Trees for WorkspaceTab {
    fn trees(&self) -> Vec<&Layout> {
        std::iter::once(&self.layout).chain(self.floats.iter().map(|f| &f.layout)).collect()
    }
}

impl TreesMut for WorkspaceTab {
    fn trees_mut(&mut self) -> Vec<&mut Layout> {
        std::iter::once(&mut self.layout).chain(self.floats.iter_mut().map(|f| &mut f.layout)).collect()
    }
    fn grown(&mut self, i: usize, dir: SplitDir) {
        if let Some(f) = i.checked_sub(1).and_then(|j| self.floats.get_mut(j)) {
            grow(f, dir);
        }
    }
    fn close_alone(&mut self, pane: &str) -> bool {
        match self.floats.iter().position(|f| matches!(&f.layout, Layout::Pane { id, .. } if id == pane)) {
            Some(i) => {
                self.floats.remove(i);
                true
            }
            None => false,
        }
    }
}

impl<T: Trees + ?Sized> Trees for &T {
    fn trees(&self) -> Vec<&Layout> {
        (**self).trees()
    }
}

impl<T: Trees + ?Sized> Trees for &mut T {
    fn trees(&self) -> Vec<&Layout> {
        (**self).trees()
    }
}

impl<T: TreesMut + ?Sized> TreesMut for &mut T {
    fn trees_mut(&mut self) -> Vec<&mut Layout> {
        (**self).trees_mut()
    }
    fn grown(&mut self, i: usize, dir: SplitDir) {
        (**self).grown(i, dir)
    }
    fn close_alone(&mut self, pane: &str) -> bool {
        (**self).close_alone(pane)
    }
}

/// Every pane, in reading order (the layout's, then each float's): (pane id, its chat).
pub fn panes(t: &impl Trees) -> Vec<(String, Option<String>)> {
    t.trees().into_iter().flat_map(panes_in).collect()
}

fn panes_in(l: &Layout) -> Vec<(String, Option<String>)> {
    match l {
        Layout::Pane { id, session, .. } => vec![(id.clone(), session.clone())],
        Layout::Split { a, b, .. } => {
            let mut v = panes_in(a);
            v.extend(panes_in(b));
            v
        }
    }
}

/// The tree holding a pane.
fn tree_with<'a>(t: &'a impl Trees, pane: &str) -> Option<&'a Layout> {
    t.trees().into_iter().find(|l| panes_in(l).iter().any(|(id, _)| id == pane))
}

/// The chat in a pane, if the pane exists.
pub fn find(t: &impl Trees, pane: &str) -> Option<Option<String>> {
    panes(t).into_iter().find(|(id, _)| id == pane).map(|(_, s)| s)
}

/// The pane showing a chat.
pub fn pane_of(t: &impl Trees, session: &str) -> Option<String> {
    panes(t).into_iter().find(|(_, s)| s.as_deref() == Some(session)).map(|(id, _)| id)
}

/// The pane a fork opens beside (the design rule: a fork opens in a new pane
/// and the original's stays where it was): the pane showing the original chat (the focused one when it
/// does), else the focused pane (a fork from the list of a chat no pane shows). That pane is split, never
/// replaced, so its lock never matters.
pub fn fork_beside(l: &impl Trees, focused: &str, original: &str) -> String {
    let shows = |p: &str| find(l, p).flatten().as_deref() == Some(original) && matches!(widget_of(l, p), Some(None));
    if shows(focused) {
        return focused.to_owned();
    }
    panes(l).into_iter().map(|(id, _)| id).find(|p| shows(p)).unwrap_or_else(|| focused.to_owned())
}

/// The browser pane beside a pane: a link opens beside the pane it was
/// clicked in, never beside another chat. Walking up the layout from `from`, at each row split that has
/// `from` on its left: the browser panes on its right whose height overlaps `from`'s (by the splits'
/// ratios), the one overlapping most, the leftmost (nearest) on a tie. The first row that has one wins;
/// a column split, or a row with `from` on its right, is passed through. `usable` passes a pane over (pane
/// lock, item 12). `None`: there is none; the caller makes one to `from`'s right. A pane in a float looks
/// only inside its float.
pub fn browser_beside(t: &impl Trees, from: &str, usable: &dyn Fn(&str, &PaneWidget) -> bool) -> Option<String> {
    match beside(tree_with(t, from)?, from, (0.0, 1.0), usable) {
        Beside::In(_, found) => found,
        Beside::Out => None,
    }
}

enum Beside {
    Out,
    /// `from` is inside: its height (top, bottom), and the pane found so far.
    In((f64, f64), Option<String>),
}

fn halves(dir: SplitDir, ratio: f32, (y0, y1): (f64, f64)) -> ((f64, f64), (f64, f64)) {
    match dir {
        SplitDir::Row => ((y0, y1), (y0, y1)),
        SplitDir::Column => {
            let m = y0 + (y1 - y0) * (ratio as f64).clamp(0.0, 1.0);
            ((y0, m), (m, y1))
        }
    }
}

/// Every pane with a widget, its height, in reading order (left before right).
fn heights(l: &Layout, span: (f64, f64), out: &mut Vec<(String, PaneWidget, (f64, f64))>) {
    match l {
        Layout::Pane { id, widget: Some(w), .. } => out.push((id.clone(), w.clone(), span)),
        Layout::Pane { .. } => {}
        Layout::Split { dir, ratio, a, b } => {
            let (sa, sb) = halves(*dir, *ratio, span);
            heights(a, sa, out);
            heights(b, sb, out);
        }
    }
}

fn beside(l: &Layout, from: &str, span: (f64, f64), usable: &dyn Fn(&str, &PaneWidget) -> bool) -> Beside {
    match l {
        Layout::Pane { id, .. } => if id == from { Beside::In(span, None) } else { Beside::Out },
        Layout::Split { dir, ratio, a, b } => {
            let (sa, sb) = halves(*dir, *ratio, span);
            match beside(a, from, sa, usable) {
                Beside::In(me, None) if *dir == SplitDir::Row => {
                    let mut right = vec![];
                    heights(b, sb, &mut right);
                    let mut best: Option<(String, f64)> = None;
                    for (id, w, (t, u)) in right {
                        let over = u.min(me.1) - t.max(me.0);
                        if w.kind.id() == "browser" && usable(&id, &w) && over > 1e-6 && best.as_ref().is_none_or(|(_, o)| over > *o + 1e-9) {
                            best = Some((id, over));
                        }
                    }
                    Beside::In(me, best.map(|(id, _)| id))
                }
                Beside::Out => beside(b, from, sb, usable),
                found => found,
            }
        }
    }
}

/// A pane's widget (`None`: a chat pane), if the pane exists.
pub fn widget_of(t: &impl Trees, pane: &str) -> Option<Option<PaneWidget>> {
    t.trees().into_iter().find_map(|l| widget_in(l, pane))
}

fn widget_in(l: &Layout, pane: &str) -> Option<Option<PaneWidget>> {
    match l {
        Layout::Pane { id, widget, .. } => (id == pane).then(|| widget.clone()),
        Layout::Split { a, b, .. } => widget_in(a, pane).or_else(|| widget_in(b, pane)),
    }
}

/// Whether a pane is locked: the list, Open… and links never replace what it shows.
pub fn locked(t: &impl Trees, pane: &str) -> bool {
    t.trees().into_iter().any(|l| locked_in(l, pane))
}

fn locked_in(l: &Layout, pane: &str) -> bool {
    match l {
        Layout::Pane { id, locked, .. } => id == pane && *locked,
        Layout::Split { a, b, .. } => locked_in(a, pane) || locked_in(b, pane),
    }
}

/// Every locked pane, in reading order.
pub fn locked_panes(t: &impl Trees) -> Vec<String> {
    fn go(l: &Layout, v: &mut Vec<String>) {
        match l {
            Layout::Pane { id, locked: true, .. } => v.push(id.clone()),
            Layout::Pane { .. } => {}
            Layout::Split { a, b, .. } => {
                go(a, v);
                go(b, v);
            }
        }
    }
    let mut v = vec![];
    for l in t.trees() {
        go(l, &mut v);
    }
    v
}

/// The one pane `pane` is, to change it in place.
fn pane_mut<'a>(l: &'a mut Layout, pane: &str) -> Option<&'a mut Layout> {
    match l {
        Layout::Pane { id, .. } if id == pane => Some(l),
        Layout::Pane { .. } => None,
        Layout::Split { a, b, .. } => match pane_mut(a, pane) {
            Some(p) => Some(p),
            None => pane_mut(b, pane),
        },
    }
}

fn each_pane(t: &mut impl TreesMut, pane: &str, f: impl Fn(&mut Option<String>, &mut Option<PaneWidget>, &mut bool)) {
    for l in t.trees_mut() {
        if let Some(Layout::Pane { session, widget, locked, .. }) = pane_mut(l, pane) {
            f(session, widget, locked);
        }
    }
}

/// Lock or unlock a pane.
pub fn set_locked(t: &mut impl TreesMut, pane: &str, on: bool) {
    each_pane(t, pane, |_, _, locked| *locked = on);
}

/// Give a pane a widget: a Git or Code widget replaces its chat; `None` makes it a chat
/// pane again (empty).
pub fn set_widget(t: &mut impl TreesMut, pane: &str, w: Option<PaneWidget>) {
    each_pane(t, pane, |session, widget, _| {
        if w.is_some() {
            *session = None;
        }
        *widget = w.clone();
    });
}

/// Every widget pane, in reading order: (pane id, its widget).
pub fn widgets(t: &impl Trees) -> Vec<(String, PaneWidget)> {
    fn go(l: &Layout, v: &mut Vec<(String, PaneWidget)>) {
        match l {
            Layout::Pane { id, widget: Some(w), .. } => v.push((id.clone(), w.clone())),
            Layout::Pane { .. } => {}
            Layout::Split { a, b, .. } => {
                go(a, v);
                go(b, v);
            }
        }
    }
    let mut v = vec![];
    for l in t.trees() {
        go(l, &mut v);
    }
    v
}

/// Put a chat in a pane. Other panes showing the same chat keep it: one live session, many panes.
pub fn set_session(t: &mut impl TreesMut, pane: &str, s: Option<String>) {
    each_pane(t, pane, |session, widget, _| {
        if s.is_some() {
            *widget = None;
        }
        *session = s.clone();
    });
}

/// Split a pane: the new pane goes right (`Row`) or below (`Column`) and holds `session`. Returns
/// the new pane's id. In a float, the float grows to make room.
pub fn split(t: &mut impl TreesMut, pane: &str, dir: SplitDir, session: Option<String>, new_first: bool) -> Option<String> {
    let new = new_id("pane");
    // The same chat may show in any number of panes: nothing else is emptied.
    let i = t.trees_mut().into_iter().position(|l| split_at(l, pane, dir, &new, session.clone(), new_first))?;
    t.grown(i, dir);
    Some(new)
}

fn split_at(l: &mut Layout, pane: &str, dir: SplitDir, new: &str, session: Option<String>, new_first: bool) -> bool {
    match l {
        Layout::Pane { id, .. } if id == pane => {
            let old = l.clone();
            let fresh = Layout::Pane { id: new.to_owned(), session, widget: None, locked: false };
            let (a, b) = if new_first { (fresh, old) } else { (old, fresh) };
            *l = Layout::Split { dir, ratio: 0.5, a: Box::new(a), b: Box::new(b) };
            true
        }
        Layout::Pane { .. } => false,
        Layout::Split { a, b, .. } => split_at(a, pane, dir, new, session.clone(), new_first) || split_at(b, pane, dir, new, session, new_first),
    }
}

/// Close a pane: its sibling takes the space. The layout's last pane only empties; a float's only pane
/// closes the float.
pub fn close(t: &mut impl TreesMut, pane: &str) {
    if t.close_alone(pane) {
        return;
    }
    for l in t.trees_mut() {
        if let Layout::Pane { id, session, widget, locked } = l {
            if id == pane {
                *session = None;
                *widget = None;
                *locked = false;
                return;
            }
            continue;
        }
        if close_in(l, pane) {
            return;
        }
    }
}

fn close_in(l: &mut Layout, pane: &str) -> bool {
    let Layout::Split { a, b, .. } = l else { return false };
    if matches!(&**a, Layout::Pane { id, .. } if id == pane) {
        *l = (**b).clone();
        return true;
    }
    if matches!(&**b, Layout::Pane { id, .. } if id == pane) {
        *l = (**a).clone();
        return true;
    }
    close_in(a, pane) || close_in(b, pane)
}

/// A pane's contents: its chat, its widget and its lock (a moved pane takes its lock with it), if the
/// pane exists.
type Contents = (Option<String>, Option<PaneWidget>, bool);

fn contents(t: &impl Trees, pane: &str) -> Option<Contents> {
    t.trees().into_iter().find_map(|l| match pane_in(l, pane) {
        Some(Layout::Pane { session, widget, locked, .. }) => Some((session.clone(), widget.clone(), *locked)),
        _ => None,
    })
}

fn pane_in<'a>(l: &'a Layout, pane: &str) -> Option<&'a Layout> {
    match l {
        Layout::Pane { id, .. } => (id == pane).then_some(l),
        Layout::Split { a, b, .. } => pane_in(a, pane).or_else(|| pane_in(b, pane)),
    }
}

fn set_contents(t: &mut impl TreesMut, pane: &str, c: Contents) {
    each_pane(t, pane, |session, widget, locked| {
        *session = c.0.clone();
        *widget = c.1.clone();
        *locked = c.2;
    });
}

/// Move a pane: beside `target` on a side (`dir`, and whether it goes first), or with no
/// side, swap the two panes' contents. Returns the pane it now is.
pub fn move_pane(t: &mut impl TreesMut, src: &str, target: &str, side: Option<(SplitDir, bool)>) -> Option<String> {
    if src == target {
        return None;
    }
    let from = contents(t, src)?;
    let to = contents(t, target)?;
    match side {
        None => {
            set_contents(t, src, to);
            set_contents(t, target, from);
            Some(target.to_owned())
        }
        Some((dir, first)) => {
            close(t, src);
            let n = split(t, target, dir, None, first)?;
            set_contents(t, &n, from);
            Some(n)
        }
    }
}

/// The pane before or after `pane` in reading order (wrapping): the layout's, then the floats'.
pub fn step(t: &impl Trees, pane: &str, forward: bool) -> String {
    let all = panes(t);
    let i = all.iter().position(|(id, _)| id == pane).unwrap_or(0);
    let n = all.len();
    let j = if forward { (i + 1) % n } else { (i + n - 1) % n };
    all[j].0.clone()
}

/// Set the ratio of the split whose first part contains `pane` ... (by path: the split id is its
/// first pane's id and its direction).
pub fn set_ratio(t: &mut impl TreesMut, first_pane: &str, dir: SplitDir, ratio: f32) {
    fn go(l: &mut Layout, first_pane: &str, dir: SplitDir, ratio: f32) {
        if let Layout::Split { dir: d, ratio: r, a, b } = l {
            if *d == dir && panes_in(a).first().is_some_and(|p| p.0 == first_pane) {
                *r = ratio.clamp(0.1, 0.9);
                return;
            }
            go(a, first_pane, dir, ratio);
            go(b, first_pane, dir, ratio);
        }
    }
    for l in t.trees_mut() {
        go(l, first_pane, dir, ratio);
    }
}

/// The ratios a divider may be dragged between: each part of the split keeps the least size its own
/// panes need (`min_size`, along the split) on a split `len` px long (each part is its share less the
/// divider's 2 px). `None` when the split is not found; a split too short for both parts (the area
/// then shows tabs over one pane) gets the old 0.1 to 0.9.
pub fn ratio_bounds(t: &impl Trees, first_pane: &str, dir: SplitDir, len: f64) -> Option<(f32, f32)> {
    fn go(l: &Layout, first_pane: &str, dir: SplitDir, len: f64) -> Option<(f32, f32)> {
        let Layout::Split { dir: d, a, b, .. } = l else { return None };
        if *d == dir && panes_in(a).first().is_some_and(|p| p.0 == first_pane) {
            let along = |l: &Layout| if dir == SplitDir::Row { min_size(l).0 } else { min_size(l).1 };
            let (lo, hi) = ((along(a) + 2.0) / len.max(1.0), 1.0 - (along(b) + 2.0) / len.max(1.0));
            return Some(if lo <= hi { (lo as f32, hi as f32) } else { (0.1, 0.9) });
        }
        go(a, first_pane, dir, len).or_else(|| go(b, first_pane, dir, len))
    }
    t.trees().into_iter().find_map(|l| go(l, first_pane, dir, len))
}

/// Whether `l` is the split whose first part begins with pane `first` and whose second part begins with pane
/// `second`, in direction `dir` (flag `pane-drag-standard`). Unlike the first pane alone, the two name one split
/// only: a split nested at the start of another's first part, in the same direction, begins with the same pane
/// (the owner's layout: the core | 3rd party split sits at the start of the outer split's first part, both
/// rows), but its second part begins inside the outer split's first part, the outer's outside it.
fn is_split(l: &Layout, first: &str, second: &str, dir: SplitDir) -> bool {
    matches!(l, Layout::Split { dir: d, a, b, .. } if *d == dir
        && panes_in(a).first().is_some_and(|p| p.0 == first) && panes_in(b).first().is_some_and(|p| p.0 == second))
}

/// Set the ratio of the split named by both its parts' first panes ([`is_split`]), kept inside 0.1..0.9 as
/// [`set_ratio`] keeps it (flag `pane-drag-standard`).
pub fn set_ratio_at(t: &mut impl TreesMut, first: &str, second: &str, dir: SplitDir, ratio: f32) {
    fn go(l: &mut Layout, first: &str, second: &str, dir: SplitDir, ratio: f32) -> bool {
        if is_split(l, first, second, dir) {
            if let Layout::Split { ratio: r, .. } = l {
                *r = ratio.clamp(0.1, 0.9);
            }
            return true;
        }
        match l {
            Layout::Split { a, b, .. } => go(a, first, second, dir, ratio) || go(b, first, second, dir, ratio),
            Layout::Pane { .. } => false,
        }
    }
    for l in t.trees_mut() {
        if go(l, first, second, dir, ratio) {
            return;
        }
    }
}

/// The ratios the divider of the split named by both its parts' first panes may be dragged between, on a split
/// `len` px long (flag `pane-drag-standard`): each part keeps the least size its own panes need, as
/// [`ratio_bounds`]; a split too short for both parts keeps its edge where it is (an edge with no room on either side
/// does not move), instead of [`ratio_bounds`]' 0.1 to 0.9, which let a pane be dragged far under its least size.
pub fn drag_bounds(t: &impl Trees, first: &str, second: &str, dir: SplitDir, len: f64) -> Option<(f32, f32)> {
    fn go<'a>(l: &'a Layout, first: &str, second: &str, dir: SplitDir) -> Option<&'a Layout> {
        if is_split(l, first, second, dir) {
            return Some(l);
        }
        match l {
            Layout::Split { a, b, .. } => go(a, first, second, dir).or_else(|| go(b, first, second, dir)),
            Layout::Pane { .. } => None,
        }
    }
    let Layout::Split { a, b, ratio, .. } = t.trees().into_iter().find_map(|l| go(l, first, second, dir))? else { return None };
    let along = |l: &Layout| if dir == SplitDir::Row { min_size(l).0 } else { min_size(l).1 };
    let (lo, hi) = ((along(a) + 2.0) / len.max(1.0), 1.0 - (along(b) + 2.0) / len.max(1.0));
    let now = ratio.clamp(0.1, 0.9);
    Some(if lo <= hi { ((lo as f32).max(0.1), (hi as f32).min(0.9)) } else { (now, now) })
}

/// The least size the layout needs: panes side by side add widths, stacked ones add heights.
pub fn min_size(l: &Layout) -> (f64, f64) {
    match l {
        Layout::Pane { .. } => (MIN_W, MIN_H),
        Layout::Split { dir, a, b, .. } => {
            let (aw, ah) = min_size(a);
            let (bw, bh) = min_size(b);
            match dir {
                SplitDir::Row => (aw + bw, ah.max(bh)),
                SplitDir::Column => (aw.max(bw), ah + bh),
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Floating panes
// ---------------------------------------------------------------------------------------------

/// How far a floated pane lands from where it was, down and to the right, so the layout shows behind it.
pub const NUDGE: f64 = 28.0;

/// A pane's place in a layout, as shares of the layout's area (x, y, w, h), by the splits' ratios.
pub fn rect_in(l: &Layout, pane: &str) -> Option<(f64, f64, f64, f64)> {
    fn go(l: &Layout, pane: &str, r: (f64, f64, f64, f64)) -> Option<(f64, f64, f64, f64)> {
        match l {
            Layout::Pane { id, .. } => (id == pane).then_some(r),
            Layout::Split { dir, ratio, a, b } => {
                let p = (*ratio as f64).clamp(0.0, 1.0);
                let (ra, rb) = match dir {
                    SplitDir::Row => ((r.0, r.1, r.2 * p, r.3), (r.0 + r.2 * p, r.1, r.2 * (1.0 - p), r.3)),
                    SplitDir::Column => ((r.0, r.1, r.2, r.3 * p), (r.0, r.1 + r.3 * p, r.2, r.3 * (1.0 - p))),
                };
                go(a, pane, ra).or_else(|| go(b, pane, rb))
            }
        }
    }
    go(l, pane, (0.0, 0.0, 1.0, 1.0))
}

/// The float holding a pane.
pub fn float_of(t: &WorkspaceTab, pane: &str) -> Option<usize> {
    t.floats.iter().position(|f| panes_in(&f.layout).iter().any(|(id, _)| id == pane))
}

/// What every pane shows, in reading order: (pane, its chat, its view). Two of these, before and after a
/// change, say which pane the change opened or pointed at ([`targeted`]).
pub type Shows = Vec<(String, Option<String>, Option<PaneWidget>)>;

pub fn shows(t: &WorkspaceTab) -> Shows {
    panes(t).into_iter().map(|(id, s)| { let w = widget_of(t, &id).flatten(); (id, s, w) }).collect()
}

/// The one pane a change opened or pointed at: new, or showing something else (another chat, another
/// page or file). `None` when no pane did, or more than one did (a whole workspace given again, a
/// restore: nothing is brought forward).
pub fn targeted(before: &Shows, after: &Shows) -> Option<String> {
    let mut hit = after.iter().filter(|(id, s, w)| !before.iter().any(|(b, bs, bw)| b == id && bs == s && bw == w));
    let one = hit.next()?;
    hit.next().is_none().then(|| one.0.clone())
}

/// A pane a person's action opened or pointed at is shown: when the area holds only
/// one pane at a time (`squeezed`, the tabs over one pane) it becomes the focused one, the one shown; in a
/// float behind another, its float comes to the front. `false`: it was shown already.
pub fn reveal(t: &mut WorkspaceTab, pane: &str, squeezed: bool) -> bool {
    if float_of(t, pane).is_some() {
        return to_front(t, pane);
    }
    if squeezed && t.focused != pane && find(&t.layout, pane).is_some() {
        t.focused = pane.to_owned();
        return true;
    }
    false
}

/// Whether the area holds only one of the layout's panes at a time (the tabs over one pane): the layout's least size
/// is more than the area (`area` (0, 0): not measured yet, never), as the pane area draws it.
pub fn squeezed(l: &Layout, area: (f64, f64)) -> bool {
    let (need_w, need_h) = min_size(l);
    panes_in(l).len() > 1 && area.0 > 0.0 && (need_w > area.0 + 0.5 || need_h > area.1 + 0.5)
}

/// A chat opened from the list, Open… or Alt ↑ ↓, while the layout's panes are tabs over one pane: the tab already
/// showing it, which then becomes the one shown, rather than the focused tab's chat replaced by it (3rd Party Manager
/// on test,: switching chats replaced a tab and one chat showed in two tabs, the other chat gone from them).
/// `None`: the flag off (`on`: `tabs-open-goes-to-its-tab`, the one seam), not squeezed, the focused pane shows it
/// already, or no pane of the layout does (it goes in the focused pane, as side by side: shown there even when another
/// pane shows it too).
pub fn tab_showing(on: bool, t: &WorkspaceTab, session: &str, squeezed: bool) -> Option<String> {
    if !on || !squeezed || find(&t.layout, &t.focused).flatten().as_deref() == Some(session) {
        return None;
    }
    panes_in(&t.layout).into_iter().find(|(id, s)| s.as_deref() == Some(session) && widget_of(&t.layout, id).is_some_and(|w| w.is_none())).map(|(id, _)| id)
}

/// The chat beside `pane`: the nearest chat pane before it in its own tree's order. A pane opened to the right of a
/// chat is split in just after it, so this is that chat, side by side or as a tab over one pane (3rd Party Manager on
/// test,: the Session viewer opened from a chat showed the tab's first chat). `None`: no chat pane comes before
/// it in its tree (a Code or Git pane left with a chat's id is not a chat pane).
pub fn chat_before(t: &impl Trees, pane: &str) -> Option<String> {
    let tree = t.trees().into_iter().find(|l| find(*l, pane).is_some())?;
    let order = panes_in(tree);
    let at = order.iter().position(|(id, _)| id == pane)?;
    order[..at].iter().rev().find_map(|(id, s)| s.clone().filter(|_| widget_of(tree, id).is_some_and(|w| w.is_none())))
}

/// Where a pane sits in the layout, for Put back: the part beside it, the side, the share.
fn from_of(l: &Layout, pane: &str) -> Option<wire::FloatFrom> {
    let Layout::Split { dir, ratio, a, b } = l else { return None };
    let is = |x: &Layout| matches!(x, Layout::Pane { id, .. } if id == pane);
    if is(a) {
        return Some(wire::FloatFrom { beside: panes_in(b).into_iter().map(|p| p.0).collect(), dir: *dir, first: true, ratio: *ratio });
    }
    if is(b) {
        return Some(wire::FloatFrom { beside: panes_in(a).into_iter().map(|p| p.0).collect(), dir: *dir, first: false, ratio: *ratio });
    }
    from_of(a, pane).or_else(|| from_of(b, pane))
}

fn front_z(t: &WorkspaceTab) -> u32 {
    t.floats.iter().map(|f| f.z).max().unwrap_or(0) + 1
}

/// Float a pane of the layout out: it lifts out where it was, the same size, nudged down and to
/// the right (`area`: the pane area in px, (0, 0) when not measured), in front, focused; the layout closes
/// the gap, and floating its only pane leaves an empty pane behind. Keeps its id, so its page is not
/// drawn again. `false`: not a pane of the layout.
pub fn float_out(t: &mut WorkspaceTab, pane: &str, area: (f64, f64)) -> bool {
    let Some((x, y, w, h)) = rect_in(&t.layout, pane) else { return false };
    let Some(node) = pane_in(&t.layout, pane).cloned() else { return false };
    let (nx, ny) = if area.0 > 1.0 && area.1 > 1.0 { (NUDGE / area.0, NUDGE / area.1) } else { (0.02, 0.03) };
    // Nudged, it keeps inside the area: at the right or bottom edge it gives up the nudge's width there.
    let (x, y) = ((x + nx).min(1.0 - nx), (y + ny).min(1.0 - ny));
    let (w, h) = (w.min(1.0 - x), h.min(1.0 - y));
    let from = from_of(&t.layout, pane);
    let f = wire::Float {
        id: new_id("float"),
        layout: node,
        x,
        y,
        w,
        h,
        z: front_z(t),
        from,
    };
    if matches!(&t.layout, Layout::Pane { .. }) {
        t.layout = Layout::Pane { id: new_id("pane"), session: None, widget: None, locked: false };
    } else {
        close_in(&mut t.layout, pane);
    }
    t.floats.push(f);
    t.focused = pane.to_owned();
    true
}

/// Put a float back by any of its panes: beside the part it was taken from, on the same side, at
/// the share it had; if that part has gone, beside one of its panes still there, else to the right of the
/// focused pane in the layout (its first pane if the focus is in a float). A layout holding only an empty
/// pane gives the float that pane's place. Its panes come back together, keeping their ids and locks.
pub fn put_back(t: &mut WorkspaceTab, pane: &str) -> bool {
    let Some(i) = float_of(t, pane) else { return false };
    let f = t.floats.remove(i);
    let empty = matches!(&t.layout, Layout::Pane { session: None, widget: None, .. });
    let placed = empty || f.from.as_ref().is_some_and(|from| insert_beside(&mut t.layout, from, f.layout.clone()));
    if empty {
        t.layout = f.layout;
    } else if !placed {
        let anchor = if pane_in(&t.layout, &t.focused).is_some() { t.focused.clone() } else { panes_in(&t.layout)[0].0.clone() };
        let from = wire::FloatFrom { beside: vec![anchor], dir: SplitDir::Row, first: false, ratio: 0.5 };
        insert_beside(&mut t.layout, &from, f.layout);
    }
    t.focused = pane.to_owned();
    true
}

/// Put `part` beside the part of `l` holding exactly `from.beside` (or, gone, beside the first of those
/// panes still there).
fn insert_beside(l: &mut Layout, from: &wire::FloatFrom, part: Layout) -> bool {
    fn exact<'a>(l: &'a mut Layout, ids: &[String]) -> Option<&'a mut Layout> {
        if panes_in(l).iter().map(|p| &p.0).eq(ids.iter()) {
            return Some(l);
        }
        match l {
            Layout::Pane { .. } => None,
            Layout::Split { a, b, .. } => match exact(a, ids) {
                Some(x) => Some(x),
                None => exact(b, ids),
            },
        }
    }
    let wrap = |at: &mut Layout, part: Layout| {
        let old = at.clone();
        let (a, b) = if from.first { (part, old) } else { (old, part) };
        *at = Layout::Split { dir: from.dir, ratio: from.ratio, a: Box::new(a), b: Box::new(b) };
    };
    if !from.beside.is_empty() {
        if let Some(at) = exact(l, &from.beside) {
            wrap(at, part);
            return true;
        }
    }
    let Some(id) = from.beside.iter().find(|id| pane_in(l, id).is_some()).cloned() else { return false };
    match pane_mut(l, &id) {
        Some(at) => {
            wrap(at, part);
            true
        }
        None => false,
    }
}

/// A float grows to hold a pane split in it, where the area allows: twice as wide (or tall), moved back
/// in if it would pass the edge.
fn grow(f: &mut wire::Float, dir: SplitDir) {
    match dir {
        SplitDir::Row => {
            f.w = (f.w * 2.0).min(1.0);
            f.x = f.x.min(1.0 - f.w).max(0.0);
        }
        SplitDir::Column => {
            f.h = (f.h * 2.0).min(1.0);
            f.y = f.y.min(1.0 - f.h).max(0.0);
        }
    }
}

/// The float holding `pane` comes to the front. `false`: it was in front already (or none holds it).
pub fn to_front(t: &mut WorkspaceTab, pane: &str) -> bool {
    let Some(i) = float_of(t, pane) else { return false };
    let top = t.floats.iter().map(|f| f.z).max().unwrap_or(0);
    if t.floats[i].z == top && t.floats.iter().filter(|f| f.z == top).count() == 1 {
        return false;
    }
    // Ranks kept small: 1..n, back to front, this one last.
    let mut order: Vec<usize> = (0..t.floats.len()).filter(|&j| j != i).collect();
    order.sort_by_key(|&j| t.floats[j].z);
    order.push(i);
    for (r, j) in order.into_iter().enumerate() {
        t.floats[j].z = r as u32 + 1;
    }
    true
}

/// Where a float is drawn on an area `aw` x `ah` px (x, y, w, h): its shares, never below its panes'
/// least size, inside the area: it slides first, then shrinks.
pub fn float_px(f: &wire::Float, aw: f64, ah: f64) -> (f64, f64, f64, f64) {
    let (mw, mh) = min_size(&f.layout);
    let w = (f.w * aw).max(mw).min(aw);
    let h = (f.h * ah).max(mh).min(ah);
    let x = (f.x * aw).min(aw - w).max(0.0);
    let y = (f.y * ah).min(ah - h).max(0.0);
    (x, y, w, h)
}

/// Which edges a drag moves: (left, top, right, bottom); all four for the header (a move).
pub type Edges = (bool, bool, bool, bool);
pub const MOVE: Edges = (true, true, true, true);

/// A float dragged by `(dx, dy)` px from `start` (x, y, w, h): moved by its header (`MOVE`), or resized by
/// the edges given; kept at least `min` and inside the area `(aw, ah)`.
pub fn drag_px(start: (f64, f64, f64, f64), e: Edges, dx: f64, dy: f64, area: (f64, f64), min: (f64, f64)) -> (f64, f64, f64, f64) {
    let (x, y, w, h) = start;
    let (aw, ah) = area;
    if e == MOVE {
        return ((x + dx).min(aw - w).max(0.0), (y + dy).min(ah - h).max(0.0), w, h);
    }
    let (mw, mh) = (min.0.min(aw), min.1.min(ah));
    let (mut l, mut t, mut r, mut b) = (x, y, x + w, y + h);
    if e.0 {
        l = (x + dx).max(0.0).min(r - mw);
    }
    if e.2 {
        r = (x + w + dx).min(aw).max(l + mw);
    }
    if e.1 {
        t = (y + dy).max(0.0).min(b - mh);
    }
    if e.3 {
        b = (y + h + dy).min(ah).max(t + mh);
    }
    (l, t, r - l, b - t)
}

/// A drawn place (px on an area `aw` x `ah`) kept as the float's shares.
pub fn set_float_px(t: &mut WorkspaceTab, float: &str, (x, y, w, h): (f64, f64, f64, f64), (aw, ah): (f64, f64)) {
    if aw <= 1.0 || ah <= 1.0 {
        return;
    }
    if let Some(f) = t.floats.iter_mut().find(|f| f.id == float) {
        f.x = x / aw;
        f.y = y / ah;
        f.w = w / aw;
        f.h = h / ah;
    }
}

/// The order panes are drawn in on the page: each pane keeps its place among the others while it lives
/// (moving an element on the page would load its web page again), new ones go after the pane before them
/// in reading order. For the layout alone this is its reading order.
pub fn draw_order(prev: &[String], now: &[String]) -> Vec<String> {
    let mut out: Vec<String> = prev.iter().filter(|p| now.contains(p)).cloned().collect();
    for (i, id) in now.iter().enumerate() {
        if out.contains(id) {
            continue;
        }
        let at = now[..i].iter().rev().find_map(|b| out.iter().position(|x| x == b)).map(|p| p + 1).unwrap_or(0);
        out.insert(at, id.clone());
    }
    out
}

/// The tabs drawn in a row `width` px wide, and those left for the » menu, as indexes.
/// Everything (first) always shows; a project tab takes at least 108 px; the open tab always shows
/// (in the last place when it would not fit). `width` 0 (not measured yet) shows them all.
pub fn tabs_that_fit(tabs: &[WorkspaceTab], active: &str, width: f64) -> (Vec<usize>, Vec<usize>) {
    tabs_that_fit_min(tabs, active, width, 108.0)
}

/// Same as [`tabs_that_fit`] with a caller-chosen minimum project tab width (e.g. trimmer two-strip
/// tabs without inline close buttons).
pub fn tabs_that_fit_min(tabs: &[WorkspaceTab], active: &str, width: f64, tab_w: f64) -> (Vec<usize>, Vec<usize>) {
    let all: Vec<usize> = (0..tabs.len()).collect();
    if width <= 0.0 {
        return (all, vec![]);
    }
    const EVERYTHING_W: f64 = 104.0;
    const PLUS_W: f64 = 34.0;
    const MORE_W: f64 = 52.0;
    let projects: Vec<usize> = all.iter().copied().filter(|&i| tabs[i].project.is_some()).collect();
    let firsts: Vec<usize> = all.iter().copied().filter(|&i| tabs[i].project.is_none()).collect();
    let reserved_first = if firsts.is_empty() { 0.0 } else { EVERYTHING_W };
    let room = width - reserved_first - PLUS_W;
    if (projects.len() as f64) * tab_w <= room {
        return (all, vec![]);
    }
    let n = (((room - MORE_W) / tab_w).floor().max(0.0)) as usize;
    let mut shown: Vec<usize> = projects.iter().copied().take(n).collect();
    if let Some(a) = projects.iter().copied().find(|&i| tabs[i].id == active) {
        if !shown.contains(&a) {
            if n == 0 {
                shown.push(a);
            } else {
                shown[n - 1] = a;
            }
        }
    }
    let hidden: Vec<usize> = projects.iter().copied().filter(|i| !shown.contains(i)).collect();
    let mut out = firsts;
    out.extend(shown);
    (out, hidden)
}

/// Whether a chat belongs to a tab (Everything holds all).
pub fn in_scope(project: Option<&Project>, folder: &str) -> bool {
    project.is_none_or(|p| p.folders.iter().any(|f| f == folder))
}

/// Whether a chat shows in a tab's view (P1): Everything holds every chat; a project, the chats on its
/// list (`Project::has`, the one membership function). Nothing else decides it.
pub fn chat_in_view(project: Option<&Project>, s: &SessionEntry) -> bool {
    project.is_none_or(|p| p.has(s.session_id.0.as_ref()))
}

/// A tab's summary: any working, any done, how many wait on you (the list's colours).
pub fn summary(project: Option<&Project>, sessions: &[SessionEntry]) -> (bool, bool, usize) {
    let mine = sessions.iter().filter(|s| s.archived_at.is_none() && chat_in_view(project, s));
    let (mut working, mut done, mut waiting) = (false, false, 0);
    for s in mine {
        let down = s.state == SessionState::Closed;
        let bg_working = !down && s.others_working();
        match s.state {
            SessionState::Working | SessionState::Starting => working = true,
            SessionState::Done => {
                if bg_working {
                    working = true;
                } else {
                    done = true;
                }
            }
            SessionState::WaitingOnYou => waiting += 1,
            SessionState::Idle if bg_working => working = true,
            _ => {}
        }
    }
    (working, done, waiting)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lp(id: &str, kind: Option<&str>) -> Layout {
        Layout::Pane { id: id.into(), session: None, widget: kind.map(|k| PaneWidget { kind: wire::WidgetKind::new(k), folder: String::new(), open: vec![], at: None }), locked: false }
    }
    fn sp(dir: SplitDir, a: Layout, b: Layout) -> Layout {
        Layout::Split { dir, ratio: 0.5, a: Box::new(a), b: Box::new(b) }
    }

    fn chat(id: &str, s: &str, locked: bool) -> Layout {
        Layout::Pane { id: id.into(), session: Some(s.into()), widget: None, locked }
    }

    /// A fork opens beside the original's pane, else beside the focused one; split, never replaced.
    #[test]
    fn a_fork_opens_in_a_new_pane_beside_the_original() {
        let mut l = sp(SplitDir::Row, chat("a", "s1", true), chat("b", "s2", false));
        // The original in the focused pane (locked): beside it.
        assert_eq!(fork_beside(&l, "a", "s1"), "a");
        // The original in another pane: beside that one, not the focused one.
        assert_eq!(fork_beside(&l, "b", "s1"), "a");
        // The original in no pane (forked from the list): beside the focused pane.
        assert_eq!(fork_beside(&l, "b", "s9"), "b");
        // The original in two panes: the focused one when it shows it, else the first.
        let two = sp(SplitDir::Row, chat("a", "s1", false), sp(SplitDir::Row, chat("b", "s2", false), chat("c", "s1", false)));
        assert_eq!(fork_beside(&two, "c", "s1"), "c");
        assert_eq!(fork_beside(&two, "b", "s1"), "a");
        // A Code pane left over with the chat's id is not the chat's pane.
        let mut code = lp("w", Some("code"));
        if let Layout::Pane { session, .. } = &mut code {
            *session = Some("s1".into());
        }
        assert_eq!(fork_beside(&sp(SplitDir::Row, code, chat("b", "s2", false)), "b", "s1"), "b");
        // Split to its right: the locked original keeps its chat and its lock; the fork is in the new pane.
        let p = fork_beside(&l, "b", "s1");
        let n = split(&mut l, &p, SplitDir::Row, Some("f1".into()), false).unwrap();
        assert_eq!(panes(&l).into_iter().map(|(_, s)| s.unwrap()).collect::<Vec<_>>(), ["s1", "f1", "s2"]);
        assert!(locked(&l, "a") && !locked(&l, &n));
        assert_eq!(find(&l, &n).flatten().as_deref(), Some("f1"));
    }

    /// The owner's layout, both ways a tree can hold it, and the cases around it.
    #[test]
    fn a_link_opens_in_the_browser_pane_beside_its_own_chat() {
        let any = |_: &str, _: &PaneWidget| true;
        // Two rows, each a chat and its browser pane.
        let rows = sp(SplitDir::Column, sp(SplitDir::Row, lp("c1", None), lp("b1", Some("browser"))), sp(SplitDir::Row, lp("c2", None), lp("b2", Some("browser"))));
        assert_eq!(browser_beside(&rows, "c1", &any).as_deref(), Some("b1"));
        assert_eq!(browser_beside(&rows, "c2", &any).as_deref(), Some("b2"));
        // Two columns: chats stacked on the left, browser panes stacked on the right.
        let cols = sp(SplitDir::Row, sp(SplitDir::Column, lp("c1", None), lp("c2", None)), sp(SplitDir::Column, lp("b1", Some("browser")), lp("b2", Some("browser"))));
        assert_eq!(browser_beside(&cols, "c1", &any).as_deref(), Some("b1"));
        assert_eq!(browser_beside(&cols, "c2", &any).as_deref(), Some("b2"));
        // The bottom-right pane not a browser: the bottom chat has none (the top one is never used).
        let empty = sp(SplitDir::Row, sp(SplitDir::Column, lp("c1", None), lp("c2", None)), sp(SplitDir::Column, lp("b1", Some("browser")), lp("e", None)));
        assert_eq!(browser_beside(&empty, "c2", &any), None);
        // A browser pane on the chat's left, or above it, is not beside it.
        assert_eq!(browser_beside(&sp(SplitDir::Row, lp("b", Some("browser")), lp("c", None)), "c", &any), None);
        assert_eq!(browser_beside(&sp(SplitDir::Column, lp("b", Some("browser")), lp("c", None)), "c", &any), None);
        // Code between the chat and the browser pane: still the chat's row, the nearest browser pane.
        let code = sp(SplitDir::Row, sp(SplitDir::Row, lp("c", None), lp("k", Some("code"))), sp(SplitDir::Row, lp("b1", Some("browser")), lp("b2", Some("browser"))));
        assert_eq!(browser_beside(&code, "c", &any).as_deref(), Some("b1"));
        assert_eq!(browser_beside(&code, "k", &any).as_deref(), Some("b1"));
        // One tall browser pane beside both chats: beside each.
        let tall = sp(SplitDir::Row, sp(SplitDir::Column, lp("c1", None), lp("c2", None)), lp("b", Some("browser")));
        assert_eq!(browser_beside(&tall, "c2", &any).as_deref(), Some("b"));
        // A pane passed over (pane lock): none.
        assert_eq!(browser_beside(&rows, "c2", &|id: &str, _: &PaneWidget| id != "b2"), None);
        assert_eq!(browser_beside(&rows, "nowhere", &any), None);
    }

    #[test]
    fn tabs_never_scroll_off_the_row() {
        let tab = |id: &str, p: Option<&str>| WorkspaceTab { id: id.into(), project: p.map(str::to_owned), layout: Layout::Pane { id: "x".into(), session: None, widget: None, locked: false }, focused: "x".into(), floats: vec![] };
        let tabs: Vec<WorkspaceTab> = std::iter::once(tab("everything", None)).chain((1..=8).map(|i| tab(&format!("t{i}"), Some("p")))).collect();
        // Wide: all of them.
        assert_eq!(tabs_that_fit(&tabs, "t1", 2000.0), ((0..9).collect(), vec![]));
        // Narrow: Everything first, then as many as fit, the rest in the menu.
        let (shown, hidden) = tabs_that_fit(&tabs, "t1", 500.0);
        assert_eq!(shown[0], 0);
        assert_eq!(shown.len() + hidden.len(), 9);
        assert!(!hidden.is_empty() && !hidden.contains(&0));
        // The open tab always shows, even far down the list.
        let (shown, hidden) = tabs_that_fit(&tabs, "t8", 500.0);
        assert!(shown.contains(&8) && !hidden.contains(&8));
        // Very narrow: Everything and the open tab.
        let (shown, _) = tabs_that_fit(&tabs, "t5", 150.0);
        assert_eq!(shown, vec![0, 5]);
    }

    fn one(id: &str, s: Option<&str>) -> Layout {
        Layout::Pane { id: id.into(), session: s.map(str::to_owned), widget: None, locked: false }
    }

    fn entry(id: &str, folder: &str, state: &str) -> SessionEntry {
        serde_json::from_value(serde_json::json!({
            "session_id": id, "agent": "builder", "kind": "harness", "title": "x",
            "folder": { "path": folder, "name": "f", "display": folder, "branch": null }, "state": state, "updated_at": "2026-11-04T10:00:00Z"
        })).unwrap_or_else(|e| panic!("{e}"))
    }

    /// P1 and the one function: a chat shows in a project's tab if and only if it is on the list,
    /// whatever its folder, activity or age; Everything shows every chat; found conversations never
    /// show in a project unless brought in.
    #[test]
    fn a_project_shows_exactly_its_list() {
        let p = Project { id: "p".into(), name: "P".into(), folders: vec!["/a".into()], chats: vec!["on".into(), "inner".into()], review: vec![], ports: vec![], private: false };
        assert!(chat_in_view(Some(&p), &entry("on", "/a", "idle")));
        assert!(chat_in_view(Some(&p), &entry("inner", "/a/i", "idle")));
        assert!(!chat_in_view(Some(&p), &entry("off", "/a", "working")));
        assert!(chat_in_view(None, &entry("off", "/a", "working")));
        assert!(!found_shown(Some(&p), &[], "/a"));
        // The tab's counts follow the list.
        assert_eq!(summary(Some(&p), &[entry("on", "/a", "waiting_on_you"), entry("off", "/a", "waiting_on_you")]).2, 1);
    }

    #[test]
    fn list_changes_become_operations() {
        use wire::ProjectOp;
        let known = vec![Project { id: "p".into(), name: "P".into(), folders: vec!["/a".into()], chats: vec!["c1".into(), "c2".into()], review: vec!["c1".into(), "c2".into()], ports: vec![], private: false }];
        let mut now = known.clone();
        now[0].remove_chat("c2");
        now[0].add_chat("c3", &["/b".into()]);
        now[0].keep_review();
        assert_eq!(project_ops(&known, &now), vec![
            ProjectOp::AddFolder { id: "p".into(), path: "/b".into() },
            ProjectOp::AddChat { id: "p".into(), session_id: "c3".into(), folder: String::new() },
            ProjectOp::RemoveChat { id: "p".into(), session_id: "c2".into() },
            ProjectOp::KeepReview { id: "p".into() },
        ]);
    }

    #[test]
    fn project_changes_become_operations() {
        use wire::ProjectOp;
        let p = |id: &str, name: &str, f: &[&str]| Project { id: id.into(), name: name.into(), folders: f.iter().map(|x| x.to_string()).collect(), ..Default::default() };
        let known = vec![p("a", "A", &["/x", "/y"])];
        let now = vec![p("a", "A2", &["/y", "/z"]), p("b", "B", &[])];
        assert_eq!(project_ops(&known, &now), vec![
            ProjectOp::Rename { id: "a".into(), name: "A2".into() },
            ProjectOp::AddFolder { id: "a".into(), path: "/z".into() },
            ProjectOp::RemoveFolder { id: "a".into(), path: "/x".into() },
            ProjectOp::Create { project: p("b", "B", &[]) },
        ]);
        assert!(project_ops(&now, &now).is_empty());
        // Another page renamed "a" while this one made "b": both are kept.
        let merged = merge_projects(&known, &[p("a", "Renamed", &["/x", "/y"])], &[p("a", "A", &["/x", "/y"]), p("b", "B", &[])]);
        assert_eq!(merged, vec![p("a", "Renamed", &["/x", "/y"]), p("b", "B", &[])]);
    }

    #[test]
    fn a_chat_brought_in_stays_while_the_host_confirms_its_folder_first() {
        let p = |f: &[&str], c: &[&str]| Project { id: "a".into(), name: "A".into(), folders: f.iter().map(|x| x.to_string()).collect(), chats: c.iter().map(|x| x.to_string()).collect(), ..Default::default() };
        // Open…'s Add to this project: the folder and the chat at once, sent as two operations.
        let before = vec![p(&[], &[])];
        let now = vec![p(&["/f"], &["c"])];
        // The host's answer to the first: the folder, not yet the chat. The chat stays listed.
        assert_eq!(merge_projects(&before, &[p(&["/f"], &[])], &now), now);
        // Its answer to the second changes nothing more.
        assert_eq!(merge_projects(&[p(&["/f"], &[])], &[p(&["/f"], &["c"])], &now), now);
        // A chat another page took off goes, where this page changed nothing about it.
        let both = vec![p(&["/f"], &["c", "d"])];
        assert_eq!(merge_projects(&both, &[p(&["/f"], &["c"])], &both), vec![p(&["/f"], &["c"])]);
    }

    #[test]
    fn a_divider_keeps_each_side_at_its_least_size() {
        let mut l = one("p1", Some("a"));
        let p2 = split(&mut l, "p1", SplitDir::Row, None, false).unwrap();
        // 1160 px wide: the chat and the browser pane each keep 380 px (and the divider's 2).
        let (lo, hi) = ratio_bounds(&l, "p1", SplitDir::Row, 1160.0).unwrap();
        assert!((lo as f64 * 1160.0 - 382.0).abs() < 0.01 && ((1.0 - hi as f64) * 1160.0 - 382.0).abs() < 0.01, "{lo} {hi}");
        // The right part split down is still one pane wide; split right, it needs two.
        let p3 = split(&mut l, &p2, SplitDir::Column, None, false).unwrap();
        let (_, hi2) = ratio_bounds(&l, "p1", SplitDir::Row, 1160.0).unwrap();
        assert!((hi2 - hi).abs() < 1e-6);
        split(&mut l, &p3, SplitDir::Row, None, false).unwrap();
        let (_, hi3) = ratio_bounds(&l, "p1", SplitDir::Row, 1600.0).unwrap();
        assert!(((1.0 - hi3 as f64) * 1600.0 - 762.0).abs() < 0.01, "{hi3}");
        // Too short for both: the old bounds (the area shows tabs over one pane then).
        assert_eq!(ratio_bounds(&l, "p1", SplitDir::Row, 700.0), Some((0.1, 0.9)));
        assert_eq!(ratio_bounds(&l, "nope", SplitDir::Row, 1000.0), None);
    }

    /// The owner's layout: (core | 3rd party) over (packaging | liminal), beside datalake over codex.
    fn his_layout() -> Layout {
        let p = |id: &str| Box::new(Layout::Pane { id: id.into(), session: None, widget: None, locked: false });
        let s = |dir, ratio, a, b| Box::new(Layout::Split { dir, ratio, a, b });
        *s(SplitDir::Row, 0.654, s(SplitDir::Column, 0.5, s(SplitDir::Row, 0.5, p("core"), p("third")), s(SplitDir::Row, 0.506, p("pack"), p("lim"))),
            s(SplitDir::Column, 0.5, p("data"), p("codex")))
    }

    fn ratios(l: &Layout) -> Vec<f32> {
        match l {
            Layout::Pane { .. } => vec![],
            Layout::Split { ratio, a, b, .. } => [vec![*ratio], ratios(a), ratios(b)].concat(),
        }
    }

    #[test]
    fn a_split_nested_at_the_start_of_another_is_named_by_both_its_parts() {
        // By its first pane alone (flag off, as before), the core | 3rd party edge names the outer split: its drag
        // moved the outer edge (the owner's "pops").
        let mut l = his_layout();
        set_ratio(&mut l, "core", SplitDir::Row, 0.4);
        assert_eq!(ratios(&l), vec![0.4, 0.5, 0.5, 0.506, 0.5]);
        // By both parts' first panes (flag on), only that split changes.
        let mut l = his_layout();
        set_ratio_at(&mut l, "core", "third", SplitDir::Row, 0.4);
        assert_eq!(ratios(&l), vec![0.654, 0.5, 0.4, 0.506, 0.5]);
        set_ratio_at(&mut l, "core", "data", SplitDir::Row, 0.6);
        assert_eq!(ratios(&l), vec![0.6, 0.5, 0.4, 0.506, 0.5]);
        set_ratio_at(&mut l, "pack", "lim", SplitDir::Row, 0.3);
        assert_eq!(ratios(&l), vec![0.6, 0.5, 0.4, 0.3, 0.5]);
        // A name that is no split changes nothing.
        set_ratio_at(&mut l, "core", "lim", SplitDir::Row, 0.2);
        assert_eq!(ratios(&l), vec![0.6, 0.5, 0.4, 0.3, 0.5]);
        // Its bounds are its own: on a 1240 px row each side keeps 380 + 2.
        let (lo, hi) = drag_bounds(&his_layout(), "core", "third", SplitDir::Row, 1240.0).unwrap();
        assert!((lo as f64 * 1240.0 - 382.0).abs() < 0.01 && ((1.0 - hi as f64) * 1240.0 - 382.0).abs() < 0.01, "{lo} {hi}");
        // The outer split's: its first part needs two panes' width, its second one.
        let (lo, hi) = drag_bounds(&his_layout(), "core", "data", SplitDir::Row, 1900.0).unwrap();
        assert!((lo as f64 * 1900.0 - 762.0).abs() < 0.01 && ((1.0 - hi as f64) * 1900.0 - 382.0).abs() < 0.01, "{lo} {hi}");
        // Too short for both: the edge stays where it is.
        assert_eq!(drag_bounds(&his_layout(), "core", "third", SplitDir::Row, 700.0), Some((0.5, 0.5)));
        assert_eq!(drag_bounds(&his_layout(), "core", "lim", SplitDir::Row, 1000.0), None);
    }

    #[test]
    fn split_close_step_and_the_same_chat_twice() {
        let mut l = one("p1", Some("a"));
        let p2 = split(&mut l, "p1", SplitDir::Row, Some("b".into()), false).unwrap();
        let p3 = split(&mut l, &p2, SplitDir::Column, Some("c".into()), false).unwrap();
        assert_eq!(panes(&l).iter().map(|p| p.1.clone().unwrap()).collect::<Vec<_>>(), vec!["a", "b", "c"]);
        assert_eq!(min_size(&l), (MIN_W * 2.0, MIN_H * 2.0));
        assert_eq!(step(&l, "p1", true), p2);
        assert_eq!(step(&l, "p1", false), p3);
        // Opening "a" in p3 keeps it in p1 too: one chat, as many panes as you like.
        set_session(&mut l, &p3, Some("a".into()));
        assert_eq!(find(&l, "p1"), Some(Some("a".into())));
        assert_eq!(find(&l, &p3), Some(Some("a".into())));
        set_session(&mut l, "p1", None);
        close(&mut l, &p2);
        assert_eq!(panes(&l).len(), 2);
        close(&mut l, "p1");
        assert_eq!(panes(&l).len(), 1);
        close(&mut l, &p3);
        assert_eq!(panes(&l), vec![(p3, None)]);
    }

    #[test]
    fn move_a_pane_beside_another_or_swap() {
        let mut l = one("p1", Some("a"));
        let p2 = split(&mut l, "p1", SplitDir::Row, Some("b".into()), false).unwrap();
        let p3 = split(&mut l, &p2, SplitDir::Column, Some("c".into()), false).unwrap();
        // "a" goes below "c".
        let n = move_pane(&mut l, "p1", &p3, Some((SplitDir::Column, false))).unwrap();
        assert_eq!(panes(&l).iter().map(|p| p.1.clone().unwrap()).collect::<Vec<_>>(), vec!["b", "c", "a"]);
        assert_eq!(find(&l, &n), Some(Some("a".into())));
        // The centre swaps.
        move_pane(&mut l, &p2, &n, None);
        assert_eq!(panes(&l).iter().map(|p| p.1.clone().unwrap()).collect::<Vec<_>>(), vec!["a", "c", "b"]);
        assert!(move_pane(&mut l, &p3, &p3, None).is_none());
    }

    /// `tabs-open-goes-to-its-tab` on, pane tabs (squeezed): a chat another tab shows is gone to, never put in the focused tab too; side by side, or
    /// shown by no pane, it goes in the focused pane as before.
    #[test]
    fn a_chat_opened_over_pane_tabs_goes_to_its_own_tab() {
        let l = sp(SplitDir::Row, chat("a", "s1", false), chat("b", "s2", false));
        let t = tab_of(l.clone(), "b");
        assert_eq!(tab_showing(true, &t, "s1", true).as_deref(), Some("a"));
        assert_eq!(tab_showing(true, &t, "s1", false), None, "side by side: the focused pane shows it (13 Oct)");
        assert_eq!(tab_showing(false, &t, "s1", true), None, "the flag off: the 13 Oct rule over pane tabs too");
        assert_eq!(tab_showing(true, &t, "s2", true), None, "the focused tab shows it already");
        assert_eq!(tab_showing(true, &t, "s9", true), None, "no tab shows it: the focused one does");
        // A Code pane left over with the chat's id is not its tab.
        let mut code = lp("w", Some("code"));
        if let Layout::Pane { session, .. } = &mut code {
            *session = Some("s1".into());
        }
        assert_eq!(tab_showing(true, &tab_of(sp(SplitDir::Row, code, chat("b", "s2", false)), "b"), "s1", true), None);
        // Squeezed: more than one pane and the area smaller than the layout's least size; one pane, or not measured, never.
        assert!(squeezed(&l, (MIN_W * 2.0 - 1.0, 900.0)));
        assert!(!squeezed(&l, (MIN_W * 2.0, 900.0)));
        assert!(!squeezed(&l, (0.0, 0.0)));
        assert!(!squeezed(&chat("a", "s1", false), (100.0, 100.0)));
    }

    /// A pane opened to the right of a chat has that chat before it, wherever the chat sits (3rd Party Manager on
    /// test,: the viewer opened from the second chat showed the first).
    #[test]
    fn the_chat_beside_a_pane_is_the_one_it_was_opened_from() {
        let mut l = sp(SplitDir::Row, chat("a", "s1", false), chat("b", "s2", false));
        let v = split(&mut l, "b", SplitDir::Row, None, false).unwrap();
        assert_eq!(chat_before(&l, &v).as_deref(), Some("s2"), "from the second chat: the second, not the first");
        let w = split(&mut l, "a", SplitDir::Row, None, false).unwrap();
        assert_eq!(chat_before(&l, &w).as_deref(), Some("s1"));
        // Nested in a column, and past a non-chat pane (a Code pane left with a chat's id is not a chat).
        let mut code = lp("c", Some("code"));
        if let Layout::Pane { session, .. } = &mut code {
            *session = Some("s9".into());
        }
        let n = sp(SplitDir::Row, chat("a", "s1", false), sp(SplitDir::Column, code, lp("x", Some("dt"))));
        assert_eq!(chat_before(&n, "x").as_deref(), Some("s1"));
        // Nothing before it: none (the viewer then takes the first chat, as before).
        assert_eq!(chat_before(&sp(SplitDir::Row, lp("x", Some("dt")), chat("a", "s1", false)), "x"), None);
        // A floating pane looks only in its own float, never at the layout's chats.
        let mut t = tab_of(sp(SplitDir::Row, chat("a", "s1", false), chat("b", "s2", false)), "a");
        t.floats.push(wire::Float { id: "f".into(), layout: lp("x", Some("dt")), x: 0.1, y: 0.1, w: 0.3, h: 0.3, z: 1, from: None });
        assert_eq!(chat_before(&t, "x"), None);
    }

    fn tab_of(layout: Layout, focused: &str) -> WorkspaceTab {
        WorkspaceTab { id: "t".into(), project: None, layout, focused: focused.into(), floats: vec![] }
    }

    /// A pane floats out where it was, nudged, focused; the layout closes the gap; Put back makes the
    /// layout exactly as before, every way a pane can sit (first or second, nested, the only one).
    #[test]
    fn float_out_and_put_back_restore_the_layout_exactly() {
        let two = sp(SplitDir::Row, chat("a", "s1", false), chat("b", "s2", true));
        let nested = sp(SplitDir::Column, sp(SplitDir::Row, chat("a", "s1", false), chat("b", "s2", false)), sp(SplitDir::Row, chat("c", "s3", false), chat("d", "s4", false)));
        let mut skew = nested.clone();
        if let Layout::Split { ratio, .. } = &mut skew {
            *ratio = 0.3;
        }
        for (l, p) in [(two.clone(), "b"), (two.clone(), "a"), (nested.clone(), "c"), (nested.clone(), "b"), (skew.clone(), "d")] {
            let mut t = tab_of(l.clone(), "a");
            let r = rect_in(&t.layout, p).unwrap();
            assert!(float_out(&mut t, p, (1000.0, 800.0)));
            assert_eq!(t.focused, p);
            assert!(rect_in(&t.layout, p).is_none() && panes(&t.layout).len() == panes(&l).len() - 1);
            let f = &t.floats[0];
            assert!((f.x - (r.0 + 0.028)).abs() < 1e-9 && (f.y - (r.1 + 0.035)).abs() < 1e-9, "{f:?} {r:?}");
            assert!((f.w - r.2.min(1.0 - f.x)).abs() < 1e-9 && (f.h - r.3.min(1.0 - f.y)).abs() < 1e-9 && f.x + f.w <= 1.0 + 1e-9, "{f:?} {r:?}");
            // The pane is still found, its chat and lock with it.
            assert_eq!(find(&t, p), find(&l, p));
            assert_eq!(locked(&t, p), locked(&l, p));
            assert!(put_back(&mut t, p));
            assert_eq!(t.layout, l, "put back {p}");
            assert!(t.floats.is_empty());
        }
        // The only pane: an empty pane stays behind; put back, it takes that pane's place.
        let mut t = tab_of(chat("a", "s1", true), "a");
        assert!(float_out(&mut t, "a", (0.0, 0.0)));
        assert!(matches!(&t.layout, Layout::Pane { session: None, widget: None, .. }));
        assert!(put_back(&mut t, "a"));
        assert_eq!(t.layout, chat("a", "s1", true));
        // Its neighbour gone: beside the focused pane, to its right.
        let mut t = tab_of(two.clone(), "a");
        float_out(&mut t, "b", (1000.0, 800.0));
        split(&mut t, "a", SplitDir::Column, Some("s5".into()), false);
        let below = panes(&t.layout)[1].0.clone();
        close(&mut t, "a");
        t.focused = below.clone();
        assert!(put_back(&mut t, "b"));
        assert_eq!(panes(&t.layout).into_iter().map(|p| p.0).collect::<Vec<_>>(), vec![below, "b".to_owned()]);
    }

    /// What opens beside a floating chat opens inside its float, which grows; Put back brings them together.
    #[test]
    fn a_split_in_a_float_grows_it_and_comes_back_together() {
        let mut t = tab_of(sp(SplitDir::Row, chat("a", "s1", false), chat("b", "s2", false)), "a");
        float_out(&mut t, "b", (1000.0, 800.0));
        let w0 = t.floats[0].w;
        let n = split(&mut t, "b", SplitDir::Row, Some("s3".into()), false).unwrap();
        assert_eq!(float_of(&t, &n), Some(0));
        assert!((t.floats[0].w - (w0 * 2.0).min(1.0)).abs() < 1e-9 && t.floats[0].x + t.floats[0].w <= 1.0 + 1e-9);
        // A fork of b opens beside b, in the float.
        assert_eq!(fork_beside(&t, "a", "s2"), "b");
        // Links: a browser pane beside b is looked for in b's float only.
        set_widget(&mut t, &n, Some(PaneWidget { kind: wire::WidgetKind::new("browser"), folder: String::new(), open: vec![], at: None }));
        assert_eq!(browser_beside(&t, "b", &|_: &str, _: &PaneWidget| true).as_deref(), Some(n.as_str()));
        assert_eq!(browser_beside(&t, "a", &|_: &str, _: &PaneWidget| true), None);
        assert!(put_back(&mut t, &n));
        assert_eq!(panes(&t.layout).into_iter().map(|p| p.0).collect::<Vec<_>>(), vec!["a".to_owned(), "b".to_owned(), n.clone()]);
        // × on a float's only pane closes the float; in a float of two, its neighbour takes the space.
        float_out(&mut t, "a", (1000.0, 800.0));
        close(&mut t, "a");
        assert!(t.floats.is_empty() && find(&t, "a").is_none());
    }

    /// Alt [ ]: the layout's panes in reading order, then the floats in the order floated; the front is by z.
    #[test]
    fn steps_reach_every_pane_and_a_click_brings_a_float_to_the_front() {
        let mut t = tab_of(sp(SplitDir::Row, chat("a", "s1", false), sp(SplitDir::Row, chat("b", "s2", false), chat("c", "s3", false))), "a");
        float_out(&mut t, "c", (1000.0, 800.0));
        float_out(&mut t, "a", (1000.0, 800.0));
        assert_eq!(panes(&t).into_iter().map(|p| p.0).collect::<Vec<_>>(), ["b", "c", "a"]);
        assert_eq!(step(&t, "b", true), "c");
        assert_eq!(step(&t, "a", true), "b");
        assert!(t.floats[1].z > t.floats[0].z);
        assert!(to_front(&mut t, "c"));
        assert!(t.floats[0].z > t.floats[1].z);
        assert!(!to_front(&mut t, "c"));
        // A lock in a float is found and set like any.
        set_locked(&mut t, "c", true);
        assert!(locked(&t, "c") && locked_panes(&t) == ["c"]);
    }

    /// A pane opened or pointed at is the one shown: squeezed, it takes the focus; in a float, its float
    /// comes to the front; several changed at once (a restore), none is chosen.
    #[test]
    fn the_pane_a_click_opens_is_shown() {
        let mut t = tab_of(sp(SplitDir::Row, chat("a", "s1", false), chat("b", "s2", false)), "a");
        let before = shows(&t);
        let n = split(&mut t, "a", SplitDir::Row, None, false).unwrap();
        set_widget(&mut t, &n, Some(PaneWidget { kind: wire::WidgetKind::new("browser"), folder: String::new(), open: vec!["http://x/".into()], at: None }));
        let after = shows(&t);
        assert_eq!(targeted(&before, &after).as_deref(), Some(n.as_str()));
        t.focused = "a".into();
        assert!(!reveal(&mut t, &n, false) && t.focused == "a");
        assert!(reveal(&mut t, &n, true) && t.focused == n);
        assert!(!reveal(&mut t, &n, true));
        // The same pane given another page is pointed at; nothing changed, nothing is.
        let mut w = widget_of(&t, &n).flatten().unwrap();
        w.open.push("http://y/".into());
        set_widget(&mut t, &n, Some(w));
        assert_eq!(targeted(&after, &shows(&t)).as_deref(), Some(n.as_str()));
        assert_eq!(targeted(&after, &after), None);
        // Two panes changed at once: none.
        let mut two = after.clone();
        two[0].1 = Some("s9".into());
        two[1].1 = Some("s8".into());
        assert_eq!(targeted(&after, &two), None);
        // In a float behind another: its float comes to the front.
        float_out(&mut t, "b", (1000.0, 800.0));
        float_out(&mut t, "a", (1000.0, 800.0));
        assert!(reveal(&mut t, "b", false));
        assert!(t.floats[float_of(&t, "b").unwrap()].z > t.floats[float_of(&t, "a").unwrap()].z);
    }

    /// A float is drawn inside the area, never below 380 x 240: it slides, then shrinks; dragged, the same.
    #[test]
    fn a_float_stays_inside_and_never_below_the_least_size() {
        let f = wire::Float { id: "f".into(), layout: one("p", None), x: 0.7, y: 0.6, w: 0.4, h: 0.5, z: 1, from: None };
        assert_eq!(float_px(&f, 1000.0, 800.0), (600.0, 400.0, 400.0, 400.0));
        // Narrow: it slides in, then shrinks to the area; never below 380 while there is room.
        assert_eq!(float_px(&f, 900.0, 800.0), (520.0, 400.0, 380.0, 400.0));
        assert_eq!(float_px(&f, 300.0, 200.0), (0.0, 0.0, 300.0, 200.0));
        let a = (1000.0, 800.0);
        let m = (MIN_W, MIN_H);
        assert_eq!(drag_px((100.0, 100.0, 400.0, 300.0), MOVE, 50.0, -20.0, a, m), (150.0, 80.0, 400.0, 300.0));
        assert_eq!(drag_px((100.0, 100.0, 400.0, 300.0), MOVE, 5000.0, 5000.0, a, m), (600.0, 500.0, 400.0, 300.0));
        // The bottom-right corner grows it, up to the area's edge.
        assert_eq!(drag_px((100.0, 100.0, 400.0, 300.0), (false, false, true, true), 60.0, 48.0, a, m), (100.0, 100.0, 460.0, 348.0));
        assert_eq!(drag_px((100.0, 100.0, 400.0, 300.0), (false, false, true, true), 9000.0, 9000.0, a, m), (100.0, 100.0, 900.0, 700.0));
        // The top-left corner shrinks it from there, to 380 x 240 and no less.
        assert_eq!(drag_px((100.0, 100.0, 400.0, 300.0), (true, true, false, false), 900.0, 900.0, a, m), (120.0, 160.0, 380.0, 240.0));
    }

    /// The page draws each pane in one place among the others while it lives (a web page moved on the page
    /// loads again); for the layout alone, that is reading order.
    #[test]
    fn panes_keep_their_place_on_the_page() {
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(draw_order(&v(&["a", "b", "c"]), &v(&["a", "c", "b"])), v(&["a", "b", "c"]));
        assert_eq!(draw_order(&v(&["a", "b"]), &v(&["a", "n", "b"])), v(&["a", "n", "b"]));
        assert_eq!(draw_order(&v(&["a", "b"]), &v(&["n", "a"])), v(&["n", "a"]));
        assert_eq!(draw_order(&[], &v(&["a", "b"])), v(&["a", "b"]));
    }

    /// A tab saved before floating panes reads with none; one with floats keeps them.
    #[test]
    fn old_saved_tabs_read_with_no_floats() {
        let old = serde_json::json!({ "id": "t", "project": null, "layout": { "kind": "pane", "id": "p", "session": "s" }, "focused": "p" });
        let t: WorkspaceTab = serde_json::from_value(old).unwrap();
        assert!(t.floats.is_empty());
        assert!(!serde_json::to_string(&t).unwrap().contains("floats"));
        let mut t2 = tab_of(sp(SplitDir::Row, chat("a", "s1", false), chat("b", "s2", true)), "a");
        float_out(&mut t2, "b", (1000.0, 800.0));
        let back: WorkspaceTab = serde_json::from_str(&serde_json::to_string(&t2).unwrap()).unwrap();
        assert_eq!(back, t2);
    }

    #[test]
    fn everything_first_and_kept() {
        let w = normalised(Workspace {
            projects: vec![Project { id: "p".into(), name: "P".into(), folders: vec![], ..Default::default() }],
            tabs: vec![WorkspaceTab { id: "t".into(), project: Some("p".into()), layout: one("x", None), focused: "x".into(), floats: vec![] }],
            active: "gone".into(),
            safe_share: false,
        });
        assert_eq!(w.tabs[0].project, None);
        assert_eq!(w.active, EVERYTHING);
        assert_eq!(w.tabs.len(), 2);
    }

    fn entry_with(id: &str, state: SessionState) -> SessionEntry {
        serde_json::from_value(serde_json::json!({
            "session_id": id,
            "agent": "example",
            "kind": "other",
            "folder": { "path": "/p", "name": "p" },
            "state": state,
            "updated_at": "2026-12-20T00:00:00Z",
        }))
        .unwrap()
    }

    #[test]
    fn summary_rolls_up_running_subagents_and_background_commands() {
        let proj = Project {
            id: "p1".into(),
            name: "Project".into(),
            folders: vec!["/p".into()],
            chats: vec!["s-sub".into(), "s-cmd".into(), "s-down".into(), "s-wait".into(), "s-done".into()],
            ..Default::default()
        };

        // Idle chat with a running subagent -> working == true.
        let mut s_sub = entry_with("s-sub", SessionState::Idle);
        s_sub.subagents.push(
            serde_json::from_value(serde_json::json!({
                "session_id": "sub-1",
                "title": "worker",
                "state": "running",
                "started_at": "2026-12-20T00:00:00Z",
            }))
            .unwrap(),
        );
        assert_eq!(summary(Some(&proj), std::slice::from_ref(&s_sub)), (true, false, 0));

        // Done chat with a running background command -> working == true (not green done).
        let mut s_cmd = entry_with("s-cmd", SessionState::Done);
        s_cmd.tasks.push(
            serde_json::from_value(serde_json::json!({
                "id": "t-1",
                "owner": "s-cmd",
                "name": "dev server",
                "state": "running",
                "started_at": "2026-12-20T00:00:00Z",
            }))
            .unwrap(),
        );
        assert_eq!(summary(Some(&proj), std::slice::from_ref(&s_cmd)), (true, false, 0));

        // Shut-down chat never reports working even if stale subagent/task entries remain.
        let mut s_down = entry_with("s-down", SessionState::Closed);
        s_down.subagents = s_sub.subagents.clone();
        s_down.tasks = s_cmd.tasks.clone();
        assert_eq!(summary(Some(&proj), std::slice::from_ref(&s_down)), (false, false, 0));

        // WaitingOnYou still increments waiting (and preserves waiting priority over working on that chat).
        let mut s_wait = entry_with("s-wait", SessionState::WaitingOnYou);
        s_wait.subagents = s_sub.subagents.clone();
        assert_eq!(summary(Some(&proj), std::slice::from_ref(&s_wait)), (false, false, 1));

        // Plain Done chat without background activity still reports done == true.
        let s_done = entry_with("s-done", SessionState::Done);
        assert_eq!(summary(Some(&proj), std::slice::from_ref(&s_done)), (false, true, 0));

        // Combined across project chats: working + done + waiting all roll up cleanly.
        assert_eq!(summary(Some(&proj), &[s_sub, s_down, s_wait, s_done]), (true, true, 1));
    }

    #[test]
    fn tabs_that_fit_min_reserves_zero_when_firsts_is_empty() {
        let mk = |id: &str, pid: Option<&str>| WorkspaceTab {
            id: id.into(),
            project: pid.map(str::to_owned),
            layout: one("p", None),
            focused: "p".into(),
            floats: vec![],
        };
        // Width = 334px: PLUS_W = 34px -> room = 300px without Everything, or 196px with Everything.
        // Three 100px project tabs (300px total) ALL fit when `firsts.is_empty()`!
        let only_projects = vec![mk("t1", Some("p1")), mk("t2", Some("p2")), mk("t3", Some("p3"))];
        let (shown, hidden) = tabs_that_fit_min(&only_projects, "t1", 334.0, 100.0);
        assert_eq!(shown, vec![0, 1, 2]);
        assert!(hidden.is_empty());

        // With Everything present at the exact same width, only 1 project tab fits before overflow.
        let with_everything = vec![mk("everything", None), mk("t1", Some("p1")), mk("t2", Some("p2")), mk("t3", Some("p3"))];
        let (shown_ev, hidden_ev) = tabs_that_fit_min(&with_everything, "everything", 334.0, 100.0);
        assert_eq!(shown_ev, vec![0, 1]);
        assert_eq!(hidden_ev, vec![2, 3]);
    }

    #[test]
    fn normalised_for_project_first_omits_everything_and_handles_empty_tabs() {
        let w = normalised_for(
            Workspace {
                projects: vec![],
                tabs: vec![WorkspaceTab { id: EVERYTHING.into(), project: None, layout: one("x", None), focused: "x".into(), floats: vec![] }],
                active: EVERYTHING.into(),
                safe_share: false,
            },
            true,
        );
        assert!(w.tabs.is_empty());
        assert!(w.active.is_empty());
    }

    #[test]
    fn panel_scope_defaults_and_labels() {
        assert_eq!(PanelScope::default(), PanelScope::CurrentProject);
        assert!(!PanelScope::CurrentProject.is_all());
        assert!(PanelScope::AllProjects.is_all());
        assert_eq!(PanelScope::CurrentProject.label(), "Current project");
        assert_eq!(PanelScope::AllProjects.label(), "All projects");
    }

    #[test]
    fn open_chat_in_owning_project_switches_tabs_without_clobbering_splits() {
        let mut w = Workspace {
            projects: vec![
                Project { id: "pa".into(), name: "Alpha".into(), chats: vec!["ca1".into(), "ca2".into()], ..Default::default() },
                Project { id: "pb".into(), name: "Beta".into(), chats: vec!["cb1".into(), "cb2".into(), "cb3".into()], ..Default::default() },
                Project { id: "pc".into(), name: "Gamma".into(), chats: vec!["cc1".into()], ..Default::default() },
            ],
            tabs: vec![
                WorkspaceTab {
                    id: "ta".into(),
                    project: Some("pa".into()),
                    layout: sp(SplitDir::Row, chat("pa1", "ca1", true), chat("pa2", "ca2", false)),
                    focused: "pa1".into(),
                    floats: vec![],
                },
                WorkspaceTab {
                    id: "tb".into(),
                    project: Some("pb".into()),
                    layout: sp(SplitDir::Row, chat("pb1", "cb1", false), chat("pb2", "cb2", false)),
                    focused: "pb1".into(),
                    floats: vec![],
                },
            ],
            active: "ta".into(),
            safe_share: false,
        };

        // 1. Jumping to cb2 (already open in tb): switches to tb, focuses pb2, preserves splits on BOTH ta and tb!
        assert!(open_chat_in_owning_project(&mut w, "cb2", Some("ta"), None, |_| false));
        assert_eq!(w.active, "tb");
        assert_eq!(w.tabs[1].focused, "pb2");
        assert_eq!(panes(&w.tabs[0]).len(), 2);
        assert_eq!(panes(&w.tabs[1]).len(), 2);

        // 2. Back to ta, jump to cb3 (owned by pb, NOT currently open in tb): splits beside tb's focused pane without clobbering cb1/cb2!
        w.active = "ta".into();
        assert!(open_chat_in_owning_project(&mut w, "cb3", Some("ta"), None, |_| false));
        assert_eq!(w.active, "tb");
        let tb_sessions: Vec<Option<String>> = panes(&w.tabs[1]).into_iter().map(|(_, s)| s).collect();
        assert!(tb_sessions.contains(&Some("cb1".into())));
        assert!(tb_sessions.contains(&Some("cb2".into())));
        assert!(tb_sessions.contains(&Some("cb3".into())));
        assert_eq!(panes(&w.tabs[0]).len(), 2);

        // 3. Jump to cc1 (owned by closed project pc): opens a new tab for pc without touching ta or tb!
        assert!(open_chat_in_owning_project(&mut w, "cc1", Some("tb"), None, |_| false));
        assert_eq!(w.tabs.len(), 3);
        assert_eq!(w.tabs[2].project.as_deref(), Some("pc"));
        assert_eq!(w.active, w.tabs[2].id);
        assert_eq!(panes(&w.tabs[2])[0].1.as_deref(), Some("cc1"));

        // 4. Same-project chat returns false (handled locally).
        assert!(!open_chat_in_owning_project(&mut w, "ca1", Some("ta"), None, |_| false));
    }

    #[test]
    fn open_rolled_session_swaps_locked_pane_in_place_and_splits_when_locked_on_other() {
        // 1. Focused pane is locked on the rolled-from session -> swaps in place, keeps lock ON, stays focused.
        let mut t = WorkspaceTab {
            id: "t1".into(),
            project: None,
            layout: Layout::Split {
                dir: SplitDir::Row,
                ratio: 0.5,
                a: Box::new(Layout::Pane {
                    id: "pa".into(),
                    session: Some("old-chat".into()),
                    widget: None,
                    locked: true,
                }),
                b: Box::new(Layout::Pane {
                    id: "pb".into(),
                    session: Some("other-chat".into()),
                    widget: None,
                    locked: false,
                }),
            },
            focused: "pa".into(),
            floats: vec![],
        };
        open_rolled_session(&mut t, Some("old-chat"), "new-chat");
        assert_eq!(find(&t, "pa").flatten().as_deref(), Some("new-chat"));
        assert!(locked(&t, "pa"), "pane lock must stay ON after in-place roll swap");
        assert_eq!(t.focused, "pa");
        assert_eq!(panes(&t).len(), 2, "must swap in place without adding a split");

        // 2. Focused pane is locked on a DIFFERENT chat (e.g. rolled from Agent Roster where old_sid isn't open)
        //    -> splits beside it without replacing the locked pane.
        open_rolled_session(&mut t, Some("unopened-old"), "roster-new");
        assert_eq!(find(&t, "pa").flatten().as_deref(), Some("new-chat"), "locked pane untouched");
        assert!(locked(&t, "pa"));
        assert_eq!(panes(&t).len(), 3, "must split beside locked pane showing a different chat");
        assert_eq!(find(&t, &t.focused).flatten().as_deref(), Some("roster-new"));
    }
}
