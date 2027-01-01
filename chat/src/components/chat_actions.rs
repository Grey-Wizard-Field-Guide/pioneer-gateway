//! The actions on a chat: the ⋯ menu (Rename, Shutdown, Archive; Restore for an archived chat), the
//! Start / Archive menu of a shut-down chat, the in-place name edit, the "Stop and …?" question and
//! the "Archived · Undo" bar. Shared by the left list and the thread's header.

use agent_client_protocol_schema::v1::SessionId;
use dioxus::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wire::{SessionEntry, SessionState};

use crate::model::ChatIntent;

/// Focus an element when it mounts (menus take the keys; the name edit takes the text).
pub(crate) fn focus_on_mount(e: MountedEvent) {
    if let Some(el) = e.data().downcast::<web_sys::Element>() {
        if let Ok(h) = el.clone().dyn_into::<web_sys::HtmlElement>() {
            let _ = h.focus();
        }
        if let Ok(i) = el.clone().dyn_into::<web_sys::HtmlInputElement>() {
            i.select();
        }
    }
}

/// Focus a dialog when it mounts, unless focus is already inside it (an input of its own took it with `autofocus`):
/// a dialog opened from a click that was then removed (New chat after the folder chooser) leaves focus on the page's
/// body, where its own Escape never reaches it.
pub(crate) fn focus_dialog_on_mount(e: MountedEvent) {
    let Some(el) = e.data().downcast::<web_sys::Element>().cloned() else { return };
    let inside = web_sys::window().and_then(|w| w.document()).and_then(|d| d.active_element()).is_some_and(|a| el.contains(Some(&a)));
    if !inside {
        if let Ok(h) = el.dyn_into::<web_sys::HtmlElement>() {
            let _ = h.focus();
        }
    }
}

/// A menu kept inside the window: opened near the bottom edge it moves up as far as it needs (never
/// above the window's top), and one taller than the window scrolls; the same at the left and right edges.
/// One taller than the window opened in the upper half stays where it opened (under the button that opened
/// it) and scrolls in the room below; opened in the lower half it moves to the top and scrolls.
/// One running past the top moves down. It sets only `transform`, `max-height` and `overflow-y` on the box's
/// own style (a menu placed at the pointer keeps its `left`/`top`), and clears them first, so it can be run
/// again when the menu's contents change. Every menu's box is a [`MenuBox`], which runs it.
pub(crate) fn fit_in_window(el: &web_sys::Element) {
    let Some(w) = web_sys::window() else { return };
    let Some(he) = el.dyn_ref::<web_sys::HtmlElement>() else { return };
    let vh = w.inner_height().ok().and_then(|v| v.as_f64()).unwrap_or(0.0);
    let vw = w.inner_width().ok().and_then(|v| v.as_f64()).unwrap_or(0.0);
    if vh <= 0.0 || vw <= 0.0 {
        return;
    }
    let st = he.style();
    let scrolled = el.scroll_top();
    for p in ["transform", "max-height", "overflow-y"] {
        let _ = st.remove_property(p);
    }
    let r = el.get_bounding_client_rect();
    // The page's text size zooms it (`zoom` on the page's root, chat_page): the box's rectangle and the window are in
    // the window's pixels, but what is set below is in the box's own CSS pixels, which scales it again. At any
    // size but the usual, a translate or max-height in window pixels missed by the zoom, and a tall ⋯ menu ran past
    // the window's foot, Fork and the items under it out of reach (3rd Party Manager on test).
    let z = css_zoom(el);
    let pad = 8.0;
    let (h, room, below) = (r.height(), vh - 2.0 * pad, vh - pad - r.top());
    let mut dy = 0.0;
    if r.top() < pad {
        dy = pad - r.top();
    } else if h > below {
        if h <= room {
            dy = below - h;
        } else if below < room / 2.0 {
            dy = pad - r.top();
        }
    }
    let mut dx = 0.0;
    if r.right() > vw - pad {
        dx = -(r.right() - (vw - pad)).min((r.left() - pad).max(0.0));
    } else if r.left() < pad {
        dx = pad - r.left();
    }
    if dx != 0.0 || dy != 0.0 {
        let _ = st.set_property("transform", &format!("translate({}px, {}px)", dx / z, dy / z));
    }
    let top = r.top() + dy;
    if top + h > vh - pad + 0.5 {
        let _ = st.set_property("max-height", &format!("{}px", (vh - pad - top) / z));
        let _ = st.set_property("overflow-y", "auto");
    }
    el.set_scroll_top(scrolled);
}

/// The zoom an element is drawn at (`currentCSSZoom`: every `zoom` above it multiplied); 1 where the browser does
/// not say.
pub(crate) fn css_zoom(el: &web_sys::Element) -> f64 {
    js_sys::Reflect::get(el, &wasm_bindgen::JsValue::from_str("currentCSSZoom"))
        .ok()
        .and_then(|v| v.as_f64())
        .filter(|z| z.is_finite() && *z > 0.0)
        .unwrap_or(1.0)
}

/// A menu box's watch on its own contents and viewport size: the mutation observer, its callback,
/// and the window `resize` listener (explicitly removed on unmount so no listeners ever leak).
struct MenuWatch {
    observer: web_sys::MutationObserver,
    _mut_cb: Closure<dyn FnMut(js_sys::Array, web_sys::MutationObserver)>,
    resize_cb: Option<Closure<dyn FnMut(web_sys::Event)>>,
}

impl MenuWatch {
    fn teardown(self) {
        self.observer.disconnect();
        if let Some(cb) = self.resize_cb {
            if let Some(w) = web_sys::window() {
                let _ = w.remove_event_listener_with_callback("resize", cb.as_ref().unchecked_ref());
            }
        }
    }
}

type Watch = Rc<RefCell<Option<MenuWatch>>>;

/// The box every menu in the Editor is drawn in: the ⋯ and right-click menus (ActionMenu), the
/// tab bar's + and » menus, a tab's and the rail's right-click menus, the branch menu, a machine row's note
/// and the player's speed menu. It is kept inside the window ([`fit_in_window`]) when it mounts, whenever
/// its contents change while it is open (the + menu's projects can arrive after it opens), and when the
/// window resizes, so none of them runs past an edge, and one taller than the window scrolls. A click inside
/// stays inside.
#[component]
pub fn MenuBox(
    /// Its classes: where it sits (`absolute top-[34px] left-0`, `fixed`, …) and how it looks.
    class: String,
    /// Its own style (a menu at the pointer: `left: …px; top: …px`).
    #[props(default)] style: Option<String>,
    /// Its `data-dialog` name, when the checks or the keys look for it.
    #[props(default)] dialog: Option<String>,
    /// The pane this top-level overlay menu belongs to, when rendered outside `.pane`.
    #[props(default)] pane: Option<String>,
    #[props(default)] role: Option<String>,
    /// Takes the keys when it opens (focused, `tabindex` 0).
    #[props(default)] focus: bool,
    #[props(default)] onkeydown: Option<EventHandler<KeyboardEvent>>,
    children: Element,
) -> Element {
    let watch: Watch = use_hook(|| Rc::new(RefCell::new(None)));
    use_drop({
        let watch = watch.clone();
        move || {
            if let Some(w) = watch.borrow_mut().take() {
                w.teardown();
            }
        }
    });
    rsx! {
        div { class: "menu-box {class}", style, "data-dialog": dialog, "data-pane": pane, role,
            tabindex: if focus { Some("0") } else { None },
            onmounted: move |e: MountedEvent| {
                if let Some(el) = e.data().downcast::<web_sys::Element>() {
                    fit_in_window(el);
                    let again = el.clone();
                    let cb = Closure::<dyn FnMut(js_sys::Array, web_sys::MutationObserver)>::new(move |_, _| fit_in_window(&again));
                    if let Ok(o) = web_sys::MutationObserver::new(cb.as_ref().unchecked_ref()) {
                        let init = web_sys::MutationObserverInit::new();
                        init.set_child_list(true);
                        init.set_subtree(true);
                        init.set_character_data(true);
                        let _ = o.observe_with_options(el, &init);
                        let resize_cb = web_sys::window().and_then(|w| {
                            let el_r = el.clone();
                            let rcb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| fit_in_window(&el_r));
                            w.add_event_listener_with_callback("resize", rcb.as_ref().unchecked_ref()).ok().map(|_| rcb)
                        });
                        if let Some(old) = watch.borrow_mut().replace(MenuWatch { observer: o, _mut_cb: cb, resize_cb }) {
                            old.teardown();
                        }
                    }
                }
                if focus {
                    focus_on_mount(e);
                }
            },
            onclick: move |e| e.stop_propagation(),
            onkeydown: move |e: KeyboardEvent| if let Some(h) = onkeydown { h.call(e) },
            {children}
        }
    }
}

/// One entry in a menu.
#[derive(Clone, PartialEq, Debug)]
pub struct MenuItem {
    pub label: &'static str,
    pub key: &'static str,
    pub icon: &'static str,
    pub intent: MenuAction,
}

