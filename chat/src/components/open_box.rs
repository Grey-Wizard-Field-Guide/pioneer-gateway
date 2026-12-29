//! One way in ( part 1): the Open… box and the one folder chooser.
//!
//! Open… (`Ctrl K`, and a visible field in the top bar) searches chats here, archived chats,
//! conversations on this machine (never terminal runs), folders and the page's actions, with
//! this tab's results first. `Enter` shows the result in the focused pane, `Ctrl Enter` to the right;
//! the selected row shows its other actions as buttons, and `Tab` moves between them.
//!
//! The folder chooser is the same box in folder mode. New chat, Add folder and a Git or Code view
//! with no folder all ask here: the folder of the pane you came from, this tab's folders, git
//! folders on this machine by name, then Browse. Nothing is bound until you pick.

use agent_client_protocol_schema::v1::SessionId;
use dioxus::prelude::*;
use wire::{DirListing, Folders, RecentPage, RecentRow, Registry, SessionEntry, SessionState};

use super::{
    AgentIcon, BranchIcon, FolderIcon, PaneCtx,
    chat_actions::{CloseX, Glyph, focus_on_mount},
    workspace_view::{active, project_of},
};
use crate::model::{AddTarget, ChatIntent, FolderPurpose, OpenMode, PageAction};

/// What the box needs besides the panes' context.
#[derive(Clone, Copy)]
pub struct OpenCtx {
    pub registry: ReadSignal<Registry>,
    pub dirs: ReadSignal<Option<DirListing>>,
    pub folders: ReadSignal<Folders>,
    pub found: ReadSignal<Option<RecentPage>>,
    pub mode: Signal<Option<OpenMode>>,
}

/// The page's actions as Open… lists them, each with its key (none is keyboard-only). `true`: it
/// acts on the focused chat, so it is listed only when the focused pane holds one.
pub const PAGE_ACTIONS: &[(PageAction, &str, &str, bool)] = &[
    (PageAction::NewChat, "New chat…", "Ctrl N", false),
    (PageAction::AddFolder, "Add folder…", "", false),
    (PageAction::SplitRight, "Split right", "Alt \\", false),
    (PageAction::SplitDown, "Split down", "Alt -", false),
    (PageAction::FloatPane, "Float pane, or put it back", "Alt P", false),
    (PageAction::ClosePane, "Close pane", "Alt W", false),
    (PageAction::PrevPane, "Previous pane", "Alt [", false),
    (PageAction::NextPane, "Next pane", "Alt ]", false),
    (PageAction::PrevChat, "Previous chat in the list", "Alt ↑", false),
    (PageAction::NextChat, "Next chat in the list", "Alt ↓", false),
    (PageAction::Review, "Review this chat's changes", "Alt R", true),
    (PageAction::FolderSettings, "This folder's settings", "Alt F", true),
    (PageAction::Attach, "Attach images or files to this chat", "Alt U", true),
    (PageAction::ToggleRail, "Hide or show the list", "Ctrl B", false),
    (PageAction::Rename, "Rename this chat", "F2", true),
    (PageAction::Shutdown, "Shut down this chat", "Alt S", true),
    (PageAction::Archive, "Archive this chat", "Alt A", true),
    (PageAction::ToLatest, "Back to the latest in this chat", "Ctrl End", true),
    (PageAction::Shortcuts, "Keyboard shortcuts", "?", false),
    (PageAction::SafeShare, "Privacy mode for this window", "Alt H", false),
    (PageAction::Settings, "Settings", "Ctrl ,", false),
    (PageAction::TextBigger, "Larger text (all three sizes)", "Ctrl +", false),
    (PageAction::TextSmaller, "Smaller text (all three sizes)", "Ctrl −", false),
    (PageAction::TextReset, "Usual text sizes", "Ctrl 0", false),
];


fn words_match(q: &str, hay: &[&str]) -> bool {
    let q = q.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let h = hay.join(" ").to_lowercase();
    q.split_whitespace().all(|w| h.contains(w))
}

fn age(at: &str) -> String {
    crate::clock::parse_rfc3339(at).map(|t| crate::clock::ago(t, crate::clock::now_secs())).unwrap_or_default()
}

fn short(path: &str) -> String {
    match std::env::var("HOME").ok().filter(|h| !h.is_empty()) {
        Some(h) if path.starts_with(&h) => format!("~{}", &path[h.len()..]),
        _ => crate::components::settings::home_short(path),
    }
}

fn name_of(path: &str) -> String {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path).to_owned()
}

/// The folder a pane shows: its view's, or its chat's.
pub fn pane_folder_of(ctx: &PaneCtx, pane: &str) -> Option<String> {
    let w = ctx.ws.read();
    let l = active(&w)?;
    if let Some(Some(wd)) = crate::workspace::widget_of(l, pane) {
        return Some(wd.folder).filter(|f| !f.is_empty() && f != wire::PROJECT_FOLDERS);
    }
    let sid = crate::workspace::find(l, pane).flatten()?;
    // A read-only talk (a harness talk) is not in the chat list; its log knows its folder.
    ctx.sessions.read().sessions.iter().find(|e| e.session_id.0.as_ref() == sid).map(|e| e.folder.path.clone())
        .or_else(|| ctx.log_index.read().get(&SessionId::new(sid.clone())).map(|l| l.entry.read().folder.path.clone()))
        .filter(|f| !f.is_empty())
}

