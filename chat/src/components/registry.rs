//! The widget registry: one declared list of what a pane can hold. The pane frame
//! (`workspace_view::PaneView`) draws every pane's chrome (header, folder pill, ⋯ and right-click
//! menu with Split, Change to and Close, focus, drag-to-edge, the folder question) and asks the
//! entry only for its parts. Adding a widget is adding one `WidgetDef` here: the frame, the menus,
//! the chooser, the narrow-width chips, persistence and the generated regress checks read this list.

use agent_client_protocol_schema::v1::SessionId;
use dioxus::prelude::*;
use wire::{PaneWidget, SessionState};

use super::{
    Composer, PaneCtx, PaneStatus, SubagentView, Thread,
    chat_actions::{Glyph, MenuAction, MenuItem, NameEdit, chat_items},
};
use crate::model::{ChatIntent, Dictation, SessionLog, TurnState};

/// What every part of a widget is given.
#[derive(Props, Clone, PartialEq)]
pub struct WidgetProps {
    pub pane: String,
    /// The folder it shows (a chat's own folder; empty when a widget has none yet).
    pub folder: String,
    /// The chat in the pane (the Chat widget).
    pub session: Option<String>,
    /// The pane's saved widget record (every kind but Chat).
    pub widget: Option<PaneWidget>,
    /// The only pane in the tab.
    pub alone: bool,
    pub focused: bool,
}

/// One kind of widget.
pub struct WidgetDef {
    /// Its id, as saved in the layout ("chat" is a pane holding a chat).
    pub id: &'static str,
    pub name: &'static str,
    /// A `Glyph` name, for the menus, the chooser and the chips.
    pub glyph: &'static str,
    /// Its icon's colour class.
    pub tint: &'static str,
    /// Its Change to item ("Change to Git").
    pub change_label: &'static str,
    /// The folder pill's item for it, when it needs a folder ("Open Git to the right").
    pub beside_label: &'static str,
    /// One line for the chooser's tooltip.
    pub blurb: &'static str,
    /// The frame asks for a folder before it draws the body.
    pub needs_folder: bool,
    /// The header shows the folder pill (Settings has none: its folder is the one it shows).
    pub folder_pill: bool,
    /// Offered in the folder pill's "Open … to the right" though it needs no folder (the Session viewer).
    pub beside: bool,
    /// Shown only with the test flag (sessionStorage `agent-chat.test-widgets` = `1`).
    pub test_only: bool,
    /// The header's icon (default: the glyph in its tint).
    pub head_icon: Option<fn(&WidgetProps) -> Element>,
    /// Its title, for the chips and the header (default: the name).
    pub title: Option<fn(&WidgetProps) -> String>,
    /// The header's title as a component (default: the title as text).
    pub title_view: Option<fn(WidgetProps) -> Element>,
    /// Rename, from its menu.
    pub on_rename: Option<fn(&WidgetProps)>,
    /// The header's extras slot.
    pub extras: Option<fn(WidgetProps) -> Element>,
    /// What the extras slot shows, as entries of the pane's menu: the badges, when the header is too
    /// narrow for them. Empty when the slot shows nothing.
    pub badges: Option<fn(&WidgetProps) -> Vec<MenuItem>>,
    /// Its own menu items, before the pane's.
    pub menu: Option<fn(&WidgetProps) -> Vec<MenuItem>>,
    pub body: fn(WidgetProps) -> Element,
}

