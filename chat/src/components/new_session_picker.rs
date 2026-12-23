//! The new-session picker: the folder first, then the agent. Emits `ChatIntent::NewSession`.
//!
//! The folder: a recent one (cards, as in the mockup), or another, found in the folder browser. The
//! browser lists folders through the host (`host/list_dirs`; the browser's own picker can't return
//! real paths): a breadcrumb you can click, the subfolders with git checkouts first and their
//! branches, hidden folders behind a toggle, a filter as you type, and the path box kept in step.
//! Keys: ↑ ↓ choose, Enter or → goes in (Enter with nothing chosen uses this folder), Backspace in an
//! empty filter or ← goes up, Ctrl Enter uses this folder. The git folders found under ~/Projects
//! are the second tab.

use dioxus::prelude::*;
use wire::{AgentId, Availability, DirListing, Registry};

use super::{AgentIcon, BranchIcon, FolderIcon};
use crate::model::ChatIntent;

#[component]
pub fn NewSessionPicker(
    registry: ReadSignal<Registry>,
    /// The folder browser's current listing, as the host sent it.
    dirs: ReadSignal<Option<DirListing>>,
    on_intent: EventHandler<ChatIntent>,
    on_close: EventHandler<()>,
    /// The open tab's project: its name and folders, offered first.
    #[props(default)] project: Option<(String, Vec<String>)>,
    /// The folder to start in ("New session here", turn 38): straight to the agent.
    #[props(default)] start_folder: Option<String>,
    /// "change" goes back to the one folder chooser (turn 40) rather than this picker's own step.
    #[props(default)] on_change: Option<EventHandler<()>>,
) -> Element {
    let mut folder = use_signal(move || start_folder.clone());
    // A git folder: here, or in a new worktree beside it (its branch name, the branch it
    // starts from, where it goes). The branch menu's facts say whether it is one.
    let call = try_use_context::<super::widgets::GitCall>();
    let copies_ctx = try_use_context::<super::branch_menu::CopiesCtx>();
    let mut git = use_signal(|| None::<wire::BranchMenu>);
    let mut in_copy = use_signal(|| false);
    let copy_name = use_signal(String::new);
    let mut copy_from = use_signal(String::new);
    let mut copy_err = use_signal(|| None::<String>);
    let mut making = use_signal(|| false);
    {
        let call = call.clone();
        use_effect(move || {
            let f = folder();
            git.set(None);
            in_copy.set(false);
            copy_err.set(None);
            let (Some(f), Some(call)) = (f, call.clone()) else { return };
            spawn(async move {
                if let Ok(m) = super::widgets::ask::<wire::BranchMenu>(&call, wire::GitRequest::Branches { folder: f }).await {
                    copy_from.set(m.current.clone().unwrap_or_default());
                    git.set(Some(m));
                }
            });
        });
    }
    // Start the chat: here, or in a new worktree (the host makes the copy, then the agent starts in it).
    let start = {
        let call = call.clone();
        use_callback(move |(p, id): (String, AgentId)| {
            if !*in_copy.peek() {
                on_intent.call(ChatIntent::NewSession { folder: p, agent: id, project: None });
                return;
            }
            let Some(call) = call.clone() else { return };
            let (folder, agent) = (p, id);
            let branch = copy_name.peek().trim().to_owned();
            let from = Some(copy_from.peek().clone()).filter(|f| !f.is_empty());
            making.set(true);
            copy_err.set(None);
            spawn(async move {
                let r = super::widgets::ask::<wire::NewCopy>(&call, wire::GitRequest::NewCopy { folder, branch, from, existing: false }).await;
                making.set(false);
                match r {
                    Ok(c) => {
                        if let Some(cc) = copies_ctx {
                            cc.again();
                        }
                        on_intent.call(ChatIntent::NewSession { folder: c.path, agent, project: None });
                    }
                    Err(e) => copy_err.set(Some(crate::copies::refusal(&e).words())),
                }
            });
        })
    };
    let reg = registry.read();
    rsx! {
        div { class: "fixed inset-0 bg-bg/70 grid place-items-center z-10",
            onclick: move |_| on_close.call(()),
            div { "data-dialog": "new-chat", class: "new-session w-[760px] max-w-[calc(100%-40px)] rounded-[14px] border border-line2 bg-panel shadow-[0_24px_60px_rgba(0,0,0,.55)] overflow-hidden outline-none",
                // Focus in the dialog, so its Escape below closes it wherever the click that opened it left focus
                // (ux-documentation,: Esc did nothing after the folder chooser). It keeps the key: closing never
                // arms Esc Esc (`crate::esc`).
                tabindex: "-1",
                onmounted: super::chat_actions::focus_dialog_on_mount,
                onclick: move |e| e.stop_propagation(),
                onkeydown: move |e| if e.key() == Key::Escape { e.stop_propagation(); on_close.call(()) },
                div { class: "h-[50px] flex items-center gap-2.5 px-[18px] border-b border-line",
                    span { class: "text-fg-strong font-semibold text-[15px]", "New chat" }
                    super::chat_actions::CloseX { on_close: move |_| on_close.call(()) }
                }
                match folder() {
                    None => rsx! {
                        if let Some((pname, pfolders)) = project.clone() {
                            div { class: "px-2.5 pt-2.5 pb-1.5 text-faint text-[10.5px] font-bold tracking-[.12em] uppercase", "1 · Folder · {pname}" }
                            div { class: "picker-project grid grid-cols-4 gap-2 px-2.5 pb-3 border-b border-line",
                                for path in pfolders.iter().filter(|p| !crate::safeshare::absent(None, &[p])) {
                                    {
                                        let f = reg.recent_folders.iter().chain(reg.machine_folders.iter()).find(|f| &f.path == path).cloned().unwrap_or_else(|| wire::Folder {
                                            path: path.clone(), name: path.rsplit('/').next().unwrap_or(path).to_owned(), display: crate::components::settings::home_short(path), branch: None });
                                        let p = f.path.clone();
                                        rsx! {
                                            div { key: "pj{f.path}", class: "picker-folder project-folder-card flex flex-col gap-[3px] px-[11px] pt-[9px] pb-2.5 rounded-[9px] border border-blue/55 bg-raised min-w-0 cursor-pointer hover:border-blue",
                                                onclick: move |_| folder.set(Some(p.clone())),
                                                span { class: "flex items-center gap-[7px] text-fg-strong font-semibold whitespace-nowrap min-w-0",
                                                    span { class: "text-blue", FolderIcon {} }
                                                    span { class: "truncate", "{crate::safeshare::name(&f.path, &f.name, false)}" }
                                                }
                                                span { class: "text-faint text-[11px] truncate", {crate::safeshare::path(if f.display.is_empty() { &f.path } else { &f.display }, false)} }
                                                if let Some(b) = &f.branch {
                                                    span { class: "flex items-center gap-1 text-muted text-[11.5px] truncate", BranchIcon { size: 12 } "{b}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if !reg.recent_folders.is_empty() {
                            div { class: "px-2.5 pt-2.5 pb-1.5 text-faint text-[10.5px] font-bold tracking-[.12em] uppercase", "1 · Folder" }
                            div { class: "picker-recent grid grid-cols-4 gap-2 px-2.5 pb-3 border-b border-line",
                                for f in reg.recent_folders.iter().filter(|f| !crate::safeshare::absent(None, &[&f.path])).take(8) {
                                    {
                                        let p = f.path.clone();
                                        rsx! {
                                            div { key: "{f.path}", class: "picker-folder flex flex-col gap-[3px] px-[11px] pt-[9px] pb-2.5 rounded-[9px] border border-line2 bg-bg min-w-0 cursor-pointer hover:border-blue/60 hover:bg-raised",
                                                onclick: move |_| folder.set(Some(p.clone())),
                                                span { class: "flex items-center gap-[7px] text-fg-strong font-semibold whitespace-nowrap min-w-0",
                                                    span { class: "text-blue", FolderIcon {} }
                                                    span { class: "truncate", "{crate::safeshare::name(&f.path, &f.name, false)}" }
                                                }
                                                span { class: "text-faint text-[11px] truncate", {crate::safeshare::path(if f.display.is_empty() { &f.path } else { &f.display }, false)} }
                                                if let Some(b) = &f.branch {
                                                    span { class: "flex items-center gap-1 text-muted text-[11.5px] truncate", BranchIcon { size: 12 } "{b}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        FolderBrowser { registry, dirs, on_intent, on_pick: move |p| folder.set(Some(p)) }
                    },
                    Some(path) => rsx! {
                        div { class: "px-2.5 pt-2.5 pb-1.5 text-faint text-[10.5px] font-bold tracking-[.12em] uppercase", "2 · Agent" }
                        div { class: "px-4 pb-1 flex items-center gap-2 font-mono text-faint text-[11px]",
                            span { class: "text-blue", FolderIcon {} }
                            span { class: "picked-folder truncate", title: "{path}", "{crate::components::settings::home_short(&path)}" }
                            button { class: "ml-auto font-sans text-muted hover:text-fg cursor-pointer text-[11.5px]", onclick: move |_| match on_change { Some(c) => c.call(()), None => folder.set(None) }, "change" }
                        }
                        if let Some(g) = git() {
                            {
                                let cur = g.current.clone().unwrap_or_else(|| "its branch".into());
                                let card = |on: bool| if on { "flex gap-2.5 items-start px-3 py-[9px] rounded-[9px] border border-blue bg-raised cursor-pointer" } else { "flex gap-2.5 items-start px-3 py-[9px] rounded-[9px] border border-line2 bg-bg cursor-pointer hover:border-blue/60" };
                                let dot = |on: bool| if on { "mt-[3px] size-3.5 shrink-0 rounded-full border-[1.5px] border-blue bg-[radial-gradient(var(--color-blue)_40%,transparent_45%)]" } else { "mt-[3px] size-3.5 shrink-0 rounded-full border-[1.5px] border-faint" };
                                let branches: Vec<String> = g.branches.iter().map(|b| b.name.clone()).collect();
                                let taken: Vec<String> = g.copies.copies.iter().map(|c| c.path.clone()).collect();
                                rsx! {
                                    div { class: "where px-4 pt-1 pb-2 flex flex-col gap-2",
                                        div { class: "where-here {card(!in_copy())}", onclick: move |_| in_copy.set(false),
                                            span { class: dot(!in_copy()) }
                                            div { class: "text-fg text-[12.5px]", "Here, on {cur}"
                                                span { class: "block text-muted text-[11.5px]", "the agent edits this folder" }
                                            }
                                        }
                                        div { class: "where-copy {card(in_copy())}", onclick: move |_| in_copy.set(true),
                                            span { class: dot(in_copy()) }
                                            div { class: "text-fg text-[12.5px]", "In a new worktree"
                                                span { class: "block text-muted text-[11.5px]", "its own branch and its own copy of the files; this folder is untouched" }
                                            }
                                        }
                                        if in_copy() {
                                            div { class: "pl-6 pt-1",
                                                super::branch_menu::CopyFields { root: g.copies.root.clone(), branches, from: copy_from, name: copy_name, taken }
                                            }
                                        }
                                        if let Some(e) = copy_err() {
                                            div { class: "copy-error pl-6 text-red text-[12px]", "{e}" }
                                        }
                                        if making() {
                                            div { class: "pl-6 text-faint text-[12px]", "making the worktree…" }
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "p-2 flex flex-col",
                            // Agents turned off in Settings are not offered.
                            for a in reg.agents.iter().filter(|a| try_consume_context::<crate::prefs::PrefsCtx>().is_none_or(|p| p.state.read().settings.agent(&a.id.0).on)) {
                                {
                                    let ready = a.availability == Availability::Ready;
                                    let id: AgentId = a.id.clone();
                                    let p = path.clone();
                                    rsx! {
                                        div { key: "{a.id.0}", "data-agent": "{a.id.0}", "data-ready": if ready { "yes" } else { "no" },
                                            class: if ready { "picker-agent flex items-center gap-2 px-2.5 py-1.5 rounded-[7px] cursor-pointer hover:bg-raised text-fg" } else { "picker-agent flex items-center gap-2 px-2.5 py-1.5 rounded-[7px] text-ghost" },
                                            onclick: move |_| {
                                                if !ready || *making.peek() {
                                                    return;
                                                }
                                                start.call((p.clone(), id.clone()));
                                            },
                                            AgentIcon { kind: a.kind }
                                            "{a.label}"
                                            if let Some(words) = a.availability.install_words() {
                                                // The person's own agent missing or too old (turn 100): installing it is the install's.
                                                span { class: "agent-state ml-auto text-yellow text-[11.5px]", "{words}" }
                                            } else if let Some(si) = &a.sign_in {
                                                if si.signed_in {
                                                    span { class: "ml-auto text-green text-[11.5px]", "{si.what} · signed in" }
                                                } else {
                                                    span { class: "ml-auto text-yellow text-[11.5px]", "not signed in · run " code { class: "font-mono", "{si.how}" } " in a terminal" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                }
            }
        }
    }
}

/// Non-clobbering create-folder state provided by `main.rs` via Dioxus context (`file-browser-improvements`).
#[derive(Clone, Copy)]
pub struct DirsCreateCtx {
    pub error: Signal<Option<String>>,
    pub ok_tick: Signal<u64>,
    pub busy: Signal<bool>,
}

const FOLDER_HIDDEN_KEY: &str = "pioneer.folderBrowser.showHidden";

fn read_folder_hidden() -> bool {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(FOLDER_HIDDEN_KEY).ok().flatten())
        .as_deref()
        == Some("1")
}

fn save_folder_hidden(on: bool) {
    if let Some(s) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = s.set_item(FOLDER_HIDDEN_KEY, if on { "1" } else { "0" });
    }
}

fn focus_dir_filter() {
    use wasm_bindgen::JsCast;
    if let Some(el) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.query_selector(".folder-browser .dir-filter").ok().flatten())
        .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
    {
        let _ = el.focus();
    }
}

fn scroll_cursor_into_view() {
    if let Some(el) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.query_selector(".folder-browser .dir-row[data-cursor='yes']").ok().flatten())
    {
        let opts = web_sys::ScrollIntoViewOptions::new();
        opts.set_block(web_sys::ScrollLogicalPosition::Nearest);
        el.scroll_into_view_with_scroll_into_view_options(&opts);
    }
}

/// The other-folder area: the browser, or the git folders found on this machine.
#[component]
pub fn FolderBrowser(
    registry: ReadSignal<Registry>,
    dirs: ReadSignal<Option<DirListing>>,
    on_intent: EventHandler<ChatIntent>,
    on_pick: EventHandler<String>,
    /// True when opened from Settings → Permissions → Folder Exceptions (`FolderPurpose::DiskGrant`).
    #[props(default)] for_disk_grant: bool,
) -> Element {
    let improved = true;
    let fav_on = crate::agents::on(wire::devflags::FILE_BROWSER_FAVORITES);
    let ss_on = crate::safeshare::on();
    let create_ctx = try_use_context::<DirsCreateCtx>();
    let prefs_ctx = try_consume_context::<crate::prefs::PrefsCtx>();

    let mut tab_git = use_signal(|| false);
    let mut hidden = use_signal(move || if improved { read_folder_hidden() } else { false });
    let mut filter = use_signal(String::new);
    let mut cursor = use_signal(|| None::<usize>);
    // Git folders tab filter & keyboard selection (`file-browser-improvements`).
    let mut git_filter = use_signal(String::new);
    let mut git_cursor = use_signal(|| None::<usize>);
    // Inline Create New Folder state (`file-browser-improvements`).
    let mut creating = use_signal(|| false);
    let mut new_name = use_signal(String::new);
    let mut local_create_err = use_signal(|| None::<String>);
    let mut last_ok_tick = use_signal(move || create_ctx.map(|c| *c.ok_tick.peek()).unwrap_or(0));

    // The path box: kept in step when the browser moves; what is typed lists the nearest folder.
    let mut typed = use_signal(String::new);
    let mut last_path = use_signal(String::new);
    // Whether the last move came from typing in the path box (then the box is left as typed).
    let mut from_typing = use_signal(|| false);
    // Lock-In #5: explicit `go(path)` (e.g. pressing Enter in `.path-box` on a masked folder) always syncs
    // `typed` to the resulting `l.display` even while `.path-box` keeps DOM focus.
    let mut sync_typed_on_next_listing = use_signal(|| false);
    // Enter on a path not listed yet: picked once the Gateway lists that very folder (it exists), never as typed.
    let mut pick_when_listed = use_signal(|| None::<String>);
    // Track in-flight `ListDirs` requests so an earlier response (e.g. initial mount listing)
    // never clears a pending `pick_when_listed` set by a fast paste + Enter.
    let mut list_in_flight = use_signal(|| 0usize);
    let mut send_list_dirs = move |path: Option<String>, show_hidden: bool| {
        let next = list_in_flight.peek().saturating_add(1);
        list_in_flight.set(next);
        on_intent.call(ChatIntent::ListDirs { path, hidden: show_hidden });
    };

    // First open: home (preserving persisted Show hidden preference when `file-browser-improvements` is ON).
    use_hook(move || send_list_dirs(None, *hidden.peek()));

    let mut clear_create_ui = move || {
        creating.set(false);
        new_name.set(String::new());
        local_create_err.set(None);
        if let Some(mut ctx) = create_ctx {
            ctx.error.set(None);
        }
    };

    // Close inline create box cleanly once the host confirms folder creation.
    use_effect(move || {
        let Some(ctx) = create_ctx else { return };
        let tick = (ctx.ok_tick)();
        if tick > *last_ok_tick.peek() {
            last_ok_tick.set(tick);
            creating.set(false);
            new_name.set(String::new());
            local_create_err.set(None);
            from_typing.set(false);
            filter.set(String::new());
            cursor.set(None);
        }
    });

    // Keep keyboard-selected row visible inside `.dir-list` (`file-browser-improvements`).
    use_effect(move || {
        let _ = cursor();
        if improved {
            scroll_cursor_into_view();
        }
    });

    let go = use_callback(move |path: String| {
        from_typing.set(false);
        sync_typed_on_next_listing.set(true);
        pick_when_listed.set(None);
        filter.set(String::new());
        cursor.set(None);
        creating.set(false);
        new_name.set(String::new());
        local_create_err.set(None);
        send_list_dirs(Some(path), hidden());
    });

    let can_pick_listing = move |l: &wire::DirListing| -> bool {
        !l.real.is_empty() && l.error.is_none() && !(improved && for_disk_grant && l.disk_grant_blocked.is_some())
    };

    // When a new folder is listed by browsing, the path box follows it.
    use_effect(move || {
        if let Some(l) = dirs.read().as_ref() {
            let remaining = list_in_flight.peek().saturating_sub(1);
            list_in_flight.set(remaining);
            let force_sync = *sync_typed_on_next_listing.peek();
            let path_changed = *last_path.peek() != l.path;
            if path_changed || force_sync {
                if path_changed {
                    last_path.set(l.path.clone());
                }
                // Never clobber while the box has focus on unsolicited loads (e.g. initial home listing),
                // EXCEPT after explicit `go(path)` navigation (`force_sync`, Lock-In #5).
                if force_sync || (!*from_typing.peek() && !path_box_focused()) {
                    typed.set(l.display.clone());
                    sync_typed_on_next_listing.set(false);
                }
            }
            let want = pick_when_listed.peek().clone();
            if let Some(w) = want {
                if listing_is(l, &w) {
                    pick_when_listed.set(None);
                    if can_pick_listing(l) {
                        on_pick.call(l.real.clone());
                    }
                } else if improved && remaining == 0 {
                    // Requested path fell back to an ancestor (e.g. does not exist): never leave a stale pending pick.
                    pick_when_listed.set(None);
                }
            }
        }
    });
    let listing = dirs();
    let active_mask: Option<String> = if fav_on {
        listing.as_ref().and_then(|l| typing_mask_fragment(&typed(), l))
    } else {
        None
    };
    let total_visible_dirs: usize = listing
        .as_ref()
        .map(|l| l.dirs.iter().filter(|d| !crate::safeshare::absent(None, &[&d.path])).count())
        .unwrap_or(0);
    let shown: Vec<wire::DirEntry> = listing
        .as_ref()
        .map(|l| {
            let safe_dirs: Vec<wire::DirEntry> = l
                .dirs
                .iter()
                .filter(|d| !crate::safeshare::absent(None, &[&d.path]))
                .cloned()
                .collect();
            if fav_on {
                filter_and_rank_dirs(&safe_dirs, active_mask.as_deref(), &filter())
            } else {
                let f = filter().to_lowercase();
                safe_dirs.into_iter().filter(|d| f.is_empty() || d.name.to_lowercase().contains(&f)).collect()
            }
        })
        .unwrap_or_default();
    let n = shown.len();
    // Persisted Favorites (`file-browser-favorites`, Lock-Ins #1-#4).
    let raw_favs: Vec<String> = if fav_on {
        prefs_ctx.map(|p| p.state.read().settings.chat.favorite_folders.clone()).unwrap_or_default()
    } else {
        vec![]
    };
    let visible_favs: Vec<String> = raw_favs
        .iter()
        .filter(|p| !crate::safeshare::absent(None, &[p.as_str()]))
        .cloned()
        .collect();
    let fav_chips: Vec<(String, String)> = favorite_chip_labels(&visible_favs);
    let current_fav_key: Option<String> = listing.as_ref().and_then(|l| {
        if l.error.is_some() || l.protected_reason.is_some() || l.path.is_empty() || l.path == "/" || l.display == "~" {
            return None;
        }
        let target = if l.real.is_empty() { &l.path } else { &l.real };
        let norm = normalize_fav_path(target);
        if norm.is_empty() || norm == "/" { None } else { Some(norm) }
    });
    let is_pinned = current_fav_key
        .as_deref()
        .is_some_and(|k| raw_favs.iter().any(|p| normalize_fav_path(p) == k));
    let can_pin_here = fav_on && !ss_on && prefs_ctx.is_some() && current_fav_key.is_some();
    let save_favorites = move |next_favs: Vec<String>| {
        if let Some(pctx) = prefs_ctx {
            let mut next = pctx.state.peek().settings.clone();
            next.chat.favorite_folders = next_favs;
            on_intent.call(ChatIntent::SetSettings(next));
        }
    };
    let highlight_needle: String = if fav_on {
        active_mask.clone().unwrap_or_else(|| filter().trim().to_owned())
    } else {
        String::new()
    };
    // What "use this folder" starts in: the real path, so a folder reached through a link is the same
    // folder as in the recent list.
    let here = listing.as_ref().map(|l| l.real.clone()).unwrap_or_default();
    let can_pick_here = listing.as_ref().is_some_and(&can_pick_listing);
    let can_create_here = improved
        && !ss_on
        && listing.as_ref().is_some_and(|l| l.error.is_none() && l.protected_reason.is_none() && l.path != "/" && !l.path.is_empty());
    let parent = listing.as_ref().and_then(|l| l.parent.clone());
    let enter_list = shown.clone();

    let on_keys = {
        let here = here.clone();
        let parent = parent.clone();
        move |e: KeyboardEvent| {
            let k = e.key();
            let ctrl = e.modifiers().ctrl() || e.modifiers().meta();
            match k {
                Key::ArrowDown => {
                    e.prevent_default();
                    if n > 0 {
                        cursor.set(Some(cursor().map(|c| (c + 1).min(n - 1)).unwrap_or(0)));
                    }
                }
                Key::ArrowUp => {
                    e.prevent_default();
                    cursor.set(match cursor() {
                        Some(0) | None => None,
                        Some(c) => Some(c - 1),
                    });
                }
                Key::Enter if ctrl => {
                    e.prevent_default();
                    if can_pick_here && !here.is_empty() {
                        on_pick.call(here.clone());
                    }
                }
                Key::Enter | Key::ArrowRight if cursor().is_some() => {
                    e.prevent_default();
                    if let Some(d) = cursor().and_then(|c| enter_list.get(c)) {
                        if d.readable && !d.protected {
                            go(d.path.clone());
                        }
                    }
                }
                Key::Enter => {
                    e.prevent_default();
                    if can_pick_here && !here.is_empty() {
                        on_pick.call(here.clone());
                    }
                }
                Key::Backspace if filter.peek().is_empty() => {
                    e.prevent_default();
                    if let Some(p) = parent.clone() {
                        go(p);
                    }
                }
                Key::ArrowLeft if filter.peek().is_empty() => {
                    e.prevent_default();
                    if let Some(p) = parent.clone() {
                        go(p);
                    }
                }
                _ => {}
            }
        }
    };

    let tab = |on: bool| if on { "h-6 px-2.5 grid place-items-center text-[11.5px] bg-raised text-fg-strong font-semibold cursor-pointer" } else { "h-6 px-2.5 grid place-items-center text-[11.5px] text-muted cursor-pointer hover:text-fg" };
    let machine_all: Vec<wire::Folder> = registry.read().machine_folders.iter().filter(|f| !crate::safeshare::absent(None, &[&f.path])).cloned().collect();
    let machine: Vec<wire::Folder> = if improved {
        let gf = git_filter().trim().to_lowercase();
        if gf.is_empty() {
            machine_all.clone()
        } else {
            machine_all
                .iter()
                .filter(|f| {
                    f.name.to_lowercase().contains(&gf)
                        || f.display.to_lowercase().contains(&gf)
                        || f.branch.as_deref().is_some_and(|b| b.to_lowercase().contains(&gf))
                })
                .cloned()
                .collect()
        }
    } else {
        machine_all.clone()
    };
    let create_err_text = local_create_err().or_else(|| create_ctx.and_then(|c| (c.error)()));
    let create_busy = create_ctx.is_some_and(|c| (c.busy)());
    let cur_dir_path = listing.as_ref().map(|l| l.path.clone()).unwrap_or_default();

    let submit_create = {
        let cur_dir_path = cur_dir_path.clone();
        move |raw_name: String| {
            let trimmed = raw_name.trim().to_owned();
            if trimmed.is_empty() {
                local_create_err.set(Some("Enter a folder name".into()));
                return;
            }
            if cur_dir_path.is_empty() {
                return;
            }
            local_create_err.set(None);
            on_intent.call(ChatIntent::CreateDir {
                parent: cur_dir_path.clone(),
                name: trimmed,
                hidden: hidden(),
            });
        }
    };

    rsx! {
        div { class: "folder-browser px-2.5 pt-2.5 pb-3 flex flex-col gap-2",
            div { class: "flex items-center gap-2",
                span { class: "text-faint text-[10.5px] font-bold tracking-[.12em] uppercase pl-0.5", "Another folder" }
                div { class: "ml-auto flex border border-line2 rounded-[7px] overflow-hidden",
                    span { class: "browse-tab {tab(!tab_git())}", onclick: move |_| tab_git.set(false), "Browse" }
                    span { class: "git-tab {tab(tab_git())}", onclick: move |_| tab_git.set(true), "Git folders" }
                }
            }
            if tab_git() {
                if improved {
                    input {
                        class: "git-filter h-[30px] px-2.5 rounded-[7px] border border-line2 bg-bg text-fg text-[12.5px] outline-none focus:border-blue",
                        placeholder: "Filter git folders…",
                        value: "{git_filter}",
                        oninput: move |e| { git_filter.set(e.value()); git_cursor.set(None); },
                        onkeydown: {
                            let machine_keys = machine.clone();
                            move |e: KeyboardEvent| match e.key() {
                                Key::ArrowDown => {
                                    e.prevent_default();
                                    let len = machine_keys.len();
                                    if len > 0 {
                                        git_cursor.set(Some(git_cursor().map(|c| (c + 1).min(len - 1)).unwrap_or(0)));
                                    }
                                }
                                Key::ArrowUp => {
                                    e.prevent_default();
                                    git_cursor.set(match git_cursor() {
                                        Some(0) | None => None,
                                        Some(c) => Some(c - 1),
                                    });
                                }
                                Key::Enter => {
                                    e.prevent_default();
                                    let idx = git_cursor().unwrap_or(0);
                                    if let Some(f) = machine_keys.get(idx) {
                                        on_pick.call(f.path.clone());
                                    }
                                }
                                Key::Escape if !git_filter.peek().is_empty() => {
                                    e.prevent_default();
                                    e.stop_propagation();
                                    git_filter.set(String::new());
                                    git_cursor.set(None);
                                }
                                _ => {}
                            }
                        },
                    }
                }
                div { class: "max-h-[340px] overflow-y-auto flex flex-col",
                    if improved && machine.is_empty() {
                        div { class: "git-empty px-3 py-2 text-faint text-[12px]",
                            if machine_all.is_empty() { "No git folders found in ~/Projects" } else { "No matching git folders" }
                        }
                    }
                    for (gi, f) in machine.iter().enumerate() {
                        {
                            let p = f.path.clone();
                            let active = improved && git_cursor() == Some(gi);
                            let cls = if active {
                                "machine-folder flex items-center gap-2 px-2.5 py-1.5 rounded-[7px] cursor-pointer bg-raised shadow-[inset_0_0_0_1px_var(--color-tree-line)]"
                            } else {
                                "machine-folder flex items-center gap-2 px-2.5 py-1.5 rounded-[7px] cursor-pointer hover:bg-raised"
                            };
                            rsx! {
                                div { key: "{f.path}", class: "{cls}",
                                    onclick: move |_| on_pick.call(p.clone()),
                                    span { class: "text-blue", FolderIcon {} }
                                    span { class: "text-fg whitespace-nowrap", "{crate::safeshare::name(&f.path, &f.name, false)}" }
                                    span { class: "font-mono text-faint text-[11px] truncate min-w-0", "{f.display}" }
                                    if let Some(b) = &f.branch {
                                        span { class: "ml-auto shrink-0 inline-flex items-center gap-1 text-faint text-[11.5px]", BranchIcon { size: 12 } "{b}" }
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                // The path box: type or paste a path; the browser follows it (and masks folders live when `file-browser-favorites` is ON).
                div { class: "flex items-center gap-2",
                    input {
                        class: "path-box flex-1 min-w-0 h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg font-mono text-[12px] outline-none focus:border-blue",
                        placeholder: "~/path/to/a/folder",
                        value: "{typed}",
                        oninput: move |e| {
                            let v = e.value();
                            typed.set(v.clone());
                            from_typing.set(true);
                            sync_typed_on_next_listing.set(false);
                            cursor.set(None);
                            if improved {
                                pick_when_listed.set(None);
                            }
                            if !v.trim().is_empty() {
                                filter.set(String::new());
                                if !fav_on || should_list_dirs_on_type(&v, dirs.peek().as_ref()) {
                                    send_list_dirs(Some(v), hidden());
                                }
                            }
                        },
                        onkeydown: {
                            let here = here.clone();
                            let shown_keys = shown.clone();
                            let mask_keys = active_mask.clone();
                            move |e: KeyboardEvent| match e.key() {
                                Key::ArrowDown if fav_on => {
                                    e.prevent_default();
                                    let len = shown_keys.len();
                                    if len > 0 {
                                        cursor.set(Some(cursor().map(|c| (c + 1).min(len - 1)).unwrap_or(0)));
                                    }
                                }
                                Key::ArrowUp if fav_on => {
                                    e.prevent_default();
                                    cursor.set(match cursor() {
                                        Some(0) | None => None,
                                        Some(c) => Some(c - 1),
                                    });
                                }
                                Key::Enter => {
                                    e.prevent_default();
                                    let t = typed().trim().to_owned();
                                    let l = dirs.peek().clone();
                                    if fav_on {
                                        if let Some(target) = cursor().and_then(|i| shown_keys.get(i)).filter(|d| d.readable && !d.protected).map(|d| d.path.clone()) {
                                            go(target);
                                            return;
                                        }
                                    }
                                    match l {
                                        Some(l) if listing_is(&l, &t) => {
                                            if can_pick_listing(&l) {
                                                on_pick.call(l.real);
                                            }
                                        }
                                        Some(ref cur_l) if fav_on && mask_keys.is_some() && is_single_segment_mask(&t, cur_l) => {
                                            if let Some(frag) = mask_keys.as_deref() {
                                                if let Some(target) = enter_masked_target(&shown_keys, frag, None) {
                                                    go(target);
                                                    return;
                                                }
                                            }
                                            if !t.is_empty() && should_list_dirs_on_type(&t, Some(cur_l)) {
                                                send_list_dirs(Some(t), hidden());
                                            }
                                        }
                                        // Not listed yet (including multi-segment pasted paths): ask the host and pick once listed.
                                        _ if !t.is_empty() => {
                                            pick_when_listed.set(Some(t.clone()));
                                            send_list_dirs(Some(t), hidden());
                                        }
                                        _ => if can_pick_here && !here.is_empty() { on_pick.call(here.clone()) },
                                    }
                                }
                                _ => {}
                            }
                        },
                    }
                    if fav_on && active_mask.is_some() {
                        span { class: "mask-count-pill shrink-0 px-2 py-1 rounded-[7px] bg-raised border border-line2 text-[11px] text-blue font-medium whitespace-nowrap",
                            "{shown.len()} of {total_visible_dirs} folders"
                        }
                    }
                }
                // The breadcrumb, nav actions, new-folder trigger, and hidden toggle.
                div { class: "flex items-center gap-1 min-w-0",
                    if improved {
                        button {
                            class: "dir-up h-6 w-6 shrink-0 grid place-items-center rounded border border-line2 bg-bg text-muted hover:text-fg hover:border-blue/60 text-[12px] cursor-pointer disabled:opacity-40 disabled:cursor-default",
                            r#type: "button",
                            title: "Up to parent folder",
                            disabled: parent.is_none(),
                            onclick: {
                                let parent = parent.clone();
                                move |_| if let Some(p) = parent.clone() { go(p); }
                            },
                            "↑"
                        }
                        button {
                            class: "dir-home h-6 px-1.5 shrink-0 grid place-items-center rounded border border-line2 bg-bg text-muted hover:text-fg hover:border-blue/60 font-mono text-[11.5px] cursor-pointer",
                            r#type: "button",
                            title: "Go to home folder",
                            onclick: move |_| {
                                from_typing.set(false);
                                sync_typed_on_next_listing.set(true);
                                pick_when_listed.set(None);
                                filter.set(String::new());
                                cursor.set(None);
                                clear_create_ui();
                                send_list_dirs(None, hidden());
                            },
                            "~"
                        }
                        button {
                            class: "dir-refresh h-6 w-6 shrink-0 grid place-items-center rounded border border-line2 bg-bg text-muted hover:text-fg hover:border-blue/60 text-[12px] cursor-pointer",
                            r#type: "button",
                            title: "Refresh folder",
                            onclick: move |_| {
                                let p = dirs.peek().as_ref().map(|l| l.path.clone());
                                send_list_dirs(p, hidden());
                            },
                            "↻"
                        }
                    }
                    div { class: "crumbs flex items-center gap-0.5 min-w-0 overflow-hidden whitespace-nowrap text-[12px]",
                        if let Some(l) = &listing {
                            for (i, (name, path)) in crumbs(l).iter().enumerate() {
                                {
                                    let last = path == &l.path;
                                    let ellipsis = name == "…";
                                    let p = path.clone();
                                    let tip = if improved && !ellipsis { path.clone() } else { String::new() };
                                    rsx! {
                                        span { key: "c{i}", class: "inline-flex items-center gap-0.5",
                                        if i > 0 && !(i == 1 && l.crumbs.first().is_some_and(|c| c.0 == "/") && !l.display.starts_with('~')) { span { class: "text-ghost", "/" } }
                                        span {
                                            class: if last { "crumb px-1 rounded text-fg-strong font-semibold" } else { "crumb px-1 rounded text-muted cursor-pointer hover:text-fg hover:bg-raised" },
                                            "data-path": "{path}",
                                            title: "{tip}",
                                            onclick: move |_| if !last && !ellipsis { go(p.clone()) },
                                            "{crate::safeshare::name(&path, &name, false)}"
                                        }
                                        }
                                    }
                                }
                            }
                            if let Some(b) = &l.branch {
                                span { class: "ml-1.5 inline-flex items-center gap-1 text-muted text-[11.5px]", BranchIcon { size: 12 } "{b}" }
                            }
                        }
                    }
                    if fav_on && !ss_on {
                        button {
                            class: if is_pinned {
                                "fav-star-btn ml-auto shrink-0 h-6 w-6 grid place-items-center rounded border border-yellow/50 bg-yellow/10 text-yellow hover:border-yellow text-[13px] cursor-pointer disabled:opacity-40 disabled:cursor-default"
                            } else {
                                "fav-star-btn ml-auto shrink-0 h-6 w-6 grid place-items-center rounded border border-line2 bg-bg text-muted hover:text-yellow hover:border-yellow/50 text-[13px] cursor-pointer disabled:opacity-40 disabled:cursor-default"
                            },
                            r#type: "button",
                            "data-pinned": if is_pinned { "yes" } else { "no" },
                            title: if is_pinned { "Remove folder from Favorites" } else { "Pin folder to Favorites" },
                            disabled: !can_pin_here,
                            onclick: {
                                let cur_key = current_fav_key.clone();
                                let cur_favs = raw_favs.clone();
                                move |_| {
                                    let Some(k) = cur_key.clone() else { return };
                                    let mut next: Vec<String> = cur_favs.iter().map(|p| normalize_fav_path(p)).collect();
                                    if let Some(pos) = next.iter().position(|p| p == &k) {
                                        next.remove(pos);
                                    } else {
                                        next.push(k);
                                    }
                                    save_favorites(next);
                                }
                            },
                            if is_pinned { "★" } else { "☆" }
                        }
                    }
                    if improved && !ss_on {
                        button {
                            class: if fav_on {
                                "new-folder-btn ml-1 shrink-0 h-6 px-2 rounded border border-line2 bg-bg text-blue hover:border-blue text-[11.5px] font-medium cursor-pointer disabled:opacity-40 disabled:cursor-default"
                            } else {
                                "new-folder-btn ml-auto shrink-0 h-6 px-2 rounded border border-line2 bg-bg text-blue hover:border-blue text-[11.5px] font-medium cursor-pointer disabled:opacity-40 disabled:cursor-default"
                            },
                            r#type: "button",
                            title: "Create a new folder here",
                            disabled: !can_create_here,
                            onclick: move |_| {
                                if let Some(mut ctx) = create_ctx {
                                    ctx.error.set(None);
                                }
                                local_create_err.set(None);
                                new_name.set(String::new());
                                creating.set(true);
                            },
                            "+ New folder"
                        }
                    }
                    label { class: if improved && !ss_on { "hidden-toggle ml-1.5 shrink-0 flex items-center gap-1.5 text-muted text-[11.5px] cursor-pointer select-none" } else { "hidden-toggle ml-auto shrink-0 flex items-center gap-1.5 text-muted text-[11.5px] cursor-pointer select-none" },
                        input { r#type: "checkbox", class: "accent-blue", checked: hidden(),
                            onchange: move |e| {
                                let on = e.checked();
                                hidden.set(on);
                                if improved {
                                    save_folder_hidden(on);
                                }
                                cursor.set(None);
                                if let Some(l) = dirs.peek().as_ref() {
                                    send_list_dirs(Some(l.path.clone()), on);
                                }
                            },
                        }
                        {
                            let k = listing.as_ref().map(|l| l.hidden_count).unwrap_or(0);
                            if improved {
                                if k > 0 && !hidden() { format!("Show hidden ({k})") } else { "Show hidden".to_owned() }
                            } else if k > 0 && !hidden() {
                                format!("hidden ({k})")
                            } else {
                                "hidden".to_owned()
                            }
                        }
                    }
                }
                if improved && !fav_on && !ss_on && !creating() {
                    if let Some((tail, disp)) = listing.as_ref().and_then(|l| l.missing_tail.as_ref().map(|t| (t.clone(), l.display.clone()))) {
                        div { class: "missing-path-banner flex items-center gap-2 px-2.5 py-1.5 rounded-[7px] border border-blue/40 bg-raised text-[12px]",
                            span { class: "text-fg-dim truncate", "Folder \"{tail}\" doesn't exist in {disp}" }
                            button {
                                class: "missing-path-create ml-auto shrink-0 h-6 px-2.5 rounded bg-blue text-bg font-semibold text-[11.5px] cursor-pointer disabled:opacity-50",
                                r#type: "button",
                                disabled: create_busy,
                                onclick: {
                                    let tail = tail.clone();
                                    let mut submit = submit_create.clone();
                                    move |_| submit(tail.clone())
                                },
                                "Create \"{tail}\""
                            }
                        }
                    }
                }
                if fav_on && !fav_chips.is_empty() {
                    div { class: "fav-strip flex flex-col gap-1",
                        span { class: "text-faint text-[10px] font-bold tracking-[.12em] uppercase pl-0.5", "Favorites" }
                        div { class: "fav-chips flex flex-wrap gap-1.5", style: "max-height: 88px; overflow-y: auto;",
                            for (fp, flabel) in fav_chips.iter().cloned() {
                                {
                                    let nav_path = fp.clone();
                                    let unpin_path = fp.clone();
                                    let cur_favs = raw_favs.clone();
                                    let active_here = current_fav_key.as_deref() == Some(normalize_fav_path(&fp).as_str());
                                    let chip_cls = if active_here {
                                        "fav-chip inline-flex items-center gap-1 h-6 max-w-[220px] px-2 rounded-full border border-blue/60 bg-blue/15 text-fg-strong text-[11.5px] cursor-pointer"
                                    } else {
                                        "fav-chip inline-flex items-center gap-1 h-6 max-w-[220px] px-2 rounded-full border border-line2 bg-raised text-fg hover:border-blue/60 text-[11.5px] cursor-pointer"
                                    };
                                    rsx! {
                                        div { key: "fav-{fp}", class: "{chip_cls}", "data-path": "{fp}", title: "{crate::safeshare::path(&fp, false)}",
                                            onclick: move |_| go(nav_path.clone()),
                                            span { class: "text-yellow text-[11px] shrink-0", "★" }
                                            span { class: "truncate", "{crate::safeshare::name(&fp, &flabel, false)}" }
                                            if !ss_on {
                                                button {
                                                    class: "fav-unpin ml-0.5 shrink-0 text-muted hover:text-fg text-[12px] leading-none cursor-pointer",
                                                    r#type: "button",
                                                    title: "Remove from Favorites",
                                                    onclick: move |e: MouseEvent| {
                                                        e.stop_propagation();
                                                        let norm_rm = normalize_fav_path(&unpin_path);
                                                        let next: Vec<String> = cur_favs
                                                            .iter()
                                                            .map(|p| normalize_fav_path(p))
                                                            .filter(|p| p != &norm_rm)
                                                            .collect();
                                                        save_favorites(next);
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
                // The filter, which also takes the keys.
                input {
                    class: "dir-filter h-[30px] px-2.5 rounded-[7px] border border-line2 bg-bg text-fg text-[12.5px] outline-none focus:border-blue",
                    placeholder: "Filter folders · ↑ ↓ choose · Enter go in · Backspace up",
                    onmounted: move |e| async move { let _ = e.set_focus(true).await; },
                    value: "{filter}",
                    oninput: move |e| {
                        // Lock-In #6: typing into `.dir-filter` while a typing mask is active syncs `.path-box`
                        // back to `listing.display` so both controls stay single-source-of-truth.
                        if fav_on && active_mask.is_some() {
                            if let Some(l) = dirs.peek().as_ref() {
                                typed.set(l.display.clone());
                                from_typing.set(false);
                            }
                        }
                        filter.set(e.value());
                        cursor.set(None);
                    },
                    onkeydown: on_keys,
                }
                div { class: "dir-list h-[300px] overflow-y-auto rounded-[9px] border border-line bg-bg py-1",
                    if improved && creating() {
                        div { class: "new-folder-row mx-1.5 my-1 p-2 rounded-[7px] border border-blue/60 bg-raised flex flex-col gap-1.5",
                            div { class: "flex items-center gap-1.5",
                                input {
                                    class: "new-folder-input flex-1 min-w-0 h-7 px-2 rounded border border-line2 bg-bg text-fg text-[12.5px] outline-none focus:border-blue",
                                    placeholder: "New folder name",
                                    value: "{new_name}",
                                    onmounted: move |e| async move { let _ = e.set_focus(true).await; },
                                    oninput: move |e| {
                                        new_name.set(e.value());
                                        local_create_err.set(None);
                                        if let Some(mut ctx) = create_ctx {
                                            ctx.error.set(None);
                                        }
                                    },
                                    onkeydown: {
                                        let mut submit = submit_create.clone();
                                        move |e: KeyboardEvent| match e.key() {
                                            Key::Enter => {
                                                e.prevent_default();
                                                e.stop_propagation();
                                                if !create_busy {
                                                    submit(new_name.peek().clone());
                                                }
                                            }
                                            Key::Escape => {
                                                e.prevent_default();
                                                e.stop_propagation();
                                                clear_create_ui();
                                                focus_dir_filter();
                                            }
                                            _ => {}
                                        }
                                    },
                                }
                                button {
                                    class: "new-folder-submit h-7 px-2.5 rounded bg-blue text-bg font-semibold text-[12px] cursor-pointer disabled:opacity-50",
                                    r#type: "button",
                                    disabled: create_busy,
                                    onclick: {
                                        let mut submit = submit_create.clone();
                                        move |_| submit(new_name.peek().clone())
                                    },
                                    if create_busy { "Creating…" } else { "Create" }
                                }
                                button {
                                    class: "new-folder-cancel h-7 px-2 rounded border border-line2 bg-card text-muted hover:text-fg text-[12px] cursor-pointer",
                                    r#type: "button",
                                    onclick: move |_| {
                                        clear_create_ui();
                                        focus_dir_filter();
                                    },
                                    "Cancel"
                                }
                            }
                            if let Some(err) = create_err_text.clone() {
                                div { class: "new-folder-error text-red text-[11.5px]", "{err}" }
                            }
                        }
                    } else if improved {
                        if let Some(err) = create_err_text.clone() {
                            div { class: "new-folder-error mx-2 my-1 px-2 py-1 rounded border border-red/40 bg-red/10 text-red text-[11.5px]", "{err}" }
                        }
                    }
                    match &listing {
                        None => rsx! { div { class: "px-3 py-2 text-faint text-[12px]", "Listing…" } },
                        Some(l) if l.error.is_some() => rsx! {
                            div { class: "dir-error px-3 py-2 text-yellow text-[12px]", "{l.error.clone().unwrap_or_default()}" }
                        },
                        Some(l) if shown.is_empty() => rsx! {
                            if fav_on && active_mask.is_some() {
                                {
                                    let frag = active_mask.clone().unwrap_or_default();
                                    rsx! {
                                        div { class: "dir-empty-mask px-3 py-2 text-faint text-[12px]",
                                            "No folders matching \"{frag}\" in {l.display}"
                                        }
                                    }
                                }
                            } else if improved && filter().is_empty() && l.hidden_count > 0 && !hidden() {
                                div { class: "dir-empty-hidden px-3 py-2 flex items-center gap-2 text-faint text-[12px]",
                                    span { "No visible folders here ({l.hidden_count} hidden)" }
                                    button {
                                        class: "show-hidden-empty px-2 py-0.5 rounded border border-line2 bg-raised text-blue hover:border-blue text-[11.5px] cursor-pointer",
                                        r#type: "button",
                                        onclick: {
                                            let path = l.path.clone();
                                            move |_| {
                                                hidden.set(true);
                                                save_folder_hidden(true);
                                                cursor.set(None);
                                                send_list_dirs(Some(path.clone()), true);
                                            }
                                        },
                                        "Show hidden"
                                    }
                                }
                            } else {
                                div { class: "px-3 py-2 text-faint text-[12px]", if filter().is_empty() { "No folders here" } else { "No folder matches" } }
                            }
                        },
                        Some(_) => rsx! {
                            for (i, d) in shown.iter().enumerate() {
                                {
                                    let on = cursor() == Some(i);
                                    let p = d.path.clone();
                                    let readable = d.readable;
                                    let protected = improved && d.protected;
                                    let base = "dir-row flex items-center gap-2 mx-1 px-2.5 py-[5px] rounded-[7px] text-[12.5px]";
                                    let cls = match (on, readable && !protected) {
                                        (_, false) => format!("{base} text-ghost cursor-not-allowed"),
                                        (true, true) => format!("{base} bg-raised shadow-[inset_0_0_0_1px_var(--color-tree-line)] text-fg-strong cursor-pointer"),
                                        (false, true) => format!("{base} text-fg cursor-pointer hover:bg-raised"),
                                    };
                                    rsx! {
                                        div { key: "{d.path}", class: "{cls}", "data-name": "{d.name}",
                                            "data-cursor": if on { "yes" } else { "no" },
                                            "data-protected": if protected { "yes" } else { "no" },
                                            onclick: move |_| if readable && !protected { go(p.clone()) },
                                            span { class: if d.git { "text-blue" } else { "text-muted" }, FolderIcon {} }
                                            {
                                                let (pre, mid, post) = if fav_on && !highlight_needle.is_empty() {
                                                    highlight_parts(&d.name, &highlight_needle)
                                                } else {
                                                    (d.name.clone(), String::new(), String::new())
                                                };
                                                rsx! {
                                                    span { class: if d.hidden { "truncate opacity-70" } else { "truncate" },
                                                        "{pre}"
                                                        if !mid.is_empty() {
                                                            span { class: "mask-hl text-blue font-semibold bg-blue/15 rounded-[3px] px-px", "{mid}" }
                                                        }
                                                        "{post}"
                                                    }
                                                }
                                            }
                                            if d.git {
                                                span { class: "git-mark ml-auto shrink-0 inline-flex items-center gap-1 text-muted text-[11.5px]",
                                                    BranchIcon { size: 12 }
                                                    {d.branch.clone().unwrap_or_else(|| "git".into())}
                                                }
                                            }
                                            if protected {
                                                span { class: "dir-protected ml-auto shrink-0 text-[11px] px-1.5 py-px rounded border border-yellow/50 bg-yellow/10 text-yellow",
                                                    title: "Protected credential or system-key folder",
                                                    "Protected"
                                                }
                                            } else if !readable {
                                                span { class: "ml-auto shrink-0 text-[11px]", "can't open" }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                    }
                }
                if improved && for_disk_grant {
                    if let Some(reason) = listing.as_ref().and_then(|l| l.disk_grant_blocked.as_ref()) {
                        div { class: "disk-grant-note text-yellow text-[11.5px] leading-snug", "{reason}" }
                    }
                }
                div { class: "flex items-center gap-3",
                    span { class: "text-faint text-[11.5px] whitespace-nowrap",
                        span { class: "kbd", "↑ ↓" } " choose · " span { class: "kbd", "Enter" } " go in · " span { class: "kbd", "Backspace" } " up"
                    }
                    button {
                        class: "use-folder ml-auto h-[30px] inline-flex items-center gap-2 px-3.5 rounded-lg bg-blue text-bg font-semibold text-[12.5px] cursor-pointer disabled:bg-line disabled:text-faint disabled:cursor-default",
                        disabled: !can_pick_here,
                        onclick: {
                            let here = here.clone();
                            move |_| if can_pick_here { on_pick.call(here.clone()) }
                        },
                        "Use this folder"
                        span { class: if !can_pick_here { "kbd" } else { "kbd kbd-on-blue" }, "Ctrl Enter" }
                    }
                }
            }
        }
    }
}

/// The breadcrumb as shown: `~` for home and below, and at most nine parts (`…` for the middle).
fn crumbs(l: &DirListing) -> Vec<(String, String)> {
    let mut c = l.crumbs.clone();
    if let Some(rest) = l.display.strip_prefix('~') {
        let tail = rest.split('/').filter(|p| !p.is_empty()).count();
        if c.len() > tail {
            let home = c.len() - 1 - tail;
            let home_path = c[home].1.clone();
            c = std::iter::once(("~".to_owned(), home_path)).chain(c.into_iter().skip(home + 1)).collect();
        }
    }
    if c.len() > 9 {
        let first = c[0].clone();
        let end = c.split_off(c.len() - 7);
        c = vec![first, ("…".to_owned(), String::new())];
        c.extend(end);
    }
    c
}

/// Unicode-safe case-insensitive prefix strip (never slices by byte offsets from `to_lowercase`).
fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let mut si = s.char_indices();
    for pc in prefix.chars() {
        let (_, sc) = si.next()?;
        if sc.to_lowercase().ne(pc.to_lowercase()) {
            return None;
        }
    }
    let next_byte = si.next().map(|(i, _)| i).unwrap_or(s.len());
    Some(&s[next_byte..])
}

/// Whether a listing is the folder typed (matching display, path, or canonical real path, a trailing `/` aside).
fn listing_is(l: &wire::DirListing, t: &str) -> bool {
    let t = t.trim();
    if t.is_empty() || l.error.is_some() {
        return false;
    }
    fn norm(s: &str) -> &str {
        if s == "/" { "/" } else { s.trim_end_matches('/') }
    }
    let tn = norm(t);
    [l.display.as_str(), l.path.as_str(), l.real.as_str()]
        .iter()
        .filter(|p| !p.is_empty())
        .any(|p| norm(p) == tn)
}

/// True when `typed` is bare filter text (no leading `/`, `~`, or `.`) that should filter the current
/// folder listing in place rather than triggering a host `ListDirs` jump to `/`.
pub(crate) fn is_bare_filter_text(typed: &str) -> bool {
    let t = typed.trim();
    !t.is_empty() && !t.starts_with('/') && !t.starts_with('~') && !t.starts_with('.')
}

/// Whether typing `typed` into `.path-box` should query the host (`ListDirs`), or stay in the current
/// folder listing and filter live (bare text, `~app`, or missing `/` directly after the current prefix).
pub(crate) fn should_list_dirs_on_type(typed: &str, listing: Option<&wire::DirListing>) -> bool {
    let t = typed.trim();
    if t.is_empty() || is_bare_filter_text(t) {
        return false;
    }
    if t.starts_with('~') && t.len() > 1 && !t.starts_with("~/") {
        return false;
    }
    if let Some(l) = listing
        && l.error.is_none()
    {
        for prefix in [l.display.as_str(), l.path.as_str(), l.real.as_str()] {
            if prefix.is_empty() || prefix == "/" {
                continue;
            }
            let clean = prefix.trim_end_matches('/');
            if let Some(after) = strip_prefix_ci(t, clean)
                && !after.is_empty()
                && !after.starts_with('/')
            {
                return false;
            }
        }
    }
    true
}

/// Extract the child-path tail after matching `listing.{display,path,real}` (case-insensitively,
/// with or without a separating `/`) or for bare filter text.
fn path_tail_for_listing<'a>(typed: &'a str, listing: &wire::DirListing) -> Option<&'a str> {
    let t = typed.trim();
    if t.is_empty() || t.ends_with('/') || listing_is(listing, t) || listing.error.is_some() {
        return None;
    }
    if is_bare_filter_text(t) {
        return Some(t);
    }
    for prefix in [listing.display.as_str(), listing.path.as_str(), listing.real.as_str()] {
        if prefix.is_empty() {
            continue;
        }
        let rest = if prefix == "/" {
            t.strip_prefix('/')
        } else {
            let clean = prefix.trim_end_matches('/');
            strip_prefix_ci(t, clean).map(|after| after.strip_prefix('/').unwrap_or(after))
        };
        if let Some(rest) = rest
            && !rest.is_empty()
        {
            return Some(rest);
        }
    }
    None
}

/// Whether the folder browser's path box has the keyboard focus.
fn path_box_focused() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.active_element())
        .is_some_and(|a| a.class_list().contains("path-box"))
}

/// Normalize a favorite folder path by trimming whitespace and stripping trailing slashes (keeping `"/"`).
pub(crate) fn normalize_fav_path(path: &str) -> String {
    let t = path.trim();
    if t == "/" {
        "/".to_owned()
    } else {
        let s = t.trim_end_matches('/');
        if s.is_empty() && t.starts_with('/') { "/".to_owned() } else { s.to_owned() }
    }
}

/// Compute chip labels for visible favorites, disambiguating duplicate basenames (case-insensitive)
/// as `"{base} · {parent_base}"` (e.g. `api · service-alpha` / `api · service-beta`).
pub(crate) fn favorite_chip_labels(paths: &[String]) -> Vec<(String, String)> {
    let parts: Vec<(&str, &str)> = paths
        .iter()
        .map(|p| {
            let trimmed = p.trim_end_matches('/');
            let base = trimmed.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(p.as_str());
            let parent = trimmed
                .rsplit_once('/')
                .map(|(dir, _)| dir.rsplit('/').next().unwrap_or(""))
                .unwrap_or("");
            (base, parent)
        })
        .collect();
    let mut counts = std::collections::HashMap::<String, usize>::new();
    for (base, _) in &parts {
        *counts.entry(base.to_lowercase()).or_insert(0) += 1;
    }
    paths
        .iter()
        .zip(parts)
        .map(|(p, (base, parent))| {
            let label = if counts.get(&base.to_lowercase()).copied().unwrap_or(0) > 1 && !parent.is_empty() {
                format!("{base} · {parent}")
            } else {
                base.to_owned()
            };
            (p.clone(), label)
        })
        .collect()
}

/// Pure client-side typing-mask extraction:
/// - Trailing `/` (e.g. `~/work/apps/` or `/`) -> `None` (show all children unfiltered).
/// - Exact existing directory (`listing_is(listing, typed)`) -> `None`.
/// - Bare filter text (`app` — no leading `/`, `~`, `.`) -> `Some("app")` against current folder.
/// - Root `/` prefix (`listing.path == "/"`, `typed == "/us"`) -> `Some("us")`.
/// - Case-insensitive `listing.{display,path,real}` prefix (with or without separating `/`, e.g.
///   `~/work/apps/PIO`, `/srv/volumes/alice/work/pio`, `~app`, `~/workapp`) -> first segment.
/// - Non-matching prefix (stale listing during async `ListDirs`) -> `None`.
pub(crate) fn typing_mask_fragment(typed: &str, listing: &wire::DirListing) -> Option<String> {
    let rest = path_tail_for_listing(typed, listing)?;
    let seg = rest.split('/').next().unwrap_or("").trim();
    (!seg.is_empty()).then(|| seg.to_owned())
}

/// True when `typed` is a single child segment directly under `listing` (no deeper `/`), so
/// pressing Enter should enter the unique masked child rather than wait to pick a deeper pasted path.
pub(crate) fn is_single_segment_mask(typed: &str, listing: &wire::DirListing) -> bool {
    path_tail_for_listing(typed, listing).is_some_and(|rest| !rest.is_empty() && !rest.contains('/'))
}

/// Filter and rank directories case-insensitively: prefix matches rank strictly ahead of mid-word
/// substring matches while preserving existing server order within each tier (Lock-In #6).
pub(crate) fn filter_and_rank_dirs(
    dirs: &[wire::DirEntry],
    mask: Option<&str>,
    dir_filter: &str,
) -> Vec<wire::DirEntry> {
    let mask_l = mask.map(|m| m.trim().to_lowercase()).filter(|m| !m.is_empty());
    let filt_l = {
        let f = dir_filter.trim().to_lowercase();
        (!f.is_empty()).then_some(f)
    };
    if mask_l.is_none() && filt_l.is_none() {
        return dirs.to_vec();
    }
    let primary = mask_l.as_deref().or(filt_l.as_deref()).unwrap_or("");
    let mut prefix_hits = Vec::new();
    let mut substr_hits = Vec::new();
    for d in dirs {
        let nl = d.name.to_lowercase();
        let ok_mask = mask_l.as_deref().is_none_or(|m| nl.contains(m));
        let ok_filt = filt_l.as_deref().is_none_or(|f| nl.contains(f));
        if ok_mask && ok_filt {
            if nl.starts_with(primary) {
                prefix_hits.push(d.clone());
            } else {
                substr_hits.push(d.clone());
            }
        }
    }
    prefix_hits.extend(substr_hits);
    prefix_hits
}

/// Choose the folder to enter on `Enter` in `.path-box` while masked (Lock-In #6):
/// 1) Highlighted readable non-protected row (`cursor == Some(i)`),
/// 2) Exact case-sensitive readable non-protected match,
/// 3) Unique (`len == 1`) exact case-insensitive readable non-protected match (never arbitrary on Linux `Foo`/`foo`),
/// 4) Unique (`len == 1`) readable non-protected filtered match.
pub(crate) fn enter_masked_target(
    shown: &[wire::DirEntry],
    mask: &str,
    cursor: Option<usize>,
) -> Option<String> {
    let ok = |d: &&wire::DirEntry| d.readable && !d.protected;
    if let Some(d) = cursor.and_then(|i| shown.get(i)).filter(|d| d.readable && !d.protected) {
        return Some(d.path.clone());
    }
    if let Some(d) = shown.iter().find(|d| ok(d) && d.name == mask) {
        return Some(d.path.clone());
    }
    let mask_l = mask.to_lowercase();
    let ci_exact: Vec<&wire::DirEntry> = shown.iter().filter(|d| ok(d) && d.name.to_lowercase() == mask_l).collect();
    if ci_exact.len() == 1 {
        return Some(ci_exact[0].path.clone());
    }
    if ci_exact.len() > 1 {
        return None;
    }
    let openable: Vec<&wire::DirEntry> = shown.iter().filter(|d| ok(d)).collect();
    if openable.len() == 1 {
        return Some(openable[0].path.clone());
    }
    None
}

/// Unicode-safe case-insensitive match highlighting (Lock-In #7): never slices `name` with byte
/// offsets computed on `name.to_lowercase()`, so multi-byte / expanding case-fold characters (e.g.
/// Turkish `İ`, German `ß`, emoji) can never panic in WASM.
pub(crate) fn highlight_parts(name: &str, query: &str) -> (String, String, String) {
    let q = query.trim();
    if q.is_empty() || name.is_empty() {
        return (name.to_owned(), String::new(), String::new());
    }
    let q_chars: Vec<String> = q.chars().map(|c| c.to_lowercase().to_string()).collect();
    let n_chars: Vec<(usize, char, String)> = name
        .char_indices()
        .map(|(i, c)| (i, c, c.to_lowercase().to_string()))
        .collect();
    if q_chars.len() <= n_chars.len() {
        for start in 0..=(n_chars.len() - q_chars.len()) {
            let matched = q_chars
                .iter()
                .enumerate()
                .all(|(k, qc)| n_chars[start + k].2 == *qc);
            if matched {
                let start_byte = n_chars[start].0;
                let end_idx = start + q_chars.len();
                let end_byte = if end_idx < n_chars.len() { n_chars[end_idx].0 } else { name.len() };
                return (
                    name[..start_byte].to_owned(),
                    name[start_byte..end_byte].to_owned(),
                    name[end_byte..].to_owned(),
                );
            }
        }
    }
    (name.to_owned(), String::new(), String::new())
}

#[cfg(test)]
mod folder_favorites_tests {
    use super::*;

    fn mk_listing(path: &str, display: &str) -> wire::DirListing {
        wire::DirListing {
            path: path.into(),
            real: path.into(),
            display: display.into(),
            crumbs: vec![],
            parent: None,
            git: false,
            branch: None,
            dirs: vec![],
            hidden_count: 0,
            error: None,
            missing_tail: None,
            protected_reason: None,
            disk_grant_blocked: None,
        }
    }

    fn mk_dir(name: &str, readable: bool, protected: bool) -> wire::DirEntry {
        wire::DirEntry {
            name: name.into(),
            path: format!("/proj/{name}"),
            git: false,
            branch: None,
            readable,
            hidden: false,
            protected,
        }
    }

    #[test]
    fn typing_mask_handles_root_trailing_slash_nested_and_stale_prefix() {
        let root = mk_listing("/", "/");
        assert_eq!(typing_mask_fragment("/", &root), None);
        assert_eq!(typing_mask_fragment("/us", &root), Some("us".into()));
        assert_eq!(typing_mask_fragment("/usr/local", &root), Some("usr".into()));

        let proto = mk_listing("/home/u/work/apps", "~/work/apps");
        assert_eq!(typing_mask_fragment("~/work/apps/", &proto), None);
        assert_eq!(typing_mask_fragment("~/work/apps", &proto), None);
        assert_eq!(typing_mask_fragment("~/work/apps/PIO", &proto), Some("PIO".into()));
        assert_eq!(typing_mask_fragment("~/work/apps/nope/deep", &proto), Some("nope".into()));
        assert_eq!(typing_mask_fragment("/home/u/work/apps/mc", &proto), Some("mc".into()));
        // Stale listing while navigating elsewhere: never masks unrelated directory.
        assert_eq!(typing_mask_fragment("/var/log/sy", &proto), None);
        // Single-segment mask triggers Enter-into-child, whereas deeper pasted multi-segment paths wait to pick.
        assert!(is_single_segment_mask("~/work/apps/PIO", &proto));
        assert!(!is_single_segment_mask("~/work/apps/nope/deep", &proto));
        assert!(is_single_segment_mask("/us", &root));
        assert!(!is_single_segment_mask("/usr/local", &root));
    }

    #[test]
    fn typing_mask_handles_symlink_real_path_bare_names_no_slash_tail_and_case_insensitive_prefix() {
        let mut sym = mk_listing("/home/u/work", "~/work");
        sym.real = "/mnt/vol/u/work".into();

        // Symlink canonical real path matches both exact listing_is and child masking.
        assert!(listing_is(&sym, "/mnt/vol/u/work"));
        assert!(listing_is(&sym, "/mnt/vol/u/work/"));
        assert_eq!(typing_mask_fragment("/mnt/vol/u/work/app", &sym), Some("app".into()));
        assert!(is_single_segment_mask("/mnt/vol/u/work/app", &sym));

        // Case-insensitive prefix matching on display, path, and real.
        assert_eq!(typing_mask_fragment("~/work/App", &sym), Some("App".into()));
        assert_eq!(typing_mask_fragment("/MNT/VOL/U/WORK/pio", &sym), Some("pio".into()));

        // Bare filter text masks current folder in place and does NOT trigger ListDirs jump to `/`.
        assert!(is_bare_filter_text("app"));
        assert!(!is_bare_filter_text("/app"));
        assert!(!is_bare_filter_text("~/app"));
        assert!(!is_bare_filter_text("./app"));
        assert!(!should_list_dirs_on_type("app", Some(&sym)));
        assert_eq!(typing_mask_fragment("app", &sym), Some("app".into()));
        assert!(is_single_segment_mask("app", &sym));

        // Missing `/` directly after current directory prefix (`~app` or `~/workapp`) filters in place.
        let home_l = mk_listing("/home/u", "~");
        assert!(!should_list_dirs_on_type("~app", Some(&home_l)));
        assert_eq!(typing_mask_fragment("~app", &home_l), Some("app".into()));
        assert!(is_single_segment_mask("~app", &home_l));
        assert!(!should_list_dirs_on_type("~/workapp", Some(&sym)));
        assert_eq!(typing_mask_fragment("~/workapp", &sym), Some("app".into()));
        assert!(is_single_segment_mask("~/workapp", &sym));

        // Explicit navigation paths still dispatch ListDirs normally.
        assert!(should_list_dirs_on_type("~/work/apps", Some(&sym)));
        assert!(should_list_dirs_on_type("~/wor", Some(&sym)));
        assert!(should_list_dirs_on_type("/var/log", Some(&sym)));
        assert!(should_list_dirs_on_type("~/work/", Some(&sym)));
    }

    #[test]
    fn filter_and_rank_puts_prefix_matches_first_and_respects_case_collision_rule() {
        let dirs = vec![
            mk_dir("my-pioneer-lab", true, false),
            mk_dir("pioneer-docs", true, false),
            mk_dir("pioneer-gateway", true, false),
            mk_dir("other", true, false),
        ];
        let ranked = filter_and_rank_dirs(&dirs, Some("PIO"), "");
        let names: Vec<&str> = ranked.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["pioneer-docs", "pioneer-gateway", "my-pioneer-lab"]);

        // Linux case-collision guard: `Foo` and `foo` -> typing `FOO` without cursor must NOT pick arbitrarily!
        let colliding = vec![mk_dir("Foo", true, false), mk_dir("foo", true, false)];
        assert_eq!(enter_masked_target(&colliding, "FOO", None), None);
        assert_eq!(enter_masked_target(&colliding, "Foo", None), Some("/proj/Foo".into()));
        assert_eq!(enter_masked_target(&colliding, "FOO", Some(1)), Some("/proj/foo".into()));

        // Unique readable match enters cleanly; protected match is never auto-entered.
        let one = vec![mk_dir("pioneer-chat", true, false)];
        assert_eq!(enter_masked_target(&one, "PIO", None), Some("/proj/pioneer-chat".into()));
        let prot = vec![mk_dir(".ssh", true, true)];
        assert_eq!(enter_masked_target(&prot, ".ssh", None), None);
    }

    #[test]
    fn highlight_parts_is_unicode_safe_and_never_panics() {
        assert_eq!(
            highlight_parts("pioneer-chat", "PIO"),
            ("".into(), "pio".into(), "neer-chat".into())
        );
        assert_eq!(
            highlight_parts("my-Pioneer-lab", "pioneer"),
            ("my-".into(), "Pioneer".into(), "-lab".into())
        );
        // Turkish dotted capital İ expands in UTF-8 length when lowercased — must NEVER panic!
        assert_eq!(
            highlight_parts("İzmir-proj", "proj"),
            ("İzmir-".into(), "proj".into(), "".into())
        );
        assert_eq!(
            highlight_parts("🚀-Alpha", "alpha"),
            ("🚀-".into(), "Alpha".into(), "".into())
        );
    }

    #[test]
    fn duplicate_favorite_basenames_disambiguate_with_parent() {
        let favs = vec![
            "/home/u/service-alpha/api".into(),
            "/home/u/service-beta/api".into(),
            "/home/u/Projects/pioneer-chat".into(),
        ];
        let labels = favorite_chip_labels(&favs);
        assert_eq!(
            labels,
            vec![
                ("/home/u/service-alpha/api".into(), "api · service-alpha".into()),
                ("/home/u/service-beta/api".into(), "api · service-beta".into()),
                ("/home/u/Projects/pioneer-chat".into(), "pioneer-chat".into()),
            ]
        );
    }
}