/// This tab's folders: a project's, or (in Everything) the folders of the chats here and the
/// folders added to the list, the most recently used first.
pub fn tab_folders(ctx: &PaneCtx, folders: &Folders) -> Vec<String> {
    let w = ctx.ws.read();
    if let Some(tab) = active(&w) {
        if let Some(p) = project_of(&w, tab) {
            return p.folders.clone();
        }
    } else if crate::agents::on(wire::devflags::PROJECT_FIRST_WORKSPACES) {
        return Vec::new();
    }
    let mut chats: Vec<&SessionEntry> = Vec::new();
    let s = ctx.sessions.read();
    chats.extend(s.sessions.iter().filter(|e| e.archived_at.is_none() && !e.folder.path.is_empty()));
    chats.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    let mut v: Vec<String> = Vec::new();
    for e in chats {
        if !v.contains(&e.folder.path) {
            v.push(e.folder.path.clone());
        }
    }
    for f in folders.folders.iter().filter(|f| f.listed == Some(true)) {
        if !v.contains(&f.path) {
            v.push(f.path.clone());
        }
    }
    v.retain(|p| !folders.folders.iter().any(|f| f.path == *p && f.listed == Some(false)));
    v
}

fn branch_of(reg: &Registry, sessions: &[SessionEntry], path: &str) -> Option<String> {
    reg.recent_folders.iter().chain(reg.machine_folders.iter()).find(|f| f.path == path).and_then(|f| f.branch.clone())
        .or_else(|| sessions.iter().find(|e| e.folder.path == path).and_then(|e| e.folder.branch.clone()))
}