pub static WIDGETS: &[WidgetDef] = &[
    WidgetDef {
        id: "chat",
        name: "Chat",
        glyph: "chat",
        tint: "text-blue",
        change_label: "Change to Chat",
        beside_label: "Open Chat to the right",
        blurb: "New chat",
        needs_folder: false,
        folder_pill: true,
        beside: false,
        test_only: false,
        head_icon: Some(chat_icon),
        title: Some(chat_title),
        title_view: Some(ChatTitle),
        on_rename: Some(chat_rename),
        extras: Some(ChatExtras),
        badges: Some(chat_badges),
        menu: Some(chat_menu),
        body: ChatBody,
    },
    WidgetDef {
        id: "git",
        name: "Git",
        glyph: "git",
        tint: "text-purple",
        change_label: "Change to Git",
        beside_label: "Open Git to the right",
        blurb: "The folder's history and status",
        needs_folder: true,
        folder_pill: true,
        beside: false,
        test_only: false,
        head_icon: None,
        title: None,
        title_view: None,
        on_rename: None,
        extras: None,
        badges: None,
        menu: None,
        body: GitBody,
    },
    WidgetDef {
        id: "code",
        name: "Code",
        glyph: "code",
        tint: "text-cyan",
        change_label: "Change to Code",
        beside_label: "Open Code to the right",
        blurb: "The folder's files, to read and edit",
        needs_folder: true,
        folder_pill: true,
        beside: false,
        test_only: false,
        head_icon: None,
        title: None,
        title_view: None,
        on_rename: None,
        extras: None,
        badges: None,
        menu: None,
        body: CodeBody,
    },
    // The Browser pane: web pages, PDFs and our own folders' pages, beside the chat.
    WidgetDef {
        id: "browser",
        name: "Browser",
        glyph: "globe",
        tint: "text-green",
        change_label: "Change to Browser",
        beside_label: "Open Browser to the right",
        blurb: "Web pages, PDFs and pages from your folders",
        needs_folder: false,
        folder_pill: true,
        beside: false,
        test_only: false,
        head_icon: None,
        title: Some(super::browser::title),
        title_view: None,
        on_rename: None,
        extras: None,
        badges: None,
        menu: None,
        body: super::browser::BrowserBody,
    },
    // Settings: a view beside your chat; its section and folder are its record's.
    WidgetDef {
        id: "settings",
        name: "Settings",
        glyph: "gear",
        tint: "text-fg-dim",
        change_label: "Change to Settings",
        beside_label: "Open Settings to the right",
        blurb: "Everything you can change, under one search",
        needs_folder: false,
        folder_pill: false,
        beside: false,
        test_only: false,
        head_icon: None,
        title: None,
        title_view: Some(super::settings::SettingsTitle),
        on_rename: None,
        extras: None,
        badges: None,
        menu: None,
        body: super::settings::SettingsBody,
    },
    // The Session viewer: the memory's pyramid, read and summary of the chat beside it.
    WidgetDef {
        id: "dt",
        name: "Session viewer",
        glyph: "pyramid",
        tint: "text-purple",
        change_label: "Change to Session viewer",
        beside_label: "Open Session viewer to the right",
        blurb: "How the memory holds this chat, and what a read of it pulls",
        needs_folder: false,
        folder_pill: false,
        beside: true,
        test_only: false,
        head_icon: Some(super::dt_viewer::DtHeadIcon),
        title: None,
        title_view: Some(super::dt_viewer::DtTitle),
        on_rename: None,
        extras: None,
        badges: None,
        menu: None,
        body: super::dt_viewer::DtViewerBody,
    },
    // Services: the servers the Gateway runs for the tab's project.
    WidgetDef {
        id: "services",
        name: "Services",
        glyph: "server",
        tint: "text-green",
        change_label: "Change to Services",
        beside_label: "Open Services to the right",
        blurb: "The project's servers, run by the Gateway: state, port, log",
        needs_folder: false,
        folder_pill: false,
        beside: true,
        test_only: false,
        head_icon: None,
        title: None,
        title_view: None,
        on_rename: None,
        extras: None,
        badges: None,
        menu: None,
        body: super::services::ServicesBody,
    },
    // The proof that a new widget needs only its entry: behind the test flag.
    WidgetDef {
        id: "about",
        name: "About",
        glyph: "about",
        tint: "text-green",
        change_label: "Change to About",
        beside_label: "Open About to the right",
        blurb: "What the folder holds",
        needs_folder: true,
        folder_pill: true,
        beside: false,
        test_only: true,
        head_icon: None,
        title: None,
        title_view: None,
        on_rename: None,
        extras: None,
        badges: None,
        menu: None,
        body: AboutBody,
    },
];

/// The test flag: test-only widgets are offered.
pub fn test_widgets() -> bool {
    web_sys::window()
        .and_then(|w| w.session_storage().ok().flatten())
        .and_then(|s| s.get_item("agent-chat.test-widgets").ok().flatten())
        .is_some_and(|v| v == "1")
}

