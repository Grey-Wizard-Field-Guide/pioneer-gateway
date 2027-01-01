//! The page root: the top bar with the workspace tabs, the session rail (scoped to the open tab's
//! project), the open tab's panes (each a whole chat), the status line of the focused pane; and over
//! it the new-session picker, the project editor, a folder's settings, the review of a session's
//! changes, and the shortcut sheet (`?`).

use std::collections::HashMap;

use agent_client_protocol_schema::v1::SessionId;
use dioxus::prelude::*;
use wire::{Folders, Registry, Review, Sessions, SplitDir, Workspace};

use super::{
    ArchivedBar, ConfirmStop, Drag, NewSessionPicker, PaneCtx, TabPanes, ProjectEditor, Resize, ReviewView,
    SessionRail, TabRow,
    workspace_view::{active, active_mut, pane_tab, pane_tab_mut, project_of},
};
use crate::workspace as wsp;
use crate::model::{ChatIntent, Dictation, LinkState, SessionLog};

/// Monotonic counter incremented on each full `HostToPage::Workspace` snapshot (connect or
/// `project-first-workspaces` mode toggle) so `ChatPage` refreshes its live tab list cleanly.
#[derive(Clone, Copy)]
pub struct WorkspaceEpoch(pub ReadSignal<u64>);

/// The list's usual, smallest and largest widths.
const RAIL_W: f64 = 276.0;
const RAIL_MIN: f64 = 200.0;
const RAIL_MAX: f64 = 520.0;
const RAIL_W_KEY: &str = "agent-chat.rail-width";
const RAIL_FOLDED_KEY: &str = "agent-chat.rail-folded";
const PIONEER_MARK: Asset = asset!("/assets/pioneer-engine-mark-only.svg");

/// The list's width this window kept (its session storage, as the window's other choices).
fn rail_width_kept() -> Option<f64> {
    web_sys::window()?.session_storage().ok()??.get_item(RAIL_W_KEY).ok()??.parse::<f64>().ok().map(|w| w.clamp(RAIL_MIN, RAIL_MAX))
}

fn keep_rail_width(w: f64) {
    if let Some(s) = web_sys::window().and_then(|w| w.session_storage().ok().flatten()) {
        let _ = s.set_item(RAIL_W_KEY, &format!("{}", w.round()));
    }
}

/// A divider's drag or the list edge's ends: on release, a cancel, the pointer let go, or a move with
/// no button held. The list's width is kept for the window.
fn end_drag(mut rail_drag: Signal<Option<(f64, f64)>>, mut resizing: Signal<Option<Resize>>, rail_w: Signal<f64>) {
    if resizing.peek().is_some() {
        resizing.set(None);
    }
    if rail_drag.peek().is_some() {
        rail_drag.set(None);
        keep_rail_width(*rail_w.peek());
    }
}

/// The one seam of `tabs-open-goes-to-its-tab` (rule 8): the pane a chat opened from the list, Open… or Alt ↑ ↓ goes
/// to instead of the focused one, over pane tabs, when another tab already shows it ([`wsp::tab_showing`]). Off:
/// `None` always, and the chat goes in the focused pane as before.
fn its_tab(tab: &wire::WorkspaceTab, sid: &str, area: (f64, f64)) -> Option<String> {
    wsp::tab_showing(true, tab, sid, wsp::squeezed(&tab.layout, area))
}

