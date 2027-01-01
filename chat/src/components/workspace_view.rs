//! Workspaces on the page: the tab row (Everything, then one tab per project), the project editor,
//! and a tab's panes. A pane is a whole chat (header, thread, bars, message box); panes split side by
//! side or stacked, with dividers to drag; a chat dragged onto a pane replaces it, or onto an edge
//! splits there with the half it will take lit; when the area can't hold the layout at 380 × 240 per
//! pane, the panes become tabs over one pane until there is room again.

use std::collections::HashMap;
use std::{cell::RefCell, rc::Rc};

use agent_client_protocol_schema::v1::SessionId;
use dioxus::prelude::*;
use wire::{AgentKind, Folder, Layout, Project, SessionState, Sessions, SplitDir, Workspace, WorkspaceTab};

use super::{
    BranchIcon, FolderIcon,
    chat_actions::{ActionMenu, Glyph, pane_items},
    new_session_picker::FolderBrowser,
};
use crate::{
    model::{ChatIntent, Dictation, SessionLog},
    workspace as ws,
};

/// What is being dragged across the page.
#[derive(Clone, PartialEq, Debug)]
pub enum Drag {
    Chat(SessionId),
    /// A pane, by its header.
    Pane(String),
    Folder(String),
    Tab(String),
}

/// Where a chat dropped on a pane goes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Zone {
    Center,
    Left,
    Right,
    Top,
    Bottom,
}

/// A divider being dragged: the split (by its first pane and direction), its area on screen, and the
/// ratios it may be dragged between (each side keeps its panes' least size).
#[derive(Clone, PartialEq, Debug)]
pub struct Resize {
    pub first: String,
    /// The split's second part's first pane, with `pane-drag-standard` on (`panedrag`): with `first`, it names the
    /// one split dragged. None: the split named by `first` alone, as before.
    pub second: Option<String>,
    pub dir: SplitDir,
    pub start: f64,
    pub size: f64,
    pub lo: f32,
    pub hi: f32,
}

/// The pointer held by the element it went down on (the event's target: a divider or the list's edge,
/// which have no children) until it is let go (`setPointerCapture`), so its moves and its release come
/// to this page even over a browser pane's frame or outside the window.
pub fn hold_pointer(e: &PointerEvent) {
    use wasm_bindgen::JsCast;
    if let Some(el) = e.data().downcast::<web_sys::PointerEvent>().and_then(|p| p.target()).and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
        let _ = el.set_pointer_capture(e.pointer_id());
    }
}

/// A floating pane being moved by its header or resized by an edge, all in screen px: the float,
/// the edges that move, where the pointer went down, the float's place then, the pane area's size, and the
/// least size of its panes.
#[derive(Clone, PartialEq, Debug)]
pub struct FloatDrag {
    pub float: String,
    pub edges: ws::Edges,
    pub x0: f64,
    pub y0: f64,
    pub start: (f64, f64, f64, f64),
    pub area: (f64, f64),
    pub min: (f64, f64),
}

/// A drag of a float starts: by its header (`ws::MOVE`) or an edge. The float comes to the front.
pub fn begin_float_drag(mut d: Signal<Option<FloatDrag>>, ws_sig: Signal<Workspace>, float: &str, edges: ws::Edges, e: &PointerEvent) {
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
    let frame = doc.query_selector(&format!(".float-frame[data-float='{float}']")).ok().flatten();
    // The float's own tab's area (every tab's is on the page).
    let area = frame.as_ref().and_then(|f| f.closest(".pane-area").ok().flatten());
    let (Some(frame), Some(area)) = (frame, area) else { return };
    let (f, a) = (frame.get_bounding_client_rect(), area.get_bounding_client_rect());
    // Layout px to the screen's (the page's zoom).
    let k = a.width() / (area.client_width() as f64).max(1.0);
    let min = {
        let w = ws_sig.peek();
        active(&w)
            .and_then(|tab| tab.floats.iter().find(|x| x.id == float))
            .map(|x| ws::min_size(&x.layout))
            .unwrap_or((ws::MIN_W, ws::MIN_H))
    };
    let pane = active(&ws_sig.peek())
        .and_then(|t| t.floats.iter().find(|x| x.id == float))
        .and_then(|x| ws::panes(&x.layout).first().map(|p| p.0.clone()));
    if let Some(pane) = pane {
        bring_to_front(ws_sig, &pane);
    }
    let c = e.client_coordinates();
    d.set(Some(FloatDrag {
        float: float.to_owned(),
        edges,
        x0: c.x,
        y0: c.y,
        start: (f.left() - a.left(), f.top() - a.top(), f.width(), f.height()),
        area: (a.width(), a.height()),
        min: (min.0 * k, min.1 * k),
    }));
}

/// The float holding `pane` comes to the front (written only when it was not there already).
pub fn bring_to_front(mut ws_sig: Signal<Workspace>, pane: &str) {
    let behind = {
        let Some(mut t) = active(&ws_sig.peek()).cloned() else { return };
        ws::to_front(&mut t, pane)
    };
    if behind {
        let mut w = ws_sig.write();
        if let Some(tab) = active_mut(&mut w) {
            ws::to_front(tab, pane);
        }
    }
}

/// A float's eight handles: (edge, cursor, place): the sides along its edges, the corners at them, inside
/// the window where the float meets the area's right or bottom edge.
fn edge_handles(at: &Place) -> Vec<(&'static str, &'static str, String)> {
    let (l, t, r, b) = (at.x, at.y, at.x.plus(at.w), at.y.plus(at.h));
    let c = |x: Lin| x.css();
    vec![
        ("n", "cursor-ns-resize", format!("left: calc({} + 12px); top: calc({} - 4px); width: calc({} - 24px); height: 7px", c(l), c(t), c(at.w))),
        ("s", "cursor-ns-resize", format!("left: calc({} + 12px); top: calc({} - 6px); width: calc({} - 24px); height: 7px", c(l), c(b), c(at.w))),
        ("w", "cursor-ew-resize", format!("left: calc({} - 4px); top: calc({} + 12px); width: 7px; height: calc({} - 24px)", c(l), c(t), c(at.h))),
        ("e", "cursor-ew-resize", format!("left: calc({} - 6px); top: calc({} + 12px); width: 7px; height: calc({} - 24px)", c(r), c(t), c(at.h))),
        ("nw", "cursor-nwse-resize", format!("left: calc({} - 4px); top: calc({} - 4px); width: 14px; height: 14px", c(l), c(t))),
        ("ne", "cursor-nesw-resize", format!("left: calc({} - 10px); top: calc({} - 4px); width: 14px; height: 14px", c(r), c(t))),
        ("sw", "cursor-nesw-resize", format!("left: calc({} - 4px); top: calc({} - 10px); width: 14px; height: 14px", c(l), c(b))),
        ("se", "cursor-nwse-resize", format!("left: calc({} - 14px); top: calc({} - 14px); width: 18px; height: 18px", c(r), c(b))),
    ]
}

/// The edges a handle moves: (left, top, right, bottom).
fn edge_of(edge: &str) -> ws::Edges {
    (edge.contains('w'), edge.contains('n'), edge.contains('e'), edge.contains('s'))
}

/// The header's float button, just left of the lock: Float pane, or Put back while it floats.
#[component]
fn PaneFloat(pane: String, floating: bool) -> Element {
    let on_intent = use_context::<PaneCtx>().on_intent;
    let look = if floating { "border-blue/70 bg-blue/15 text-blue" } else { "border-line2 bg-card text-muted hover:text-fg" };
    let glyph: &'static str = if floating { "dock" } else { "float" };
    let tip = if floating { "Put back · into the layout where it came from (Alt P)" } else { "Float pane · lift it out above the others (Alt P)" };
    rsx! {
        button { class: "pane-float shrink-0 size-7 grid place-items-center rounded-[7px] border cursor-pointer {look}",
            "data-floating": if floating { "yes" } else { "no" },
            "aria-pressed": if floating { "true" } else { "false" },
            title: "{tip}",
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                on_intent.call(ChatIntent::FloatPane { pane: pane.clone() });
            },
            Glyph { name: glyph }
        }
    }
}

/// What every pane shares, provided by the page.
#[derive(Clone, Copy)]
pub struct PaneCtx {
    pub ws: Signal<Workspace>,
    pub log_index: ReadSignal<HashMap<SessionId, SessionLog>>,
    pub sessions: ReadSignal<Sessions>,
    pub on_intent: EventHandler<ChatIntent>,
    pub renaming: Signal<Option<(SessionId, bool)>>,
    /// The chat whose icon picker is open, and the pane it opens in, above that pane's box.
    pub icon_picking: Signal<Option<(SessionId, String)>>,
    pub dictation: ReadSignal<Dictation>,
    pub dictation_owner: Signal<Option<String>>,
    pub subagent: ReadSignal<Option<SessionLog>>,
    pub notice: ReadSignal<Option<String>>,
    pub picking: Signal<bool>,
    pub dragging: Signal<Option<Drag>>,
    pub drop_zone: Signal<Option<(String, Zone)>>,
    pub resizing: Signal<Option<Resize>>,
    /// A floating pane being moved or resized.
    pub float_drag: Signal<Option<FloatDrag>>,
    pub area: Signal<(f64, f64)>,
    /// A pane's folder to offer first: the pane it was split from, or the one it was
    /// changed from. Page-local; the layout itself is what persists.
    pub pane_hint: Signal<HashMap<String, PaneHint>>,
    /// A pane being moved by clicks: it goes where the next click on a pane's edge says.
    pub moving: Signal<Option<String>>,
    /// The folder the New session picker starts in ("New session here").
    pub pick_folder: Signal<Option<String>>,
    /// Pane lock: the lock that is shaking because it blocked a click.
    pub lock_shake: Signal<LockShake>,
    /// The locked pane whose own chooser started a pick (flag `lock-explicit-change`; `panelock::explicit_choice`).
    pub choosing_for: Signal<Option<String>>,
}

/// The lock that blocked a click and shakes now (cleared when the shake is over), the shakes so far (each
/// starts the animation again), and how many times each pane's lock has blocked one.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct LockShake {
    pub pane: Option<String>,
    pub n: u32,
    pub counts: HashMap<String, u32>,
}

/// A locked pane blocked a click: its lock pulses and shakes; nothing else happens.
pub fn shake_lock(mut s: Signal<LockShake>, pane: String) {
    let n = {
        let mut w = s.write();
        w.n += 1;
        *w.counts.entry(pane.clone()).or_insert(0) += 1;
        w.pane = Some(pane);
        w.n
    };
    spawn(async move {
        crate::clock::sleep_ms(900).await;
        if s.peek().n == n {
            s.write().pane = None;
        }
    });
}

/// A pane's lock, in its header: a click locks or unlocks it, amber when on. When it blocks a
/// click it pulses and shakes (with reduced motion, it only pulses).
#[component]
fn PaneLock(pane: String, locked: bool) -> Element {
    let ctx = use_context::<PaneCtx>();
    let on_intent = ctx.on_intent;
    let shake = ctx.lock_shake.read();
    let blocked = shake.counts.get(&pane).copied().unwrap_or(0);
    let anim = match &shake.pane {
        Some(p) if *p == pane => if shake.n % 2 == 1 { " lock-blocked-a" } else { " lock-blocked-b" },
        _ => "",
    };
    let look = if locked {
        "border-yellow text-yellow lock-on"
    } else {
        "border-line2 bg-card text-muted hover:text-fg"
    };
    rsx! {
        button { class: "pane-lock shrink-0 size-7 grid place-items-center rounded-[7px] border cursor-pointer {look}{anim}",
            "data-locked": if locked { "yes" } else { "no" },
            "data-blocked": "{blocked}",
            "aria-pressed": if locked { "true" } else { "false" },
            title: if locked { "Unlock pane · the list, Open… and links may change it again" } else { "Lock pane · the list, Open… and links won't change what it shows" },
            onclick: {
                let p = pane.clone();
                move |e: MouseEvent| {
                    e.stop_propagation();
                    on_intent.call(ChatIntent::LockPane { pane: p.clone(), on: !locked });
                }
            },
            svg { width: "13", height: "13", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.5", stroke_linecap: "round", "aria-hidden": "true",
                rect { x: "3", y: "7", width: "10", height: "7", rx: "1.5" }
                if locked {
                    path { d: "M5.2 7V5a2.8 2.8 0 0 1 5.6 0v2" }
                } else {
                    path { d: "M5.2 7V5a2.8 2.8 0 0 1 5.5-.7" }
                }
            }
        }
    }
}

/// The folder a pane offers first, and whether it was changed to a chat (it then lists the
/// folder's chats and New session here).
#[derive(Clone, PartialEq, Debug)]
pub struct PaneHint {
    pub folder: String,
    pub chat: bool,
}

pub use crate::model::AddTarget;

/// The open visible tab, or `None` when no visible tab exists (zero projects or all projects
/// hidden under Privacy mode).
pub fn active(w: &Workspace) -> Option<&WorkspaceTab> {
    shown_active(w, crate::safeshare::project_absent).map(|i| &w.tabs[i])
}

/// The open visible tab, to change. Uses non-subscribing Safe-Share reads so mutation effects do
/// not re-run when Privacy mode toggles.
pub fn active_mut(w: &mut Workspace) -> Option<&mut WorkspaceTab> {
    let i = shown_active(w, crate::safeshare::project_absent_now)?;
    w.tabs.get_mut(i)
}

/// The open tab index as this window draws it. Under Privacy mode, private project tabs are
/// absent, so scans left from the active index and then right for the nearest non-absent tab,
/// returning `None` when zero visible tabs exist.
pub fn shown_active(w: &Workspace, absent: fn(Option<&str>) -> bool) -> Option<usize> {
    if w.tabs.is_empty() {
        return None;
    }
    let i = w.tabs.iter().position(|t| t.id == w.active).unwrap_or(0);
    (0..=i)
        .rev()
        .find(|&j| !absent(w.tabs[j].project.as_deref()))
        .or_else(|| ((i + 1)..w.tabs.len()).find(|&j| !absent(w.tabs[j].project.as_deref())))
}

/// The tab holding `pane` (pane ids are unique across tabs), else the open visible tab.
pub fn pane_tab<'a>(w: &'a Workspace, pane: &str) -> Option<&'a WorkspaceTab> {
    w.tabs.iter().find(|t| ws::find(*t, pane).is_some()).or_else(|| active(w))
}

pub fn pane_tab_mut<'a>(w: &'a mut Workspace, pane: &str) -> Option<&'a mut WorkspaceTab> {
    match w.tabs.iter().position(|t| ws::find(t, pane).is_some()) {
        Some(i) => w.tabs.get_mut(i),
        None => active_mut(w),
    }
}

/// The pane is the focused one: its tab's focused pane, in the open tab (a pane in a hidden tab is never
/// focused, so at most one pane on the page is).
pub fn pane_focused(w: &Workspace, pane: &str) -> bool {
    active(w).is_some_and(|t| t.focused == pane && ws::find(t, pane).is_some())
}

pub fn project_of<'a>(w: &'a Workspace, tab: &WorkspaceTab) -> Option<&'a Project> {
    tab.project.as_ref().and_then(|p| w.projects.iter().find(|x| &x.id == p))
}

// ---------------------------------------------------------------------------------------------
// The tab row
// ---------------------------------------------------------------------------------------------