static FEATURE_WIDGETS: std::sync::LazyLock<Vec<(&'static str, WidgetDef)>> =
    std::sync::LazyLock::new(|| {
        crate::features::registered_feature_panes()
            .iter()
            .map(|fp| {
                (
                    fp.flag,
                    WidgetDef {
                        id: fp.id,
                        name: fp.name,
                        glyph: fp.glyph,
                        tint: fp.tint,
                        change_label: fp.change_label,
                        beside_label: fp.beside_label,
                        blurb: fp.blurb,
                        needs_folder: fp.needs_folder,
                        folder_pill: fp.folder_pill,
                        beside: fp.beside,
                        test_only: false,
                        head_icon: None,
                        title: None,
                        title_view: None,
                        on_rename: None,
                        extras: None,
                        badges: None,
                        menu: None,
                        body: FeaturePaneBridgeBody,
                    },
                )
            })
            .collect()
    });

/// Reactive prototype flag lookup subscribing callers to live `DevFlags` updates.
fn flag_on(flag: &str) -> bool {
    try_consume_context::<super::open_box::OpenCtx>()
        .is_some_and(|o| o.registry.read().dev_flags.on(flag))
}

/// Generic bridge from `&'static WidgetDef` into a registered [`crate::features::display_host::FeaturePaneDef`].
#[allow(non_snake_case)]
fn FeaturePaneBridgeBody(props: WidgetProps) -> Element {
    let kind_id = props.widget.as_ref().map(|w| w.kind.id()).unwrap_or("");
    let Some(fp) = crate::features::registered_feature_panes()
        .iter()
        .copied()
        .find(|p| p.id == kind_id && flag_on(p.flag))
    else {
        return rsx! {};
    };
    let folder = fp.needs_folder.then(|| props.folder.clone());
    (fp.render_body)(crate::features::display_host::FeaturePaneProps {
        pane: props.pane,
        folder,
        alone: props.alone,
        focused: props.focused,
    })
}

/// The widgets offered on this page, in order.
pub fn registry() -> Vec<&'static WidgetDef> {
    let test = test_widgets();
    let mut out: Vec<&'static WidgetDef> = WIDGETS.iter().filter(|d| test || !d.test_only).collect();
    for (flag, def) in FEATURE_WIDGETS.iter() {
        if flag_on(flag) {
            out.push(def);
        }
    }
    out
}

/// A kind by id (test-only kinds too: a saved layout keeps them; prototype panes require their flag ON).
pub fn def_of(id: &str) -> Option<&'static WidgetDef> {
    if let Some(d) = WIDGETS.iter().find(|d| d.id == id) {
        return Some(d);
    }
    FEATURE_WIDGETS
        .iter()
        .find(|(flag, d)| d.id == id && flag_on(flag))
        .map(|(_, d)| d)
}

/// If `id` belongs to a registered feature-pane prototype whose flag is currently OFF, return its
/// display name so `PaneView` can render a calm placeholder without losing the split slot.
pub fn disabled_feature_pane_name(id: &str) -> Option<&'static str> {
    FEATURE_WIDGETS
        .iter()
        .find(|(flag, d)| d.id == id && !flag_on(flag))
        .map(|(_, d)| d.name)
}

/// What a pane holds: its widget's kind, Chat for a chat, `None` when empty.
pub fn kind_of(session: &Option<String>, widget: &Option<PaneWidget>) -> Option<&'static WidgetDef> {
    match widget {
        Some(w) => def_of(w.kind.id()),
        None if session.is_some() => def_of("chat"),
        None => None,
    }
}

/// The least width of a pane's name while the header gives way: about one word ("the name needs to be
/// seen in most cases"). A shorter name keeps its own width; a title that never shortens (Services,
/// Settings) keeps all of it.
pub const NAME_LEAST: f64 = 64.0;

/// A part's title (the name unless it says otherwise).
pub fn title_of(d: &WidgetDef, p: &WidgetProps) -> String {
    d.title.map(|t| t(p)).unwrap_or_else(|| d.name.to_owned())
}

/// A part with hooks runs in its own scope; keyed by pane and kind where it is placed.
#[allow(non_snake_case)]
pub fn WidgetPart(p: WidgetPartProps) -> Element {
    (p.part)(p.props)
}

#[derive(Props, Clone)]
pub struct WidgetPartProps {
    part: fn(WidgetProps) -> Element,
    props: WidgetProps,
}

impl PartialEq for WidgetPartProps {
    fn eq(&self, o: &Self) -> bool {
        std::ptr::fn_addr_eq(self.part, o.part) && self.props == o.props
    }
}

// ---- Chat ----

fn chat_log(p: &WidgetProps) -> Option<SessionLog> {
    let ctx = consume_context::<PaneCtx>();
    let sid = SessionId::new(p.session.clone()?);
    ctx.log_index.peek().get(&sid).copied()
}

fn chat_icon(p: &WidgetProps) -> Element {
    match chat_log(p) {
        Some(l) => {
            let (k, ic, ag) = { let e = l.entry.read(); (e.kind, e.icon.clone(), e.agent.0.to_string()) };
            rsx! { super::icon_picker::ChatMark { icon: ic, kind: k, size: 22, agent: ag } }
        }
        None => rsx! { span { class: "text-blue", Glyph { name: "chat" } } },
    }
}

fn chat_title(p: &WidgetProps) -> String {
    chat_log(p).map(|l| l.entry.read().shown_name()).unwrap_or_else(|| "Chat".to_owned())
}

fn chat_rename(p: &WidgetProps) {
    let mut renaming = consume_context::<PaneCtx>().renaming;
    if let Some(s) = p.session.clone() {
        renaming.set(Some((SessionId::new(s), false)));
    }
}

