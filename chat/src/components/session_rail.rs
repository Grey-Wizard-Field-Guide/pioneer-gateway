//! The left rail: sessions by folder (the folder with the newest work first, newest first inside
//! it), Recent (one list by age, Today / Yesterday / Earlier, each row naming its folder) or the
//! Archived view (a box with its count: search by name or folder, grouped by folder, newest archived
//! first); a filter on one agent's icon; each row with its agent's icon and state dot, sub-agents
//! nested under their session. A chat whose agent is not running is greyed with "shut down"; a click
//! on it offers Start or Archive. Each row has ⋯ (and right-click) with Rename, Shutdown, Archive,
//! and a double-click renames in place. The agents the host can start are listed below.

use dioxus::prelude::*;
use agent_client_protocol_schema::v1::SessionId;
use wire::{AgentKind, Availability, Registry, SessionEntry, SessionState, Sessions};

use super::{
    AgentIcon, BranchIcon, FolderIcon, WorkRing,
    chat_actions::{ActionMenu, Glyph, NameEdit, chat_items},
};
use crate::model::ChatIntent;

/// The local day number of a time, for Today / Yesterday.
fn local_day(t: i64) -> i64 {
    let off = js_sys::Date::new_0().get_timezone_offset() as i64 * 60;
    (t - off).div_euclid(86_400)
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Folders,
    Recent,
    Archived,
}

/// Which row's menu is open: the ⋯ menu, or a shut-down chat's Start / Archive.
#[derive(Clone, PartialEq)]
pub enum RowMenu {
    Actions(SessionId),
}