/// One row of the box.
#[derive(Clone, PartialEq)]
enum Item {
    Chat(SessionEntry),
    Found(RecentRow),
    Folder(String),
    Action(PageAction, &'static str, String),
}

/// A row's actions: (label, key shown, what it does).
#[derive(Clone, PartialEq)]
enum Do {
    ShowChat(SessionId, bool),
    Import(RecentRow, bool),
    ReadOnly(RecentRow),
    Elsewhere(String),
    View(&'static str, String, bool),
    NewChatIn(String),
    AddTo(String),
    /// "Add to this project": (source, id, folder); shut down, nothing started.
    BringIn(String, String, String),
    Act(PageAction),
}

fn actions_of(it: &Item, project: Option<&wire::Project>, in_tab: bool) -> Vec<(String, &'static str, Do)> {
    let add_label = || if project.is_some() { "Add to this project".to_owned() } else { "Add to the list".to_owned() };
    let bring = |r: &RecentRow| crate::agents::source_label(&r.source).is_some_and(|x| x.1).then(|| (add_label(), "", Do::BringIn(r.source.clone(), r.id.clone(), r.folder.path.clone())));
    match it {
        Item::Chat(e) => {
            let mut v = vec![
                ("Open".into(), "Enter", Do::ShowChat(e.session_id.clone(), false)),
                ("To the right".into(), "Ctrl Enter", Do::ShowChat(e.session_id.clone(), true)),
            ];
            // A chat out of this project's view can be brought in.
            if e.archived_at.is_none() && !crate::workspace::chat_in_view(project, e) {
                v.push((add_label(), "", Do::BringIn("chat".into(), e.session_id.0.to_string(), e.folder.path.clone())));
            }
            v
        }
        Item::Found(r) if r.open_elsewhere => {
            let mut v = vec![("Why not".into(), "Enter", Do::Elsewhere(r.note.clone().unwrap_or_else(|| "It is open in another app: close it there first.".into())))];
            v.extend(bring(r));
            v
        }
        Item::Found(r) if r.resumable => {
            let mut v = vec![
                ("Bring in and start".into(), "Enter", Do::Import(r.clone(), false)),
                ("To the right".into(), "Ctrl Enter", Do::Import(r.clone(), true)),
            ];
            v.extend(bring(r));
            v
        }
        Item::Found(r) => vec![("Open read-only".into(), "Enter", Do::ReadOnly(r.clone()))],
        Item::Folder(f) => {
            let mut v = vec![
                ("Git".into(), "Enter", Do::View("git", f.clone(), false)),
                ("Git to the right".into(), "Ctrl Enter", Do::View("git", f.clone(), true)),
                ("Code".into(), "", Do::View("code", f.clone(), false)),
                ("New chat here".into(), "", Do::NewChatIn(f.clone())),
            ];
            if !in_tab {
                v.push((match project {
                    Some(p) => format!("Add to {}", p.name),
                    None => "Add to the list".into(),
                }, "", Do::AddTo(f.clone())));
            }
            v
        }
        Item::Action(a, _, _) => vec![("Run".into(), "Enter", Do::Act(*a))],
    }
}

/// The box, over the page: anything, or a folder for New chat or Add folder.
#[component]
pub fn OpenBox(mode: OpenMode, on_close: EventHandler<()>) -> Element {
    match mode {
        OpenMode::Anything => rsx! { AnythingBox { on_close } },
        OpenMode::Folder(purpose) => rsx! {
            div { class: "open-overlay fixed inset-0 z-30 bg-bg/60", onclick: move |_| on_close.call(()),
                div { class: "absolute left-1/2 -translate-x-1/2 top-[56px] w-[640px] max-w-[calc(100%-40px)]",
                    onclick: move |e| e.stop_propagation(),
                    FolderChooser { purpose, inline: false, on_close }
                }
            }
        },
    }
}

#[component]
fn AnythingBox(on_close: EventHandler<()>) -> Element {
    let ctx = use_context::<PaneCtx>();
    let octx = use_context::<OpenCtx>();
    let on_intent = ctx.on_intent;
    let mut query = use_signal(String::new);
    let mut sel = use_signal(|| 0usize);
    let mut act = use_signal(|| 0usize);
    let mut generation = use_hook(|| CopyValue::new(0u64));
    // Ask the machine for the query, a moment after the typing stops.
    use_effect(move || {
        let q = query();
        *generation.write() += 1;
        let g = *generation.peek();
        spawn(async move {
            crate::clock::sleep_ms(if q.is_empty() { 0 } else { 160 }).await;
            if *generation.peek() == g {
                on_intent.call(ChatIntent::SearchMachine { query: q });
            }
        });
    });
    let q = query();
    let typed = !q.trim().is_empty();
    let reg = octx.registry.read().clone();
    let project_first = reg.dev_flags.on(wire::devflags::PROJECT_FIRST_WORKSPACES);
    let w = ctx.ws.read();
    let tab = active(&w).cloned();
    let project = tab.as_ref().and_then(|t| project_of(&w, t)).cloned();
    let visible_projects: Vec<wire::Project> = w
        .projects
        .iter()
        .filter(|p| !crate::safeshare::project_absent(Some(p.id.as_str())))
        .cloned()
        .collect();
    drop(w);
    let no_project = project_first && tab.is_none();
    let tab_set = tab_folders(&ctx, &octx.folders.read());
    // Safe-Share: a private project's chats, conversations and folders are absent in a window that is on.
    let sessions: Vec<SessionEntry> = ctx.sessions.read().sessions.iter().filter(|e| !crate::safeshare::absent_entry(e)).cloned().collect();
    let in_tab = |p: &str| tab_set.iter().any(|f| f == p);
    let project_badge_of = |sid: &str| -> Option<String> {
        if !project_first {
            return None;
        }
        if let Some(ref cur_p) = project {
            if cur_p.has(sid) {
                return Some(cur_p.name.clone());
            }
        }
        visible_projects
            .iter()
            .find(|p| p.has(sid))
            .map(|p| p.name.clone())
    };
    // Chats here, this tab's first.
    let mut chats: Vec<SessionEntry> = sessions.iter().filter(|e| e.archived_at.is_none() && words_match(&q, &[&e.shown_name(), &e.folder.path, e.agent.0.as_str(), e.session_id.0.as_ref()])).cloned().collect();
    chats.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    // Working or waiting on you first.
    let (busy, chats): (Vec<_>, Vec<_>) = chats.into_iter().partition(|e| matches!(e.state, SessionState::Working | SessionState::WaitingOnYou));
    // In a project, its view's chats first; under `project-first-workspaces`, search all visible projects too.
    let (mut here, mut other): (Vec<_>, Vec<_>) = if no_project {
        (Vec::new(), chats)
    } else {
        chats.into_iter().partition(|e| crate::workspace::chat_in_view(project.as_ref(), e))
    };
    let lim = if typed { 20 } else { 6 };
    here.truncate(lim);
    other.truncate(if project_first {
        lim
    } else if project.is_some() {
        lim / 2
    } else {
        0
    });
    let mut archived: Vec<SessionEntry> = if typed {
        sessions.iter().filter(|e| e.archived_at.is_some() && words_match(&q, &[&e.shown_name(), &e.folder.path, e.agent.0.as_str()])).cloned().collect()
    } else {
        vec![]
    };
    archived.sort_by(|a, b| b.archived_at.cmp(&a.archived_at));
    archived.truncate(10);
    let page = octx.found.read().clone();
    let mut found: Vec<RecentRow> = page.as_ref().map(|p| p.rows.iter().filter(|r| r.entry.is_none() && !crate::safeshare::absent(Some(&r.id), &[&r.folder.path])).cloned().collect()).unwrap_or_default();
    found.sort_by_key(|r| !in_tab(&r.folder.path));
    found.truncate(if typed { 20 } else { 6 });
    // Folders: this tab's, then the machine's git folders by name.
    let mut folder_list: Vec<String> = tab_set.iter().filter(|f| words_match(&q, &[f]) && !crate::safeshare::absent(None, &[f])).cloned().collect();
    if typed {
        for f in reg.machine_folders.iter() {
            if !folder_list.contains(&f.path) && words_match(&q, &[&f.name, &f.path]) && !crate::safeshare::absent(None, &[&f.path]) {
                folder_list.push(f.path.clone());
            }
        }
    }
    folder_list.truncate(if typed { 12 } else { 6 });
    let focused = tab.as_ref().and_then(|t| crate::workspace::find(t, &t.focused).flatten());
    let focused_chat = focused.is_some();
    // Review changes only for a chat whose agent keeps snapshots the host reads.
    let focused_reviews = focused.as_ref().and_then(|sid| sessions.iter().find(|e| e.session_id.0.as_ref() == sid.as_str())).is_some_and(|e| crate::agents::reviews(&e.agent.0));
    let mut actions: Vec<Item> = PAGE_ACTIONS.iter()
        .filter(|(a, _, _, _)| *a != PageAction::Review || focused_reviews)
        .filter(|(a, _, _, _)| !no_project || !matches!(a, PageAction::NewChat | PageAction::AddFolder))
        .filter(|(_, label, key, chat)| (!chat || focused_chat) && words_match(&q, &[label, key]))
        .map(|(a, label, key, _)| Item::Action(*a, key, (*label).to_owned()))
        .collect();
    let roll_on = reg.dev_flags.on(wire::devflags::ROLL_AGENT_PREVIEW);
    let hub_on = reg.dev_flags.on(wire::devflags::PIONEER_HUB_PREVIEW);
    if roll_on && words_match(&q, &["Agent Roster", "Agents", "Roll"]) {
        actions.push(Item::Action(PageAction::OpenAgentRoster, "", "Agent Roster".to_owned()));
    }
    if hub_on && words_match(&q, &["Pioneer Hub", "Hub", "Board", "Priorities"]) {
        actions.push(Item::Action(PageAction::OpenPioneerHub, "", "Pioneer Hub".to_owned()));
    }
    // Each section of Settings by name.
    for s in crate::model::Section::listed() {
        if s == crate::model::Section::Agents && !roll_on {
            continue;
        }
        if s == crate::model::Section::Hub && !hub_on {
            continue;
        }
        let label = format!("Settings: {}", s.name());
        if typed && words_match(&q, &[&label]) {
            actions.push(Item::Action(PageAction::SettingsAt(s), "", label));
        }
    }
    {
        let w = ctx.ws.read();
        for (i, t) in w.tabs.iter().filter(|t| !crate::safeshare::project_absent(t.project.as_deref())).enumerate().take(9) {
            let name = match &t.project {
                Some(pid) => w.projects.iter().find(|p| p.id == *pid).map(|p| p.name.clone()).unwrap_or_default(),
                None => "All projects".into(),
            };
            let label = format!("Go to tab {} · {name}", i + 1);
            let key = ["Ctrl Alt 1", "Ctrl Alt 2", "Ctrl Alt 3", "Ctrl Alt 4", "Ctrl Alt 5", "Ctrl Alt 6", "Ctrl Alt 7", "Ctrl Alt 8", "Ctrl Alt 9"][i];
            if words_match(&q, &[&label, key]) {
                actions.push(Item::Action(PageAction::GoTab(i), key, label));
            }
        }
    }
    if !typed {
        actions.truncate(4);
    }
    // The groups, in order; one flat list for the arrows.
    let here_name = match &project {
        Some(p) => format!("In {}", p.name),
        None => if typed { "Chats here".to_owned() } else { "Recent · chats here".to_owned() },
    };
    let mut groups: Vec<(&'static str, String, String, Vec<Item>)> = Vec::new();
    if !busy.is_empty() {
        groups.push(("busy", "Working or waiting on you".into(), String::new(), busy.into_iter().map(Item::Chat).collect()));
    }
    groups.push(("chats", here_name, String::new(), here.into_iter().map(Item::Chat).collect()));
    if !other.is_empty() {
        groups.push(("other", "Other chats".into(), String::new(), other.into_iter().map(Item::Chat).collect()));
    }
    groups.push(("archived", "Archived".into(), String::new(), archived.into_iter().map(Item::Chat).collect()));
    groups.push(("machine", "On this machine".into(), "not brought in yet".into(), found.into_iter().map(Item::Found).collect()));
    groups.push(("folders", "Folders".into(), String::new(), folder_list.into_iter().map(Item::Folder).collect()));
    groups.push(("actions", "Actions".into(), String::new(), actions));
    groups.retain(|g| !g.3.is_empty());
    let flat: Vec<Item> = groups.iter().flat_map(|g| g.3.iter().cloned()).collect();
    let n = flat.len();
    let cur = sel().min(n.saturating_sub(1));
    let cur_acts = flat.get(cur).map(|it| actions_of(it, project.as_ref(), match it { Item::Folder(f) => in_tab(f), _ => true })).unwrap_or_default();
    let a_cur = act().min(cur_acts.len().saturating_sub(1));
    let run = {
        let project = project.clone();
        move |d: Do| {
            on_close.call(());
            run_do(d, on_intent, project.as_ref().map(|p| p.id.clone()));
        }
    };
    let run_keys = run.clone();
    let keys_acts = cur_acts.clone();
    // Each group's rows: their place in the whole list, key, item, project badge, whether chosen, its actions, its first action.
    let prepared: Vec<(String, String, String, Vec<(usize, String, Item, Option<String>, bool, Vec<(String, &'static str, Do)>, Option<Do>)>)> = {
        let mut i0 = 0usize;
        groups
            .iter()
            .cloned()
            .map(|(gid, title, right, items)| {
                let rows = items
                    .iter()
                    .cloned()
                    .enumerate()
                    .map(|(k, it)| {
                        let i = i0 + k;
                        let on = i == cur;
                        let badge = match &it {
                            Item::Chat(e) => project_badge_of(e.session_id.0.as_ref()),
                            _ => None,
                        };
                        let first = actions_of(&it, project.as_ref(), match &it { Item::Folder(f) => in_tab(f), _ => true }).into_iter().next().map(|a| a.2);
                        let acts = if on { cur_acts.clone() } else { vec![] };
                        (i, row_key(&it), it, badge, on, acts, first)
                    })
                    .collect::<Vec<_>>();
                i0 += items.len();
                (gid.to_string(), title.to_string(), right.to_string(), rows)
            })
            .collect()
    };
    rsx! {
        div { class: "open-overlay fixed inset-0 z-30 bg-bg/60", onclick: move |_| on_close.call(()),
            div { "data-dialog": "open", class: "open-box absolute left-1/2 -translate-x-1/2 top-[56px] w-[720px] max-w-[calc(100%-40px)] max-h-[calc(100vh-90px)] flex flex-col rounded-[12px] border border-line2 bg-panel shadow-[0_24px_60px_rgba(0,0,0,.55)] overflow-hidden",
                onclick: move |e| e.stop_propagation(),
                div { class: "h-[48px] shrink-0 flex items-center gap-2.5 px-4 border-b border-line",
                    span { class: "text-muted", Glyph { name: "search" } }
                    input { class: "open-input flex-1 min-w-0 bg-transparent outline-none text-fg-strong text-[14px] placeholder:text-faint",
                        placeholder: "Open a chat, folder or conversation…",
                        value: "{q}",
                        onmounted: focus_on_mount,
                        oninput: move |e| { query.set(e.value()); sel.set(0); act.set(0); },
                        onkeydown: move |e: KeyboardEvent| {
                            let ctrl = e.modifiers().ctrl() || e.modifiers().meta();
                            match e.key() {
                                Key::Escape => { e.prevent_default(); e.stop_propagation(); on_close.call(()); }
                                Key::ArrowDown => { e.prevent_default(); e.stop_propagation(); sel.set((cur + 1).min(n.saturating_sub(1))); act.set(0); }
                                Key::ArrowUp => { e.prevent_default(); e.stop_propagation(); sel.set(cur.saturating_sub(1)); act.set(0); }
                                Key::Tab => {
                                    e.prevent_default();
                                    e.stop_propagation();
                                    let m = keys_acts.len().max(1);
                                    act.set(if e.modifiers().shift() { (a_cur + m - 1) % m } else { (a_cur + 1) % m });
                                }
                                Key::Enter => {
                                    e.prevent_default();
                                    e.stop_propagation();
                                    let pick = if ctrl { keys_acts.iter().find(|a| a.1 == "Ctrl Enter").or(keys_acts.get(a_cur)) } else { keys_acts.get(a_cur) };
                                    if let Some((_, _, d)) = pick {
                                        run_keys(d.clone());
                                    }
                                }
                                _ => {}
                            }
                        },
                    }
                    CloseX { on_close: move |_| on_close.call(()) }
                }
                div { class: "open-list flex-1 min-h-0 overflow-y-auto py-1",
                    if flat.is_empty() {
                        div { class: "px-4 py-6 text-faint text-[12.5px]", "Nothing matches." }
                    }
                    // Keyed by what each group and row is, not its place: rows re-sort as chats
                    // elsewhere move on, and a row's element and buttons must stay its own. The keys sit on
                    // the loops' own roots, where Dioxus reads them.
                    for (gid, title, right, rows) in prepared {
                        div { key: "{gid}", class: "open-group", "data-group": "{gid}",
                            div { class: "flex items-center px-4 pt-2.5 pb-1 text-faint text-[10.5px] font-bold tracking-[.12em] uppercase",
                                span { "{title}" }
                                span { class: "ml-auto normal-case tracking-normal font-normal text-[11px]", "{right}" }
                            }
                            for (i, rk, it, badge, on, acts, first) in rows {
                                OpenRow { key: "{rk}", item: it, project_badge: badge, on, acts, act_on: a_cur, reg: reg.clone(),
                                    on_hover: move |_| if sel() != i { sel.set(i); act.set(0); },
                                    on_do: {
                                        let run = run.clone();
                                        move |d: Option<Do>| if let Some(d) = d.or(first.clone()) { run(d) }
                                    },
                                }
                            }
                        }
                    }
                }
                div { class: "h-[38px] shrink-0 flex items-center gap-2 px-3 border-t border-line text-faint text-[11.5px]",
                    span { class: "kbd", "Enter" } "open here"
                    span { class: "kbd ml-2", "Ctrl Enter" } "open to the right"
                    span { class: "kbd ml-2", "Tab" } "more actions"
                }
            }
        }
    }
}

fn run_do(d: Do, on_intent: EventHandler<ChatIntent>, project: Option<String>) {
    match d {
        Do::ShowChat(session_id, right) => on_intent.call(ChatIntent::OpenIn { session_id, dir: right.then_some(wire::SplitDir::Row) }),
        Do::Import(r, right) => {
            if right {
                on_intent.call(ChatIntent::Act(PageAction::SplitRight));
            }
            on_intent.call(ChatIntent::ImportChat { source: r.source, id: r.id });
        }
        Do::ReadOnly(r) => on_intent.call(ChatIntent::OpenReadOnly { row: r }),
        Do::Elsewhere(_) => {}
        Do::View(kind, folder, right) => on_intent.call(ChatIntent::ViewFolder { kind: wire::WidgetKind::new(kind), folder, right }),
        Do::NewChatIn(folder) => on_intent.call(ChatIntent::NewChatIn { folder }),
        Do::AddTo(path) => on_intent.call(ChatIntent::FolderPicked {
            purpose: FolderPurpose::Add(match project {
                Some(p) => AddTarget::Project(p),
                None => AddTarget::List,
            }),
            path,
        }),
        Do::Act(a) => on_intent.call(ChatIntent::Act(a)),
        Do::BringIn(source, id, folder) => on_intent.call(ChatIntent::BringIn { source, id, folder }),
    }
}

/// A row's identity in the list: its kind and id.
fn row_key(it: &Item) -> String {
    match it {
        Item::Chat(e) => format!("chat:{}", e.session_id.0),
        Item::Found(r) => format!("found:{}:{}", r.source, r.id),
        Item::Folder(f) => format!("folder:{f}"),
        Item::Action(_, k, l) => format!("action:{k}:{l}"),
    }
}

#[component]
fn OpenRow(
    item: Item,
    #[props(default)] project_badge: Option<String>,
    on: bool,
    acts: Vec<(String, &'static str, Do)>,
    act_on: usize,
    reg: Registry,
    on_hover: EventHandler<()>,
    on_do: EventHandler<Option<Do>>,
) -> Element {
    let (kind, id) = match &item {
        Item::Chat(e) => (if e.archived_at.is_some() { "archived" } else { "chat" }, e.session_id.0.to_string()),
        Item::Found(r) => ("found", format!("{}:{}", r.source, r.id)),
        Item::Folder(f) => ("folder", f.clone()),
        Item::Action(_, k, l) => ("action", if k.is_empty() { l.clone() } else { k.to_string() }),
    };
    let cls = if on { "open-row group flex items-center gap-2.5 px-4 min-h-[34px] py-1 cursor-pointer bg-raised shadow-[inset_2px_0_0_var(--color-blue)]" } else { "open-row group flex items-center gap-2.5 px-4 min-h-[34px] py-1 cursor-pointer" };
    rsx! {
        div { class: "{cls}", "data-kind": "{kind}", "data-id": "{id}", "data-on": if on { "yes" } else { "no" },
            onmouseenter: move |_| on_hover.call(()),
            onclick: move |_| on_do.call(None),
            match &item {
                Item::Chat(e) => {
                    let (meta, tone) = if let Some(at) = &e.archived_at {
                        (format!("archived {}", age(at)), "text-faint")
                    } else if e.elsewhere.is_some() {
                        (format!("live in {}", e.elsewhere.clone().unwrap_or_default()), "text-green")
                    } else {
                        match e.state {
                            SessionState::Closed => (format!("shut down · {}", age(&e.updated_at)), "text-faint"),
                            SessionState::Working => ("working".into(), "text-blue"),
                            SessionState::WaitingOnYou => ("waiting on you".into(), "text-yellow"),
                            _ => (format!("live · {}", age(&e.updated_at)), "text-faint"),
                        }
                    };
                    rsx! {
                        span { class: "shrink-0 flex", super::icon_picker::ChatMark { icon: e.icon.clone(), kind: e.kind, size: 20, agent: e.agent.0.to_string() } }
                        span { class: "open-title flex-1 min-w-0 truncate text-fg", "{e.shown_name()}" span { class: "ml-2 text-faint text-[11.5px]", "{e.folder.name}" } }
                        if let Some(badge) = project_badge.clone().filter(|b| !b.is_empty()) {
                            span {
                                class: "open-project-badge shrink-0 inline-flex items-center px-1.5 py-0.5 rounded-[5px] border border-line2 bg-raised text-fg-dim text-[10.5px] font-medium whitespace-nowrap",
                                "data-project-badge": "{badge}",
                                "{badge}"
                            }
                        }
                        if !on { span { class: "shrink-0 max-w-[40%] truncate text-[11.5px] {tone}", "{meta}" } }
                    }
                }
                Item::Found(r) => {
                    let from = crate::agents::source_label(&r.source).map(|x| x.0).or_else(|| crate::agents::read_only_source(&r.source).map(|s| s.name)).unwrap_or_else(|| r.source.clone());
                    let right = if r.open_elsewhere { r.note.clone().unwrap_or_else(|| "open elsewhere".into()) } else if !r.resumable { format!("read-only · {}", age(&r.updated_at)) } else { age(&r.updated_at) };
                    rsx! {
                        span { class: "shrink-0 flex", AgentIcon { kind: r.kind, size: 15 } }
                        span { class: "open-title flex-1 min-w-0 truncate text-fg", "{r.title}" span { class: "ml-2 text-faint text-[11.5px]", "{short(&r.folder.path)} · {from}" } }
                        if !on { span { class: if r.open_elsewhere { "shrink-0 text-[11.5px] text-green truncate max-w-[30%]" } else { "shrink-0 text-[11.5px] text-faint" }, "{right}" } }
                    }
                }
                Item::Folder(f) => {
                    let b = reg.recent_folders.iter().chain(reg.machine_folders.iter()).find(|x| x.path == *f).and_then(|x| x.branch.clone());
                    rsx! {
                        span { class: "shrink-0 text-muted flex", FolderIcon { size: 14 } }
                        span { class: "open-title flex-1 min-w-0 truncate text-fg", "{name_of(f)}" span { class: "ml-2 text-faint text-[11.5px]", "{short(f)}" } }
                        if let Some(b) = b.filter(|_| !on) {
                            span { class: "shrink-0 text-faint text-[11.5px] inline-flex items-center gap-1", BranchIcon { size: 11 } "{b}" }
                        }
                    }
                }
                Item::Action(a, key, label) => rsx! {
                    span { class: "shrink-0 text-muted flex", Glyph { name: match a { PageAction::NewChat => "plus", PageAction::SplitRight => "split-right", PageAction::SplitDown => "split-down", PageAction::ClosePane => "close", PageAction::FloatPane => "float", _ => "dot" } } }
                    span { class: "open-title flex-1 min-w-0 truncate text-fg", "{label}" }
                    if !key.is_empty() { span { class: "open-key kbd", "{key}" } }
                },
            }
            if on && !acts.is_empty() {
                div { class: "open-acts shrink-0 flex items-center gap-1 ml-2",
                    for (j, (label, key, d)) in acts.iter().cloned().enumerate() {
                        button { key: "{j}", class: if j == act_on { "open-act h-6 px-2 rounded-[6px] border border-blue text-fg-strong text-[11.5px] inline-flex items-center gap-1 cursor-pointer" } else { "open-act h-6 px-2 rounded-[6px] border border-line2 text-fg-dim text-[11.5px] inline-flex items-center gap-1 cursor-pointer hover:text-fg" },
                            "data-act": "{label}",
                            onclick: move |e| { e.stop_propagation(); on_do.call(Some(d.clone())) },
                            "{label}"
                            if !key.is_empty() { span { class: "kbd", "{key}" } }
                        }
                    }
                }
            }
        }
    }
}

/// The one folder chooser: in the box (New chat, Add folder) or inline in a pane (a view with no
/// folder). Its rows: the pane you came from, this tab's folders, git folders on this machine by
/// name, then Browse.
#[component]
pub fn FolderChooser(purpose: FolderPurpose, inline: bool, on_close: EventHandler<()>) -> Element {
    let ctx = use_context::<PaneCtx>();
    let octx = use_context::<OpenCtx>();
    let on_intent = ctx.on_intent;
    let mut query = use_signal(String::new);
    let mut sel = use_signal(|| 0usize);
    let mut browsing = use_signal(|| false);
    let reg = octx.registry.read().clone();
    let sessions = ctx.sessions.read().sessions.clone();
    let w = ctx.ws.read();
    let tab = active(&w).cloned();
    let project = tab.as_ref().and_then(|t| project_of(&w, t)).cloned();
    drop(w);
    // The pane you came from: for a view, the pane it was split or changed from; otherwise the
    // focused pane.
    let (first_label, first) = match &purpose {
        FolderPurpose::View { pane, .. } => ("The pane beside it", ctx.pane_hint.read().get(pane).map(|h| h.folder.clone()).filter(|f| !f.is_empty())),
        _ => ("The focused pane", tab.as_ref().and_then(|t| pane_folder_of(&ctx, &t.focused))),
    };
    let tab_set = tab_folders(&ctx, &octx.folders.read());
    // Adding to a project: the folders already in it are not offered.
    let already: Vec<String> = match &purpose {
        FolderPurpose::Add(AddTarget::Project(pid)) => ctx.ws.read().projects.iter().find(|p| p.id == *pid).map(|p| p.folders.clone()).unwrap_or_default(),
        FolderPurpose::Add(AddTarget::List) => tab_set.clone(),
        _ => vec![],
    };
    let q = query();
    let typed = !q.trim().is_empty();
    let mut shown: Vec<String> = already.clone();
    let mut groups: Vec<(&'static str, String, Vec<String>)> = Vec::new();
    // Code can show every folder of the project at once: offered first.
    let project_n = project.as_ref().map(|p| p.folders.len()).unwrap_or(0);
    if matches!(&purpose, FolderPurpose::View { kind, .. } if kind.id() == "code") && project_n > 0 && words_match(&q, &["project", "folders"]) {
        groups.push(("project", "All together".into(), vec![wire::PROJECT_FOLDERS.to_owned()]));
    }
    let first = first.filter(|f| !crate::safeshare::absent(None, &[f]));
    if let Some(f) = first.clone().filter(|f| !already.contains(f) && words_match(&q, &[f])) {
        shown.push(f.clone());
        groups.push(("first", first_label.to_owned(), vec![f]));
    }
    let tab_rows: Vec<String> = tab_set.iter().filter(|f| !shown.contains(f) && words_match(&q, &[f]) && !crate::safeshare::absent(None, &[f])).cloned().collect();
    shown.extend(tab_rows.iter().cloned());
    if !tab_rows.is_empty() {
        groups.push(("tab", match &project { Some(p) => format!("In {}", p.name), None => "In this tab".into() }, tab_rows));
    }
    let machine: Vec<String> = reg.machine_folders.iter()
        .filter(|f| !shown.contains(&f.path) && words_match(&q, &[&f.name, &f.path]) && !crate::safeshare::absent(None, &[&f.path]))
        .take(if typed { 20 } else { 5 })
        .map(|f| f.path.clone())
        .collect();
    if !machine.is_empty() {
        groups.push(("machine", "Git folders on this machine".into(), machine));
    }
    let flat: Vec<String> = groups.iter().flat_map(|g| g.2.iter().cloned()).collect();
    let n = flat.len() + 1; // + Browse
    let cur = sel().min(n - 1);
    let what = match &purpose {
        FolderPurpose::NewChat => "New chat in".to_owned(),
        FolderPurpose::Add(AddTarget::Project(pid)) => format!("Add folder to {}", ctx.ws.read().projects.iter().find(|p| p.id == *pid).map(|p| p.name.clone()).unwrap_or_default()),
        FolderPurpose::Add(AddTarget::List) => "Add folder to the list".to_owned(),
        FolderPurpose::Add(AddTarget::Widget(_)) => "Folder for this view".to_owned(),
        FolderPurpose::View { kind, .. } => format!("Folder for {}", super::registry::def_of(kind.id()).map(|d| d.name).unwrap_or("this view")),
        FolderPurpose::DiskGrant { access, scope } => format!("Grant {} ({})", access.label(), scope.label()),
    };
    let foot = match &purpose {
        FolderPurpose::NewChat => "then the agent · nothing starts until you pick one",
        FolderPurpose::Add(_) => "nothing is started",
        FolderPurpose::View { .. } => "nothing is chosen until you pick",
        FolderPurpose::DiskGrant { .. } => "adds an approved folder exception",
    };
    let pick = {
        let purpose = purpose.clone();
        move |path: String| {
            if !inline {
                on_close.call(());
            }
            on_intent.call(ChatIntent::FolderPicked { purpose: purpose.clone(), path });
        }
    };
    let pick_keys = pick.clone();
    let pick_browse = pick.clone();
    let flat_keys = flat.clone();
    let dialog = if inline { "" } else { "folder-chooser" };
    let root = if inline { "folder-chooser ask-folder w-[min(560px,100%)] rounded-[12px] border border-line2 bg-panel overflow-hidden flex flex-col max-h-full" } else { "folder-chooser w-full rounded-[12px] border border-line2 bg-panel shadow-[0_24px_60px_rgba(0,0,0,.55)] overflow-hidden flex flex-col max-h-[calc(100vh-90px)]" };
    if browsing() {
        return rsx! {
            div { "data-dialog": "{dialog}", class: "add-folder-dialog {root} p-4 gap-3",
                div { class: "flex items-center gap-2",
                    span { class: "text-fg-strong font-semibold text-[14px]", "{what}" }
                    span { class: "text-faint text-[12px]", "· {foot}" }
                    button { class: "ml-auto text-faint hover:text-fg cursor-pointer text-[12px]", onclick: move |_| browsing.set(false), "back" }
                    if !inline { CloseX { on_close: move |_| on_close.call(()), push: String::new() } }
                }
                super::new_session_picker::FolderBrowser {
                    registry: octx.registry,
                    dirs: octx.dirs,
                    on_intent,
                    on_pick: move |p: String| pick_browse(p),
                    for_disk_grant: matches!(purpose, FolderPurpose::DiskGrant { .. }),
                }
            }
        };
    }
    rsx! {
        div { "data-dialog": "{dialog}", class: "{root}",
            div { class: "h-[46px] shrink-0 flex items-center gap-2 px-4 border-b border-line",
                span { class: "text-muted", FolderIcon { size: 14 } }
                span { class: "chooser-what shrink-0 text-blue text-[13px]", "{what} ·" }
                input { class: "chooser-input flex-1 min-w-0 bg-transparent outline-none text-fg-strong text-[13.5px] placeholder:text-faint",
                    placeholder: "type part of its name",
                    value: "{q}",
                    onmounted: move |e| if !inline { focus_on_mount(e) },
                    oninput: move |e| { query.set(e.value()); sel.set(0); },
                    onkeydown: move |e: KeyboardEvent| match e.key() {
                        Key::Escape => { e.prevent_default(); e.stop_propagation(); on_close.call(()); }
                        Key::ArrowDown => { e.prevent_default(); e.stop_propagation(); sel.set((cur + 1).min(n - 1)); }
                        Key::ArrowUp => { e.prevent_default(); e.stop_propagation(); sel.set(cur.saturating_sub(1)); }
                        Key::Enter => {
                            e.prevent_default();
                            e.stop_propagation();
                            match flat_keys.get(cur) {
                                Some(f) => pick_keys(f.clone()),
                                None => browsing.set(true),
                            }
                        }
                        _ => {}
                    },
                }
                if !inline { CloseX { on_close: move |_| on_close.call(()) } }
            }
            div { class: "flex-1 min-h-0 overflow-y-auto py-1",
                {
                    let mut i0 = 0usize;
                    rsx! {
                        for (gid, title, rows) in groups.iter().cloned() {
                            {
                                let start = i0;
                                i0 += rows.len();
                                let pick = pick.clone();
                                rsx! {
                                    div { key: "{gid}", class: "chooser-group", "data-group": "{gid}",
                                        div { class: "px-4 pt-2.5 pb-1 text-faint text-[10.5px] font-bold tracking-[.12em] uppercase", "{title}" }
                                        for (k, f) in rows.iter().cloned().enumerate() {
                                            {
                                                let i = start + k;
                                                let on = i == cur;
                                                let pick = pick.clone();
                                                let b = branch_of(&reg, &sessions, &f);
                                                let cls = match (on, gid == "first") {
                                                    (true, true) => "folder-choice ask-folder-choice ask-folder-hint flex items-center gap-2.5 px-4 h-[34px] cursor-pointer bg-raised shadow-[inset_2px_0_0_var(--color-blue)]",
                                                    (false, true) => "folder-choice ask-folder-choice ask-folder-hint flex items-center gap-2.5 px-4 h-[34px] cursor-pointer",
                                                    (true, false) => "folder-choice ask-folder-choice flex items-center gap-2.5 px-4 h-[34px] cursor-pointer bg-raised shadow-[inset_2px_0_0_var(--color-blue)]",
                                                    (false, false) => "folder-choice ask-folder-choice flex items-center gap-2.5 px-4 h-[34px] cursor-pointer",
                                                };
                                                let is_project = f == wire::PROJECT_FOLDERS;
                                                let names = project.as_ref().map(|p| p.folders.iter().map(|x| name_of(x)).collect::<Vec<_>>().join(", ")).unwrap_or_default();
                                                rsx! {
                                                    div { key: "{f}", class: "{cls}", "data-folder": "{f}",
                                                        onmouseenter: move |_| sel.set(i),
                                                        onclick: { let f = f.clone(); move |_| pick(f.clone()) },
                                                        span { class: "text-muted flex", if is_project { Glyph { name: "layers" } } else { FolderIcon { size: 14 } } }
                                                        if is_project {
                                                            span { class: "project-folders-choice text-fg truncate", "This project's folders ({project_n})" }
                                                            span { class: "text-faint text-[11.5px] truncate min-w-0", "{names}" }
                                                        } else {
                                                            span { class: "text-fg truncate", "{name_of(&f)}" }
                                                            span { class: "text-faint text-[11.5px] truncate min-w-0", "{short(&f)}" }
                                                        }
                                                        if let Some(b) = b {
                                                            span { class: "ml-auto shrink-0 text-faint text-[11.5px] inline-flex items-center gap-1", BranchIcon { size: 11 } "{b}" }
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
                }
                div { class: "px-4 pt-2.5 pb-1 text-faint text-[10.5px] font-bold tracking-[.12em] uppercase", "Or" }
                div { class: if cur == n - 1 { "chooser-browse ask-folder-browse flex items-center gap-2.5 px-4 h-[34px] cursor-pointer bg-raised shadow-[inset_2px_0_0_var(--color-blue)]" } else { "chooser-browse ask-folder-browse flex items-center gap-2.5 px-4 h-[34px] cursor-pointer" },
                    onmouseenter: move |_| sel.set(n - 1),
                    onclick: move |_| browsing.set(true),
                    span { class: "text-muted flex", Glyph { name: "search" } }
                    span { class: "text-fg", "Browse for a folder…" }
                    span { class: "text-faint text-[11.5px]", "starts at ~" }
                }
            }
            div { class: "h-[34px] shrink-0 flex items-center gap-2 px-4 border-t border-line text-faint text-[11.5px]",
                span { class: "kbd", "Enter" } "pick"
                span { class: "ml-2", "· {foot}" }
            }
        }
    }
}