fn chat_menu(p: &WidgetProps) -> Vec<MenuItem> {
    match chat_log(p) {
        Some(l) => {
            let e = l.entry.read().clone();
            if l.read_only.read().is_some() {
                return vec![];
            }
            // The open tab's project: a chat in its view can be removed from it.
            // Subscribe via `ws.read()` so Remove/Undo immediately refreshes the pane's header menu.
            let ws = consume_context::<PaneCtx>().ws;
            let project = {
                let w = ws.read();
                let pid = w.tabs.iter().find(|t| t.id == w.active).and_then(|t| t.project.clone());
                pid.and_then(|id| w.projects.iter().find(|p| p.id == id).cloned())
            };
            let rethink_on = try_consume_context::<super::open_box::OpenCtx>()
                .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::CONTEXT_MENU_RETHINK));
            if rethink_on {
                return super::chat_actions::chat_items_compact(
                    &e,
                    project.as_ref(),
                    Some(p.pane.clone()),
                    false,
                    e.archived_at.is_none() && crate::agents::reviews(&e.agent.0),
                );
            }
            let mut v: Vec<MenuItem> = chat_items(&e, project.as_ref()).into_iter().filter(|m| !matches!(m.intent, MenuAction::Intent(ChatIntent::OpenIn { .. }))).collect();
            // Icon… opens the picker above this pane's box.
            for m in v.iter_mut() {
                if let MenuAction::Intent(ChatIntent::PickIcon { pane, .. }) = &mut m.intent {
                    *pane = Some(p.pane.clone());
                }
            }
            // Only for an agent whose changes the host can read (our harness's snapshots; 0.1.0: Claude's and Codex's keep none).
            if e.archived_at.is_none() && crate::agents::reviews(&e.agent.0) {
                v.push(MenuItem { label: "Review changes", key: "Alt R", icon: "rename", intent: MenuAction::Intent(ChatIntent::OpenReview { session_id: e.session_id.clone() }) });
            }
            v
        }
        None => vec![],
    }
}

/// The shut-down bar behind `pane-crunch` (`header_fit::gives_way`): with the flag off the bar is drawn as before, in
/// `ChatThread`. Its parts give way by the pane's width (the pane is a size container): under 420 px Archive's key
/// chip goes, under 340 px Archive's word (the box stays, its title says Archive), and "Shut down" shortens with "…"
/// last; the bar never wraps and Start stays whole.
#[component]
fn StartBarCrunched(sid3: SessionId, sid4: SessionId, elsewhere: bool, on_intent: EventHandler<ChatIntent>) -> Element {
    rsx! {
        div { class: "px-3 @[640px]:px-5 pb-2 shrink-0",
            div { class: "start-bar w-full flex items-center gap-2.5 h-10 pl-3.5 pr-1.5 rounded-[10px] border border-line2 bg-panel text-fg-dim text-[12.5px] whitespace-nowrap overflow-hidden",
                "data-crunch": "yes",
                span { class: "shrink-0 text-muted", Glyph { name: "power" } }
                span { class: "start-bar-label min-w-0 truncate", "Shut down" }
                span { class: "ml-auto" }
                button { class: "archive-btn shrink-0 inline-flex items-center gap-1.5 h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12.5px] cursor-pointer hover:border-blue",
                    title: "Archive (Alt A)",
                    onclick: move |_| on_intent.call(ChatIntent::ArchiveChat { session_id: sid4.clone(), confirmed: false }),
                    Glyph { name: "box" }
                    span { class: "archive-word @max-[340px]:hidden", "Archive" }
                    span { class: "kbd @max-[420px]:hidden", "Alt A" }
                }
                if !elsewhere {
                    button { class: "start-btn shrink-0 inline-flex items-center gap-1.5 h-7 px-3 rounded-[7px] bg-blue text-bg font-semibold text-[12.5px] cursor-pointer",
                        onclick: move |_| on_intent.call(ChatIntent::StartChat { session_id: sid3.clone() }),
                        Glyph { name: "play" } "Start"
                    }
                }
            }
        }
    }
}