#[derive(Clone, PartialEq, Debug)]
pub enum MenuAction {
    Intent(ChatIntent),
    Rename,
    /// Put this text on the clipboard (Copy, Copy link).
    Copy(String),
    /// Open this address in a new browser tab (a web link's Open).
    OpenUrl(String),
    /// A group's heading: `label` is its title, `key` its note; not an item.
    Heading,
    /// Shown dimmed with why it can't be chosen now (Fork mid-turn, an agent that can't
    /// fork); a click does nothing.
    Off(String),
    /// A part of the pane's header that did not fit and is in the menu instead: it does what the part
    /// does there. `label` is the part's name (Mail, Branch, Folder, Archived, read-only).
    Header(HeaderEntry),
    /// Open the Roll dialog for this session (`roll-agent-preview` ON only).
    Roll(SessionId),
    /// Open the Convert-to-Agent modal for an unregistered session (`roll-agent-preview` ON only).
    ConvertToAgent(SessionId),
    /// Confirm setting this Registered Agent chat as Primary Agent (`agent-teams-preview` ON only).
    SetPrimaryAgent(SessionId),
    /// Nested flyout submenu (`context-menu-rethink` ON only).
    Submenu(Vec<MenuItem>),
}

/// A header part in the menu: what it shows beside its name, and what choosing it does.
#[derive(Clone, PartialEq, Debug)]
pub struct HeaderEntry {
    /// The mailbox's name, the branch, the folder (as the header draws them; Safe-Share masks the folder).
    pub detail: String,
    /// Mail waiting to go in (the mail button's blue count).
    pub count: u32,
    /// A note after it ("worktree of …", "give this chat a mailbox").
    pub note: String,
    pub act: HeaderAct,
}

/// What a header part does from the menu: as its button in the header.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum HeaderAct {
    /// A badge (Archived, read-only): it says what the chat is; nothing to do.
    Shows,
    /// The mail button: the mail view, out or back.
    MailView,
    /// The mail button of a chat with no mailbox: "Give this chat a mailbox?".
    MailNew,
    /// The branch half of the folder pill: the branch menu.
    Branch,
    /// The folder half: the folder's menu (or the folder chooser, for a view with none yet).
    Folder,
}

fn menu_contains_label(items: &[MenuItem], label: &str) -> bool {
    items.iter().any(|m| match &m.intent {
        MenuAction::Heading => false,
        MenuAction::Submenu(children) => m.label == label || menu_contains_label(children, label),
        _ => m.label == label,
    })
}

/// The pane menu's "Header · didn't fit" group, at the top of ⋯ and the right-click menu, only while a
/// part of the header is out of it. An entry the menu already holds elsewhere is not listed twice (Float and Lock
/// never come here: they are in the Pane group; Review changes is in the chat's own group when it is offered there).
pub fn header_group(entries: Vec<MenuItem>, rest: &[MenuItem]) -> Vec<MenuItem> {
    let fresh: Vec<MenuItem> = entries.into_iter().filter(|e| !menu_contains_label(rest, e.label)).collect();
    if fresh.is_empty() {
        return fresh;
    }
    let mut v = vec![heading("Header", "didn't fit")];
    v.extend(fresh);
    v
}

/// A group's heading in a menu.
pub fn heading(title: &'static str, note: &'static str) -> MenuItem {
    MenuItem { label: title, key: note, icon: "", intent: MenuAction::Heading }
}

/// Rewind to here on one of the person's messages: `None` offered; else dimmed with why, while
/// the chat is mid-turn ("after this turn"), and for an agent that can't rewind, in its words.
pub fn rewind_off(busy: bool, line: Option<&(bool, String)>) -> Option<String> {
    match line {
        _ if busy => Some("after this turn".into()),
        Some((false, why)) => Some(why.clone()),
        None => Some("this agent can't rewind a chat".into()),
        Some((true, _)) => None,
    }
}

/// Fork on a chat's menu: offered, or dimmed with why. `fork` is its agent's "Fork a chat"
/// line (offered, its words); `None` before the registry arrives.
pub fn fork_item(e: &SessionEntry, fork: Option<(bool, String)>) -> MenuItem {
    let busy = matches!(e.state, SessionState::Working | SessionState::WaitingOnYou | SessionState::Starting);
    let intent = match fork {
        Some((false, why)) => MenuAction::Off(why),
        None => MenuAction::Off("not known yet".into()),
        Some(_) if busy => MenuAction::Off("after this turn".into()),
        Some(_) => MenuAction::Intent(ChatIntent::ForkChat { session_id: e.session_id.clone() }),
    };
    MenuItem { label: "Fork", key: "", icon: "fork", intent }
}

/// The ⋯ menu's items for a chat. `project` is the open tab's (`None` in Everything): a chat in its
/// view can be removed from it.
pub fn chat_items(e: &SessionEntry, project: Option<&wire::Project>) -> Vec<MenuItem> {
    let sid = e.session_id.clone();
    let mut v = vec![
        MenuItem { label: "Rename", key: "F2", icon: "rename", intent: MenuAction::Rename },
        // The chat's icon: under Rename, archived chats too.
        MenuItem { label: "Icon…", key: "", icon: "smile", intent: MenuAction::Intent(ChatIntent::PickIcon { session_id: sid.clone(), pane: None }) },
    ];
    if e.archived_at.is_some() {
        v.push(MenuItem { label: "Restore", key: "", icon: "restore", intent: MenuAction::Intent(ChatIntent::RestoreChat { session_id: sid }) });
        return v;
    }
    if e.state == SessionState::Closed && e.elsewhere.is_none() {
        v.push(MenuItem { label: "Start", key: "", icon: "play", intent: MenuAction::Intent(ChatIntent::StartChat { session_id: sid.clone() }) });
    }
    if e.state != SessionState::Closed {
        v.push(MenuItem {
            label: "Shut down",
            key: "Alt S",
            icon: "power",
            intent: MenuAction::Intent(ChatIntent::ShutdownChat { session_id: sid.clone(), confirmed: false }),
        });
    }
    // Keep running, under Start / Shut down: ticked, the chat is never shut down for being idle.
    v.push(MenuItem {
        label: "Keep running",
        key: "",
        icon: if e.keep_running { "tick-on" } else { "tick-off" },
        intent: MenuAction::Intent(ChatIntent::KeepRunning { session_id: sid.clone(), on: !e.keep_running }),
    });
    // Fork, after Start / Shut down; not for an archived chat (returned above).
    v.push(fork_item(e, crate::agents::fork_line(&e.agent.0)));
    v.push(MenuItem { label: "Archive", key: "Alt A", icon: "box", intent: MenuAction::Intent(ChatIntent::ArchiveChat { session_id: sid.clone(), confirmed: false }) });
    if let Some(p) = project.filter(|p| crate::workspace::chat_in_view(Some(p), e)) {
        v.push(MenuItem { label: "Remove from this project", key: "", icon: "minus",
            intent: MenuAction::Intent(ChatIntent::RemoveFromProject { session_id: sid.clone(), project: p.id.clone() }) });
    }
    v.push(MenuItem { label: "Open to the right", key: "", icon: "split-right",
        intent: MenuAction::Intent(ChatIntent::OpenIn { session_id: sid.clone(), dir: Some(wire::SplitDir::Row) }) });
    v.push(MenuItem { label: "Open below", key: "", icon: "split-down",
        intent: MenuAction::Intent(ChatIntent::OpenIn { session_id: sid, dir: Some(wire::SplitDir::Column) }) });
    v
}

/// Compact contextual chat menu items (`context-menu-rethink` ON):
/// - Pane context menu (`include_open_beside == false`): up to 5 base rows (`Rename`, `Fork`,
///   `Shut down`/`Start`, `Archive`/`Restore`, `More chat actions >`), leaving room for `Roll agent…`
///   + `Open in Agent Roster` (or `Register as Agent…`) so the entire chat pane menu stays <= 10 rows.
/// - Sidebar chat row (`include_open_beside == true`): leads with `Open beside`, removes the misplaced
///   `Add folder…`, and folds secondary actions into `More >`.
pub fn chat_items_compact(
    e: &SessionEntry,
    project: Option<&wire::Project>,
    pane: Option<String>,
    include_open_beside: bool,
    include_review: bool,
) -> Vec<MenuItem> {
    let sid = e.session_id.clone();
    let mut v = Vec::new();
    let mut more = Vec::new();

    if include_open_beside && e.archived_at.is_none() {
        v.push(MenuItem {
            label: "Open beside",
            key: "",
            icon: "split-right",
            intent: MenuAction::Intent(ChatIntent::OpenIn { session_id: sid.clone(), dir: Some(wire::SplitDir::Row) }),
        });
    }

    v.push(MenuItem { label: "Rename", key: "F2", icon: "rename", intent: MenuAction::Rename });
    more.push(MenuItem {
        label: "Icon…",
        key: "",
        icon: "smile",
        intent: MenuAction::Intent(ChatIntent::PickIcon { session_id: sid.clone(), pane }),
    });

    if e.archived_at.is_some() {
        v.push(MenuItem {
            label: "Restore",
            key: "",
            icon: "restore",
            intent: MenuAction::Intent(ChatIntent::RestoreChat { session_id: sid }),
        });
        v.push(MenuItem {
            label: if include_open_beside { "More" } else { "More chat actions" },
            key: "",
            icon: "layers",
            intent: MenuAction::Submenu(more),
        });
        return v;
    }

    v.push(fork_item(e, crate::agents::fork_line(&e.agent.0)));

    if e.state == SessionState::Closed && e.elsewhere.is_none() {
        v.push(MenuItem {
            label: "Start",
            key: "",
            icon: "play",
            intent: MenuAction::Intent(ChatIntent::StartChat { session_id: sid.clone() }),
        });
    } else if e.state != SessionState::Closed {
        v.push(MenuItem {
            label: "Shut down",
            key: "Alt S",
            icon: "power",
            intent: MenuAction::Intent(ChatIntent::ShutdownChat { session_id: sid.clone(), confirmed: false }),
        });
    }

    v.push(MenuItem {
        label: "Archive",
        key: "Alt A",
        icon: "box",
        intent: MenuAction::Intent(ChatIntent::ArchiveChat { session_id: sid.clone(), confirmed: false }),
    });

    more.push(MenuItem {
        label: "Keep running",
        key: "",
        icon: if e.keep_running { "tick-on" } else { "tick-off" },
        intent: MenuAction::Intent(ChatIntent::KeepRunning { session_id: sid.clone(), on: !e.keep_running }),
    });
    if include_review {
        more.push(MenuItem {
            label: "Review changes",
            key: "Alt R",
            icon: "rename",
            intent: MenuAction::Intent(ChatIntent::OpenReview { session_id: sid.clone() }),
        });
    }
    if include_open_beside {
        more.push(MenuItem {
            label: "Open below",
            key: "",
            icon: "split-down",
            intent: MenuAction::Intent(ChatIntent::OpenIn { session_id: sid.clone(), dir: Some(wire::SplitDir::Column) }),
        });
    }
    if let Some(p) = project.filter(|p| crate::workspace::chat_in_view(Some(p), e)) {
        more.push(MenuItem {
            label: "Remove from this project",
            key: "",
            icon: "minus",
            intent: MenuAction::Intent(ChatIntent::RemoveFromProject { session_id: sid, project: p.id.clone() }),
        });
    }

    v.push(MenuItem {
        label: if include_open_beside { "More" } else { "More chat actions" },
        key: "",
        icon: "layers",
        intent: MenuAction::Submenu(more),
    });
    v
}