#[component]
pub fn SessionRail(
    registry: ReadSignal<Registry>,
    sessions: ReadSignal<Sessions>,
    selected: Option<SessionId>,
    /// The chat being renamed, and whether in this list (`true`) or the header.
    renaming: Signal<Option<(SessionId, bool)>>,
    /// Recent across the machine, as far as it has been paged in.
    recent: ReadSignal<Option<wire::RecentPage>>,
    /// The open tab's project folders; `None` (Everything) shows every chat.
    #[props(default)] scope: Option<Vec<String>>,
    /// The open tab's project name and tab id, for Recent's scope line (`None` in Everything).
    #[props(default)] scope_name: Option<String>,
    #[props(default)] scope_key: Option<String>,
    /// Every folder's settings (its place on the Folders list), and the machine's conversations in
    /// the listed folders.
    #[props(default)] folder_settings: Option<ReadSignal<wire::Folders>>,
    #[props(default)] folder_rows: Option<ReadSignal<Option<wire::RecentPage>>>,
    /// The open tab's project: its folders' clean-from times and the chats brought in.
    #[props(default)] project: Option<wire::Project>,
    /// "Get recent" on a folder: Recent opens narrowed to it; `None` when not narrowed.
    #[props(default)] recent_folder: Option<Signal<Option<String>>>,
    /// Its width in pixels; 276 when not given.
    #[props(default)] width: Option<f64>,
    /// True under `project-first-workspaces` when zero visible project tabs exist (zero projects
    /// or all projects hidden in Privacy mode): disables new-chat triggers and shows an empty Folders list.
    #[props(default)] no_project: bool,
    on_intent: EventHandler<ChatIntent>,
) -> Element {
    // Every repository's copies the page knows of: a copy's chats belong to its repository,
    // so a project holding the repository holds them too (your answer 2).
    let copies_ctx = try_use_context::<super::branch_menu::CopiesCtx>();
    let git_call = try_use_context::<super::widgets::GitCall>();
    let copy_answers: std::collections::HashMap<String, wire::RepoCopies> = copies_ctx.map(|c| c.answers.read().clone()).unwrap_or_default();
    let copy_roots = crate::copies::root_map(&copy_answers);
    let mut dragging = try_use_context::<super::PaneCtx>().map(|c| c.dragging);
    // The ages on the meta lines move on without anything else changing.
    let mut tick = use_signal(|| 0u32);
    use_future(move || async move {
        loop {
            crate::clock::sleep_ms(30_000).await;
            tick += 1;
        }
    });
    let _ = tick();
    let mut tab = use_signal(|| Tab::Folders);
    // Get recent opens Recent on that folder.
    let narrowed: Option<String> = recent_folder.and_then(|r| r());
    use_effect(use_reactive!(|narrowed| {
        if narrowed.is_some() {
            tab.set(Tab::Recent);
        }
    }));
    let dropdown_on = crate::agents::on(wire::devflags::AGENT_FILTER_DROPDOWN);
    let mut filter_kinds = use_signal(Vec::<AgentKind>::new);
    let mut agent_menu = use_signal(|| None::<(f64, f64)>);
    let mut search = use_signal(String::new);
    // Recent's own search (the host matches title, folder and agent). Terminal runs never show: the
    // host leaves them out.
    let mut recent_query = use_signal(String::new);
    let menu = use_signal(|| None::<RowMenu>);
    let machine_menu = use_signal(|| None::<String>);
    // In a project tab Recent shows the project's folders, unless widened to the whole machine for
    // this tab (remembered by this window). Everything is always the whole machine.
    let project_first = registry.read().dev_flags.on(wire::devflags::PROJECT_FIRST_WORKSPACES);
    let mut wide_tick = use_signal(|| 0u32);
    let _ = wide_tick();
    let wide_key = scope_key
        .as_ref()
        .map(|k| format!("agent-chat.recent.wide.{k}"))
        .or_else(|| project_first.then(|| "agent-chat.recent.wide.none".to_owned()));
    let wide = wide_key.as_deref().is_some_and(window_flag);
    let archived_wide_key = scope_key
        .as_ref()
        .map(|k| format!("agent-chat.archived.wide.{k}"))
        .or_else(|| project_first.then(|| "agent-chat.archived.wide.none".to_owned()));
    let archived_wide = project_first
        && (no_project || archived_wide_key.as_deref().is_some_and(window_flag));
    let req_folders: Option<Vec<String>> = match &narrowed {
        Some(f) => Some(vec![f.clone()]),
        None if wide => None,
        None if no_project => Some(vec![]),
        None => scope.clone(),
    };
    // Recent comes from the host, filtered there (folders, agent, search) so its
    // counts and paging are the view's own: asked for when the tab opens, when a filter changes,
    // and when this manager's list changes while it shows.
    use_effect(use_reactive!(|req_folders| {
        let _ = sessions.read();
        let query = recent_query();
        let kinds_now = filter_kinds();
        let kind = if kinds_now.len() == 1 { kinds_now.first().copied() } else { None };
        if tab() == Tab::Recent {
            on_intent.call(ChatIntent::LoadRecent { offset: 0, query, folders: req_folders.clone(), kind });
        }
    }));
    let page_folders = req_folders.clone();
    let now = crate::clock::now_secs();
    let list = sessions.read();
    let kinds: Vec<AgentKind> = {
        let mut k: Vec<AgentKind> = Vec::new();
        for a in registry.read().agents.iter() {
            if !k.contains(&a.kind) {
                k.push(a.kind);
            }
        }
        k
    };
    let archived_count = list.sessions.iter().filter(|s| s.archived_at.is_some() && !crate::safeshare::absent_entry(s)).count();
    let view = tab();
    let q = search().to_lowercase();
    let selected_kinds = filter_kinds();
    let active_kind_single = if selected_kinds.len() == 1 { selected_kinds.first().copied() } else { None };
    let kind_matches = |k: AgentKind| selected_kinds.is_empty() || selected_kinds.contains(&k);
    // Live per-agent counts in the current tab view (before applying the agent filter) for the scalable dropdown.
    let mut kind_counts: std::collections::HashMap<AgentKind, usize> = std::collections::HashMap::new();
    let mut total_for_view: usize = 0;
    if dropdown_on {
        if view == Tab::Recent {
            if let Some(p) = recent.read().as_ref() {
                for r in p.rows.iter().filter(|r| !crate::safeshare::absent(Some(&r.id), &[&r.folder.path])) {
                    *kind_counts.entry(r.kind).or_insert(0) += 1;
                    total_for_view += 1;
                }
            }
            // When narrowed to a single kind on Recent, the host only returned that kind's rows, so supplement
            // unselected kinds from live sessions in scope so counts stay informative.
            if selected_kinds.len() == 1 {
                for s in list.sessions.iter().filter(|s| s.archived_at.is_none() && !crate::safeshare::absent_entry(s)) {
                    if Some(s.kind) != active_kind_single {
                        *kind_counts.entry(s.kind).or_insert(0) += 1;
                        total_for_view += 1;
                    }
                }
            }
        } else {
            let show_all_archived = view == Tab::Archived && archived_wide;
            for s in list
                .sessions
                .iter()
                .filter(|_| !no_project || show_all_archived)
                .filter(|s| show_all_archived || crate::workspace::chat_in_view(project.as_ref(), s))
                .filter(|s| !crate::safeshare::absent_entry(s))
                .filter(|s| (view == Tab::Archived) == s.archived_at.is_some())
                .filter(|s| {
                    view != Tab::Archived
                        || q.is_empty()
                        || s.shown_name().to_lowercase().contains(&q)
                        || s.folder.name.to_lowercase().contains(&q)
                        || s.folder.display.to_lowercase().contains(&q)
                })
            {
                *kind_counts.entry(s.kind).or_insert(0) += 1;
                total_for_view += 1;
            }
        }
    }
    let show_all_archived = view == Tab::Archived && archived_wide;
    let mut shown: Vec<SessionEntry> = list
        .sessions
        .iter()
        .filter(|s| kind_matches(s.kind))
        // When no visible project is open under `project-first-workspaces`, Folders stays empty;
        // Archived remains reachable when scoped to All projects.
        .filter(|_| !no_project || show_all_archived)
        // A project's Folders and project-scoped Archived show its list; All projects shows all non-absent archived chats.
        .filter(|s| show_all_archived || crate::workspace::chat_in_view(project.as_ref(), s))
        // Safe-Share: a private project's chats are absent from a window that is on.
        .filter(|s| !crate::safeshare::absent_entry(s))
        .filter(|s| (view == Tab::Archived) == s.archived_at.is_some())
        .filter(|s| {
            view != Tab::Archived
                || q.is_empty()
                || s.shown_name().to_lowercase().contains(&q)
                || s.folder.name.to_lowercase().contains(&q)
                || s.folder.display.to_lowercase().contains(&q)
        })
        .cloned()
        .collect();
    if view == Tab::Archived {
        shown.sort_by(|a, b| b.archived_at.cmp(&a.archived_at));
    }
    // Groups: by folder (Folders and Archived, in list order), or by day (Recent).
    let mut groups: Vec<(wire::Folder, Vec<SessionEntry>)> = Vec::new();
    if view != Tab::Recent {
        for s in &shown {
            match groups.iter_mut().find(|(f, _)| f.path == s.folder.path) {
                Some((_, v)) => v.push(s.clone()),
                None => groups.push((s.folder.clone(), vec![s.clone()])),
            }
        }
    }
    // The Folders list: a project tab shows every folder of its project, chats or not;
    // Everything shows the folders with chats and the ones added, minus the ones taken off.
    let settings: Vec<wire::FolderSettings> = folder_settings.map(|f| f.read().folders.clone()).unwrap_or_default();
    if view == Tab::Folders && !no_project {
        let folder_of = |path: &str| {
            let display = settings.iter().find(|f| f.path == path).map(|f| f.display.clone()).unwrap_or_default();
            wire::Folder { path: path.to_owned(), name: path.trim_end_matches('/').rsplit('/').next().unwrap_or(path).to_owned(), display, branch: None }
        };
        match &scope {
            Some(fs) => {
                for f in fs {
                    if !groups.iter().any(|(g, _)| g.path == *f) {
                        groups.push((folder_of(f), vec![]));
                    }
                }
            }
            None => {
                groups.retain(|(g, _)| !settings.iter().any(|f| f.path == g.path && f.listed == Some(false)));
                for f in settings.iter().filter(|f| f.listed == Some(true)) {
                    if !groups.iter().any(|(g, _)| g.path == f.path) {
                        groups.push((folder_of(&f.path), vec![]));
                    }
                }
            }
        }
    }
    // Copies: every folder the Folders tab lists is asked for its repository's copies, again
    // every 15 s and whenever a menu made or changed one. A copy is never a folder of its own (rule 1):
    // its chats go under its repository's row, which is listed for them if it was not already.
    let want_copies: Vec<String> = if view == Tab::Folders {
        let mut w: Vec<String> = groups.iter().map(|(g, _)| g.path.clone()).collect();
        w.sort();
        w.dedup();
        w
    } else {
        vec![]
    };
    let mut copies_wanted = use_signal(Vec::<String>::new);
    use_effect(use_reactive!(|want_copies| {
        if *copies_wanted.peek() != want_copies {
            copies_wanted.set(want_copies);
        }
    }));
    {
        let call = git_call.clone();
        use_future(move || {
            let call = call.clone();
            async move {
                let (Some(call), Some(cc)) = (call, copies_ctx) else { return };
                let mut answers = cc.answers;
                let mut seen: (Vec<String>, u32, String) = (vec![], u32::MAX, String::new());
                let mut waited = 0u32;
                loop {
                    // Asked again when a chat did something (its agent may have changed a copy's files).
                    let latest = sessions.peek().sessions.iter().map(|s| s.updated_at.clone()).max().unwrap_or_default();
                    let now = (copies_wanted.peek().clone(), *cc.bump.peek(), latest);
                    if now != seen || waited >= 30 {
                        seen = now.clone();
                        waited = 0;
                        for f in now.0 {
                            let got = super::widgets::ask::<wire::RepoCopies>(&call, wire::GitRequest::Copies { folder: f.clone() }).await.ok();
                            if answers.peek().get(&f) != got.as_ref() {
                                match got {
                                    Some(c) => { answers.write().insert(f, c); }
                                    None => { answers.write().remove(&f); }
                                }
                            }
                        }
                    }
                    crate::clock::sleep_ms(500).await;
                    waited += 1;
                }
            }
        });
    }
    let mut copy_chats: std::collections::HashMap<String, Vec<SessionEntry>> = Default::default();
    if view == Tab::Folders {
        let mut i = 0;
        while i < groups.len() {
            let path = groups[i].0.path.clone();
            match crate::copies::root_of(&copy_roots, &path).cloned() {
                Some(root) => {
                    let (_, rows) = groups.remove(i);
                    copy_chats.entry(path.clone()).or_default().extend(rows);
                    if !groups.iter().any(|(g, _)| g.path == root) {
                        let c = copy_answers.values().find(|c| c.root == root);
                        let name = root.trim_end_matches('/').rsplit('/').next().unwrap_or(&root).to_owned();
                        let f = wire::Folder { path: root.clone(), name, display: String::new(), branch: c.and_then(|c| c.root_branch.clone()) };
                        groups.insert(i, (f, vec![]));
                        i += 1;
                    }
                }
                None => i += 1,
            }
        }
    }
    // The folders whose every conversation is listed: a project's folders, and folders added to
    // the list in Everything (a folder only there because it has chats keeps showing just those).
    // Safe-Share: a private project's folders are absent from a window that is on.
    groups.retain(|(g, _)| g.path.is_empty() || !crate::safeshare::absent(None, &[&g.path]));
    let shown_folders: Vec<String> = if view == Tab::Folders {
        groups
            .iter()
            .map(|(g, _)| g.path.clone())
            .filter(|p| scope.is_some() || settings.iter().any(|f| f.path == *p && f.listed == Some(true)))
            .collect()
    } else {
        vec![]
    };
    // The machine's conversations in those folders, asked for when they change (none: an empty list).
    {
        let want = shown_folders.clone();
        use_effect(use_reactive!(|want| {
            on_intent.call(ChatIntent::LoadFolderRows { folders: want });
        }));
    }
    // Found conversations, as the view holds them: only in folders that joined before
    // A clean folder's wait in Get recent.
    let all_found: Vec<wire::RecentRow> = folder_rows
        .and_then(|r| r.read().clone())
        .map(|p| p.rows.into_iter().filter(|r| r.entry.is_none()).collect())
        .unwrap_or_default();
    let found_shown = |r: &wire::RecentRow| crate::workspace::found_shown(project.as_ref(), &settings, &r.folder.path);
    let machine_rows: Vec<wire::RecentRow> = all_found.iter().filter(|r| kind_matches(r.kind) && found_shown(r) && !crate::safeshare::absent(Some(&r.id), &[&r.folder.path])).cloned().collect();
    // How many earlier conversations each folder holds out of view (Get recent's count).
    let hidden_in = |path: &str| -> usize {
        let chats = list.sessions.iter().filter(|s| s.archived_at.is_none() && wire::folder_within(&s.folder.path, path) && !crate::workspace::chat_in_view(project.as_ref(), s)).count();
        chats + all_found.iter().filter(|r| r.folder.path == path && !found_shown(r)).count()
    };
    let add_label: &'static str = if project.is_some() { "Add to this project" } else { "Add to the list" };
    // The chats still under the move-over's review, by name (a chat no longer here is passed over).
    let review: Vec<(String, String)> = project
        .as_ref()
        .map(|p| p.review.iter().filter_map(|id| list.sessions.iter().find(|s| s.session_id.0.as_ref() == id.as_str()).map(|s| (id.clone(), s.shown_name()))).collect())
        .unwrap_or_default();
    let mut rail_menu = use_signal(|| None::<(f64, f64, Option<String>)>);
    let in_project = scope.is_some();
    let mut recent_groups: Vec<(String, Vec<wire::RecentRow>)> = Vec::new();
    if view == Tab::Recent {
        let today = local_day(now);
        for r in recent
            .read()
            .as_ref()
            .map(|p| p.rows.clone())
            .unwrap_or_default()
            .into_iter()
            .filter(|r| kind_matches(r.kind) && !crate::safeshare::absent(Some(&r.id), &[&r.folder.path]))
        {
            let t = crate::clock::parse_rfc3339(&r.updated_at).unwrap_or(now);
            let label = match today - local_day(t) {
                0 => "Today",
                1 => "Yesterday",
                2..=6 => "This week",
                _ => "Earlier",
            };
            match recent_groups.iter_mut().find(|(l, _)| l == label) {
                Some((_, v)) => v.push(r),
                None => recent_groups.push((label.to_owned(), vec![r])),
            }
        }
    }
    if false {
        let today = local_day(now);
        for s in &shown {
            let t = crate::clock::parse_rfc3339(&s.updated_at).unwrap_or(now);
            let label = match today - local_day(t) {
                0 => "Today",
                1 => "Yesterday",
                _ => "Earlier",
            };
            match groups.iter_mut().find(|(f, _)| f.name == label) {
                Some((_, v)) => v.push(s.clone()),
                None => groups.push((wire::Folder { name: label.into(), path: String::new(), display: String::new(), branch: None }, vec![s.clone()])),
            }
        }
    }
    let two_strip = registry.read().dev_flags.on(wire::devflags::TOPBAR_TWO_STRIP);
    let roll_on = registry.read().dev_flags.on(wire::devflags::ROLL_AGENT_PREVIEW);
    let narrow_rail = dropdown_on && width.unwrap_or(276.0) < 240.0;
    let seg = |on: bool| {
        let pad = if narrow_rail { "px-1.5" } else { "px-2" };
        if on {
            format!("h-6 {pad} grid place-items-center whitespace-nowrap text-[11.5px] bg-raised text-fg-strong font-semibold cursor-pointer")
        } else {
            format!("h-6 {pad} grid place-items-center whitespace-nowrap text-[11.5px] text-muted cursor-pointer hover:text-fg")
        }
    };
    let flt = |on: bool| if on { "h-6 min-w-[23px] px-[3px] rounded-md grid place-items-center text-[11.5px] border bg-raised border-tree-line text-fg-strong cursor-pointer" } else { "h-6 min-w-[23px] px-[3px] rounded-md grid place-items-center text-[11.5px] border border-transparent text-muted cursor-pointer hover:text-fg" };
    let filter_btn_active = !selected_kinds.is_empty();
    let filter_btn_cls = if filter_btn_active {
        "rail-agent-filter-btn h-6 max-w-full min-w-0 px-1.5 rounded-[7px] border border-blue/50 bg-blue/12 text-fg-strong text-[11.5px] font-medium inline-flex items-center gap-1 cursor-pointer hover:border-blue whitespace-nowrap"
    } else {
        "rail-agent-filter-btn h-6 max-w-full min-w-0 px-1.5 rounded-[7px] border border-line2 bg-card text-muted text-[11.5px] inline-flex items-center gap-1 cursor-pointer hover:text-fg hover:border-fg-dim whitespace-nowrap"
    };
    rsx! {
        aside { class: "session-rail shrink-0 bg-panel border-r border-line flex flex-col px-2 py-2.5 min-w-0",
            style: "width: {width.unwrap_or(276.0)}px",
            div { class: "flex items-center gap-1 pb-1 min-w-0",
                div { class: "shrink-0 flex border border-line2 rounded-[7px] overflow-hidden",
                    span { class: "rail-folders {seg(view == Tab::Folders)}", onclick: move |_| { tab.set(Tab::Folders); if let Some(mut r) = recent_folder { r.set(None) } }, "Folders" }
                    span { class: "rail-recent {seg(view == Tab::Recent)}", onclick: move |_| tab.set(Tab::Recent), "Recent" }
                    span { class: "rail-archived {seg(view == Tab::Archived)} !flex items-center gap-1 !px-1.5", title: "Archived chats",
                        onclick: move |_| tab.set(Tab::Archived),
                        Glyph { name: "box" }
                        span { class: "archived-count", "{archived_count}" }
                    }
                }
                if dropdown_on {
                    div { class: "ml-auto min-w-0 shrink flex items-center",
                        button {
                            class: "{filter_btn_cls}",
                            r#type: "button",
                            "aria-haspopup": "menu",
                            "aria-expanded": if agent_menu().is_some() { "true" } else { "false" },
                            "data-count": "{selected_kinds.len()}",
                            title: if filter_btn_active { "Filter chats by harness (active)" } else { "Filter chats by harness" },
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                if agent_menu.peek().is_some() {
                                    agent_menu.set(None);
                                    return;
                                }
                                let (mut x, mut y) = {
                                    let c = e.client_coordinates();
                                    (c.x - 160.0, c.y + 14.0)
                                };
                                if let Some(win) = web_sys::window() {
                                    let win_w = win.inner_width().ok().and_then(|v| v.as_f64()).unwrap_or(1280.0);
                                    let win_h = win.inner_height().ok().and_then(|v| v.as_f64()).unwrap_or(800.0);
                                    if let Some(el) = win.document().and_then(|d| d.query_selector(".rail-agent-filter-btn").ok().flatten()) {
                                        let r = el.get_bounding_client_rect();
                                        x = r.left();
                                        y = r.bottom() + 4.0;
                                    }
                                    x = x.clamp(8.0, (win_w - 236.0).max(8.0));
                                    y = y.clamp(8.0, (win_h - 280.0).max(8.0));
                                }
                                agent_menu.set(Some((x, y)));
                            },
                            if selected_kinds.len() == 1 {
                                AgentIcon { kind: selected_kinds[0], size: 13 }
                                if !narrow_rail {
                                    span { class: "truncate max-w-[54px]", "{crate::agents::look(selected_kinds[0]).name}" }
                                }
                            } else if narrow_rail {
                                svg { class: "shrink-0", width: "12", height: "12", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.6", stroke_linecap: "round", stroke_linejoin: "round", "aria-hidden": "true",
                                    path { d: "M2.5 3.5h11l-4.2 5v4l-2.6-1.3V8.5l-4.2-5Z" }
                                }
                                if selected_kinds.len() >= 2 {
                                    span { class: "rail-agent-filter-badge px-1 rounded bg-blue text-bg text-[10px] font-bold leading-4", "{selected_kinds.len()}" }
                                }
                            } else {
                                span { class: "truncate", "Harnesses" }
                                if selected_kinds.len() >= 2 {
                                    span { class: "rail-agent-filter-badge px-1 rounded bg-blue text-bg text-[10px] font-bold leading-4", "{selected_kinds.len()}" }
                                }
                            }
                            svg { class: "shrink-0 text-muted", width: "10", height: "10", view_box: "0 0 12 12", fill: "none", stroke: "currentColor", stroke_width: "1.6", stroke_linecap: "round", stroke_linejoin: "round", "aria-hidden": "true",
                                path { d: "M3 4.5 6 7.5 9 4.5" }
                            }
                        }
                    }
                } else {
                    div { class: "ml-auto shrink-0 flex gap-px",
                        for k in kinds.iter().copied() {
                            span { key: "{k:?}", class: "rail-filter {flt(active_kind_single == Some(k))}", "data-kind": "{k:?}",
                                title: if active_kind_single == Some(k) { "showing only this agent's chats · click to show all" } else { "only this agent's chats" },
                                onclick: move |_| {
                                    let next = if filter_kinds.peek().as_slice() == [k] { Vec::new() } else { vec![k] };
                                    filter_kinds.set(next);
                                },
                                AgentIcon { kind: k }
                            }
                        }
                    }
                }
            }
            if two_strip {
                div { class: "rail-actions flex items-center gap-1.5 pt-1 pb-1.5 min-w-0",
                    button {
                        class: if no_project {
                            "new-chat-btn flex-1 min-w-0 h-7 inline-flex items-center justify-center gap-1 px-2.5 rounded-[7px] bg-blue/40 text-accent-ink/70 font-semibold text-[12px] cursor-not-allowed whitespace-nowrap"
                        } else {
                            "new-chat-btn flex-1 min-w-0 h-7 inline-flex items-center justify-center gap-1 px-2.5 rounded-[7px] bg-blue text-accent-ink font-semibold text-[12px] cursor-pointer hover:brightness-110 whitespace-nowrap"
                        },
                        disabled: no_project,
                        title: if no_project { "Create a Project first" } else { "New chat (Ctrl N)" },
                        onclick: move |_| {
                            if !no_project {
                                on_intent.call(ChatIntent::OpenPicker);
                            }
                        },
                        "+ New chat"
                    }
                    button {
                        class: if no_project {
                            "rail-add-folder shrink-0 inline-flex items-center gap-1.5 h-7 px-2.5 rounded-[7px] border border-dashed border-line2 text-muted/60 text-[12px] cursor-not-allowed whitespace-nowrap"
                        } else {
                            "rail-add-folder shrink-0 inline-flex items-center gap-1.5 h-7 px-2.5 rounded-[7px] border border-dashed border-line2 text-blue text-[12px] cursor-pointer hover:border-blue whitespace-nowrap"
                        },
                        disabled: no_project,
                        title: if no_project { "Create a Project first" } else if in_project { "Add a folder to this project (no chat is started)" } else { "Add a folder to the list (no chat is started)" },
                        onclick: move |_| {
                            if !no_project {
                                on_intent.call(ChatIntent::AddFolder { project: None });
                            }
                        },
                        FolderIcon {} "Add folder"
                    }
                }
            }
            if dropdown_on && !selected_kinds.is_empty() {
                {
                    let names: Vec<String> = selected_kinds.iter().map(|k| crate::agents::look(*k).name).collect();
                    let summary = names.join(", ");
                    rsx! {
                        div { class: "rail-agent-filter-strip flex items-center gap-1.5 px-2 py-1 mb-1 rounded-[7px] border border-blue/30 bg-blue/8 text-[11.5px] min-w-0",
                            div { class: "flex items-center gap-1 shrink-0",
                                for k in selected_kinds.iter().copied().take(3) {
                                    AgentIcon { key: "chip-{k:?}", kind: k, size: 12 }
                                }
                            }
                            span { class: "min-w-0 flex-1 truncate text-fg-soft", title: "Filtered by: {summary}", "{summary}" }
                            button {
                                class: "rail-agent-filter-clear shrink-0 text-blue font-semibold cursor-pointer hover:underline",
                                r#type: "button",
                                onclick: move |_| filter_kinds.set(Vec::new()),
                                "Clear"
                            }
                        }
                    }
                }
            }
            if dropdown_on {
                if let Some((mx, my)) = agent_menu() {
                    div { class: "fixed inset-0 z-30", onclick: move |_| agent_menu.set(None), oncontextmenu: move |e| { e.prevent_default(); agent_menu.set(None); } }
                    super::chat_actions::MenuBox {
                        dialog: "agent-filter-menu".to_owned(),
                        class: "agent-filter-menu chat-menu fixed z-40 w-[224px] rounded-[10px] border border-line2 bg-panel p-1.5 shadow-[0_12px_30px_rgba(0,0,0,.55)] outline-none".to_owned(),
                        style: format!("left: {mx:.1}px; top: {my:.1}px"),
                        focus: true,
                        onkeydown: move |e: KeyboardEvent| {
                            if e.key() == Key::Escape {
                                e.prevent_default();
                                e.stop_propagation();
                                agent_menu.set(None);
                            }
                        },
                        div { class: "px-2 pt-1 pb-1 text-faint text-[10.5px] font-bold tracking-[.1em] uppercase flex items-center justify-between",
                            span { "Filter by harness" }
                            if !selected_kinds.is_empty() {
                                button {
                                    class: "agent-filter-menu-clear normal-case tracking-normal font-semibold text-blue cursor-pointer hover:underline",
                                    r#type: "button",
                                    onclick: move |_| { filter_kinds.set(Vec::new()); agent_menu.set(None); },
                                    "Clear"
                                }
                            }
                        }
                        div {
                            class: if selected_kinds.is_empty() {
                                "agent-filter-all menu-item flex items-center gap-2 px-2 py-1.5 rounded-[7px] bg-blue/12 text-fg-strong text-[12.5px] font-medium cursor-pointer"
                            } else {
                                "agent-filter-all menu-item flex items-center gap-2 px-2 py-1.5 rounded-[7px] text-fg text-[12.5px] cursor-pointer hover:bg-raised"
                            },
                            "role": "menuitemcheckbox",
                            "aria-checked": if selected_kinds.is_empty() { "true" } else { "false" },
                            onclick: move |_| { filter_kinds.set(Vec::new()); agent_menu.set(None); },
                            span { class: "w-3.5 text-center text-blue text-[12px]", if selected_kinds.is_empty() { "✓" } else { "" } }
                            span { class: "flex-1 truncate", "All harnesses" }
                            span { class: "text-faint text-[11px] tabular-nums", "{total_for_view}" }
                        }
                        div { class: "my-1 border-t border-line" }
                        for k in kinds.iter().copied() {
                            {
                                let checked = selected_kinds.contains(&k);
                                let cnt = kind_counts.get(&k).copied().unwrap_or(0);
                                let label = crate::agents::look(k).name;
                                rsx! {
                                    div {
                                        key: "flt-{k:?}",
                                        class: if checked {
                                            "agent-filter-opt menu-item flex items-center gap-2 px-2 py-1.5 rounded-[7px] bg-blue/12 text-fg-strong text-[12.5px] cursor-pointer"
                                        } else {
                                            "agent-filter-opt menu-item flex items-center gap-2 px-2 py-1.5 rounded-[7px] text-fg text-[12.5px] cursor-pointer hover:bg-raised"
                                        },
                                        "data-kind": "{k:?}",
                                        "role": "menuitemcheckbox",
                                        "aria-checked": if checked { "true" } else { "false" },
                                        onclick: move |_| {
                                            let mut cur = filter_kinds.peek().clone();
                                            toggle_agent_filter(&mut cur, k);
                                            filter_kinds.set(cur);
                                        },
                                        span {
                                            class: if checked {
                                                "size-3.5 rounded-[4px] border border-blue bg-blue text-bg grid place-items-center text-[10px] font-bold shrink-0"
                                            } else {
                                                "size-3.5 rounded-[4px] border border-line2 bg-bg shrink-0"
                                            },
                                            if checked { "✓" } else { "" }
                                        }
                                        AgentIcon { kind: k, size: 15 }
                                        span { class: "flex-1 truncate", "{label}" }
                                        span { class: "text-faint text-[11px] tabular-nums", "{cnt}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if view == Tab::Recent {
                {
                    rsx! {
                        div { class: "px-0.5 pt-1.5 pb-1 flex flex-col gap-1.5",
                            if let Some(f) = narrowed.clone() {
                                div { class: "recent-narrowed flex items-center gap-1.5 px-1 text-[11.5px] text-faint whitespace-nowrap overflow-hidden",
                                    "data-folder": "{f}",
                                    span { class: "text-muted", FolderIcon {} }
                                    span { class: "truncate", "Earlier in {f.trim_end_matches('/').rsplit('/').next().unwrap_or(&f)}" }
                                    "·"
                                    span { class: "recent-narrowed-clear text-blue cursor-pointer hover:underline shrink-0",
                                        title: "Show Recent for this tab again",
                                        onclick: move |_| if let Some(mut r) = recent_folder { r.set(None) },
                                        "Show all"
                                    }
                                }
                            } else if project_first {
                                if let Some(key) = wide_key.clone() {
                                    div { class: "recent-scope flex items-center gap-1.5 px-1 text-[11.5px]",
                                        "data-wide": if wide { "yes" } else { "no" },
                                        div { class: "recent-scope-toggle-group inline-flex flex-1 border border-line2 rounded-[6px] overflow-hidden",
                                            button {
                                                r#type: "button",
                                                class: if !wide { "recent-scope-current flex-1 h-6 px-2 text-[11.5px] bg-raised text-fg-strong font-semibold cursor-pointer truncate" } else { "recent-scope-current flex-1 h-6 px-2 text-[11.5px] text-muted cursor-pointer hover:text-fg truncate" },
                                                "data-scope": "current",
                                                disabled: no_project,
                                                onclick: {
                                                    let key = key.clone();
                                                    move |_| { set_window_flag(&key, false); wide_tick += 1; }
                                                },
                                                "Current project"
                                            }
                                            button {
                                                r#type: "button",
                                                class: if wide { "recent-scope-all flex-1 h-6 px-2 text-[11.5px] bg-raised text-fg-strong font-semibold cursor-pointer truncate" } else { "recent-scope-all flex-1 h-6 px-2 text-[11.5px] text-muted cursor-pointer hover:text-fg truncate" },
                                                "data-scope": "all",
                                                onclick: move |_| { set_window_flag(&key, true); wide_tick += 1; },
                                                "All projects"
                                            }
                                        }
                                    }
                                }
                            } else if let (Some(name), Some(key)) = (scope_name.clone(), wide_key.clone()) {
                                div { class: "recent-scope flex items-center gap-1.5 px-1 text-[11.5px] text-faint whitespace-nowrap overflow-hidden",
                                    "data-wide": if wide { "yes" } else { "no" },
                                    if wide {
                                        span { class: "truncate", "On this whole machine" }
                                        "·"
                                        span { class: "recent-scope-toggle text-blue cursor-pointer hover:underline truncate",
                                            onclick: move |_| { set_window_flag(&key, false); wide_tick += 1; },
                                            "Only {name}"
                                        }
                                    } else {
                                        span { class: "truncate", "In {name}" }
                                        "·"
                                        span { class: "recent-scope-toggle text-blue cursor-pointer hover:underline shrink-0",
                                            onclick: move |_| { set_window_flag(&key, true); wide_tick += 1; },
                                            "Show all on this machine"
                                        }
                                    }
                                }
                            }
                            div { class: "flex items-center gap-2 h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-muted focus-within:border-blue",
                                svg { width: "13", height: "13", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.5", circle { cx: "7", cy: "7", r: "4.5" } path { d: "M10.5 10.5 14 14" } }
                                input { class: "recent-search flex-1 min-w-0 bg-transparent outline-none text-fg text-[12.5px] placeholder:text-muted",
                                    placeholder: "Search title, folder or agent", value: "{recent_query}",
                                    oninput: move |e| recent_query.set(e.value()),
                                    onkeydown: move |e: KeyboardEvent| if e.key() == Key::Escape && !recent_query.peek().is_empty() { e.stop_propagation(); recent_query.set(String::new()) },
                                }
                                if !recent_query().is_empty() {
                                    span { class: "recent-search-clear cursor-pointer text-faint hover:text-fg", title: "Clear", onclick: move |_| recent_query.set(String::new()), "×" }
                                }
                            }
                        }
                    }
                }
            }
            if view == Tab::Archived {
                div { class: "px-0.5 pt-1.5 pb-1 flex flex-col gap-1.5",
                    if project_first {
                        if let Some(key) = archived_wide_key.clone() {
                            div { class: "archived-scope flex items-center gap-1.5 px-1 text-[11.5px]",
                                "data-wide": if archived_wide { "yes" } else { "no" },
                                div { class: "archived-scope-toggle-group inline-flex flex-1 border border-line2 rounded-[6px] overflow-hidden",
                                    button {
                                        r#type: "button",
                                        class: if !archived_wide { "archived-scope-current flex-1 h-6 px-2 text-[11.5px] bg-raised text-fg-strong font-semibold cursor-pointer truncate" } else { "archived-scope-current flex-1 h-6 px-2 text-[11.5px] text-muted cursor-pointer hover:text-fg truncate disabled:opacity-45 disabled:cursor-not-allowed" },
                                        "data-scope": "current",
                                        disabled: no_project,
                                        onclick: {
                                            let key = key.clone();
                                            move |_| { set_window_flag(&key, false); wide_tick += 1; }
                                        },
                                        "Current project"
                                    }
                                    button {
                                        r#type: "button",
                                        class: if archived_wide { "archived-scope-all flex-1 h-6 px-2 text-[11.5px] bg-raised text-fg-strong font-semibold cursor-pointer truncate" } else { "archived-scope-all flex-1 h-6 px-2 text-[11.5px] text-muted cursor-pointer hover:text-fg truncate" },
                                        "data-scope": "all",
                                        onclick: move |_| { set_window_flag(&key, true); wide_tick += 1; },
                                        "All projects"
                                    }
                                }
                            }
                        }
                    }
                    div { class: "flex items-center gap-2 h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-muted focus-within:border-blue",
                        svg { width: "13", height: "13", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.5", circle { cx: "7", cy: "7", r: "4.5" } path { d: "M10.5 10.5 14 14" } }
                        input { class: "archive-search flex-1 min-w-0 bg-transparent outline-none text-fg text-[12.5px] placeholder:text-muted",
                            placeholder: "Search archived", value: "{search}", oninput: move |e| search.set(e.value()) }
                    }
                }
            }
            if let Some((x, y, folder)) = rail_menu() {
                div { class: "fixed inset-0 z-30", onclick: move |_| rail_menu.set(None), oncontextmenu: move |e| { e.prevent_default(); rail_menu.set(None); } }
                super::chat_actions::MenuBox { class: "rail-menu chat-menu fixed z-40 min-w-[230px] rounded-[10px] border border-line2 bg-panel p-1.5 shadow-xl", style: "left: {x}px; top: {y}px",
                    div { class: "menu-item px-2.5 py-1.5 rounded-[7px] text-fg text-[12.5px] cursor-pointer hover:bg-raised",
                        onclick: move |_| { rail_menu.set(None); on_intent.call(ChatIntent::AddFolder { project: None }); },
                        "Add folder…"
                    }
                    if let Some(f) = folder {
                        {
                            let f2 = f.clone();
                            rsx! {
                                div { class: "menu-item px-2.5 py-1.5 rounded-[7px] text-fg text-[12.5px] cursor-pointer hover:bg-raised",
                                    title: "Only the list changes; the folder's conversations are not touched",
                                    onclick: move |_| { rail_menu.set(None); on_intent.call(ChatIntent::RemoveFolder { path: f2.clone() }); },
                                    if in_project { "Remove folder from this project" } else { "Remove folder from the list" }
                                }
                            }
                        }
                    }
                }
            }
            div { class: "flex-1 min-h-0 overflow-y-auto",
                oncontextmenu: move |e: MouseEvent| {
                    if view != Tab::Folders {
                        return;
                    }
                    e.prevent_default();
                    let c = e.client_coordinates();
                    rail_menu.set(Some((c.x, c.y, None)));
                },
                // Recent pages in as the list nears its end.
                onscroll: move |e: ScrollEvent| {
                    if view == Tab::Recent && e.scroll_height() as f64 - (e.scroll_top() + e.client_height() as f64) < 400.0 {
                        if let Some(p) = recent.peek().as_ref() {
                            if p.has_more {
                                let ks = filter_kinds.peek();
                                let kind = if ks.len() == 1 { ks.first().copied() } else { None };
                                on_intent.call(ChatIntent::LoadRecent { offset: p.rows.len() as u32, query: recent_query.peek().clone(), folders: page_folders.clone(), kind });
                            }
                        }
                    }
                },
            if view == Tab::Recent {
                if recent.read().is_none() {
                    div { class: "px-2.5 py-2 text-faint text-[12px]", "Reading this machine's conversations…" }
                } else if recent_groups.is_empty() {
                    div { class: "recent-empty px-2.5 py-2 text-faint text-[12px]", if recent_query().trim().is_empty() { "Nothing here yet" } else { "No conversation matches" } }
                }
                for (label, rows) in recent_groups {
                    div { key: "{label}", class: "recent-day px-2.5 pt-[11px] pb-1 text-faint text-[10.5px] font-bold tracking-[.12em] uppercase", "{label}" }
                    for r in rows {
                        match r.entry.clone() {
                            Some(e) => {
                                // A chat out of this project's view can be brought in.
                                let add = (!crate::workspace::chat_in_view(project.as_ref(), &e)).then_some(add_label);
                                rsx! {
                                    SessionRow { key: "{r.id}", session: e.clone(), on: selected.as_ref() == Some(&e.session_id),
                                        name_folder: true, archived_view: false, now, menu, renaming, add, project: project.clone(), on_intent }
                                }
                            }
                            None => {
                                let add = crate::agents::source_label(&r.source).is_some_and(|x| x.1).then_some(add_label);
                                rsx! { MachineRow { key: "{r.source}:{r.id}", row: r.clone(), now, menu: machine_menu, add, on_intent } }
                            }
                        }
                    }
                }
                if recent.read().as_ref().is_some_and(|p| p.has_more) {
                    div { class: "recent-more px-2.5 py-2 text-faint text-[11.5px]", "more as you scroll" }
                }
            } else {
            if !two_strip && view == Tab::Folders && !no_project {
                div { class: "flex items-center gap-2 px-1 pt-1.5 pb-1",
                    button { class: "rail-add-folder inline-flex items-center gap-1.5 h-7 px-2.5 rounded-[7px] border border-dashed border-line2 text-blue text-[12px] cursor-pointer hover:border-blue",
                        title: if in_project { "Add a folder to this project (no chat is started)" } else { "Add a folder to the list (no chat is started)" },
                        onclick: move |_| on_intent.call(ChatIntent::AddFolder { project: None }),
                        FolderIcon {} "Add folder"
                    }
                }
            }
            // The move-over's review (the projects specification): the chats on this project's list
            // only by the old rule, offered once: keep them all, or remove the ones never put here.
            if view == Tab::Folders && !review.is_empty() {
                div { class: "review-bar mx-1 mt-1 mb-1.5 rounded-[9px] border border-yellow/40 bg-yellow/5 px-2.5 py-2 text-[12px]",
                    div { class: "text-fg-soft leading-snug", "These chats are here from the old rule. Keep them, or remove the ones you never put here." }
                    for (rid, rname) in review.iter().cloned() {
                        {
                            let pid = project.as_ref().map(|p| p.id.clone()).unwrap_or_default();
                            let sid = SessionId::new(rid.clone());
                            rsx! {
                                div { key: "{rid}", class: "review-row flex items-center gap-2 pt-1.5", "data-session": "{rid}",
                                    span { class: "min-w-0 flex-1 truncate text-fg", title: "{rname}", "{rname}" }
                                    button { class: "review-remove shrink-0 h-6 px-2 rounded-md border border-line2 bg-card text-fg text-[11.5px] cursor-pointer hover:border-red",
                                        title: "Take it off this project's list; the chat itself is not touched",
                                        onclick: move |_| on_intent.call(ChatIntent::RemoveFromProject { session_id: sid.clone(), project: pid.clone() }),
                                        "Remove"
                                    }
                                }
                            }
                        }
                    }
                    {
                        let pid = project.as_ref().map(|p| p.id.clone()).unwrap_or_default();
                        rsx! {
                            div { class: "flex justify-end pt-2",
                                button { class: "review-keep h-6 px-2.5 rounded-md bg-blue text-bg font-semibold text-[11.5px] cursor-pointer",
                                    onclick: move |_| on_intent.call(ChatIntent::KeepReview { project: pid.clone() }),
                                    "Keep all"
                                }
                            }
                        }
                    }
                }
            }
            if groups.is_empty() {
                div { class: "px-2.5 py-2 text-faint text-[12px]",
                    match view { Tab::Archived => if q.is_empty() { "Nothing archived" } else { "No archived chat matches" }, _ => if in_project { "This project has no folders yet: add one above." } else { "No sessions yet" } }
                }
            }
            for (folder, rows) in groups {
                if view == Tab::Recent {
                    div { key: "{folder.name}", class: "px-2.5 pt-[11px] pb-1 text-faint text-[10.5px] font-bold tracking-[.12em] uppercase", "{crate::safeshare::name(&folder.path, &folder.name, false)}" }
                } else {
                    div { key: "{folder.path}", class: "rail-folder flex items-center gap-[7px] px-2.5 pt-[11px] pb-1 text-fg-soft text-[12px] font-semibold whitespace-nowrap rounded-[7px] transition-colors data-[lit=yes]:bg-blue/20 data-[lit=yes]:text-fg-strong",
                        "data-folder": "{folder.path}",
                        oncontextmenu: {
                            let path = folder.path.clone();
                            move |e: MouseEvent| {
                                e.prevent_default();
                                e.stop_propagation();
                                let c = e.client_coordinates();
                                rail_menu.set(Some((c.x, c.y, Some(path.clone()))));
                            }
                        },
                        // A folder group dragged onto a project's tab joins that project.
                        draggable: "true",
                        ondragstart: {
                            let path = folder.path.clone();
                            move |_| if let Some(d) = dragging.as_mut() { d.set(Some(super::Drag::Folder(path.clone()))) }
                        },
                        span { class: "text-muted", FolderIcon {} }
                        "{crate::safeshare::name(&folder.path, &folder.name, false)}"
                        if let Some(b) = &folder.branch {
                            span { class: "inline-flex items-center gap-[3px] text-faint font-normal text-[11.5px]", BranchIcon { size: 12 } "{b}" }
                        }
                        span { class: "ml-auto text-faint text-[11px] font-medium", "{rows.len()}" }
                    }
                }
                {
                    let mine: Vec<wire::RecentRow> = if view == Tab::Folders {
                        machine_rows.iter().filter(|r| r.folder.path == folder.path || crate::copies::root_of(&copy_roots, &r.folder.path).is_some_and(|x| *x == folder.path)).cloned().collect()
                    } else {
                        vec![]
                    };
                    let empty = rows.is_empty() && mine.is_empty() && view == Tab::Folders;
                    let hidden = if empty { hidden_in(&folder.path) } else { 0 };
                    let (fp1, fp2) = (folder.path.clone(), folder.path.clone());
                    // This repository's copies, right under its row, by the six rules.
                    let repo_copies = if view == Tab::Folders { copy_answers.values().find(|c| c.root == folder.path).cloned() } else { None };
                    let their_chats: std::collections::HashMap<String, Vec<SessionEntry>> = repo_copies.as_ref()
                        .map(|c| c.copies.iter().filter_map(|x| copy_chats.get(&x.path).map(|v| (x.path.clone(), v.clone()))).collect())
                        .unwrap_or_default();
                    rsx! {
                        if let Some(rc) = repo_copies {
                            RepoCopiesRows { copies: rc, chats: their_chats, selected: selected.clone(), now, menu, renaming, project: project.clone(), on_intent }
                        }
                        for s in rows {
                            SessionRow { key: "{s.session_id.0}", session: s.clone(), on: selected.as_ref() == Some(&s.session_id),
                                name_folder: view == Tab::Recent, archived_view: view == Tab::Archived, now, menu, renaming, project: project.clone(), on_intent }
                        }
                        // Conversations already in the folder from every agent, ready to Start.
                        for r in mine {
                            MachineRow { key: "{r.source}:{r.id}", row: r.clone(), now, menu: machine_menu, on_intent }
                        }
                        // An empty folder: start new, or mine its earlier conversations.
                        if empty {
                            div { class: "folder-empty pl-9 pr-1 py-1 flex flex-col gap-1.5", "data-folder": "{folder.path}", "data-hidden": "{hidden}",
                                div { class: "text-faint text-[11.5px]",
                                    if hidden > 0 { "Clean: its earlier conversations are archived here" } else { "No conversations yet" }
                                }
                                div { class: "flex items-center gap-1.5",
                                    button { class: if no_project { "folder-start-new inline-flex items-center gap-1 h-6 px-2 rounded-md border border-line2 bg-card text-muted/60 text-[11.5px] cursor-not-allowed" } else { "folder-start-new inline-flex items-center gap-1 h-6 px-2 rounded-md border border-line2 bg-card text-fg text-[11.5px] cursor-pointer hover:border-blue" },
                                        disabled: no_project,
                                        title: if no_project { "Create a Project first" } else { "A new chat in this folder" },
                                        onclick: move |_| {
                                            if !no_project {
                                                on_intent.call(ChatIntent::NewChatIn { folder: fp1.clone() });
                                            }
                                        },
                                        Glyph { name: "plus" } "Start new"
                                    }
                                    button { class: "folder-get-recent inline-flex items-center gap-1 h-6 px-2 rounded-md border border-line2 bg-card text-fg text-[11.5px] cursor-pointer hover:border-blue",
                                        title: "This folder's earlier conversations, to add to this view",
                                        onclick: move |_| on_intent.call(ChatIntent::GetRecent { folder: fp2.clone() }),
                                        Glyph { name: "search" }
                                        if hidden > 0 { "Get recent ({hidden})" } else { "Get recent" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            }
            }
            // What an agent needs before it can be used, above the harness list.
            div { class: "mt-auto flex flex-col gap-1",
                if roll_on {
                    div { class: "px-1 pt-1.5",
                        button {
                            r#type: "button",
                            class: "rail-agent-roster-btn w-full h-7 px-2.5 inline-flex items-center gap-2 rounded-[7px] border border-line2 bg-card text-fg text-[12px] font-medium cursor-pointer hover:border-blue/60 hover:bg-raised",
                            title: "Open Agent Roster workspace pane",
                            onclick: move |_| on_intent.call(ChatIntent::Act(crate::model::PageAction::OpenAgentRoster)),
                            span { class: "text-blue flex", Glyph { name: "users" } }
                            span { class: "truncate", "Agent Roster" }
                        }
                    }
                }
                if crate::agents::on(wire::devflags::PIONEER_HUB_PREVIEW) {
                    div { class: "px-1 pt-1",
                        button {
                            r#type: "button",
                            class: "rail-pioneer-hub-btn w-full h-7 px-2.5 inline-flex items-center justify-between gap-2 rounded-[7px] border border-line2 bg-card text-fg text-[12px] font-medium cursor-pointer hover:border-blue/60 hover:bg-raised",
                            title: "Open Pioneer Hub workspace pane",
                            onclick: move |_| on_intent.call(ChatIntent::Act(crate::model::PageAction::OpenPioneerHub)),
                            span { class: "inline-flex items-center gap-2 min-w-0",
                                span { class: "text-blue flex", Glyph { name: "grid" } }
                                span { class: "truncate", "Pioneer Hub" }
                            }
                            span { class: "px-1.5 py-0.5 rounded-full text-[9.5px] border border-blue/30 bg-blue/10 text-blue shrink-0", "Preview" }
                        }
                    }
                }
                super::agent_guidance::RailNotice { on_intent }
            }
            div { class: "border-t border-line px-2.5 pt-2.5 pb-0.5 flex flex-col gap-1.5 text-faint text-[11.5px]",
                for a in registry.read().agents.iter() {
                    div { key: "{a.id.0}", class: "flex items-center gap-2", "data-agent-strip": "{a.id.0}",
                        AgentIcon { kind: a.kind }
                        "{a.label}"
                        match &a.availability {
                            // Its start answered "Authentication required": not signed in, its command in the tooltip.
                            Availability::Ready if a.sign_in.as_ref().is_some_and(|s| !s.signed_in) => rsx! { span { class: "agent-state ml-auto text-yellow truncate", title: "run {a.sign_in.as_ref().map(|s| s.how.clone()).unwrap_or_default()} in a terminal", "not signed in" } },
                            Availability::Ready => rsx! { span { class: "agent-state ml-auto text-green", if a.sign_in.is_some() { "signed in" } else { "ready" } } },
                            Availability::Reserved { group } => rsx! { span { class: "agent-state ml-auto text-ghost", "group {group}" } },
                            Availability::Unavailable { reason } => rsx! { span { class: "agent-state ml-auto text-yellow truncate", title: "{reason}", "not signed in" } },
                            other => rsx! { span { class: "agent-state ml-auto text-yellow truncate", title: "{other.install_words().unwrap_or_default()}", "{other.short()}" } },
                        }
                    }
                }
            }
        }
    }
}


/// A conversation found on the machine and not yet in this manager: Claude Code, Codex, a harness
/// talk or a Zed thread (never a terminal run: the host leaves those out). A click offers Start (it is brought in and loaded in its own folder)
/// or Open (read-only); one running somewhere else says where, with a live dot, and asks to close it
/// there first.
#[component]
fn MachineRow(
    row: wire::RecentRow,
    now: i64,
    menu: Signal<Option<String>>,
    /// "Add to this project" (or "Add to the list"), shown on the row.
    #[props(default)] add: Option<&'static str>,
    /// The open tab's project (its ⋯ menu offers Remove from this project).
    #[props(default)] project: Option<wire::Project>,
    on_intent: EventHandler<ChatIntent>,
) -> Element {
    let mut menu = menu;
    let key = format!("{}:{}", row.source, row.id);
    let age = crate::clock::parse_rfc3339(&row.updated_at).map(|t| crate::clock::ago(t, now)).unwrap_or_default();
    // What its agent's entry calls them; ones that can't be brought in are read-only here.
    // A read-only source that is not an agent (Zed's own agent), by its entry (B10).
    let not_an_agent = crate::agents::read_only_source(&row.source);
    // An agent's source whose conversations open read-only here (a harness talk).
    let read_only_source = crate::agents::source_label(&row.source).is_some_and(|x| !x.1);
    let from = match crate::agents::source_label(&row.source) {
        Some((label, true)) => label,
        Some((label, false)) => format!("{label}, read-only"),
        None => not_an_agent.as_ref().map(|s| s.called.clone()).unwrap_or_default(),
    };
    let tag = if read_only_source && !row.open_elsewhere {
        from.to_owned()
    } else if !row.resumable && !row.open_elsewhere {
        "read-only".to_owned()
    } else {
        from.to_owned()
    };
    let place = short_folder(&row.folder);
    let meta = if row.open_elsewhere {
        row.note.clone().unwrap_or_default()
    } else {
        format!("{} · {} · {}", place, tag, age)
    };
    let open = menu().as_deref() == Some(key.as_str());
    let read_only_ok = !row.resumable && !row.open_elsewhere && (read_only_source || not_an_agent.is_some());
    let items: Vec<super::chat_actions::MenuItem> = {
        let mut v = Vec::new();
        if row.resumable {
            v.push(super::chat_actions::MenuItem { label: "Start", key: "", icon: "play",
                intent: super::chat_actions::MenuAction::Intent(ChatIntent::ImportChat { source: row.source.clone(), id: row.id.clone() }) });
        }
        if read_only_ok {
            v.push(super::chat_actions::MenuItem { label: "Open", key: "", icon: "restore",
                intent: super::chat_actions::MenuAction::Intent(ChatIntent::OpenReadOnly { row: row.clone() }) });
        }
        if let Some(label) = add {
            v.push(super::chat_actions::MenuItem { label, key: "", icon: "plus",
                intent: super::chat_actions::MenuAction::Intent(ChatIntent::BringIn { source: row.source.clone(), id: row.id.clone(), folder: row.folder.path.clone() }) });
        }
        v
    };
    let bring = ChatIntent::BringIn { source: row.source.clone(), id: row.id.clone(), folder: row.folder.path.clone() };
    let bring2 = bring.clone();
    let k2 = key.clone();
    rsx! {
        div { class: "relative",
            div { class: "machine-row group flex gap-[9px] px-2.5 py-1.5 rounded-[7px] items-start cursor-pointer hover:bg-raised",
                "data-source": "{row.source}", "data-id": "{row.id}", "data-folder": "{row.folder.path}",
                "data-updated": "{crate::clock::parse_rfc3339(&row.updated_at).unwrap_or(0)}",
                "data-elsewhere": if row.open_elsewhere { "yes" } else { "no" },
                // Empty always (the host sends no terminal run); the checks read it to prove so.
                "data-terminal": row.terminal_run.clone().unwrap_or_default(),
                title: row.folder.path.clone(),
                onclick: move |_| menu.set(Some(k2.clone())),
                span { class: if row.resumable || row.open_elsewhere { "mt-0.5" } else { "mt-0.5 opacity-60" }, AgentIcon { kind: row.kind, size: 28 } }
                div { class: "min-w-0 flex-1",
                    div { class: "truncate text-fg", "{row.title}" }
                    div { class: if row.open_elsewhere { "session-meta text-[11.5px] text-green" } else { "session-meta truncate text-[11.5px] text-faint" }, "{meta}" }
                    if let Some(label) = add {
                        AddButton { label, on_click: move |_| on_intent.call(bring.clone()) }
                    }
                }
                if row.open_elsewhere {
                    span { class: "live-dot size-2 rounded-full mt-1.5 shrink-0 bg-green shadow-[0_0_0_3px_rgba(158,206,106,.2)] animate-pulse", title: "running elsewhere" }
                }
            }
            if open {
                if items.is_empty() || row.open_elsewhere {
                    // Nothing to do here: say why, the same way a menu would sit.
                    div { class: "fixed inset-0 z-30", onclick: move |_| menu.set(None) }
                    super::chat_actions::MenuBox { dialog: "why", class: "machine-why absolute top-[38px] left-[34px] right-1 z-40 rounded-[9px] border border-line2 bg-panel p-2.5 text-[12px] text-fg-dim shadow-[0_12px_30px_rgba(0,0,0,.5)]",
                        div { class: "flex items-center gap-2 pb-0.5",
                            span { class: "text-fg-strong font-semibold", if row.open_elsewhere { "Still running elsewhere" } else { "Can't be opened here" } }
                            super::chat_actions::CloseX { on_close: move |_| menu.set(None) }
                        }
                        "{row.note.clone().unwrap_or_default()}"
                        // Live elsewhere, it can still be brought in, to follow it here.
                        if let Some(label) = add.filter(|_| row.open_elsewhere) {
                            div { class: "pt-1.5",
                                AddButton { label, on_click: move |_| { menu.set(None); on_intent.call(bring2.clone()) } }
                            }
                        }
                    }
                } else {
                    ActionMenu { items, on_intent, at: "top-[38px] left-[60px]".to_owned(),
                        on_rename: move |_| {},
                        on_close: move |_| menu.set(None),
                    }
                }
            }
        }
    }
}

/// One session in the rail, and its sub-agents under it.
#[component]
fn SessionRow(
    session: SessionEntry,
    on: bool,
    name_folder: bool,
    archived_view: bool,
    now: i64,
    menu: Signal<Option<RowMenu>>,
    renaming: Signal<Option<(SessionId, bool)>>,
    /// "Add to this project", for a chat out of the tab's view (Recent).
    #[props(default)] add: Option<&'static str>,
    /// The open tab's project (its ⋯ menu offers Remove from this project).
    #[props(default)] project: Option<wire::Project>,
    on_intent: EventHandler<ChatIntent>,
) -> Element {
    let open_ctx_opt = try_use_context::<crate::components::open_box::OpenCtx>();
    let roll_ui_opt = try_use_context::<crate::features::roll::RollUiCtx>();
    let rethink_on = open_ctx_opt
        .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::CONTEXT_MENU_RETHINK));
    let mut menu = menu;
    let mut renaming = renaming;
    let s = session;
    let bring = ChatIntent::BringIn { source: "chat".into(), id: s.session_id.0.to_string(), folder: s.folder.path.clone() };
    let id = s.session_id.clone();
    let unified_attached = open_ctx_opt
        .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::UNIFIED_AGENT_IDENTITY))
        && roll_ui_opt.is_some_and(|r| r.attached_sessions.read().contains(id.0.as_ref()));
    let title = s.shown_name();
    let agent = s.agent.0.rsplit('/').next().unwrap_or(&s.agent.0).to_owned();
    let age = crate::clock::parse_rfc3339(&s.updated_at).map(|t| crate::clock::ago(t, now)).unwrap_or_default();
    let who = if name_folder { short_folder(&s.folder) } else { agent };
    let down = s.state == SessionState::Closed;
    // Its agents working, its own reply or not; and those that finished while no window
    // showed it, gone by itself once it is shown.
    let agents = s.agents_working();
    // Its background commands, its sub-agents' included, counted with them.
    let commands = s.commands_working();
    let unseen = s.finished_unseen();
    let (meta, meta_tone) = if let Some(app) = &s.elsewhere {
        (format!("Live in {app} · following"), "text-green")
    } else if let Some(at) = &s.archived_at {
        let when = crate::clock::parse_rfc3339(at).map(|t| crate::clock::when(t, now)).unwrap_or_default();
        (format!("{who} · archived {when}"), "text-faint")
    } else {
        match s.state {
            SessionState::WaitingOnYou => (format!("{who} · waiting on you"), "text-yellow"),
            SessionState::Working | SessionState::Idle | SessionState::Done | SessionState::Starting if agents + commands > 0 => {
                (format!("{who} · {} working", super::working_mark::things_word(agents, commands)), "text-blue")
            }
            SessionState::Working => (format!("{who} · working"), "text-blue"),
            SessionState::Closed => (format!("{who} · shut down · {age}"), "text-ghost"),
            _ => (format!("{who} · {age}"), "text-faint"),
        }
    };
    // Working (its reply or its agents) is the turning ring; the rest are still dots.
    let working = !down && (matches!(s.state, SessionState::Working | SessionState::Starting) || agents + commands > 0) && s.state != SessionState::WaitingOnYou;
    let dot = match s.state {
        SessionState::WaitingOnYou => "bg-yellow shadow-[0_0_0_3px_rgba(224,175,104,.18)]",
        SessionState::Working | SessionState::Starting => "bg-blue shadow-[0_0_0_3px_rgba(122,162,247,.18)]",
        SessionState::Done => "bg-green",
        SessionState::Idle | SessionState::Closed => "bg-ghost",
    };
    let is_renaming = renaming().as_ref().is_some_and(|(r, in_rail)| *r == id && *in_rail);
    let open_menu = menu().as_ref().map(|m| match m {
        RowMenu::Actions(x) if *x == id => Some(if rethink_on {
            super::chat_actions::chat_items_compact(&s, project.as_ref(), None, true, false)
        } else {
            let mut v = chat_items(&s, project.as_ref());
            // The list's own action, in its own group.
            v.push(super::chat_actions::MenuItem { label: "Add folder…", key: "", icon: "restore",
                intent: super::chat_actions::MenuAction::Intent(ChatIntent::AddFolder { project: None }) });
            v
        }),
        _ => None,
    }).flatten();
    let row_class = match (is_renaming, on, down || archived_view) {
        (true, true, _) => "rail-session group flex gap-[9px] px-2.5 py-1.5 rounded-[7px] items-start cursor-default bg-raised shadow-[inset_2px_0_0_var(--color-blue)]",
        (true, false, _) => "rail-session group flex gap-[9px] px-2.5 py-1.5 rounded-[7px] items-start cursor-default hover:bg-raised",
        (false, true, _) => "rail-session group flex gap-[9px] px-2.5 py-1.5 rounded-[7px] items-start cursor-pointer bg-raised shadow-[inset_2px_0_0_var(--color-blue)]",
        (false, false, true) => "rail-session group flex gap-[9px] px-2.5 py-1.5 rounded-[7px] items-start cursor-pointer hover:bg-raised",
        (false, false, false) => "rail-session group flex gap-[9px] px-2.5 py-1.5 rounded-[7px] items-start cursor-pointer hover:bg-raised",
    };
    let (rid, did, oid, restore_id) = (id.clone(), id.clone(), id.clone(), id.clone());
    rsx! {
        div { class: "relative",
            div {
                class: "{row_class}",
                "data-session": "{s.session_id.0}", "data-folder": "{s.folder.path}",
                "data-updated": "{crate::clock::parse_rfc3339(&s.updated_at).unwrap_or(0)}",
                // A chat dragged into a pane replaces it; onto a pane's edge, splits there.
                // Disabled while inline-renaming so click-drag selects text inside NameEdit.
                draggable: if is_renaming { "false" } else { "true" },
                ondragstart: {
                    let id = id.clone();
                    move |e: DragEvent| {
                        if is_renaming || super::chat_actions::drag_from_editable(&e) {
                            e.prevent_default();
                        } else if let Some(mut d) = try_consume_context::<super::PaneCtx>().map(|c| c.dragging) {
                            d.set(Some(super::Drag::Chat(id.clone())));
                        }
                    }
                },
                ondragend: move |_| {
                    if let Some(c) = try_consume_context::<super::PaneCtx>() {
                        let (mut d, mut z) = (c.dragging, c.drop_zone);
                        d.set(None);
                        z.set(None);
                    }
                },
                "data-state": if s.archived_at.is_some() { "archived" } else if down { "shut-down" } else { "live" },
                onclick: move |_| {
                    // Every chat shows on a click: a shut-down one with its history and
                    // Start and Archive on its bar; nothing is started.
                    on_intent.call(ChatIntent::Open { session_id: oid.clone() });
                },
                oncontextmenu: move |e| { e.prevent_default(); e.stop_propagation(); menu.set(Some(RowMenu::Actions(rid.clone()))) },
                span { class: if down && !archived_view { "mt-0.5 opacity-45" } else { "mt-0.5" }, super::icon_picker::ChatMark { icon: s.icon.clone(), kind: s.kind, size: 28, agent: s.agent.0.to_string() } }
                div { class: "min-w-0 flex-1",
                    if is_renaming {
                        NameEdit { initial: title.clone(), class: "text-[13px]".to_owned(),
                            on_done: move |r: Option<Option<String>>| {
                                renaming.set(None);
                                if let Some(name) = r {
                                    on_intent.call(ChatIntent::RenameChat { session_id: did.clone(), name });
                                    if let Some(mut rui) = roll_ui_opt {
                                        rui.bump_refresh();
                                    }
                                }
                            }
                        }
                        if unified_attached {
                            div { class: "rename-agent-sync-hint text-[10.5px] text-muted mt-0.5 truncate",
                                "Renames agent and active chat"
                            }
                        }
                    } else {
                        div { class: match (on, down && !archived_view) { (true, _) => "session-name truncate text-fg-strong font-semibold", (false, true) => "session-name truncate text-muted", _ => "session-name truncate text-fg" },
                            ondoubleclick: {
                                let id = id.clone();
                                move |e: MouseEvent| { e.stop_propagation(); menu.set(None); renaming.set(Some((id.clone(), true))) }
                            },
                            "{title}"
                        }
                    }
                    div { class: "flex items-baseline gap-1.5 min-w-0",
                        div { class: "session-meta truncate text-[11.5px] {meta_tone}", "{meta}" }
                        if unseen > 0 && !archived_view {
                            span { class: "chat-finished shrink-0 text-[11px] text-green/80",
                                title: "Its agents that finished while this chat was not on screen; showing the chat clears it",
                                "{unseen} finished"
                            }
                        }
                    }
                    if let Some(label) = add {
                        AddButton { label, on_click: move |_| on_intent.call(bring.clone()) }
                    }
                }
                if archived_view {
                    button { class: "restore-row hidden group-hover:inline-flex shrink-0 items-center gap-1 h-6 px-2 rounded-md border border-line2 bg-card text-fg text-[11.5px] cursor-pointer hover:border-blue",
                        onclick: move |e| { e.stop_propagation(); on_intent.call(ChatIntent::RestoreChat { session_id: restore_id.clone() }) },
                        Glyph { name: "restore" } "Restore"
                    }
                }
                // ⋯ on hover; the live dot otherwise (none when shut down or archived).
                button { class: "row-more hidden group-hover:grid shrink-0 size-6 place-items-center rounded-md text-muted hover:text-fg hover:bg-card cursor-pointer",
                    title: "Rename, shut down, archive",
                    onclick: {
                        let id = id.clone();
                        move |e: MouseEvent| { e.stop_propagation(); menu.set(Some(RowMenu::Actions(id.clone()))) }
                    },
                    "⋯"
                }
                if s.elsewhere.is_some() {
                    span { class: "live-dot group-hover:hidden size-2 rounded-full mt-1.5 shrink-0 bg-green shadow-[0_0_0_3px_rgba(158,206,106,.2)] animate-pulse", title: "running elsewhere" }
                } else if !down && !archived_view && working {
                    span { class: "group-hover:hidden mt-1 shrink-0 grid place-items-center size-3", super::WorkRing { colour: "var(--color-blue)", size: 10 } }
                } else if !down && !archived_view {
                    span { class: "group-hover:hidden size-2 rounded-full mt-1.5 shrink-0 {dot}" }
                }
            }
            if let Some(items) = open_menu {
                ActionMenu { items, on_intent,
                    at: "top-[30px] right-1".to_owned(),
                    on_rename: {
                        let id = id.clone();
                        move |_| renaming.set(Some((id.clone(), true)))
                    },
                    on_close: move |_| menu.set(None),
                }
            }
        }
        if !archived_view && (!s.subagents.is_empty() || !s.tasks.is_empty()) {
            div { class: "rail-subs", "data-parent": "{s.session_id.0}",
                RailSubagents { session: s.clone(), now, on_intent }
            }
        }
    }
}

/// A session's sub-agents in the rail. Running ones always show, one per row. Finished ones (done,
/// failed or stopped) fold into one "n done" line whenever Folding says sub-agents fold when they
/// finish (its default, and a folder's own value wins), even while the turn runs; the line expands on
/// a click, with a filter when there are many, and "clear". A click on any sub-agent opens its own
/// record, read-only (Ctrl-click: to the right). Dismissing only leaves the list.
#[component]
fn RailSubagents(session: wire::SessionEntry, now: i64, on_intent: EventHandler<ChatIntent>) -> Element {
    let mut expanded = use_signal(|| false);
    let mut filter = use_signal(String::new);
    let visible: Vec<wire::SubagentEntry> = session.subagents.iter().filter(|c| !c.dismissed).cloned().collect();
    // Working ones on their own rows; every finished one goes into the fold by itself (nothing is
    // left for the person to clear; one that finished out of view is counted on the chat's row instead).
    let running: Vec<wire::SubagentEntry> = visible.iter().filter(|c| c.state == "running").cloned().collect();
    let finished: Vec<wire::SubagentEntry> = visible.iter().filter(|c| c.state != "running").cloned().collect();
    // Background commands, shown the way the agents are: running ones on rows, finished ones in the fold.
    let tasks: Vec<wire::TaskEntry> = session.tasks.iter().filter(|t| !t.dismissed).cloned().collect();
    let tasks_running: Vec<wire::TaskEntry> = tasks.iter().filter(|t| t.running()).cloned().collect();
    let tasks_finished: Vec<wire::TaskEntry> = tasks.iter().filter(|t| !t.running()).cloned().collect();
    let folds = crate::prefs::folding_here(&session.folder.path).subagents == wire::WhenDone::Fold;
    let fold = folds && !(finished.is_empty() && tasks_finished.is_empty());
    let sid = session.session_id.clone();
    let all_finished: Vec<String> = finished.iter().map(|c| c.session_id.0.to_string()).chain(tasks_finished.iter().map(|t| t.id.clone())).collect();
    let n = finished.len() + tasks_finished.len();
    let q = filter().to_lowercase();
    let shown: Vec<wire::SubagentEntry> = finished.iter().filter(|c| q.is_empty() || c.title.to_lowercase().contains(&q)).cloned().collect();
    let shown_tasks: Vec<wire::TaskEntry> = tasks_finished.iter().filter(|t| q.is_empty() || t.name.to_lowercase().contains(&q)).cloned().collect();
    // Newest first, as they finished.
    let shown: Vec<wire::SubagentEntry> = if fold { shown.into_iter().rev().collect() } else { shown };
    let shown_tasks: Vec<wire::TaskEntry> = if fold { shown_tasks.into_iter().rev().collect() } else { shown_tasks };
    rsx! {
        for c in running.iter() {
            SubRow { key: "{c.session_id.0}", sub: c.clone(), parent: sid.clone(), colour: super::branches::SUB_COLOURS[session.subagent_colour(c.session_id.0.as_ref()).unwrap_or(0) as usize % 4], now, on_intent }
        }
        for t in tasks_running.iter() {
            TaskRow { key: "t{t.id}", task: t.clone(), parent: sid.clone(), now, on_intent }
        }
        if fold {
            div { class: "rail-done group flex gap-2 items-center ml-[17px] pl-3 pr-2.5 py-[3px] border-l border-line2 text-[12px] text-faint min-w-0 cursor-pointer hover:text-fg-dim",
                "data-done": "{n}", "aria-expanded": if expanded() { "true" } else { "false" },
                title: "Finished sub-agents and background commands: a click shows them",
                onclick: move |_| expanded.toggle(),
                span { class: "size-[7px] rounded-full bg-green/60 shrink-0" }
                span { class: "flex-1", if expanded() { "▾ " } else { "▸ " } "{n} done" }
                button { class: "rail-clear text-[11px] text-faint hover:text-fg cursor-pointer",
                    title: "Take the finished ones off the list (their cards stay in the thread)",
                    onclick: {
                        let sid = sid.clone();
                        let all = all_finished.clone();
                        move |e: MouseEvent| {
                            e.stop_propagation();
                            on_intent.call(ChatIntent::DismissSubagents { session_id: sid.clone(), children: all.clone() });
                        }
                    },
                    "clear"
                }
            }
            if expanded() && n > 10 {
                div { class: "ml-[17px] pl-3 pr-2.5 py-1 border-l border-line2",
                    input { class: "rail-done-filter w-full h-6 px-2 rounded-[6px] border border-line2 bg-bg text-fg text-[11.5px] outline-none focus:border-blue/70 placeholder:text-faint",
                        placeholder: "Filter {n} finished", value: "{filter}",
                        oninput: move |e| filter.set(e.value()),
                        onkeydown: move |e: KeyboardEvent| if e.key() == Key::Escape { e.stop_propagation(); filter.set(String::new()) },
                    }
                }
            }
        }
        if !fold || expanded() {
            for c in shown.iter() {
                div { key: "{c.session_id.0}", class: if fold { "ml-3" } else { "" },
                    SubRow { sub: c.clone(), parent: sid.clone(), colour: super::branches::SUB_COLOURS[session.subagent_colour(c.session_id.0.as_ref()).unwrap_or(0) as usize % 4], now, on_intent }
                }
            }
            for t in shown_tasks.iter() {
                div { key: "t{t.id}", class: if fold { "ml-3" } else { "" },
                    TaskRow { task: t.clone(), parent: sid.clone(), now, on_intent }
                }
            }
        }
    }
}

/// A background command under its chat: the ring while it runs, its name, its age; once it ends,
/// how. A click shows the chat with the command's card in view; finished ones can be dismissed.
#[component]
fn TaskRow(task: wire::TaskEntry, parent: SessionId, now: i64, on_intent: EventHandler<ChatIntent>) -> Element {
    let running = task.running();
    let age = crate::clock::parse_rfc3339(&task.started_at).map(|t| crate::clock::ago(t, now)).unwrap_or_default();
    let (pid, dpid, did) = (parent.clone(), parent.0.to_string(), task.id.clone());
    let card = task.tool_call_id.clone();
    let tone = match task.state.as_str() {
        "running" => "text-blue",
        "completed" => "text-faint",
        "failed" => "text-red/80",
        _ => "text-faint",
    };
    rsx! {
        div { class: "rail-task group flex gap-2 items-center ml-[17px] pl-3 pr-2.5 py-[3px] border-l border-line2 text-[12px] text-fg-dim min-w-0 cursor-pointer hover:text-fg",
            "data-task": "{task.id}", "data-state": "{task.state}",
            title: "{task.name} · a command in the background; a click shows its card",
            onclick: move |_| {
                on_intent.call(ChatIntent::Open { session_id: pid.clone() });
                if let Some(tc) = card.clone() {
                    spawn(async move {
                        crate::clock::sleep_ms(350).await;
                        let doc = web_sys::window().and_then(|w| w.document());
                        if let Some(el) = doc.and_then(|d| d.query_selector(&format!(".tool-card[data-tool-call='{tc}']")).ok().flatten()) {
                            el.scroll_into_view();
                        }
                    });
                }
            },
            if running {
                WorkRing { colour: "var(--color-purple)", size: 8, class: "sub-dot".to_owned() }
            } else {
                span { class: "sub-dot size-[7px] rounded-full shrink-0 bg-purple/60" }
            }
            span { class: "text-purple/80 font-mono text-[11px] shrink-0", "$" }
            span { class: "truncate flex-1 min-w-0 font-mono text-[11.5px]", "{task.name}" }
            span { class: if running { "text-[11px] shrink-0 {tone}" } else { "text-[11px] shrink-0 group-hover:hidden {tone}" },
                if running { "{age}" } else { "{task.end_word()}" }
            }
            if !running {
                button { class: "dismiss-sub hidden group-hover:inline text-faint hover:text-red text-[12px] leading-none shrink-0 cursor-pointer",
                    title: "Dismiss from the list (its card stays in the thread)",
                    onclick: move |e| {
                        e.stop_propagation();
                        on_intent.call(ChatIntent::DismissSubagents { session_id: dpid.clone().into(), children: vec![did.clone()] });
                    },
                    "×"
                }
            }
        }
    }
}

#[component]
/// `colour` is the sub-agent's own; the dot pulses while it works.
fn SubRow(sub: wire::SubagentEntry, parent: SessionId, colour: &'static str, now: i64, on_intent: EventHandler<ChatIntent>) -> Element {
    let running = sub.state == "running";
    let age = crate::clock::parse_rfc3339(&sub.started_at).map(|t| crate::clock::ago(t, now)).unwrap_or_default();
    // Its newest run: what opens.
    let cid = sub.latest();
    let pid = parent.clone();
    let (did, dpid) = (sub.session_id.0.to_string(), parent.0.to_string());
    rsx! {
        div { class: "rail-sub group flex gap-2 items-center ml-[17px] pl-3 pr-2.5 py-[3px] border-l border-line2 text-[12px] text-fg-dim min-w-0 cursor-pointer hover:text-fg",
            "data-sub": "{sub.session_id.0}", "data-state": if running { "running" } else { "done" },
            title: "{sub.title} · its own record, read-only (Ctrl-click: to the right)",
            onclick: move |e: MouseEvent| {
                on_intent.call(ChatIntent::ShowSubagent { parent: pid.clone(), child: cid.clone(), right: e.modifiers().ctrl() || e.modifiers().meta() });
            },
            if running {
                WorkRing { colour: colour.to_owned(), size: 8, class: "sub-dot".to_owned() }
            } else {
                span { class: "sub-dot size-[7px] rounded-full shrink-0", style: "background: {colour}" }
            }
            span { class: "truncate flex-1 min-w-0", "{sub.title}" }
            span { class: if running { "text-blue text-[11px] shrink-0" } else { "text-faint text-[11px] shrink-0 group-hover:hidden" },
                if running { "{age}" } else { "done" }
            }
            if !running {
                button { class: "dismiss-sub hidden group-hover:inline text-faint hover:text-red text-[12px] leading-none shrink-0 cursor-pointer",
                    title: "Dismiss from the list (its card stays in the thread)",
                    onclick: move |e| {
                        e.stop_propagation();
                        on_intent.call(ChatIntent::DismissSubagents { session_id: dpid.clone().into(), children: vec![did.clone()] });
                    },
                    "×"
                }
            }
        }
    }
}

/// "Add to this project" on a row in Recent: it brings the conversation into the tab's
/// view, shut down, starting nothing.
#[component]
fn AddButton(label: &'static str, on_click: EventHandler<()>) -> Element {
    rsx! {
        button { class: "add-to-view mt-1 inline-flex items-center gap-1 h-6 px-2 rounded-md border border-blue/50 bg-blue/10 text-blue text-[11.5px] cursor-pointer hover:bg-blue/20",
            title: "Bring it into this view, shut down; nothing is started",
            onclick: move |e| { e.stop_propagation(); on_click.call(()) },
            Glyph { name: "plus" } "{label}"
        }
    }
}

/// A row's folder, enough to recognise it: `~/…` when that is short, else its last two parts.
pub fn short_folder(f: &wire::Folder) -> String {
    // Safe-Share: by the one rule for paths in a window that is on.
    if crate::safeshare::masker().is_some() {
        return crate::safeshare::path(&f.path, false);
    }
    let shown = if f.display.is_empty() { f.path.as_str() } else { f.display.as_str() };
    if shown.chars().count() <= 24 {
        return shown.to_owned();
    }
    let parts: Vec<&str> = f.path.trim_end_matches('/').rsplit('/').filter(|p| !p.is_empty()).take(2).collect();
    match parts.as_slice() {
        [last, parent] => format!("{parent}/{last}"),
        [last] => (*last).to_owned(),
        _ => shown.to_owned(),
    }
}

/// A setting this browser window keeps (`sessionStorage`, like its window id).
pub(crate) fn window_flag(key: &str) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        web_sys::window().and_then(|w| w.session_storage().ok().flatten()).and_then(|s| s.get_item(key).ok().flatten()).as_deref() == Some("1")
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = key;
        false
    }
}

pub(crate) fn set_window_flag(key: &str, on: bool) {
    #[cfg(target_arch = "wasm32")]
    if let Some(s) = web_sys::window().and_then(|w| w.session_storage().ok().flatten()) {
        let _ = s.set_item(key, if on { "1" } else { "0" });
    }
    #[cfg(not(target_arch = "wasm32"))]
    let _ = (key, on);
}

/// A repository's copies inside its row (the six rules accepted): one folded line
/// "N copies · M merged" until opened (this window remembers); then one row per copy that needs
/// you (name, branch, badges; its chats under it); the merged, clean ones under "merged (n)", the
/// same shape, ghosted; Claude Code's copies marked. A copy gone from git's list is gone from here.
#[component]
fn RepoCopiesRows(
    copies: wire::RepoCopies,
    chats: std::collections::HashMap<String, Vec<SessionEntry>>,
    selected: Option<SessionId>,
    now: i64,
    menu: Signal<Option<RowMenu>>,
    renaming: Signal<Option<(SessionId, bool)>>,
    project: Option<wire::Project>,
    on_intent: EventHandler<ChatIntent>,
) -> Element {
    let pane_ctx = try_use_context::<super::PaneCtx>();
    let mut flags = use_signal(|| 0u32);
    let _ = flags();
    let root = copies.root.clone();
    let open_key = format!("agent-chat.copies.open.{root}");
    let merged_key = format!("agent-chat.copies.merged.{root}");
    let open = window_flag(&open_key);
    let merged_open = window_flag(&merged_key);
    let split = crate::copies::split(&copies, |p| chats.get(p).is_some_and(|v| v.iter().any(|s| s.archived_at.is_none())));
    let label = crate::copies::fold_label(split.needs.len(), split.merged.len());
    if label.is_empty() {
        return rsx! {};
    }
    let row = move |c: &wire::CopyRow, ghost: bool| {
        let path = c.path.clone();
        let ba_up = (c.ahead > 0).then(|| format!("↑{}", c.ahead));
        let branch = c.branch.clone().unwrap_or_else(|| "(detached)".into());
        let mine = chats.get(&c.path).cloned().unwrap_or_default();
        let tip = format!("{} · {}{}", c.path, branch, if c.behind > 0 { format!(" · {} behind", c.behind) } else { String::new() });
        rsx! {
            div { key: "{c.path}", class: "copy-block",
                div { class: if ghost { "copy-row flex flex-col gap-[1px] pl-[18px] pr-1.5 py-[5px] rounded-[7px] cursor-pointer text-muted hover:bg-raised" } else { "copy-row flex flex-col gap-[1px] pl-[18px] pr-1.5 py-[5px] rounded-[7px] cursor-pointer text-fg hover:bg-raised" },
                    "data-copy": "{c.path}", "data-merged": if ghost { "yes" } else { "no" },
                    "data-made-by": c.made_by.clone().unwrap_or_default(),
                    "data-removed": if c.removed { "yes" } else { "no" },
                    title: if c.removed { format!("{} · removed; its chats stay readable", c.path) } else { tip.clone() },
                    onclick: move |_| {
                        let pane = pane_ctx.clone().and_then(|p| { let w = p.ws.peek(); w.tabs.iter().find(|t| t.id == w.active).map(|t| t.focused.clone()) }).unwrap_or_default();
                        on_intent.call(ChatIntent::OpenCopy { pane, path: path.clone(), right: false });
                    },
                    div { class: "flex items-center gap-1.5 min-w-0 text-[12.5px]",
                        span { class: "truncate min-w-0", "{crate::safeshare::name(&c.path, &c.name, false)}" }
                        span { class: "ml-auto shrink-0 flex items-center gap-1.5",
                            if let Some(by) = &c.made_by {
                                span { class: "copy-mark inline-flex items-center gap-1 h-[17px] px-1.5 rounded-full border border-orange/40 text-orange text-[10.5px]",
                                    if let Some(kind) = crate::agents::copy_maker(by) {
                                        super::AgentIcon { kind, size: 11 }
                                    }
                                    "{by}"
                                }
                            }
                            if c.removed {
                                span { class: "copy-removed h-[17px] px-1.5 rounded-full border border-line2 text-muted text-[10.5px] grid place-items-center", "worktree removed" }
                            }
                            if c.uncommitted > 0 {
                                span { class: "copy-uncommitted h-[17px] px-1.5 rounded-full border border-yellow/40 bg-yellow/10 text-yellow text-[10.5px] grid place-items-center", "{c.uncommitted} uncommitted" }
                            }
                            if let Some(up) = ba_up.clone() {
                                span { class: "copy-ahead font-mono text-green text-[11px]", title: "{c.ahead} commits not merged back", "{up}" }
                            }
                        }
                    }
                    div { class: "flex items-center gap-1 text-faint text-[11px] min-w-0",
                        BranchIcon { size: 11 }
                        span { class: "truncate", "{branch}" }
                    }
                }
                if !mine.is_empty() {
                    div { class: "copy-chats pl-3", "data-copy": "{c.path}",
                        for s in mine.into_iter().filter(|s| s.archived_at.is_none()) {
                            SessionRow { key: "{s.session_id.0}", session: s.clone(), on: selected.as_ref() == Some(&s.session_id),
                                name_folder: false, archived_view: false, now, menu, renaming, project: project.clone(), on_intent }
                        }
                    }
                }
            }
        }
    };
    let (ok1, mk1) = (open_key.clone(), merged_key.clone());
    rsx! {
        div { class: "copies-fold flex items-center gap-[7px] ml-2.5 mr-1 px-2 py-[4px] rounded-[7px] text-muted text-[12px] cursor-pointer hover:bg-raised hover:text-fg",
            "data-root": "{root}", "data-open": if open { "yes" } else { "no" },
            title: if open { "Fold this repository's copies" } else { "This repository's copies (git worktrees)" },
            onclick: move |_| { set_window_flag(&ok1, !open); flags += 1; },
            span { class: "w-2.5 text-faint text-[10px]", if open { "▾" } else { "▸" } }
            span { class: "text-purple", super::CopyIcon { size: 13 } }
            span { class: "copies-label", "{label}" }
        }
        if open {
            div { class: "copies-list ml-3 border-l border-line2 pl-0.5 flex flex-col",
                for c in split.needs.iter() { {row(c, false)} }
                if !split.merged.is_empty() {
                    div { class: "copies-merged flex items-center gap-[7px] pl-2 pr-1 py-[4px] rounded-[7px] text-muted text-[12px] cursor-pointer hover:bg-raised hover:text-fg",
                        "data-root": "{root}", "data-open": if merged_open { "yes" } else { "no" },
                        onclick: move |_| { set_window_flag(&mk1, !merged_open); flags += 1; },
                        span { class: "w-2.5 text-faint text-[10px]", if merged_open { "▾" } else { "▸" } }
                        span { "merged ({split.merged.len()})" }
                    }
                    if merged_open {
                        div { class: "copies-merged-list mx-1 mb-1 rounded-[8px] border border-dashed border-line2 bg-bg/40 py-0.5 opacity-80",
                            for c in split.merged.iter() { {row(c, true)} }
                        }
                    }
                }
            }
        }
    }
}

/// Toggle an agent kind inside the multi-select sidebar filter (Lock-In #2):
/// - From `All agents` (empty): 1-click narrows directly to `[k]`.
/// - When non-empty: clicking an unselected agent adds it; clicking a selected agent removes it
///   (removing the last selected agent returns cleanly to `All agents`).
fn toggle_agent_filter(selected: &mut Vec<AgentKind>, k: AgentKind) {
    if selected.is_empty() {
        selected.push(k);
    } else if let Some(pos) = selected.iter().position(|x| *x == k) {
        selected.remove(pos);
    } else {
        selected.push(k);
    }
}

#[cfg(test)]
mod folder_tests {
    use super::{short_folder, toggle_agent_filter};
    use wire::AgentKind;

    fn f(path: &str, display: &str) -> wire::Folder {
        wire::Folder { path: path.into(), name: path.rsplit('/').next().unwrap().into(), display: display.into(), branch: None }
    }

    #[test]
    fn a_rows_folder_is_recognisable() {
        assert_eq!(short_folder(&f("/home/me/proj", "~/proj")), "~/proj");
        assert_eq!(short_folder(&f("/home/alice/workspace/apps/my-project", "~/workspace/apps/my-project")), "apps/my-project");
        assert_eq!(short_folder(&f("/srv/x", "")), "/srv/x");
    }

    #[test]
    fn multi_select_agent_filter_narrows_from_all_and_resets_cleanly() {
        let a = AgentKind::read("alpha");
        let b = AgentKind::read("beta");
        let mut sel = Vec::new();
        // 1-click narrow from All agents -> [a]
        toggle_agent_filter(&mut sel, a);
        assert_eq!(sel, vec![a]);
        // 2nd click adds [b] -> [a, b]
        toggle_agent_filter(&mut sel, b);
        assert_eq!(sel, vec![a, b]);
        // Unchecking [a] leaves [b]
        toggle_agent_filter(&mut sel, a);
        assert_eq!(sel, vec![b]);
        // Unchecking last [b] resets cleanly to All agents (empty)
        toggle_agent_filter(&mut sel, b);
        assert!(sel.is_empty());
    }
}