/// The chat's name: double-click renames it in place.
#[allow(non_snake_case)]
fn ChatTitle(props: WidgetProps) -> Element {
    let ctx = use_context::<PaneCtx>();
    let open_ctx_opt = try_use_context::<crate::components::open_box::OpenCtx>();
    let roll_ui_opt = try_use_context::<crate::features::roll::RollUiCtx>();
    let mut renaming = ctx.renaming;
    let on_intent = ctx.on_intent;
    let Some(l) = chat_log(&props) else { return rsx! { span { class: "session-title text-[14.5px] font-semibold text-fg-strong", "Chat" } } };
    let entry = l.entry.read().clone();
    let read_only = l.read_only.read().is_some();
    let sid = entry.session_id.clone();
    let title = entry.shown_name();
    let editing = renaming().as_ref().is_some_and(|(r, in_rail)| *r == sid && !*in_rail);
    let unified_attached = open_ctx_opt
        .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::UNIFIED_AGENT_IDENTITY))
        && roll_ui_opt.is_some_and(|r| r.attached_sessions.read().contains(sid.0.as_ref()));
    let (rn, dn) = (sid.clone(), sid.clone());
    if editing {
        return rsx! {
            div { class: "min-w-0 w-[280px] flex flex-col gap-0.5 text-[14.5px] font-semibold",
                NameEdit { initial: title.clone(),
                    on_done: move |r: Option<Option<String>>| {
                        renaming.set(None);
                        if let Some(name) = r {
                            on_intent.call(ChatIntent::RenameChat { session_id: dn.clone(), name });
                            if let Some(mut rui) = roll_ui_opt {
                                rui.bump_refresh();
                            }
                        }
                    }
                }
                if unified_attached {
                    span {
                        class: "rename-agent-sync-hint text-[10px] font-normal text-muted leading-none truncate",
                        "Renames agent and active chat"
                    }
                }
            }
        };
    }
    rsx! {
        span { class: "session-title min-w-0 truncate text-[14.5px] font-semibold text-fg-strong cursor-text", title: "{title} · double-click to rename",
            ondoubleclick: move |_| if !read_only { renaming.set(Some((rn.clone(), false))) },
            "{title}"
        }
    }
}

/// Archived, read-only, Review changes.
#[allow(non_snake_case)]
fn ChatExtras(props: WidgetProps) -> Element {
    let on_intent = use_context::<PaneCtx>().on_intent;
    let Some(l) = chat_log(&props) else { return rsx! {} };
    let entry = l.entry.read().clone();
    let read_only = l.read_only.read().is_some();
    let sid = entry.session_id.clone();
    rsx! {
        if entry.archived_at.is_some() {
            span { class: "archived-badge shrink-0 inline-flex items-center gap-1.5 h-6 px-[9px] rounded-xl bg-card border border-line2 text-fg-dim text-[11.5px]",
                Glyph { name: "box" } "Archived"
            }
        }
        if read_only {
            span { class: "shrink-0 inline-flex items-center h-6 px-[9px] rounded-xl bg-card border border-line2 text-fg-dim text-[11.5px]", "read-only" }
        } else if props.alone && crate::agents::reviews(&entry.agent.0) {
            button { class: "review-btn shrink-0 h-7 inline-flex items-center gap-1.5 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12.5px] cursor-pointer",
                onclick: move |_| on_intent.call(ChatIntent::OpenReview { session_id: sid.clone() }),
                "Review changes"
            }
        }
    }
}

/// The badges [`ChatExtras`] shows, as the pane menu's entries when the header has no room for them:
/// Archived and read-only say what the chat is; Review changes opens the review, as its button does.
fn chat_badges(props: &WidgetProps) -> Vec<MenuItem> {
    use super::chat_actions::{HeaderAct, HeaderEntry};
    let Some(l) = chat_log(props) else { return vec![] };
    let entry = l.entry.read().clone();
    let read_only = l.read_only.read().is_some();
    let shows = || MenuAction::Header(HeaderEntry { detail: String::new(), count: 0, note: String::new(), act: HeaderAct::Shows });
    let mut v = vec![];
    if entry.archived_at.is_some() {
        v.push(MenuItem { label: "Archived", key: "", icon: "box", intent: shows() });
    }
    if read_only {
        v.push(MenuItem { label: "read-only", key: "", icon: "box", intent: shows() });
    } else if props.alone && crate::agents::reviews(&entry.agent.0) {
        v.push(MenuItem { label: "Review changes", key: "Alt R", icon: "rename", intent: MenuAction::Intent(ChatIntent::OpenReview { session_id: entry.session_id.clone() }) });
    }
    v
}