#[component]
pub fn TabRow(#[props(default)] two_strip: bool, on_edit: EventHandler<Option<String>>) -> Element {
    let ctx = use_context::<PaneCtx>();
    let mut ws_sig = ctx.ws;
    let mut dragging = ctx.dragging;
    let mut plus = use_signal(|| false);
    // A tab's right-click menu: (x, y, tab id, project).
    let mut tab_menu = use_signal(|| None::<(f64, f64, String, Option<String>)>);
    // Uncommitted-Git tab warnings (project id -> (level "amber"|"red", tooltip)) for two-strip mode.
    let mut git_warns = use_signal(HashMap::<String, (&'static str, String)>::new);
    {
        let call = try_use_context::<super::widgets::GitCall>();
        use_future(move || {
            let call = call.clone();
            async move {
                if !two_strip {
                    return;
                }
                let Some(call) = call else { return };
                let mut last_projects: Vec<(String, Vec<String>)> = Vec::new();
                let mut ticks_since_poll: u32 = 30;
                loop {
                    let projects: Vec<(String, Vec<String>)> = {
                        let w = ws_sig.peek();
                        w.tabs
                            .iter()
                            .filter_map(|t| t.project.as_ref())
                            .filter_map(|pid| w.projects.iter().find(|p| &p.id == pid))
                            .map(|p| (p.id.clone(), p.folders.clone()))
                            .collect()
                    };
                    if projects != last_projects || ticks_since_poll >= 30 {
                        last_projects = projects.clone();
                        ticks_since_poll = 0;
                        let mut next = HashMap::<String, (&'static str, String)>::new();
                        let now = crate::clock::now_secs();
                        for (pid, folders) in projects {
                            let mut worst: Option<(&'static str, String)> = None;
                            for folder in folders {
                                let Ok(s) = super::widgets::ask::<wire::GitStatus>(&call, wire::GitRequest::Status { folder: folder.clone() }).await else {
                                    continue;
                                };
                                if !s.repo {
                                    continue;
                                }
                                let both = s.staged.iter().filter(|f| s.changed.iter().any(|c| c.path == f.path)).count() as u32;
                                let n = (s.n_staged + s.n_changed + s.n_untracked).saturating_sub(both) as usize;
                                if n == 0 {
                                    continue;
                                }
                                let since_min = s.last_commit_at.map(|t| (now - t).max(0) / 60);
                                let lvl = match since_min {
                                    Some(m) if m >= s.red_min as i64 => Some("red"),
                                    Some(m) if m >= s.amber_min as i64 => Some("amber"),
                                    _ => None,
                                };
                                if let Some(level) = lvl {
                                    let name = super::widgets::folder_name(&folder);
                                    let mins = since_min.unwrap_or(0);
                                    let tip = format!("{name}: {n} uncommitted {} ({mins} min since last commit)", if n == 1 { "file" } else { "files" });
                                    let replace = match worst {
                                        None => true,
                                        Some(("amber", _)) if level == "red" => true,
                                        _ => false,
                                    };
                                    if replace {
                                        worst = Some((level, tip));
                                    }
                                }
                            }
                            if let Some(w_val) = worst {
                                next.insert(pid, w_val);
                            }
                        }
                        if *git_warns.peek() != next {
                            git_warns.set(next);
                        }
                    } else {
                        ticks_since_poll += 1;
                    }
                    crate::clock::sleep_ms(1_000).await;
                }
            }
        });
    }
    // The page's zoom (Settings' interface size): a menu placed at the pointer divides it out.
    let zoom = crate::prefs::ui_zoom();
    let on_intent = ctx.on_intent;
    let mut w = ws_sig.read().clone();
    let mut sessions = ctx.sessions.read().sessions.clone();
    // Safe-Share: in a window that is on, a private project is absent: its tab (row, » and + menus) and its
    // chats in the tabs' colours and counts. In a window that is off its tab carries a lock.
    let ss_on = crate::safeshare::on();
    if ss_on {
        let open = active(&w).map(|t| t.id.clone()).unwrap_or_default();
        w.tabs.retain(|t| !crate::safeshare::project_absent(t.project.as_deref()));
        w.active = open;
        sessions.retain(|s| !crate::safeshare::absent_entry(s));
    }
    let closed_projects: Vec<Project> = w.projects.iter().filter(|p| !w.tabs.iter().any(|t| t.project.as_ref() == Some(&p.id)) && !(ss_on && p.private)).cloned().collect();
    // The tabs never scroll or clip: project tabs shrink to an ellipsis, and those that
    // still don't fit go in the » menu. Everything is always first and whole; the open tab always shows.
    let mut row_w = use_signal(|| 0.0f64);
    let mut more = use_signal(|| false);
    // Close any open tab menu / overflow menu if the active tab changes or its target tab disappears.
    let mut prev_active = use_signal(|| ws_sig.peek().active.clone());
    use_effect(move || {
        let cur = ws_sig.read();
        let active_changed = cur.active != *prev_active.peek();
        if active_changed {
            prev_active.set(cur.active.clone());
            if tab_menu.peek().is_some() {
                tab_menu.set(None);
            }
            if *more.peek() {
                more.set(false);
            }
            if *plus.peek() {
                plus.set(false);
            }
        } else {
            let stale = tab_menu
                .peek()
                .as_ref()
                .is_some_and(|(_, _, tid, _)| !cur.tabs.iter().any(|t| t.id == *tid));
            if stale {
                tab_menu.set(None);
            }
        }
    });
    let (shown, hidden) = if two_strip {
        ws::tabs_that_fit_min(&w.tabs, &w.active, row_w(), 92.0)
    } else {
        ws::tabs_that_fit(&w.tabs, &w.active, row_w())
    };
    let warns = if two_strip { git_warns.read().clone() } else { HashMap::new() };
    // The + and its menu sit outside the tab row so menus are never clipped.
    rsx! {
      div { class: "tab-bar w-full flex items-center gap-0.5 min-w-0",
        onresize: move |e: ResizeEvent| {
            if let Ok(sz) = e.get_border_box_size() {
                if (sz.width - *row_w.peek()).abs() > 1.0 {
                    row_w.set(sz.width);
                }
            }
        },
        div { class: "tab-row flex items-center gap-0.5 min-w-0 overflow-hidden",
            for (i, t) in shown.iter().map(|&i| (i, &w.tabs[i])) {
                {
                    let project = project_of(&w, t).cloned();
                    let (working, done, waiting) = ws::summary(project.as_ref(), &sessions);
                    let on = t.id == w.active;
                    let name = project.as_ref().map(|p| p.name.clone()).unwrap_or_else(|| "Everything".into());
                    let (tid, tid2, tid3, tid4) = (t.id.clone(), t.id.clone(), t.id.clone(), t.id.clone());
                    let is_everything = t.project.is_none();
                    let pid = t.project.clone();
                    let shortcut = format!("Ctrl Alt {}", i + 1);
                    let icon: &'static str = if is_everything { "grid" } else { "layers" };
                    let git_warn = pid.as_ref().and_then(|p| warns.get(p)).cloned();
                    let tab_cls = if two_strip {
                        match (on, is_everything) {
                            (true, true) => "ws-tab group relative shrink-0 h-[26px] inline-flex items-center gap-1.5 px-2.5 rounded-[7px] bg-raised border border-line2 text-fg-strong font-semibold text-[12.5px] cursor-pointer",
                            (false, true) => "ws-tab group relative shrink-0 h-[26px] inline-flex items-center gap-1.5 px-2.5 rounded-[7px] border border-transparent text-muted text-[12.5px] cursor-pointer hover:text-fg hover:bg-raised/40",
                            (true, false) => "ws-tab group relative shrink min-w-[84px] max-w-[220px] h-[26px] inline-flex items-center gap-1.5 px-2.5 rounded-[7px] bg-raised border border-line2 text-fg-strong font-semibold text-[12.5px] cursor-pointer",
                            (false, false) => "ws-tab group relative shrink min-w-[84px] max-w-[220px] h-[26px] inline-flex items-center gap-1.5 px-2.5 rounded-[7px] border border-transparent text-muted text-[12.5px] cursor-pointer hover:text-fg hover:bg-raised/40",
                        }
                    } else {
                        match (on, is_everything) {
                            (true, true) => "ws-tab group shrink-0 h-[30px] inline-flex items-center gap-1.5 pl-2.5 pr-2.5 rounded-[8px] bg-raised border border-line2 text-fg-strong font-semibold text-[12.5px] cursor-pointer",
                            (false, true) => "ws-tab group shrink-0 h-[30px] inline-flex items-center gap-1.5 pl-2.5 pr-2.5 rounded-[8px] border border-transparent text-muted text-[12.5px] cursor-pointer hover:text-fg",
                            (true, false) => "ws-tab group shrink min-w-[104px] max-w-[220px] h-[30px] inline-flex items-center gap-1.5 pl-2.5 pr-1.5 rounded-[8px] bg-raised border border-line2 text-fg-strong font-semibold text-[12.5px] cursor-pointer",
                            (false, false) => "ws-tab group shrink min-w-[104px] max-w-[220px] h-[30px] inline-flex items-center gap-1.5 pl-2.5 pr-1.5 rounded-[8px] border border-transparent text-muted text-[12.5px] cursor-pointer hover:text-fg",
                        }
                    };
                    let tip = if let Some((_, ref wtip)) = git_warn {
                        format!("{name} · {shortcut}\n{wtip}")
                    } else {
                        format!("{name} · {shortcut}")
                    };
                    rsx! {
                        div { key: "{t.id}",
                            class: "{tab_cls}",
                            "data-tab": "{t.id}",
                            "data-git-warn": git_warn.as_ref().map(|(l, _)| *l).unwrap_or(""),
                            title: "{tip}",
                            draggable: "true",
                            onclick: move |_| {
                                if tab_menu.peek().is_some() {
                                    tab_menu.set(None);
                                }
                                ws_sig.write().active = tid.clone();
                            },
                            ondoubleclick: {
                                let pid = pid.clone();
                                move |_| if !is_everything { on_edit.call(pid.clone()) }
                            },
                            oncontextmenu: {
                                let (id, pid) = (t.id.clone(), t.project.clone());
                                move |e: MouseEvent| {
                                    e.prevent_default();
                                    let c = e.client_coordinates();
                                    tab_menu.set(Some((c.x / zoom, c.y / zoom + 6.0, id.clone(), pid.clone())));
                                }
                            },
                            ondragstart: move |_| dragging.set(Some(Drag::Tab(tid2.clone()))),
                            ondragend: move |_| dragging.set(None),
                            ondragover: move |e: DragEvent| e.prevent_default(),
                            ondrop: move |e: DragEvent| {
                                e.prevent_default();
                                let d = dragging.peek().clone();
                                dragging.set(None);
                                let mut wm = ws_sig.write();
                                match d {
                                    // Reorder: the dragged tab takes this one's place (Everything stays first).
                                    Some(Drag::Tab(src)) if src != tid3 => {
                                        let pf = crate::agents::on_untracked(wire::devflags::PROJECT_FIRST_WORKSPACES);
                                        let Some(from) = wm.tabs.iter().position(|x| x.id == src) else { return };
                                        let t = wm.tabs.remove(from);
                                        let to = wm.tabs.iter().position(|x| x.id == tid3).unwrap_or(wm.tabs.len());
                                        let has_everything_first = wm.tabs.first().is_some_and(|x| x.project.is_none());
                                        let to = if to == 0 && t.project.is_some() && has_everything_first { 1 } else { if from <= to { to + 1 } else { to } }.min(wm.tabs.len());
                                        wm.tabs.insert(to, t);
                                        let fixed = ws::normalised_for(wm.clone(), pf);
                                        *wm = fixed;
                                    }
                                    // A folder group dropped on a project's tab joins the project.
                                    Some(Drag::Folder(path)) => {
                                        if let Some(pid) = wm.tabs.iter().find(|x| x.id == tid4).and_then(|x| x.project.clone()) {
                                            if let Some(p) = wm.projects.iter_mut().find(|p| p.id == pid) {
                                                p.add_folder(&path);
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            },
                            if two_strip {
                                if !is_everything {
                                    if waiting > 0 {
                                        span { class: "tab-waiting shrink-0 size-[7px] rounded-full bg-yellow", title: "{waiting} waiting on you", "data-waiting": "{waiting}" }
                                    } else if working {
                                        span { class: "tab-working shrink-0 size-[7px] rounded-full bg-blue shadow-[0_0_0_2px_rgba(122,162,247,.22)]", title: "a chat is working" }
                                    } else if done {
                                        span { class: "tab-done shrink-0 size-[7px] rounded-full bg-green", title: "a chat finished" }
                                    }
                                }
                                span { class: "tab-name min-w-0 flex-1 truncate", "{name}" }
                                if !ss_on && project.as_ref().is_some_and(|p| p.private) {
                                    span { class: "tab-lock shrink-0 text-faint flex", title: "private · hidden in Privacy mode", "aria-label": "private · hidden in Privacy mode", Glyph { name: "lock" } }
                                }
                                if let Some((lvl, ref wtip)) = git_warn {
                                    {
                                        let (delta_cls, bar_cls) = if lvl == "red" {
                                            ("text-red", "bg-red")
                                        } else {
                                            ("text-yellow", "bg-yellow")
                                        };
                                        rsx! {
                                            span { class: "tab-git-delta shrink-0 text-[10.5px] font-semibold leading-none {delta_cls}", title: "{wtip}", "Δ" }
                                            span { class: "tab-git-bar pointer-events-none absolute left-2 right-2 bottom-0 h-[2px] rounded-full {bar_cls}" }
                                        }
                                    }
                                }
                            } else {
                                span { class: "shrink-0 text-muted flex", Glyph { name: icon } }
                                span { class: "tab-name min-w-0 flex-1 truncate", "{name}" }
                                if !ss_on && project.as_ref().is_some_and(|p| p.private) {
                                    span { class: "tab-lock shrink-0 text-faint flex", title: "private · hidden in Privacy mode", "aria-label": "private · hidden in Privacy mode", Glyph { name: "lock" } }
                                }
                                if working {
                                    span { class: "tab-working size-[7px] rounded-full bg-blue shadow-[0_0_0_3px_rgba(122,162,247,.18)]", title: "a chat is working" }
                                } else if done {
                                    span { class: "tab-done size-[7px] rounded-full bg-green", title: "a chat finished" }
                                }
                                if waiting > 0 {
                                    span { class: "tab-waiting min-w-[17px] h-[17px] px-1 rounded-full bg-yellow text-bg text-[10.5px] font-bold grid place-items-center", title: "waiting on you", "{waiting}" }
                                }
                                if !is_everything {
                                    // Keep tab action buttons compact at the far right edge so clicking a
                                    // narrow/crowded tab's middle never accidentally opens the `⋯` menu.
                                    span { class: "tab-actions shrink-0 inline-flex items-center gap-0.5",
                                        // On the open tab, and on any other while the pointer is over it.
                                        button { class: if on { "tab-more-actions shrink-0 size-4 grid place-items-center rounded text-faint hover:text-fg hover:bg-card cursor-pointer leading-none" } else { "tab-more-actions shrink-0 size-4 hidden group-hover:grid place-items-center rounded text-faint hover:text-fg hover:bg-card cursor-pointer leading-none" },
                                            title: "Add folder, edit, rename, close, delete",
                                            onclick: {
                                                let (id, pid) = (t.id.clone(), t.project.clone());
                                                move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    let c = e.client_coordinates();
                                                    tab_menu.set(Some((c.x / zoom - 8.0, c.y / zoom + 12.0, id.clone(), pid.clone())));
                                                }
                                            },
                                            "⋯"
                                        }
                                        button { class: "tab-close shrink-0 size-4 grid place-items-center rounded text-faint hover:text-fg hover:bg-card cursor-pointer leading-none",
                                            title: "Close the tab (the project stays; + opens it again)",
                                            onclick: {
                                                let id = t.id.clone();
                                                move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    let pf = crate::agents::on_untracked(wire::devflags::PROJECT_FIRST_WORKSPACES);
                                                    let mut wm = ws_sig.write();
                                                    wm.tabs.retain(|x| x.id != id);
                                                    let fixed = ws::normalised_for(wm.clone(), pf);
                                                    *wm = fixed;
                                                }
                                            },
                                            "×"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
            if let Some((x, y, tid, pid)) = tab_menu() {
                div { class: "fixed inset-0 z-30", onclick: move |_| tab_menu.set(None), oncontextmenu: move |e| { e.prevent_default(); tab_menu.set(None); } }
                super::chat_actions::MenuBox { class: "tab-menu chat-menu fixed z-40 min-w-[200px] rounded-[10px] border border-line2 bg-panel p-1.5 shadow-xl outline-none", style: "left: {x}px; top: {y}px", focus: true,
                    onkeydown: move |e: KeyboardEvent| {
                        if e.key() == Key::Escape {
                            e.prevent_default();
                            e.stop_propagation();
                            tab_menu.set(None);
                        }
                    },
                    {
                        let p1 = pid.clone();
                        rsx! {
                            div { class: "menu-item px-2.5 py-1.5 rounded-[7px] text-fg text-[12.5px] cursor-pointer hover:bg-raised",
                                onclick: move |_| { tab_menu.set(None); on_intent.call(ChatIntent::AddFolder { project: Some(p1.clone()) }); },
                                "Add folder…"
                            }
                        }
                    }
                    if let Some(p) = pid.clone() {
                        {
                            let (p2, p3) = (p.clone(), p.clone());
                            let id = tid.clone();
                            rsx! {
                                div { class: "menu-item px-2.5 py-1.5 rounded-[7px] text-fg text-[12.5px] cursor-pointer hover:bg-raised",
                                    onclick: move |_| { tab_menu.set(None); on_edit.call(Some(p2.clone())); }, "Edit project…" }
                                div { class: "menu-item px-2.5 py-1.5 rounded-[7px] text-fg text-[12.5px] cursor-pointer hover:bg-raised",
                                    onclick: move |_| { tab_menu.set(None); on_edit.call(Some(p3.clone())); }, "Rename" }
                                {
                                    // Safe-Share: the mark belongs to the project, so every window knows it at once.
                                    let private = w.projects.iter().any(|x| x.id == p && x.private);
                                    let p4 = p.clone();
                                    rsx! {
                                        div { class: "menu-item mark-private px-2.5 py-1.5 rounded-[7px] text-fg text-[12.5px] cursor-pointer hover:bg-raised",
                                            "data-private": if private { "yes" } else { "no" },
                                            title: "A private project is absent in a window with Privacy mode on",
                                            onclick: move |_| { tab_menu.set(None); on_intent.call(ChatIntent::SetPrivate { id: p4.clone(), private: !private }); },
                                            if private { "Unmark private" } else { "Mark private" }
                                        }
                                    }
                                }
                                div { class: "menu-item px-2.5 py-1.5 rounded-[7px] text-fg text-[12.5px] cursor-pointer hover:bg-raised",
                                    onclick: move |_| {
                                        tab_menu.set(None);
                                        let pf = crate::agents::on_untracked(wire::devflags::PROJECT_FIRST_WORKSPACES);
                                        let mut wm = ws_sig.write();
                                        wm.tabs.retain(|x| x.id != id);
                                        let fixed = ws::normalised_for(wm.clone(), pf);
                                        *wm = fixed;
                                    },
                                    "Close tab"
                                }
                                div { class: "my-1 h-px bg-line" }
                                div { class: "menu-item delete-project-item px-2.5 py-1.5 rounded-[7px] text-red text-[12.5px] cursor-pointer hover:bg-raised",
                                    onclick: move |_| { tab_menu.set(None); on_intent.call(ChatIntent::DeleteProject { id: p.clone(), confirmed: false, stop_services: false }); },
                                    "Delete project…"
                                }
                            }
                        }
                    }
                }
            }
            if !hidden.is_empty() {
                div { class: "relative shrink-0",
                    button { class: if two_strip { "tab-more h-[26px] px-2 inline-flex items-center gap-1 rounded-[7px] text-muted text-[12px] cursor-pointer hover:text-fg hover:bg-raised" } else { "tab-more h-[30px] px-2 inline-flex items-center gap-1 rounded-[8px] text-muted text-[12.5px] cursor-pointer hover:text-fg hover:bg-raised" },
                        title: "More tabs",
                        "data-hidden": "{hidden.len()}",
                        onclick: move |_| more.toggle(),
                        "»"
                        span { class: "text-faint text-[11px]", "{hidden.len()}" }
                    }
                    if more() {
                        div { class: "fixed inset-0 z-30", onclick: move |_| more.set(false) }
                        super::chat_actions::MenuBox { dialog: "tab-more", class: if two_strip { "tab-more-menu absolute top-[30px] right-0 z-40 min-w-[240px] max-w-[360px] max-h-[calc(100vh-84px)] overflow-y-auto rounded-[9px] border border-line2 bg-panel p-1 shadow-[0_12px_30px_rgba(0,0,0,.5)]" } else { "tab-more-menu absolute top-[34px] left-0 z-40 min-w-[240px] max-w-[360px] max-h-[calc(100vh-64px)] overflow-y-auto rounded-[9px] border border-line2 bg-panel p-1 shadow-[0_12px_30px_rgba(0,0,0,.5)]" },
                            div { class: "sticky top-0 z-10 bg-panel flex items-center px-2.5 pt-1 pb-0.5 text-faint text-[10.5px] font-bold tracking-[.12em] uppercase",
                                "More tabs"
                                super::chat_actions::CloseX { on_close: move |_| more.set(false), show_key: false, push: String::new() }
                            }
                            for &i in hidden.iter() {
                                {
                                    let t = w.tabs[i].clone();
                                    let name = project_of(&w, &t).map(|p| p.name.clone()).unwrap_or_else(|| "Everything".into());
                                    let id = t.id.clone();
                                    let key = if i < 9 { format!("Ctrl Alt {}", i + 1) } else { String::new() };
                                    rsx! {
                                        div { key: "{t.id}", class: "tab-more-item menu-item flex items-center gap-2 h-8 px-2.5 whitespace-nowrap rounded-[7px] text-fg text-[12.5px] cursor-pointer hover:bg-raised",
                                            "data-tab": "{t.id}",
                                            onclick: move |_| { more.set(false); ws_sig.write().active = id.clone(); },
                                            span { class: "text-muted flex", Glyph { name: "layers" } }
                                            span { class: "menu-label", title: "{name}", "{name}" }
                                            if !key.is_empty() { span { class: "kbd", "{key}" } }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            div { class: "relative shrink-0",
                button { class: if two_strip { "tab-plus size-[26px] grid place-items-center rounded-[7px] text-muted text-[15px] cursor-pointer hover:text-fg hover:bg-raised" } else { "tab-plus size-[30px] grid place-items-center rounded-[8px] text-muted text-[15px] cursor-pointer hover:text-fg hover:bg-raised" },
                    title: "Open a project, or make a new one",
                    onclick: move |_| plus.toggle(),
                    "+"
                }
                if plus() {
                    div { class: "fixed inset-0 z-30", onclick: move |_| plus.set(false) }
                    super::chat_actions::MenuBox { onkeydown: move |e: KeyboardEvent| if e.key() == Key::Escape { e.stop_propagation(); plus.set(false) }, class: if two_strip && !hidden.is_empty() { "tab-plus-menu absolute top-[30px] right-0 z-40 min-w-[220px] max-w-[360px] rounded-[9px] border border-line2 bg-panel p-1 shadow-[0_12px_30px_rgba(0,0,0,.5)]" } else if two_strip { "tab-plus-menu absolute top-[30px] left-0 z-40 min-w-[220px] max-w-[360px] rounded-[9px] border border-line2 bg-panel p-1 shadow-[0_12px_30px_rgba(0,0,0,.5)]" } else { "tab-plus-menu absolute top-[34px] left-0 z-40 min-w-[220px] max-w-[360px] rounded-[9px] border border-line2 bg-panel p-1 shadow-[0_12px_30px_rgba(0,0,0,.5)]" },
                        for p in closed_projects.iter() {
                            {
                                let pid = p.id.clone();
                                rsx! {
                                    div { key: "{p.id}", class: "menu-item flex items-center gap-2 h-8 px-2.5 rounded-[7px] text-fg text-[12.5px] cursor-pointer hover:bg-raised focus:bg-raised outline-none",
                                        "data-project": "{p.id}", title: "{p.name}",
                                        tabindex: "0",
                                        onkeydown: { let pid = pid.clone(); move |e: KeyboardEvent| if e.key() == Key::Enter || e.key() == Key::Character(" ".into()) {
                                            e.prevent_default();
                                            plus.set(false);
                                            let pane = ws::new_id("pane");
                                            let tab = WorkspaceTab { id: ws::new_id("tab"), project: Some(pid.clone()), layout: Layout::Pane { id: pane.clone(), session: None, widget: None, locked: false }, focused: pane, floats: vec![] };
                                            let mut wm = ws_sig.write();
                                            wm.active = tab.id.clone();
                                            wm.tabs.push(tab);
                                        } },
                                        onclick: move |_| {
                                            plus.set(false);
                                            let pane = ws::new_id("pane");
                                            let tab = WorkspaceTab { id: ws::new_id("tab"), project: Some(pid.clone()), layout: Layout::Pane { id: pane.clone(), session: None, widget: None, locked: false }, focused: pane, floats: vec![] };
                                            let mut wm = ws_sig.write();
                                            wm.active = tab.id.clone();
                                            wm.tabs.push(tab);
                                        },
                                        span { class: "text-muted flex", Glyph { name: "layers" } }
                                        span { class: "menu-label", "{p.name}" }
                                        span { class: "plus-folders shrink-0 text-faint text-[11px]", {crate::copies::count_words(p.folders.len() as u32, "folder")} }
                                    }
                                }
                            }
                        }
                        div { class: "menu-item new-project flex items-center gap-2 h-8 px-2.5 rounded-[7px] text-blue text-[12.5px] cursor-pointer hover:bg-raised focus:bg-raised outline-none",
                            tabindex: "0",
                            // Opened from the keyboard, the menu's first way in is here.
                            onmounted: move |e| async move { let _ = e.set_focus(true).await; },
                            onkeydown: move |e: KeyboardEvent| if e.key() == Key::Enter || e.key() == Key::Character(" ".into()) { e.prevent_default(); plus.set(false); on_edit.call(None) },
                            onclick: move |_| { plus.set(false); on_edit.call(None) },
                            "+ New project…"
                        }
                    }
                }
            }
      }
    }
}

// ---------------------------------------------------------------------------------------------
// The project editor (frame b)
// ---------------------------------------------------------------------------------------------

#[component]
pub fn ProjectEditor(
    /// The project being edited; `None` makes a new one.
    project: Option<Project>,
    /// Folders the host knows (for their names and branches).
    known: Vec<Folder>,
    registry: ReadSignal<wire::Registry>,
    dirs: ReadSignal<Option<wire::DirListing>>,
    on_intent: EventHandler<ChatIntent>,
    on_save: EventHandler<Project>,
    on_close: EventHandler<()>,
) -> Element {
    // Safe-Share: a window that is on shows the name as it draws it, and saves it only when changed.
    let real_name = project.as_ref().map(|p| p.name.clone()).unwrap_or_default();
    let shown_name = use_hook(|| crate::safeshare::m(&real_name));
    let mut name = use_signal(|| shown_name.clone());
    let mut folders = use_signal(|| project.as_ref().map(|p| p.folders.clone()).unwrap_or_default());
    let mut private = use_signal(|| project.as_ref().is_some_and(|p| p.private));
    let mut adding = use_signal(|| false);
    let _empty_reg = use_signal(wire::Registry::default);
    let id = project.as_ref().map(|p| p.id.clone()).unwrap_or_else(|| ws::new_id("project"));
    let base = project.clone().unwrap_or_default();
    let editing = project.is_some();
    let save = {
        let id = id.clone();
        move || {
            let n = name.peek().trim().to_owned();
            if n.is_empty() {
                return;
            }
            let n = if n == shown_name.trim() { real_name.clone() } else { n };
            // A folder added here brings no chat in (P6); one taken off takes its chats off the list,
            // which the host does (P3a). The list itself is not the editor's to change.
            let f = folders.peek().clone();
            on_save.call(Project { id: id.clone(), name: n, folders: f, chats: base.chats.clone(), review: base.review.clone(), ports: base.ports.clone(), private: *private.peek() });
        }
    };
    let save2 = save.clone();
    rsx! {
        div { class: "fixed inset-0 bg-bg/70 grid place-items-center z-30", onclick: move |_| on_close.call(()),
            div { "data-dialog": "project-editor", class: "project-editor w-[520px] max-w-[calc(100%-40px)] rounded-[14px] border border-line2 bg-panel shadow-[0_24px_60px_rgba(0,0,0,.55)]",
                onclick: move |e| e.stop_propagation(),
                onkeydown: move |e| if e.key() == Key::Escape { e.stop_propagation(); on_close.call(()) },
                div { class: "h-[50px] flex items-center px-[18px] border-b border-line",
                    span { class: "text-fg-strong font-semibold text-[15px]", "Project" }
                    super::chat_actions::CloseX { on_close: move |_| on_close.call(()) }
                }
                div { class: "p-[18px] flex flex-col gap-3",
                    div { class: "text-muted text-[11.5px] font-semibold", "Name" }
                    input { class: "project-name h-9 px-3 rounded-[8px] border border-blue bg-bg text-fg-strong outline-none",
                        value: "{name}", placeholder: "Pioneer",
                        // `autofocus` only acts on page load; the editor opens later, so focus it here.
                        onmounted: move |e| async move { let _ = e.set_focus(true).await; },
                        oninput: move |e| name.set(e.value()),
                        onkeydown: move |e: KeyboardEvent| if e.key() == Key::Enter { save2() },
                    }
                    div { class: "text-muted text-[11.5px] font-semibold pt-1", "Folders" }
                    for f in folders.read().iter() {
                        {
                            let k = known.iter().find(|k| &k.path == f).cloned().unwrap_or_else(|| Folder {
                                path: f.clone(), name: f.rsplit('/').next().unwrap_or(f).to_owned(), display: f.clone(), branch: None });
                            let p = f.clone();
                            rsx! {
                                div { key: "{f}", class: "project-folder flex items-center gap-2.5 px-3 py-2 rounded-[9px] border border-line2 bg-bg",
                                    span { class: "text-muted", FolderIcon {} }
                                    div { class: "min-w-0 flex-1",
                                        div { class: "text-fg-strong font-semibold text-[13px]", "{k.name}" }
                                        div { class: "font-mono text-faint text-[11px] truncate", "{k.display}" }
                                    }
                                    if let Some(b) = &k.branch {
                                        span { class: "shrink-0 inline-flex items-center gap-1 text-muted text-[11.5px]", BranchIcon { size: 12 } "{b}" }
                                    }
                                    button { class: "remove-folder shrink-0 text-faint hover:text-red cursor-pointer px-1", title: "Take it out of this project",
                                        onclick: move |_| folders.write().retain(|x| *x != p), "×" }
                                }
                            }
                        }
                    }
                    // Safe-Share: a private project is absent in a window that is on.
                    button { class: "project-private flex items-center gap-2.5 px-3 py-2 rounded-[9px] border border-line2 bg-bg text-left cursor-pointer hover:border-blue/60",
                        "data-on": if private() { "yes" } else { "no" },
                        onclick: move |_| private.toggle(),
                        span { class: if private() { "relative w-[30px] h-[17px] rounded-full bg-purple shrink-0" } else { "relative w-[30px] h-[17px] rounded-full bg-line2 shrink-0" },
                            span { class: if private() { "absolute top-[2px] left-[15px] size-[13px] rounded-full bg-fg-strong" } else { "absolute top-[2px] left-[2px] size-[13px] rounded-full bg-fg-dim" } }
                        }
                        span { class: "flex flex-col",
                            span { class: "text-fg-strong text-[12.5px] font-semibold", "Private" }
                            span { class: "text-faint text-[11.5px]", "absent in a window with Privacy mode on: its tab, folders, chats, mail and services" }
                        }
                    }
                    if adding() {
                        {
                            let reg = registry;
                            rsx! {
                                div { class: "rounded-[9px] border border-line2",
                                    FolderBrowser { registry: reg, dirs, on_intent,
                                        on_pick: move |p: String| { adding.set(false); if !folders.peek().contains(&p) { folders.write().push(p); } } }
                                }
                            }
                        }
                    } else {
                        button { class: "add-folder h-9 rounded-[9px] border border-dashed border-line2 text-blue text-[12.5px] cursor-pointer hover:border-blue",
                            onclick: move |_| adding.set(true), "+ Add folder" }
                    }
                    div { class: "flex justify-end gap-2 pt-1",
                        if editing {
                            button { class: "project-delete mr-auto h-8 px-3.5 rounded-[8px] border border-line2 bg-card text-red cursor-pointer hover:border-red",
                                title: "Delete this project: its chats and folders stay",
                                onclick: {
                                    let id = id.clone();
                                    move |_| on_intent.call(ChatIntent::DeleteProject { id: id.clone(), confirmed: false, stop_services: false })
                                },
                                "Delete project…"
                            }
                        }
                        button { class: "h-8 px-3.5 rounded-[8px] border border-line2 bg-card text-fg cursor-pointer", onclick: move |_| on_close.call(()), "Cancel" }
                        button { class: "project-save h-8 px-3.5 rounded-[8px] bg-blue text-bg font-semibold cursor-pointer", onclick: move |_| save(), "Save" }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Panes
// ---------------------------------------------------------------------------------------------

/// Viewport anchor for a pane's top-level overlay menu (CSS px after CSS `zoom`).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum MenuAnchor {
    /// Right-click at pointer coordinates: `left: x; top: y`.
    Point { x: f64, y: f64 },
    /// Left-aligned just below a trigger (folder pill): `left: left; top: top`.
    BelowLeft { left: f64, top: f64 },
    /// Right-aligned just below a trigger (`⋯` button — zero width-guess flash): `right: right; top: top`.
    BelowRight { right: f64, top: f64 },
}

impl MenuAnchor {
    pub fn style(self) -> String {
        match self {
            Self::Point { x, y } => format!("left: {x}px; top: {y}px;"),
            Self::BelowLeft { left, top } => format!("left: {left}px; top: {top}px;"),
            Self::BelowRight { right, top } => format!("right: {right}px; top: {top}px;"),
        }
    }
}

fn safe_zoom(z: f64) -> f64 {
    if z.is_finite() && z > 0.0 { z } else { 1.0 }
}

fn anchor_point(client_x: f64, client_y: f64, zoom: f64) -> MenuAnchor {
    let z = safe_zoom(zoom);
    MenuAnchor::Point { x: client_x / z, y: client_y / z }
}

fn anchor_below_left(rect_left: f64, rect_bottom: f64, zoom: f64) -> MenuAnchor {
    let z = safe_zoom(zoom);
    MenuAnchor::BelowLeft { left: rect_left / z, top: (rect_bottom + 4.0) / z }
}

fn anchor_below_right(vw: f64, rect_right: f64, rect_bottom: f64, zoom: f64) -> MenuAnchor {
    let z = safe_zoom(zoom);
    MenuAnchor::BelowRight { right: ((vw - rect_right) / z).max(0.0), top: (rect_bottom + 4.0) / z }
}

fn below_left_for_element(el: &Option<web_sys::Element>, fallback_zoom: f64) -> MenuAnchor {
    if let Some(el) = el.as_ref() {
        let r = el.get_bounding_client_rect();
        return anchor_below_left(r.left(), r.bottom(), fallback_zoom);
    }
    anchor_below_left(40.0, 40.0, fallback_zoom)
}

fn below_right_for_element(el: &Option<web_sys::Element>, fallback_zoom: f64) -> MenuAnchor {
    let vw = web_sys::window().and_then(|w| w.inner_width().ok()).and_then(|v| v.as_f64()).unwrap_or(0.0);
    if let Some(el) = el.as_ref() {
        let r = el.get_bounding_client_rect();
        return anchor_below_right(vw, r.right(), r.bottom(), fallback_zoom);
    }
    anchor_below_right(vw, vw, 40.0, fallback_zoom)
}

fn below_left_for_pane_header(pane: &str, fallback: MenuAnchor) -> MenuAnchor {
    let header = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.query_selector(&format!(".pane[data-pane='{pane}'] .pane-header")).ok().flatten());
    if let Some(el) = header {
        let r = el.get_bounding_client_rect();
        let z = crate::prefs::ui_zoom();
        return anchor_below_left(r.left() + 40.0 * z, r.bottom(), z);
    }
    fallback
}

/// Which pane trigger opened the top-level menu overlay.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PaneMenuKind {
    More,
    FolderPill,
    Context,
}

/// Strictly pure-data descriptor for the active pane/folder/context menu rendered at the top of
/// `TabPanes` outside all `@container` `.pane` stacking contexts (zero child closures stored here).
#[derive(Clone, PartialEq)]
pub struct OpenPaneMenu {
    pub open_id: u64,
    pub tab_id: String,
    pub pane: String,
    pub session: Option<String>,
    pub kind_id: &'static str,
    pub folder: String,
    pub branch: Option<String>,
    pub has_widget: bool,
    pub source: PaneMenuKind,
    pub anchor: MenuAnchor,
    pub items: Vec<super::chat_actions::MenuItem>,
    pub title: Option<(String, String)>,
    pub footer: Option<String>,
    /// Folder-pill items so choosing `Folder` from a crunched `⋯` menu opens the folder menu directly.
    pub pill_items: Vec<super::chat_actions::MenuItem>,
}

/// Pure-data request for pane-local header dialogs/menus (`MailNew` modal or `Branch` menu).
#[derive(Clone, PartialEq, Debug)]
struct PaneHeaderSignal {
    seq: u64,
    pane: String,
    act: super::chat_actions::HeaderAct,
}

#[derive(Clone, Copy)]
struct PaneMenuOverlayCtx {
    open: Signal<Option<OpenPaneMenu>>,
    next_id: Signal<u64>,
    header_req: Signal<Option<PaneHeaderSignal>>,
}

impl PaneMenuOverlayCtx {
    fn next_open_id(mut self) -> u64 {
        let id = *self.next_id.peek() + 1;
        self.next_id.set(id);
        id
    }

    fn toggle_or_open(mut self, menu: OpenPaneMenu) {
        let same = self.open.peek().as_ref().is_some_and(|cur| {
            cur.pane == menu.pane && cur.source == menu.source && menu.source != PaneMenuKind::Context
        });
        if same {
            self.open.set(None);
        } else {
            self.open.set(Some(menu));
        }
    }
}

/// Every tab's panes: choosing another tab never discards a pane. Each tab's panes
/// are drawn in a layer of their own, keyed by the tab, all stacked in the one place; only the open
/// tab's layer is shown and takes input. Coming back to a tab shows each pane as it was left: a
/// viewer's values, a web page not loaded again and at its scroll, a chat's scroll, the message box.
#[component]
pub fn TabPanes(#[props(default)] on_new_project: Option<EventHandler<()>>) -> Element {
    let ctx = use_context::<PaneCtx>();
    let mut ws_sig = ctx.ws;
    let mut overlay_open = use_signal(|| None::<OpenPaneMenu>);
    let overlay_seq = use_signal(|| 0u64);
    let mut header_req = use_signal(|| None::<PaneHeaderSignal>);
    let overlay_ctx = use_context_provider(|| PaneMenuOverlayCtx {
        open: overlay_open,
        next_id: overlay_seq,
        header_req,
    });
    // Auto-close any open pane overlay menu if the active tab switches or its pane disappears.
    use_effect(move || {
        let w = ws_sig.read();
        let stale = match active(&w) {
            None => overlay_open.peek().is_some(),
            Some(tab) => overlay_open.peek().as_ref().is_some_and(|m| {
                tab.id != m.tab_id || !ws::panes(tab).iter().any(|(id, _)| *id == m.pane)
            }),
        };
        if stale {
            overlay_open.set(None);
        }
    });
    // Prune closed tabs and closed panes across all tabs whenever a display adapter is active.
    let display_host_tp = try_consume_context::<crate::features::display_host::DisplayMountHost>();
    use_effect(move || {
        let Some(ref dh) = display_host_tp else {
            return;
        };
        if dh.active_adapter_reactive().is_none() {
            return;
        }
        let w = ws_sig.read();
        let live_tabs: HashMap<String, Vec<String>> = w
            .tabs
            .iter()
            .map(|t| (t.id.clone(), ws::panes(t).into_iter().map(|(pid, _)| pid).collect()))
            .collect();
        dh.reconcile_tabs(&live_tabs);
    });
    // Only the tab ids and the open one: a change inside a tab is that tab's layer's alone.
    let tabs = use_memo(move || {
        let w = ws_sig.read();
        // Safe-Share: a private project's tab draws nothing in a window that is on.
        let ids: Vec<String> = w
            .tabs
            .iter()
            .filter(|t| !crate::safeshare::project_absent(t.project.as_deref()))
            .map(|t| t.id.clone())
            .collect();
        let open = active(&w).map(|t| t.id.clone()).unwrap_or_default();
        (ids, open)
    });
    let (ids, open) = tabs();
    let project_first = crate::agents::on(wire::devflags::PROJECT_FIRST_WORKSPACES);
    let show_start_screen = project_first && open.is_empty();
    let on_intent = ctx.on_intent;
    let mut choosing_for = ctx.choosing_for;
    let mut renaming = ctx.renaming;
    rsx! {
        div { class: "tab-stack relative flex-1 flex flex-col min-w-0 min-h-0",
            if show_start_screen {
                div { class: "start-with-project flex-1 flex flex-col items-center justify-center gap-3 px-6 text-center bg-bg",
                    div { class: "size-11 rounded-[12px] border border-line2 bg-card grid place-items-center text-blue",
                        Glyph { name: "layers" }
                    }
                    div { class: "text-fg-strong text-[16px] font-semibold", "Start with a Project" }
                    div { class: "max-w-[360px] text-faint text-[12.5px] leading-relaxed",
                        "Create a Project to organize your folders, chats, and workspace splits."
                    }
                    if let Some(cb) = on_new_project {
                        button {
                            r#type: "button",
                            class: "start-with-project-btn mt-1 h-8 px-3.5 rounded-[8px] bg-blue text-accent-ink font-semibold text-[12.5px] cursor-pointer hover:brightness-110",
                            onclick: move |_| cb.call(()),
                            "+ New Project"
                        }
                    }
                }
            }
            for id in ids.into_iter() {
                TabLayer { key: "{id}", open: id == open, tab: id.clone() }
            }
            // Top-level pane menu overlay rendered outside and after every `@container` `.pane` and float
            // stacking context (`<= z-29`) so split-pane context/header/folder menus are never clipped behind
            // later sibling panes. Preserves `div.fixed.inset-0.z-30` backdrop + `fixed z-40` MenuBox.
            if let Some(menu) = overlay_open() {
                {
                    let m_intent = menu.clone();
                    let m_rename = menu.clone();
                    let m_header = menu.clone();
                    rsx! {
                        ActionMenu {
                            key: "{menu.open_id}",
                            items: menu.items.clone(),
                            fixed: true,
                            style: Some(menu.anchor.style()),
                            pane: Some(menu.pane.clone()),
                            title: menu.title.clone(),
                            footer: menu.footer.clone(),
                            on_intent: move |i: ChatIntent| {
                                if m_intent.source == PaneMenuKind::FolderPill && matches!(i, ChatIntent::NewChatIn { .. }) {
                                    if let Some(tab) = active_mut(&mut ws_sig.write()) {
                                        tab.focused = m_intent.pane.clone();
                                    }
                                    let mine = active(&ws_sig.peek()).is_some_and(|t| ws::locked(t, &m_intent.pane));
                                    choosing_for.set(mine.then(|| m_intent.pane.clone()));
                                }
                                on_intent.call(i);
                            },
                            on_rename: move |_| {
                                if m_rename.kind_id == "chat" {
                                    if let Some(s) = m_rename.session.clone() {
                                        renaming.set(Some((SessionId::new(s), false)));
                                    }
                                }
                            },
                            on_header: move |a: super::chat_actions::HeaderAct| {
                                use super::chat_actions::HeaderAct;
                                match a {
                                    HeaderAct::Shows => {}
                                    HeaderAct::MailView => {
                                        if let Some(m) = try_consume_context::<super::mail::MailCtx>() {
                                            let mut views = m.views;
                                            let mut v = views.write();
                                            if !v.remove(&m_header.pane) {
                                                v.insert(m_header.pane.clone());
                                            }
                                        }
                                    }
                                    HeaderAct::MailNew | HeaderAct::Branch => {
                                        let seq = header_req.peek().as_ref().map(|r| r.seq).unwrap_or(0) + 1;
                                        header_req.set(Some(PaneHeaderSignal {
                                            seq,
                                            pane: m_header.pane.clone(),
                                            act: a,
                                        }));
                                    }
                                    HeaderAct::Folder => {
                                        if m_header.folder.is_empty() || m_header.folder == wire::PROJECT_FOLDERS {
                                            if m_header.has_widget {
                                                on_intent.call(ChatIntent::ChooseFolder { pane: m_header.pane.clone() });
                                            }
                                        } else {
                                            let open_id = overlay_ctx.next_open_id();
                                            let anchor = below_left_for_pane_header(&m_header.pane, m_header.anchor);
                                            let title = Some((
                                                super::widgets::folder_name(&m_header.folder),
                                                m_header.branch.clone().unwrap_or_default(),
                                            ));
                                            overlay_open.set(Some(OpenPaneMenu {
                                                open_id,
                                                tab_id: m_header.tab_id.clone(),
                                                pane: m_header.pane.clone(),
                                                session: m_header.session.clone(),
                                                kind_id: m_header.kind_id,
                                                folder: m_header.folder.clone(),
                                                branch: m_header.branch.clone(),
                                                has_widget: m_header.has_widget,
                                                source: PaneMenuKind::FolderPill,
                                                anchor,
                                                items: m_header.pill_items.clone(),
                                                title,
                                                footer: None,
                                                pill_items: m_header.pill_items.clone(),
                                            }));
                                        }
                                    }
                                }
                            },
                            on_close: move |_| overlay_open.set(None),
                        }
                    }
                }
            }
        }
    }
}

/// Reactive visibility of the enclosing workspace tab layer so descendants (markdown rows, lazy
/// log loading) can pause expensive work while their tab is hidden and flush immediately on open.
#[derive(Clone, Copy)]
pub struct TabOpen(pub Signal<bool>);

/// One tab's layer. Hidden, it stays in the DOM with its outer box laid out (`visibility: hidden`,
/// `content-visibility: hidden`, `contain: layout style paint`), skipping descendant style/layout/
/// paint while keeping iframes alive and scroll positions intact, out of the pointer's and keyboard's
/// way (`inert`). The element that had the focus in it has it again when the tab is chosen again.
#[component]
fn TabLayer(tab: String, open: bool) -> Element {
    let mut tab_open = use_signal(|| open);
    use_effect(use_reactive!(|open| {
        if *tab_open.peek() != open {
            tab_open.set(open);
        }
    }));
    use_context_provider(|| TabOpen(tab_open));
    let last_focus: Rc<RefCell<Option<web_sys::Element>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let layer: Rc<RefCell<Option<web_sys::Element>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let (lf_in, lf_back, layer_m) = (last_focus.clone(), last_focus.clone(), layer.clone());
    let was_open: Rc<RefCell<bool>> = use_hook(|| Rc::new(RefCell::new(open)));
    use_effect(use_reactive!(|open| {
        let before = std::mem::replace(&mut *was_open.borrow_mut(), open);
        if !open || before {
            return;
        }
        // Chosen again: the focus goes back where it was in this tab, unless a text field outside the
        // tabs took it. After this turn's changes are on the page (the layer is no longer inert).
        let (lf_back, layer) = (lf_back.clone(), layer.clone());
        spawn(async move {
            crate::clock::sleep_ms(0).await;
            use wasm_bindgen::JsCast;
            let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
            // Taken: a text field outside the tab's panes has it (the list's search, a dialog's box). The
            // page itself, where the click on the tab left it, has not.
            let taken = doc.active_element().is_some_and(|a| {
                let t = a.tag_name();
                (t == "INPUT" || t == "TEXTAREA" || t == "SELECT" || a.get_attribute("contenteditable").is_some_and(|v| v != "false"))
                    && a.closest(".tab-layer").ok().flatten().is_none()
            });
            let el = lf_back.borrow().clone();
            let inside = |e: &web_sys::Element| layer.borrow().as_ref().is_some_and(|l| l.contains(Some(e.unchecked_ref())));
            if let Some(e) = el.filter(|e| e.is_connected() && inside(e)) {
                if !taken {
                    if let Some(h) = e.dyn_ref::<web_sys::HtmlElement>() {
                        let opts = web_sys::FocusOptions::new();
                        opts.set_prevent_scroll(true);
                        let _ = h.focus_with_options(&opts);
                    }
                }
            }
        });
    }));
    rsx! {
        div { class: "tab-layer absolute inset-0 flex flex-col min-w-0 min-h-0",
            "data-tab": "{tab}",
            "data-tab-open": if open { "yes" } else { "no" },
            // No z-index: a layer makes no stacking context of its own, so a pane's menus sit over the page as before.
            // Both values written each time (an empty style leaves the hidden one in place).
            style: if open {
                "visibility: visible; content-visibility: visible; pointer-events: auto"
            } else {
                "visibility: hidden; content-visibility: hidden; contain: layout style paint; pointer-events: none"
            },
            "inert": if open { None } else { Some("") },
            "aria-hidden": if open { None } else { Some("true") },
            onmounted: move |e: MountedEvent| { *layer_m.borrow_mut() = e.data().downcast::<web_sys::Element>().cloned(); },
            onfocusin: move |_| {
                if let Some(t) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.active_element()) {
                    *lf_in.borrow_mut() = Some(t);
                }
            },
            PaneArea { tab: tab.clone(), open }
        }
    }
}

/// Exact linear leaf equations `(f_w, c_w, f_h, c_h)` matching `place()` below.
fn leaf_equations(
    l: &wire::Layout,
    fw: f64,
    cw: f64,
    fh: f64,
    ch: f64,
    out: &mut Vec<(f64, f64, f64, f64)>,
) {
    match l {
        wire::Layout::Pane { .. } => out.push((fw, cw, fh, ch)),
        wire::Layout::Split { dir, ratio, a, b } => {
            let p = (*ratio as f64).clamp(0.0, 1.0);
            if *dir == SplitDir::Row {
                leaf_equations(a, fw * p, cw * p - 2.0, fh, ch, out);
                leaf_equations(b, fw * (1.0 - p), cw * (1.0 - p) - 2.0, fh, ch, out);
            } else {
                leaf_equations(a, fw, cw, fh * p, ch * p - 2.0, out);
                leaf_equations(b, fw, cw, fh * (1.0 - p), ch * (1.0 - p) - 2.0, out);
            }
        }
    }
}

/// Build a read-only [`crate::features::display_host::LayoutSummary`] for `tab` inside `area`.
pub(crate) fn layout_summary_for(
    tab: &wire::WorkspaceTab,
    area: (f64, f64),
) -> crate::features::display_host::LayoutSummary {
    let mut leaves = Vec::new();
    leaf_equations(&tab.layout, 1.0, 0.0, 1.0, 0.0, &mut leaves);
    let full = Place { x: Lin::ZERO, y: Lin::ZERO, w: Lin::FULL, h: Lin::FULL };
    let mut shown = Vec::new();
    let mut divs = Vec::new();
    place(&tab.layout, full, &mut shown, &mut divs);
    let docked_pane_ids: Vec<String> = shown.iter().map(|(id, _, _, _)| id.clone()).collect();
    let mut tile_rects: Vec<(String, f64, f64, f64, f64)> = shown
        .iter()
        .map(|(id, _, _, at)| {
            (
                id.clone(),
                at.x.of(area.0),
                at.y.of(area.1),
                at.w.of(area.0).max(0.0),
                at.h.of(area.1).max(0.0),
            )
        })
        .collect();
    let mut floating_pane_ids = Vec::new();
    for f in &tab.floats {
        let at = if area.0 > 1.0 && area.1 > 1.0 {
            let (x, y, w, h) = ws::float_px(f, area.0, area.1);
            Place {
                x: Lin { f: 0.0, px: x },
                y: Lin { f: 0.0, px: y },
                w: Lin { f: 0.0, px: w },
                h: Lin { f: 0.0, px: h },
            }
        } else {
            Place {
                x: Lin { f: f.x, px: 0.0 },
                y: Lin { f: f.y, px: 0.0 },
                w: Lin { f: f.w, px: 0.0 },
                h: Lin { f: f.h, px: 0.0 },
            }
        };
        let inner = Place { x: at.x.px(1.0), y: at.y.px(1.0), w: at.w.px(-2.0), h: at.h.px(-2.0) };
        let mut ps = Vec::new();
        let mut ds = Vec::new();
        place(&f.layout, inner, &mut ps, &mut ds);
        for (id, _, _, pat) in ps {
            floating_pane_ids.push(id.clone());
            tile_rects.push((
                id,
                pat.x.of(area.0),
                pat.y.of(area.1),
                pat.w.of(area.0).max(0.0),
                pat.h.of(area.1).max(0.0),
            ));
        }
    }
    let mut pane_ids = Vec::with_capacity(docked_pane_ids.len() + floating_pane_ids.len());
    pane_ids.extend(docked_pane_ids.iter().cloned());
    pane_ids.extend(floating_pane_ids.iter().cloned());
    crate::features::display_host::LayoutSummary {
        tab_id: tab.id.clone(),
        pane_ids,
        docked_pane_ids,
        floating_pane_ids,
        focused_pane: tab.focused.clone(),
        squeezed: ws::squeezed(&tab.layout, area),
        leaves,
        tile_rects,
    }
}

fn short_session_tag(sid: &str) -> String {
    let clean: String = sid.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if clean.len() <= 4 {
        clean
    } else {
        clean[clean.len() - 4..].to_owned()
    }
}

fn preview_one_line(s: &str, max_chars: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        flat
    } else {
        let mut out: String = flat.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn latest_log_preview(log: crate::model::SessionLog) -> Option<String> {
    let rows = log.rows.read();
    for r in rows.iter().rev().take(12) {
        match &*r.read() {
            crate::model::Row::Agent { text } if !text.trim().is_empty() => {
                return Some(preview_one_line(text, 80));
            }
            crate::model::Row::User { text, .. } if !text.trim().is_empty() => {
                return Some(format!("You: {}", preview_one_line(text, 76)));
            }
            _ => {}
        }
    }
    None
}

/// Build a safe read-only [`crate::features::display_host::DisplayContextSnapshot`] so display
/// adapters never import core UI components or workspace internals.
pub(crate) fn build_display_snapshot(
    tab: &wire::WorkspaceTab,
    area_px: (f64, f64),
    scroll_px: (f64, f64),
    sessions: &wire::Sessions,
    log_index: &HashMap<SessionId, crate::model::SessionLog>,
    active_flag: Option<String>,
) -> crate::features::display_host::DisplayContextSnapshot {
    let summary = layout_summary_for(tab, area_px);
    let full = Place { x: Lin::ZERO, y: Lin::ZERO, w: Lin::FULL, h: Lin::FULL };
    let mut shown = Vec::new();
    let mut divs = Vec::new();
    place(&tab.layout, full, &mut shown, &mut divs);
    for f in &tab.floats {
        let mut fshown = Vec::new();
        let mut fdivs = Vec::new();
        place(&f.layout, full, &mut fshown, &mut fdivs);
        shown.extend(fshown);
    }
    let pane_count = shown.len();
    let panes = shown
        .into_iter()
        .enumerate()
        .map(|(idx, (pane_id, session, widget, _))| {
            let pane_index = idx + 1;
            if let Some(w) = widget {
                if crate::safeshare::absent(None, &[&w.folder]) {
                    return crate::features::display_host::DisplayPaneInfo {
                        pane_id: pane_id.clone(),
                        pane_index,
                        pane_count,
                        title: "Pane".to_owned(),
                        folder_name: String::new(),
                        branch: None,
                        provider_label: String::new(),
                        session_short_id: pane_id,
                        status_label: "Empty".to_owned(),
                        status_tone: "muted".to_owned(),
                        preview_line: "Double-click header or Alt+Click for 1:1 Focus".to_owned(),
                        is_widget: false,
                        is_empty: true,
                    };
                }
                let def = super::registry::def_of(w.kind.id());
                let base_title = def
                    .map(|d| d.name.to_owned())
                    .unwrap_or_else(|| w.kind.id().to_owned());
                let fp_status = crate::features::registered_feature_panes()
                    .iter()
                    .find(|p| p.id == w.kind.id())
                    .and_then(|p| (p.status)(&pane_id));
                let (title, preview_line) = match fp_status {
                    Some((suffix, line)) => {
                        let clean_suffix = crate::features::display_host::sanitize_feature_status(&suffix);
                        let clean_line = crate::features::display_host::sanitize_feature_status(&line);
                        let t = if clean_suffix.is_empty() {
                            base_title
                        } else {
                            format!("{base_title} · {clean_suffix}")
                        };
                        let p = if clean_line.is_empty() {
                            "Double-click header or Alt+Click for 1:1 Focus".to_owned()
                        } else {
                            clean_line
                        };
                        (t, p)
                    }
                    None => (base_title, "Double-click header or Alt+Click for 1:1 Focus".to_owned()),
                };
                let folder_name = crate::safeshare::name(
                    &w.folder,
                    &super::widgets::folder_name(&w.folder),
                    false,
                );
                return crate::features::display_host::DisplayPaneInfo {
                    pane_id: pane_id.clone(),
                    pane_index,
                    pane_count,
                    title,
                    folder_name,
                    branch: None,
                    provider_label: "View".to_owned(),
                    session_short_id: pane_id,
                    status_label: "View".to_owned(),
                    status_tone: "neutral".to_owned(),
                    preview_line,
                    is_widget: true,
                    is_empty: false,
                };
            }
            if let Some(sid_str) = session {
                let sid = SessionId::new(sid_str.clone());
                let short_id = short_session_tag(&sid_str);
                if let Some(log) = log_index.get(&sid).copied() {
                    let entry = log.entry.read().clone();
                    if crate::safeshare::absent(Some(&entry.session_id.0), &[&entry.folder.path]) {
                        return crate::features::display_host::DisplayPaneInfo {
                            pane_id: pane_id.clone(),
                            pane_index,
                            pane_count,
                            title: "Pane".to_owned(),
                            folder_name: String::new(),
                            branch: None,
                            provider_label: String::new(),
                            session_short_id: pane_id,
                            status_label: "Empty".to_owned(),
                            status_tone: "muted".to_owned(),
                            preview_line: "Double-click header or Alt+Click for 1:1 Focus".to_owned(),
                            is_widget: false,
                            is_empty: true,
                        };
                    }
                    let title = crate::safeshare::m(&entry.shown_name());
                    let raw_folder = if entry.folder.name.is_empty() {
                        super::widgets::folder_name(&entry.folder.path)
                    } else {
                        entry.folder.name.clone()
                    };
                    let folder_name = crate::safeshare::name(&entry.folder.path, &raw_folder, false);
                    let branch = entry
                        .folder
                        .branch
                        .clone()
                        .filter(|b| !b.is_empty())
                        .map(|b| crate::safeshare::m(&b));
                    let provider_label = crate::agents::who(entry.kind, entry.agent.0.as_ref()).to_owned();
                    let draft_text = log.draft.read().text.trim().to_owned();
                    let (status_label, status_tone) = match entry.state {
                        SessionState::WaitingOnYou => ("Needs approval", "yellow"),
                        SessionState::Working | SessionState::Starting => ("Streaming", "blue"),
                        SessionState::Closed => ("Shut down", "muted"),
                        _ if !draft_text.is_empty() => ("Unsent draft", "purple"),
                        _ => ("Ready", "green"),
                    };
                    let preview_line = if !draft_text.is_empty() {
                        format!("Draft: {}", crate::safeshare::m(&preview_one_line(&draft_text, 78)))
                    } else if entry.state == SessionState::WaitingOnYou {
                        "Waiting for your approval in the global Approval Tray".to_owned()
                    } else {
                        latest_log_preview(log)
                            .map(|p| crate::safeshare::m(&p))
                            .unwrap_or_else(|| "Double-click header or Alt+Click for 1:1 Focus".to_owned())
                    };
                    return crate::features::display_host::DisplayPaneInfo {
                        pane_id,
                        pane_index,
                        pane_count,
                        title,
                        folder_name,
                        branch,
                        provider_label,
                        session_short_id: short_id,
                        status_label: status_label.to_owned(),
                        status_tone: status_tone.to_owned(),
                        preview_line,
                        is_widget: false,
                        is_empty: false,
                    };
                }
                if let Some(e) = sessions.sessions.iter().find(|e| e.session_id.0.as_ref() == sid_str) {
                    if crate::safeshare::absent(Some(&e.session_id.0), &[&e.folder.path]) {
                        return crate::features::display_host::DisplayPaneInfo {
                            pane_id: pane_id.clone(),
                            pane_index,
                            pane_count,
                            title: "Pane".to_owned(),
                            folder_name: String::new(),
                            branch: None,
                            provider_label: String::new(),
                            session_short_id: pane_id,
                            status_label: "Empty".to_owned(),
                            status_tone: "muted".to_owned(),
                            preview_line: "Double-click header or Alt+Click for 1:1 Focus".to_owned(),
                            is_widget: false,
                            is_empty: true,
                        };
                    }
                    let provider_label = crate::agents::who(e.kind, e.agent.0.as_ref()).to_owned();
                    let (status_label, status_tone) = match e.state {
                        SessionState::WaitingOnYou => ("Needs approval", "yellow"),
                        SessionState::Working | SessionState::Starting => ("Streaming", "blue"),
                        SessionState::Closed => ("Shut down", "muted"),
                        _ => ("Ready", "green"),
                    };
                    return crate::features::display_host::DisplayPaneInfo {
                        pane_id,
                        pane_index,
                        pane_count,
                        title: crate::safeshare::m(&e.shown_name()),
                        folder_name: crate::safeshare::name(&e.folder.path, &e.folder.name, false),
                        branch: e
                            .folder
                            .branch
                            .clone()
                            .filter(|b| !b.is_empty())
                            .map(|b| crate::safeshare::m(&b)),
                        provider_label,
                        session_short_id: short_id,
                        status_label: status_label.to_owned(),
                        status_tone: status_tone.to_owned(),
                        preview_line: "Double-click header or Alt+Click for 1:1 Focus".to_owned(),
                        is_widget: false,
                        is_empty: false,
                    };
                }
            }
            crate::features::display_host::DisplayPaneInfo {
                pane_id: pane_id.clone(),
                pane_index,
                pane_count,
                title: "Empty pane".to_owned(),
                folder_name: String::new(),
                branch: None,
                provider_label: String::new(),
                session_short_id: pane_id,
                status_label: "Empty".to_owned(),
                status_tone: "muted".to_owned(),
                preview_line: "Double-click header or Alt+Click for 1:1 Focus".to_owned(),
                is_widget: false,
                is_empty: true,
            }
        })
        .collect();

    crate::features::display_host::DisplayContextSnapshot {
        tab_id: tab.id.clone(),
        area_px,
        scroll_px,
        layout: Some(summary),
        panes,
        active_flag,
    }
}

/// Build narrow mutation callbacks exposed by core to an active [`DisplayModeAdapter`].
pub(crate) fn build_display_host_ops(
    ws_sig: Signal<wire::Workspace>,
) -> crate::features::display_host::DisplayHostOps {
    crate::features::display_host::DisplayHostOps {
        set_tab_focus: Rc::new(move |tab_id: &str, pane_id: &str| {
            let mut sig = ws_sig;
            let mut w = sig.write();
            if let Some(t) = w.tabs.iter_mut().find(|t| t.id == tab_id) {
                if t.focused != pane_id {
                    t.focused = pane_id.to_owned();
                }
            }
        }),
        scroll_pane_into_view: Rc::new(|tab_id: &str, pane_id: &str| {
            crate::features::display_host::scroll_pane_into_view(tab_id, pane_id);
        }),
        focus_workspace_container: Rc::new(|| {
            crate::features::display_host::focus_workspace_container();
        }),
        blur_active_element: Rc::new(|| {
            crate::features::display_host::capture_and_blur_pre_shield_focus();
        }),
        capture_pre_shield_focus: Rc::new(|| {
            crate::features::display_host::capture_and_blur_pre_shield_focus();
        }),
    }
}

/// One tab's panes, or, when the area is too small for them, tabs over one pane.
#[component]
pub fn PaneArea(tab: String, open: bool) -> Element {
    let ctx = use_context::<PaneCtx>();
    let mut ws_sig = ctx.ws;
    let display_host = try_consume_context::<crate::features::display_host::DisplayMountHost>();
    let host_ops = build_display_host_ops(ws_sig);
    // This tab alone: a change in another tab (a float dragged, a focus moved) does not draw this one again.
    let tab_id = tab.clone();
    let mine = use_memo(move || {
        let w = ws_sig.read();
        w.tabs.iter().find(|t| t.id == tab_id).cloned()
    });
    let Some(tab) = mine() else { return rsx! {} };
    // A pane in a hidden tab is never the focused one.
    let focused_now = if open { tab.focused.clone() } else { String::new() };
    // Every pane, floats' too (their chats' logs); the layout's alone decide the tabs over one pane.
    let every = ws::panes(&tab);
    let all = ws::panes(&tab.layout);
    let mut box_px = use_signal(|| (0.0f64, 0.0f64));
    let mut pan_scroll = use_signal(|| (0.0f64, 0.0f64));
    let (aw, ah) = box_px();
    let area_ctx = (ctx.area)();
    let eff_area = if aw > 1.0 && ah > 1.0 { (aw, ah) } else { area_ctx };
    // Exact Flag-OFF parity: compute `ws::squeezed` using `(ctx.area)()` verbatim and skip
    // display-adapter layout summary/reconciliation when no display adapter is active.
    let active_display_adapter = display_host
        .as_ref()
        .and_then(|dh| dh.active_adapter_reactive());
    let squeezed_raw = ws::squeezed(&tab.layout, area_ctx);
    let pres = if let (Some(dh), Some(_)) = (display_host.as_ref(), active_display_adapter.as_ref()) {
        let summary = layout_summary_for(&tab, eff_area);
        dh.reconcile_workspace(&tab.id, &summary.pane_ids);
        dh.viewport(&tab.id, &summary, eff_area)
    } else {
        crate::features::display_host::ViewportPresentation::normal(area_ctx, squeezed_raw)
    };
    let squeezed = pres.use_tabs;
    let is_active_display = pres.active;
    let is_scaled = pres.active && pres.scaled;
    let elevated_pane = pres.elevated_pane.clone();
    let (pan_sl, pan_st) = pan_scroll();
    // A pane a click opened or pointed at (a link's Browser pane, a file in Code, a fork, Open… to the right,
    // …) is shown, whoever placed it: squeezed, it becomes the one shown; in a float
    // behind another, its float comes to the front. Seen here, where every placement ends, once per change.
    {
        let seen: Rc<RefCell<Option<ws::Shows>>> = use_hook(|| Rc::new(RefCell::new(None)));
        let now = ws::shows(&tab);
        let before = seen.borrow_mut().replace(now.clone());
        if let Some(pane) = before.and_then(|b| ws::targeted(&b, &now)) {
            let id = tab.id.clone();
            spawn(async move {
                let mut w = ws_sig.write();
                if let Some(t) = w.tabs.iter_mut().find(|t| t.id == id) {
                    ws::reveal(t, &pane, squeezed);
                }
            });
        }
    }
    // Load chat logs for the visible tab's panes (including squeezed chips on the active tab);
    // hidden tabs defer log fetching until the user opens them so startup stays light.
    {
        let sessions_in: Vec<String> = every.iter().filter_map(|(_, s)| s.clone()).collect();
        let on_intent = ctx.on_intent;
        let index = ctx.log_index;
        use_effect(use_reactive!(|open, sessions_in| {
            if !open {
                return;
            }
            for s in sessions_in {
                let sid = SessionId::new(s);
                if !index.peek().contains_key(&sid) {
                    on_intent.call(ChatIntent::EnsureLog { session_id: sid });
                }
            }
        }));
    }
    // Every pane is drawn as one keyed child of the one area, placed by the layout, so a
    // pane opened beside it, a split, a closed neighbour, a moved divider or the tabs over one pane
    // never put an open pane back on the page: it keeps its message box, caret and scroll. (Drawn as
    // nested splits, as before, a pane became the child of a new split each time one was opened
    // beside it, and was made again.)
    let full = Place { x: Lin::ZERO, y: Lin::ZERO, w: Lin::FULL, h: Lin::FULL };
    let mut shown: Vec<(String, Option<String>, Option<wire::PaneWidget>, Place)> = Vec::new();
    let mut dividers: Vec<Divider> = Vec::new();
    let focused = focused_now;
    // The tab's own focused pane: which pane the tabs over one pane show does not change with the tab hidden.
    let tab_focus = tab.focused.clone();
    // The layout's own focused pane (the tabs over one pane show it while the focus is in a float).
    let layout_focus: Rc<RefCell<String>> = use_hook(|| Rc::new(RefCell::new(String::new())));
    let in_layout = all.iter().any(|(p, _)| *p == tab_focus);
    if in_layout {
        *layout_focus.borrow_mut() = tab_focus.clone();
    }
    let kept_focus = layout_focus.borrow().clone();
    let shown_one = if in_layout { tab_focus.clone() } else { Some(kept_focus).filter(|p| all.iter().any(|(x, _)| x == p)).unwrap_or_else(|| all[0].0.clone()) };
    if squeezed {
        if let Some(session) = ws::find(&tab.layout, &shown_one) {
            shown.push((shown_one.clone(), session, ws::widget_of(&tab.layout, &shown_one).flatten(), full));
        }
    } else {
        place(&tab.layout, full, &mut shown, &mut dividers);
    }
    let alone = squeezed || all.len() == 1;
    // Floating panes: each float's frame, then its panes placed inside it as nested splits are,
    // back to front. Drawn in px on the area (measured below), or as shares before it is measured.
    let mut stack: Vec<&wire::Float> = tab.floats.iter().collect();
    stack.sort_by_key(|f| f.z);
    let front = stack.last().map(|f| f.id.clone());
    // (float id, frame, z, holds the focus); each float pane: (its float, z, alone in it).
    let mut frames: Vec<(String, Place, u32, bool, String, u32)> = Vec::new();
    let mut in_float: HashMap<String, (String, u32, bool)> = HashMap::new();
    let mut float_shown: Vec<(String, Option<String>, Option<wire::PaneWidget>, Place)> = Vec::new();
    for (rank, f) in stack.iter().enumerate() {
        // Clamp floating layers to z <= 23 while the viewport is actively scaled, panned, OR an elevated
        // modal is open (even from a 100% baseline), preserving bring-to-front float z-order otherwise.
        let (z_frame, z_pane, z_edge) = if is_scaled || (pres.active && (pres.pan_x > 0.5 || pres.pan_y > 0.5)) || elevated_pane.is_some() {
            (21u32, 22u32, 23u32)
        } else {
            let z = (3 + 2 * rank as u32).min(27);
            (z, z + 1, z + 2)
        };
        let at = if aw > 1.0 && ah > 1.0 {
            let (x, y, w, h) = ws::float_px(f, aw, ah);
            Place { x: Lin { f: 0.0, px: x }, y: Lin { f: 0.0, px: y }, w: Lin { f: 0.0, px: w }, h: Lin { f: 0.0, px: h } }
        } else {
            Place { x: Lin { f: f.x, px: 0.0 }, y: Lin { f: f.y, px: 0.0 }, w: Lin { f: f.w, px: 0.0 }, h: Lin { f: f.h, px: 0.0 } }
        };
        let inner = Place { x: at.x.px(1.0), y: at.y.px(1.0), w: at.w.px(-2.0), h: at.h.px(-2.0) };
        let mut ps = Vec::new();
        let mut ds = Vec::new();
        place(&f.layout, inner, &mut ps, &mut ds);
        let single = ps.len() == 1;
        let holds = ps.iter().any(|p| p.0 == focused);
        for p in ps.iter() {
            in_float.insert(p.0.clone(), (f.id.clone(), z_pane, single));
        }
        float_shown.extend(ps);
        dividers.extend(ds.into_iter().map(|d| Divider { z: Some(z_pane), ..d }));
        let grip = format!("left: calc({} - 13px); top: calc({} - 13px); z-index: {z_edge}", at.x.plus(at.w).css(), at.y.plus(at.h).css());
        frames.push((f.id.clone(), at, z_frame, holds, grip, z_edge));
    }
    // Floats are kept in the order floated; their panes are listed that way (Alt [ ]) and drawn in a
    // fixed place each (a moved element would load its web page again).
    let float_order: Vec<String> = tab.floats.iter().flat_map(|f| ws::panes(&f.layout)).map(|p| p.0).collect();
    float_shown.sort_by_key(|p| float_order.iter().position(|x| *x == p.0));
    shown.extend(float_shown);
    let order_kept: Rc<RefCell<Vec<String>>> = use_hook(|| Rc::new(RefCell::new(Vec::new())));
    let order = {
        let now: Vec<String> = shown.iter().map(|p| p.0.clone()).collect();
        let o = ws::draw_order(&order_kept.borrow(), &now);
        *order_kept.borrow_mut() = o.clone();
        o
    };
    let has_floats = !tab.floats.is_empty();
    let needs_pan = pres.active && (pres.pan_x > 0.5 || pres.pan_y > 0.5);
    // Each pane as drawn, in that order: its chat, its view, its style, its float and whether it is alone there.
    let mut slots: HashMap<String, (Option<String>, Option<wire::PaneWidget>, Place)> = shown.into_iter().map(|(id, s, w, at)| (id, (s, w, at))).collect();
    struct DrawnSlot {
        id: String,
        session: Option<String>,
        widget: Option<wire::PaneWidget>,
        style: String,
        slot_class: &'static str,
        float: Option<String>,
        single: bool,
        shielded: bool,
        elevated: bool,
        elevated_exiting: bool,
        highlighted: bool,
        scale_pct: Option<u16>,
        pane_mode: Option<&'static str>,
        text_scale: Option<(&'static str, u16)>,
        approval_gated: bool,
        slot_w: f64,
    }
    let mut elevated_flip_info: Option<(String, (f64, f64, f64, f64), Option<(f64, f64, f64, f64)>, bool)> = None;
    let drawn: Vec<DrawnSlot> = order
        .into_iter()
        .filter_map(|id| {
            let (session, widget, at) = slots.remove(&id)?;
            let fl = in_float.get(&id).cloned();
            let tile_mode = pres
                .tile_modes
                .get(&id)
                .cloned()
                .unwrap_or(crate::features::display_host::TileMode::Normal);
            let pane_mode = pres.pane_modes.get(&id).copied();
            let text_scale = pres
                .text_scale_attr
                .zip(pres.pane_text_scales.get(&id).copied());
            let approval_gated = pres.approval_gated_panes.contains(&id);
            let slot_w = if fl.is_some() {
                at.w.of(eff_area.0).max(0.0)
            } else if needs_pan {
                at.w.of(pres.scaled_w).max(0.0)
            } else {
                at.w.of(eff_area.0).max(0.0)
            };
            let (style, slot_class, shielded, elevated, elevated_exiting, highlighted, scale_pct) = match (&fl, tile_mode) {
                (Some(_), crate::features::display_host::TileMode::ElevatedModal { rect: (rx, ry, rw, rh), origin_rect, exiting }) => {
                    let target_rect = (pan_sl + rx, pan_st + ry, rw, rh);
                    elevated_flip_info = Some((id.clone(), target_rect, origin_rect, exiting));
                    (
                        format!(
                            "left: {:.1}px; top: {:.1}px; width: {:.1}px; height: {:.1}px; z-index: 25;",
                            target_rect.0,
                            target_rect.1,
                            target_rect.2,
                            target_rect.3
                        ),
                        "pane-slot float-slot display-elevated-slot absolute flex flex-col min-w-0 min-h-0 bg-bg rounded-[11px] border border-blue/75 shadow-[0_24px_64px_rgba(0,0,0,.72)] overflow-hidden",
                        false,
                        true,
                        exiting,
                        false,
                        None,
                    )
                }
                (Some((_, z, _)), crate::features::display_host::TileMode::InteractiveScaled { scale_pct, .. }) => {
                    let clamped_pct = scale_pct.clamp(
                        crate::features::display_host::PANE_SCALE_MIN_PCT,
                        crate::features::display_host::PANE_SCALE_MAX_PCT,
                    );
                    (
                        format!("{}; z-index: {z}", at.style()),
                        "pane-slot float-slot absolute flex min-w-0 min-h-0 bg-bg rounded-[9px]",
                        false,
                        false,
                        false,
                        false,
                        (clamped_pct != 100).then_some(clamped_pct),
                    )
                }
                (Some((_, z, _)), _) => (
                    format!("{}; z-index: {z}", at.style()),
                    "pane-slot float-slot absolute flex min-w-0 min-h-0 bg-bg rounded-[9px]",
                    false,
                    false,
                    false,
                    false,
                    None,
                ),
                (None, crate::features::display_host::TileMode::ElevatedModal { rect: (rx, ry, rw, rh), origin_rect, exiting }) => {
                    let target_rect = (pan_sl + rx, pan_st + ry, rw, rh);
                    elevated_flip_info = Some((id.clone(), target_rect, origin_rect, exiting));
                    (
                        format!(
                            "left: {:.1}px; top: {:.1}px; width: {:.1}px; height: {:.1}px; z-index: 25;",
                            target_rect.0,
                            target_rect.1,
                            target_rect.2,
                            target_rect.3
                        ),
                        "pane-slot display-elevated-slot absolute flex flex-col min-w-0 min-h-0 bg-bg rounded-[11px] border border-blue/75 shadow-[0_24px_64px_rgba(0,0,0,.72)] overflow-hidden",
                        false,
                        true,
                        exiting,
                        false,
                        None,
                    )
                }
                (None, crate::features::display_host::TileMode::InteractiveScaled { scale_pct, .. }) => {
                    let clamped_pct = scale_pct.clamp(
                        crate::features::display_host::PANE_SCALE_MIN_PCT,
                        crate::features::display_host::PANE_SCALE_MAX_PCT,
                    );
                    let slot_style = if needs_pan {
                        format!(
                            "left: {:.2}px; top: {:.2}px; width: {:.2}px; height: {:.2}px; z-index: 0;",
                            at.x.of(pres.scaled_w),
                            at.y.of(pres.scaled_h),
                            at.w.of(pres.scaled_w).max(0.0),
                            at.h.of(pres.scaled_h).max(0.0)
                        )
                    } else if has_floats {
                        format!("{}; z-index: 0", at.style())
                    } else {
                        at.style()
                    };
                    (
                        slot_style,
                        "pane-slot absolute flex min-w-0 min-h-0 bg-bg",
                        false,
                        false,
                        false,
                        false,
                        (clamped_pct != 100).then_some(clamped_pct),
                    )
                }
                (None, crate::features::display_host::TileMode::ShieldedCanvas { highlighted }) if is_scaled => {
                    let s = pres.scale;
                    let x = at.x.of(pres.virtual_w);
                    let y = at.y.of(pres.virtual_h);
                    let w = at.w.of(pres.virtual_w).max(0.0);
                    let h = at.h.of(pres.virtual_h).max(0.0);
                    (
                        format!(
                            "left: {:.2}px; top: {:.2}px; width: {:.2}px; height: {:.2}px; transform: scale({:.6}); transform-origin: top left; z-index: 0;",
                            x * s,
                            y * s,
                            w,
                            h,
                            s
                        ),
                        if highlighted {
                            "pane-slot display-shielded-slot absolute flex min-w-0 min-h-0 bg-bg ring-2 ring-blue"
                        } else {
                            "pane-slot display-shielded-slot absolute flex min-w-0 min-h-0 bg-bg"
                        },
                        true,
                        false,
                        false,
                        highlighted,
                        None,
                    )
                }
                (None, _) => (
                    if needs_pan {
                        format!(
                            "left: {:.2}px; top: {:.2}px; width: {:.2}px; height: {:.2}px; z-index: 0;",
                            at.x.of(pres.scaled_w),
                            at.y.of(pres.scaled_h),
                            at.w.of(pres.scaled_w).max(0.0),
                            at.h.of(pres.scaled_h).max(0.0)
                        )
                    } else if has_floats {
                        format!("{}; z-index: 0", at.style())
                    } else {
                        at.style()
                    },
                    "pane-slot absolute flex min-w-0 min-h-0 bg-bg",
                    false,
                    false,
                    false,
                    false,
                    None,
                ),
            };
            let (float, single) = match fl {
                Some((f, _, one)) => (Some(f), one),
                None => (None, false),
            };
            Some(DrawnSlot {
                id,
                session,
                widget,
                style,
                slot_class,
                float,
                single,
                shielded,
                elevated,
                elevated_exiting,
                highlighted,
                scale_pct,
                pane_mode,
                text_scale,
                approval_gated,
                slot_w,
            })
        })
        .collect();
    let elevated_exiting = elevated_flip_info.as_ref().is_some_and(|(_, _, _, ex)| *ex);
    let any_shielded = drawn.iter().any(|s| s.shielded);
    let float_drag = ctx.float_drag;
    let area_el: Rc<RefCell<Option<web_sys::Element>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let area_el2 = area_el.clone();
    let area_el_scr = area_el.clone();
    let area_el_sync = area_el.clone();
    let mut area_mounted = use_signal(|| false);
    let area_mounted_now = area_mounted();
    let shield_obs: Rc<RefCell<crate::features::display_host::DisplayShieldObserver>> =
        use_hook(|| Rc::new(RefCell::new(Default::default())));
    let input_bus_guard: Rc<RefCell<crate::features::input_bus::ShellInputBusGuard>> =
        use_hook(|| Rc::new(RefCell::new(Default::default())));
    let flip_animator: Rc<RefCell<crate::features::display_host::ElevatedFlipAnimator>> =
        use_hook(|| Rc::new(RefCell::new(Default::default())));
    let slot_listeners_guard: Rc<RefCell<crate::features::display_host::SlotDisplayListenersGuard>> =
        use_hook(|| Rc::new(RefCell::new(Default::default())));
    let shield_hit_guard: Rc<RefCell<crate::features::display_host::ShieldHitListenersGuard>> =
        use_hook(|| Rc::new(RefCell::new(Default::default())));
    {
        let drawn_len = drawn.len();
        let scope_attr_opt = pres.scope_attr;
        let elev_now = elevated_pane.clone();
        let elev_flip_eff = elevated_flip_info.clone();
        let shield_obs = shield_obs.clone();
        let input_bus_guard = input_bus_guard.clone();
        let flip_animator = flip_animator.clone();
        let slot_listeners_guard = slot_listeners_guard.clone();
        let shield_hit_guard = shield_hit_guard.clone();
        let dh_eff = display_host.clone();
        let ops_eff = host_ops.clone();
        let tid_eff = tab.id.clone();
        use_effect(use_reactive!(|is_active_display, is_scaled, any_shielded, elev_now, elevated_exiting, drawn_len, scope_attr_opt, area_mounted_now| {
            let _ = (drawn_len, is_scaled, elevated_exiting, area_mounted_now);
            let area_el_s = area_el_sync.clone();
            let shield_obs = shield_obs.clone();
            let input_bus_guard = input_bus_guard.clone();
            let flip_animator = flip_animator.clone();
            let slot_listeners_guard = slot_listeners_guard.clone();
            let shield_hit_guard = shield_hit_guard.clone();
            let dh_eff = dh_eff.clone();
            let ops_eff = ops_eff.clone();
            let tid_eff = tid_eff.clone();
            let elev_flip_eff = elev_flip_eff.clone();
            let shielded_on = any_shielded && elev_now.is_none();
            let inert_obs_on = shielded_on || elev_now.is_some();
            spawn(async move {
                crate::clock::sleep_ms(0).await;
                let a = area_el_s.borrow().clone();
                if let Some(el) = a.as_ref() {
                    crate::features::display_host::sync_element_scope_attr(el, scope_attr_opt);
                    crate::features::display_host::sync_area_tile_inerts(el);
                }
                if let Ok(mut obs) = shield_obs.try_borrow_mut() {
                    obs.set_active(a.as_ref(), inert_obs_on);
                }
                if let Some(ref dh) = dh_eff {
                    if let Ok(mut g) = input_bus_guard.try_borrow_mut() {
                        g.set_active(a.as_ref(), &tid_eff, dh, &ops_eff, is_active_display);
                    }
                    if let Ok(mut anim) = flip_animator.try_borrow_mut() {
                        let arg = elev_flip_eff.as_ref().map(|(pid, tr, or, ex)| (pid.as_str(), *tr, *or, *ex));
                        anim.sync(a.as_ref(), &tid_eff, dh, arg);
                    }
                    if let Ok(mut g) = slot_listeners_guard.try_borrow_mut() {
                        g.sync(a.as_ref(), &tid_eff, dh, &ops_eff, shielded_on);
                    }
                    if let Ok(mut g) = shield_hit_guard.try_borrow_mut() {
                        g.sync(a.as_ref(), &tid_eff, dh, &ops_eff, shielded_on);
                    }
                }
            });
        }));
    }
    let mut resizing = ctx.resizing;
    let drag_standard = crate::panedrag::standard_untracked();
    let index = ctx.log_index.read().clone();
    let area_class = match (has_floats, needs_pan, is_scaled) {
        (true, true, _) => "pane-area has-floats display-pan-area relative flex-1 min-w-0 min-h-0 overflow-auto outline-none",
        (false, true, _) => "pane-area display-pan-area relative flex-1 min-w-0 min-h-0 overflow-auto outline-none",
        (true, false, true) => "pane-area has-floats relative flex-1 min-w-0 min-h-0 overflow-hidden outline-none",
        (false, false, true) => "pane-area relative flex-1 min-w-0 min-h-0 overflow-hidden outline-none",
        (true, false, false) => "pane-area has-floats relative flex-1 min-w-0 min-h-0",
        (false, false, false) => "pane-area relative flex-1 min-w-0 min-h-0",
    };
    let overlay_snap = if open && is_scaled && elevated_pane.is_none() {
        let active_flag = display_host
            .as_ref()
            .and_then(|dh| dh.active_adapter())
            .map(|a| a.flag().to_owned());
        let mut snap = build_display_snapshot(
            &tab,
            eff_area,
            (pan_sl, pan_st),
            &ctx.sessions.read(),
            &index,
            active_flag,
        );
        snap.layout = Some(layout_summary_for(&tab, (pres.virtual_w, pres.virtual_h)));
        Some(snap)
    } else {
        None
    };
    let tid_area = tab.id.clone();
    let tid_scrim = tab.id.clone();
    let dh_scrim = display_host.clone();
    let ops_scrim = host_ops.clone();
    let dh_area = display_host.clone();
    let ops_area = host_ops.clone();
    let scope_on_mount = pres.scope_attr;
    rsx! {
        if squeezed {
            div { class: "pane-tabs h-[38px] shrink-0 flex items-center gap-1 px-2 border-b border-line bg-panel overflow-x-auto",
                for (pid, s) in all.iter() {
                    {
                        let on = *pid == tab_focus;
                        let widget = ws::widget_of(&tab, pid).flatten();
                        // The chip's name and icon come from the registry.
                        let def = super::registry::kind_of(s, &widget);
                        let title = match (def, &widget) {
                            (Some(d), Some(w)) => format!("{} · {}", super::registry::title_of(d, &super::registry::WidgetProps { pane: pid.clone(), folder: w.folder.clone(), session: None, widget: Some(w.clone()), alone: true, focused: on }), w.folder.rsplit('/').next().unwrap_or(&w.folder)),
                            _ => s.as_ref().and_then(|s| index.get(&SessionId::new(s.clone()))).map(|l| l.entry.read().shown_name()).unwrap_or_else(|| "Empty pane".into()),
                        };
                        let glyph = def.filter(|d| d.id != "chat").map(|d| (d.glyph, d.tint));
                        let kind = s.as_ref().and_then(|s| index.get(&SessionId::new(s.clone()))).map(|l| { let e = l.entry.read(); (e.kind, e.icon.clone(), e.agent.0.to_string()) });
                        let p = pid.clone();
                        rsx! {
                            div { key: "{pid}", class: if on { "pane-tab shrink-0 h-7 inline-flex items-center gap-1.5 px-2.5 rounded-[7px] bg-raised border border-line2 text-fg-strong text-[12.5px] font-semibold cursor-pointer" } else { "pane-tab shrink-0 h-7 inline-flex items-center gap-1.5 px-2.5 rounded-[7px] text-muted text-[12.5px] cursor-pointer hover:text-fg" },
                                onclick: move |_| {
                                    if let Some(t) = pane_tab_mut(&mut ws_sig.write(), &p) {
                                        t.focused = p.clone();
                                    }
                                },
                                if let Some((k, ic, ag)) = kind { super::icon_picker::ChatMark { icon: ic, kind: k, size: 18, agent: ag } }
                                if let Some((g, t)) = glyph { span { class: "{t}", Glyph { name: g } } }
                                span { class: "max-w-[200px] truncate", "{title}" }
                            }
                        }
                    }
                }
            }
        }
        div { class: "{area_class}",
            tabindex: if is_scaled || needs_pan { Some("-1") } else { None },
            "data-display-active": if is_scaled || needs_pan { Some("yes") } else { None },
            "data-display-scale": if is_scaled || needs_pan { Some(format!("{:.4}", pres.scale)) } else { None },
            "data-display-elevated": elevated_pane.clone(),
            "data-display-pan": if needs_pan { Some("yes") } else { None },
            onmounted: move |e: MountedEvent| {
                let elem = e.data().downcast::<web_sys::Element>().cloned();
                if let Some(el) = elem.as_ref() {
                    crate::features::display_host::sync_element_scope_attr(el, scope_on_mount);
                    if is_active_display {
                        if let Some(ref dh) = dh_area {
                            if let Ok(mut g) = input_bus_guard.try_borrow_mut() {
                                g.set_active(Some(el), &tid_area, dh, &ops_area, true);
                            }
                        }
                    }
                }
                let mounted_now = elem.is_some();
                *area_el.borrow_mut() = elem;
                if mounted_now && !*area_mounted.peek() {
                    area_mounted.set(true);
                }
            },
            onscroll: move |_| {
                if let Some(el) = area_el_scr.borrow().as_ref() {
                    let sl = el.scroll_left() as f64;
                    let st = el.scroll_top() as f64;
                    let (sl0, st0) = *pan_scroll.peek();
                    if (sl - sl0).abs() > 0.5 || (st - st0).abs() > 0.5 {
                        pan_scroll.set((sl, st));
                    }
                }
            },
            onresize: move |e: ResizeEvent| {
                if let Ok(sz) = e.get_border_box_size() {
                    let (w0, h0) = *box_px.peek();
                    if (sz.width - w0).abs() > 0.5 || (sz.height - h0).abs() > 0.5 {
                        box_px.set((sz.width, sz.height));
                    }
                }
            },
            if needs_pan {
                div {
                    class: "display-pan-spacer pointer-events-none",
                    style: "width: {pres.scaled_w:.1}px; height: {pres.scaled_h:.1}px;",
                }
            }
            if is_active_display && elevated_pane.is_some() {
                div {
                    class: "display-elevated-scrim absolute z-[24] bg-bg/65",
                    "data-display-exiting": if elevated_exiting { Some("yes") } else { None },
                    style: "left: {pan_sl:.1}px; top: {pan_st:.1}px; width: {eff_area.0:.1}px; height: {eff_area.1:.1}px;",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        if let Some(dh) = dh_scrim.as_ref() {
                            if let Some(adapter) = dh.active_adapter() {
                                adapter.exit_elevated(&tid_scrim, &ops_scrim);
                            }
                        }
                    },
                }
            }
            // Keyed by the pane, each the loop's own element, so a pane is never drawn again when another comes or goes.
            for slot in drawn.into_iter() {
                div { key: "{slot.id}",
                    class: "{slot.slot_class}",
                    style: "{slot.style}",
                    "data-pane-slot": "{slot.id}",
                    "data-pane-mode": slot.pane_mode,
                    "data-scale-clip": if !slot.elevated { slot.scale_pct.map(|p| if p < 100 { "down" } else { "up" }) } else { None },
                    "data-display-shielded": if slot.shielded { Some("yes") } else { None },
                    "data-display-elevated": if slot.elevated { Some("yes") } else { None },
                    "data-display-exiting": if slot.elevated_exiting { Some("yes") } else { None },
                    "data-display-highlighted": if slot.highlighted { Some("yes") } else { None },
                    if slot.elevated {
                        if let Some(ref dh) = display_host {
                            {dh.render_elevated_header_slot(&tab.id, &slot.id, &host_ops)}
                        }
                    }
                    // Invariant permanent content wrapper so crossing 100%, entering/exiting 1:1 Focus,
                    // or toggling a display prototype NEVER remounts `PaneView` (draft, caret, scroll intact).
                    div {
                        class: "display-pane-content flex flex-1 w-full h-full min-w-0 min-h-0",
                        "data-display-scale": slot.scale_pct.map(|p| p.to_string()),
                        "data-scale-over": if slot.scale_pct.is_some_and(|p| p > 100) { Some("yes") } else { None },
                        PaneView {
                            pane: slot.id.clone(),
                            tab_id: tab.id.clone(),
                            session: slot.session.clone(),
                            widget: slot.widget,
                            alone: alone && slot.float.is_none(),
                            float: slot.float.clone(),
                            float_single: slot.single,
                            shielded: slot.shielded,
                            pane_mode: slot.pane_mode,
                            text_scale: slot.text_scale,
                            approval_gated: slot.approval_gated,
                        }
                    }
                    if is_active_display && slot.approval_gated && !slot.elevated {
                        if let Some(sid_beacon) = slot.session.clone() {
                            SlotApprovalBeacon {
                                pane: slot.id.clone(),
                                tab_id: tab.id.clone(),
                                session: sid_beacon,
                                slot_w: slot.slot_w,
                            }
                        }
                    }
                    if slot.shielded {
                        div {
                            class: "display-shield-hit absolute inset-0 z-[5] bg-transparent cursor-pointer",
                            "data-display-shield-hit": "yes",
                            onpointermove: {
                                let tid_h = tab.id.clone();
                                let pid_h = slot.id.clone();
                                let dh_h = display_host.clone();
                                move |_| {
                                    if let Some(dh) = dh_h.as_ref() {
                                        if let Some(a) = dh.active_adapter() {
                                            a.handle_tile_hover(&tid_h, Some(&pid_h));
                                        }
                                    }
                                }
                            },
                            onpointerleave: {
                                let tid_l = tab.id.clone();
                                let dh_l = display_host.clone();
                                move |_| {
                                    if let Some(dh) = dh_l.as_ref() {
                                        if let Some(a) = dh.active_adapter() {
                                            a.handle_tile_hover(&tid_l, None);
                                        }
                                    }
                                }
                            },
                            oncontextmenu: move |e: MouseEvent| {
                                e.prevent_default();
                                e.stop_propagation();
                            },
                            ondragover: move |e: DragEvent| {
                                e.prevent_default();
                                e.stop_propagation();
                            },
                            ondrop: move |e: DragEvent| {
                                e.prevent_default();
                                e.stop_propagation();
                            },
                        }
                    }
                }
            }
            if let (Some(dh), Some(snap)) = (&display_host, &overlay_snap) {
                {dh.render_overlay_slot(snap)}
            }
            // Each float's frame (behind its panes) and its edges and corners to resize it by.
            for (fid, at, z, holds, grip, z_edge) in frames.into_iter() {
                div { key: "float-{fid}", class: "float-parts contents",
                div {
                    class: if holds { "float-frame absolute pointer-events-none rounded-[10px] border border-blue/70 bg-bg shadow-[0_18px_48px_rgba(0,0,0,.6),0_0_0_1px_rgba(122,162,247,.18)]" } else { "float-frame absolute pointer-events-none rounded-[10px] border border-line2 bg-bg shadow-[0_18px_48px_rgba(0,0,0,.6)]" },
                    style: "{at.style()}; z-index: {z}",
                    "data-float": "{fid}",
                    "data-front": if front.as_deref() == Some(fid.as_str()) { "yes" } else { "no" },
                    "data-focused": if holds { "yes" } else { "no" },
                }
                // The grip's lines in the lower right corner, as a window has.
                div { class: "float-grip absolute pointer-events-none text-faint",
                    style: "{grip}",
                    svg { width: "10", height: "10", view_box: "0 0 10 10", fill: "none", stroke: "currentColor", stroke_width: "1.2", stroke_linecap: "round", "aria-hidden": "true",
                        path { d: "M9 3 3 9M9 6.5 6.5 9" }
                    }
                }
                for (edge, cursor, css) in edge_handles(&at) {
                    {
                        let fid2 = fid.clone();
                        let edges = edge_of(edge);
                        let ez = z_edge;
                        rsx! {
                            div { key: "edge-{fid}-{edge}",
                                class: "float-edge absolute {cursor}",
                                style: "{css}; z-index: {ez}",
                                "data-float": "{fid}", "data-edge": "{edge}",
                                onpointerdown: move |e: PointerEvent| {
                                    if e.trigger_button() != Some(dioxus::html::input_data::MouseButton::Primary) {
                                        return;
                                    }
                                    e.prevent_default();
                                    hold_pointer(&e);
                                    begin_float_drag(float_drag, ws_sig, &fid2, edges, &e);
                                },
                            }
                        }
                    }
                }
                }
            }
            for d in dividers.into_iter().filter(|d| !any_shielded || d.z.is_some()) {
                {
                    let row = d.dir == SplitDir::Row;
                    let el = area_el2.clone();
                    let (first, second, dir, split) = (d.first.clone(), d.second.clone(), d.dir, d.split);
                    let floating = d.z.is_some();
                    let key = crate::panedrag::divider_key(drag_standard, &d.first, &d.second, row);
                    let scaled_w = pres.scaled_w;
                    let scaled_h = pres.scaled_h;
                    let div_style = if let Some(z) = d.z {
                        format!("{}; z-index: {z}", d.at.style())
                    } else if needs_pan {
                        format!(
                            "left: {:.2}px; top: {:.2}px; width: {:.2}px; height: {:.2}px;",
                            d.at.x.of(scaled_w),
                            d.at.y.of(scaled_h),
                            d.at.w.of(scaled_w).max(0.0),
                            d.at.h.of(scaled_h).max(0.0),
                        )
                    } else {
                        d.at.style()
                    };
                    rsx! {
                        div { key: "{key}",
                            class: if row { "divider absolute z-[1] cursor-col-resize bg-line hover:bg-blue/60" } else { "divider absolute z-[1] cursor-row-resize bg-line hover:bg-blue/60" },
                            style: "{div_style}",
                            "data-first": "{d.first}",
                            "data-second": if drag_standard { Some(d.second.clone()) } else { None },
                            "data-dir": if row { "row" } else { "column" },
                            // The drag: the divider holds the pointer, so a
                            // move or a release over a browser pane's frame (which the frame's page took
                            // before, leaving the drag stuck to the pointer) or outside the window still
                            // comes here; the page's pointer handlers move it and end it.
                            onpointerdown: move |e: PointerEvent| {
                                if e.trigger_button() != Some(dioxus::html::input_data::MouseButton::Primary) {
                                    return;
                                }
                                e.prevent_default();
                                if let Some(x) = el.borrow().as_ref() {
                                    hold_pointer(&e);
                                    let r = x.get_bounding_client_rect();
                                    let (start, size) = if floating {
                                        let k = if row { r.width() / (x.client_width() as f64).max(1.0) } else { r.height() / (x.client_height() as f64).max(1.0) };
                                        if row { (r.left() + split.x.px * k, split.w.px * k) } else { (r.top() + split.y.px * k, split.h.px * k) }
                                    } else if needs_pan {
                                        let k = if row { r.width() / (x.client_width() as f64).max(1.0) } else { r.height() / (x.client_height() as f64).max(1.0) };
                                        if row {
                                            (r.left() + (split.x.of(scaled_w) - x.scroll_left() as f64) * k, split.w.of(scaled_w) * k)
                                        } else {
                                            (r.top() + (split.y.of(scaled_h) - x.scroll_top() as f64) * k, split.h.of(scaled_h) * k)
                                        }
                                    } else if row {
                                        (split.x.at(r.left(), r.width()), split.w.of(r.width()))
                                    } else {
                                        (split.y.at(r.top(), r.height()), split.h.of(r.height()))
                                    };
                                    // The least sizes are layout px, as the area's own size is.
                                    let len = if row {
                                        split.w.of(if needs_pan && !floating { scaled_w } else { x.client_width() as f64 })
                                    } else {
                                        split.h.of(if needs_pan && !floating { scaled_h } else { x.client_height() as f64 })
                                    };
                                    let w_peek = ws_sig.peek();
                                    let Some(pt) = pane_tab(&w_peek, &first) else { return };
                                    let (second, lo, hi) = crate::panedrag::begin(crate::panedrag::standard(), pt, &first, &second, dir, len);
                                    resizing.set(Some(Resize { first: first.clone(), second, dir, start, size, lo, hi }));
                                }
                            },
                            onlostpointercapture: move |_| if resizing.peek().is_some() { resizing.set(None) },
                        }
                    }
                }
            }
        }
    }
}

/// A length on the pane area: a fraction of its size plus pixels (`calc(f * 100% + px)`).
#[derive(Clone, Copy, PartialEq, Debug)]
struct Lin {
    f: f64,
    px: f64,
}

impl Lin {
    const ZERO: Lin = Lin { f: 0.0, px: 0.0 };
    const FULL: Lin = Lin { f: 1.0, px: 0.0 };
    fn plus(self, o: Lin) -> Lin {
        Lin { f: self.f + o.f, px: self.px + o.px }
    }
    fn times(self, k: f64) -> Lin {
        Lin { f: self.f * k, px: self.px * k }
    }
    fn px(self, px: f64) -> Lin {
        Lin { f: self.f, px: self.px + px }
    }
    fn css(self) -> String {
        format!("calc({:.4}% + {:.2}px)", self.f * 100.0, self.px)
    }
    /// On screen, for an area `size` px long.
    fn of(self, size: f64) -> f64 {
        self.f * size + self.px
    }
    /// On screen, as a position, for an area starting at `start`.
    fn at(self, start: f64, size: f64) -> f64 {
        start + self.of(size)
    }
}

/// Where something sits in the pane area.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Place {
    x: Lin,
    y: Lin,
    w: Lin,
    h: Lin,
}

impl Place {
    fn style(&self) -> String {
        format!("left: {}; top: {}; width: {}; height: {}", self.x.css(), self.y.css(), self.w.css(), self.h.css())
    }
}

/// A split's divider: the split (by its first pane and direction), where the split sits and where
/// the divider does.
struct Divider {
    first: String,
    /// Its second part's first pane (with `first`, the one split's name; `panedrag`).
    second: String,
    dir: SplitDir,
    split: Place,
    at: Place,
    /// Over the layout, in a float: its z.
    z: Option<u32>,
}

/// Each pane's place and each divider's, as nested splits put them: the first part takes `ratio` of
/// the split less 2 px, a 4 px divider, the rest. Panes in the layout's order.
fn place(l: &Layout, r: Place, panes: &mut Vec<(String, Option<String>, Option<wire::PaneWidget>, Place)>, dividers: &mut Vec<Divider>) {
    match l {
        Layout::Pane { id, session, widget, .. } => panes.push((id.clone(), session.clone(), widget.clone(), r)),
        Layout::Split { dir, ratio, a, b } => {
            let p = (*ratio as f64).clamp(0.0, 1.0);
            let first = ws::panes(&**a).first().map(|p| p.0.clone()).unwrap_or_default();
            let second = ws::panes(&**b).first().map(|p| p.0.clone()).unwrap_or_default();
            let (ra, rd, rb) = if *dir == SplitDir::Row {
                let wa = r.w.times(p).px(-2.0);
                let xd = r.x.plus(wa);
                let xb = xd.px(4.0);
                (
                    Place { w: wa, ..r },
                    Place { x: xd, w: Lin { f: 0.0, px: 4.0 }, ..r },
                    Place { x: xb, w: r.w.times(1.0 - p).px(-2.0), ..r },
                )
            } else {
                let ha = r.h.times(p).px(-2.0);
                let yd = r.y.plus(ha);
                let yb = yd.px(4.0);
                (
                    Place { h: ha, ..r },
                    Place { y: yd, h: Lin { f: 0.0, px: 4.0 }, ..r },
                    Place { y: yb, h: r.h.times(1.0 - p).px(-2.0), ..r },
                )
            };
            place(a, ra, panes, dividers);
            dividers.push(Divider { first, second, dir: *dir, split: r, at: rd, z: None });
            place(b, rb, panes, dividers);
        }
    }
}

#[cfg(test)]
mod place_tests {
    use super::*;

    fn pane(id: &str) -> Layout {
        Layout::Pane { id: id.into(), session: None, widget: None, locked: false }
    }

    #[test]
    fn panes_sit_side_by_side_with_a_divider_between() {
        let l = Layout::Split { dir: SplitDir::Row, ratio: 0.5, a: Box::new(pane("a")), b: Box::new(Layout::Split { dir: SplitDir::Column, ratio: 0.25, a: Box::new(pane("b")), b: Box::new(pane("c")) }) };
        let (mut ps, mut ds) = (vec![], vec![]);
        place(&l, Place { x: Lin::ZERO, y: Lin::ZERO, w: Lin::FULL, h: Lin::FULL }, &mut ps, &mut ds);
        assert_eq!(ps.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        // On an area 1000 × 800: a is 498 wide, the divider 4, b starts at 502.
        let (a, b, c) = (ps[0].3, ps[1].3, ps[2].3);
        assert_eq!((a.x.of(1000.0), a.w.of(1000.0)), (0.0, 498.0));
        assert_eq!((b.x.of(1000.0), b.w.of(1000.0)), (502.0, 498.0));
        assert_eq!((b.y.of(800.0), b.h.of(800.0)), (0.0, 198.0));
        assert_eq!((c.y.of(800.0), c.h.of(800.0)), (202.0, 598.0));
        assert_eq!(ds.len(), 2);
        assert_eq!((ds[0].first.as_str(), ds[0].at.x.of(1000.0)), ("a", 498.0));
        assert_eq!((ds[1].first.as_str(), ds[1].split.x.of(1000.0), ds[1].split.w.of(1000.0)), ("b", 502.0, 498.0));
    }

    #[test]
    fn menu_anchor_zoom_and_style_math() {
        assert_eq!(anchor_point(300.0, 200.0, 1.0).style(), "left: 300px; top: 200px;");
        assert_eq!(anchor_point(300.0, 200.0, 1.25).style(), "left: 240px; top: 160px;");
        assert_eq!(anchor_below_left(125.0, 46.0, 1.25).style(), "left: 100px; top: 40px;");
        assert_eq!(anchor_below_right(1440.0, 1340.0, 46.0, 1.0).style(), "right: 100px; top: 50px;");
        assert_eq!(anchor_below_right(1440.0, 1315.0, 46.0, 1.25).style(), "right: 100px; top: 40px;");
        assert_eq!(anchor_below_right(1000.0, 1050.0, 46.0, 1.0).style(), "right: 0px; top: 50px;");
        assert_eq!(safe_zoom(0.0), 1.0);
        assert_eq!(safe_zoom(f64::NAN), 1.0);
    }

    #[test]
    fn shown_active_scans_left_then_right_and_returns_none_when_zero_visible_tabs() {
        let mk = |id: &str, pid: Option<&str>| WorkspaceTab {
            id: id.into(),
            project: pid.map(str::to_owned),
            layout: pane("p"),
            focused: "p".into(),
            floats: vec![],
        };
        // Empty workspace -> None.
        let empty = Workspace { tabs: vec![], active: String::new(), projects: vec![], safe_share: false };
        assert_eq!(shown_active(&empty, |_| false), None);

        // Active private at index 0, public at index 1 -> scans right to Some(1).
        let right_scan = Workspace {
            tabs: vec![mk("t-priv", Some("priv")), mk("t-pub", Some("pub"))],
            active: "t-priv".into(),
            projects: vec![],
            safe_share: true,
        };
        assert_eq!(shown_active(&right_scan, |p| p == Some("priv")), Some(1));

        // Active private at index 2, public at index 1 and 3 -> scans left first to Some(1).
        let left_scan = Workspace {
            tabs: vec![mk("t0", Some("priv")), mk("t1", Some("pub1")), mk("t2", Some("priv")), mk("t3", Some("pub2"))],
            active: "t2".into(),
            projects: vec![],
            safe_share: true,
        };
        assert_eq!(shown_active(&left_scan, |p| p == Some("priv")), Some(1));

        // All tabs private -> None (never falls back to index 0).
        let all_priv = Workspace {
            tabs: vec![mk("t0", Some("priv1")), mk("t1", Some("priv2"))],
            active: "t1".into(),
            projects: vec![],
            safe_share: true,
        };
        assert_eq!(shown_active(&all_priv, |_| true), None);
    }
}

/// One pane: the frame around whatever it holds. The frame owns every pane's chrome: the
/// header (icon, title, folder pill and branch, the widget's extras), the ⋯ and right-click menu
/// (the widget's own items, Split right, Split down, Change to, Close pane), focus, drag-to-edge,
/// the folder question, and the empty pane's chooser. What it holds comes from the registry.
///
/// Safe-Share: in a window that is on, a pane holding something of a private project (its chat, its
/// Code or Git view, a file of it in the browser pane, a pane locked to one of its chats) shows an empty
/// pane, as a new pane does. The layout keeps what it held: it is back when the window is turned off.
#[component]
fn SlotApprovalBeacon(
    pane: String,
    tab_id: String,
    session: String,
    slot_w: f64,
) -> Element {
    let ctx = use_context::<PaneCtx>();
    let display_host = try_consume_context::<crate::features::display_host::DisplayMountHost>();
    let host_ops = build_display_host_ops(ctx.ws);
    let sid = SessionId::new(session.clone());
    let log_opt = ctx.log_index.read().get(&sid).copied();
    let (pending, folder_path) = if let Some(log) = log_opt {
        let entry = log.entry.read();
        let has_gate = log.has_pending_gate()
            || (log.rows.read().is_empty() && entry.state == SessionState::WaitingOnYou);
        (has_gate, entry.folder.path.clone())
    } else {
        let sessions = ctx.sessions.read();
        sessions
            .sessions
            .iter()
            .find(|e| e.session_id.0.as_ref() == session.as_str())
            .map(|e| (e.state == SessionState::WaitingOnYou, e.folder.path.clone()))
            .unwrap_or((false, String::new()))
    };
    if !pending || crate::safeshare::absent(Some(&session), &[&folder_path]) {
        return rsx! {};
    }
    let label = if slot_w >= 210.0 {
        "⚠ Needs approval"
    } else {
        "⚠ Review"
    };
    rsx! {
        div { class: "pointer-events-none absolute inset-0 z-[14] rounded-[inherit] ring-2 ring-inset ring-yellow" }
        button {
            r#type: "button",
            class: "slot-approval-beacon",
            "data-miniature-approval-gate": "yes",
            "data-pane-approval-beacon": "{pane}",
            title: "Needs approval — click to open 1:1 Focus",
            "aria-label": "Needs approval — open 1:1 Focus",
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                if let Some(dh) = display_host.as_ref() {
                    if let Some(adapter) = dh.active_adapter() {
                        let _ = adapter.handle_pane_focus_toggle(&tab_id, &pane, None, &host_ops);
                    }
                }
            },
            "{label}"
        }
    }
}

#[component]
fn PaneView(
    pane: String,
    #[props(default)] tab_id: String,
    session: Option<String>,
    #[props(default)] widget: Option<wire::PaneWidget>,
    alone: bool,
    #[props(default)] float: Option<String>,
    #[props(default)] float_single: bool,
    #[props(default)] shielded: bool,
    #[props(default)] pane_mode: Option<&'static str>,
    #[props(default)] text_scale: Option<(&'static str, u16)>,
    #[props(default)] approval_gated: bool,
) -> Element {
    let ctx = use_context::<PaneCtx>();
    let mut session_sig = use_signal(|| session.clone());
    use_effect(use_reactive!(|session| {
        if *session_sig.peek() != session {
            session_sig.set(session);
        }
    }));
    // Memoized per-pane folder lookup so unrelated `ctx.sessions` ticks never re-render every pane.
    let session_folder = use_memo(move || {
        let s = session_sig.read();
        s.as_ref()
            .and_then(|sid| {
                ctx.sessions
                    .read()
                    .sessions
                    .iter()
                    .find(|e| e.session_id.0.as_ref() == sid.as_str())
                    .map(|e| e.folder.path.clone())
            })
            .unwrap_or_default()
    });
    let folder = match &widget {
        Some(w) => w.folder.clone(),
        None => session_folder.read().clone(),
    };
    let gone = crate::safeshare::absent(session.as_deref(), &[&folder]);
    if gone {
        return rsx! { PaneViewInner { pane, tab_id, session: None, widget: None, alone, float, float_single, shielded, pane_mode, text_scale, approval_gated } };
    }
    rsx! { PaneViewInner { pane, tab_id, session, widget, alone, float, float_single, shielded, pane_mode, text_scale, approval_gated } }
}

#[component]
fn PaneViewInner(
    pane: String,
    #[props(default)] tab_id: String,
    session: Option<String>,
    #[props(default)] widget: Option<wire::PaneWidget>,
    alone: bool,
    /// The float it is in, and whether it is that float's only pane.
    #[props(default)] float: Option<String>,
    #[props(default)] float_single: bool,
    #[props(default)] shielded: bool,
    #[props(default)] pane_mode: Option<&'static str>,
    #[props(default)] text_scale: Option<(&'static str, u16)>,
    #[props(default)] approval_gated: bool,
) -> Element {
    use super::registry::{self as reg, WidgetPart, WidgetProps};
    let ctx = use_context::<PaneCtx>();
    let display_host = try_consume_context::<crate::features::display_host::DisplayMountHost>();
    let mut ws_sig = ctx.ws;
    let pane_host_ops = build_display_host_ops(ws_sig);
    let mut approval_gate_sig = use_signal(|| approval_gated);
    use_effect(use_reactive!(|approval_gated| {
        if *approval_gate_sig.peek() != approval_gated {
            approval_gate_sig.set(approval_gated);
        }
    }));
    use_context_provider(|| crate::features::display_host::PaneApprovalGateCtx {
        gated: approval_gate_sig,
    });
    let mut dragging = ctx.dragging;
    let mut drop_zone = ctx.drop_zone;
    let on_intent = ctx.on_intent;
    let el: Rc<RefCell<Option<web_sys::Element>>> = use_hook(|| Rc::new(RefCell::new(None)));
    {
        let el_ts = el.clone();
        use_effect(use_reactive!(|text_scale| {
            if let Some(elem) = el_ts.borrow().as_ref() {
                crate::features::display_host::sync_element_text_scale_attr(
                    elem,
                    text_scale.map(|(a, _)| a),
                    text_scale.map(|(_, v)| v),
                );
            }
        }));
    }
    let more_el: Rc<RefCell<Option<web_sys::Element>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let empty_more_el: Rc<RefCell<Option<web_sys::Element>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let pill_el: Rc<RefCell<Option<web_sys::Element>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let mut overlay = use_context::<PaneMenuOverlayCtx>();
    let zoom = crate::prefs::ui_zoom();
    // Through memos: a change elsewhere in the workspace (another tab's above all) does not draw the pane again.
    // Focused on the page (the open tab's focused pane: its frame, `data-focused`), and focused in its own
    // tab, which is what the view is told: choosing another tab and coming back is not a focus change to it.
    let focused = {
        let p = pane.clone();
        *use_memo(move || pane_focused(&ws_sig.read(), &p)).read()
    };
    let focused_in_tab = {
        let p = pane.clone();
        *use_memo(move || pane_tab(&ws_sig.read(), &p).is_some_and(|t| t.focused == p)).read()
    };
    let sid = session.clone().map(SessionId::new);
    let mut sid_sig = use_signal(|| sid.clone());
    {
        let sid_r = sid.clone();
        use_effect(use_reactive!(|sid_r| {
            if *sid_sig.peek() != sid_r {
                sid_sig.set(sid_r);
            }
        }));
    }
    // Memoize this pane's log handle so adding another chat's log does not re-render unrelated panes.
    let log = *use_memo(move || {
        let s = sid_sig.read();
        s.as_ref().and_then(|id| ctx.log_index.read().get(id).copied())
    })
    .read();
    // A restored pane asks for its chat's log once its tab is open, re-checking as `ctx.sessions`
    // arrives so both live and read-only restored panes load cleanly. Once loaded in `log_index`,
    // this memo short-circuits before reading `ctx.sessions`.
    let tab_open = try_consume_context::<TabOpen>().map(|t| t.0);
    let needs_log = use_memo(move || {
        let open = tab_open.map(|s| s()).unwrap_or(true);
        if !open {
            return None;
        }
        let s = sid_sig.read().clone()?;
        if ctx.log_index.read().contains_key(&s) {
            return None;
        }
        let sessions_len = ctx.sessions.read().sessions.len();
        Some((s, sessions_len))
    });
    use_effect(move || {
        if let Some((s, _)) = needs_log.read().clone() {
            on_intent.call(ChatIntent::EnsureLog { session_id: s });
        }
    });
    let def = reg::kind_of(&session, &widget);
    let folder = match &widget {
        Some(w) => w.folder.clone(),
        None => log.map(|l| l.entry.read().folder.path.clone()).unwrap_or_default(),
    };
    // The folder's branch: the chat's own, or asked of git.
    let call = use_context::<super::widgets::GitCall>();
    let mut git_branch = use_signal(|| None::<String>);
    // The repository's main folder when this folder is a copy of it: the pill marks it.
    let mut copy_of = use_signal(|| None::<String>);
    // Asked again after the branch menu changed something.
    let mut branch_asked = use_signal(|| 0u32);
    let mut branch_menu = use_signal(|| false);
    {
        let folder = folder.clone();
        use_effect(use_reactive!(|folder| {
            let _ = branch_asked();
            let call = call.clone();
            if folder.is_empty() || folder == wire::PROJECT_FOLDERS {
                git_branch.set(None);
                copy_of.set(None);
                return;
            }
            spawn(async move {
                if let Ok(s) = super::widgets::ask::<wire::GitStatus>(&call, wire::GitRequest::Status { folder: folder.clone() }).await {
                    git_branch.set(s.branch);
                    copy_of.set(s.copy_of);
                }
            });
        }));
    }
    // The chat's own branch (the host tells every chat in a folder when it changes), else git's.
    let branch = log.and_then(|l| l.entry.read().folder.branch.clone()).or_else(|| git_branch());
    let props = WidgetProps { pane: pane.clone(), folder: folder.clone(), session: session.clone(), widget: widget.clone(), alone, focused: focused_in_tab };
    let kind_id = def.map(|d| d.id).unwrap_or("");
    // The pane's menu: Pane, View, then the widget's own group.
    let locked = {
        let p = pane.clone();
        *use_memo(move || pane_tab(&ws_sig.read(), &p).is_some_and(|t| ws::locked(t, &p))).read()
    };
    let lock_shake = ctx.lock_shake;
    // A pick started by this pane's own empty chooser: in a locked pane, its explicit choice.
    let own_pick = {
        let choosing_for = ctx.choosing_for;
        move |p: &String| {
            let mine = active(&ws_sig.peek()).is_some_and(|t| ws::locked(t, p));
            let mut c = choosing_for;
            c.set(mine.then(|| p.clone()));
        }
    };
    let open_ctx_rethink = try_use_context::<super::open_box::OpenCtx>();
    let rethink_on = open_ctx_rethink
        .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::CONTEXT_MENU_RETHINK));
    let floating = float.is_some();
    let float_drag = ctx.float_drag;
    let mut items = if rethink_on {
        let mut v = Vec::new();
        if let Some(d) = def {
            let own = d.menu.map(|m| m(&props)).unwrap_or_default();
            if !own.is_empty() {
                v.push(super::chat_actions::heading(
                    if d.id == "chat" { "Agent & Chat" } else { d.name },
                    if d.id == "chat" { "this chat" } else { "this view" },
                ));
                v.extend(own);
            }
        }
        v.extend(super::chat_actions::pane_items_compact(
            &pane,
            kind_id,
            session.is_some() || widget.is_some(),
            locked,
            floating,
            true,
        ));
        v
    } else {
        let mut v = pane_items(&pane, kind_id, session.is_some() || widget.is_some(), locked, floating, true);
        if let Some(d) = def {
            let own = d.menu.map(|m| m(&props)).unwrap_or_default();
            if !own.is_empty() {
                v.push(super::chat_actions::heading(d.name, if d.id == "chat" { "this chat" } else { "this view" }));
                v.extend(own);
            }
        }
        v
    };
    let mut moving = ctx.moving;
    let moving_src = moving();
    let el_move = el.clone();
    let p_move = pane.clone();
    let p_click = pane.clone();
    // The folder pill's menu: a view of the folder beside this pane, a new chat in it, the
    // list, its settings; on a view, another folder for it.
    let folder_pill = if folder == wire::PROJECT_FOLDERS { String::new() } else { folder.clone() };
    let shows_pill = def.is_some_and(|d| d.folder_pill);
    let widget_pill = widget.as_ref().map(|_| pane.clone());
    let pill_items: Vec<super::chat_actions::MenuItem> = if folder.is_empty() || folder == wire::PROJECT_FOLDERS || !shows_pill {
        vec![]
    } else {
        use super::chat_actions::{MenuAction, MenuItem};
        let mut v: Vec<MenuItem> = reg::registry().into_iter().filter(|k| k.needs_folder || k.beside).map(|k| MenuItem {
            label: k.beside_label, key: "", icon: k.glyph,
            intent: MenuAction::Intent(ChatIntent::OpenBeside { pane: pane.clone(), kind: wire::WidgetKind::new(k.id), folder: folder.clone() }),
        }).collect();
        v.push(MenuItem { label: "New chat here", key: "", icon: "plus", intent: MenuAction::Intent(ChatIntent::NewChatIn { folder: folder.clone() }) });
        v.push(MenuItem { label: "Show in the list", key: "", icon: "dot", intent: MenuAction::Intent(ChatIntent::RevealFolder { path: folder.clone() }) });
        v.push(MenuItem { label: "Folder settings", key: "Alt F", icon: "rename", intent: MenuAction::Intent(ChatIntent::FolderSettings { path: folder.clone() }) });
        if widget.is_some() {
            v.push(MenuItem { label: "Show another folder…", key: "", icon: "restore", intent: MenuAction::Intent(ChatIntent::ChooseFolder { pane: pane.clone() }) });
        }
        v
    };
    let zone = drop_zone().filter(|(p, _)| *p == pane).map(|(_, z)| z);
    // A float's frame shows its focus when it holds one pane; a float of several marks the focused one.
    let border = if (!alone || floating) && focused && !float_single { "border-blue/70" } else { "border-transparent" };
    let (p1, p2, p3, p4) = (pane.clone(), pane.clone(), pane.clone(), pane.clone());
    let el_over = el.clone();
    // Panel Top Session Title (item 71, behind the `panel-top-title` flag): a chat pane's icon and name on a line of
    // their own above the folder, the badges and the buttons. Off (flag or setting), the header's one row as before:
    // the same parts, in the same order, straight in the header.
    let top_title = kind_id == "chat" && crate::prefs::top_title_here();
    // A narrow pane's header gives way: × never moves; the other parts go into ⋯ in one order, only while
    // the row does not fit (`header_fit`). While nothing is out, the header is exactly as before. Behind the
    // `pane-crunch` flag: off, `hf::leave_out` always answers "nothing", so nothing below ever gives way.
    use super::header_fit::{self as hf, Part};
    let gives_way = hf::gives_way();
    let out_sig = use_signal(hf::Out::default);
    let mut head_w = use_signal(|| 0.0f64);
    let head_el: Rc<RefCell<Option<web_sys::Element>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let seen: Rc<RefCell<HeadSeen>> = use_hook(|| Rc::new(RefCell::new(HeadSeen::default())));
    let has_now: Rc<std::cell::Cell<HeadHas>> = use_hook(|| Rc::new(std::cell::Cell::new(HeadHas::default())));
    let mut mail_ask = use_signal(|| false);
    let pill_shown = def.is_some_and(|d| d.folder_pill && (!folder.is_empty() || d.needs_folder));
    let badge_items: Vec<super::chat_actions::MenuItem> = def.and_then(|d| d.badges).map(|f| f(&props)).unwrap_or_default();
    let mail_here = kind_id == "chat" && session.is_some();
    let has = HeadHas {
        icon: def.is_some() && !top_title,
        name: !top_title,
        folder: pill_shown,
        branch: pill_shown && branch.is_some(),
        copy_of: pill_shown && copy_of().is_some(),
        badges: !badge_items.is_empty(),
        mail: mail_here,
        mail_name: mail_here && session.as_deref().is_some_and(super::mail::has_mailbox),
    };
    has_now.set(has);
    // Rename (F2, or from ⋯) edits the name in the header: while it does, the name is drawn even where it gave way.
    let renaming_here = sid.as_ref().is_some_and(|s| ctx.renaming.read().as_ref().is_some_and(|(r, in_rail)| r == s && !*in_rail));
    let out = if renaming_here { out_sig().without(Part::Name) } else { out_sig() };
    let crunched = !out.is_empty();
    // What the header shows changed (a name, a folder, a badge, the mailbox) or what is out changed: measured again once
    // it is drawn, and fitted again.
    {
        let key = (
            has,
            out,
            def.map(|d| reg::title_of(d, &props)).unwrap_or_default(),
            folder.clone(),
            branch.clone(),
            copy_of(),
            session.as_deref().map(|s| (super::mail::has_mailbox(s), super::mail::waiting(s))),
            badge_items.iter().map(|m| m.label).collect::<Vec<_>>(),
            top_title,
            renaming_here,
            gives_way,
        );
        let (el, seen, has_now) = (head_el.clone(), seen.clone(), has_now.clone());
        use_effect(use_reactive((&key,), move |_| {
            let (el, seen, has_now) = (el.clone(), seen.clone(), has_now.clone());
            spawn(async move {
                crate::clock::sleep_ms(0).await;
                refit_header(gives_way, &el.borrow(), *head_w.peek(), has_now.get(), &mut seen.borrow_mut(), out_sig);
            });
        }));
    }
    let on_head_resize = {
        let (el, seen, has_now) = (head_el.clone(), seen.clone(), has_now.clone());
        move |e: ResizeEvent| {
            if let Ok(sz) = e.get_border_box_size() {
                if (sz.width - *head_w.peek()).abs() > 0.25 {
                    head_w.set(sz.width);
                }
                refit_header(gives_way, &el.borrow(), sz.width, has_now.get(), &mut seen.borrow_mut(), out_sig);
            }
        }
    };
    // What did not fit, at the top of the pane's menu ("Header · didn't fit"), only while something is out.
    let header_entries: Vec<super::chat_actions::MenuItem> = {
        use super::chat_actions::{HeaderAct, HeaderEntry, MenuAction, MenuItem};
        let mut v = vec![];
        if out.has(Part::Badges) {
            v.extend(badge_items.iter().cloned());
        }
        if rethink_on && out.has(Part::Float) {
            v.push(MenuItem {
                label: if floating { "Put back" } else { "Float pane" },
                key: "Alt P",
                icon: if floating { "dock" } else { "float" },
                intent: MenuAction::Intent(ChatIntent::FloatPane { pane: pane.clone() }),
            });
        }
        if rethink_on && out.has(Part::Lock) {
            v.push(MenuItem {
                label: if locked { "Unlock pane" } else { "Lock pane" },
                key: "",
                icon: if locked { "unlock" } else { "lock" },
                intent: MenuAction::Intent(ChatIntent::LockPane { pane: pane.clone(), on: !locked }),
            });
        }
        if out.has(Part::Mail) {
            if let Some(s) = session.as_deref() {
                v.push(super::mail::header_entry(s));
            }
        }
        let real_folder = !folder.is_empty() && folder != wire::PROJECT_FOLDERS;
        if out.has(Part::Branch) {
            if let (Some(b), true) = (branch.clone(), real_folder) {
                v.push(MenuItem { label: "Branch", key: "", icon: "", intent: MenuAction::Header(HeaderEntry { detail: b, count: 0, note: String::new(), act: HeaderAct::Branch }) });
            }
        }
        if out.has(Part::Folder) {
            let shown = if folder.is_empty() { "choose a folder".to_owned() } else if folder == wire::PROJECT_FOLDERS { "this project's folders".to_owned() } else { crate::safeshare::name(&folder, &super::widgets::folder_name(&folder), false) };
            let note = copy_of().map(|root| format!("worktree of {}", crate::safeshare::name(&root, &super::widgets::folder_name(&root), false))).unwrap_or_default();
            v.push(MenuItem { label: "Folder", key: "", icon: "", intent: MenuAction::Header(HeaderEntry { detail: shown, count: 0, note, act: HeaderAct::Folder }) });
        }
        v
    };
    if !header_entries.is_empty() {
        let mut group = super::chat_actions::header_group(header_entries, &items);
        group.extend(items);
        items = group;
    }
    let items_ctx = items.clone();
    let items_head_ctx = items.clone();
    let items_empty_ctx = items.clone();
    let items_more = items.clone();
    let items_empty_more = items.clone();
    let pill_items_overlay = pill_items.clone();
    // Dispatch pane-local header actions (`MailNew` dialog, `Branch` menu) signaled from the top-level menu overlay.
    // Consume (`set(None)`) immediately so unmounting/remounting the pane (e.g., squeezed pane-tabs) never replays it.
    {
        let p_hdr = pane.clone();
        let has_session = session.is_some();
        let mut header_req = overlay.header_req;
        use_effect(move || {
            let act = {
                let r = header_req.read();
                match r.as_ref() {
                    Some(req) if req.pane == p_hdr => Some(req.act),
                    _ => None,
                }
            };
            let Some(act) = act else { return };
            header_req.set(None);
            match act {
                super::chat_actions::HeaderAct::MailNew => {
                    if has_session {
                        mail_ask.set(true);
                    }
                }
                super::chat_actions::HeaderAct::Branch => {
                    branch_menu.set(true);
                }
                _ => {}
            }
        });
    }
    let make_overlay_menu = {
        let pane = pane.clone();
        let session = session.clone();
        let folder = folder.clone();
        let branch = branch.clone();
        let has_widget = widget.is_some();
        let pill_items = pill_items_overlay.clone();
        move |source: PaneMenuKind,
              anchor: MenuAnchor,
              menu_items: Vec<super::chat_actions::MenuItem>,
              title: Option<(String, String)>,
              footer: Option<String>| {
            let tab_id = pane_tab(&ws_sig.peek(), &pane).map(|t| t.id.clone()).unwrap_or_default();
            OpenPaneMenu {
                open_id: overlay.next_open_id(),
                tab_id,
                pane: pane.clone(),
                session: session.clone(),
                kind_id,
                folder: folder.clone(),
                branch: branch.clone(),
                has_widget,
                source,
                anchor,
                items: menu_items,
                title,
                footer,
                pill_items: pill_items.clone(),
            }
        }
    };
    let make_menu_more = make_overlay_menu.clone();
    let make_menu_pill = make_overlay_menu.clone();
    let make_menu_body = make_overlay_menu.clone();
    let make_menu_head = make_overlay_menu.clone();
    let make_menu_empty_head = make_overlay_menu.clone();
    let make_menu_empty_more = make_overlay_menu;
    // The dot on ⋯ while something switched on is inside it: amber for the lock, blue for mail waiting.
    let dot_lock = out.has(Part::Lock) && locked;
    let dot_mail = out.has(Part::Mail) && session.as_deref().is_some_and(super::mail::waiting);
    // The name's least width while the header gives way (about one word), and the folder's.
    let (name_least, folder_least, pill_least) = {
        let s = seen.borrow();
        let branch_in = branch.is_some() && !out.has(Part::Branch);
        (s.name_el, s.folder_pill_least, s.folder.unwrap_or(0.0) + if branch_in { s.branch.unwrap_or(0.0) } else { 0.0 })
    };
    let head_style = crunched.then(|| format!("--name-least: {}px", name_least.unwrap_or(0.0)));
    let head_out = crunched.then(|| out.ids());
    let name_tip = (out.has(Part::Name)).then(|| def.map(|d| reg::title_of(d, &props)).unwrap_or_else(|| "Empty pane".to_owned()));
    // The header's parts: its icon and title, then the folder pill, the badges, the buttons and their menus.
    let head_parts = def.map(|d| {
        let title_part = rsx! {
            if !out.has(Part::Icon) {
                span { class: "pane-icon shrink-0 flex", title: name_tip.clone(),
                    match d.head_icon {
                        Some(f) => f(&props),
                        None => rsx! { span { class: "size-5 rounded-[5px] grid place-items-center bg-card {d.tint}", Glyph { name: d.glyph } } },
                    }
                }
            }
            if !out.has(Part::Name) {
                match d.title_view {
                    Some(t) => rsx! { WidgetPart { key: "{pane}-{d.id}-title", part: t, props: props.clone() } },
                    None => rsx! { span { class: "pane-title shrink-0 text-fg-strong font-semibold text-[14px]", "{reg::title_of(d, &props)}" } },
                }
            }
        };
        let rest_part = rsx! {
            if d.folder_pill && (!folder.is_empty() || d.needs_folder) && !out.has(Part::Folder) {
                // The pill's two halves: the folder's menu, and the branch menu. While the header gives way
                //  the folder keeps its least width and the pill is not held to half the row.
                span { class: if top_title || crunched { "pill-pair shrink min-w-0 max-w-none inline-flex items-center h-6 rounded-xl bg-card border border-line text-fg-dim text-[11.5px] whitespace-nowrap overflow-hidden" } else { "pill-pair shrink min-w-0 max-w-[50%] inline-flex items-center h-6 rounded-xl bg-card border border-line text-fg-dim text-[11.5px] whitespace-nowrap overflow-hidden" },
                    "data-copy-of": copy_of().unwrap_or_default(),
                    style: crunched.then(|| format!("min-width: {pill_least}px")),
                    button { style: crunched.then(|| format!("min-width: {}px", folder_least.unwrap_or(0.0))),
                        class: if branch.is_some() && !out.has(Part::Branch) { "folder-pill widget-folder shrink min-w-0 inline-flex items-center gap-1.5 h-full pl-[9px] pr-2 cursor-pointer hover:bg-raised" } else { "folder-pill widget-folder shrink min-w-0 inline-flex items-center gap-1.5 h-full px-[9px] cursor-pointer hover:bg-raised" },
                        title: "{crate::safeshare::path(&folder, false)} · Git, Code, New chat here, settings",
                        onmounted: { let p = pill_el.clone(); move |e: MountedEvent| { *p.borrow_mut() = e.data().downcast::<web_sys::Element>().cloned(); } },
                        onclick: {
                            let pill_el = pill_el.clone();
                            let pill_items = pill_items.clone();
                            let folder_title = super::widgets::folder_name(&folder);
                            let branch_title = branch.clone().unwrap_or_default();
                            let make_menu_pill = make_menu_pill.clone();
                            move |_| {
                                if folder_pill.is_empty() {
                                    if let Some(w) = &widget_pill {
                                        on_intent.call(ChatIntent::ChooseFolder { pane: w.clone() });
                                    }
                                } else {
                                    let anchor = below_left_for_element(&pill_el.borrow(), zoom);
                                    overlay.toggle_or_open(make_menu_pill(
                                        PaneMenuKind::FolderPill,
                                        anchor,
                                        pill_items.clone(),
                                        Some((folder_title.clone(), branch_title.clone())),
                                        None,
                                    ));
                                }
                            }
                        },
                        if copy_of().is_some() {
                            span { class: "text-purple shrink-0", super::CopyIcon { size: 13 } }
                        } else {
                            span { class: "text-muted shrink-0", FolderIcon { size: 13 } }
                        }
                        span { class: "font-mono text-[11px] truncate min-w-0", if folder.is_empty() { "choose a folder" } else if folder == wire::PROJECT_FOLDERS { "this project's folders" } else { "{crate::safeshare::name(&folder, &super::widgets::folder_name(&folder), false)}" } }
                    }
                    if let Some(b) = branch.clone().filter(|_| !out.has(Part::Branch)) {
                        button { class: if branch_menu() { "branch-pill shrink-0 inline-flex items-center gap-1.5 h-full pl-2 pr-[9px] border-l border-line2 bg-raised text-fg-strong cursor-pointer" } else { "branch-pill shrink-0 inline-flex items-center gap-1.5 h-full pl-2 pr-[9px] border-l border-line2 cursor-pointer hover:bg-raised hover:text-fg" },
                            title: "{b} · switch, new branch, copies, compare, history",
                            onclick: move |_| { overlay.open.set(None); branch_menu.toggle(); },
                            span { class: "text-muted shrink-0", BranchIcon {} }
                            span { class: "widget-branch font-mono shrink-0", "{b}" }
                            span { class: "text-faint text-[9px] -ml-0.5", "▾" }
                        }
                    }
                }
                if let Some(root) = copy_of().filter(|_| !out.has(Part::Folder)) {
                    span { class: "pill-copy-of shrink-0 text-faint text-[11.5px] whitespace-nowrap", title: "{crate::safeshare::path(&root, false)}", "worktree of {crate::safeshare::name(&root, &super::widgets::folder_name(&root), false)}" }
                }
            }
            // With the margins narrowed (× alone) the row ends at the right without the spacer.
            if !out.has(Part::Margins) {
                span { class: "ml-auto" }
            }
            if let Some(x) = d.extras.filter(|_| !out.has(Part::Badges)) {
                WidgetPart { key: "{pane}-{d.id}-extras", part: x, props: props.clone() }
            }
            // Mail: every chat pane's mail button, left of the float button and the lock.
            if kind_id == "chat" && !out.has(Part::Mail) {
                if let Some(s) = session.clone() {
                    super::mail::MailButton { key: "{pane}-{s}", pane: pane.clone(), session: s, bare: out.has(Part::MailName) }
                }
            }
            if !out.has(Part::Float) {
                PaneFloat { pane: pane.clone(), floating }
            }
            if !out.has(Part::Lock) {
                PaneLock { pane: pane.clone(), locked }
            }
            if !out.has(Part::More) {
                if let Some(ref dh) = display_host {
                    {dh.render_pane_badge_slot(&tab_id, &pane, &pane_host_ops)}
                }
            }
            {
                let open_ctx_stale = try_use_context::<crate::components::open_box::OpenCtx>();
                let roll_ctx = try_use_context::<crate::features::roll::RollUiCtx>();
                let show_stale_pill = kind_id == "chat"
                    && open_ctx_stale
                        .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::UNIFIED_AGENT_IDENTITY))
                    && session
                        .as_deref()
                        .is_some_and(|s| roll_ctx.is_some_and(|r| r.is_session_stale(s)));
                let sid_stale = session.clone().unwrap_or_default();
                rsx! {
                    if show_stale_pill {
                        button {
                            r#type: "button",
                            class: "chat-rules-edited-pill shrink-0 h-6 px-2 rounded-full border border-yellow/50 bg-yellow/15 text-yellow text-[10.5px] font-medium cursor-pointer hover:bg-yellow/25",
                            title: "Agent rules changed since last Roll — click to Roll and apply",
                            onclick: move |e| {
                                e.stop_propagation();
                                if let Some(mut r) = roll_ctx {
                                    r.open_roll_session(sid_stale.clone());
                                }
                            },
                            "Rules edited"
                        }
                    }
                }
            }
            if !out.has(Part::More) {
                div { class: "relative shrink-0",
                    button { class: "header-more size-7 grid place-items-center rounded-[7px] border border-line2 bg-card text-fg-dim cursor-pointer hover:text-fg",
                        title: "Split, change, close",
                        onmounted: { let m = more_el.clone(); move |e: MountedEvent| { *m.borrow_mut() = e.data().downcast::<web_sys::Element>().cloned(); } },
                        onclick: {
                            let more_el = more_el.clone();
                            let items_more = items_more.clone();
                            let make_menu_more = make_menu_more.clone();
                            move |_| {
                                let anchor = below_right_for_element(&more_el.borrow(), zoom);
                                overlay.toggle_or_open(make_menu_more(
                                    PaneMenuKind::More,
                                    anchor,
                                    items_more.clone(),
                                    None,
                                    None,
                                ));
                            }
                        },
                        "⋯"
                    }
                    MoreDots { lock: dot_lock, mail: dot_mail }
                }
            }
            button { class: "pane-close shrink-0 size-7 grid place-items-center rounded-[7px] text-muted cursor-pointer hover:text-fg hover:bg-card",
                title: if session.is_some() { "Close pane · the chat keeps running (Alt W)" } else { "Close pane (Alt W)" },
                onclick: {
                    let p = pane.clone();
                    move |_| on_intent.call(ChatIntent::PaneClose { pane: p.clone() })
                },
                "×"
            }
            if branch_menu() && !folder.is_empty() && folder != wire::PROJECT_FOLDERS {
                super::branch_menu::BranchMenu { pane: pane.clone(), folder: folder.clone(),
                    on_close: move |_| branch_menu.set(false),
                    on_changed: move |_| branch_asked += 1,
                }
            }
        };
        (title_part, rest_part)
    });
    rsx! {
        div { class: if floating && float_single { "pane @container relative flex-1 flex flex-col min-w-0 min-h-0 bg-bg rounded-[9px] border {border}" } else { "pane @container relative flex-1 flex flex-col min-w-0 min-h-0 bg-bg border {border}" },
            "data-pane": "{pane}",
            "data-pane-mode": pane_mode,
            "data-focused": if focused { "yes" } else { "no" },
            "data-kind": if kind_id.is_empty() { "empty" } else { kind_id },
            "data-widget": def.map(|d| d.name),
            "data-folder": "{folder}",
            "data-floating": if floating { "yes" } else { "no" },
            "data-float": float.clone(),
            onmounted: move |e: MountedEvent| {
                let elem = e.data().downcast::<web_sys::Element>().cloned();
                if let Some(ref dom) = elem {
                    crate::features::display_host::sync_element_text_scale_attr(
                        dom,
                        text_scale.map(|(a, _)| a),
                        text_scale.map(|(_, v)| v),
                    );
                }
                *el.borrow_mut() = elem;
            },
            onmousedown: move |e: MouseEvent| {
                if shielded {
                    e.prevent_default();
                    e.stop_propagation();
                    return;
                }
                if active(&ws_sig.peek()).is_some_and(|t| t.focused != p1) {
                    if let Some(tab) = active_mut(&mut ws_sig.write()) {
                        tab.focused = p1.clone();
                    }
                }
                // A click in a float brings it to the front.
                if floating {
                    bring_to_front(ws_sig, &p1);
                }
            },
            ondragover: move |e: DragEvent| {
                if shielded {
                    e.prevent_default();
                    e.stop_propagation();
                    return;
                }
                match &*dragging.peek() {
                    Some(Drag::Chat(_)) => {}
                    Some(Drag::Pane(src)) if *src != p2 => {}
                    _ => return,
                }
                e.prevent_default();
                let c = e.client_coordinates();
                let Some(x) = el_over.borrow().clone() else { return };
                let r = x.get_bounding_client_rect();
                let (fx, fy) = ((c.x - r.left()) / r.width(), (c.y - r.top()) / r.height());
                let z = if fx < 0.25 { Zone::Left } else if fx > 0.75 { Zone::Right } else if fy < 0.25 { Zone::Top } else if fy > 0.75 { Zone::Bottom } else { Zone::Center };
                if *drop_zone.peek() != Some((p2.clone(), z)) {
                    drop_zone.set(Some((p2.clone(), z)));
                }
            },
            // Leaving for a child element also fires dragleave, so the lit half stays until the
            // pointer is over another pane, or the drag ends.
            ondragleave: move |_| { let _ = &p3; },
            ondrop: move |e: DragEvent| {
                e.prevent_default();
                if shielded {
                    e.stop_propagation();
                    dragging.set(None);
                    drop_zone.set(None);
                    return;
                }
                let d = dragging.peek().clone();
                let z = drop_zone.peek().clone();
                dragging.set(None);
                drop_zone.set(None);
                // Pane lock: a chat or a pane dropped on a locked pane's middle would replace what it
                // shows; it shakes the lock and nothing happens. Its edges still split.
                if matches!(z, Some((_, Zone::Center))) && matches!(d, Some(Drag::Chat(_)) | Some(Drag::Pane(_))) && active(&ws_sig.peek()).is_some_and(|t| ws::locked(t, &p4)) {
                    shake_lock(lock_shake, p4.clone());
                    return;
                }
                // A pane dropped here: beside this one on that side, or the two swap.
                if let (Some(Drag::Pane(src)), Some((_, z))) = (d.clone(), z.clone()) {
                    let side = match z {
                        Zone::Center => None,
                        Zone::Left => Some((SplitDir::Row, true)),
                        Zone::Right => Some((SplitDir::Row, false)),
                        Zone::Top => Some((SplitDir::Column, true)),
                        Zone::Bottom => Some((SplitDir::Column, false)),
                    };
                    let mut w = ws_sig.write();
                    let Some(tab) = active_mut(&mut w) else { return };
                    if let Some(n) = ws::move_pane(tab, &src, &p4, side) {
                        tab.focused = n;
                    }
                    return;
                }
                let (Some(Drag::Chat(s)), Some((_, z))) = (d, z) else { return };
                let mut w = ws_sig.write();
                let Some(tab) = active_mut(&mut w) else { return };
                match z {
                    Zone::Center => {
                        ws::set_session(tab, &p4, Some(s.0.to_string()));
                        tab.focused = p4.clone();
                    }
                    _ => {
                        let (dir, first) = match z {
                            Zone::Left => (SplitDir::Row, true),
                            Zone::Right => (SplitDir::Row, false),
                            Zone::Top => (SplitDir::Column, true),
                            _ => (SplitDir::Column, false),
                        };
                        if let Some(n) = ws::split(tab, &p4, dir, Some(s.0.to_string()), first) {
                            tab.focused = n;
                        }
                    }
                }
                drop(w);
                on_intent.call(ChatIntent::EnsureLog { session_id: s });
            },
            // Moving a pane by clicks: over another pane, its halves light as the pointer moves.
            onmousemove: move |e: MouseEvent| {
                let Some(src) = moving.peek().clone() else { return };
                if src == p_move {
                    return;
                }
                let c = e.client_coordinates();
                let Some(x) = el_move.borrow().clone() else { return };
                let r = x.get_bounding_client_rect();
                let (fx, fy) = ((c.x - r.left()) / r.width(), (c.y - r.top()) / r.height());
                let z = if fx < 0.25 { Zone::Left } else if fx > 0.75 { Zone::Right } else if fy < 0.25 { Zone::Top } else if fy > 0.75 { Zone::Bottom } else { Zone::Center };
                if *drop_zone.peek() != Some((p_move.clone(), z)) {
                    drop_zone.set(Some((p_move.clone(), z)));
                }
            },
            // A right-click anywhere in the body opens the pane's menu, with Copy first
            // when text is selected; a link has its own (Open, Open to the right, Copy link). The
            // box, the header and menus keep theirs; Shift + right-click is the browser's own.
            oncontextmenu: {
                let ctx_session = session.clone();
                move |e: MouseEvent| {
                    if shielded {
                        e.prevent_default();
                        e.stop_propagation();
                        return;
                    }
                    if e.modifiers().shift() {
                        return;
                    }
                    let c = e.client_coordinates();
                    let target = web_sys::window()
                        .and_then(|w| w.document())
                        .and_then(|d| d.element_from_point(c.x as f32, c.y as f32));
                    let skip = target.as_ref().is_some_and(|t| t.closest("textarea, input, .composer, .pane-header, .chat-menu, .code-widget").ok().flatten().is_some());
                    if skip {
                        return;
                    }
                    e.prevent_default();
                    let link = target.as_ref().and_then(|t| t.closest("a[href], a[data-ss-href]").ok().flatten());
                    let over = match link {
                        Some(a) => Some(link_items(&a, ctx_session.clone())),
                        None => {
                            let sel = web_sys::window().and_then(|w| w.get_selection().ok().flatten()).and_then(|s| s.to_string().as_string()).unwrap_or_default();
                            (!sel.trim().is_empty()).then(|| {
                                use super::chat_actions::{MenuAction, MenuItem};
                                let mut v = vec![MenuItem { label: "Copy", key: "Ctrl C", icon: "copy", intent: MenuAction::Copy(sel) }];
                                v.extend(items_ctx.iter().cloned());
                                v
                            })
                        }
                    };
                    overlay.toggle_or_open(make_menu_body(
                        PaneMenuKind::Context,
                        anchor_point(c.x, c.y, zoom),
                        over.unwrap_or_else(|| items_ctx.clone()),
                        None,
                        Some("Shift + right-click: the browser's own menu".to_owned()),
                    ));
                }
            },
            if def.is_some() {
                div { class: match (top_title, renaming_here, floating, out.has(Part::Margins)) {
                        (false, true, _, false) => "pane-header relative h-[46px] shrink-0 flex items-center gap-2 px-4 border-b border-raised cursor-default",
                        (false, true, _, true) => "pane-header relative h-[46px] shrink-0 flex items-center gap-2 px-1 justify-end border-b border-raised cursor-default",
                        (true, true, _, _) => "pane-header top-title relative h-[74px] shrink-0 flex flex-col border-b border-raised cursor-default",
                        (false, false, true, false) => "pane-header relative h-[46px] shrink-0 flex items-center gap-2 px-4 border-b border-raised cursor-move",
                        (false, false, false, false) => "pane-header relative h-[46px] shrink-0 flex items-center gap-2 px-4 border-b border-raised cursor-grab active:cursor-grabbing",
                        // Item 75: at the very narrowest the side margins narrow so × stays whole.
                        (false, false, true, true) => "pane-header relative h-[46px] shrink-0 flex items-center gap-2 px-1 justify-end border-b border-raised cursor-move",
                        (false, false, false, true) => "pane-header relative h-[46px] shrink-0 flex items-center gap-2 px-1 justify-end border-b border-raised cursor-grab active:cursor-grabbing",
                        // Panel Top Session Title: two lines, the name across the whole pane above the rest.
                        (true, false, true, _) => "pane-header top-title relative h-[74px] shrink-0 flex flex-col border-b border-raised cursor-move",
                        (true, false, false, _) => "pane-header top-title relative h-[74px] shrink-0 flex flex-col border-b border-raised cursor-grab active:cursor-grabbing",
                    },
                    "data-session": session.clone(),
                    // What gave way, only while something did.
                    "data-out": head_out.clone(),
                    style: head_style.clone(),
                    onmounted: { let h = head_el.clone(); move |e: MountedEvent| { *h.borrow_mut() = e.data().downcast::<web_sys::Element>().cloned(); } },
                    onresize: on_head_resize.clone(),
                    // Drag the header onto another pane's edge to move this pane; a float's header
                    // moves the float itself. Disabled while inline-renaming so click-drag selects text.
                    draggable: if floating || renaming_here { "false" } else { "true" },
                    onpointerdown: { let f = float.clone(); let p = pane.clone(); move |e: PointerEvent| header_down(&e, f.as_deref(), &p, float_drag, ws_sig) },
                    ondragstart: {
                        let p = pane.clone();
                        move |e: DragEvent| {
                            if floating || renaming_here || super::chat_actions::drag_from_editable(&e) {
                                e.prevent_default();
                            } else {
                                dragging.set(Some(Drag::Pane(p.clone())));
                            }
                        }
                    },
                    ondragend: move |_| { dragging.set(None); drop_zone.set(None); },
                    oncontextmenu: move |e: MouseEvent| {
                        e.prevent_default();
                        e.stop_propagation();
                        let c = e.client_coordinates();
                        overlay.toggle_or_open(make_menu_head(
                            PaneMenuKind::Context,
                            anchor_point(c.x, c.y, zoom),
                            items_head_ctx.clone(),
                            None,
                            Some("Shift + right-click: the browser's own menu".to_owned()),
                        ));
                    },
                    if let Some((title_part, rest_part)) = head_parts {
                        if top_title {
                            div { class: "pane-top-title min-w-0 h-[34px] shrink-0 flex items-end gap-2 px-4 pb-[2px] whitespace-nowrap", {title_part} }
                            div { class: if out.has(Part::Margins) { "pane-head-row relative min-w-0 flex-1 flex items-center justify-end gap-2 px-1" } else { "pane-head-row relative min-w-0 flex-1 flex items-center gap-2 px-4" }, {rest_part} }
                        } else {
                            {title_part}
                            {rest_part}
                        }
                    }
                }
            }
            // "Give this chat a mailbox?" from the menu, while the mail button is in it.
            if mail_ask() {
                if let Some(s) = session.clone() {
                    super::mail::MailboxDialog { session: s, on_close: move |_| mail_ask.set(false) }
                }
            }
            // The mail view: out over the right of the pane, under its header.
            if kind_id == "chat" && try_consume_context::<super::mail::MailCtx>().is_some_and(|m| m.views.read().contains(&pane)) {
                if let Some(s) = session.clone() {
                    super::mail::MailView { key: "{pane}-{s}", pane: pane.clone(), session: s }
                }
            }
            if def.is_none() {
                // An empty pane has the frame's header too: what it is, its menu, ×.
                div { class: match (floating, out.has(Part::Margins)) {
                        (true, false) => "pane-header empty-header relative h-[46px] shrink-0 flex items-center gap-2 px-4 border-b border-raised cursor-move",
                        (false, false) => "pane-header empty-header relative h-[46px] shrink-0 flex items-center gap-2 px-4 border-b border-raised cursor-grab active:cursor-grabbing",
                        (true, true) => "pane-header empty-header relative h-[46px] shrink-0 flex items-center gap-2 px-1 justify-end border-b border-raised cursor-move",
                        (false, true) => "pane-header empty-header relative h-[46px] shrink-0 flex items-center gap-2 px-1 justify-end border-b border-raised cursor-grab active:cursor-grabbing",
                    },
                    "data-out": head_out.clone(),
                    onmounted: { let h = head_el.clone(); move |e: MountedEvent| { *h.borrow_mut() = e.data().downcast::<web_sys::Element>().cloned(); } },
                    onresize: on_head_resize.clone(),
                    draggable: if floating { "false" } else { "true" },
                    onpointerdown: { let f = float.clone(); let p = pane.clone(); move |e: PointerEvent| header_down(&e, f.as_deref(), &p, float_drag, ws_sig) },
                    ondragstart: { let p = pane.clone(); move |e: DragEvent| if floating { e.prevent_default() } else { dragging.set(Some(Drag::Pane(p.clone()))) } },
                    ondragend: move |_| { dragging.set(None); drop_zone.set(None); },
                    oncontextmenu: move |e: MouseEvent| {
                        e.prevent_default();
                        e.stop_propagation();
                        let c = e.client_coordinates();
                        overlay.toggle_or_open(make_menu_empty_head(
                            PaneMenuKind::Context,
                            anchor_point(c.x, c.y, zoom),
                            items_empty_ctx.clone(),
                            None,
                            Some("Shift + right-click: the browser's own menu".to_owned()),
                        ));
                    },
                    if !out.has(Part::Name) {
                        // Kept whole while the header can give way (it leaves as one part); flag off, as before.
                        span { class: if gives_way { "pane-icon pane-title shrink-0 text-fg-dim font-semibold text-[13.5px]" } else { "pane-icon pane-title text-fg-dim font-semibold text-[13.5px]" }, "Empty pane" }
                    }
                    if !out.has(Part::Margins) {
                        span { class: "ml-auto" }
                    }
                    if !out.has(Part::Float) {
                        PaneFloat { pane: pane.clone(), floating }
                    }
                    if !out.has(Part::Lock) {
                        PaneLock { pane: pane.clone(), locked }
                    }
                    if !out.has(Part::More) {
                        if let Some(ref dh) = display_host {
                            {dh.render_pane_badge_slot(&tab_id, &pane, &pane_host_ops)}
                        }
                    }
                    if !out.has(Part::More) {
                        div { class: "relative shrink-0",
                            button { class: "header-more size-7 grid place-items-center rounded-[7px] border border-line2 bg-card text-fg-dim cursor-pointer hover:text-fg",
                                title: "Split, move, close, change",
                                onmounted: { let m = empty_more_el.clone(); move |e: MountedEvent| { *m.borrow_mut() = e.data().downcast::<web_sys::Element>().cloned(); } },
                                onclick: {
                                    let empty_more_el = empty_more_el.clone();
                                    let items_empty_more = items_empty_more.clone();
                                    let make_menu_empty_more = make_menu_empty_more.clone();
                                    move |_| {
                                        let anchor = below_right_for_element(&empty_more_el.borrow(), zoom);
                                        overlay.toggle_or_open(make_menu_empty_more(
                                            PaneMenuKind::More,
                                            anchor,
                                            items_empty_more.clone(),
                                            None,
                                            None,
                                        ));
                                    }
                                },
                                "⋯"
                            }
                            MoreDots { lock: dot_lock, mail: false }
                        }
                    }
                    button { class: "pane-close shrink-0 size-7 grid place-items-center rounded-[7px] text-muted cursor-pointer hover:text-fg hover:bg-card",
                        title: "Close pane (Alt W)",
                        onclick: {
                            let p = pane.clone();
                            move |_| on_intent.call(ChatIntent::PaneClose { pane: p.clone() })
                        },
                        "×"
                    }
                }
            }
            match def {
                // A view with no folder asks with the one folder chooser; nothing is bound
                // until a folder is picked.
                Some(d) if d.needs_folder && folder.is_empty() => rsx! {
                    div { class: "flex-1 min-h-0 flex flex-col items-center justify-center gap-3 p-6",
                        div { class: "text-fg-strong font-semibold text-[14px]", "Which folder should {d.name} show?" }
                        super::open_box::FolderChooser {
                            purpose: crate::model::FolderPurpose::View { pane: pane.clone(), kind: wire::WidgetKind::new(d.id) },
                            inline: true,
                            on_close: move |_| {},
                        }
                    }
                },
                // Keyed by what it shows: another chat or folder is a fresh body (its hooks, its memo).
                Some(d) => rsx! { WidgetPart { key: "{pane}-{d.id}-{session.clone().unwrap_or_default()}-{folder}", part: d.body, props: props.clone() } },
                None if widget.as_ref().and_then(|w| super::registry::disabled_feature_pane_name(w.kind.id())).is_some() => {
                    let view_name = widget
                        .as_ref()
                        .and_then(|w| super::registry::disabled_feature_pane_name(w.kind.id()))
                        .unwrap_or("Prototype view");
                    rsx! {
                        div { class: "prototype-pane-off flex-1 min-h-0 flex flex-col items-center justify-center gap-2 p-6 text-center",
                            div { class: "text-fg-strong font-semibold text-[14px]", "Prototype view turned off" }
                            div { class: "text-muted text-[12.5px] max-w-[340px] leading-relaxed",
                                "{view_name} is turned off in Settings -> Advanced -> Prototypes. Re-enable it there or use the pane menu to switch this slot."
                            }
                        }
                    }
                }
                None => {
                    use super::widgets::folder_name;
                    let mut picking = ctx.picking;
                    let mut pick_folder = ctx.pick_folder;
                    let hint = ctx.pane_hint.read().get(&pane).cloned().filter(|h| !h.folder.is_empty());
                    let hint_folder = hint.as_ref().map(|h| h.folder.clone());
                    // Changed to a chat: the folder's chats, newest first, or a new one here.
                    let folder_chats: Vec<(SessionId, String, AgentKind, String, bool, Option<wire::icon::Icon>, String)> = match hint.as_ref().filter(|h| h.chat) {
                        Some(h) => {
                            let mut v: Vec<_> = ctx.sessions.read().sessions.iter()
                                .filter(|e| e.folder.path == h.folder && e.archived_at.is_none())
                                .map(|e| (e.session_id.clone(), e.shown_name(), e.kind, e.updated_at.clone(), e.state == SessionState::Closed, e.icon.clone(), e.agent.0.to_string()))
                                .collect();
                            v.sort_by(|a, b| b.3.cmp(&a.3));
                            v
                        }
                        None => vec![],
                    };
                    let chat_choice = hint.as_ref().is_some_and(|h| h.chat);
                    // This tab's empty folders: each offers Start new and Get recent.
                    let empty_folders: Vec<String> = {
                        let w = ws_sig.read();
                        let tab_project = pane_tab(&w, &pane).and_then(|t| project_of(&w, t)).cloned();
                        let list = ctx.sessions.read();
                        let has = |f: &str| list.sessions.iter().any(|e| e.archived_at.is_none() && e.folder.path == f && ws::chat_in_view(tab_project.as_ref(), e));
                        let candidates: Vec<String> = match &tab_project {
                            Some(p) => p.folders.clone(),
                            None => try_consume_context::<super::open_box::OpenCtx>()
                                .map(|o| o.folders.read().folders.iter().filter(|f| f.listed == Some(true)).map(|f| f.path.clone()).collect())
                                .unwrap_or_default(),
                        };
                        let mut v: Vec<String> = candidates.into_iter().filter(|f| !has(f)).collect();
                        v.truncate(4);
                        if chat_choice { vec![] } else { v }
                    };
                    rsx! {
                        div { class: "empty-pane flex-1 flex flex-col items-center justify-center gap-3",
                            div { class: "text-fg-strong text-[14.5px] font-semibold", "Show something here" }
                            match (ctx.notice)() {
                                Some(n) if focused => rsx! { div { class: "start-notice text-fg-dim", "{n}" } },
                                _ if chat_choice => rsx! { div { class: "text-faint", "Pick a chat from this folder, or start a new one here." } },
                                _ if { let w = ws_sig.read(); pane_tab(&w, &pane).and_then(|t| project_of(&w, t)).is_some_and(|p| p.folders.is_empty()) } => rsx! {
                                    div { class: "text-faint", "This project has no folders yet: add one, or start with a chat, Git or Code." }
                                },
                                _ => rsx! {},
                            }
                            // One box to open anything: Open…, for this pane.
                            button { class: "empty-open h-8 w-[min(380px,90%)] inline-flex items-center gap-2 px-3 rounded-[8px] border border-line2 bg-bg text-faint text-[12.5px] cursor-text hover:border-blue/60",
                                onclick: {
                                    let p = pane.clone();
                                    move |_| {
                                        if let Some(tab) = active_mut(&mut ws_sig.write()) {
                                            tab.focused = p.clone();
                                        }
                                        own_pick(&p);
                                        on_intent.call(ChatIntent::OpenBox(Some(crate::model::OpenMode::Anything)));
                                    }
                                },
                                span { class: "text-muted flex", Glyph { name: "search" } }
                                span { class: "truncate", "Open a chat, folder or conversation" }
                                span { class: "ml-auto kbd", "Ctrl K" }
                            }
                            if !empty_folders.is_empty() {
                                div { class: "empty-folders flex flex-col gap-1.5 w-[min(460px,92%)]",
                                    div { class: "text-faint text-[11px] font-semibold tracking-widest", "EMPTY FOLDERS IN THIS TAB" }
                                    for f in empty_folders.iter().cloned() {
                                        {
                                            let (f1, f2) = (f.clone(), f.clone());
                                            rsx! {
                                                div { key: "{f}", class: "empty-folder-row flex items-center gap-2 px-3 py-1.5 rounded-[8px] border border-line2 bg-card text-[12.5px]",
                                                    "data-folder": "{f}",
                                                    span { class: "text-muted flex", FolderIcon {} }
                                                    span { class: "truncate text-fg", title: "{f}", "{folder_name(&f)}" }
                                                    button { class: "folder-start-new ml-auto shrink-0 inline-flex items-center gap-1 h-6 px-2 rounded-md border border-line2 text-fg text-[11.5px] cursor-pointer hover:border-blue",
                                                        title: "A new chat in this folder",
                                                        onclick: {
                                                            let p = pane.clone();
                                                            move |_| {
                                                                if let Some(tab) = active_mut(&mut ws_sig.write()) {
                                                                    tab.focused = p.clone();
                                                                }
                                                                own_pick(&p);
                                                                on_intent.call(ChatIntent::NewChatIn { folder: f1.clone() });
                                                            }
                                                        },
                                                        Glyph { name: "plus" } "Start new"
                                                    }
                                                    button { class: "folder-get-recent shrink-0 inline-flex items-center gap-1 h-6 px-2 rounded-md border border-line2 text-fg text-[11.5px] cursor-pointer hover:border-blue",
                                                        title: "This folder's earlier conversations, in the list's Recent",
                                                        onclick: move |_| on_intent.call(ChatIntent::GetRecent { folder: f2.clone() }),
                                                        Glyph { name: "search" } "Get recent"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if chat_choice {
                                div { class: "chat-choice flex flex-col gap-1.5 w-[min(420px,90%)]",
                                    div { class: "text-faint text-[11px] font-semibold tracking-widest truncate", "CHATS IN {folder_name(hint_folder.as_deref().unwrap_or_default()).to_uppercase()}" }
                                    div { class: "flex flex-col gap-1 max-h-[240px] overflow-y-auto",
                                        for (sid, name, kind, _, down, icon, agent) in folder_chats.iter().cloned() {
                                            {
                                                let p = pane.clone();
                                                rsx! {
                                                    button { key: "{sid.0}", class: "chat-choice-row flex items-center gap-2 text-left px-3 py-2 rounded-[8px] border border-line2 bg-card text-[12.5px] text-fg cursor-pointer hover:border-blue",
                                                        "data-session": "{sid.0}",
                                                        onclick: move |_| {
                                                            {
                                                                let mut w = ws_sig.write();
                                                                if let Some(tab) = active_mut(&mut w) {
                                                                    ws::set_session(tab, &p, Some(sid.0.to_string()));
                                                                    tab.focused = p.clone();
                                                                }
                                                            }
                                                            on_intent.call(ChatIntent::EnsureLog { session_id: sid.clone() });
                                                        },
                                                        super::icon_picker::ChatMark { icon, kind, size: 18, agent }
                                                        span { class: "truncate", "{name}" }
                                                        span { class: "ml-auto shrink-0 text-faint text-[11px]", if down { "shut down" } else { "running" } }
                                                    }
                                                }
                                            }
                                        }
                                        if folder_chats.is_empty() {
                                            div { class: "text-faint text-[12px]", "No chats in this folder yet." }
                                        }
                                    }
                                    button { class: "new-session-here h-8 px-3 rounded-[8px] border border-dashed border-blue/60 text-blue text-[12.5px] cursor-pointer hover:border-blue",
                                        onclick: {
                                            let f = hint_folder.clone();
                                            let p = pane.clone();
                                            move |_| {
                                                if let Some(tab) = active_mut(&mut ws_sig.write()) {
                                                    tab.focused = p.clone();
                                                }
                                                own_pick(&p);
                                                pick_folder.set(f.clone());
                                                picking.set(true);
                                            }
                                        },
                                        "New chat here"
                                    }
                                }
                            }
                            // What the pane can hold: every kind in the registry.
                            div { class: "widget-choices flex flex-wrap justify-center gap-2.5 mt-1 max-w-full px-3",
                                for d in reg::registry() {
                                    {
                                        let p = pane.clone();
                                        let f = hint_folder.clone();
                                        rsx! {
                                            button { key: "{d.id}", class: "widget-choice size-[78px] flex flex-col items-center justify-center gap-1.5 rounded-[10px] border border-line2 bg-card text-fg text-[12.5px] cursor-pointer hover:border-blue",
                                                "data-kind": "{d.id}", "data-needs-folder": if d.needs_folder { "yes" } else { "no" }, title: "{d.blurb}",
                                                onclick: move |_| {
                                                    if active(&ws_sig.peek()).is_some_and(|t| ws::locked(t, &p))
                                                        && !crate::panelock::explicit_choice(&ChatIntent::ChangePane { pane: p.clone(), to: d.id.to_owned() }, &p,
                                                            true, None) {
                                                        shake_lock(lock_shake, p.clone());
                                                        return;
                                                    }
                                                    if d.id == "chat" {
                                                        if let Some(tab) = active_mut(&mut ws_sig.write()) {
                                                            tab.focused = p.clone();
                                                        }
                                                        own_pick(&p);
                                                        pick_folder.set(f.clone());
                                                        picking.set(true);
                                                    } else {
                                                        on_intent.call(ChatIntent::PaneWidget { pane: p.clone(), kind: Some(wire::WidgetKind::new(d.id)), folder: None, open: None });
                                                    }
                                                },
                                                span { class: "{d.tint}", Glyph { name: d.glyph } }
                                                "{d.name}"
                                            }
                                        }
                                    }
                                }
                            }
                            div { class: "text-faint text-[12px]", "or drag a chat here from the list" }
                        }
                    }
                }
            }
            // Moving: a click places the pane being moved where the lit half says.
            if let Some(src) = moving_src.clone() {
                div { class: if src == pane { "move-source absolute inset-0 z-20 bg-blue/5 border-2 border-dashed border-blue/50 rounded-[6px] cursor-not-allowed" } else { "move-target absolute inset-0 z-20 cursor-copy" },
                    onclick: move |e| {
                        e.stop_propagation();
                        let src = src.clone();
                        let z = drop_zone.peek().clone().filter(|(p, _)| *p == p_click).map(|(_, z)| z);
                        moving.set(None);
                        drop_zone.set(None);
                        if src == p_click {
                            return;
                        }
                        if matches!(z, None | Some(Zone::Center)) && active(&ws_sig.peek()).is_some_and(|t| ws::locked(t, &p_click)) {
                            shake_lock(lock_shake, p_click.clone());
                            return;
                        }
                        let side = match z {
                            None | Some(Zone::Center) => None,
                            Some(Zone::Left) => Some((SplitDir::Row, true)),
                            Some(Zone::Right) => Some((SplitDir::Row, false)),
                            Some(Zone::Top) => Some((SplitDir::Column, true)),
                            Some(Zone::Bottom) => Some((SplitDir::Column, false)),
                        };
                        let mut w = ws_sig.write();
                        let Some(tab) = active_mut(&mut w) else { return };
                        if let Some(n) = ws::move_pane(tab, &src, &p_click, side) {
                            tab.focused = n;
                        }
                    },
                }
            }
            // The half a dropped chat will take, lit before you let go.
            if let Some(z) = zone {
                div { class: match z {
                        Zone::Center => "drop-zone absolute inset-1 rounded-[10px] bg-blue/10 border border-blue/60 pointer-events-none",
                        Zone::Left => "drop-zone absolute inset-y-1 left-1 w-1/2 rounded-[10px] bg-blue/15 border border-blue/70 pointer-events-none",
                        Zone::Right => "drop-zone absolute inset-y-1 right-1 w-1/2 rounded-[10px] bg-blue/15 border border-blue/70 pointer-events-none",
                        Zone::Top => "drop-zone absolute inset-x-1 top-1 h-1/2 rounded-[10px] bg-blue/15 border border-blue/70 pointer-events-none",
                        Zone::Bottom => "drop-zone absolute inset-x-1 bottom-1 h-1/2 rounded-[10px] bg-blue/15 border border-blue/70 pointer-events-none",
                    },
                    "data-zone": "{z:?}",
                }
            }
        }
    }
}

/// The dot on ⋯ while something switched on has moved into it: amber, the pane is locked; blue, mail is
/// waiting. Nothing while nothing switched on is inside.
#[component]
fn MoreDots(lock: bool, mail: bool) -> Element {
    rsx! {
        if lock {
            span { class: "more-dot pointer-events-none absolute -top-[3px] -right-[3px] size-3 rounded-full bg-yellow border-2 border-bg",
                "data-dot": "lock" }
        }
        if mail {
            span { class: if lock { "more-dot pointer-events-none absolute -top-[3px] right-[7px] size-3 rounded-full bg-blue border-2 border-bg" } else { "more-dot pointer-events-none absolute -top-[3px] -right-[3px] size-3 rounded-full bg-blue border-2 border-bg" },
                "data-dot": "mail" }
        }
    }
}

/// Which parts a pane's header has, whatever is out of it now.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
struct HeadHas {
    icon: bool,
    name: bool,
    folder: bool,
    branch: bool,
    copy_of: bool,
    badges: bool,
    mail: bool,
    mail_name: bool,
}

/// The widths of a header's parts as last drawn, kept while a part is out so it can come back when there is
/// room: each measured when it is in the row, in the element's own px.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
struct HeadSeen {
    icon: Option<f64>,
    name: Option<f64>,
    /// The least of a name that shortens with "…": the `--name-least` its element keeps while the header gives way.
    name_el: Option<f64>,
    folder: Option<f64>,
    /// The folder half's least (its icon, margins and a few letters): its `min-width` while the header gives way.
    folder_pill_least: Option<f64>,
    copy_of: Option<f64>,
    branch: Option<f64>,
    badges: Option<f64>,
    mail: Option<f64>,
    mail_name: Option<f64>,
    float: Option<f64>,
    lock: Option<f64>,
    more: Option<f64>,
    close: Option<f64>,
}

/// The least text a shortened folder keeps (a few letters and "…").
const FOLDER_LEAST: f64 = 44.0;

impl HeadSeen {
    /// Reads the row's parts in order: the icon, the name (every element before the pill or the spacer), the pill and
    /// "worktree of …", the spacer, the badges (every element after it before the buttons), mail, Float, Lock, ⋯, ×.
    /// Menus and dialogs drawn in the row (out of its flow) and hidden elements are not parts.
    fn measure(&mut self, row: &web_sys::Element) {
        use wasm_bindgen::JsCast;
        let win = web_sys::window();
        let width = |e: &web_sys::Element| e.dyn_ref::<web_sys::HtmlElement>().map(|h| h.offset_width() as f64).unwrap_or(0.0);
        let (mut stage, mut name, mut names, mut badges, mut nbadges, mut display_badge_extra) = (0, 0.0f64, 0, 0.0f64, 0, 0.0f64);
        let mut next = row.first_element_child();
        while let Some(k) = next {
            next = k.next_element_sibling();
            let style = win.as_ref().and_then(|w| w.get_computed_style(&k).ok().flatten());
            let prop = |n: &str| style.as_ref().and_then(|c| c.get_property_value(n).ok()).unwrap_or_default();
            // Hidden, or out of the row's flow (a menu, a dialog, the click-away cover).
            if prop("display") == "none" || matches!(prop("position").as_str(), "absolute" | "fixed") {
                continue;
            }
            let cl = k.class_list();
            let w = width(&k);
            if cl.contains("pane-icon") && !cl.contains("pane-title") {
                self.icon = Some(w);
            } else if cl.contains("pill-pair") {
                stage = stage.max(1);
                let branch = k.query_selector(".branch-pill").ok().flatten();
                if let Some(b) = &branch {
                    self.branch = Some(width(b));
                }
                if let Some(f) = k.query_selector(".folder-pill").ok().flatten() {
                    // Its margins, its icon and the gap after it (read from its style: a pill squeezed narrower than
                    // them, as a crowded header did before this fix, would hide them), and a few letters of the name.
                    let fs = win.as_ref().and_then(|w| w.get_computed_style(&f).ok().flatten());
                    let px = |n: &str| fs.as_ref().and_then(|c| c.get_property_value(n).ok()).and_then(|v| v.trim_end_matches("px").parse::<f64>().ok()).unwrap_or(0.0);
                    let icon = f.first_element_child().map(|i| width(&i)).unwrap_or(0.0);
                    let text: Option<web_sys::Element> = f.query_selector(".truncate").ok().flatten();
                    let tn = text.as_ref().map(|t| t.scroll_width() as f64).unwrap_or(0.0);
                    let least = px("padding-left") + px("padding-right") + icon + px("column-gap") + tn.min(FOLDER_LEAST);
                    self.folder_pill_least = Some(least);
                    // The pill's border, one px each side.
                    self.folder = Some(least + 2.0);
                }
            } else if cl.contains("pill-copy-of") {
                self.copy_of = Some(w);
            } else if cl.contains("ml-auto") {
                stage = 2;
            } else if cl.contains("mail-btn") {
                stage = 3;
                // The mailbox's name: the button's text in mono (the class the checks read too).
                match k.query_selector(".font-mono").ok().flatten() {
                    Some(n) => {
                        // The name and the gap before it (`gap-1.5`).
                        let nw = width(&n) + 6.0;
                        self.mail_name = Some(nw);
                        self.mail = Some(w - nw);
                    }
                    None => self.mail = Some(w),
                }
            } else if cl.contains("pane-float") {
                stage = 3;
                self.float = Some(w);
            } else if cl.contains("pane-lock") {
                stage = 3;
                self.lock = Some(w);
            } else if cl.contains("display-pane-badge") {
                stage = 3;
                if w > 0.0 {
                    display_badge_extra += w + super::header_fit::GAP;
                }
            } else if let Some(m) = k.query_selector(".header-more").ok().flatten() {
                // The button itself, not the box around it: with its menu open that box measured the menu's width
                // once, and ⋯, kept out on that width, was never read again.
                stage = 3;
                self.more = Some(width(&m));
            } else if cl.contains("pane-close") {
                stage = 4;
                self.close = Some(w);
            } else if stage == 0 {
                // The name: one that shortens with "…" keeps about a word, a title that doesn't all of itself.
                let least = if cl.contains("truncate") {
                    let l = (k.scroll_width() as f64).min(super::registry::NAME_LEAST);
                    self.name_el = Some(l);
                    l
                } else {
                    // Its whole width, even where a crowded row has squeezed it (Settings' scope chip).
                    w.max(k.scroll_width() as f64)
                };
                name += least;
                names += 1;
            } else if stage == 2 {
                badges += w;
                nbadges += 1;
            }
        }
        if names > 0 {
            self.name = Some(name + super::header_fit::GAP * (names - 1) as f64);
        }
        if nbadges > 0 {
            self.badges = Some(badges + super::header_fit::GAP * (nbadges - 1) as f64);
        }
        if display_badge_extra > 0.0 {
            self.close = Some(self.close.unwrap_or(28.0) + display_badge_extra);
        }
    }

    /// The widths the order is worked out on: the parts the header has, at their last drawn width (a part never
    /// drawn yet counts as nothing: it is let in, measured, and goes again if it does not fit).
    fn widths(&self, has: HeadHas) -> super::header_fit::Widths {
        let pick = |on: bool, v: Option<f64>, or: f64| on.then(|| v.unwrap_or(or));
        super::header_fit::Widths {
            icon: pick(has.icon, self.icon, 22.0),
            name: pick(has.name, self.name, 0.0),
            folder: pick(has.folder, self.folder, 0.0),
            copy_of: pick(has.copy_of, self.copy_of, 0.0),
            branch: pick(has.branch, self.branch, 0.0),
            badges: pick(has.badges, self.badges, 0.0),
            mail: pick(has.mail, self.mail, 28.0),
            mail_name: pick(has.mail_name, self.mail_name, 0.0),
            float: self.float.unwrap_or(28.0),
            lock: self.lock.unwrap_or(28.0),
            more: self.more.unwrap_or(28.0),
            close: self.close.unwrap_or(28.0),
        }
    }
}

/// Measures the header's row as drawn and works out what is out of it at its width, through the one seam
/// (`header_fit::leave_out`): with `pane-crunch` off (`gives_way` false) nothing is measured and nothing is out.
fn refit_header(gives_way: bool, head: &Option<web_sys::Element>, width: f64, has: HeadHas, seen: &mut HeadSeen, mut out: Signal<super::header_fit::Out>) {
    let o = super::header_fit::leave_out(gives_way, width, || {
        if let Some(h) = head {
            // With Panel Top Session Title on, the buttons' row is the second line.
            let row = h.query_selector(":scope > .pane-head-row").ok().flatten().unwrap_or_else(|| h.clone());
            seen.measure(&row);
        }
        seen.widths(has)
    });
    if *out.peek() != o {
        out.set(o);
    }
}

/// A press on a floating pane's header: it focuses the pane, brings its float to the front and
/// moves the float with the pointer until it is let go. Not on the header's buttons, pills or fields.
fn header_down(e: &PointerEvent, float: Option<&str>, pane: &str, float_drag: Signal<Option<FloatDrag>>, mut ws_sig: Signal<Workspace>) {
    let Some(float) = float else { return };
    if e.trigger_button() != Some(dioxus::html::input_data::MouseButton::Primary) {
        return;
    }
    use wasm_bindgen::JsCast;
    let target = e.data().downcast::<web_sys::PointerEvent>().and_then(|p| p.target()).and_then(|t| t.dyn_into::<web_sys::Element>().ok());
    if target.as_ref().is_some_and(|t| t.closest("button, a, input, textarea, select, .pill-pair, .chat-menu, [contenteditable]").ok().flatten().is_some()) {
        return;
    }
    if active(&ws_sig.peek()).is_some_and(|t| t.focused != pane) {
        if let Some(tab) = active_mut(&mut ws_sig.write()) {
            tab.focused = pane.to_owned();
        }
    }
    hold_pointer(e);
    begin_float_drag(float_drag, ws_sig, float, ws::MOVE, e);
}

/// A link's own menu: a file the agent named opens as a click would, or in a Code view to
/// the right; a web address opens in a new tab. Copy link copies its full path or address.
fn link_items(a: &web_sys::Element, session: Option<String>) -> Vec<super::chat_actions::MenuItem> {
    use super::chat_actions::{MenuAction, MenuItem};
    let href = crate::safeshare::real_href(a);
    let is_file = a.class_list().contains("file-link");
    match (is_file, session) {
        (true, Some(sid)) => {
            let rel = a.get_attribute("data-rel").unwrap_or_default();
            let abs = a.get_attribute("data-abs").unwrap_or_default();
            let line = a.get_attribute("data-line").and_then(|l| l.parse().ok());
            let copy = if abs.is_empty() { rel.clone() } else { abs.clone() };
            vec![
                MenuItem { label: "Open", key: "click", icon: "play", intent: MenuAction::Intent(ChatIntent::OpenFile { session_id: sid.clone(), rel: rel.clone(), abs, line, editor: false }) },
                MenuItem { label: "Open to the right", key: "", icon: "split-right", intent: MenuAction::Intent(ChatIntent::OpenFileRight { session_id: sid, rel, line }) },
                MenuItem { label: "Copy link", key: "", icon: "copy", intent: MenuAction::Copy(copy) },
            ]
        }
        // A web address: the browser pane beside the link's pane, or its own browser tab.
        _ => vec![
            MenuItem { label: "Open", key: "click", icon: "play", intent: MenuAction::Intent(ChatIntent::OpenInBrowser { url: href.clone(), folder: None, from: super::file_link::pane_at(a) }) },
            MenuItem { label: "Open in a browser tab", key: "Ctrl click", icon: "external", intent: MenuAction::OpenUrl(href.clone()) },
            MenuItem { label: "Copy link", key: "", icon: "copy", intent: MenuAction::Copy(href) },
        ],
    }
}