/// Compact pane layout menu (`context-menu-rethink` ON): promotes `Split right` and `Split down`
/// directly to top-level rows under `PANE`, followed by `Change view >` and `Move pane…`.
/// `Float`, `Lock`, and `Close` live in the pane header bar (and resurface in `Header · didn't fit`
/// whenever a narrow pane crunches them out).
pub fn pane_items_compact(
    pane: &str,
    now: &str,
    content: bool,
    locked: bool,
    floating: bool,
    explicit: bool,
) -> Vec<MenuItem> {
    let views: Vec<(&'static str, &'static str, &'static str)> = super::registry::registry()
        .into_iter()
        .filter(|d| d.id != now)
        .map(|d| (d.id, d.change_label, d.glyph))
        .collect();
    let another = now == "chat" || super::registry::def_of(now).is_some_and(|d| d.needs_folder);
    pane_items_compact_with_views(pane, &views, content, another, locked, floating, explicit)
}

fn pane_items_compact_with_views(
    pane: &str,
    views: &[(&'static str, &'static str, &'static str)],
    content: bool,
    another: bool,
    locked: bool,
    floating: bool,
    explicit: bool,
) -> Vec<MenuItem> {
    let p = || pane.to_owned();
    let mut view_children = Vec::new();
    for &(id, change_label, glyph) in views {
        let intent = ChatIntent::ChangePane { pane: p(), to: id.to_owned() };
        let act = if locked && !crate::panelock::explicit_choice(&intent, pane, explicit, None) {
            MenuAction::Off("unlock the pane to change what it shows".into())
        } else {
            MenuAction::Intent(intent)
        };
        view_children.push(MenuItem { label: change_label, key: "", icon: glyph, intent: act });
    }
    if content && another {
        let intent = ChatIntent::ShowAnother { pane: p() };
        let act = if locked && !crate::panelock::explicit_choice(&intent, pane, explicit, None) {
            MenuAction::Off("unlock the pane to change what it shows".into())
        } else {
            MenuAction::Intent(intent)
        };
        view_children.push(MenuItem { label: "Show another…", key: "", icon: "search", intent: act });
    }
    if content {
        let intent = ChatIntent::ClearView { pane: p() };
        let act = if locked && !crate::panelock::explicit_choice(&intent, pane, explicit, None) {
            MenuAction::Off("unlock the pane to change what it shows".into())
        } else {
            MenuAction::Intent(intent)
        };
        view_children.push(MenuItem { label: "Clear view", key: "", icon: "clear", intent: act });
    }

    let mut v = vec![
        heading("Pane", "layout"),
        MenuItem {
            label: "Split right",
            key: "Alt \\",
            icon: "split-right",
            intent: MenuAction::Intent(ChatIntent::PaneSplit { pane: p(), dir: wire::SplitDir::Row }),
        },
        MenuItem {
            label: "Split down",
            key: "Alt -",
            icon: "split-down",
            intent: MenuAction::Intent(ChatIntent::PaneSplit { pane: p(), dir: wire::SplitDir::Column }),
        },
        MenuItem { label: "Change view", key: "", icon: "grid", intent: MenuAction::Submenu(view_children) },
    ];
    if !floating {
        v.push(MenuItem {
            label: "Move pane…",
            key: "",
            icon: "move",
            intent: MenuAction::Intent(ChatIntent::MovePane { pane: p() }),
        });
    }
    v
}

/// A pane's menu, in headed groups. Pane: Split right, Split down, Move pane…, Lock pane (or
/// Unlock pane), Close pane. View: Change to every registered kind but `now` (its id; "" for an empty
/// pane), and, when it shows something, Show another… and Clear view; dimmed while the pane is locked
/// unless they are its explicit choice (`explicit`: the flag `lock-explicit-change`,
/// `crate::panelock::explicit_choice`). The widget's own group follows (the registry).
/// A pane's own menu items. `floating`: it floats above the layout: Put back instead of Float pane,
/// and no Move pane… (a float is moved by its header).
pub fn pane_items(pane: &str, now: &str, content: bool, locked: bool, floating: bool, explicit: bool) -> Vec<MenuItem> {
    let p = || pane.to_owned();
    let mut v = vec![
        heading("Pane", "the place"),
        MenuItem { label: "Split right", key: "Alt \\", icon: "split-right",
            intent: MenuAction::Intent(ChatIntent::PaneSplit { pane: p(), dir: wire::SplitDir::Row }) },
        MenuItem { label: "Split down", key: "Alt -", icon: "split-down",
            intent: MenuAction::Intent(ChatIntent::PaneSplit { pane: p(), dir: wire::SplitDir::Column }) },
        MenuItem { label: "Move pane…", key: "", icon: "move", intent: MenuAction::Intent(ChatIntent::MovePane { pane: p() }) },
        MenuItem { label: if floating { "Put back" } else { "Float pane" }, key: "Alt P", icon: if floating { "dock" } else { "float" },
            intent: MenuAction::Intent(ChatIntent::FloatPane { pane: p() }) },
        MenuItem { label: if locked { "Unlock pane" } else { "Lock pane" }, key: "", icon: if locked { "unlock" } else { "lock" },
            intent: MenuAction::Intent(ChatIntent::LockPane { pane: p(), on: !locked }) },
        MenuItem { label: "Close pane", key: "Alt W", icon: "close",
            intent: MenuAction::Intent(ChatIntent::PaneClose { pane: p() }) },
        heading("View", "what it shows"),
    ];
    if floating {
        v.retain(|m| m.label != "Move pane…");
    }
    for d in super::registry::registry() {
        if d.id != now {
            v.push(MenuItem { label: d.change_label, key: "", icon: d.glyph,
                intent: MenuAction::Intent(ChatIntent::ChangePane { pane: p(), to: d.id.to_owned() }) });
        }
    }
    // Show another…: another chat, or another folder for a view that shows one (Settings shows all).
    let another = now == "chat" || super::registry::def_of(now).is_some_and(|d| d.needs_folder);
    if content && another {
        v.push(MenuItem { label: "Show another…", key: "", icon: "search", intent: MenuAction::Intent(ChatIntent::ShowAnother { pane: p() }) });
    }
    if content {
        v.push(MenuItem { label: "Clear view", key: "", icon: "clear", intent: MenuAction::Intent(ChatIntent::ClearView { pane: p() }) });
    }
    // Locked: what it shows stays; the view's items say how to change it (or, as its explicit choice, change it).
    if locked {
        let mut in_view = false;
        for m in v.iter_mut() {
            if m.intent == MenuAction::Heading {
                in_view = m.label == "View";
            } else if in_view && !matches!(&m.intent, MenuAction::Intent(i) if crate::panelock::explicit_choice(i, pane, explicit, None)) {
                m.intent = MenuAction::Off("unlock the pane to change what it shows".into());
            }
        }
    }
    v
}

#[component]
pub fn Glyph(name: &'static str) -> Element {
    rsx! {
        svg { class: "shrink-0", width: "14", height: "14", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.4", stroke_linecap: "round", stroke_linejoin: "round", "aria-hidden": "true",
            match name {
                "rename" => rsx! { path { d: "M3 13h2.5L12.6 5.9a1.6 1.6 0 0 0-2.3-2.3L3.2 10.6 3 13Z" } },
                "smile" => rsx! { circle { cx: "8", cy: "8", r: "5.6" } path { d: "M5.6 9.4a2.9 2.9 0 0 0 4.8 0" } path { d: "M6 6.4h.01M10 6.4h.01" } },
                "power" => rsx! { path { d: "M8 2.5v5" } path { d: "M4.6 4.6a4.8 4.8 0 1 0 6.8 0" } },
                "play" => rsx! { path { d: "M5 3.5v9l7-4.5Z" } },
                "sound" => rsx! { path { d: "M2.5 6.5v3h2.2L8 12.3V3.7L4.7 6.5Z" } path { d: "M10.5 5.8a3 3 0 0 1 0 4.4M12.4 4a5.6 5.6 0 0 1 0 8" } },
                "film" => rsx! { rect { x: "2.5", y: "3", width: "11", height: "10", rx: "1.5" } path { d: "M5 3v10M11 3v10M2.5 6h2.5M2.5 10h2.5M11 6h2.5M11 10h2.5" } },
                "split-right" => rsx! { rect { x: "2.5", y: "3", width: "11", height: "10", rx: "1.5" } path { d: "M8 3v10" } },
                "split-down" => rsx! { rect { x: "2.5", y: "3", width: "11", height: "10", rx: "1.5" } path { d: "M2.5 8h11" } },
                "chat" => rsx! { path { d: "M3 4.5c0-.8.7-1.5 1.5-1.5h7c.8 0 1.5.7 1.5 1.5v5c0 .8-.7 1.5-1.5 1.5H7l-3 2.5V11h0c-.6-.2-1-.8-1-1.5Z" } },
                "git" => rsx! { circle { cx: "5", cy: "4", r: "1.5" } circle { cx: "5", cy: "12", r: "1.5" } circle { cx: "11", cy: "6", r: "1.5" } path { d: "M5 5.5v5" } path { d: "M11 7.5c0 2-2 2.5-4.6 3.6" } },
                "code" => rsx! { path { d: "m6 4.5-3.5 3.5L6 11.5" } path { d: "m10 4.5 3.5 3.5-3.5 3.5" } },
                "search" => rsx! { circle { cx: "7", cy: "7", r: "4.2" } path { d: "m10.2 10.2 3.3 3.3" } },
                "plus" => rsx! { path { d: "M8 3.5v9" } path { d: "M3.5 8h9" } },
                "dot" => rsx! { circle { cx: "8", cy: "8", r: "1.6" } },
                "minus" => rsx! { path { d: "M4 8h8" } },
                // Floating panes: a window lifted off another; put back, a pane settled into the layout.
                "float" => rsx! { rect { x: "2.5", y: "5.5", width: "8", height: "7.5", rx: "1.2" } path { d: "M5.5 5.5V4.2c0-.7.5-1.2 1.2-1.2h5.6c.7 0 1.2.5 1.2 1.2v5.1c0 .7-.5 1.2-1.2 1.2h-1.8" } },
                "dock" => rsx! { rect { x: "2.5", y: "3", width: "11", height: "10", rx: "1.5" } rect { x: "8.2", y: "6.6", width: "3.6", height: "4.6", rx: ".6", fill: "currentColor", stroke: "none" } },
                "move" => rsx! { path { d: "M8 2.5v11" } path { d: "M2.5 8h11" } path { d: "m6 4.5 2-2 2 2" } path { d: "m6 11.5 2 2 2-2" } path { d: "m4.5 6-2 2 2 2" } path { d: "m11.5 6 2 2-2 2" } },
                "clear" => rsx! { rect { x: "2.5", y: "3", width: "11", height: "10", rx: "1.5" } path { d: "M5.5 8h5" } },
                "pyramid" => rsx! { path { d: "M3 13.5h10M4.5 10.5h7M6 7.5h4M7.3 4.5h1.4" } },
                "gear" => rsx! {
                    path {
                        stroke_width: "1.35",
                        d: "M6.9 2.1h2.2l.35 1.55a4.5 4.5 0 0 1 1.15.66l1.5-.48 1.1 1.9-1.15 1.07c.08.39.12.79.12 1.2s-.04.81-.12 1.2l1.15 1.07-1.1 1.9-1.5-.48a4.5 4.5 0 0 1-1.15.66L9.1 13.9H6.9l-.35-1.55a4.5 4.5 0 0 1-1.15-.66l-1.5.48-1.1-1.9 1.15-1.07A5 5 0 0 1 3.83 8c0-.41.04-.81.12-1.2L2.8 5.73l1.1-1.9 1.5.48a4.5 4.5 0 0 1 1.15-.66L6.9 2.1Z",
                    }
                    circle { cx: "8", cy: "8", r: "2.1", stroke_width: "1.35" }
                },
                "about" => rsx! { circle { cx: "8", cy: "8", r: "5.5" } path { d: "M8 7.2v3.6" } path { d: "M8 5.2v.1" } },
                "close" => rsx! { rect { x: "2.5", y: "3", width: "11", height: "10", rx: "1.5" } path { d: "m6 6 4 4m0-4-4 4" } },
                "layers" => rsx! { path { d: "M8 2.5 13.5 5.5 8 8.5 2.5 5.5Z" } path { d: "m2.5 8.2 5.5 3 5.5-3" } path { d: "m2.5 10.8 5.5 3 5.5-3" } },
                "grid" => rsx! { rect { x: "2.5", y: "2.5", width: "4.5", height: "4.5", rx: "1" } rect { x: "9", y: "2.5", width: "4.5", height: "4.5", rx: "1" } rect { x: "2.5", y: "9", width: "4.5", height: "4.5", rx: "1" } rect { x: "9", y: "9", width: "4.5", height: "4.5", rx: "1" } },
                "restore" => rsx! { path { d: "M3.2 8a4.8 4.8 0 1 0 1.5-3.5" } path { d: "M3 2.8v2.6h2.6" } },
                "image" => rsx! { rect { x: "2.5", y: "3", width: "11", height: "10", rx: "1.5" } circle { cx: "6", cy: "6.5", r: "1.2" } path { d: "m2.8 11.5 3.4-3 2.4 2 2-1.6 2.6 2.4" } },
                "copy" => rsx! { rect { x: "5.5", y: "5.5", width: "8", height: "8", rx: "1.5" } path { d: "M3.5 10.5h-.5a1 1 0 0 1-1-1v-6.5a1 1 0 0 1 1-1h6.5a1 1 0 0 1 1 1v.5" } },
                "folder" => rsx! { path { d: "M2.5 4.5c0-.6.4-1 1-1h3l1.4 1.5h4.6c.6 0 1 .4 1 1v6c0 .6-.4 1-1 1h-9c-.6 0-1-.4-1-1Z" } },
                "file" => rsx! { path { d: "M4 2.5h5l3 3v8H4Z" } path { d: "M9 2.5v3h3" } },
                "fork" => rsx! { circle { cx: "4.5", cy: "3.5", r: "1.5" } circle { cx: "11.5", cy: "3.5", r: "1.5" } circle { cx: "8", cy: "12.5", r: "1.5" } path { d: "M4.5 5v1.2c0 1.6 1.2 2.4 3.5 2.4s3.5-.8 3.5-2.4V5M8 8.6V11" } },
                // The Browser pane.
                "server" => rsx! { rect { x: "2.5", y: "2.8", width: "11", height: "4.2", rx: "1" } rect { x: "2.5", y: "9", width: "11", height: "4.2", rx: "1" } path { d: "M5 4.9h.01M5 11.1h.01M8 4.9h3M8 11.1h3" } },
                "users" => rsx! { circle { cx: "6", cy: "5.5", r: "2.2" } path { d: "M2.5 13c0-2 1.6-3.3 3.5-3.3s3.5 1.3 3.5 3.3" } circle { cx: "11.2", cy: "6.2", r: "1.6" } path { d: "M10.4 9.8c1.6.2 2.9 1.3 3.1 3.2" } },
                "globe" => rsx! { circle { cx: "8", cy: "8", r: "5.5" } path { d: "M2.5 8h11M8 2.5c1.6 1.6 2.4 3.4 2.4 5.5S9.6 11.9 8 13.5M8 2.5C6.4 4.1 5.6 5.9 5.6 8s.8 3.9 2.4 5.5" } },
                "back" => rsx! { path { d: "M13 8H3.5M7.5 4 3.5 8l4 4" } },
                "forward" => rsx! { path { d: "M3 8h9.5M8.5 4l4 4-4 4" } },
                "reload" => rsx! { path { d: "M12.8 7.2A4.9 4.9 0 1 0 11.6 11" } path { d: "M13 3.5v3.8H9.2" } },
                "external" => rsx! { path { d: "M9.5 2.5h4v4M13.5 2.5 7.5 8.5" } path { d: "M12 9.5v3.2c0 .5-.3.8-.8.8H3.3c-.5 0-.8-.3-.8-.8V4.8c0-.5.3-.8.8-.8h3.2" } },
                // A menu item ticked or not (Keep running).
                "tick-on" => rsx! { rect { x: "2.8", y: "2.8", width: "10.4", height: "10.4", rx: "2" } path { d: "m5.3 8.2 1.9 1.9 3.6-4" } },
                "tick-off" => rsx! { rect { x: "2.8", y: "2.8", width: "10.4", height: "10.4", rx: "2" } },
                "lock" => rsx! { rect { x: "3.5", y: "7", width: "9", height: "6.5", rx: "1" } path { d: "M5.5 7V5.2a2.5 2.5 0 0 1 5 0V7" } },
                "unlock" => rsx! { rect { x: "3.5", y: "7", width: "9", height: "6.5", rx: "1" } path { d: "M5.5 7V5.2a2.5 2.5 0 0 1 4.9-.7" } },
                "clip" => rsx! { path { d: "M10.8 5.2 6.2 9.8a1.2 1.2 0 0 0 1.7 1.7l5-5a2.4 2.4 0 0 0-3.4-3.4l-5 5a3.6 3.6 0 0 0 5.1 5.1l4.2-4.2" } },
                _ => rsx! { rect { x: "2.5", y: "3", width: "11", height: "3", rx: "0.8" } path { d: "M3.5 6v6.2c0 .5.3.8.8.8h7.4c.5 0 .8-.3.8-.8V6" } path { d: "M6.5 8.8h3" } },
            }
        }
    }
}

/// Every dialog's close: a visible × at the top right, with Esc shown beside it. Esc keeps
/// working; the key only speeds up what a click already does.
#[component]
pub fn CloseX(on_close: EventHandler<()>, #[props(default = true)] show_key: bool, #[props(default = "ml-auto".to_owned())] push: String) -> Element {
    rsx! {
        span { class: "dialog-close-wrap {push} shrink-0 inline-flex items-center gap-1.5",
            if show_key { span { class: "kbd", "Esc" } }
            button { class: "dialog-close size-7 grid place-items-center rounded-[7px] text-muted text-[17px] leading-none cursor-pointer hover:text-fg hover:bg-raised",
                title: "Close · Esc",
                "aria-label": "Close",
                onclick: move |e| { e.stop_propagation(); on_close.call(()) },
                "×"
            }
        }
    }
}

/// A small menu: arrows and Enter choose, Esc or a click elsewhere closes it.
#[component]
pub fn ActionMenu(
    items: Vec<MenuItem>,
    on_intent: EventHandler<ChatIntent>,
    on_rename: EventHandler<()>,
    on_close: EventHandler<()>,
    /// Where it sits, as classes (`top-full right-0`, …) when `fixed` is false.
    #[props(default = "top-full right-0 mt-1".to_owned())] at: String,
    /// Render as a top-level viewport `fixed z-40` overlay (positioned via `style`) instead of `absolute {at}`.
    #[props(default)] fixed: bool,
    /// Inline viewport anchor style (`left: ...; top: ...;` or `right: ...; top: ...;`) when `fixed` is true.
    #[props(default)] style: Option<String>,
    /// Pane id (`data-pane`) when rendered in a top-level overlay outside `.pane`.
    #[props(default)] pane: Option<String>,
    /// A heading above the items (the folder pill's: the folder and its branch).
    #[props(default)] title: Option<(String, String)>,
    /// A line under the items (where the browser's own menu is).
    #[props(default)] footer: Option<String>,
    /// A header part chosen from the menu: the pane does what its button does.
    #[props(default)] on_header: EventHandler<HeaderAct>,
) -> Element {
    let mut items = items;
    crate::features::roll::inject_chat_menu_items(&mut items);
    let selectable: Vec<usize> = items.iter().enumerate().filter(|(_, m)| {
        m.intent != MenuAction::Heading && !matches!(m.intent, MenuAction::Off(_)) && !matches!(&m.intent, MenuAction::Header(h) if h.act == HeaderAct::Shows)
    }).map(|(i, _)| i).collect();
    let mut on = use_signal({
        let f = selectable.first().copied().unwrap_or(0);
        move || f
    });
    let mut open_sub = use_signal(|| Option::<usize>::None);
    let mut sub_on = use_signal(|| 0usize);
    let mut sub_style = use_signal(|| Option::<String>::None);
    let root_el: Rc<RefCell<Option<web_sys::Element>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let sel_keys = selectable.clone();
    let headed = items.first().is_some_and(|m| m.intent == MenuAction::Heading);
    let position_sub = {
        let root_el = root_el.clone();
        move |idx: usize| {
            let computed = root_el.borrow().as_ref().zip(web_sys::window()).map(|(el, w)| {
                let menu_box = el.closest(".menu-box").ok().flatten().unwrap_or_else(|| el.clone());
                let z = css_zoom(&menu_box);
                let vw = w.inner_width().ok().and_then(|v| v.as_f64()).unwrap_or(1200.0);
                let mr = menu_box.get_bounding_client_rect();
                let rr = menu_box
                    .query_selector(&format!("[data-submenu-idx=\"{idx}\"]"))
                    .ok()
                    .flatten()
                    .map(|row| row.get_bounding_client_rect())
                    .unwrap_or_else(|| mr.clone());
                compute_submenu_fixed_style(mr.left(), mr.right(), rr.top(), vw, z)
            });
            sub_style.set(computed);
        }
    };
    let run_action = {
        move |act: MenuAction| {
            if matches!(act, MenuAction::Off(_) | MenuAction::Heading | MenuAction::Submenu(_)) {
                return;
            }
            if matches!(&act, MenuAction::Header(h) if h.act == HeaderAct::Shows) {
                return;
            }
            open_sub.set(None);
            on_close.call(());
            match act {
                MenuAction::Intent(x) => on_intent.call(x),
                MenuAction::Rename => on_rename.call(()),
                MenuAction::Copy(t) => {
                    if let Some(w) = web_sys::window() {
                        let _ = w.navigator().clipboard().write_text(&crate::safeshare::copy_text(t));
                    }
                }
                MenuAction::OpenUrl(u) => {
                    if let Some(w) = web_sys::window() {
                        let _ = w.open_with_url_and_target(&u, "_blank");
                    }
                }
                MenuAction::Header(h) => on_header.call(h.act),
                MenuAction::Roll(sid) => if let Some(mut r) = try_consume_context::<crate::features::roll::RollUiCtx>() { r.open_roll_session(sid.0.to_string()); },
                MenuAction::ConvertToAgent(sid) => if let Some(mut r) = try_consume_context::<crate::features::roll::RollUiCtx>() { r.open_convert_session(sid.0.to_string(), false); },
                MenuAction::SetPrimaryAgent(sid) => if let Some(mut r) = try_consume_context::<crate::features::roll::RollUiCtx>() { r.open_set_primary_session(sid.0.to_string()); },
                MenuAction::Heading | MenuAction::Off(_) | MenuAction::Submenu(_) => {}
            }
        }
    };
    let first_selectable_child = |children: &[MenuItem]| -> usize {
        children
            .iter()
            .position(|c| c.intent != MenuAction::Heading && !matches!(c.intent, MenuAction::Off(_)))
            .unwrap_or(0)
    };
    let pick = {
        let items = items.clone();
        let mut run_action = run_action.clone();
        let mut position_sub = position_sub.clone();
        move |i: usize| {
            let Some(m) = items.get(i) else { return };
            if let MenuAction::Submenu(ref children) = m.intent {
                position_sub(i);
                sub_on.set(first_selectable_child(children));
                open_sub.set(Some(i));
                return;
            }
            run_action(m.intent.clone());
        }
    };
    let mut pick_keys = pick.clone();
    let items_keys = items.clone();
    let items_sub = items.clone();
    let mut run_sub_keys = run_action.clone();
    let mut position_sub_keys = position_sub.clone();
    let run_sub_sibling = run_action.clone();
    rsx! {
        // A click anywhere else closes it.
        div { class: "fixed inset-0 z-30", onclick: move |e| { e.stop_propagation(); on_close.call(()) },
            oncontextmenu: move |e| { e.prevent_default(); on_close.call(()) } }
        MenuBox { dialog: (if title.is_some() { "folder-menu" } else if headed { "pane-menu" } else { "" }).to_owned(),
            pane,
            style,
            class: if fixed {
                "chat-menu fixed z-40 min-w-[190px] rounded-[9px] border border-line2 bg-panel p-1 shadow-[0_12px_30px_rgba(0,0,0,.5)] outline-none".to_owned()
            } else {
                format!("chat-menu absolute {at} z-40 min-w-[190px] rounded-[9px] border border-line2 bg-panel p-1 shadow-[0_12px_30px_rgba(0,0,0,.5)] outline-none")
            },
            focus: true,
            onkeydown: move |e: KeyboardEvent| {
                e.stop_propagation();
                if let Some(si) = open_sub() {
                    if let Some(MenuAction::Submenu(children)) = items_keys.get(si).map(|m| &m.intent) {
                        let csel: Vec<usize> = children
                            .iter()
                            .enumerate()
                            .filter(|(_, c)| c.intent != MenuAction::Heading && !matches!(c.intent, MenuAction::Off(_)))
                            .map(|(idx, _)| idx)
                            .collect();
                        match e.key() {
                            Key::ArrowDown | Key::ArrowUp => {
                                e.prevent_default();
                                if !csel.is_empty() {
                                    let m = csel.len();
                                    let at = csel.iter().position(|x| *x == sub_on()).unwrap_or(0);
                                    let next = if e.key() == Key::ArrowDown { (at + 1) % m } else { (at + m - 1) % m };
                                    if let Some(x) = csel.get(next) { sub_on.set(*x); }
                                }
                                return;
                            }
                            Key::ArrowLeft | Key::Escape => {
                                e.prevent_default();
                                open_sub.set(None);
                                return;
                            }
                            Key::Enter => {
                                e.prevent_default();
                                if let Some(child) = children.get(sub_on()) {
                                    run_sub_keys(child.intent.clone());
                                }
                                return;
                            }
                            _ => return,
                        }
                    }
                }
                match e.key() {
                    Key::ArrowDown | Key::ArrowUp => {
                        e.prevent_default();
                        let m = sel_keys.len().max(1);
                        let at = sel_keys.iter().position(|x| *x == on()).unwrap_or(0);
                        let next = if e.key() == Key::ArrowDown { (at + 1) % m } else { (at + m - 1) % m };
                        if let Some(x) = sel_keys.get(next) { on.set(*x); }
                    }
                    Key::ArrowRight => {
                        if let Some(MenuAction::Submenu(children)) = items_keys.get(on()).map(|m| &m.intent) {
                            e.prevent_default();
                            position_sub_keys(on());
                            sub_on.set(first_selectable_child(children));
                            open_sub.set(Some(on()));
                        }
                    }
                    Key::Enter => { e.prevent_default(); pick_keys(on()); }
                    Key::Escape => { e.prevent_default(); on_close.call(()); }
                    _ => {}
                }
            },
            div {
                class: "contents",
                onmounted: {
                    let root_el = root_el.clone();
                    move |e: MountedEvent| {
                        if let Some(el) = e.data().downcast::<web_sys::Element>() {
                            *root_el.borrow_mut() =
                                Some(el.closest(".menu-box").ok().flatten().unwrap_or_else(|| el.clone()));
                        }
                    }
                },
            }
            if let Some((t, sub)) = title.clone() {
                div { class: "menu-title flex items-center gap-2 pl-2.5 pt-1 pb-1 text-faint text-[10.5px] font-bold tracking-[.12em] uppercase",
                    span { class: "truncate", title: "{t}", "{t}" }
                    span { class: "ml-auto shrink-0 normal-case tracking-normal font-normal", "{sub}" }
                    CloseX { on_close: move |_| on_close.call(()), show_key: false, push: String::new() }
                }
            }
            for (i, m) in items.iter().enumerate() {
                {
                    let mut pick = pick.clone();
                    if m.intent == MenuAction::Heading {
                        rsx! {
                            div { key: "h-{m.label}", class: if i == 0 { "menu-heading flex items-center gap-2 pl-2.5 pt-1 pb-0.5 text-faint text-[10.5px] font-bold tracking-[.12em] uppercase" } else { "menu-heading flex items-center gap-2 pl-2.5 pt-2 pb-0.5 mt-1 border-t border-line text-faint text-[10.5px] font-bold tracking-[.12em] uppercase" },
                                "data-group": "{m.label}",
                                span { "{m.label}" }
                                span { class: "ml-auto normal-case tracking-normal font-normal pr-1", "{m.key}" }
                                if i == 0 { CloseX { on_close: move |_| on_close.call(()), show_key: false, push: String::new() } }
                            }
                        }
                    } else if let MenuAction::Header(h) = &m.intent {
                    let shows = h.act == HeaderAct::Shows;
                    let look = if shows {
                        "menu-item header-item flex items-center gap-2 h-8 px-2.5 whitespace-nowrap rounded-[7px] text-fg-dim cursor-default text-[12.5px]"
                    } else if on() == i {
                        "menu-item header-item flex items-center gap-2 h-8 px-2.5 whitespace-nowrap rounded-[7px] bg-raised text-fg-strong cursor-pointer text-[12.5px]"
                    } else {
                        "menu-item header-item flex items-center gap-2 h-8 px-2.5 whitespace-nowrap rounded-[7px] text-fg cursor-pointer text-[12.5px] hover:bg-raised"
                    };
                    let act = match h.act {
                        HeaderAct::Shows => "shows",
                        HeaderAct::MailView | HeaderAct::MailNew => "mail",
                        HeaderAct::Branch => "branch",
                        HeaderAct::Folder => "folder",
                    };
                    rsx! {
                        div { key: "{m.label}", class: look,
                            "data-header": act,
                            onmouseenter: move |_| if !shows { on.set(i) },
                            onclick: move |_| pick(i),
                            span { class: "text-muted shrink-0 flex",
                                match h.act {
                                    HeaderAct::MailView | HeaderAct::MailNew => rsx! { span { class: "text-cyan flex", super::mail::Envelope {} } },
                                    HeaderAct::Branch => rsx! { super::BranchIcon {} },
                                    HeaderAct::Folder => rsx! { super::FolderIcon { size: 13 } },
                                    HeaderAct::Shows => rsx! { Glyph { name: m.icon } },
                                }
                            }
                            span { class: "menu-label shrink-0", "{m.label}" }
                            if !h.detail.is_empty() {
                                span { class: "text-faint shrink-0", "·" }
                                span { class: "header-detail font-mono text-[11.5px] text-fg-dim min-w-0 max-w-[220px] truncate", title: "{h.detail}", "{h.detail}" }
                            }
                            if h.count > 0 {
                                span { class: "mail-count-waiting shrink-0 min-w-[16px] h-4 px-1 grid place-items-center rounded-full bg-blue text-bg text-[10px] font-bold", "{h.count}" }
                            }
                            if !h.note.is_empty() {
                                span { class: "header-note min-w-0 max-w-[200px] truncate text-faint text-[11px] pl-1", title: "{h.note}", "{h.note}" }
                            }
                            // The branch and the folder open a menu of their own.
                            if matches!(h.act, HeaderAct::Branch | HeaderAct::Folder) {
                                span { class: "ml-auto pl-4 text-faint text-[11px]", "▸" }
                            }
                        }
                    }
                    } else if let MenuAction::Submenu(children) = &m.intent {
                    let is_open = open_sub() == Some(i);
                    let children_hover = children.clone();
                    let mut pos_hover = position_sub.clone();
                    rsx! {
                        div { key: "sub-{m.label}",
                            class: "relative",
                            "data-submenu-parent": "{m.label}",
                            "data-submenu-idx": "{i}",
                            onmouseenter: move |_| {
                                on.set(i);
                                pos_hover(i);
                                sub_on.set(first_selectable_child(&children_hover));
                                open_sub.set(Some(i));
                            },
                            div {
                                class: if on() == i || is_open { "menu-item menu-submenu-trigger flex items-center gap-2 h-8 px-2.5 whitespace-nowrap rounded-[7px] bg-raised text-fg-strong cursor-pointer text-[12.5px]" } else { "menu-item menu-submenu-trigger flex items-center gap-2 h-8 px-2.5 whitespace-nowrap rounded-[7px] text-fg cursor-pointer text-[12.5px] hover:bg-raised" },
                                "aria-haspopup": "menu",
                                "aria-expanded": if is_open { "true" } else { "false" },
                                onclick: move |e| {
                                    e.stop_propagation();
                                    pick(i);
                                },
                                span { class: "text-muted", Glyph { name: m.icon } }
                                span { class: "menu-label", "{m.label}" }
                                span { class: "ml-auto pl-4 text-faint text-[13px] leading-none", "›" }
                            }
                        }
                    }
                    } else if let MenuAction::Off(why) = &m.intent {
                    rsx! {
                        div { key: "{m.label}",
                            class: "menu-item menu-off flex items-center gap-2 h-8 px-2.5 whitespace-nowrap rounded-[7px] text-ghost cursor-default text-[12.5px]",
                            "data-off": "yes",
                            title: "{why}",
                            onmouseenter: move |_| open_sub.set(None),
                            onclick: move |e| e.stop_propagation(),
                            span { class: "opacity-60", Glyph { name: m.icon } }
                            span { class: "menu-label", "{m.label}" }
                            span { class: "menu-why min-w-0 truncate text-faint text-[11px] pl-3", "{why}" }
                        }
                    }
                    } else {
                    rsx! {
                        div { key: "{m.label}",
                            class: if on() == i { "menu-item flex items-center gap-2 h-8 px-2.5 whitespace-nowrap rounded-[7px] bg-raised text-fg-strong cursor-pointer text-[12.5px]" } else { "menu-item flex items-center gap-2 h-8 px-2.5 whitespace-nowrap rounded-[7px] text-fg cursor-pointer text-[12.5px] hover:bg-raised" },
                            onmouseenter: move |_| {
                                on.set(i);
                                open_sub.set(None);
                            },
                            onclick: move |_| pick(i),
                            span { class: "text-muted", Glyph { name: m.icon } }
                            span { class: "menu-label", "{m.label}" }
                            if !m.key.is_empty() { span { class: "kbd", "{m.key}" } }
                        }
                    }
                    }
                }
            }
            if let Some(f) = footer.clone() {
                div { class: "menu-footer mt-1 pt-1.5 pb-0.5 px-2.5 border-t border-line text-faint text-[11px] whitespace-nowrap", "{f}" }
            }
        }
        // Render any open flyout submenu as a viewport-fixed sibling outside the parent MenuBox
        // so it escapes both overflow-y-auto sidebar containers and parent MenuBox transforms.
        if let Some(si) = open_sub() {
            if let Some(MenuAction::Submenu(children_render)) = items_sub.get(si).map(|m| &m.intent) {
                MenuBox {
                    key: "sub-box-{si}",
                    class: "menu-submenu fixed z-50 min-w-[190px] rounded-[9px] border border-line2 bg-panel p-1 shadow-[0_12px_30px_rgba(0,0,0,.5)]".to_owned(),
                    style: sub_style(),
                    dialog: Some("pane-submenu".to_owned()),
                    for (ci, cm) in children_render.iter().enumerate() {
                        {
                            let mut run_c = run_sub_sibling.clone();
                            let c_intent = cm.intent.clone();
                            if let MenuAction::Off(why) = &cm.intent {
                                rsx! {
                                    div { key: "sc-{cm.label}",
                                        class: "menu-item menu-off flex items-center gap-2 h-8 px-2.5 whitespace-nowrap rounded-[7px] text-ghost cursor-default text-[12.5px]",
                                        "data-off": "yes",
                                        title: "{why}",
                                        onclick: move |e| e.stop_propagation(),
                                        span { class: "opacity-60", Glyph { name: cm.icon } }
                                        span { class: "menu-label", "{cm.label}" }
                                        span { class: "menu-why min-w-0 truncate text-faint text-[11px] pl-3", "{why}" }
                                    }
                                }
                            } else {
                                rsx! {
                                    div { key: "sc-{cm.label}",
                                        class: if sub_on() == ci { "menu-item flex items-center gap-2 h-8 px-2.5 whitespace-nowrap rounded-[7px] bg-raised text-fg-strong cursor-pointer text-[12.5px]" } else { "menu-item flex items-center gap-2 h-8 px-2.5 whitespace-nowrap rounded-[7px] text-fg cursor-pointer text-[12.5px] hover:bg-raised" },
                                        onmouseenter: move |_| sub_on.set(ci),
                                        onclick: move |e| {
                                            e.stop_propagation();
                                            run_c(c_intent.clone());
                                        },
                                        span { class: "text-muted", Glyph { name: cm.icon } }
                                        span { class: "menu-label", "{cm.label}" }
                                        if !cm.key.is_empty() { span { class: "kbd", "{cm.key}" } }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Compute viewport-fixed inline positioning for a flyout submenu anchored beside its parent menu
/// row, flipping to the left edge when the right side would clip off screen.
fn compute_submenu_fixed_style(
    menu_left: f64,
    menu_right: f64,
    row_top: f64,
    viewport_w: f64,
    scale: f64,
) -> String {
    let z = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let flip_left = menu_right + 220.0 > viewport_w - 8.0 && menu_left > 220.0;
    let top_px = ((row_top - 4.0).max(8.0)) / z;
    if flip_left {
        let right_px = ((viewport_w - menu_left + 4.0).max(8.0)) / z;
        format!("right: {right_px:.1}px; top: {top_px:.1}px;")
    } else {
        let left_px = ((menu_right + 4.0).max(8.0)) / z;
        format!("left: {left_px:.1}px; top: {top_px:.1}px;")
    }
}

/// Returns true when a `DragEvent` originates from an editable control (or a text node inside one).
/// Never panics on text nodes or non-Element event targets.
pub(crate) fn drag_from_editable(e: &DragEvent) -> bool {
    let Some(target) = e.data().downcast::<web_sys::DragEvent>().and_then(|d| d.target()) else {
        return false;
    };
    let el = target
        .clone()
        .dyn_into::<web_sys::Element>()
        .ok()
        .or_else(|| target.dyn_into::<web_sys::Node>().ok().and_then(|n| n.parent_element()));
    el.is_some_and(|el| el.closest("input, textarea, [contenteditable]").ok().flatten().is_some())
}

/// The name edited in place: Enter saves, Esc cancels, leaving the box saves; empty brings back the
/// automatic name.
#[component]
pub fn NameEdit(initial: String, on_done: EventHandler<Option<Option<String>>>, #[props(default)] class: String) -> Element {
    // Safe-Share: a window that is on starts the box with the name as it draws it; left as it was, nothing
    // is saved (a hidden token never replaces the real name).
    let shown_initial = use_hook(|| crate::safeshare::m(&initial));
    let mut v = use_signal(|| shown_initial.clone());
    let mut done = use_signal(|| false);
    let same = std::rc::Rc::new((shown_initial.clone(), shown_initial != initial));
    let unchanged = { let s = same.clone(); move |x: &str| s.1 && crate::safeshare::on() && x == s.0 };
    let unchanged2 = move |x: &str| same.1 && crate::safeshare::on() && x == same.0;
    rsx! {
        input {
            class: "name-edit select-text cursor-text min-w-0 w-full h-[24px] px-1.5 -mx-1.5 rounded-[5px] bg-bg border border-blue text-fg-strong outline-none {class}",
            draggable: "false",
            value: "{v}",
            onmounted: focus_on_mount,
            onmousedown: move |e| e.stop_propagation(),
            onpointerdown: move |e| e.stop_propagation(),
            ondragstart: move |e| { e.prevent_default(); e.stop_propagation(); },
            onclick: move |e| e.stop_propagation(),
            ondoubleclick: move |e| e.stop_propagation(),
            oninput: move |e| v.set(e.value()),
            onkeydown: move |e: KeyboardEvent| {
                e.stop_propagation();
                match e.key() {
                    Key::Enter => { e.prevent_default(); done.set(true); on_done.call(if unchanged(&v()) { None } else { Some(Some(v())) }); }
                    Key::Escape => { e.prevent_default(); done.set(true); on_done.call(None); }
                    _ => {}
                }
            },
            onblur: move |_| if !done() { done.set(true); on_done.call(if unchanged2(&v()) { None } else { Some(Some(v())) }) },
        }
    }
}

/// "Stop and shut down?" / "Stop and archive?" for a chat that is working or waiting on you.
#[component]
pub fn ConfirmStop(entry: SessionEntry, archive: bool, on_intent: EventHandler<ChatIntent>, on_close: EventHandler<()>) -> Element {
    let agent = crate::agents::look_of_id(&entry.agent.0, entry.kind).name;
    let doing = if entry.state == SessionState::WaitingOnYou { "is waiting on you" } else { "is working" };
    let (title, what, go) = if archive {
        ("Stop and archive?", "Archiving stops it", "Stop and archive")
    } else {
        ("Stop and shut down?", "Shutting down stops it", "Stop and shut down")
    };
    let sid = entry.session_id.clone();
    rsx! {
        div { class: "fixed inset-0 z-30 bg-bg/40", onclick: move |_| on_close.call(()) }
        div { "data-dialog": "confirm-stop", "data-display-unscaled": "yes", class: "confirm-stop fixed left-1/2 top-[30%] -translate-x-1/2 z-40 w-[300px] rounded-[10px] border border-line2 bg-panel p-3.5 shadow-[0_16px_40px_rgba(0,0,0,.55)] outline-none",
            tabindex: "0",
            onmounted: focus_on_mount,
            onkeydown: move |e: KeyboardEvent| { e.stop_propagation(); if e.key() == Key::Escape { on_close.call(()) } },
            div { class: "flex items-center gap-2",
                div { class: "text-fg-strong font-semibold text-[13px]", "{title}" }
                CloseX { on_close: move |_| on_close.call(()) }
            }
            div { class: "mt-1 text-fg-dim text-[12px] leading-snug", "{agent} {doing}. {what}; everything so far is kept." }
            div { class: "mt-3 flex justify-end gap-2",
                button { class: "confirm-cancel h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer", onclick: move |_| on_close.call(()), "Cancel" }
                button { class: "confirm-go h-7 px-3 rounded-[7px] bg-red text-bg font-semibold text-[12px] cursor-pointer",
                    onclick: move |_| {
                        on_close.call(());
                        on_intent.call(if archive {
                            ChatIntent::ArchiveChat { session_id: sid.clone(), confirmed: true }
                        } else {
                            ChatIntent::ShutdownChat { session_id: sid.clone(), confirmed: true }
                        });
                    },
                    "{go}"
                }
            }
        }
    }
}

/// "Archived <name> · Undo", for a few seconds after archiving.
#[component]
pub fn ArchivedBar(session_id: SessionId, name: String, on_intent: EventHandler<ChatIntent>, on_close: EventHandler<()>) -> Element {
    rsx! {
        div { class: "archived-bar fixed left-2 bottom-[132px] z-20 w-[260px] flex items-center gap-2 h-9 px-3 rounded-[9px] border border-line2 bg-raised shadow-[0_10px_24px_rgba(0,0,0,.45)] text-[12.5px] text-fg",
            span { class: "text-muted", Glyph { name: "box" } }
            span { class: "truncate flex-1", "Archived {name}" }
            button { class: "undo-archive shrink-0 text-blue font-semibold cursor-pointer hover:underline",
                onclick: move |_| { on_close.call(()); on_intent.call(ChatIntent::RestoreChat { session_id: session_id.clone() }) },
                "Undo"
            }
        }
    }
}

/// "Removed <name> from <project> · Undo", for a few seconds after removing a chat from a
/// project; Undo puts it back in that project's list.
#[component]
pub fn RemovedBar(session_id: SessionId, name: String, project: String, project_name: String, on_intent: EventHandler<ChatIntent>, on_close: EventHandler<()>) -> Element {
    rsx! {
        div { class: "removed-bar fixed left-2 bottom-[132px] z-20 w-[300px] flex items-start gap-2 min-h-9 px-3 py-2 rounded-[9px] border border-line2 bg-raised shadow-[0_10px_24px_rgba(0,0,0,.45)] text-[12.5px] leading-snug text-fg",
            span { class: "text-muted pt-px", Glyph { name: "minus" } }
            span { class: "flex-1 min-w-0 line-clamp-2 break-words", title: "Removed {name} from {project_name}", "Removed {name} from {project_name}" }
            button { class: "undo-remove shrink-0 text-blue font-semibold cursor-pointer hover:underline",
                onclick: move |_| { on_close.call(()); on_intent.call(ChatIntent::UndoRemove { session_id: session_id.clone(), project: project.clone() }) },
                "Undo"
            }
        }
    }
}

/// "Delete project?": names the project and says what stays. Only the project goes: its
/// name and its grouping of folders; its tabs close in every window.
#[component]
pub fn ConfirmDeleteProject(project: wire::Project, on_intent: EventHandler<ChatIntent>, on_close: EventHandler<()>) -> Element {
    let id = project.id.clone();
    let n = project.folders.len();
    let folders = if n == 1 { "its folder".to_owned() } else { format!("its {n} folders") };
    // Its services (the services page): stopping them is asked here, in the same question. Off unless ticked.
    let services = try_use_context::<super::services::ServicesCtx>().map(|s| s.state.read().services.iter().filter(|r| r.on(&project.id)).count()).unwrap_or(0);
    let mut stop_services = use_signal(|| false);
    rsx! {
        div { class: "fixed inset-0 z-30 bg-bg/40", onclick: move |_| on_close.call(()) }
        div { "data-dialog": "delete-project", "data-display-unscaled": "yes", class: "delete-project fixed left-1/2 top-[30%] -translate-x-1/2 z-40 w-[340px] rounded-[10px] border border-line2 bg-panel p-3.5 shadow-[0_16px_40px_rgba(0,0,0,.55)] outline-none",
            tabindex: "0",
            onmounted: focus_on_mount,
            onkeydown: move |e: KeyboardEvent| { e.stop_propagation(); if e.key() == Key::Escape { on_close.call(()) } },
            div { class: "flex items-center gap-2",
                div { class: "delete-project-title min-w-0 flex-1 break-words text-fg-strong font-semibold text-[13px] leading-snug", "Delete project “{project.name}”?" }
                CloseX { on_close: move |_| on_close.call(()) }
            }
            div { class: "delete-project-what mt-1 text-fg-dim text-[12px] leading-snug",
                "Its tabs close in every window. Chats aren't touched: {folders} and their chats stay in Open… and in any other project with them, and so do their folder settings."
            }
            if services > 0 {
                label { class: "delete-project-services mt-2.5 flex items-center gap-2 text-fg text-[12px] cursor-pointer select-none",
                    input { r#type: "checkbox", class: "accent-red", checked: stop_services(), onchange: move |_| stop_services.set(!stop_services()) }
                    if services == 1 { "Stop its service as well" } else { "Stop its {services} services as well" }
                }
            }
            div { class: "mt-3 flex justify-end gap-2",
                button { class: "confirm-cancel h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer", onclick: move |_| on_close.call(()), "Cancel" }
                button { class: "confirm-go h-7 px-3 rounded-[7px] bg-red text-bg font-semibold text-[12px] cursor-pointer",
                    onclick: move |_| on_intent.call(ChatIntent::DeleteProject { id: id.clone(), confirmed: true, stop_services: stop_services() }),
                    "Delete project"
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(state: &str) -> SessionEntry {
        serde_json::from_value(serde_json::json!({
            "session_id": "s1", "agent": "claude", "kind": "claude",
            "folder": { "path": "/f", "name": "f", "display": "/f", "branch": null },
            "title": "Round Table", "state": state, "updated_at": "2026-10-23T10:00:00Z"
        }))
        .unwrap()
    }

    /// Rewind to here: offered between turns; dimmed with why mid-turn and for an agent that
    /// can't rewind.
    #[test]
    fn rewind_is_offered_between_turns_and_dimmed_with_why_otherwise() {
        let can = (true, "rewinds natively".to_owned());
        let cant = (false, "this agent can't rewind a chat".to_owned());
        assert_eq!(rewind_off(false, Some(&can)), None);
        assert_eq!(rewind_off(true, Some(&can)).as_deref(), Some("after this turn"));
        assert_eq!(rewind_off(false, Some(&cant)).as_deref(), Some("this agent can't rewind a chat"));
        assert_eq!(rewind_off(true, Some(&cant)).as_deref(), Some("after this turn"));
    }

    /// Fork: offered for a chat between turns, running or shut down; dimmed with why while
    /// it is mid-turn, and for an agent that can't fork, in its words; never on an archived chat.
    #[test]
    fn fork_is_offered_between_turns_and_dimmed_with_why_otherwise() {
        let can = Some((true, "natively".to_owned()));
        for st in ["idle", "closed", "done"] {
            let m = fork_item(&entry(st), can.clone());
            assert_eq!(m.intent, MenuAction::Intent(ChatIntent::ForkChat { session_id: SessionId::new("s1") }), "{st}");
        }
        for st in ["working", "waiting_on_you", "starting"] {
            assert_eq!(fork_item(&entry(st), can.clone()).intent, MenuAction::Off("after this turn".into()), "{st}");
        }
        let cant = fork_item(&entry("idle"), Some((false, "this agent can't fork a chat".into())));
        assert_eq!(cant.intent, MenuAction::Off("this agent can't fork a chat".into()));
        // In the menu: after Start (shut down) or Shut down; an archived chat has Rename and Restore only.
        let labels = |e: &SessionEntry| chat_items(e, None).iter().map(|m| m.label).collect::<Vec<_>>();
        assert_eq!(labels(&entry("closed"))[..6], ["Rename", "Icon…", "Start", "Keep running", "Fork", "Archive"]);
        assert_eq!(labels(&entry("idle"))[..6], ["Rename", "Icon…", "Shut down", "Keep running", "Fork", "Archive"]);
        let mut archived = entry("closed");
        archived.archived_at = Some("2026-10-23T11:00:00Z".into());
        assert_eq!(labels(&archived), ["Rename", "Icon…", "Restore"]);
    }

    #[test]
    fn compact_menus_cap_top_level_rows_and_group_secondary_actions_in_submenus() {
        let live = entry("idle");
        let chat_pane = chat_items_compact(&live, None, Some("p1".into()), false, true);
        let sample_views = &[("code", "Change to Code", "code"), ("git", "Change to Git", "git")];
        let pane_part = pane_items_compact_with_views("p1", sample_views, true, true, false, false, true);
        // 5 base chat items (+ up to 2 injected agent rows = 7) + 4 pane rows (Split right, Split down, Change view, Move pane) = <= 11 top-level rows.
        let chat_non_headings: Vec<_> = chat_pane.iter().filter(|m| m.intent != MenuAction::Heading).collect();
        let pane_non_headings: Vec<_> = pane_part.iter().filter(|m| m.intent != MenuAction::Heading).collect();
        assert_eq!(chat_non_headings.len(), 5);
        assert_eq!(pane_non_headings.len(), 4);
        assert!(chat_non_headings.len() + 2 + pane_non_headings.len() <= 11);
        assert!(pane_non_headings.iter().any(|m| m.label == "Split right" && matches!(m.intent, MenuAction::Intent(ChatIntent::PaneSplit { dir: wire::SplitDir::Row, .. }))));
        assert!(pane_non_headings.iter().any(|m| m.label == "Split down" && matches!(m.intent, MenuAction::Intent(ChatIntent::PaneSplit { dir: wire::SplitDir::Column, .. }))));
        assert!(!pane_non_headings.iter().any(|m| m.label == "Split pane"));
        // Float, Lock, Close are not duplicated in the compact pane group.
        for forbidden in ["Float pane", "Put back", "Lock pane", "Unlock pane", "Close pane"] {
            assert!(!pane_non_headings.iter().any(|m| m.label == forbidden), "unexpected duplicate {forbidden}");
        }
        // Floating pane omits Move pane…
        let float_pane = pane_items_compact_with_views("p1", sample_views, true, true, false, true, true);
        assert!(!float_pane.iter().any(|m| m.label == "Move pane…"));
        // Sidebar compact menu has Open beside and zero Add folder…
        let sidebar = chat_items_compact(&live, None, None, true, false);
        assert_eq!(sidebar[0].label, "Open beside");
        assert!(!sidebar.iter().any(|m| m.label == "Add folder…"));
        assert!(matches!(sidebar.last().map(|m| &m.intent), Some(MenuAction::Submenu(_))));
    }

    #[test]
    fn submenu_fixed_style_escapes_sidebar_and_flips_near_right_edge() {
        // Sidebar chat menu near left edge opens submenu to the right of menu_right.
        assert_eq!(
            compute_submenu_fixed_style(60.0, 250.0, 390.0, 1440.0, 1.0),
            "left: 254.0px; top: 386.0px;"
        );
        // Right-side pane menu flips submenu to the left of menu_left.
        assert_eq!(
            compute_submenu_fixed_style(1200.0, 1420.0, 200.0, 1440.0, 1.0),
            "right: 244.0px; top: 196.0px;"
        );
    }
}