/// The thread, its bars, the message box and the status line; a sub-agent's view when one is open.
#[allow(non_snake_case)]
fn ChatBody(props: WidgetProps) -> Element {
    let ctx = use_context::<PaneCtx>();
    let on_intent = ctx.on_intent;
    let mut dictation_owner = ctx.dictation_owner;
    let pane = props.pane.clone();
    // The pane's own intents: dictation belongs to the pane that started it.
    let pane_intent = {
        let p = pane.clone();
        let sess = props.session.clone();
        use_callback(move |i: ChatIntent| {
            if matches!(i, ChatIntent::StartDictation) {
                dictation_owner.set(Some(p.clone()));
                if crate::dictation_queue::dictation_queue_flag() {
                    if let Some(ref s) = sess {
                        on_intent.call(ChatIntent::StartDictationIn {
                            session_id: SessionId::new(s.clone()),
                            pane: p.clone(),
                        });
                        return;
                    }
                }
            }
            on_intent.call(i)
        })
    };
    let dictation = if dictation_owner().as_deref() == Some(pane.as_str()) { (ctx.dictation)() } else { Dictation::default() };
    let log = props.session.clone().and_then(|s| ctx.log_index.read().get(&SessionId::new(s)).copied());
    // A picture shown over this chat: opened in this pane, on this chat.
    let pictures = use_context::<super::picture_overlay::PictureCtx>().0;
    let over = pictures.read().get(&pane).cloned().filter(|p| props.session.as_deref() == Some(p.session.as_str()));
    let body = match (log, ctx.subagent.read().clone()) {
        (Some(l), Some(child)) if l.children.read().values().any(|c| c.entry.peek().session_id == child.entry.peek().session_id) => rsx! {
            SubagentView { log: child, parent: l, on_intent }
        },
        (Some(l), _) => {
            let entry = l.entry.read().clone();
            // A chat the Gateway holds read-only here (it ran in the person's own agent folder and this instance
            // keeps to Pioneer's) reads as any read-only one; never with `agent-folders` off.
            let read_only = l.read_only.read().clone().or_else(|| entry.held.clone());
            let shut = read_only.is_none() && entry.state == SessionState::Closed && entry.archived_at.is_none();
            // A sub-agent shown on its own: its task (from its parent's card) and its colour.
            let sub_task: Option<(String, &'static str)> = {
                let sessions = ctx.sessions.read();
                let me = entry.session_id.clone();
                sessions.sessions.iter().find_map(|e| e.subagents.iter().find(|c| c.is(me.0.as_ref())).map(|c| (e, c.session_id.clone()))).map(|(p, main)| {
                    let colour = super::branches::SUB_COLOURS[p.subagent_colour(main.0.as_ref()).unwrap_or(0) as usize % 4];
                    let idx = ctx.log_index.read();
                    // The parent's card, else the parent's entry as the host read it.
                    let task = idx.get(&p.session_id).and_then(|pl| {
                        let rows = pl.rows.read();
                        rows.iter().find_map(|r| match &*r.read() {
                            crate::model::Row::Subagent(i) if (i.session_id == me || i.session_id == main) && !i.task.is_empty() => Some(i.task.clone()),
                            _ => None,
                        })
                    });
                    let task = task.or_else(|| l.about.read().as_ref().and_then(|a| a.task.clone()));
                    (task.unwrap_or_else(|| "not in its parent's record here".into()), colour)
                })
            };
            let sid2 = entry.session_id.clone();
            let sid3 = entry.session_id.clone();
            let sid4 = entry.session_id.clone();
            let mut icon_picking = consume_context::<PaneCtx>().icon_picking;
            let picking_here = icon_picking.read().as_ref().is_some_and(|(s, p)| *s == entry.session_id && *p == pane);
            rsx! {
                Fragment { key: "{entry.session_id.0}",
                if let Some((task, colour)) = sub_task.clone() {
                    SubTask { task, colour }
                }
                Thread { log: l, pane: pane.clone(), on_intent }
                crate::visualize::VisAutoOpen { log: l, pane: pane.clone() }
                if let Some(why) = read_only.clone() {
                    div { class: "px-3 @[640px]:px-5 pb-3 shrink-0",
                        div { class: "read-only-bar w-full flex items-center gap-2.5 min-h-10 py-2 px-3.5 rounded-[10px] border border-line2 bg-panel text-fg-dim text-[12.5px]",
                            span { class: "text-muted", Glyph { name: "box" } }
                            span { class: "font-semibold text-fg shrink-0", "Read-only" }
                            span { class: "min-w-0", "{why}" }
                        }
                    }
                } else if let Some(at) = entry.archived_at.clone() {
                    {
                        let when = crate::clock::parse_rfc3339(&at).map(|t| crate::clock::day_and_time(t, crate::clock::now_secs())).unwrap_or_default();
                        rsx! {
                            div { class: "px-3 @[640px]:px-5 pb-2 shrink-0",
                                div { class: "restore-bar w-full flex items-center gap-2.5 h-10 pl-3.5 pr-1.5 rounded-[10px] border border-line2 bg-panel text-fg-dim text-[12.5px]",
                                    span { class: "text-muted", Glyph { name: "box" } }
                                    "Archived {when}"
                                    button { class: "restore-btn ml-auto inline-flex items-center gap-1.5 h-7 px-3 rounded-[7px] bg-blue text-bg font-semibold text-[12.5px] cursor-pointer",
                                        onclick: move |_| on_intent.call(ChatIntent::RestoreChat { session_id: sid2.clone() }),
                                        Glyph { name: "restore" } "Restore"
                                    }
                                }
                            }
                        }
                    }
                } else if let Some(app) = entry.elsewhere.clone().filter(|_| shut) {
                    // Live in another program: its thread follows that program's own record
                    // as it grows, read only. Start comes back when the program lets it go.
                    div { class: "px-3 @[640px]:px-5 pb-2 shrink-0",
                        div { class: "live-bar w-full flex items-center gap-2.5 min-h-10 py-1.5 pl-3.5 pr-1.5 rounded-[10px] border border-green/40 bg-green/5 text-fg-dim text-[12.5px]",
                            "data-app": "{app}",
                            span { class: "size-2 shrink-0 rounded-full bg-green shadow-[0_0_0_3px_rgba(158,206,106,.2)] animate-pulse motion-reduce:animate-none" }
                            span { class: "font-semibold text-fg shrink-0", "Live in {app}" }
                            span { class: "min-w-0 truncate", "Following it here, read-only. Start comes back here once {app} lets it go." }
                            span { class: "ml-auto" }
                            button { class: "archive-btn shrink-0 inline-flex items-center gap-1.5 h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12.5px] cursor-pointer hover:border-blue",
                                title: "Archive (Alt A): only this list changes",
                                onclick: move |_| on_intent.call(ChatIntent::ArchiveChat { session_id: sid4.clone(), confirmed: false }),
                                Glyph { name: "box" } "Archive"
                                span { class: "kbd", "Alt A" }
                            }
                        }
                    }
                } else if shut && super::header_fit::gives_way() {
                    // `pane-crunch` on: the same bar, giving way in a narrow pane (ux-documentation,: at about
                    // 280 px it wrapped and Start ran out of the pane): one line always, Archive's key goes first,
                    // then its word (the box and its title stay), then "Shut down" shortens with "…"; Start stays whole.
                    StartBarCrunched { sid3: sid3.clone(), sid4: sid4.clone(), elsewhere: entry.elsewhere.is_some(), on_intent }
                } else if shut {
                    // A pane restored with a chat that is shut down: it shows its history and Start.
                    div { class: "px-3 @[640px]:px-5 pb-2 shrink-0",
                        div { class: "start-bar w-full flex items-center gap-2.5 h-10 pl-3.5 pr-1.5 rounded-[10px] border border-line2 bg-panel text-fg-dim text-[12.5px]",
                            span { class: "text-muted", Glyph { name: "power" } }
                            "Shut down"
                            // Read first: Start, or sending a message, starts it; Archive is here too.
                            span { class: "ml-auto" }
                            button { class: "archive-btn inline-flex items-center gap-1.5 h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12.5px] cursor-pointer hover:border-blue",
                                title: "Archive (Alt A)",
                                onclick: move |_| on_intent.call(ChatIntent::ArchiveChat { session_id: sid4.clone(), confirmed: false }),
                                Glyph { name: "box" } "Archive"
                                span { class: "kbd", "Alt A" }
                            }
                            if entry.elsewhere.is_none() {
                                button { class: "start-btn inline-flex items-center gap-1.5 h-7 px-3 rounded-[7px] bg-blue text-bg font-semibold text-[12.5px] cursor-pointer",
                                    onclick: move |_| on_intent.call(ChatIntent::StartChat { session_id: sid3.clone() }),
                                    Glyph { name: "play" } "Start"
                                }
                            }
                        }
                    }
                }
                // The chat's icon picker, above this pane's box, when its ⋯ → Icon… was here.
                if picking_here {
                    div { class: "icon-picker-place shrink-0 px-3 @[640px]:px-5 pb-1.5",
                        super::icon_picker::IconPicker { session: entry.session_id.0.to_string(), icon: entry.icon.clone(),
                            on_close: move |_| icon_picking.set(None) }
                    }
                }
                Composer {
                    icon: entry.icon.clone(),
                    icon_chat: Some(entry.session_id.clone()),
                    pane: pane.clone(),
                    placeholder: if entry.archived_at.is_some() { Some("Send to restore this chat and carry on".to_owned()) } else if let Some(app) = entry.elsewhere.clone().filter(|_| shut) { Some(format!("Live in {app}: read-only here until it lets go")) } else if shut && entry.elsewhere.is_none() { Some("Send to start this chat and carry on".to_owned()) } else { None },
                    session: if read_only.is_some() || (shut && entry.elsewhere.is_some()) { None } else { Some(entry.session_id.clone()) },
                    // Held open only by its background agents: idle for the box.
                    turn: if l.held_open() { TurnState::Idle } else { l.turn.read().clone() },
                    held_open: l.held_open(),
                    others_working: l.others_working(),
                    modes: l.modes.read().clone(),
                    options: l.options.read().clone(),
                    agent: Some((entry.kind, entry.agent.0.rsplit('/').next().unwrap_or("agent").to_owned())),
                    reviews: crate::agents::reviews(&entry.agent.0),
                    queue: l.queue.read().clone(),
                    queue_mid: l.queue_mid.read().clone(),
                    queue_mail: l.queue_mail.read().clone(),
                    inflight_steers: l.inflight_steers.read().len(),
                    queue_note: l.queue_note.read().clone(),
                    steering: entry.steering == Some(true),
                    log: Some(l),
                    commands: entry.commands.clone(),
                    folder: entry.folder.path.clone(),
                    caps: entry.prompt_caps.clone(),
                    dictation: dictation.clone(),
                    on_intent: pane_intent,
                }
                PaneStatus { entry: entry.clone(), log: Some(l), on_intent: Some(on_intent) }
                }
            }
        }
        (None, _) => rsx! { div { class: "flex-1 grid place-items-center text-faint", "Opening…" } },
    };
    // The thread and the message box in one box, so the viewer covers them and nothing else.
    rsx! {
        div { class: "chat-body relative isolate flex-1 min-h-0 min-w-0 flex flex-col",
            {body}
            if let (Some(pic), Some(l)) = (over, log) {
                if pic.video {
                    super::video::VideoOverlay { key: "{pane}", pane: pane.clone(), pic, log: l, folder: props.folder.clone() }
                } else {
                    super::picture_overlay::PictureOverlay { key: "{pane}", pane: pane.clone(), pic, log: l, folder: props.folder.clone() }
                }
            }
        }
    }
}