#[component]
pub fn ChatPage(
    /// The agents the host can start, and recent folders (`host/registry`).
    registry: ReadSignal<Registry>,
    /// The one session list across all agents (`host/sessions`).
    sessions: ReadSignal<Sessions>,
    /// Every folder's kept "always" answers and start modes (`host/folders`).
    folders: ReadSignal<Folders>,
    /// The app-wide settings and the host's facts (`host/settings`).
    settings: ReadSignal<wire::SettingsState>,
    /// The session shown in the thread, if any.
    open: ReadSignal<Option<SessionLog>>,
    /// A sub-agent of the open session, shown full width instead of the thread.
    subagent: ReadSignal<Option<SessionLog>>,
    /// The open review of a session's changes.
    review: ReadSignal<Option<Review>>,
    /// The connection to the host.
    link: ReadSignal<LinkState>,
    /// A line for the empty state while no session is open: a session starting, or why it failed.
    notice: ReadSignal<Option<String>>,
    /// Dictation into the composer.
    dictation: ReadSignal<Dictation>,
    /// The new-session folder browser's listing.
    dirs: ReadSignal<Option<wire::DirListing>>,
    /// Recent across the machine, as far as it has been paged in.
    recent: ReadSignal<Option<wire::RecentPage>>,
    /// The machine's conversations in the folders the Folders list shows.
    folder_rows: ReadSignal<Option<wire::RecentPage>>,
    /// Open…'s conversations on this machine, for its last query.
    found: ReadSignal<Option<wire::RecentPage>>,
    /// The saved projects, tabs and layouts (from the host, once, on connect).
    workspace: ReadSignal<Option<Workspace>>,
    /// Every chat's log the page holds, for the panes.
    log_index: ReadSignal<HashMap<SessionId, SessionLog>>,
    /// Bumped each time the mount asks to show a chat (`open`), even the same one again.
    open_tick: ReadSignal<u64>,
    /// The chat the one being opened was forked from: it opens in a new pane beside the
    /// pane showing that chat (else beside the focused pane), which keeps what it shows. Taken once.
    open_beside: Signal<Option<SessionId>>,
    /// Everything the person does.
    on_intent: EventHandler<ChatIntent>,
) -> Element {
    // The workspaces, owned here; saved to the host after every change once the saved ones arrived.
    let mut ws = use_signal(|| wsp::normalised(Workspace::default()));
    let mut loaded = use_signal(|| false);
    let mut applied_epoch = use_signal(|| 0u64);
    let ws_epoch = try_use_context::<WorkspaceEpoch>().map(|e| e.0);
    // The host's projects as last received: a later change (from any page) replaces this page's
    // projects, keeping one this page made that the host has not confirmed yet. Tabs and layouts
    // are this window's own and are taken from the host on connect or workspace mode switches.
    let mut host_projects = use_signal(Vec::<wire::Project>::new);
    use_effect(move || {
        let ep = ws_epoch.map(|e| e()).unwrap_or(0);
        let pfw = registry.read().dev_flags.on(wire::devflags::PROJECT_FIRST_WORKSPACES);
        if let Some(w) = workspace() {
            if !*loaded.peek() || (ep != 0 && ep != *applied_epoch.peek()) {
                applied_epoch.set(ep);
                host_projects.set(w.projects.clone());
                ws.set(wsp::normalised_for(w, pfw));
                loaded.set(true);
            } else if *host_projects.peek() != w.projects {
                let mut cur = ws.peek().clone();
                cur.projects = wsp::merge_projects(&host_projects.peek(), &w.projects, &cur.projects);
                host_projects.set(w.projects.clone());
                if cur.projects != ws.peek().projects {
                    ws.set(wsp::normalised_for(cur, pfw));
                }
            }
        }
    });
    // A divider's drag, and a floating pane moved by its header or resized by an edge.
    let resizing = use_signal(|| None::<Resize>);
    let mut float_drag = use_signal(|| None::<super::workspace_view::FloatDrag>);
    use_effect(move || {
        let w = ws.read().clone();
        // With `pane-drag-standard` on, saved once when an edge's or a float's drag ends, not on every move (the
        // drags are read only then, so off the effect runs exactly as before).
        let on = crate::panedrag::standard_untracked();
        if on && crate::panedrag::hold_save(on, resizing.read().is_some() || float_drag.read().is_some()) {
            return;
        }
        if *loaded.peek() {
            // Safe-Share reads this page's projects (a mark made here counts before the Gateway confirms).
            crate::safeshare::set_projects(&w.projects);
            on_intent.call(ChatIntent::SaveWorkspace(w));
        }
    });
    let dictation_owner = use_signal(|| None::<String>);
    let dragging = use_signal(|| None::<Drag>);
    let drop_zone = use_signal(|| None::<(String, super::Zone)>);
    // The list's width and whether it is folded away, kept for this window; and a drag
    // of its edge in progress (where it began, and the width then).
    let mut rail_w = use_signal(|| rail_width_kept().unwrap_or(RAIL_W));
    let mut rail_folded = use_signal(|| super::session_rail::window_flag(RAIL_FOLDED_KEY));
    let mut rail_drag = use_signal(|| None::<(f64, f64)>);
    let mut area = use_signal(|| (0.0f64, 0.0f64));
    let mut project_edit = use_signal(|| None::<Option<String>>);
    // A project waiting on "Delete project?".
    let mut deleting = use_signal(|| None::<String>);
    // Open…: open in a mode, or closed.
    let mut open_mode = use_signal(|| None::<crate::model::OpenMode>);
    // Every agent's look, media and records, from its entry.
    use_context_provider(|| crate::agents::declare(crate::agents::AgentsCtx(registry)));
    use_context_provider(|| super::open_box::OpenCtx { registry, dirs, folders, found, mode: open_mode });
    use_context_provider(|| crate::prefs::PrefsCtx { state: settings, folders });
    if let Some(fui) = try_use_context::<super::text_input::FieldDictationUiSignal>() {
        use_context_provider(|| crate::field_dictation::FieldDictationCtx {
            state: fui.0,
            dictation,
            on_intent,
        });
    }
    use_context_provider(|| super::approval_tray::ScrolledUpPanesCtx(Signal::new(std::collections::HashSet::new())));
    use_context_provider(|| super::approval_tray::WaitingPopoverOpenCtx(Signal::new(false)));
    super::approval_tray::use_provide_approval_clock();
    let mut roll_ui = crate::features::roll::use_provide_roll_ui();
    let roll_on = registry.read().dev_flags.on(wire::devflags::ROLL_AGENT_PREVIEW);
    if !roll_on {
        if roll_ui.roll_target.peek().is_some() { roll_ui.roll_target.set(None); }
        if roll_ui.convert_target.peek().is_some() { roll_ui.convert_target.set(None); }
        if roll_ui.roster_modal.peek().is_some() { roll_ui.roster_modal.set(None); }
        if roll_ui.roster_selected_id.peek().is_some() { roll_ui.roster_selected_id.set(None); }
        if !roll_ui.roster_sessions.peek().is_empty() { roll_ui.roster_sessions.write().clear(); }
        if !roll_ui.roster_providers.peek().is_empty() { roll_ui.roster_providers.write().clear(); }
        if !roll_ui.roster_legacy.peek().is_empty() { roll_ui.roster_legacy.write().clear(); }
    }
    // Every repository's copies the page knows of: the list asks; the menus ask again.
    let copies = use_context_provider(|| super::branch_menu::CopiesCtx { answers: Signal::new(Default::default()), bump: Signal::new(0) });
    // The page's own handler, for intents that are other intents (an action from Open… or a key).
    let mut self_cb = use_hook(|| CopyValue::new(None::<Callback<ChatIntent>>));
    // Pane lock: what would replace a locked pane does nothing but shake its lock (the pane
    // whose lock shakes, and a count that starts the shake again).
    let lock_shake = use_signal(super::workspace_view::LockShake::default);
    // Single-shot `(tab_id, pane_id)` that explicitly started an async chat open (`NewSession`, or
    // `StartChat`/`ImportChat`/`OpenReadOnly` from a locked pane's own chooser): lets the async
    // `open_tick` response land directly in that pane once (even if focus moved while the agent
    // started), without ever leaking to sidebar clicks.
    let mut starting_for = use_signal(|| None::<(String, String)>);
    // Session id currently being opened synchronously via `ChatIntent::Open`, so its `open_tick`
    // does not consume an in-flight async `starting_for`.
    let mut opening_sid = use_signal(|| None::<String>);
    use_effect(move || {
        if notice().as_deref().is_some_and(|n| n.starts_with("Could not ")) && starting_for.peek().is_some() {
            starting_for.set(None);
        }
    });
    // A chat the mount opens (a click in the list, Start, a new session) goes into the focused
    // pane; another pane showing it keeps it (one live session, many panes).
    let mut last_open_tick = use_hook(|| CopyValue::new(0u64));
    use_effect(move || {
        let tick = open_tick();
        if tick == *last_open_tick.peek() {
            return;
        }
        last_open_tick.set(tick);
        let beside = open_beside.peek().clone();
        if beside.is_some() {
            open_beside.set(None);
        }
        if let Some(log) = *open.peek() {
            let sid = log.entry.peek().session_id.0.to_string();
            let is_sync_open = opening_sid.peek().as_deref() == Some(sid.as_str());
            if is_sync_open {
                opening_sid.set(None);
            }
            let started_target = if !is_sync_open && beside.is_none() {
                let t = starting_for.peek().clone();
                if t.is_some() {
                    starting_for.set(None);
                }
                t
            } else {
                None
            };
            let mut w = ws.write();
            // A fork: a new pane to the right of the original's, focused; the original's pane is not touched.
            if let Some(orig) = beside {
                let Some(tab) = active_mut(&mut w) else { return };
                let p = wsp::fork_beside(&tab, &tab.focused, orig.0.as_ref());
                if let Some(n) = wsp::split(tab, &p, SplitDir::Row, Some(sid), false) {
                    tab.focused = n;
                }
                return;
            }
            // An explicit async start lands directly in the pane that started it (even if locked,
            // floating, or unfocused while the agent booted).
            if let Some((start_tab, start_pane)) = started_target {
                let is_active_tab = w.active == start_tab;
                if let Some(tab) = w.tabs.iter_mut().find(|t| t.id == start_tab) {
                    if wsp::find(tab, &start_pane).is_some() {
                        wsp::set_widget(tab, &start_pane, None);
                        wsp::set_session(tab, &start_pane, Some(sid));
                        if is_active_tab {
                            tab.focused = start_pane;
                        }
                        return;
                    }
                }
            }
            let Some(tab) = active_mut(&mut w) else { return };
            // `tabs-open-goes-to-its-tab` on, over pane tabs: the tab already showing it is the one shown.
            if let Some(p) = its_tab(&tab, &sid, *area.peek()) {
                tab.focused = p;
                return;
            }
            // Shown in the focused pane, even when another pane shows it too.
            let f = tab.focused.clone();
            if wsp::find(&tab, &f).flatten().as_deref() != Some(sid.as_str()) {
                if wsp::locked(&tab, &f) {
                    drop(w);
                    super::workspace_view::shake_lock(lock_shake, f);
                    return;
                }
                wsp::set_session(tab, &f, Some(sid));
            }
        }
    });
    let mut picking = use_signal(|| false);
    let mut pane_hint = use_signal(HashMap::<String, super::workspace_view::PaneHint>::new);
    let mut pick_folder = use_signal(|| None::<String>);
    // A pane being moved by clicks.
    let mut moving = use_signal(|| None::<String>);
    // A file asked for in a Code widget: (pane, path, line, a counter).
    let code_jump: super::widgets::CodeJump = use_context_provider(|| Signal::new(None));
    // The host's answers (the Browser pane asks whether a site may be shown).
    let git_call = use_context::<super::widgets::GitCall>();
    let mut sheet = use_signal(|| false);
    let mut settings_modal = use_signal(|| None::<wire::PaneWidget>);
    // Escape's first press on a working chat: a hint above its box, "Esc again to stop all".
    let mut esc_armed = use_context_provider(|| crate::esc::EscArmed(Signal::new(None))).0;
    // Every Escape the window sees, counted before anything takes it (a popup closing itself keeps
    // the key from the page, but not from this count): the pair rule's "the press just before".
    let esc_presses = use_hook(|| {
        use wasm_bindgen::{JsCast, closure::Closure};
        let n = std::rc::Rc::new(std::cell::Cell::new(0u64));
        if let Some(w) = web_sys::window() {
            let c = n.clone();
            let cb = Closure::<dyn Fn(web_sys::KeyboardEvent)>::new(move |ev: web_sys::KeyboardEvent| {
                if ev.is_trusted() && ev.key() == "Escape" && !ev.repeat() {
                    c.set(c.get() + 1);
                }
            });
            let _ = w.add_event_listener_with_callback_and_bool("keydown", cb.as_ref().unchecked_ref(), true);
            cb.forget();
        }
        n
    });
    // The picture each chat pane shows over itself: a click on a picture in a chat.
    let mut pictures = use_context_provider(|| super::picture_overlay::PictureCtx(Signal::new(HashMap::new()))).0;
    use_context_provider(|| super::image_copy::ImageMenuCtx(Signal::new(None)));
    // File heat's kind: one pick for Code, Git and the review, kept in this browser.
    use_context_provider(|| crate::heat::HeatPick(Signal::new(crate::heat::kept_mode())));
    // A working chat asks before it is shut down or archived; archiving shows "Archived · Undo".
    let mut confirm = use_signal(|| None::<(wire::SessionEntry, bool)>);
    let mut toast = use_signal(|| None::<(agent_client_protocol_schema::v1::SessionId, String, u32)>);
    let mut toasts = use_hook(|| CopyValue::new(0u32));
    // "Removed … from <project> · Undo": (chat, its name, project id, project name, n).
    let mut removed = use_signal(|| None::<(agent_client_protocol_schema::v1::SessionId, String, String, String, u32)>);
    let renaming = use_signal(|| None::<(agent_client_protocol_schema::v1::SessionId, bool)>);
    let mut icon_picking = use_signal(|| None::<(agent_client_protocol_schema::v1::SessionId, String)>);
    // `/new` and Ctrl N open the picker here; shutdown and archive may ask first; panes are placed
    // here; the rest goes up.
    // "Get recent": the list's Recent, narrowed to one folder.
    let mut recent_folder = use_signal(|| None::<String>);
    // The locked pane whose own chooser started a pick (flag `lock-explicit-change`): its Show another…'s or its empty
    // chooser's Open… box, its empty chooser's Start new. What is picked is that pane's explicit choice
    // (`panelock::explicit_choice`). Spent by the first intent that would replace a pane, and gone when the Open… box
    // closes (after its pick is handled: the box closes, then sends it, and effects run after).
    let mut choosing_for = use_signal(|| None::<String>);
    use_effect(move || {
        let open_anything = matches!(*open_mode.read(), Some(crate::model::OpenMode::Anything));
        let is_picking = *picking.read();
        if !open_anything && !is_picking && choosing_for.peek().is_some() {
            choosing_for.set(None);
        }
    });
    let on_intent = use_callback(move |i: ChatIntent| {
        let pfw = registry.peek().dev_flags.on(wire::devflags::PROJECT_FIRST_WORKSPACES);
        // Cross-project `Ctrl+K` jump under `project-first-workspaces`: switches to the owning
        // project tab without mutating the current tab (even if its focused pane is locked) and
        // preserves existing splits on both tabs.
        if pfw {
            if let ChatIntent::OpenIn { ref session_id, dir } = i {
                let sid = session_id.0.to_string();
                let cur_tid = active(&ws.peek()).map(|t| t.id.clone());
                let jumped = {
                    let mut w = ws.write();
                    wsp::open_chat_in_owning_project(
                        &mut w,
                        &sid,
                        cur_tid.as_deref(),
                        dir,
                        crate::safeshare::project_absent_now,
                    )
                };
                if jumped {
                    on_intent.call(ChatIntent::EnsureLog { session_id: session_id.clone() });
                    return;
                }
            }
            // When zero visible project tabs exist (zero projects or all-private Privacy mode),
            // disable new-chat and folder-add entry points so nothing is created in a hidden project.
            if active(&ws.peek()).is_none()
                && matches!(
                    i,
                    ChatIntent::OpenPicker
                        | ChatIntent::NewChatIn { .. }
                        | ChatIntent::NewSession { .. }
                        | ChatIntent::Act(crate::model::PageAction::NewChat | crate::model::PageAction::AddFolder)
                        | ChatIntent::AddFolder { project: None }
                )
            {
                return;
            }
        }
        let explicit = true;
        if let Some(tab) = active(&ws.peek()) {
            if let Some(p) = crate::panelock::blocked_by(tab, &i, explicit, choosing_for.peek().as_deref()) {
                super::workspace_view::shake_lock(lock_shake, p);
                return;
            }
        }
        if matches!(i, ChatIntent::NewSession { .. }) {
            let w = ws.peek();
            if let Some(tab) = active(&w) {
                let f = tab.focused.clone();
                starting_for.set(Some((tab.id.clone(), f)));
            }
            if choosing_for.peek().is_some() {
                choosing_for.set(None);
            }
        } else if matches!(
            i,
            ChatIntent::StartChat { .. } | ChatIntent::ImportChat { .. } | ChatIntent::OpenReadOnly { .. }
        ) {
            let w = ws.peek();
            if let Some(tab) = active(&w) {
                let f = tab.focused.clone();
                if explicit && wsp::locked(tab, &f) && choosing_for.peek().as_deref() == Some(f.as_str()) {
                    starting_for.set(Some((tab.id.clone(), f)));
                }
            }
        } else if let ChatIntent::Open { session_id } = &i {
            opening_sid.set(Some(session_id.0.to_string()));
        }
        if choosing_for.peek().is_some()
            && active(&ws.peek()).is_some_and(|t| crate::panelock::target(t, &i).is_some())
            && !matches!(
                i,
                ChatIntent::OpenPicker
                    | ChatIntent::NewChatIn { .. }
                    | ChatIntent::Act(crate::model::PageAction::NewChat)
                    | ChatIntent::FolderPicked { purpose: crate::model::FolderPurpose::NewChat, .. }
                    | ChatIntent::NewSession { project: None, .. }
            )
        {
            choosing_for.set(None);
        }
        if matches!(i, ChatIntent::NewSession { .. }) {
            let focused = active(&ws.peek()).map(|t| t.focused.clone());
            if let Some(f) = focused {
                pane_hint.write().remove(&f);
                let mut w = ws.write();
                if let Some(tab) = active_mut(&mut w) {
                    wsp::set_widget(tab, &f, None);
                    wsp::set_session(tab, &f, None);
                }
            }
        }
        match i {
        ChatIntent::OpenPicker => picking.set(true),
        // Icon picker: above the box of the pane the menu was in; from the list, the pane showing the chat.
        ChatIntent::PickIcon { session_id, pane } => {
            let sid = session_id.0.to_string();
            let pane = pane.or_else(|| {
                let w = ws.peek();
                let tab = active(&w)?;
                (wsp::find(tab, &tab.focused).flatten().as_deref() == Some(sid.as_str())).then(|| tab.focused.clone()).or_else(|| wsp::pane_of(tab, &sid))
            });
            let pane = match pane {
                Some(p) => p,
                None => {
                    let Some(f) = active(&ws.peek()).map(|t| t.focused.clone()) else { return };
                    if active(&ws.peek()).is_some_and(|t| wsp::locked(t, &f)) {
                        super::workspace_view::shake_lock(lock_shake, f);
                        return;
                    }
                    {
                        let mut w = ws.write();
                        if let Some(tab) = active_mut(&mut w) {
                            wsp::set_session(tab, &f, Some(sid));
                        }
                    }
                    on_intent.call(ChatIntent::EnsureLog { session_id: session_id.clone() });
                    f
                }
            };
            icon_picking.set(Some((session_id, pane)));
        }
        ChatIntent::LockPane { pane, on } => {
            let mut w = ws.write();
            if let Some(tab) = pane_tab_mut(&mut w, &pane) {
                wsp::set_locked(tab, &pane, on);
            }
        }
        ChatIntent::OpenIn { session_id, dir } => {
            let sid = session_id.0.to_string();
            {
                let mut w = ws.write();
                let Some(tab) = active_mut(&mut w) else { return };
                match dir {
                    None => match its_tab(tab, &sid, *area.peek()) {
                        Some(p) => tab.focused = p,
                        None => {
                            let f = tab.focused.clone();
                            wsp::set_session(tab, &f, Some(sid));
                        }
                    },
                    Some(d) => {
                        let f = tab.focused.clone();
                        if let Some(n) = wsp::split(tab, &f, d, Some(sid), false) {
                            tab.focused = n;
                        }
                    }
                }
            }
            on_intent.call(ChatIntent::EnsureLog { session_id });
        }
        ChatIntent::OpenRolled { old_session_id, new_session_id } => {
            let old_sid = old_session_id.as_ref().map(|s| s.0.to_string());
            let new_sid = new_session_id.0.to_string();
            {
                let mut w = ws.write();
                // Also swap any non-active tab panes showing the rolled-from session in place
                // (preserving pane locks) so no tab stays stuck on `<name>-retired`.
                if let Some(ref old) = old_sid {
                    let active_id = w.active.clone();
                    for tab in &mut w.tabs {
                        if tab.id == active_id {
                            continue;
                        }
                        let matching: Vec<String> = wsp::panes(tab)
                            .into_iter()
                            .filter_map(|(pid, s)| (s.as_deref() == Some(old.as_str())).then_some(pid))
                            .collect();
                        for pid in matching {
                            wsp::set_session(tab, &pid, Some(new_sid.clone()));
                        }
                    }
                }
                if let Some(tab) = active_mut(&mut w) {
                    wsp::open_rolled_session(tab, old_sid.as_deref(), &new_sid);
                }
            }
            on_intent.call(ChatIntent::EnsureLog { session_id: new_session_id });
        }
        ChatIntent::PaneWidget { pane, kind, folder, open } => {
            if pane == MODAL_SETTINGS_PANE {
                if let Some(k) = kind {
                    let cur = settings_modal.peek().clone();
                    let next_folder = folder
                        .or_else(|| cur.as_ref().map(|c| c.folder.clone()))
                        .unwrap_or_default();
                    let next_open = open
                        .or_else(|| cur.map(|c| c.open))
                        .unwrap_or_default();
                    settings_modal.set(Some(wire::PaneWidget {
                        kind: k,
                        folder: next_folder,
                        open: next_open,
                        at: None,
                    }));
                } else {
                    settings_modal.set(None);
                }
            } else {
                pane_widget(ws, pane, kind, folder, open);
            }
        }
        ChatIntent::ChangePane { pane, to } => {
            let folder = pane_folder(&ws.peek(), &sessions.peek(), &pane_hint.peek(), &pane);
            let is_chat = pane_tab(&ws.peek(), &pane).and_then(|t| wsp::widget_of(t, &pane)).is_some_and(|w| w.is_none());
            let has_chat = pane_tab(&ws.peek(), &pane).and_then(|t| wsp::find(t, &pane)).flatten().is_some();
            match to.as_str() {
                "chat" if is_chat && has_chat => {}
                "chat" => {
                    pane_hint.write().insert(pane.clone(), super::workspace_view::PaneHint { folder, chat: true });
                    let mut w = ws.write();
                    if let Some(tab) = pane_tab_mut(&mut w, &pane) {
                        wsp::set_widget(tab, &pane, None);
                        tab.focused = pane;
                    }
                }
                _ => {
                    pane_hint.write().insert(pane.clone(), super::workspace_view::PaneHint { folder: folder.clone(), chat: false });
                    pane_widget(ws, pane, Some(wire::WidgetKind::new(&to)), Some(folder), None);
                }
            }
        }
        ChatIntent::OpenBox(m) => open_mode.set(m),
        ChatIntent::GetRecent { folder } => recent_folder.set(Some(folder)),
        ChatIntent::BringIn { source, id, folder } => {
            let project = active(&ws.peek()).and_then(|t| t.project.clone());
            match project {
                Some(pid) => {
                    let roots = crate::copies::root_map(&copies.answers.peek());
                    let mut places = vec![folder.clone()];
                    if let Some(r) = crate::copies::root_of(&roots, &folder) {
                        places.push(r.clone());
                    }
                    let mut w = ws.write();
                    if let Some(p) = w.projects.iter_mut().find(|p| p.id == pid) {
                        p.add_chat(&id, &places);
                    }
                }
                None => {
                    let listed = folders.peek().folders.iter().any(|f| f.path == folder && f.listed == Some(true));
                    let has_chats = sessions.peek().sessions.iter().any(|e| e.folder.path == folder && e.archived_at.is_none());
                    if !listed && !has_chats {
                        on_intent.call(ChatIntent::ListFolder { path: folder.clone(), listed: true });
                    }
                }
            }
            if source != "chat" {
                on_intent.call(ChatIntent::BringIn { source, id, folder });
            }
        }
        ChatIntent::ClearView { pane } => {
            pane_hint.write().remove(&pane);
            let mut w = ws.write();
            if let Some(tab) = pane_tab_mut(&mut w, &pane) {
                wsp::set_widget(tab, &pane, None);
                wsp::set_session(tab, &pane, None);
                tab.focused = pane;
            }
        }
        ChatIntent::ShowAnother { pane } => {
            let is_view = active(&ws.peek()).and_then(|t| wsp::widget_of(t, &pane)).flatten().is_some();
            if let Some(tab) = active_mut(&mut ws.write()) {
                tab.focused = pane.clone();
            }
            if is_view {
                let cur = active(&ws.peek()).and_then(|t| wsp::widget_of(t, &pane)).flatten();
                if let Some(c) = cur {
                    pane_hint.write().insert(pane.clone(), super::workspace_view::PaneHint { folder: c.folder.clone(), chat: false });
                    pane_widget(ws, pane, Some(c.kind), Some(String::new()), Some(vec![]));
                }
            } else {
                let explicit = active(&ws.peek()).is_some_and(|t| wsp::locked(t, &pane));
                choosing_for.set(explicit.then(|| pane.clone()));
                open_mode.set(Some(crate::model::OpenMode::Anything));
            }
        }
        ChatIntent::MovePane { pane } => moving.set(Some(pane)),
        ChatIntent::Act(a) => act(a, ws, registry, sessions, settings, picking, sheet, settings_modal, renaming, rail_folded, &mut self_cb),
        ChatIntent::FolderPicked { purpose, path } => {
            use crate::model::{AddTarget, FolderPurpose};
            match purpose {
                FolderPurpose::NewChat => {
                    pick_folder.set(Some(path));
                    picking.set(true);
                }
                FolderPurpose::Add(AddTarget::List) => on_intent.call(ChatIntent::ListFolder { path, listed: true }),
                FolderPurpose::Add(AddTarget::Project(pid)) => {
                    let mut w = ws.write();
                    if let Some(p) = w.projects.iter_mut().find(|p| p.id == pid) {
                        p.add_folder(&path);
                    }
                    drop(w);
                    on_intent.call(ChatIntent::ListFolder { path, listed: true });
                }
                FolderPurpose::Add(AddTarget::Widget(pane)) => {
                    let kind = active(&ws.peek()).and_then(|t| wsp::widget_of(t, &pane)).flatten().map(|x| x.kind);
                    pane_widget(ws, pane, kind, Some(path), Some(vec![]));
                }
                FolderPurpose::View { pane, kind } => pane_widget(ws, pane, Some(kind), Some(path), Some(vec![])),
                FolderPurpose::DiskGrant { access, scope } => {
                    if let Some(pctx) = try_consume_context::<crate::perms::PermsCtx>() {
                        pctx.send.call(wire::perms::PermissionsOp::AddDiskGrant { path, access, scope });
                    }
                }
            }
        }
        ChatIntent::OpenGitView { pane, folder, mode, right } => open_git_view(ws, pane, folder, mode, right),
        ChatIntent::OpenCopy { pane, path, right } => {
            let chat = sessions.peek().sessions.iter().filter(|e| e.folder.path == path && e.archived_at.is_none()).max_by(|a, b| a.updated_at.cmp(&b.updated_at)).map(|e| e.session_id.clone());
            match chat {
                Some(sid) => {
                    {
                        let mut w = ws.write();
                        if let Some(tab) = active_mut(&mut w) {
                            if right {
                                if let Some(n) = wsp::split(tab, &pane, SplitDir::Row, Some(sid.0.to_string()), false) {
                                    tab.focused = n;
                                }
                            } else {
                                wsp::set_session(tab, &pane, Some(sid.0.to_string()));
                                tab.focused = pane;
                            }
                        }
                    }
                    on_intent.call(ChatIntent::EnsureLog { session_id: sid });
                }
                None => open_git_view(ws, pane, path, None, right),
            }
        }
        ChatIntent::OpenServices { unit, from } => {
            if let Some(mut s) = try_consume_context::<super::services::ServicesCtx>() {
                s.focus.set(unit);
            }
            let mut w = ws.write();
            let Some(tab) = active_mut(&mut w) else { return };
            let have = wsp::panes(tab).into_iter().map(|(p, _)| p).find(|p| wsp::widget_of(tab, p).flatten().is_some_and(|x| x.kind.id() == "services"));
            match have {
                Some(p) => tab.focused = p,
                None => {
                    let from = from.unwrap_or_else(|| tab.focused.clone());
                    if let Some(n) = wsp::split(tab, &from, SplitDir::Row, None, false) {
                        wsp::set_widget(tab, &n, Some(wire::PaneWidget { kind: wire::WidgetKind::new("services"), folder: String::new(), open: vec![], at: None }));
                        tab.focused = n;
                    }
                }
            }
        }
        ChatIntent::OpenBeside { pane, kind, folder } => {
            let mut w = ws.write();
            let Some(tab) = active_mut(&mut w) else { return };
            if let Some(n) = wsp::split(tab, &pane, SplitDir::Row, None, false) {
                wsp::set_widget(tab, &n, Some(wire::PaneWidget { kind, folder, open: vec![], at: None }));
                tab.focused = n;
            }
        }
        ChatIntent::ViewFolder { kind, folder, right } => {
            let Some(pane) = active(&ws.peek()).map(|t| t.focused.clone()) else { return };
            if right {
                let mut w = ws.write();
                let Some(tab) = active_mut(&mut w) else { return };
                if let Some(n) = wsp::split(tab, &pane, SplitDir::Row, None, false) {
                    wsp::set_widget(tab, &n, Some(wire::PaneWidget { kind, folder, open: vec![], at: None }));
                    tab.focused = n;
                }
            } else {
                pane_widget(ws, pane, Some(kind), Some(folder), Some(vec![]));
            }
        }
        ChatIntent::NewSession { folder, agent, project: None } => {
            let project = active(&ws.peek()).and_then(|t| t.project.clone());
            on_intent.call(ChatIntent::NewSession { folder, agent, project });
        }
        ChatIntent::NewChatIn { folder } => {
            pick_folder.set(Some(folder));
            picking.set(true);
        }
        ChatIntent::FolderSettings { path } => open_settings(ws, settings_modal, Some(crate::model::Section::Folders), Some(path)),
        ChatIntent::OpenSettings { section, folder } => open_settings(ws, settings_modal, section, folder),
        ChatIntent::EditProject(id) => project_edit.set(Some(Some(id))),
        ChatIntent::DeleteProject { id, confirmed: false, .. } => {
            project_edit.set(None);
            deleting.set(Some(id));
        }
        ChatIntent::DeleteProject { id, confirmed: true, stop_services } => {
            deleting.set(None);
            let pfw = registry.peek().dev_flags.on(wire::devflags::PROJECT_FIRST_WORKSPACES);
            let mut w = ws.peek().clone();
            w.projects.retain(|p| p.id != id);
            ws.set(wsp::normalised_for(w, pfw));
            on_intent.call(ChatIntent::DeleteProject { id, confirmed: true, stop_services });
        }
        ChatIntent::ShowSubagent { parent, child, right } => {
            let cid = child.0.to_string();
            {
                let mut w = ws.write();
                let Some(tab) = active_mut(&mut w) else { return };
                let f = tab.focused.clone();
                if right {
                    if let Some(n) = wsp::split(tab, &f, SplitDir::Row, Some(cid), false) {
                        tab.focused = n;
                    }
                } else {
                    wsp::set_widget(tab, &f, None);
                    wsp::set_session(tab, &f, Some(cid));
                }
            }
            let _ = parent;
            on_intent.call(ChatIntent::EnsureLog { session_id: child });
        }
        ChatIntent::OpenBranch { record } => {
            let bid = wire::branch_view_id(&record);
            {
                let mut w = ws.write();
                let Some(tab) = active_mut(&mut w) else { return };
                let f = tab.focused.clone();
                if let Some(n) = wsp::split(tab, &f, SplitDir::Row, Some(bid.clone()), false) {
                    tab.focused = n;
                }
            }
            on_intent.call(ChatIntent::EnsureLog { session_id: SessionId::new(bid) });
        }
        ChatIntent::RevealFolder { path } => reveal_folder(&path),
        ChatIntent::ChooseFolder { pane } => {
            let cur = active(&ws.peek()).and_then(|t| wsp::widget_of(t, &pane)).flatten();
            if let Some(c) = cur {
                pane_hint.write().insert(pane.clone(), super::workspace_view::PaneHint { folder: c.folder.clone(), chat: false });
                pane_widget(ws, pane, Some(c.kind), Some(String::new()), Some(vec![]));
            }
        }
        ChatIntent::AddFolder { project } => {
            use super::workspace_view::AddTarget;
            let target = match project {
                Some(Some(pid)) => AddTarget::Project(pid),
                Some(None) => AddTarget::List,
                None => match active(&ws.peek()).and_then(|t| t.project.clone()) {
                    Some(pid) => AddTarget::Project(pid),
                    None => AddTarget::List,
                },
            };
            open_mode.set(Some(crate::model::OpenMode::Folder(crate::model::FolderPurpose::Add(target))));
        }
        ChatIntent::RemoveFolder { path } => {
            let project = active(&ws.peek()).and_then(|t| t.project.clone());
            match project {
                Some(pid) => {
                    let mut w = ws.write();
                    if let Some(p) = w.projects.iter_mut().find(|p| p.id == pid) {
                        p.remove_folder(&path, &|_| vec![]);
                    }
                }
                None => on_intent.call(ChatIntent::ListFolder { path, listed: false }),
            }
        }
        ChatIntent::OpenInCode { folder, path, line, from_pane } => {
            let chat = from_pane.as_ref().and_then(|p| active(&ws.peek()).and_then(|t| wsp::find(t, p)).flatten().map(|s| (p.clone(), s)));
            match (path.strip_prefix(wire::shows::CHAT_PICTURE), chat) {
                (Some(f), Some((pane, session))) => {
                    let pic = super::picture_overlay::Pic { session, url: format!("{}/{f}", wire::IMAGES_PATH), name: "picture".into(), code: Some((folder, path.clone())), video: false };
                    pictures.write().insert(pane, pic);
                }
                _ => open_in_code(ws, code_jump, folder, path, line, from_pane),
            }
        }
        ChatIntent::PictureInCode { folder, path, from_pane } => open_in_code(ws, code_jump, folder, path, None, from_pane),
        ChatIntent::OpenInBrowser { url, folder, from } => {
            let own_tab = settings.peek().settings.chat.own_tab.clone();
            super::browser::open(ws, git_call.clone(), own_tab, url, folder, from);
        }
        ChatIntent::BrowserStep { pane, to } => super::browser::step(ws, &pane, to),
        ChatIntent::OwnTab { domain, add } => {
            let mut s = settings.peek().settings.clone();
            let d = domain.trim().to_ascii_lowercase();
            s.chat.own_tab.retain(|x| x.trim().to_ascii_lowercase() != d);
            if add && !d.is_empty() {
                s.chat.own_tab.push(d);
            }
            on_intent.call(ChatIntent::SetSettings(s));
        }
        ChatIntent::OpenFile { session_id, rel, abs: _, line: _, editor: false } if crate::links::browser_shows(&rel) => {
            let folder = sessions.peek().sessions.iter().find(|e| e.session_id.0.as_ref() == session_id).map(|e| e.folder.path.clone());
            let from = {
                let w = ws.peek();
                active(&w).and_then(|t| {
                    (wsp::find(t, &t.focused).flatten().as_deref() == Some(session_id.as_str())).then(|| t.focused.clone()).or_else(|| wsp::pane_of(t, &session_id))
                })
            };
            super::browser::open(ws, git_call.clone(), vec![], crate::links::file_url(&session_id, &rel), folder, from);
        }
        ChatIntent::OpenFile { session_id, rel, abs, line, editor: false } if (super::picture_overlay::is_picture(&rel) || super::video::is_media(&rel)) && {
            let folder = sessions.peek().sessions.iter().find(|e| e.session_id.0.as_ref() == session_id).map(|e| e.folder.path.clone()).unwrap_or_default();
            !folder.is_empty() && (abs.is_empty() || abs.starts_with(&folder))
        } => {
            let folder = sessions.peek().sessions.iter().find(|e| e.session_id.0.as_ref() == session_id).map(|e| e.folder.path.clone()).unwrap_or_default();
            let chat = {
                let w = ws.peek();
                active(&w).and_then(|t| {
                    wsp::find(t, &t.focused).flatten().map(|s| (t.focused.clone(), s))
                        .or_else(|| wsp::pane_of(t, &session_id).map(|p| (p, session_id.clone())))
                })
            };
            match chat {
                Some((pane, session)) => {
                    let pic = if super::video::is_media(&rel) {
                        super::video::video_pic(&session, &folder, &rel)
                    } else {
                        super::picture_overlay::Pic { session, url: crate::links::folder_file_url(&folder, &rel), name: rel.clone(), code: Some((folder, rel)), video: false }
                    };
                    pictures.write().insert(pane, pic);
                }
                None => open_in_code(ws, code_jump, folder, rel, line, None),
            }
        }
        ChatIntent::OpenFile { session_id, rel, abs, line, editor }
            if !editor && !(rel.ends_with(".html") || rel.ends_with(".htm") || rel.ends_with(".pdf")) =>
        {
            let folder = sessions.peek().sessions.iter().find(|e| e.session_id.0.as_ref() == session_id).map(|e| e.folder.path.clone());
            match folder {
                Some(f) if !f.is_empty() && (abs.is_empty() || abs.starts_with(&f)) => open_in_code(ws, code_jump, f, rel, line, None),
                _ => on_intent.call(ChatIntent::OpenFile { session_id, rel, abs, line, editor: true }),
            }
        }
        ChatIntent::OpenFileRight { session_id, rel, line } => {
            let folder = sessions.peek().sessions.iter().find(|e| e.session_id.0.as_ref() == session_id).map(|e| e.folder.path.clone()).unwrap_or_default();
            if !folder.is_empty() {
                let Some(pane) = active(&ws.peek()).map(|t| t.focused.clone()) else { return };
                let n = {
                    let mut w = ws.write();
                    let Some(tab) = active_mut(&mut w) else { return };
                    let n = wsp::split(tab, &pane, SplitDir::Row, None, false);
                    if let Some(n) = &n {
                        wsp::set_widget(tab, n, Some(wire::PaneWidget { kind: wire::WidgetKind::new("code"), folder, open: vec![rel.clone()], at: None }));
                        tab.focused = n.clone();
                    }
                    n
                };
                if let Some(pid) = n {
                    let k = code_jump.peek().as_ref().map(|j| j.3 + 1).unwrap_or(1);
                    let mut cj = code_jump;
                    cj.set(Some((pid, rel, line, k)));
                }
            }
        }
        ChatIntent::PaneSplit { pane, dir } => {
            let folder = pane_folder(&ws.peek(), &sessions.peek(), &pane_hint.peek(), &pane);
            let mut w = ws.write();
            let Some(tab) = pane_tab_mut(&mut w, &pane) else { return };
            if let Some(n) = wsp::split(tab, &pane, dir, None, false) {
                tab.focused = n.clone();
                if !folder.is_empty() {
                    pane_hint.write().insert(n, super::workspace_view::PaneHint { folder, chat: false });
                }
            }
        }
        ChatIntent::PaneClose { pane } => {
            let mut w = ws.write();
            let Some(tab) = pane_tab_mut(&mut w, &pane) else { return };
            let next = wsp::step(&tab, &pane, false);
            wsp::close(tab, &pane);
            if wsp::find(&tab, &tab.focused).is_none() {
                tab.focused = if wsp::find(&tab, &next).is_some() { next } else { wsp::panes(&tab)[0].0.clone() };
            }
        }
        ChatIntent::FloatPane { pane } => {
            let at = *area.peek();
            let mut w = ws.write();
            let Some(tab) = pane_tab_mut(&mut w, &pane) else { return };
            if wsp::float_of(tab, &pane).is_some() {
                wsp::put_back(tab, &pane);
            } else {
                wsp::float_out(tab, &pane, at);
            }
        }
        // Remove from this project: this project's list and counts only; the chat keeps
        // running, and a pane showing it keeps showing it.
        ChatIntent::RemoveFromProject { session_id, project } => {
            let id = session_id.0.to_string();
            let pname = {
                let mut w = ws.write();
                w.projects.iter_mut().find(|p| p.id == project).map(|p| {
                    p.remove_chat(&id);
                    p.name.clone()
                })
            };
            if let Some(pname) = pname {
                let name = sessions.peek().sessions.iter().find(|e| e.session_id == session_id).map(|e| e.shown_name()).unwrap_or_default();
                *toasts.write() += 1;
                let n = *toasts.peek();
                removed.set(Some((session_id, name, project, pname, n)));
                spawn(async move {
                    crate::clock::sleep_ms(8000).await;
                    if removed.peek().as_ref().is_some_and(|t| t.4 == n) {
                        removed.set(None);
                    }
                });
            }
        }
        // Safe-Share: the mark belongs to the project (every window knows it at once).
        ChatIntent::SetPrivate { id, private } => {
            let mut w = ws.write();
            if let Some(p) = w.projects.iter_mut().find(|p| p.id == id) {
                p.private = private;
            }
        }
        ChatIntent::KeepReview { project } => {
            let mut w = ws.write();
            if let Some(p) = w.projects.iter_mut().find(|p| p.id == project) {
                p.keep_review();
            }
        }
        ChatIntent::UndoRemove { session_id, project } => {
            let mut w = ws.write();
            if let Some(p) = w.projects.iter_mut().find(|p| p.id == project) {
                p.add_chat(session_id.0.as_ref(), &[]);
            }
        }
        ChatIntent::ShutdownChat { ref session_id, confirmed: false } | ChatIntent::ArchiveChat { ref session_id, confirmed: false }
            if sessions.peek().sessions.iter().any(|e| e.session_id == *session_id && matches!(e.state, wire::SessionState::Working | wire::SessionState::WaitingOnYou)) =>
        {
            let archive = matches!(i, ChatIntent::ArchiveChat { .. });
            let session_id = session_id.clone();
            let e = sessions.peek().sessions.iter().find(|e| e.session_id == session_id).cloned();
            if let Some(e) = e {
                confirm.set(Some((e, archive)));
            }
        }
        // Shut down, a chat stays in every pane showing it, locked or not, docked or floating, in any tab
        // so it remains available for reference while freeing host memory: shown shut
        // down with its history, and a message starts it again in place. Only archiving takes it out.
        ChatIntent::ShutdownChat { session_id, .. } => {
            on_intent.call(ChatIntent::ShutdownChat { session_id, confirmed: true })
        }
        ChatIntent::ArchiveChat { session_id, .. } => {
            clear_panes(ws, &session_id);
            let name = sessions.peek().sessions.iter().find(|e| e.session_id == session_id).map(|e| e.shown_name()).unwrap_or_default();
            *toasts.write() += 1;
            let n = *toasts.peek();
            toast.set(Some((session_id.clone(), name, n)));
            spawn(async move {
                crate::clock::sleep_ms(8000).await;
                if toast.peek().as_ref().is_some_and(|t| t.2 == n) {
                    toast.set(None);
                }
            });
            on_intent.call(ChatIntent::ArchiveChat { session_id, confirmed: true })
        }
        other => on_intent.call(other),
        }
    });
    *self_cb.write() = Some(on_intent);
    use_context_provider(|| PaneCtx {
        ws,
        log_index,
        sessions,
        on_intent,
        renaming,
        icon_picking,
        dictation,
        dictation_owner,
        subagent,
        notice,
        picking,
        dragging,
        drop_zone,
        resizing,
        float_drag,
        area,
        pane_hint,
        pick_folder,
        moving,
        lock_shake,
        choosing_for,
    });
    let display_host = use_context_provider(|| {
        crate::features::display_host::DisplayMountHost::new(
            crate::features::registered_display_adapters(),
        )
    });
    {
        let mut dh = display_host.clone();
        use_effect(move || {
            let flags = registry.read().dev_flags.clone();
            dh.reconcile_flags(&flags);
        });
    }
    let display_ops = super::workspace_view::build_display_host_ops(ws);
    // The page's keys work wherever focus is: a key that lands on the body (after a dialog or menu
    // closes, or a click on bare page) is handed to the page as the same key.
    use_hook(|| {
        use wasm_bindgen::{JsCast, closure::Closure};
        let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
        let d = doc.clone();
        // `Fn`, not `FnMut`: the copy it dispatches bubbles back to the document and calls it again.
        let cb = Closure::<dyn Fn(web_sys::KeyboardEvent)>::new(move |ev: web_sys::KeyboardEvent| {
            if !ev.is_trusted() || ev.key() == " " || ev.default_prevented() {
                return;
            }
            let on_body = ev.target().and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok()).is_some_and(|t| t.tag_name() == "BODY");
            if !on_body {
                return;
            }
            let Some(root) = d.get_element_by_id("chat-root") else { return };
            let init = web_sys::KeyboardEventInit::new();
            init.set_key(&ev.key());
            init.set_code(&ev.code());
            init.set_alt_key(ev.alt_key());
            init.set_ctrl_key(ev.ctrl_key());
            init.set_shift_key(ev.shift_key());
            init.set_meta_key(ev.meta_key());
            init.set_bubbles(true);
            init.set_cancelable(true);
            if let Ok(copy) = web_sys::KeyboardEvent::new_with_keyboard_event_init_dict("keydown", &init) {
                let _ = root.dispatch_event(&copy);
                if copy.default_prevented() {
                    ev.prevent_default();
                }
            }
        });
        let _ = doc.add_event_listener_with_callback("keydown", cb.as_ref().unchecked_ref());
        cb.forget();
    });
    // The focused pane is where keys, the status line and the list's selection point.
    #[cfg(target_arch = "wasm32")]
    {
        let renders = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(0u64)));
        let n = renders.get().wrapping_add(1);
        renders.set(n);
        if let Some(win) = web_sys::window() {
            let _ = js_sys::Reflect::set(
                &win,
                &wasm_bindgen::JsValue::from_str("__pioneerChatPageRenders"),
                &wasm_bindgen::JsValue::from_f64(n as f64),
            );
        }
    }
    let w_now = ws.read().clone();
    let project_first = registry.read().dev_flags.on(wire::devflags::PROJECT_FIRST_WORKSPACES);
    let tab_now = active(&w_now).cloned();
    let no_visible_project = project_first && tab_now.is_none();
    let project_now = tab_now.as_ref().and_then(|t| project_of(&w_now, t)).cloned();
    let focused_session = tab_now.as_ref().and_then(|t| wsp::find(t, &t.focused).flatten()).map(SessionId::new);
    let open_log = focused_session.as_ref().and_then(|s| log_index.read().get(s).copied());
    let selected = focused_session.clone();
    let scope = project_now.as_ref().map(|p| p.folders.clone());
    // Settings' appearance: the interface size zooms the page; chat text and code are set
    // apart, so they are divided back by that zoom to land at the size asked for.
    let ap = settings.read().settings.appearance.clone();
    let zoom = (ap.ui_px / wire::Appearance::UI).clamp(0.5, 2.0);
    let reply = match ap.reply_width {
        wire::ReplyWidth::Ch80 => "80ch",
        wire::ReplyWidth::Ch100 => "100ch",
        wire::ReplyWidth::Ch120 => "120ch",
        wire::ReplyWidth::Pane => "none",
    };
    let root_style = if (zoom - 1.0).abs() < 0.001 {
        format!("--chat-px: {}px; --code-px: {}px; --reply-width: {reply};", ap.chat_px, ap.code_px)
    } else {
        format!("--chat-px: {}px; --code-px: {}px; --reply-width: {reply}; zoom: {zoom}; height: calc(100vh / {zoom});", ap.chat_px / zoom, ap.code_px / zoom)
    };
    let density = if ap.density == wire::Density::Compact { "compact" } else { "comfortable" };
    rsx! {
        // While a divider is dragged no frame takes the pointer and nothing is selected.
        div { id: "chat-root", class: if resizing().is_some() || rail_drag().is_some() || float_drag().is_some() { "dragging-divider h-screen overflow-clip flex flex-col bg-bg text-fg font-sans text-[13px] leading-normal outline-none" } else { "h-screen overflow-clip flex flex-col bg-bg text-fg font-sans text-[13px] leading-normal outline-none" },
            style: "{root_style}",
            "data-density": "{density}",
            // The colour scheme (`appearance.colours`): the CSS swaps the palette's variables.
            "data-colours": "{ap.colours.key()}",
            "data-theme-mode": if ap.colours.is_light() { "light" } else { "dark" },
            "data-ui-px": "{ap.ui_px}",
            tabindex: "-1",
            // A divider being dragged follows the pointer. The divider (or the list's edge) holds the
            // pointer while it is down, so its moves and its release come here wherever it goes; a
            // move with no button held ends a drag whose release was never seen.
            onpointermove: move |e: PointerEvent| {
                if (rail_drag.peek().is_some() || resizing.peek().is_some() || float_drag.peek().is_some()) && e.held_buttons().is_empty() {
                    end_drag(rail_drag, resizing, rail_w);
                    float_drag.set(None);
                    return;
                }
                // A floating pane follows the pointer, kept inside the pane area and at its least size.
                if let Some(d) = float_drag.peek().clone() {
                    let c = e.client_coordinates();
                    let r = wsp::drag_px(d.start, d.edges, c.x - d.x0, c.y - d.y0, d.area, d.min);
                    let mut w = ws.write();
                    if let Some(tab) = active_mut(&mut w) {
                        wsp::set_float_px(tab, &d.float, r, d.area);
                    }
                    return;
                }
                if let Some((x0, w0)) = *rail_drag.peek() {
                    rail_w.set((w0 + e.client_coordinates().x - x0).clamp(RAIL_MIN, RAIL_MAX));
                    return;
                }
                let Some(r) = resizing.peek().clone() else { return };
                let c = e.client_coordinates();
                let pos = if r.dir == SplitDir::Row { c.x } else { c.y };
                let ratio = (((pos - r.start) / r.size.max(1.0)) as f32).clamp(r.lo, r.hi);
                let mut w = ws.write();
                if let Some(tab) = active_mut(&mut w) {
                    crate::panedrag::set(tab, &r.first, r.second.as_deref(), r.dir, ratio);
                }
            },
            onpointerup: move |_| {
                end_drag(rail_drag, resizing, rail_w);
                if float_drag.peek().is_some() {
                    float_drag.set(None);
                }
            },
            onpointercancel: move |_| {
                end_drag(rail_drag, resizing, rail_w);
                if float_drag.peek().is_some() {
                    float_drag.set(None);
                }
            },
            onkeydown: move |e| {
                use crate::features::keymap::{CoreCommand, KeyDispatch, KeyEventCtx};
                let active_tab = active(&ws.peek()).cloned();
                let active_adapter = display_host.active_adapter();
                let active_flag = active_adapter.as_ref().map(|a| a.flag());
                let ev_ctx = KeyEventCtx::from_dioxus(&e, subagent().is_some(), active_adapter.is_some());
                let policy = active_tab
                    .as_ref()
                    .map(|t| display_host.input_policy(&t.id))
                    .unwrap_or(crate::features::keymap::InputPolicy::Normal);
                let enabled_flags = display_host.enabled_flags_snapshot();
                let target_pane = active_tab
                    .as_ref()
                    .and_then(|t| display_host.elevated_pane_id(&t.id))
                    .or_else(|| active_tab.as_ref().map(|t| t.focused.clone()))
                    .unwrap_or_default();
                let current = active_tab
                    .as_ref()
                    .and_then(|t| wsp::find(t, &target_pane).flatten())
                    .map(SessionId::new);
                let focused_log = current
                    .as_ref()
                    .and_then(|s| log_index.peek().get(s).copied());
                let dispatch = display_host.keymap().resolve(
                    &ev_ctx,
                    policy,
                    active_flag,
                    &enabled_flags,
                );
                match dispatch {
                    KeyDispatch::Blocked => {
                        e.prevent_default();
                        e.stop_propagation();
                    }
                    KeyDispatch::Unhandled => {}
                    KeyDispatch::ElevatedFloat => {
                        e.prevent_default();
                        let Some(ref atab) = active_tab else { return };
                        let pane = target_pane.clone();
                        if let Some(ref adapter) = active_adapter {
                            adapter.exit_elevated_immediate(&atab.id, &display_ops);
                        }
                        on_intent.call(ChatIntent::FloatPane { pane });
                    }
                    KeyDispatch::Feature { flag, command_id } => {
                        let Some(ref atab) = active_tab else { return };
                        if let Some(ref adapter) = active_adapter {
                            if adapter.flag() == flag {
                                let snap = super::workspace_view::build_display_snapshot(
                                    atab,
                                    *area.peek(),
                                    (0.0, 0.0),
                                    &sessions.peek(),
                                    &log_index.peek(),
                                    Some(flag.to_owned()),
                                );
                                if adapter.handle_command(command_id, &snap, &display_ops) {
                                    e.prevent_default();
                                    e.stop_propagation();
                                }
                            }
                        }
                    }
                    KeyDispatch::Core(CoreCommand::Escape) => {
                        let mut closed = true;
                        if moving.peek().is_some() {
                            moving.set(None);
                        } else if let Some(f) = {
                            let w = ws.peek();
                            active(&w).and_then(|t| {
                                let shows = wsp::find(t, &t.focused).flatten();
                                pictures.peek().get(&t.focused).filter(|p| shows.as_deref() == Some(p.session.as_str())).map(|_| t.focused.clone())
                            })
                        } {
                            pictures.write().remove(&f);
                        } else if sheet() {
                            sheet.set(false);
                        } else if dictation.peek().listening {
                            // The composer handles it when focused; this covers focus elsewhere.
                            on_intent.call(ChatIntent::StopDictation { discard: true });
                        } else {
                            closed = false;
                            // Working: its turn running, or its turn over with its sub-agents or background commands still at it
                            // : Esc Esc stops those too, as Stop does.
                            let running = focused_log.is_some_and(|log| log.stoppable_now());
                            let focused = focused_log.map(|log| log.entry.peek().session_id.clone());
                            let queued = focused_log.and_then(|log| crate::esc::latest_own(&log.queue_mid.peek(), &log.queue_mail.peek()));
                            let armed = esc_armed.peek().clone();
                            match crate::esc::press(armed.as_ref(), focused.as_ref(), running, queued, esc_presses.get(), js_sys::Date::now()) {
                                crate::esc::Press::Nothing => {
                                    if armed.is_some() {
                                        esc_armed.set(None);
                                    }
                                }
                                crate::esc::Press::TakeBack(_) => {
                                    if armed.is_some() {
                                        esc_armed.set(None);
                                    }
                                    if let (Some(log), Some(session_id)) = (focused_log, focused) {
                                        if let Some(index) = log.take_back_latest() {
                                            on_intent.call(ChatIntent::Unqueue { session_id, index });
                                            log.forget_queued(index);
                                        }
                                    }
                                }
                                crate::esc::Press::Stop(session_id) => {
                                    esc_armed.set(None);
                                    on_intent.call(ChatIntent::Cancel { session_id });
                                }
                                crate::esc::Press::Arm(a) => {
                                    let press = a.press;
                                    esc_armed.set(Some(a));
                                    // The hint goes after the window, unless a newer press replaced it.
                                    spawn(async move {
                                        crate::clock::sleep_ms(crate::esc::WINDOW_MS as i32).await;
                                        if esc_armed.peek().as_ref().is_some_and(|x| x.press == press) {
                                            esc_armed.set(None);
                                        }
                                    });
                                }
                            }
                        }
                        if closed && esc_armed.peek().is_some() {
                            esc_armed.set(None);
                        }
                    }
                    KeyDispatch::Core(CoreCommand::CloseSubagent) => {
                        on_intent.call(ChatIntent::CloseSubagent);
                    }
                    KeyDispatch::Core(CoreCommand::ToLatest) => {
                        if to_latest(&target_pane) {
                            e.prevent_default();
                        }
                    }
                    KeyDispatch::Core(CoreCommand::RenameChat) => {
                        if let Some(s) = current.clone() {
                            e.prevent_default();
                            let mut r = renaming;
                            r.set(Some((s, false)));
                        }
                    }
                    KeyDispatch::Core(cmd @ (CoreCommand::SessionPrev | CoreCommand::SessionNext)) => {
                        e.prevent_default();
                        let list = sessions.peek();
                        // Live chats only: a shut-down or archived one opens through Start or the Archived view.
                        let ids: Vec<_> = list.sessions.iter().filter(|s| s.archived_at.is_none() && s.state != wire::SessionState::Closed).map(|s| s.session_id.clone()).collect();
                        if ids.is_empty() {
                            return;
                        }
                        let at = current.as_ref().and_then(|c| ids.iter().position(|x| x == c));
                        let next = match (cmd, at) {
                            (CoreCommand::SessionPrev, Some(i)) => i.saturating_sub(1),
                            (CoreCommand::SessionNext, Some(i)) => (i + 1).min(ids.len() - 1),
                            _ => 0,
                        };
                        on_intent.call(ChatIntent::Open { session_id: ids[next].clone() });
                    }
                    KeyDispatch::Core(CoreCommand::WorkspaceTab(n)) => {
                        e.prevent_default();
                        let mut w = ws.write();
                        // Safe-Share: the tabs this window draws (a private project's is absent when it is on).
                        if let Some(t) = w.tabs.iter().filter(|t| !crate::safeshare::project_absent(t.project.as_deref())).nth(n - 1).map(|t| t.id.clone()) {
                            w.active = t;
                        }
                    }
                    KeyDispatch::Core(CoreCommand::SafeShareOn) => {
                        e.prevent_default();
                        crate::safeshare::set_on(true);
                    }
                    KeyDispatch::Core(CoreCommand::PaneSplitRow) => {
                        if !target_pane.is_empty() {
                            e.prevent_default();
                            on_intent.call(ChatIntent::PaneSplit { pane: target_pane.clone(), dir: SplitDir::Row });
                        }
                    }
                    KeyDispatch::Core(CoreCommand::PaneSplitCol) => {
                        if !target_pane.is_empty() {
                            e.prevent_default();
                            on_intent.call(ChatIntent::PaneSplit { pane: target_pane.clone(), dir: SplitDir::Column });
                        }
                    }
                    KeyDispatch::Core(CoreCommand::PaneClose) => {
                        if !target_pane.is_empty() {
                            e.prevent_default();
                            on_intent.call(ChatIntent::PaneClose { pane: target_pane.clone() });
                        }
                    }
                    KeyDispatch::Core(CoreCommand::PaneFloat) => {
                        if !target_pane.is_empty() {
                            e.prevent_default();
                            on_intent.call(ChatIntent::FloatPane { pane: target_pane.clone() });
                        }
                    }
                    KeyDispatch::Core(cmd @ (CoreCommand::PanePrev | CoreCommand::PaneNext)) => {
                        let Some(ref atab) = active_tab else { return };
                        e.prevent_default();
                        let pane = atab.focused.clone();
                        let next = {
                            let mut w = ws.write();
                            let Some(tab) = active_mut(&mut w) else { return };
                            tab.focused = wsp::step(&tab, &pane, matches!(cmd, CoreCommand::PaneNext));
                            tab.focused.clone()
                        };
                        // Typing goes to the pane that now has focus.
                        spawn(async move {
                            crate::clock::sleep_ms(30).await;
                            use wasm_bindgen::JsCast;
                            if let Some(t) = web_sys::window()
                                .and_then(|w| w.document())
                                .and_then(|d| d.query_selector(&format!("[data-pane='{next}'] textarea")).ok().flatten())
                                .and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok())
                            {
                                let _ = t.focus();
                            }
                        });
                    }
                    KeyDispatch::Core(CoreCommand::ToggleSidebar) => {
                        e.prevent_default();
                        let f = !*rail_folded.peek();
                        rail_folded.set(f);
                        super::session_rail::set_window_flag(RAIL_FOLDED_KEY, f);
                    }
                    KeyDispatch::Core(CoreCommand::OpenSearch) => {
                        e.prevent_default();
                        open_mode.set(Some(crate::model::OpenMode::Anything));
                    }
                    KeyDispatch::Core(CoreCommand::NewChat) => {
                        e.prevent_default();
                        // Through the page's own handler: a locked focused pane blocks it.
                        on_intent.call(ChatIntent::OpenPicker);
                    }
                    KeyDispatch::Core(CoreCommand::ShutdownChat) => {
                        if let Some(s) = current.clone() {
                            e.prevent_default();
                            on_intent.call(ChatIntent::ShutdownChat { session_id: s, confirmed: false });
                        }
                    }
                    KeyDispatch::Core(CoreCommand::ArchiveChat) => {
                        if let Some(s) = current.clone() {
                            e.prevent_default();
                            on_intent.call(ChatIntent::ArchiveChat { session_id: s, confirmed: false });
                        }
                    }
                    KeyDispatch::Core(CoreCommand::OpenReview) => {
                        if let Some(s) = current {
                            e.prevent_default();
                            on_intent.call(ChatIntent::OpenReview { session_id: s });
                        }
                    }
                    KeyDispatch::Core(CoreCommand::Attach) => {
                        // The focused pane's paperclip.
                        if click_attach(&target_pane) {
                            e.prevent_default();
                        }
                    }
                    KeyDispatch::Core(CoreCommand::FolderSettings) => {
                        e.prevent_default();
                        on_intent.call(ChatIntent::Act(crate::model::PageAction::FolderSettings));
                    }
                    KeyDispatch::Core(CoreCommand::OpenSettings) => {
                        e.prevent_default();
                        on_intent.call(ChatIntent::Act(crate::model::PageAction::Settings));
                    }
                    KeyDispatch::Core(CoreCommand::TextBigger) => {
                        e.prevent_default();
                        on_intent.call(ChatIntent::Act(crate::model::PageAction::TextBigger));
                    }
                    KeyDispatch::Core(CoreCommand::TextSmaller) => {
                        e.prevent_default();
                        on_intent.call(ChatIntent::Act(crate::model::PageAction::TextSmaller));
                    }
                    KeyDispatch::Core(CoreCommand::TextReset) => {
                        e.prevent_default();
                        on_intent.call(ChatIntent::Act(crate::model::PageAction::TextReset));
                    }
                    KeyDispatch::Core(CoreCommand::ToggleHelpSheet) => {
                        sheet.toggle();
                    }
                }
            },
            // Top bar
            if registry.read().dev_flags.on(wire::devflags::TOPBAR_TWO_STRIP) {
                div { class: "topbar-two-strip shrink-0 flex flex-col bg-panel border-b border-line", "data-topbar": "two-strip",
                    // Row 1 (36 px): utility bar — brand, sidebar toggle (+ compact New chat when folded), search, status, icons
                    div { class: "topbar-utility h-[36px] shrink-0 flex items-center gap-2 px-3 border-b border-line/70",
                        img {
                            class: "topbar-brand-mark size-5 shrink-0 rounded-[5px] block select-none",
                            src: PIONEER_MARK,
                            alt: "Pioneer Engine",
                            draggable: "false",
                        }
                        button { class: "rail-toggle h-[26px] w-[26px] shrink-0 grid place-items-center rounded-[7px] border border-line2 bg-bg text-muted cursor-pointer hover:text-fg hover:bg-raised",
                            "data-folded": if rail_folded() { "yes" } else { "no" },
                            title: if rail_folded() { "Show sidebar (Ctrl B)" } else { "Hide sidebar (Ctrl B)" },
                            "aria-label": if rail_folded() { "Show sidebar" } else { "Hide sidebar" },
                            onclick: move |_| {
                                let f = !*rail_folded.peek();
                                rail_folded.set(f);
                                super::session_rail::set_window_flag(RAIL_FOLDED_KEY, f);
                            },
                            svg { width: "14", height: "14", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.4", "aria-hidden": "true",
                                rect { x: "2", y: "3", width: "12", height: "10", rx: "1.5" }
                                path { d: "M6 3v10" }
                            }
                        }
                        if rail_folded() {
                            button {
                                class: if no_visible_project {
                                    "new-chat-btn new-chat-compact h-[26px] w-[26px] shrink-0 grid place-items-center rounded-[7px] bg-blue/40 text-accent-ink/70 font-bold text-[15px] leading-none cursor-not-allowed"
                                } else {
                                    "new-chat-btn new-chat-compact h-[26px] w-[26px] shrink-0 grid place-items-center rounded-[7px] bg-blue text-accent-ink font-bold text-[15px] leading-none cursor-pointer hover:brightness-110"
                                },
                                disabled: no_visible_project,
                                title: if no_visible_project { "Create a Project first" } else { "New chat (Ctrl N)" },
                                "aria-label": "New chat",
                                onclick: move |_| {
                                    if !no_visible_project {
                                        on_intent.call(ChatIntent::OpenPicker);
                                    }
                                },
                                "+"
                            }
                        }
                        span { class: "topbar-brand shrink-0 text-[13px] font-semibold tracking-[-0.01em] text-fg-strong whitespace-nowrap select-none", "Pioneer Engine" }
                        button { class: "open-field h-[26px] flex-1 min-w-[140px] max-w-[340px] inline-flex items-center gap-2 px-2.5 rounded-[7px] border border-line2 bg-bg text-faint text-[12px] cursor-text hover:border-blue/60",
                            title: "Search chats, folders, or conversations (Ctrl K)",
                            onclick: move |_| open_mode.set(Some(crate::model::OpenMode::Anything)),
                            span { class: "text-muted flex shrink-0", super::Glyph { name: "search" } }
                            span { class: "truncate min-w-0 flex-1 text-left", "Search chats, folders…" }
                        }
                        div { class: "flex-1 min-w-2" }
                        if crate::agents::on(wire::devflags::SECURITY_POSTURES_PREVIEW) {
                            {
                                let unsandboxed_active = sessions
                                    .read()
                                    .sessions
                                    .iter()
                                    .filter(|s| !crate::safeshare::absent_entry(s))
                                    .filter(|s| {
                                        s.archived_at.is_none()
                                            && s.state != wire::SessionState::Closed
                                            && s.runtime_posture
                                                .as_ref()
                                                .is_some_and(|rp| !rp.sandbox_active && rp.effective.is_unsandboxed())
                                    })
                                    .count();
                                rsx! {
                                    if unsandboxed_active > 0 {
                                        button {
                                            r#type: "button",
                                            class: "unsandboxed-counter-pill h-[26px] shrink-0 inline-flex items-center gap-1.5 px-2.5 rounded-[7px] border border-yellow/60 bg-yellow/10 text-yellow text-[12px] font-medium cursor-pointer hover:bg-yellow/20",
                                            "data-count": "{unsandboxed_active}",
                                            title: "One or more running chats are using Harness Native without OS file protection",
                                            onclick: move |_| on_intent.call(ChatIntent::OpenSettings { section: Some(crate::model::Section::Permissions), folder: None }),
                                            span { class: "size-[7px] rounded-full bg-yellow" }
                                            if unsandboxed_active == 1 {
                                                "1 unsandboxed chat active"
                                            } else {
                                                "{unsandboxed_active} unsandboxed chats active"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        super::status_line::TopStatus {
                            link: link(),
                            waiting: sessions.read().sessions.iter().filter(|s| !crate::safeshare::absent_entry(s)).filter(|s| s.archived_at.is_none() && s.state == wire::SessionState::WaitingOnYou).count(),
                            running: sessions.read().sessions.iter().filter(|s| !crate::safeshare::absent_entry(s)).filter(|s| s.archived_at.is_none() && s.state == wire::SessionState::Working).count(),
                            agents: sessions.read().sessions.iter().filter(|s| !crate::safeshare::absent_entry(s)).filter(|s| s.archived_at.is_none()).map(|s| s.agents_working()).sum::<usize>(),
                            commands: sessions.read().sessions.iter().filter(|s| !crate::safeshare::absent_entry(s)).filter(|s| s.archived_at.is_none()).map(|s| s.commands_working()).sum::<usize>(),
                            two_strip: true,
                            ws: Some(ws),
                            sessions: Some(sessions),
                            on_intent: Some(on_intent),
                            on_open: move |_| open_mode.set(Some(crate::model::OpenMode::Anything)),
                        }
                        TopBarDisplaySlot { ws, area, sessions, log_index }
                        super::status_line::SafeShareSwitch {
                            two_strip: true,
                            sessions: Some(sessions),
                            on_settings: move |_| on_intent.call(ChatIntent::OpenSettings { section: Some(crate::model::Section::SafeShare), folder: None }),
                        }
                        button { class: "shortcuts-button h-[26px] w-[26px] shrink-0 grid place-items-center rounded-[7px] border border-line2 bg-bg text-muted text-[12.5px] font-medium cursor-pointer hover:text-fg hover:bg-raised",
                            title: "Keyboard shortcuts (?)",
                            "aria-label": "Keyboard shortcuts",
                            onclick: move |_| sheet.toggle(),
                            "?"
                        }
                        button { class: "settings-gear h-[26px] w-[26px] shrink-0 grid place-items-center rounded-[7px] border border-line2 bg-bg text-muted cursor-pointer hover:text-fg hover:bg-raised",
                            title: "Settings (Ctrl ,)",
                            "aria-label": "Settings",
                            onclick: move |_| on_intent.call(ChatIntent::Act(crate::model::PageAction::Settings)),
                            span { class: "text-fg-dim flex", super::Glyph { name: "gear" } }
                        }
                    }
                    // Row 2 (34 px): dedicated full-width 1-click project strip
                    div { class: "topbar-projects h-[34px] shrink-0 flex items-center px-3 bg-bg/60 min-w-0",
                        div { class: "flex-1 min-w-0", TabRow { two_strip: true, on_edit: move |p: Option<String>| project_edit.set(Some(p)) } }
                    }
                }
            } else {
                // Legacy single-row top bar (flag off).
                div { class: "h-[42px] shrink-0 flex items-center gap-2 min-[1280px]:gap-3 px-3.5 bg-panel border-b border-line",
                    img {
                        class: "topbar-brand-mark size-5 shrink-0 rounded-md block select-none",
                        src: PIONEER_MARK,
                        alt: "Pioneer Engine",
                        draggable: "false",
                    }
                    button { class: "rail-toggle h-7 shrink-0 inline-flex items-center gap-1 px-1 rounded-[7px] text-muted text-[12px] cursor-pointer hover:text-fg hover:bg-raised",
                        "data-folded": if rail_folded() { "yes" } else { "no" },
                        title: if rail_folded() { "Show the list (Ctrl B)" } else { "Hide the list (Ctrl B)" },
                        onclick: move |_| {
                            let f = !*rail_folded.peek();
                            rail_folded.set(f);
                            super::session_rail::set_window_flag(RAIL_FOLDED_KEY, f);
                        },
                        svg { width: "15", height: "15", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.4", "aria-hidden": "true",
                            rect { x: "2", y: "3", width: "12", height: "10", rx: "1.5" }
                            path { d: "M6 3v10" }
                        }
                        span { class: "kbd", "Ctrl B" }
                    }
                    div { class: "flex-1 min-w-0", TabRow { on_edit: move |p: Option<String>| project_edit.set(Some(p)) } }
                    button { class: "open-field h-7 w-[134px] min-[1280px]:w-[min(340px,22vw)] shrink-0 inline-flex items-center gap-2 px-2.5 rounded-[7px] border border-line2 bg-bg text-faint text-[12.5px] cursor-text hover:border-blue/60",
                        title: "Open a chat, folder or conversation (Ctrl K)",
                        onclick: move |_| open_mode.set(Some(crate::model::OpenMode::Anything)),
                        span { class: "text-muted flex", super::Glyph { name: "search" } }
                        span { class: "truncate min-w-0 flex-1 hidden min-[1280px]:inline", "Open… chats, folders, conversations" }
                        span { class: "truncate min-w-0 flex-1 min-[1280px]:hidden", "Open…" }
                        span { class: "shrink-0 kbd", "Ctrl K" }
                    }
                    if crate::agents::on(wire::devflags::SECURITY_POSTURES_PREVIEW) {
                        {
                            let unsandboxed_active = sessions
                                .read()
                                .sessions
                                .iter()
                                .filter(|s| !crate::safeshare::absent_entry(s))
                                .filter(|s| {
                                    s.archived_at.is_none()
                                        && s.state != wire::SessionState::Closed
                                        && s.runtime_posture
                                            .as_ref()
                                            .is_some_and(|rp| !rp.sandbox_active && rp.effective.is_unsandboxed())
                                })
                                .count();
                            rsx! {
                                if unsandboxed_active > 0 {
                                    button {
                                        r#type: "button",
                                        class: "unsandboxed-counter-pill h-7 shrink-0 inline-flex items-center gap-1.5 px-2.5 rounded-[7px] border border-yellow/60 bg-yellow/10 text-yellow text-[12px] font-medium cursor-pointer hover:bg-yellow/20",
                                        "data-count": "{unsandboxed_active}",
                                        title: "One or more running chats are using Harness Native without OS file protection",
                                        onclick: move |_| on_intent.call(ChatIntent::OpenSettings { section: Some(crate::model::Section::Permissions), folder: None }),
                                        span { class: "size-[7px] rounded-full bg-yellow" }
                                        if unsandboxed_active == 1 {
                                            "1 unsandboxed chat active"
                                        } else {
                                            "{unsandboxed_active} unsandboxed chats active"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    super::status_line::TopStatus {
                        link: link(),
                        waiting: sessions.read().sessions.iter().filter(|s| !crate::safeshare::absent_entry(s)).filter(|s| s.archived_at.is_none() && s.state == wire::SessionState::WaitingOnYou).count(),
                        running: sessions.read().sessions.iter().filter(|s| !crate::safeshare::absent_entry(s)).filter(|s| s.archived_at.is_none() && s.state == wire::SessionState::Working).count(),
                        agents: sessions.read().sessions.iter().filter(|s| !crate::safeshare::absent_entry(s)).filter(|s| s.archived_at.is_none()).map(|s| s.agents_working()).sum::<usize>(),
                        commands: sessions.read().sessions.iter().filter(|s| !crate::safeshare::absent_entry(s)).filter(|s| s.archived_at.is_none()).map(|s| s.commands_working()).sum::<usize>(),
                        ws: Some(ws),
                        sessions: Some(sessions),
                        on_intent: Some(on_intent),
                        on_open: move |_| open_mode.set(Some(crate::model::OpenMode::Anything)),
                    }
                    div { class: "shrink-0 flex items-center gap-1",
                        TopBarDisplaySlot { ws, area, sessions, log_index }
                        super::status_line::SafeShareSwitch { sessions: Some(sessions), on_settings: move |_| on_intent.call(ChatIntent::OpenSettings { section: Some(crate::model::Section::SafeShare), folder: None }) }
                        button { class: "shortcuts-button h-7 px-2 rounded-[7px] text-muted text-[12px] cursor-pointer hover:text-fg",
                            title: "Keyboard shortcuts",
                            onclick: move |_| sheet.toggle(),
                            span { class: "kbd", "?" }
                        }
                    }
                    button { class: "settings-gear h-7 shrink-0 inline-flex items-center gap-1.5 px-2 rounded-[7px] border border-line2 bg-card text-fg text-[12.5px] cursor-pointer hover:border-blue/60",
                        title: "Settings (Ctrl ,)",
                        onclick: move |_| on_intent.call(ChatIntent::Act(crate::model::PageAction::Settings)),
                        span { class: "text-fg-dim flex", super::Glyph { name: "gear" } }
                        span { class: "gear-label hidden min-[1280px]:inline", "Settings" }
                        span { class: "kbd", "Ctrl ," }
                    }
                    button {
                        class: if no_visible_project {
                            "h-7 inline-flex items-center gap-1.5 px-3 rounded-[7px] bg-blue/40 text-accent-ink/70 font-semibold text-[12.5px] cursor-not-allowed"
                        } else {
                            "h-7 inline-flex items-center gap-1.5 px-3 rounded-[7px] bg-blue text-accent-ink font-semibold text-[12.5px] cursor-pointer"
                        },
                        disabled: no_visible_project,
                        onclick: move |_| {
                            if !no_visible_project {
                                on_intent.call(ChatIntent::OpenPicker);
                            }
                        },
                        "+ New chat"
                        span { class: "kbd kbd-on-blue", "Ctrl N" }
                    }
                }
            }
            div { class: "flex-1 flex min-h-0",
                if !rail_folded() {
                    SessionRail { registry, sessions, selected: selected.clone(), renaming, recent, scope: scope.clone(), folder_settings: Some(folders), folder_rows: Some(folder_rows),
                        project: project_now.clone(), recent_folder: Some(recent_folder), width: Some(rail_w()),
                        no_project: no_visible_project,
                        scope_name: project_now.as_ref().map(|p| p.name.clone()), scope_key: project_now.as_ref().and_then(|_| tab_now.as_ref().map(|t| t.id.clone())), on_intent }
                    // Its edge: drag to resize, double-click for the usual width.
                    div { class: if rail_drag().is_some() { "rail-edge group relative w-0 shrink-0 z-20 cursor-col-resize" } else { "rail-edge group relative w-0 shrink-0 z-20 cursor-col-resize" },
                        title: "Drag to resize the list · double-click for its usual width",
                        div { class: if rail_drag().is_some() { "rail-handle absolute inset-y-0 -left-[3px] w-[6px] bg-blue/70 cursor-col-resize" } else { "rail-handle absolute inset-y-0 -left-[3px] w-[6px] cursor-col-resize hover:bg-blue/50 transition-colors" },
                            onpointerdown: move |e: PointerEvent| {
                                if e.trigger_button() != Some(dioxus::html::input_data::MouseButton::Primary) {
                                    return;
                                }
                                e.prevent_default();
                                super::workspace_view::hold_pointer(&e);
                                rail_drag.set(Some((e.client_coordinates().x, *rail_w.peek())));
                            },
                            onlostpointercapture: move |_| end_drag(rail_drag, resizing, rail_w),
                            ondoubleclick: move |_| { rail_w.set(RAIL_W); keep_rail_width(RAIL_W); },
                        }
                    }
                }
                main { class: "flex-1 flex flex-col min-w-0 min-h-0 bg-bg",
                    onresize: move |e: ResizeEvent| {
                        if let Ok(sz) = e.get_border_box_size() {
                            area.set((sz.width, sz.height));
                        }
                    },
                    if moving().is_some() {
                        div { "data-dialog": "move-banner", class: "move-banner shrink-0 flex items-center gap-2 h-9 px-4 bg-blue/10 border-b border-blue/40 text-fg text-[12.5px]",
                            super::Glyph { name: "move" }
                            "Moving a pane: click the half of another pane where it should go (its middle swaps them)."
                            super::chat_actions::CloseX { on_close: move |_| moving.set(None) }
                        }
                    }
                    TabPanes { on_new_project: Some(EventHandler::new(move |_| project_edit.set(Some(None)))) }
                }
            }
            if roll_on {
                crate::features::roll::RollDialogHost {}
            }
            if registry.read().dev_flags.on(wire::devflags::DICTATION_EVERYWHERE) {
                super::UniversalDictationOverlay {}
            }
            super::ApprovalTray {
                ws,
                sessions,
                area,
                flag_on: registry.read().dev_flags.on(wire::devflags::GLOBAL_APPROVAL_TRAY),
                on_intent,
            }
            if let Some((e, archive)) = confirm() {
                ConfirmStop { entry: e, archive, on_intent, on_close: move |_| confirm.set(None) }
            }
            if let Some(pid) = deleting() {
                if let Some(p) = ws.read().projects.iter().find(|p| p.id == pid).cloned() {
                    super::chat_actions::ConfirmDeleteProject { project: p, on_intent, on_close: move |_| deleting.set(None) }
                }
            }
            if let Some((sid, name, _)) = toast() {
                ArchivedBar { session_id: sid, name, on_intent, on_close: move |_| toast.set(None) }
            }
            if let Some((sid, name, project, project_name, _)) = removed() {
                super::chat_actions::RemovedBar { session_id: sid, name, project, project_name, on_intent, on_close: move |_| removed.set(None) }
            }
            if no_visible_project {
                if let Some(modal_widget) = settings_modal() {
                    div {
                        class: "fixed inset-0 bg-bg/75 grid place-items-center z-30 p-4",
                        onclick: move |_| settings_modal.set(None),
                        div {
                            "data-dialog": "settings-modal",
                            class: "settings-modal w-[min(960px,calc(100vw-32px))] h-[min(780px,calc(100vh-32px))] rounded-[14px] border border-line2 bg-panel shadow-[0_24px_60px_rgba(0,0,0,.55)] flex flex-col overflow-hidden",
                            onclick: move |e| e.stop_propagation(),
                            div { class: "shrink-0 h-11 px-4 border-b border-line flex items-center gap-2",
                                super::settings::SettingsTitle {
                                    pane: MODAL_SETTINGS_PANE.to_owned(),
                                    folder: modal_widget.folder.clone(),
                                    session: None,
                                    widget: Some(modal_widget.clone()),
                                    alone: true,
                                    focused: true,
                                }
                                super::chat_actions::CloseX { on_close: move |_| settings_modal.set(None) }
                            }
                            div { class: "flex-1 min-h-0 flex flex-col overflow-hidden",
                                super::settings::SettingsBody {
                                    pane: MODAL_SETTINGS_PANE.to_owned(),
                                    folder: modal_widget.folder.clone(),
                                    session: None,
                                    widget: Some(modal_widget),
                                    alone: true,
                                    focused: true,
                                }
                            }
                        }
                    }
                }
            }
            if sheet() {
                div { class: "fixed inset-0 bg-bg/70 grid place-items-center z-20", onclick: move |_| sheet.set(false),
                    div { "data-dialog": "shortcuts", class: "shortcut-sheet w-[440px] rounded-xl border border-line2 bg-panel p-4 flex flex-col gap-1.5",
                        onclick: move |e| e.stop_propagation(),
                        div { class: "flex items-center pb-1",
                            span { class: "text-fg-strong font-semibold", "Keyboard" }
                            super::chat_actions::CloseX { on_close: move |_| sheet.set(false) }
                        }
                        for (k, what, _) in super::settings::shortcuts() {
                            div { key: "{k}", class: "flex items-center gap-3 text-[12.5px]",
                                // Each key of a row its own chip ("Ctrl +", "Ctrl −", "Ctrl 0"), wrapping inside the column.
                                span { class: "sheet-keys w-[120px] shrink-0 flex flex-wrap gap-1",
                                    for key in k.split(" / ") { span { class: "kbd", "{key}" } }
                                }
                                span { class: "text-fg-dim", "{what}" }
                            }
                        }
                    }
                }
            }
            // Open… and the one folder chooser; New chat asks for the folder here first.
            if let Some(m) = open_mode() {
                super::open_box::OpenBox { mode: m, on_close: move |_| open_mode.set(None) }
            } else if picking() && pick_folder().is_none() {
                super::open_box::OpenBox { mode: crate::model::OpenMode::Folder(crate::model::FolderPurpose::NewChat), on_close: move |_| picking.set(false) }
            }
            super::image_copy::ImageContextMenuHost {}
            if let Some(edit) = project_edit() {
                {
                    let existing = edit.as_ref().and_then(|id| ws.read().projects.iter().find(|p| &p.id == id).cloned());
                    let reg = registry.read();
                    let known: Vec<wire::Folder> = reg.recent_folders.iter().chain(reg.machine_folders.iter()).cloned().collect();
                    rsx! {
                        ProjectEditor { project: existing, known, registry, dirs, on_intent,
                            on_close: move |_| project_edit.set(None),
                            on_save: move |p: wire::Project| {
                                project_edit.set(None);
                                let mut w = ws.write();
                                match w.projects.iter_mut().find(|x| x.id == p.id) {
                                    Some(x) => *x = p,
                                    None => {
                                        let pane = wsp::new_id("pane");
                                        let tab = wire::WorkspaceTab { id: wsp::new_id("tab"), project: Some(p.id.clone()),
                                            layout: wire::Layout::Pane { id: pane.clone(), session: None, widget: None, locked: false }, focused: pane, floats: vec![] };
                                        w.projects.push(p);
                                        w.active = tab.id.clone();
                                        w.tabs.push(tab);
                                    }
                                }
                            },
                        }
                    }
                }
            }
            if picking() && pick_folder().is_some() {
                NewSessionPicker {
                    registry,
                    dirs,
                    project: project_now.as_ref().map(|p| (p.name.clone(), p.folders.clone())),
                    start_folder: pick_folder.peek().clone(),
                    on_intent: move |i: ChatIntent| { if matches!(i, ChatIntent::NewSession { .. }) { picking.set(false); pick_folder.set(None); } on_intent.call(i) },
                    on_close: move |_| { picking.set(false); pick_folder.set(None); },
                    on_change: move |_| pick_folder.set(None),
                }
            }
            if let Some(r) = review() {
                {
                    let (title, folder_name) = open_log
                        .map(|l| {
                            let e = l.entry.read();
                            (e.title.clone().unwrap_or_else(|| "New session".into()), e.folder.name.clone())
                        })
                        .unwrap_or_default();
                    let changes = open_log.map(super::branches::who_changed).unwrap_or_default();
                    let agent = open_log.map(|l| {
                        let e = l.entry.peek();
                        (e.kind, e.agent.0.rsplit('/').next().unwrap_or("agent").to_owned())
                    });
                    rsx! { ReviewView { review: r, title, folder_name, on_intent, changes, agent } }
                }
            }
        }
    }
}

/// Isolated top-bar display slot child component.
///
/// Early-returns empty when no display adapter is enabled so `ChatPage` NEVER subscribes to
/// `log.draft` or `log.rows` on Flag-OFF (and keeps slot subscriptions isolated even when ON).
#[component]
fn TopBarDisplaySlot(
    ws: Signal<Workspace>,
    area: Signal<(f64, f64)>,
    sessions: ReadSignal<Sessions>,
    log_index: ReadSignal<HashMap<SessionId, crate::model::SessionLog>>,
) -> Element {
    let Some(display_host) = try_consume_context::<crate::features::display_host::DisplayMountHost>() else {
        return rsx! {};
    };
    let Some(adapter) = display_host.active_adapter_reactive() else {
        return rsx! {};
    };
    let w_now = ws.read();
    let Some(tab_now) = active(&w_now) else {
        return rsx! {};
    };
    let snap = super::workspace_view::build_display_snapshot(
        tab_now,
        area(),
        (0.0, 0.0),
        &sessions.read(),
        &log_index.read(),
        Some(adapter.flag().to_owned()),
    );
    let host_ops = super::workspace_view::build_display_host_ops(ws);
    adapter.render_topbar_slot(&snap, &host_ops)
}

/// A chat archived leaves every pane that showed it (a chat shut down stays).
fn clear_panes(mut ws: Signal<Workspace>, session: &SessionId) {
    let sid = session.0.to_string();
    let mut w = ws.write();
    for t in w.tabs.iter_mut() {
        while let Some(p) = wsp::pane_of(&t, &sid) {
            wsp::set_session(t, &p, None);
        }
    }
}


/// Show a file in the tab's Code widget for its folder, or in a new one split to the right.
fn open_in_code(mut ws: Signal<Workspace>, mut code_jump: super::widgets::CodeJump, folder: String, path: String, line: Option<u32>, from_pane: Option<String>) {
    let mut w = ws.write();
    let Some(tab) = active_mut(&mut w) else { return };
    let folder = if folder.is_empty() {
        from_pane.as_ref().and_then(|p| wsp::widget_of(&tab, p).flatten()).map(|x| x.folder).unwrap_or_default()
    } else {
        folder
    };
    if folder.is_empty() {
        return;
    }
    // A locked Code pane is passed over: the file opens in a new Code pane instead.
    let locked = wsp::locked_panes(&tab);
    let found = wsp::widgets(&tab).into_iter().find(|(p, x)| x.kind.id() == "code" && x.folder == folder && !locked.contains(p));
    let target = match found {
        Some((pid, mut x)) => {
            if !x.open.contains(&path) {
                x.open.push(path.clone());
            }
            wsp::set_widget(tab, &pid, Some(x));
            Some(pid)
        }
        None => {
            let at = from_pane.clone().unwrap_or_else(|| tab.focused.clone());
            let n = wsp::split(tab, &at, SplitDir::Row, None, false);
            if let Some(n) = &n {
                wsp::set_widget(tab, n, Some(wire::PaneWidget { kind: wire::WidgetKind::new("code"), folder, open: vec![path.clone()], at: None }));
            }
            n
        }
    };
    drop(w);
    if let Some(pid) = target {
        let n = code_jump.peek().as_ref().map(|j| j.3 + 1).unwrap_or(1);
        code_jump.set(Some((pid, path, line, n)));
    }
}

/// A pane's folder: its widget's, its chat's, or the one it was given to offer first;
/// empty when it has none.
fn pane_folder(w: &wire::Workspace, sessions: &wire::Sessions, hints: &HashMap<String, super::workspace_view::PaneHint>, pane: &str) -> String {
    if let Some(l) = pane_tab(w, pane) {
        if let Some(Some(wd)) = wsp::widget_of(l, pane) {
            if !wd.folder.is_empty() && wd.folder != wire::PROJECT_FOLDERS {
                return wd.folder;
            }
        }
        if let Some(Some(sid)) = wsp::find(l, pane) {
            if let Some(e) = sessions.sessions.iter().find(|e| e.session_id.0.as_ref() == sid) {
                return e.folder.path.clone();
            }
        }
    }
    hints.get(pane).map(|h| h.folder.clone()).unwrap_or_default()
}

fn open_git_view(mut ws: Signal<wire::Workspace>, pane: String, folder: String, mode: Option<String>, right: bool) {
    let widget = wire::PaneWidget { kind: wire::WidgetKind::new("git"), folder, open: mode.into_iter().collect(), at: None };
    let mut w = ws.write();
    let Some(tab) = pane_tab_mut(&mut w, &pane) else { return };
    if right {
        if let Some(n) = wsp::split(tab, &pane, SplitDir::Row, None, false) {
            wsp::set_widget(tab, &n, Some(widget));
            tab.focused = n;
        }
    } else {
        wsp::set_widget(tab, &pane, Some(widget));
        tab.focused = pane;
    }
}

fn pane_widget(mut ws: Signal<wire::Workspace>, pane: String, kind: Option<wire::WidgetKind>, folder: Option<String>, open: Option<Vec<String>>) {
    let mut w = ws.write();
    let project = pane_tab(&w, &pane).and_then(|t| t.project.clone());
    let Some(tab) = pane_tab_mut(&mut w, &pane) else { return };
    match kind {
        None => wsp::set_widget(tab, &pane, None),
        Some(k) => {
            let cur = wsp::widget_of(&tab, &pane).flatten();
            let folder = folder.or_else(|| cur.as_ref().map(|c| c.folder.clone())).unwrap_or_default();
            // A project's folders together is a Code view's alone; Git shows one repository, so it
            // asks which.
            let folder = if folder == wire::PROJECT_FOLDERS && k.id() != "code" { String::new() } else { folder };
            let open = open.or_else(|| cur.filter(|c| c.folder == folder && c.kind == k).map(|c| c.open)).unwrap_or_default();
            // Only a view that shows a folder brings it into the project (Settings browses them all).
            let joins = super::registry::def_of(k.id()).is_some_and(|d| d.needs_folder);
            wsp::set_widget(tab, &pane, Some(wire::PaneWidget { kind: k, folder: folder.clone(), open, at: None }));
            tab.focused = pane;
            if joins && !folder.is_empty() && folder != wire::PROJECT_FOLDERS {
                if let Some(pid) = project {
                    if let Some(p) = w.projects.iter_mut().find(|p| p.id == pid) {
                        p.add_folder(&folder);
                    }
                }
            }
        }
    }
}

/// The page's own actions: what its keys do, for Open… and buttons too.
#[allow(clippy::too_many_arguments)]
fn act(
    a: crate::model::PageAction,
    mut ws: Signal<Workspace>,
    registry: ReadSignal<Registry>,
    sessions: ReadSignal<Sessions>,
    settings: ReadSignal<wire::SettingsState>,
    mut picking: Signal<bool>,
    mut sheet: Signal<bool>,
    settings_modal: Signal<Option<wire::PaneWidget>>,
    mut renaming: Signal<Option<(SessionId, bool)>>,
    rail_folded: Signal<bool>,
    self_cb: &mut CopyValue<Option<Callback<ChatIntent>>>,
) {
    use crate::model::PageAction as A;
    let Some(cb0) = *self_cb.peek() else { return };
    // The page's handler is running this: another intent goes in after it returns (calling it
    // again from inside itself would re-enter the callback).
    let cb = move |i: ChatIntent| { spawn(async move { cb0.call(i) }); };
    let tab = active(&ws.peek()).cloned();
    let pane = tab.as_ref().map(|t| t.focused.clone()).unwrap_or_default();
    let chat = tab.as_ref().and_then(|t| wsp::find(t, &pane).flatten()).map(SessionId::new);
    match a {
        A::NewChat => {
            if !(registry.peek().dev_flags.on(wire::devflags::PROJECT_FIRST_WORKSPACES) && tab.is_none()) {
                picking.set(true);
            }
        }
        A::AddFolder => {
            if !(registry.peek().dev_flags.on(wire::devflags::PROJECT_FIRST_WORKSPACES) && tab.is_none()) {
                cb(ChatIntent::AddFolder { project: None });
            }
        }
        A::SplitRight => if !pane.is_empty() { cb(ChatIntent::PaneSplit { pane, dir: SplitDir::Row }) },
        A::SplitDown => if !pane.is_empty() { cb(ChatIntent::PaneSplit { pane, dir: SplitDir::Column }) },
        A::ClosePane => if !pane.is_empty() { cb(ChatIntent::PaneClose { pane }) },
        A::FloatPane => if !pane.is_empty() { cb(ChatIntent::FloatPane { pane }) },
        A::PrevPane | A::NextPane => {
            if pane.is_empty() {
                return;
            }
            let mut w = ws.write();
            if let Some(t) = active_mut(&mut w) {
                t.focused = wsp::step(&t, &pane, a == A::NextPane);
            }
        }
        A::PrevChat | A::NextChat => {
            let list = sessions.peek();
            let ids: Vec<_> = list.sessions.iter().filter(|s| s.archived_at.is_none() && s.state != wire::SessionState::Closed).map(|s| s.session_id.clone()).collect();
            if ids.is_empty() {
                return;
            }
            let at = chat.as_ref().and_then(|c| ids.iter().position(|x| x == c));
            let next = match (a, at) {
                (A::PrevChat, Some(i)) => i.saturating_sub(1),
                (A::NextChat, Some(i)) => (i + 1).min(ids.len() - 1),
                _ => 0,
            };
            let id = ids[next].clone();
            drop(list);
            cb(ChatIntent::Open { session_id: id });
        }
        A::Review => if let Some(s) = chat { cb(ChatIntent::OpenReview { session_id: s }) },
        A::FolderSettings => {
            let Some(ref tab) = tab else { return };
            let f = match wsp::widget_of(tab, &pane).flatten() {
                Some(wd) if wd.kind.id() != "settings" => Some(wd.folder),
                Some(_) => None,
                None => chat.and_then(|s| sessions.peek().sessions.iter().find(|e| e.session_id == s).map(|e| e.folder.path.clone())),
            };
            if let Some(f) = f.filter(|f| !f.is_empty() && f != wire::PROJECT_FOLDERS) {
                open_settings(ws, settings_modal, Some(crate::model::Section::Folders), Some(f));
            }
        }
        A::Settings => open_settings(ws, settings_modal, None, None),
        A::SettingsAt(s) => open_settings(ws, settings_modal, Some(s), None),
        A::OpenAgentRoster => {
            if registry.peek().dev_flags.on(wire::devflags::ROLL_AGENT_PREVIEW) {
                open_agent_roster(ws);
            }
        }
        A::OpenPioneerHub => {
            if registry.peek().dev_flags.on(wire::devflags::PIONEER_HUB_PREVIEW) {
                open_feature_pane(ws, crate::features::hub::PIONEER_HUB_PANE.id);
            }
        }
        A::TextBigger | A::TextSmaller | A::TextReset => {
            let mut s = settings.peek().settings.clone();
            s.appearance = match a {
                A::TextBigger => s.appearance.stepped(1.0),
                A::TextSmaller => s.appearance.stepped(-1.0),
                _ => s.appearance.reset_sizes(),
            };
            cb(ChatIntent::SetSettings(s));
        }
        A::Rename => if let Some(s) = chat { renaming.set(Some((s, false))) },
        A::Shutdown => if let Some(s) = chat { cb(ChatIntent::ShutdownChat { session_id: s, confirmed: false }) },
        A::Archive => if let Some(s) = chat { cb(ChatIntent::ArchiveChat { session_id: s, confirmed: false }) },
        A::GoTab(i) => {
            let mut w = ws.write();
            if let Some(t) = w.tabs.iter().filter(|t| !crate::safeshare::project_absent(t.project.as_deref())).nth(i).map(|t| t.id.clone()) {
                w.active = t;
            }
        }
        A::Shortcuts => sheet.toggle(),
        A::SafeShare => crate::safeshare::set_on(true),
        A::ToggleRail => {
            let mut f = rail_folded;
            let v = !*f.peek();
            f.set(v);
            super::session_rail::set_window_flag(RAIL_FOLDED_KEY, v);
        }
        A::Attach => {
            click_attach(&pane);
        }
        A::ToLatest => {
            to_latest(&pane);
        }
    }
}

/// Back to the bottom: the pane's own "to the latest" button when it shows (it follows again
/// and clears the new mark), else its thread scrolled to the end. False when the pane has no thread.
fn to_latest(pane: &str) -> bool {
    use wasm_bindgen::JsCast;
    let Some(d) = web_sys::window().and_then(|w| w.document()) else { return false };
    let q = |sel: &str| d.query_selector(&format!("[data-pane='{pane}'] {sel}")).ok().flatten();
    if let Some(b) = q(".to-latest").and_then(|b| b.dyn_into::<web_sys::HtmlElement>().ok()) {
        b.click();
        return true;
    }
    match q(".thread") {
        Some(t) => {
            t.set_scroll_top(t.scroll_height());
            true
        }
        None => false,
    }
}

const MODAL_SETTINGS_PANE: &str = "__settings_modal__";

/// Settings: the tab's Settings view, at `section` (and `folder`, for Folders and projects),
/// focused; else a new one to the right of the focused pane (in it, when that pane is empty).
/// When no visible project tab exists (`no_visible_project`), opens Settings cleanly in a modal overlay.
fn open_settings(
    mut ws: Signal<Workspace>,
    mut settings_modal: Signal<Option<wire::PaneWidget>>,
    section: Option<crate::model::Section>,
    folder: Option<String>,
) {
    let record = |cur: Option<wire::PaneWidget>| {
        let cur = cur.unwrap_or(wire::PaneWidget { kind: wire::WidgetKind::new("settings"), folder: String::new(), open: vec![], at: None });
        wire::PaneWidget {
            kind: cur.kind,
            folder: folder.clone().unwrap_or(cur.folder),
            open: match section {
                Some(s) => vec![s.id().to_owned()],
                None => cur.open,
            },
            at: None,
        }
    };
    let mut w = ws.write();
    let Some(tab) = active_mut(&mut w) else {
        drop(w);
        let prev = settings_modal.peek().clone();
        settings_modal.set(Some(record(prev)));
        return;
    };
    settings_modal.set(None);
    // A locked pane is never changed: a locked Settings is passed over, a locked empty pane split.
    let locked = wsp::locked_panes(&tab);
    let existing = wsp::widgets(&tab).into_iter().find(|(p, x)| x.kind.id() == "settings" && !locked.contains(p));
    match existing {
        Some((pid, cur)) => {
            wsp::set_widget(tab, &pid, Some(record(Some(cur))));
            tab.focused = pid;
        }
        None => {
            let f = tab.focused.clone();
            let empty = wsp::find(&tab, &f).flatten().is_none() && wsp::widget_of(&tab, &f).flatten().is_none() && !locked.contains(&f);
            let target = if empty { Some(f) } else { wsp::split(tab, &f, SplitDir::Row, None, false) };
            if let Some(n) = target {
                wsp::set_widget(tab, &n, Some(record(None)));
                tab.focused = n;
            }
        }
    }
}

/// Open or focus the Agent Roster workspace pane beside the current pane (or in an empty unlocked pane).
fn open_agent_roster(ws: Signal<Workspace>) {
    open_feature_pane(ws, crate::features::roll::AGENT_ROSTER_PANE.id);
}

/// Open or focus a registered feature workspace pane beside the current pane (or in an empty unlocked pane).
fn open_feature_pane(mut ws: Signal<Workspace>, kind_id: &str) {
    let mut w = ws.write();
    let Some(tab) = active_mut(&mut w) else { return };
    let locked = wsp::locked_panes(&tab);
    let existing = wsp::widgets(&tab)
        .into_iter()
        .find(|(p, x)| x.kind.id() == kind_id && !locked.contains(p));
    let record = wire::PaneWidget {
        kind: wire::WidgetKind::new(kind_id),
        folder: String::new(),
        open: vec![],
        at: None,
    };
    match existing {
        Some((pid, _)) => {
            tab.focused = pid;
        }
        None => {
            let f = tab.focused.clone();
            let empty = wsp::find(&tab, &f).flatten().is_none()
                && wsp::widget_of(&tab, &f).flatten().is_none()
                && !locked.contains(&f);
            let target = if empty {
                Some(f)
            } else {
                wsp::split(tab, &f, SplitDir::Row, None, false)
            };
            if let Some(n) = target {
                wsp::set_widget(tab, &n, Some(record));
                tab.focused = n;
            }
        }
    }
}

/// The paperclip of a pane's composer, clicked (`Alt U`, Open…'s Attach): the browser's file picker
/// opens. `false` when the pane has no live composer.
fn click_attach(pane: &str) -> bool {
    use wasm_bindgen::JsCast;
    let input = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.query_selector(&format!("[data-pane='{pane}'] .attach-input")).ok().flatten())
        .and_then(|e| e.dyn_into::<web_sys::HtmlInputElement>().ok());
    match input {
        Some(i) if !i.closest(".composer-box.opacity-60").ok().flatten().is_some() => {
            i.click();
            true
        }
        _ => false,
    }
}

/// The folder pill's Show in the list: the folder's header brought into view, lit for a moment.
fn reveal_folder(path: &str) {
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
    let sel = format!(".session-rail .rail-folder[data-folder=\"{}\"]", path.replace('"', "\\\""));
    if let Ok(Some(el)) = doc.query_selector(&sel) {
        el.scroll_into_view();
        let _ = el.set_attribute("data-lit", "yes");
        spawn(async move {
            crate::clock::sleep_ms(1800).await;
            let _ = el.remove_attribute("data-lit");
        });
    }
}