// ---- Git and Code ----

#[allow(non_snake_case)]
fn GitBody(props: WidgetProps) -> Element {
    let on_intent = use_context::<PaneCtx>().on_intent;
    // A history or a comparison, kept as the pane's first `open` entry.
    let mode = props.widget.as_ref().and_then(|w| w.open.first().cloned()).filter(|m| crate::copies::git_mode(std::slice::from_ref(m)).is_some());
    rsx! { super::widgets::GitWidget { key: "{props.folder}-{mode.clone().unwrap_or_default()}", pane: props.pane.clone(), folder: props.folder.clone(), mode, on_intent } }
}

#[allow(non_snake_case)]
fn CodeBody(props: WidgetProps) -> Element {
    let on_intent = use_context::<PaneCtx>().on_intent;
    let Some(w) = props.widget.clone() else { return rsx! {} };
    rsx! { super::widgets::CodeWidget { key: "{props.folder}", pane: props.pane.clone(), widget: w, on_intent } }
}

// ---- About (test flag only) ----

/// The folder at a glance: its path, its chats and how many are running.
#[allow(non_snake_case)]
fn AboutBody(props: WidgetProps) -> Element {
    let ctx = use_context::<PaneCtx>();
    let s = ctx.sessions.read();
    let chats: Vec<_> = s.sessions.iter().filter(|e| e.folder.path == props.folder && e.archived_at.is_none()).collect();
    let live = chats.iter().filter(|e| e.state != SessionState::Closed).count();
    rsx! {
        div { class: "about-widget flex-1 min-h-0 overflow-y-auto p-6 flex flex-col gap-2 text-[13px] text-fg-dim",
            div { class: "font-mono text-fg-strong", "{props.folder}" }
            div { class: "about-chats", "{chats.len()} chats here, {live} running" }
        }
    }
}


/// A sub-agent's task above its record: three lines, and "Show all" for a long one, which
/// then scrolls inside at most a third of the window, so it never spills over the pane below.
#[component]
fn SubTask(task: String, colour: &'static str) -> Element {
    let mut open = use_signal(|| false);
    let long = task.lines().count() > 3 || task.chars().count() > 240;
    let body = if open() { "max-h-[33vh] overflow-y-auto" } else { "line-clamp-3" };
    rsx! {
        div { class: "px-3 @[640px]:px-5 pt-3 shrink-0",
            div { class: "sub-task w-full flex items-start gap-2.5 py-2 px-3.5 rounded-[10px] border border-line2 bg-card text-[12.5px] overflow-hidden",
                "data-open": if open() { "yes" } else { "no" },
                style: "border-left: 3px solid {colour}",
                span { class: "sub-colour size-2 mt-[5px] rounded-full shrink-0", style: "background: {colour}" }
                span { class: "font-semibold text-fg shrink-0", "Task" }
                span { class: "sub-task-text min-w-0 flex-1 text-fg-dim whitespace-pre-wrap break-words {body}", "{task}" }
                if long {
                    button { class: "sub-task-more shrink-0 h-6 px-2 rounded-[6px] border border-line2 bg-panel text-fg-dim text-[11.5px] cursor-pointer hover:border-blue hover:text-fg",
                        title: if open() { "Show the first three lines" } else { "Show the whole task" },
                        onclick: move |_| open.toggle(),
                        if open() { "Show less" } else { "Show all" }
                    }
                }
            }
        }
    }
}
