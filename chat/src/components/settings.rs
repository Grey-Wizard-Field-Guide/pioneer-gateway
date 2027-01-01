//! Settings: a view in the widget registry, beside your chat. Its sections are listed
//! on the left under one search; the section shown, and the folder shown in Folders and projects,
//! are the pane's own record (`open[0]` and `folder`), so a reload keeps them.
//!
//! Two scopes: app-wide (this host) and this folder, which wins and carries a blue mark. Rows kept
//! in an agent's own files (Codex's and Claude's answers, their logins) are shared with every
//! program on this machine, production included, and say so. Nothing here restarts the host or
//! stops a chat.

use dioxus::prelude::*;
use wire::{
    AgentEntry, AgentKind, AppSettings, Availability, Density, FolderSettings, Folding, ReplyWidth,
    SettingsState, WhenDone,
};

use super::{
    AgentIcon, BranchIcon, FolderIcon, PaneCtx,
    chat_actions::Glyph,
    registry::WidgetProps,
};
use crate::model::{ChatIntent, Section};
use crate::prefs::PrefsCtx;

/// Every key the page answers: the key, what it does, and the click that does the same (nothing is
/// keyboard-only). The shortcut sheet and Settings' Keyboard read this one list.
pub const SHORTCUTS: &[(&str, &str, &str)] = &[
    ("Enter", "send (queues while a turn runs)", "the send arrow in the message box"),
    ("Shift Enter", "new line", "typing in the message box"),
    ("Esc", "close what is open · cancel dictation · take back the latest queued message · twice within a second: stop all", "Stop in the message box"),
    ("Ctrl K", "Open…: chats, folders, conversations and actions", "the Open… field in the top bar"),
    ("Ctrl N", "new chat", "+ New chat in the sidebar"),
    ("Ctrl ,", "Settings", "the Settings gear in the top bar"),
    ("Ctrl + / Ctrl − / Ctrl 0", "text sizes: larger, smaller, the usual", "Settings › Appearance"),
    ("hold Space", "talk into the box (release to finish; a tap is a space)", "the microphone in the message box"),
    ("Alt ↑ / Alt ↓", "previous / next session in the rail", "a click on a chat in the list"),
    ("Alt R", "review this session's changes", "the pane's ⋯ › Review changes"),
    ("Alt F", "this folder's settings", "the folder pill › Folder settings"),
    ("Alt ←", "from a sub-agent back to its parent", "the back button in the sub-agent's view"),
    ("Ctrl End", "back to the latest in this chat", "the ↓ button over the thread when scrolled up"),
    ("Ctrl B", "hide or show the list", "the list button left of the tabs"),
    ("Shift Tab", "next mode", "the mode pill in the message box"),
    ("/", "commands", "typing / in the message box"),
    ("@", "point at a file in the folder (Tab completes a segment)", "typing @ in the message box"),
    ("Alt U", "attach images or files (the paperclip; or paste or drop them on the box)", "the paperclip in the message box"),
    ("Alt S", "shut down this chat (its agent stops; the chat stays)", "the pane's ⋯ › Shut down"),
    ("Alt A", "archive this chat (Undo in the bar)", "the pane's ⋯ › Archive"),
    ("Alt H", "Privacy mode for this window (on only; a click on its badge turns it off)", "the eye in the top bar › Privacy mode for this window"),
    ("F2", "rename this chat", "double-click its name, or ⋯ › Rename"),
    ("Ctrl Alt 1…9", "go to workspace tab 1…9", "a click on the tab"),
    ("Alt \\", "split the pane to the right", "the pane's ⋯ › Split right"),
    ("Alt -", "split the pane down", "the pane's ⋯ › Split down"),
    ("Alt W", "close the pane (the chat keeps running)", "× on the pane"),
    ("Alt P", "float the pane above the others, or put it back", "the float button in the pane's header"),
    ("Alt [ / Alt ]", "previous / next pane", "a click in the pane"),
    ("?", "this sheet", "? in the top bar"),
];

/// The keys as the page shows them (the shortcut sheet, Settings' Keyboard and its search), each only where its action
/// exists: Alt R (Review changes) is there for the agents whose chats keep snapshots the host reads, named after it
/// ("in X chats"), and left out where none does (0.1.0: Claude Code's and Codex's keep none; ux-documentation).
/// `reviewers`: those agents' names, in the registry's order.
pub fn shortcuts_here(reviewers: &[String]) -> Vec<(&'static str, String, &'static str)> {
    SHORTCUTS
        .iter()
        .filter_map(|&(k, what, click)| {
            if k != "Alt R" {
                return Some((k, what.to_owned(), click));
            }
            if reviewers.is_empty() {
                return None;
            }
            Some((k, format!("{what} (in {} chats only)", and_list(reviewers)), click))
        })
        .collect()
}

/// "a", "a and b", "a, b and c".
fn and_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// [`shortcuts_here`] for this page's registry: the agents with Review changes, by name, once each.
/// Under `dictation-fast-start`, shows the configured push-to-talk shortcut alongside `hold Space`
/// with zero duplicate keys.
pub fn shortcuts() -> Vec<(String, String, &'static str)> {
    let mut names: Vec<String> = vec![];
    for a in crate::agents::all().into_iter().filter(|a| a.reviews) {
        if !names.contains(&a.label) {
            names.push(a.label);
        }
    }
    let fast_start = crate::agents::on(wire::devflags::DICTATION_FAST_START);
    let hk = if fast_start {
        Some(
            try_use_context::<PrefsCtx>()
                .map(|p| p.state.read().settings.dictation_hotkey.clone())
                .unwrap_or_default(),
        )
    } else {
        None
    };
    let mut out = shortcuts_with_dictation(&names, hk.as_ref());
    out.extend(crate::features::display_host::DisplayMountHost::active_help_entries_global());
    out
}

/// Pure helper tested for `no key twice` across all valid push-to-talk shortcuts.
pub fn shortcuts_with_dictation(
    reviewers: &[String],
    hotkey: Option<&wire::DictationHotkey>,
) -> Vec<(String, String, &'static str)> {
    shortcuts_here(reviewers)
        .into_iter()
        .map(|(k, what, click)| {
            if k == "hold Space" {
                if let Some(hk) = hotkey {
                    let kbd = hk.kbd_label();
                    return (
                        format!("{kbd} / hold Space"),
                        "talk into the box (instant push-to-talk anywhere, or hold Space)".to_owned(),
                        click,
                    );
                }
            }
            (k.to_owned(), what, click)
        })
        .collect()
}

/// One thing search finds: its section, its words, its scope, and where it opens.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub section: Section,
    pub label: String,
    pub detail: String,
    /// "app-wide", "this folder", "this host" or "shared on this machine".
    pub scope: &'static str,
    /// The folder it belongs to (Folders and projects opens there).
    pub folder: Option<String>,
}

/// Legacy section-name search aliases so renamed sections remain discoverable by prior keywords.
fn section_search_aliases(s: Section) -> &'static str {
    match s {
        Section::Harnesses => "harnesses agents providers adapters claude codex antigravity opencode",
        Section::Agents => "agents roster roll handoff briefing",
        Section::Folders => "folders and projects",
        Section::Folding => "folding message display",
        Section::SafeShare => "safe-share safe share privacy mode",
        Section::Gateway => "gateway remote access allowed hosts",
        Section::Hub => "pioneer hub board priorities releases docs folder",
        Section::Prototypes => "prototypes preview experimental feature flags",
        Section::About => "about and releases version license",
        _ => "",
    }
}

/// Every word of the query, in any case, is in the hit's label, detail, section name, or aliases.
pub fn search<'a>(index: &'a [Hit], query: &str) -> Vec<&'a Hit> {
    let words: Vec<String> = query.split_whitespace().map(|w| w.to_lowercase()).collect();
    if words.is_empty() {
        return vec![];
    }
    index
        .iter()
        .filter(|h| {
            let hay = format!("{} {} {} {}", h.label, h.detail, h.section.name(), section_search_aliases(h.section)).to_lowercase();
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .collect()
}

/// A folder on the list, and why it is there.
#[derive(Clone, Debug, PartialEq)]
pub struct ListedFolder {
    pub path: String,
    pub name: String,
    pub why: String,
}

/// The folders Settings lists: those with chats, those added to the list, and the projects' folders;
/// not those taken off the list (unless a project holds them).
pub fn listed_folders(sessions: &wire::Sessions, folders: &[FolderSettings], projects: &[wire::Project]) -> Vec<ListedFolder> {
    let mut out: Vec<ListedFolder> = Vec::new();
    let mut add = |path: &str, why: String| {
        if path.is_empty() || path == wire::PROJECT_FOLDERS {
            return;
        }
        if let Some(x) = out.iter_mut().find(|x| x.path == path) {
            if !x.why.contains(&why) {
                x.why = format!("{} · {why}", x.why);
            }
            return;
        }
        out.push(ListedFolder { path: path.to_owned(), name: folder_name(path), why });
    };
    let off = |p: &str| folders.iter().any(|f| f.path == p && f.listed == Some(false));
    for e in sessions.sessions.iter().filter(|e| e.archived_at.is_none()) {
        if !off(&e.folder.path) {
            add(&e.folder.path, "it has chats".into());
        }
    }
    for f in folders.iter().filter(|f| f.listed == Some(true)) {
        add(&f.path, "you added it to the list".into());
    }
    for p in projects {
        for f in &p.folders {
            add(f, format!("in {}", p.name));
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.path.cmp(&b.path)));
    out
}

/// Whether the Settings › Folders and projects layout redesign (`settings-folders-layout`) is on.
pub fn folders_layout_flag() -> bool {
    crate::agents::on(wire::devflags::SETTINGS_FOLDERS_LAYOUT)
}

/// Ordered, deduplicated folders belonging to the active tab:
/// 1. Focused pane's folder (chat session folder or non-Settings widget folder).
/// 2. Other open panes in the active tab (excluding Settings panes and `PROJECT_FOLDERS`).
/// 3. Active project tab's declared folders (respecting Safe-Share).
pub fn active_tab_folders(ws: &wire::Workspace, sessions: &wire::Sessions) -> Vec<String> {
    let Some(tab) = ws.tabs.iter().find(|t| t.id == ws.active).or_else(|| ws.tabs.first()) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    let mut push_valid = |p: &str| {
        if p.is_empty() || p == wire::PROJECT_FOLDERS || crate::safeshare::absent(None, &[p]) {
            return;
        }
        if !out.iter().any(|x| x == p) {
            out.push(p.to_owned());
        }
    };
    let folder_of_pane = |pane_id: &str| -> Option<String> {
        if let Some(Some(w)) = crate::workspace::widget_of(tab, pane_id) {
            if w.kind.id() != "settings" && !w.folder.is_empty() && w.folder != wire::PROJECT_FOLDERS {
                return Some(w.folder);
            }
        }
        if let Some(Some(sid)) = crate::workspace::find(tab, pane_id) {
            if let Some(entry) = sessions.sessions.iter().find(|s| s.session_id.0.as_ref() == sid) {
                if !entry.folder.path.is_empty() {
                    return Some(entry.folder.path.clone());
                }
            }
        }
        None
    };

    // Priority 1a: Focused pane in active tab.
    if !tab.focused.is_empty() {
        if let Some(f) = folder_of_pane(&tab.focused) {
            push_valid(&f);
        }
    }
    // Priority 1b: Other open panes in active tab.
    for (pid, _) in crate::workspace::panes(tab) {
        if pid == tab.focused {
            continue;
        }
        if let Some(f) = folder_of_pane(&pid) {
            push_valid(&f);
        }
    }
    // Priority 2: Active project tab's folders.
    if let Some(pid) = tab.project.as_deref() {
        if !crate::safeshare::project_absent(Some(pid)) {
            if let Some(proj) = ws.projects.iter().find(|p| p.id == pid) {
                for f in &proj.folders {
                    push_valid(f);
                }
            }
        }
    }
    out
}

/// Default folder to open in Settings › Folders and projects:
/// active tab's folder/project first, falling back cleanly to `listed.first()` (e.g. `Everything`).
pub fn default_folder_for_tab(ws: &wire::Workspace, sessions: &wire::Sessions, listed: &[ListedFolder]) -> String {
    let tab_folders = active_tab_folders(ws, sessions);
    if let Some(found) = tab_folders.iter().find(|cand| listed.iter().any(|l| l.path == **cand)) {
        return found.clone();
    }
    if let Some(first_tab) = tab_folders.into_iter().next() {
        return first_tab;
    }
    listed.first().map(|f| f.path.clone()).unwrap_or_default()
}

fn folder_name(path: &str) -> String {
    let p = path.trim_end_matches('/');
    match p.rsplit('/').next() {
        Some(n) if !n.is_empty() => n.to_owned(),
        _ => p.to_owned(),
    }
}

/// The home folder our own builds shorten to `~` (build.sh's `PIONEER_HOME_SHORT`); the release archive's
/// page is built without it, so it names no folder of the build machine.
const HOME_SHORT: Option<&str> = option_env!("PIONEER_HOME_SHORT");

thread_local! {
    /// The host's home folder (and its real place), as its registry said (set by the mount when it arrives).
    static HOST_HOME: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The host's home folders, from its registry: every path under one is shown with `~` from then on.
pub fn set_host_home(homes: &[String]) {
    HOST_HOME.with(|h| *h.borrow_mut() = homes.iter().map(|x| x.trim_end_matches('/').to_owned()).collect());
}

fn shorten_with_prefix(path: &str, home: &str) -> Option<String> {
    let h = home.trim_end_matches('/');
    if h.is_empty() {
        return None;
    }
    if path == h {
        return Some("~".into());
    }
    path.strip_prefix(h)
        .filter(|r| r.starts_with('/'))
        .map(|rest| format!("~{rest}"))
}

/// A path as shown: `~/…` under the host's home folder (else under the build's, for our own builds).
/// Matches whole path prefixes only — never rewrites mid-string segments (e.g. `/srv/vol/home/u`
/// must never become `/srv/vol~`).
pub(crate) fn home_short(path: &str) -> String {
    let host = HOST_HOME.with(|h| h.borrow().clone());
    let mut prefixes: Vec<&str> = host
        .iter()
        .map(String::as_str)
        .chain(HOME_SHORT)
        .map(|h| h.trim_end_matches('/'))
        .filter(|h| !h.is_empty())
        .collect();
    prefixes.sort_by_key(|h| std::cmp::Reverse(h.len()));
    for h in prefixes {
        if let Some(short) = shorten_with_prefix(path, h) {
            return short;
        }
    }
    path.to_owned()
}

fn short_path(path: &str) -> String {
    let p = home_short(path);
    match std::env::var("HOME").ok().filter(|h| !h.is_empty()) {
        Some(h) => shorten_with_prefix(&p, &h).unwrap_or(p),
        None => p,
    }
}

/// Tail-truncated display path for compact rows (full path stays in the tooltip).
fn tail_short_path(path: &str) -> String {
    let s = short_path(path);
    let parts: Vec<&str> = s.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() <= 3 {
        s
    } else {
        format!("…/{}", parts[parts.len() - 3..].join("/"))
    }
}

/// Real external agents shown in customer Settings; falls back to all agents on scratch hosts
/// where only non-learning test harnesses exist.
fn visible_agents(agents: &[AgentEntry]) -> Vec<AgentEntry> {
    let ext = crate::agents::external_agents(agents);
    if ext.is_empty() { agents.to_vec() } else { ext }
}

/// Whether shared agent mailboxes are configured on this install (hidden on clean installs).
fn messaging_configured(m: &wire::mail::MailState) -> bool {
    !m.mailboxes.is_empty() || (!m.folder.is_empty() && !m.folder_from.starts_with("the default"))
}

/// What a new chat of this agent starts in, app-wide: the mode set in Agents, else the agent's own
/// default.
pub fn app_start_mode(a: &AgentEntry, s: &AppSettings) -> String {
    if let Some(m) = s.agent(&a.id.0).start_mode {
        return mode_name(a, &m);
    }
    if a.preset_modes {
        a.modes.first().map(|m| m.name.clone()).unwrap_or_else(|| "Ask first".into())
    } else {
        a.modes.first().map(|m| m.name.clone()).unwrap_or_else(|| "Ask first".into())
    }
}

fn mode_name(a: &AgentEntry, id: &str) -> String {
    a.modes.iter().find(|m| m.id == id).map(|m| m.name.clone()).unwrap_or_else(|| id.to_owned())
}

/// What search covers, from what the sections show (default: includes Messaging).
pub fn index(
    agents: &[AgentEntry],
    listed: &[ListedFolder],
    state: &SettingsState,
) -> Vec<Hit> {
    index_with(agents, listed, state, true)
}

/// What search covers, omitting Messaging when hidden on clean installs.
pub fn index_with(
    agents: &[AgentEntry],
    listed: &[ListedFolder],
    state: &SettingsState,
    show_messaging: bool,
) -> Vec<Hit> {
    index_with_flags(agents, listed, state, show_messaging, false)
}

/// What search covers, including prototype-gated sections only when active.
pub fn index_with_flags(
    agents: &[AgentEntry],
    listed: &[ListedFolder],
    state: &SettingsState,
    show_messaging: bool,
    roll_on: bool,
) -> Vec<Hit> {
    let mut v = Vec::new();
    let hit = |section, label: String, detail: String, scope, folder: Option<String>| Hit { section, label, detail, scope, folder };
    let vis = visible_agents(agents);
    for a in &vis {
        v.push(hit(Section::Harnesses, format!("{} · start mode: {}", a.label, app_start_mode(a, &state.settings)), "the mode new chats start in".into(), "app-wide", None));
        v.push(hit(Section::Harnesses, format!("{} · {}", a.label, a.source.clone().unwrap_or_default()), status_words(a).0, "app-wide", None));
    }
    if roll_on {
        v.push(hit(Section::Agents, "Agent Roster & Roll".into(), "registered agents, briefing depth, and handoff defaults".into(), "this host", None));
        v.push(hit(Section::Agents, "Open Agent Roster pane".into(), "open registered agents beside your chats".into(), "this host", None));
    }
    for f in listed {
        v.push(hit(Section::Folders, format!("{} · default mode for new chats", f.name), short_path(&f.path), "this folder", Some(f.path.clone())));
        v.push(hit(Section::Folders, format!("{} · uncommitted changes git tab warning", f.name), "warn and alert after minutes uncommitted".into(), "this folder", Some(f.path.clone())));
        v.push(hit(Section::Folders, format!("{} · permissions for this folder", f.name), "folder exceptions and application grants".into(), "this folder", Some(f.path.clone())));
        v.push(hit(Section::Folders, format!("{} · message display", f.name), "sub-agents and tool cards when they finish".into(), "this folder", Some(f.path.clone())));
    }
    for (label, detail) in [
        ("Text size: interface", "menus, lists, headers"),
        ("Text size: chat text", "replies, your messages, thinking"),
        ("Text size: code", "code blocks, tool output, the Code view"),
        ("Density", "comfortable or compact"),
        ("Colours & colour palettes", "dark and light themes: Pioneer Dark, Tokyo Night, Catppuccin, Gruvbox, Nord, Dracula, One Dark Pro, Solarized, Rosé Pine, Kanagawa, Everforest, Noctis, High-Contrast, GitHub Light"),
        ("Reply width", "characters per line of a reply"),
    ] {
        v.push(hit(Section::Appearance, label.into(), detail.into(), "app-wide", None));
    }
    v.push(hit(Section::Appearance, "Panel Top Session Title".into(), "the chat's name on its own line at the top of each chat pane".into(), "app-wide", None));
    for (label, detail) in [
        ("Sub-agents, when they finish", "fold or keep open"),
        ("Tool cards, when they finish", "fold or keep open"),
        ("Thinking", "folded or open at first"),
        ("Long output", "fold beyond a number of lines"),
        ("Remember what I open or close", "kept per chat"),
    ] {
        v.push(hit(Section::Folding, label.into(), detail.into(), "app-wide", None));
    }
    v.push(hit(Section::Chat, "Git tab warning thresholds new folders take".into(), "warn 60, alert 240 minutes".into(), "app-wide", None));
    v.push(hit(Section::Chat, "Open in their own tab".into(), "domains whose links open in a browser tab, not the browser pane".into(), "app-wide", None));
    v.push(hit(Section::SafeShare, "Hidden words".into(), "mask sensitive names when sharing your screen".into(), "app-wide", None));
    v.push(hit(Section::SafeShare, "Private projects".into(), "hide private projects when Privacy mode is active".into(), "app-wide", None));
    v.push(hit(Section::SafeShare, "Copy real text".into(), "copy buttons use real text while Privacy mode is on".into(), "app-wide", None));
    v.push(hit(Section::Dictation, "Speech engine".into(), "local model on this computer or remote API".into(), "app-wide", None));
    v.push(hit(Section::Dictation, "Voice dictation".into(), "shortcut or mic in any chat box".into(), "app-wide", None));
    v.push(hit(Section::Notifications, "Needs your input".into(), "desktop alert when a chat needs approval or a reply".into(), "app-wide", None));
    v.push(hit(Section::Notifications, "Reply finished".into(), "desktop alert when a chat finishes replying".into(), "app-wide", None));
    v.push(hit(Section::Notifications, "Permission".into(), "browser notification permission and send test".into(), "app-wide", None));
    for (k, what, click) in shortcuts() {
        v.push(hit(Section::Keyboard, format!("{k} · {what}"), click.into(), "app-wide", None));
    }
    for a in &vis {
        if a.learns_options {
            v.push(hit(Section::Harnesses, format!("{} · model and effort", a.label), "harness default unless set".into(), "app-wide", None));
        }
        v.push(hit(Section::Harnesses, format!("{} · enabled", a.label), "show or hide in New chat".into(), "app-wide", None));
        v.push(hit(Section::Harnesses, format!("{} · details and capabilities", a.label), "adapter, protocol, capabilities, and folder".into(), "app-wide", None));
    }
    if crate::agents::on(wire::devflags::AGENT_BUILD_GOVERNANCE) {
        v.push(hit(
            Section::Harnesses,
            "Agent resource limits".into(),
            "Quiet, Balanced, and Fast presets, memory caps, and Rust build queue".into(),
            "this host",
            None,
        ));
    }
    v.push(hit(Section::Memory, "Memory".into(), "saves conversations so agents can search past work".into(), "this host", None));
    if show_messaging {
        v.push(hit(Section::Messaging, "Messaging · message delivery and mailboxes".into(), "shared mailboxes for agent-to-agent messages".into(), "this host", None));
    }
    if crate::agents::on(wire::devflags::PIONEER_HUB_PREVIEW) {
        v.push(hit(Section::Hub, "Pioneer Hub".into(), "project board, priorities, releases, and docs inside Pioneer".into(), "this host", None));
    }
    v.push(hit(Section::Gateway, "Allowed addresses".into(), "host:port addresses that can open Pioneer".into(), "this host", None));
    for h in &state.about.gateway.saved {
        v.push(hit(Section::Gateway, format!("Allowed address · {h}"), "remote access".into(), "this host", None));
    }
    v.push(hit(
        Section::Prototypes,
        "Prototypes".into(),
        "opt-in prototype features built in the open (off by default)".into(),
        "this host",
        None,
    ));
    for p in wire::devflags::prototype_catalog() {
        v.push(hit(Section::Prototypes, p.label, p.summary, "this host", None));
    }
    v.push(hit(Section::About, "Pioneer Engine".into(), state.about.release.as_ref().map(|r| r.tag.clone()).unwrap_or_else(|| "version and license".into()), "this host", None));
    v.push(hit(Section::About, "Commit".into(), state.about.release.as_ref().and_then(|r| r.commit.clone()).unwrap_or_default(), "this host", None));
    v.push(hit(Section::About, "The release before".into(), state.about.previous.as_ref().map(|r| r.tag.clone()).unwrap_or_default(), "this host", None));
    for (env, r) in &state.about.envs {
        v.push(hit(Section::About, format!("{env} runs"), r.tag.clone(), "this host", None));
    }
    v
}

/// An agent's state in words, and its colour class.
fn status_words(a: &AgentEntry) -> (String, &'static str) {
    if let Some(words) = super::agent_guidance::short_words(a) {
        return (words, "text-yellow");
    }
    if let Some(words) = a.availability.install_words() {
        return (words, "text-yellow");
    }
    match (&a.availability, &a.sign_in) {
        (_, Some(s)) if !s.signed_in => ("Sign in required".into(), "text-yellow"),
        (Availability::Ready, _) => ("Ready".into(), "text-green"),
        (Availability::Unavailable { reason }, _) => (reason.clone(), "text-yellow"),
        (Availability::Reserved { .. }, _) => ("Not installed".into(), "text-faint"),
        (_, _) => ("Not installed".into(), "text-faint"),
    }
}

/// The pane's section and folder, from its record.
fn where_of(p: &WidgetProps) -> (Section, String, Option<String>) {
    let w = p.widget.clone();
    let section = w.as_ref().and_then(|w| w.open.first()).and_then(|s| Section::from_id(s)).unwrap_or(Section::Harnesses);
    let sub = w.as_ref().and_then(|w| w.open.get(1)).cloned();
    (section, w.map(|w| w.folder).unwrap_or_default(), sub)
}

/// The header's title: Settings, with an environment badge only on named instances (e.g. Test).
#[allow(non_snake_case)]
pub fn SettingsTitle(_props: WidgetProps) -> Element {
    let prefs = use_context::<PrefsCtx>();
    let env = prefs.state.read().about.env.clone();
    rsx! {
        span { class: "pane-title shrink-0 text-fg-strong font-semibold text-[14px]", "Settings" }
        if !env.is_empty() {
            span { class: "settings-scope hidden @[440px]:inline-flex min-w-0 shrink items-center h-6 px-[9px] rounded-xl border border-yellow/40 bg-yellow/10 text-yellow text-[11.5px] font-medium whitespace-nowrap overflow-hidden",
                "data-scope": "env",
                title: format!("Running on the {env} instance"),
                "{capitalise(&env)}"
            }
        }
    }
}

/// The view: the sections under one search, and the one shown.
#[allow(non_snake_case)]
pub fn SettingsBody(props: WidgetProps) -> Element {
    let ctx = use_context::<PaneCtx>();
    let prefs = use_context::<PrefsCtx>();
    let octx = use_context::<super::open_box::OpenCtx>();
    let mail_ctx = try_consume_context::<super::mail::MailCtx>();
    let show_messaging = mail_ctx
        .map(|mc| messaging_configured(&mc.state.read()))
        .unwrap_or(false);
    let roll_on = octx.registry.read().dev_flags.on(wire::devflags::ROLL_AGENT_PREVIEW);
    let on_intent = ctx.on_intent;
    let mut query = use_signal(String::new);
    let (raw_section, folder, sub) = where_of(&props);
    let hub_on = octx.registry.read().dev_flags.on(wire::devflags::PIONEER_HUB_PREVIEW);
    // Legacy `Approvals` redirects to `Permissions`; hidden `Messaging`, disabled `Agents`, or disabled `Hub` falls back to `Harnesses`.
    let section = match raw_section {
        Section::Approvals => Section::Permissions,
        Section::Messaging if !show_messaging => Section::Harnesses,
        Section::Agents if !roll_on => Section::Harnesses,
        Section::Hub if !hub_on => Section::Harnesses,
        other => other,
    };
    let pane = props.pane.clone();
    let agents = octx.registry.read().agents.clone();
    let vis_agents = visible_agents(&agents);
    let folders = prefs.folders.read().folders.clone();
    let state = prefs.state.read().clone();
    let projects = ctx.ws.read().projects.clone();
    // Privacy mode: a private project and its folders are absent from Settings in a window that is on.
    let listed: Vec<ListedFolder> = listed_folders(&ctx.sessions.read(), &folders, &projects).into_iter().filter(|f| !crate::safeshare::absent(None, &[&f.path])).collect();
    let idx = index_with_flags(&agents, &listed, &state, show_messaging, roll_on);
    let q = query();
    let hits: Vec<Hit> = search(&idx, &q).into_iter().cloned().collect();
    let go = {
        let pane = pane.clone();
        move |s: Section, f: Option<String>, sub: Option<String>| {
            let mut open = vec![s.id().to_owned()];
            if let Some(x) = sub {
                open.push(x);
            }
            on_intent.call(ChatIntent::PaneWidget { pane: pane.clone(), kind: Some(wire::WidgetKind::new("settings")), folder: f, open: Some(open) });
        }
    };
    let count = |s: Section| -> Option<usize> {
        match s {
            Section::Harnesses => Some(vis_agents.len()),
            Section::Folders => Some(listed.len()),
            Section::Keyboard => Some(shortcuts().len()),
            _ => None,
        }
    };
    let go_nav = go.clone();
    let go_hit = go.clone();
    let go_first = go.clone();
    let first_hit = hits.first().cloned();
    let layout_on = folders_layout_flag();
    let default_folder = if layout_on {
        default_folder_for_tab(&ctx.ws.read(), &ctx.sessions.read(), &listed)
    } else {
        listed.first().map(|f| f.path.clone()).unwrap_or_default()
    };
    let split_main_scroll = layout_on && section == Section::Folders && q.is_empty();
    let mut primary_sections = vec![Section::Harnesses];
    if roll_on {
        primary_sections.push(Section::Agents);
    }
    primary_sections.extend([
        Section::Folders,
        Section::Permissions,
        Section::Appearance,
        Section::Folding,
        Section::Chat,
        Section::SafeShare,
        Section::Dictation,
        Section::Notifications,
        Section::Keyboard,
    ]);
    let mut advanced_sections: Vec<Section> = vec![Section::Memory];
    if show_messaging {
        advanced_sections.push(Section::Messaging);
    }
    if hub_on {
        advanced_sections.push(Section::Hub);
    }
    advanced_sections.push(Section::Gateway);
    advanced_sections.push(Section::Prototypes);
    rsx! {
        div { class: "settings-view flex-1 min-w-0 min-h-0 w-full overflow-hidden flex flex-col @[560px]:flex-row",
            "data-section": "{section.id()}",
            "data-folder": "{folder}",
            // The sections, under one search.
            nav { class: "settings-nav shrink-0 @[560px]:w-[200px] flex flex-row flex-wrap @[560px]:flex-col @[560px]:flex-nowrap gap-1 @[560px]:gap-0.5 p-3 border-b @[560px]:border-b-0 @[560px]:border-r border-line @[560px]:overflow-y-auto",
                div { class: "relative shrink-0 mb-1 @[560px]:mb-2 w-full",
                    span { class: "absolute left-2.5 top-1/2 -translate-y-1/2 text-faint flex", Glyph { name: "search" } }
                    input { class: "settings-search w-full h-8 pl-8 pr-2 rounded-[8px] border border-line2 bg-bg text-fg text-[12.5px] outline-none focus:border-blue/70 placeholder:text-faint",
                        placeholder: "Search settings",
                        value: "{q}",
                        oninput: move |e| query.set(e.value()),
                        onkeydown: move |e: KeyboardEvent| {
                            if e.key() == Key::Escape && !query.peek().is_empty() {
                                e.stop_propagation();
                                query.set(String::new());
                            } else if e.key() == Key::Enter {
                                if let Some(h) = first_hit.clone() {
                                    query.set(String::new());
                                    go_first(h.section, h.folder.clone(), None);
                                }
                            }
                        },
                    }
                }
                for s in primary_sections {
                    {
                        let on = s == section && q.is_empty();
                        let go = go_nav.clone();
                        let first_folder = if s == Section::Folders {
                            Some(if folder.is_empty() { default_folder.clone() } else { folder.clone() })
                        } else {
                            Some(folder.clone())
                        };
                        let nav_cls = if layout_on {
                            if on {
                                "settings-nav-item shrink-0 @[560px]:w-full flex items-center gap-2 h-7 @[560px]:h-8 px-2.5 rounded-[7px] bg-raised text-fg-strong text-[12.5px] cursor-pointer shadow-[inset_2px_0_0_var(--color-blue)]"
                            } else {
                                "settings-nav-item shrink-0 @[560px]:w-full flex items-center gap-2 h-7 @[560px]:h-8 px-2.5 rounded-[7px] border border-line2 @[560px]:border-transparent text-fg-dim text-[12.5px] cursor-pointer hover:bg-raised hover:text-fg"
                            }
                        } else if on {
                            "settings-nav-item @[560px]:w-full flex items-center gap-2 h-7 @[560px]:h-8 px-2.5 rounded-[7px] bg-raised text-fg-strong text-[12.5px] cursor-pointer shadow-[inset_2px_0_0_var(--color-blue)]"
                        } else {
                            "settings-nav-item @[560px]:w-full flex items-center gap-2 h-7 @[560px]:h-8 px-2.5 rounded-[7px] border border-line2 @[560px]:border-transparent text-fg-dim text-[12.5px] cursor-pointer hover:bg-raised hover:text-fg"
                        };
                        rsx! {
                            button { key: "{s.id()}", class: "{nav_cls}",
                                "data-section": "{s.id()}",
                                onclick: move |_| { query.set(String::new()); go(s, first_folder.clone(), None) },
                                span { class: "truncate", "{s.name()}" }
                                if let Some(n) = count(s) {
                                    span { class: "ml-auto hidden @[560px]:inline text-faint text-[11px]", "{n}" }
                                }
                            }
                            if !layout_on && s == Section::Folders && section == Section::Folders && q.is_empty() {
                                div { class: "settings-folder-list hidden @[560px]:flex flex-col gap-px pl-3 py-0.5 max-h-[260px] overflow-y-auto",
                                    for f in listed.iter() {
                                        {
                                            let on = f.path == folder && sub.is_none();
                                            let p = f.path.clone();
                                            let go = go_nav.clone();
                                            rsx! {
                                                button { key: "{f.path}", class: if on { "settings-folder w-full text-left h-7 px-2.5 rounded-[6px] bg-raised text-fg-strong text-[12px] cursor-pointer truncate" } else { "settings-folder w-full text-left h-7 px-2.5 rounded-[6px] text-muted text-[12px] cursor-pointer hover:bg-raised hover:text-fg truncate" },
                                                    "data-folder": "{f.path}", title: "{short_path(&f.path)}",
                                                    onclick: move |_| go(Section::Folders, Some(p.clone()), None),
                                                    "{crate::safeshare::name(&f.path, &f.name, false)}"
                                                    if listed.iter().filter(|x| x.name == f.name).count() > 1 {
                                                        span { class: "text-ghost text-[11px]", " · {folder_name(f.path.rsplit_once('/').map(|x| x.0).unwrap_or_default())}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    {
                                        let go = go_nav.clone();
                                        let on = sub.as_deref() == Some("projects");
                                        rsx! {
                                            button { class: if on { "settings-projects w-full text-left h-7 px-2.5 mt-1 border-t border-line rounded-[6px] bg-raised text-fg-strong text-[12px] cursor-pointer" } else { "settings-projects w-full text-left h-7 px-2.5 mt-1 border-t border-line rounded-[6px] text-muted text-[12px] cursor-pointer hover:bg-raised hover:text-fg" },
                                                onclick: move |_| go(Section::Folders, Some(String::new()), Some("projects".into())),
                                                span { class: "inline-flex items-center gap-1.5", span { class: "text-faint flex", Glyph { name: "layers" } } "Projects" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "settings-nav-group hidden @[560px]:block pt-3 pb-1 px-2.5 text-[10.5px] font-semibold tracking-[.12em] text-faint uppercase select-none", "ADVANCED" }
                for s in advanced_sections {
                    {
                        let on = s == section && q.is_empty();
                        let go = go_nav.clone();
                        let folder_c = Some(folder.clone());
                        let nav_cls = if on {
                            "settings-nav-item shrink-0 @[560px]:w-full flex items-center gap-2 h-7 @[560px]:h-8 px-2.5 rounded-[7px] bg-raised text-fg-strong text-[12.5px] cursor-pointer shadow-[inset_2px_0_0_var(--color-blue)]"
                        } else {
                            "settings-nav-item shrink-0 @[560px]:w-full flex items-center gap-2 h-7 @[560px]:h-8 px-2.5 rounded-[7px] border border-line2 @[560px]:border-transparent text-fg-dim text-[12.5px] cursor-pointer hover:bg-raised hover:text-fg"
                        };
                        rsx! {
                            button { key: "{s.id()}", class: "{nav_cls}",
                                "data-section": "{s.id()}",
                                onclick: move |_| { query.set(String::new()); go(s, folder_c.clone(), None) },
                                span { class: "truncate", "{s.name()}" }
                            }
                        }
                    }
                }
                div { class: "hidden @[560px]:block my-2 h-px bg-line shrink-0" }
                {
                    let s = Section::About;
                    let on = s == section && q.is_empty();
                    let go = go_nav.clone();
                    let folder_c = Some(folder.clone());
                    let nav_cls = if on {
                        "settings-nav-item shrink-0 @[560px]:w-full flex items-center gap-2 h-7 @[560px]:h-8 px-2.5 rounded-[7px] bg-raised text-fg-strong text-[12.5px] cursor-pointer shadow-[inset_2px_0_0_var(--color-blue)]"
                    } else {
                        "settings-nav-item shrink-0 @[560px]:w-full flex items-center gap-2 h-7 @[560px]:h-8 px-2.5 rounded-[7px] border border-line2 @[560px]:border-transparent text-fg-dim text-[12.5px] cursor-pointer hover:bg-raised hover:text-fg"
                    };
                    rsx! {
                        button { key: "{s.id()}", class: "{nav_cls}",
                            "data-section": "{s.id()}",
                            onclick: move |_| { query.set(String::new()); go(s, folder_c.clone(), None) },
                            span { class: "truncate", "{s.name()}" }
                        }
                    }
                }
            }
            // The section, or the search's results. `@container` measures the actual content column.
            div { class: if split_main_scroll { "settings-main @container flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden px-4 @[560px]:px-6 pt-5 pb-0" } else { "settings-main @container flex-1 min-w-0 min-h-0 overflow-y-auto overflow-x-hidden px-4 @[560px]:px-6 py-5" },
                super::confirm::ConfirmInline {}
                if let Some(why) = state.refused.clone() {
                    div { class: "settings-refused mb-4 px-3 py-2 rounded-[8px] border border-red/50 bg-red/10 text-fg text-[12.5px]", role: "alert", "{why}" }
                }
                if !q.is_empty() {
                    SearchResults { hits: hits.clone(), query: q.clone(), on_pick: move |h: Hit| { query.set(String::new()); go_hit(h.section, h.folder.clone(), None) } }
                } else {
                    match section {
                        Section::Harnesses => rsx! { HarnessesSection { agents: agents.clone() } },
                        Section::Agents => rsx! { RosterAgentsSection {} },
                        Section::Folders => rsx! { FoldersSection { pane: pane.clone(), folder: folder.clone(), projects_page: sub.as_deref() == Some("projects"), agents: agents.clone(), listed: listed.clone() } },
                        Section::Approvals | Section::Permissions => {
                            rsx! { PermissionsSection { agents: agents.clone(), folder: folder.clone(), listed: listed.clone() } }
                        }
                        Section::Appearance => rsx! { AppearanceSection {} },
                        Section::Folding => rsx! { FoldingSection { pane: pane.clone(), folder: folder.clone(), listed: listed.clone() } },
                        Section::Chat => rsx! { ChatSection {} },
                        Section::SafeShare => rsx! { SafeShareSection {} },
                        Section::Dictation => rsx! { DictationSection {} },
                        Section::Notifications => rsx! { NotificationsSection {} },
                        Section::Keyboard => rsx! { KeyboardSection {} },
                        Section::Memory => rsx! { MemorySection {} },
                        Section::Messaging => rsx! { MessagingSection {} },
                        Section::Hub => rsx! { crate::features::hub::HubSettingsSection {} },
                        Section::Gateway => rsx! { GatewaySection {} },
                        Section::Prototypes => rsx! { PrototypesSection {} },
                        Section::About => rsx! { AboutSection {} },
                    }
                }
            }
        }
    }
}

#[component]
fn SearchResults(hits: Vec<Hit>, query: String, on_pick: EventHandler<Hit>) -> Element {
    let mut groups: Vec<(Section, Vec<Hit>)> = Vec::new();
    for h in hits {
        match groups.iter_mut().find(|g| g.0 == h.section) {
            Some(g) => g.1.push(h),
            None => groups.push((h.section, vec![h])),
        }
    }
    rsx! {
        div { class: "settings-results flex flex-col gap-4",
            if groups.is_empty() {
                div { class: "text-faint text-[12.5px]", "Nothing in Settings matches “{query}”." }
            }
            for (s, list) in groups {
                div { key: "{s.id()}", class: "flex flex-col gap-1", "data-section": "{s.id()}",
                    SectionHead { title: s.name().to_uppercase() }
                    div { class: "rounded-[10px] border border-line bg-panel overflow-hidden",
                        for (i, h) in list.into_iter().enumerate() {
                            {
                                let h2 = h.clone();
                                rsx! {
                                    button { key: "{i}", class: "settings-hit w-full flex items-center gap-3 text-left px-3.5 py-2 border-b border-raised last:border-b-0 text-[12.5px] cursor-pointer hover:bg-raised",
                                        "data-section": "{h.section.id()}", "data-scope": "{h.scope}",
                                        onclick: move |_| on_pick.call(h2.clone()),
                                        span { class: "min-w-0 flex-1",
                                            span { class: "text-fg", "{h.label}" }
                                            if !h.detail.is_empty() {
                                                span { class: "text-faint", " · {h.detail}" }
                                            }
                                        }
                                        span { class: "shrink-0 text-faint text-[11px]", "{h.scope}" }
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

#[component]
fn SectionHead(title: String, #[props(default)] note: String) -> Element {
    rsx! {
        div { class: "flex flex-wrap items-center gap-x-2 gap-y-0.5 pt-1 pb-1.5 min-w-0",
            span { class: "text-faint text-[11px] font-semibold tracking-[.12em] shrink-0", "{title}" }
            if !note.is_empty() {
                span { class: "ml-auto text-faint text-[11px] min-w-0 flex-1 text-right break-words", "{note}" }
            }
        }
    }
}

#[component]
fn Card(children: Element) -> Element {
    rsx! { div { class: "settings-card rounded-[10px] border border-line bg-panel overflow-hidden mb-5 min-w-0 max-w-full", {children} } }
}

/// A row: its label, then its control, then its note (where it comes from).
#[component]
fn Line(label: String, #[props(default)] marked: bool, #[props(default)] note: String, #[props(default)] id: String, #[props(default)] icon: Option<AgentKind>, children: Element) -> Element {
    rsx! {
        div { class: "settings-row flex items-center gap-x-3 gap-y-1.5 min-h-[46px] px-4 py-2 border-b border-raised last:border-b-0 text-[12.5px] flex-wrap min-w-0",
            "data-row": "{id}", "data-marked": if marked { "yes" } else { "no" },
            span { class: if marked { "w-1 self-stretch -ml-2 rounded-full bg-blue shrink-0" } else { "w-1 self-stretch -ml-2 shrink-0" },
                title: if marked { "Custom value for this folder" } else { "" } }
            span { class: "settings-label w-[calc(100%-16px)] @[680px]:w-[190px] shrink-0 inline-flex items-center gap-2.5 text-fg min-w-0",
                if let Some(k) = icon { AgentIcon { kind: k, size: 15 } }
                span { class: "truncate", "{label}" }
            }
            div { class: "flex items-center gap-2 flex-wrap min-w-0 max-w-full", {children} }
            if !note.is_empty() {
                span { class: "settings-note w-full @[680px]:w-auto @[680px]:ml-auto @[680px]:flex-1 text-faint text-[11.5px] @[680px]:text-right min-w-0 break-words", "{note}" }
            }
        }
    }
}

/// Two or more choices, one on.
#[component]
fn Segmented(choices: Vec<(String, String)>, value: String, on_pick: EventHandler<String>, #[props(default)] name: String) -> Element {
    rsx! {
        div { class: "segmented inline-flex rounded-[7px] border border-line2 overflow-hidden", "data-name": "{name}",
            for (v, label) in choices {
                {
                    let on = v == value;
                    let v2 = v.clone();
                    rsx! {
                        button { key: "{v}", class: if on { "seg h-7 px-3 bg-raised text-fg-strong text-[12px] cursor-pointer border-r border-line2 last:border-r-0" } else { "seg h-7 px-3 text-muted text-[12px] cursor-pointer border-r border-line2 last:border-r-0 hover:text-fg" },
                            "data-value": "{v}", "aria-pressed": if on { "true" } else { "false" },
                            onclick: move |_| on_pick.call(v2.clone()),
                            "{label}"
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn Toggle(on: bool, on_change: EventHandler<bool>, #[props(default)] name: String, #[props(default)] disabled: bool) -> Element {
    rsx! {
        button { class: if disabled { "toggle relative w-9 h-5 rounded-full bg-card border border-line2 opacity-50 cursor-not-allowed" } else if on { "toggle relative w-9 h-5 rounded-full bg-blue cursor-pointer" } else { "toggle relative w-9 h-5 rounded-full bg-card border border-line2 cursor-pointer" },
            "data-name": "{name}", "aria-pressed": if on { "true" } else { "false" }, disabled,
            onclick: move |_| if !disabled { on_change.call(!on) },
            span { class: if on { "absolute top-[3px] left-[19px] size-3.5 rounded-full bg-bg transition-all" } else { "absolute top-[2px] left-[2px] size-3.5 rounded-full bg-muted transition-all" } }
        }
    }
}

/// Change the app-wide settings: the host keeps them and tells every page.
fn change(prefs: PrefsCtx, on_intent: EventHandler<ChatIntent>, f: impl FnOnce(&mut AppSettings)) {
    let mut s = prefs.state.peek().settings.clone();
    f(&mut s);
    on_intent.call(ChatIntent::SetSettings(s));
}

// ---- Harnesses ----

#[component]
fn HarnessesSection(agents: Vec<AgentEntry>) -> Element {
    let prefs = use_context::<PrefsCtx>();
    let on_intent = use_context::<PaneCtx>().on_intent;
    let settings = prefs.state.read().settings.clone();
    let vis = visible_agents(&agents);
    // The harness whose Details drawer is open.
    let mut can_open = use_signal(|| None::<String>);
    let show_protocol_badge = crate::agents::on(wire::devflags::SETTINGS_AGENTS_PROTOCOL_BADGE);
    let perms_ctx = try_consume_context::<crate::perms::PermsCtx>();
    rsx! {
        div { class: "settings-harnesses settings-agents min-w-0",
            div { class: "flex flex-wrap items-center gap-2 mb-4 min-w-0",
                h2 { class: "text-fg-strong font-semibold text-[16px]", "Harnesses" }
                span { class: "ml-auto shrink-0", super::agent_guidance::CheckAgentsButton { on_intent } }
            }
            Card {
                for a in vis.iter() {
                    {
                        let (status, tone) = status_words(a);
                        let shared = a.sign_in.is_some();
                        let in_pioneers = a.folder.as_ref().is_some_and(|f| f.pioneer && f.signed_in.is_some());
                        let d = settings.agent(&a.id.0);
                        let (id1, id2, id3, id4) = (a.id.0.clone(), a.id.0.clone(), a.id.0.clone(), a.id.0.clone());
                        let current = d.start_mode.clone().unwrap_or_default();
                        let own = app_start_mode(a, &AppSettings::default());
                        let own_id = a.modes.first().map(|m| m.id.as_str()).unwrap_or("");
                        let is_open = can_open() == Some(a.id.0.clone());
                        let sb_active = perms_ctx.is_some_and(|c| c.state.read().sandbox_effective_for(&a.id));
                        let effective_mode = if current.is_empty() { own_id } else { current.as_str() };
                        let overridden = !a.modes.is_empty() && sb_active && wire::perms::is_bypass_mode(effective_mode);
                        let status_cls = if d.on { tone } else { "text-faint" };
                        let status_text = if d.on { status.clone() } else { "Disabled".to_owned() };
                        let opt_rows: Vec<(&str, &str, Vec<wire::ModeInfo>, Option<String>)> = if a.learns_options {
                            vec![
                                ("model", "Model", a.models.clone(), d.model.clone()),
                                ("effort", "Effort", a.efforts.clone(), d.effort.clone()),
                            ]
                        } else {
                            vec![]
                        };
                        rsx! {
                            div { key: "{a.id.0}", class: "agent-row flex flex-wrap items-center gap-x-2 gap-y-1.5 px-3.5 py-2 border-b border-raised last:border-b-0 text-[12.5px] min-w-0",
                                "data-agent": "{a.id.0}", "data-on": if d.on { "yes" } else { "no" },
                                button {
                                    class: if is_open {
                                        "agent-can-toggle shrink-0 h-6 w-6 grid place-items-center rounded-[6px] border border-blue/60 bg-raised text-fg-strong text-[11px] cursor-pointer"
                                    } else {
                                        "agent-can-toggle shrink-0 h-6 w-6 grid place-items-center rounded-[6px] border border-transparent text-muted text-[11px] cursor-pointer hover:bg-raised hover:text-fg"
                                    },
                                    "data-agent": "{a.id.0}",
                                    "aria-expanded": if is_open { "true" } else { "false" },
                                    title: "Adapter version, protocol, capabilities, and folder settings",
                                    onclick: move |_| can_open.set(if can_open() == Some(id3.clone()) { None } else { Some(id3.clone()) }),
                                    span { class: if is_open { "inline-block rotate-90 transition-transform" } else { "inline-block transition-transform" }, "▸" }
                                }
                                AgentIcon { kind: a.kind, size: 16 }
                                div { class: "flex flex-col min-w-0 flex-1 leading-tight",
                                    span {
                                        class: if d.on { "text-fg-strong font-semibold text-[13px] truncate cursor-pointer" } else { "text-muted font-semibold text-[13px] line-through decoration-faint truncate cursor-pointer" },
                                        onclick: move |_| can_open.set(if can_open() == Some(id4.clone()) { None } else { Some(id4.clone()) }),
                                        "{a.label}"
                                    }
                                    span { class: "agent-status inline-flex items-center gap-1.5 min-w-0 text-[11.5px] {status_cls}",
                                        span { class: "size-[7px] shrink-0 rounded-full bg-current" }
                                        span { class: "min-w-0 whitespace-nowrap truncate", title: "{status}", "{status_text}" }
                                    }
                                }
                                if shared && in_pioneers {
                                    span { class: "shared-mark inline-flex px-2 py-0.5 rounded-[5px] border border-line2 bg-bg text-fg-dim text-[11px] whitespace-nowrap shrink-0", "data-where": "pioneer",
                                        title: "Sign-in and settings are kept in Pioneer's isolated folder for this harness",
                                        "Pioneer-only login"
                                    }
                                } else if shared {
                                    span { class: "shared-mark inline-flex px-2 py-0.5 rounded-[5px] border border-line2 bg-bg text-faint text-[11px] whitespace-nowrap shrink-0", "data-where": "shared",
                                        title: "Uses this harness's own login on your computer",
                                        "Uses system login"
                                    }
                                }
                                div { class: "ml-auto shrink-0 inline-flex items-center gap-2",
                                    if !a.modes.is_empty() {
                                        select { class: "agent-start-mode h-7 max-w-[148px] px-2 rounded-md border border-line2 bg-bg text-fg text-[12px]",
                                            "data-agent": "{a.id.0}", title: "Default start mode for new chats",
                                            onchange: move |e| {
                                                let v = e.value();
                                                let id = id1.clone();
                                                change(prefs, on_intent, move |s| { s.agents.entry(id).or_default().start_mode = Some(v).filter(|v| !v.is_empty()); })
                                            },
                                            option { value: "", selected: current.is_empty(), "Default ({own})" }
                                            for m in a.modes.iter() {
                                                option { value: "{m.id}", selected: m.id == current, "{m.name}" }
                                            }
                                        }
                                        if overridden {
                                            span {
                                                class: "start-mode-override-hint inline-flex items-center justify-center h-6 w-6 shrink-0 rounded-[6px] border border-yellow/40 bg-yellow/10 text-yellow cursor-help",
                                                "data-override": "yes",
                                                title: "File protection active — new chats ask before sensitive actions.",
                                                "aria-label": "File protection active — new chats ask before sensitive actions.",
                                                OverrideShieldGlyph {}
                                            }
                                        }
                                    }
                                    Toggle { name: format!("agent-on-{}", a.id.0), on: d.on,
                                        on_change: move |v: bool| { let id = id2.clone(); change(prefs, on_intent, move |s| { s.agents.entry(id).or_default().on = v; }) } }
                                }
                            }
                            super::agent_guidance::AgentGuideRow { agent: a.clone() }
                            if is_open {
                                div { key: "{a.id.0}-details", class: "agent-details border-b border-raised bg-bg/40 px-4 py-3 flex flex-col gap-3 text-[12px] min-w-0",
                                    "data-agent": "{a.id.0}",
                                    div { class: "grid grid-cols-1 @[420px]:grid-cols-[96px_minmax(0,1fr)] gap-x-3 gap-y-2 min-w-0",
                                        span { class: "text-faint text-[11.5px]", "Adapter" }
                                        div { class: "flex flex-wrap items-center gap-2 min-w-0",
                                            span { class: "agent-source font-mono text-[12px] text-fg break-all",
                                                title: "{a.source.clone().unwrap_or_default()}",
                                                "{a.source.clone().unwrap_or_default()}"
                                            }
                                            if show_protocol_badge {
                                                if let Some(badge) = protocol_badge_info(a) {
                                                    {
                                                        let badge_style = protocol_badge_style(badge.tone, d.on);
                                                        rsx! {
                                                            span {
                                                                class: "agent-protocol-badge inline-flex items-center gap-1.5 shrink-0 whitespace-nowrap rounded-full font-medium leading-none",
                                                                style: "{badge_style}",
                                                                "data-protocol": "{badge.data_protocol}",
                                                                "data-live": if badge.live { "yes" } else { "no" },
                                                                title: "{badge.tooltip}",
                                                                if badge.live {
                                                                    span { class: "rounded-full shrink-0", style: "width: 6px; height: 6px; background: currentColor;" }
                                                                }
                                                                "{badge.label}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            if let Some(u) = a.version_unread {
                                                span { class: "agent-version-unread text-yellow/90 text-[11px] min-w-0 break-words", "data-exit": "{u.exit.map(|c| c.to_string()).unwrap_or_default()}",
                                                    "{u.words()}"
                                                }
                                            }
                                        }
                                    }
                                    if a.modes.is_empty() {
                                        div { class: "grid grid-cols-1 @[420px]:grid-cols-[96px_minmax(0,1fr)] gap-x-3 gap-y-1 pt-2 border-t border-raised min-w-0",
                                            span { class: "text-faint text-[11.5px]", "Start mode" }
                                            span { class: "text-faint text-[12px] min-w-0 flex-1 break-words", "Default ({own}) — modes appear after this harness runs once." }
                                        }
                                    }
                                    if !opt_rows.is_empty() {
                                        div { class: "agent-defaults grid grid-cols-1 @[420px]:grid-cols-[96px_minmax(0,1fr)] gap-x-3 gap-y-2 pt-2 border-t border-raised min-w-0", "data-agent": "{a.id.0}",
                                            span { class: "text-faint text-[11.5px] pt-1", "Model / Effort" }
                                            div { class: "grid grid-cols-1 @[460px]:grid-cols-2 gap-x-3 gap-y-2 min-w-0",
                                                for (key, label, choices, cur) in opt_rows {
                                                    {
                                                        let id = a.id.0.clone();
                                                        let cur = cur.unwrap_or_default();
                                                        rsx! {
                                                            div { key: "{key}", class: "flex items-center gap-2 min-w-0",
                                                                span { class: "w-[44px] shrink-0 text-faint text-[12px]", "{label}" }
                                                                if choices.is_empty() {
                                                                    span { class: "text-faint text-[12px] min-w-0 flex-1 break-words", "Harness default" }
                                                                } else {
                                                                    select { class: "agent-{key} flex-1 min-w-0 w-full h-7 px-2 rounded-md border border-line2 bg-bg text-fg text-[12px]",
                                                                        onchange: move |e| {
                                                                            let v = Some(e.value()).filter(|v| !v.is_empty());
                                                                            let id = id.clone();
                                                                            change(prefs, on_intent, move |s| { let x = s.agents.entry(id).or_default(); if key == "model" { x.model = v } else { x.effort = v } })
                                                                        },
                                                                        option { value: "", selected: cur.is_empty(), "Harness default" }
                                                                        for m in choices.iter() {
                                                                            option { value: "{m.id}", selected: m.id == cur, "{m.name}" }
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
                                    AgentCan { key: "{a.id.0}-can", agent: a.clone() }
                                    if let Some(f) = a.folder.clone() {
                                        AgentFolderRow { key: "{a.id.0}-folder", agent: a.id.0.clone(), name: a.look.as_ref().map(|l| l.name.clone()).unwrap_or_else(|| a.label.clone()), folder: f }
                                    }
                                    if a.shows_pages {
                                        PagesOutside {
                                            key: "{a.id.0}-pages",
                                            mode: settings.chat.pages_outside,
                                            allowed: settings.chat.pages_allowed.clone(),
                                            embedded: true,
                                        }
                                    }
                                    if let Some(l) = a.guide.as_ref().and_then(|g| g.licence.clone()) {
                                        div { class: "agent-details-terms pt-2 border-t border-raised text-faint text-[11.5px] leading-relaxed min-w-0 break-words",
                                            "Terms: "
                                            a {
                                                class: "guide-link text-blue underline decoration-blue/40 underline-offset-2 hover:decoration-blue break-all",
                                                href: "{l}",
                                                target: "_blank",
                                                rel: "noopener noreferrer",
                                                title: "{l}",
                                                "{l}"
                                            }
                                            if let Some(note) = a.guide.as_ref().and_then(|g| g.note.clone()) {
                                                " · {note}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            HostSccacheNotice {}
            if crate::agents::on(wire::devflags::AGENT_BUILD_GOVERNANCE) {
                AgentResourceLimitsCard {}
            }
        }
    }
}

/// Always-ON conditional notice in Settings › Harnesses whenever a local `sccache` TCP server
/// answers on `127.0.0.1:4226` (shown regardless of whether `agent-build-governance` is enabled).
#[component]
fn HostSccacheNotice() -> Element {
    let prefs = use_context::<PrefsCtx>();
    let detected = prefs.state.read().about.governance.host_sccache_detected;
    if !detected {
        return rsx! {};
    }
    rsx! {
        div {
            class: "governance-sccache-notice mt-4 px-3.5 py-2.5 rounded-[9px] border border-yellow/40 bg-yellow/10 text-yellow text-[12.5px] leading-snug",
            "An sccache server is running on this computer. Sandboxed agents can reach it."
        }
    }
}

#[cfg(target_arch = "wasm32")]
async fn fetch_build_queue_json(method: &str, url: &str, json_body: Option<&str>) -> Option<String> {
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    let window = web_sys::window()?;
    let init = web_sys::RequestInit::new();
    init.set_method(method);
    let headers = web_sys::Headers::new().ok()?;
    let _ = headers.set("Accept", "application/json");
    if let Some(body) = json_body {
        let _ = headers.set("Content-Type", "application/json");
        init.set_body(&JsValue::from_str(body));
    }
    init.set_headers(&headers);
    let req = web_sys::Request::new_with_str_and_init(url, &init).ok()?;
    let resp_val = JsFuture::from(window.fetch_with_request(&req)).await.ok()?;
    let resp: web_sys::Response = resp_val.dyn_into().ok()?;
    if !resp.ok() {
        return None;
    }
    let text_promise = resp.text().ok()?;
    JsFuture::from(text_promise).await.ok()?.as_string()
}

#[cfg(not(target_arch = "wasm32"))]
async fn fetch_build_queue_json(_method: &str, _url: &str, _json_body: Option<&str>) -> Option<String> {
    None
}

#[component]
fn AgentResourceLimitsCard() -> Element {
    let prefs = use_context::<PrefsCtx>();
    let on_intent = use_context::<PaneCtx>().on_intent;
    let state = prefs.state.read().clone();
    let gov_cfg = state.settings.governance.clone();
    let gov_about = state.about.governance.clone();
    let rust_detected = gov_about.rust_detected;
    let sccache_flag_on = crate::agents::on(wire::devflags::RUST_PROJECT_SCCACHE);
    let mut queue_snap = use_signal(|| Option::<wire::BuildQueueSnapshot>::None);
    let mut sccache_snap = use_signal(|| Option::<wire::SccacheStatusSnapshot>::None);
    let mut releasing = use_signal(|| false);
    let mut clearing_sccache = use_signal(|| false);

    use_effect(move || {
        let is_rust = prefs.state.read().about.governance.rust_detected;
        if !is_rust {
            return;
        }
        let scc_on = crate::agents::on(wire::devflags::RUST_PROJECT_SCCACHE);
        spawn(async move {
            loop {
                if let Some(text) = fetch_build_queue_json("POST", "/api/build-queue/status", None).await {
                    if let Ok(snap) = serde_json::from_str::<wire::BuildQueueSnapshot>(&text) {
                        queue_snap.set(Some(snap));
                    }
                }
                if scc_on {
                    if let Some(text) = fetch_build_queue_json("POST", "/api/sccache/status", None).await {
                        if let Ok(snap) = serde_json::from_str::<wire::SccacheStatusSnapshot>(&text) {
                            sccache_snap.set(Some(snap));
                        }
                    }
                }
                crate::clock::sleep_ms(2500).await;
            }
        });
    });

    let active_preset = gov_cfg.preset.as_str();
    let has_custom = gov_cfg.ram_hard_pct.is_some()
        || gov_cfg.swap_gb.is_some()
        || gov_cfg.build_slots.is_some()
        || gov_cfg.jobs_per_build.is_some();
    let summary_text = if gov_about.slice_active {
        format!(
            "Keeps heavy agent builds from slowing down your desktop ({}% soft / {}% hard RAM cap, {} GB swap cap). One heavy build can still slow other agents. Limits manage fairness, not security.",
            gov_about.effective_ram_soft_pct,
            gov_about.effective_ram_hard_pct,
            gov_about.effective_swap_gb
        )
    } else {
        "System memory limits are unavailable on this machine. Agents run at lower CPU and disk priority with capped parallel builds, without a shared memory cap. Limits manage fairness, not security.".to_owned()
    };
    let rust_badge = gov_about
        .rust_version
        .as_deref()
        .map(|v| format!("Rust {v}"))
        .unwrap_or_else(|| "Rust".to_owned());

    let balanced_slots: u32 = if gov_about.total_ram_gb < 24 {
        1
    } else if gov_about.total_ram_gb < 56 {
        2
    } else {
        3
    };
    let fast_slots: u32 = if gov_about.total_ram_gb < 24 {
        2
    } else if gov_about.total_ram_gb < 56 {
        3
    } else {
        4
    };
    let slot_word = |n: u32| if n == 1 { "1 build slot".to_owned() } else { format!("{n} build slots") };
    let presets: [(&str, &str, String); 3] = [
        (
            "quiet",
            "Quiet",
            if rust_detected { "45%/65% RAM · 2 GB swap · 1 build slot".to_owned() } else { "45%/65% RAM · 2 GB swap".to_owned() },
        ),
        (
            "balanced",
            "Balanced",
            if rust_detected {
                format!("60%/80% RAM · 4 GB swap · {}", slot_word(balanced_slots))
            } else {
                "60%/80% RAM · 4 GB swap".to_owned()
            },
        ),
        (
            "fast",
            "Fast",
            if rust_detected {
                format!("75%/85% RAM · 8 GB swap · {}", slot_word(fast_slots))
            } else {
                "75%/85% RAM · 8 GB swap".to_owned()
            },
        ),
    ];

    let max_jobs = gov_about.max_jobs_allowed.clamp(1, 16);
    let cur_ram_hard = gov_cfg.ram_hard_pct.map(|v| v.to_string()).unwrap_or_default();
    let cur_swap = gov_cfg.swap_gb.map(|v| v.to_string()).unwrap_or_default();
    let cur_slots = gov_cfg.build_slots.map(|v| v.to_string()).unwrap_or_default();
    let cur_jobs = gov_cfg.jobs_per_build.map(|v| v.to_string()).unwrap_or_default();
    let cur_debug = if gov_cfg.rust_debug == "project" { "project" } else { "lean" };

    rsx! {
        div { class: "governance-card mt-5 rounded-[10px] border border-line bg-panel overflow-hidden text-[12.5px] min-w-0",
            div { class: "px-4 py-3 border-b border-raised flex flex-wrap items-center gap-2 min-w-0",
                span { class: "text-fg-strong font-semibold text-[13.5px]", "Agent resource limits" }
                if gov_about.slice_active {
                    span {
                        class: "governance-status-badge inline-flex items-center gap-1.5 px-2 py-0.5 rounded-full border border-green/40 bg-green/10 text-green text-[11px] font-medium",
                        "data-mode": "active",
                        span { class: "size-[6px] rounded-full bg-current" }
                        "Active"
                    }
                } else {
                    span {
                        class: "governance-status-badge inline-flex items-center gap-1.5 px-2 py-0.5 rounded-full border border-yellow/40 bg-yellow/10 text-yellow text-[11px] font-medium",
                        "data-mode": "basic",
                        span { class: "size-[6px] rounded-full bg-current" }
                        "Basic mode"
                    }
                }
                if rust_detected {
                    span {
                        class: "governance-rust-badge ml-auto inline-flex items-center px-2 py-0.5 rounded-[6px] border border-line2 bg-bg text-fg-dim font-mono text-[11px]",
                        "{rust_badge}"
                    }
                }
            }
            div { class: "px-4 py-3 flex flex-col gap-3 min-w-0",
                p { class: "text-fg-dim text-[12px] leading-relaxed", "{summary_text}" }
                if gov_about.slice_active {
                    p { class: "text-faint text-[11.5px] leading-snug",
                        "Ending a chat stops background processes it started outside Project Services within 20 seconds."
                    }
                }
                if let Some(warn) = gov_about.apply_warning.clone() {
                    div { class: "px-3 py-2 rounded-[7px] border border-yellow/40 bg-yellow/10 text-yellow text-[12px]",
                        "{warn}"
                    }
                }
                if rust_detected && !gov_about.shim_ready {
                    div { class: "governance-shim-note px-3 py-2 rounded-[7px] border border-line2 bg-bg text-faint text-[11.5px]",
                        "Automatic Rust build queueing is unavailable for this build; static per-agent job limits are active."
                    }
                }
                div { class: "governance-presets grid grid-cols-1 @[480px]:grid-cols-3 gap-2 min-w-0",
                    for (key, title, desc) in presets {
                        {
                            let selected = active_preset == key && !has_custom;
                            let preset_key = key.to_owned();
                            rsx! {
                                button {
                                    key: "{key}",
                                    class: if selected {
                                        "governance-preset flex flex-col items-start gap-0.5 px-3 py-2 rounded-[8px] border border-blue bg-blue/12 text-left cursor-pointer"
                                    } else {
                                        "governance-preset flex flex-col items-start gap-0.5 px-3 py-2 rounded-[8px] border border-line2 bg-bg text-left cursor-pointer hover:border-blue/60"
                                    },
                                    "data-preset": "{key}",
                                    "aria-pressed": if selected { "true" } else { "false" },
                                    onclick: move |_| {
                                        let p = preset_key.clone();
                                        change(prefs, on_intent, move |s| {
                                            s.governance.preset = p;
                                            s.governance.ram_hard_pct = None;
                                            s.governance.swap_gb = None;
                                            s.governance.build_slots = None;
                                            s.governance.jobs_per_build = None;
                                        });
                                    },
                                    span { class: "text-fg-strong font-semibold text-[12.5px]", "{title}" }
                                    span { class: "text-faint text-[11px] leading-snug", "{desc}" }
                                }
                            }
                        }
                    }
                }
                if rust_detected {
                    {
                        let snap = queue_snap();
                        let active_slots = snap.as_ref().map(|s| s.active_slots).unwrap_or(0);
                        let max_slots = snap
                            .as_ref()
                            .map(|s| s.max_slots)
                            .unwrap_or(gov_about.effective_build_slots as usize);
                        let waiting = snap.as_ref().map(|s| s.waiting_count).unwrap_or(0);
                        let active_items = snap.map(|s| s.active).unwrap_or_default();
                        rsx! {
                            div { class: "governance-queue-strip px-3 py-2.5 rounded-[8px] border border-raised bg-bg/60 flex flex-col gap-2 text-[12px]",
                                div { class: "flex flex-wrap items-center gap-2",
                                    span { class: "text-fg font-medium", "Rust build queue" }
                                    span { class: "text-faint font-mono text-[11.5px]",
                                        "{active_slots} / {max_slots} slots active · {waiting} waiting"
                                    }
                                    if active_slots > 0 {
                                        button {
                                            class: "governance-release-slot ml-auto h-6 px-2.5 rounded-[6px] border border-line2 bg-card text-fg text-[11.5px] cursor-pointer hover:border-blue disabled:opacity-50",
                                            disabled: releasing(),
                                            title: "Returns a held slot to the queue without stopping the running build",
                                            onclick: move |_| {
                                                releasing.set(true);
                                                spawn(async move {
                                                    let _ = fetch_build_queue_json("POST", "/api/build-queue/release", Some("{}")).await;
                                                    if let Some(text) = fetch_build_queue_json("POST", "/api/build-queue/status", None).await {
                                                        if let Ok(snap) = serde_json::from_str::<wire::BuildQueueSnapshot>(&text) {
                                                            queue_snap.set(Some(snap));
                                                        }
                                                    }
                                                    releasing.set(false);
                                                });
                                            },
                                            if releasing() { "Releasing..." } else { "Release slot" }
                                        }
                                    }
                                }
                                if !active_items.is_empty() {
                                    div { class: "flex flex-wrap gap-1.5",
                                        for item in active_items {
                                            span {
                                                key: "{item.lease_id}",
                                                class: "inline-flex items-center gap-1.5 px-2 py-0.5 rounded-[5px] border border-line2 bg-panel text-fg-dim text-[11px]",
                                                "{item.label} · cargo {item.subcommand} · {item.elapsed_secs}s"
                                            }
                                        }
                                    }
                                }
                                if !gov_about.slice_active {
                                    div { class: "text-faint text-[11px]",
                                        "In Basic mode, the build queue is the only active limit and is cooperative."
                                    }
                                }
                            }
                        }
                    }
                }
                details { class: "governance-customize rounded-[8px] border border-raised bg-bg/40 overflow-hidden text-[12px]",
                    summary { class: "px-3 py-2 text-fg-dim cursor-pointer select-none hover:text-fg",
                        if has_custom { "Customize limits (custom)" } else { "Customize limits" }
                    }
                    div { class: "border-t border-raised px-3 py-3 flex flex-col gap-3 min-w-0",
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            div { class: "flex flex-col",
                                span { class: "text-fg", "Shared RAM hard cap" }
                                span { class: "text-faint text-[11px]", "Soft limit tracks 10% to 20% lower so agents slow down before hitting the ceiling." }
                            }
                            select {
                                class: "governance-ram-hard h-7 px-2 rounded-md border border-line2 bg-bg text-fg text-[12px]",
                                onchange: move |e| {
                                    let val = e.value().parse::<u32>().ok();
                                    change(prefs, on_intent, move |s| { s.governance.ram_hard_pct = val; });
                                },
                                option { value: "", selected: cur_ram_hard.is_empty(), "Preset default ({gov_about.effective_ram_hard_pct}%)" }
                                for pct in [50u32, 55, 60, 65, 70, 75, 80, 85] {
                                    option { value: "{pct}", selected: cur_ram_hard == pct.to_string(), "{pct}%" }
                                }
                            }
                        }
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            div { class: "flex flex-col",
                                span { class: "text-fg", "Swap spill cap" }
                                span { class: "text-faint text-[11px]", "Limits how much memory agent builds can push into swap." }
                            }
                            select {
                                class: "governance-swap-gb h-7 px-2 rounded-md border border-line2 bg-bg text-fg text-[12px]",
                                onchange: move |e| {
                                    let val = e.value().parse::<u32>().ok();
                                    change(prefs, on_intent, move |s| { s.governance.swap_gb = val; });
                                },
                                option { value: "", selected: cur_swap.is_empty(), "Preset default ({gov_about.effective_swap_gb} GB)" }
                                for gb in [2u32, 4, 6, 8] {
                                    option { value: "{gb}", selected: cur_swap == gb.to_string(), "{gb} GB" }
                                }
                            }
                        }
                        if rust_detected {
                            div { class: "flex flex-wrap items-center justify-between gap-2 pt-2 border-t border-raised",
                                div { class: "flex flex-col",
                                    span { class: "text-fg", "Parallel Rust build slots" }
                                    span { class: "text-faint text-[11px]", "How many agent cargo builds can compile at once." }
                                }
                                select {
                                    class: "governance-build-slots h-7 px-2 rounded-md border border-line2 bg-bg text-fg text-[12px]",
                                    onchange: move |e| {
                                        let val = e.value().parse::<u32>().ok();
                                        change(prefs, on_intent, move |s| { s.governance.build_slots = val; });
                                    },
                                    option { value: "", selected: cur_slots.is_empty(), "Preset default ({gov_about.effective_build_slots})" }
                                    for n in 1u32..=4 {
                                        option { value: "{n}", selected: cur_slots == n.to_string(), "{n}" }
                                    }
                                }
                            }
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                div { class: "flex flex-col",
                                    span { class: "text-fg", "Jobs per active Rust build" }
                                    span { class: "text-faint text-[11px]", "Applies immediately to active chats on their next build (capped at {max_jobs} on this machine)." }
                                }
                                select {
                                    class: "governance-jobs-per-build h-7 px-2 rounded-md border border-line2 bg-bg text-fg text-[12px]",
                                    onchange: move |e| {
                                        let val = e.value().parse::<u32>().ok();
                                        change(prefs, on_intent, move |s| { s.governance.jobs_per_build = val; });
                                    },
                                    option { value: "", selected: cur_jobs.is_empty(), "Auto ({gov_about.effective_jobs_per_build})" }
                                    for j in 1u32..=max_jobs {
                                        option { value: "{j}", selected: cur_jobs == j.to_string(), "{j}" }
                                    }
                                }
                            }
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                div { class: "flex flex-col max-w-[340px]",
                                    span { class: "text-fg", "Rust dev/test debug info" }
                                    span { class: "text-faint text-[11px]", "Lean keeps file and line numbers in backtraces while cutting linker memory. Overrides Cargo.toml debug settings while selected." }
                                }
                                select {
                                    class: "governance-rust-debug h-7 px-2 rounded-md border border-line2 bg-bg text-fg text-[12px]",
                                    onchange: move |e| {
                                        let v = e.value();
                                        change(prefs, on_intent, move |s| { s.governance.rust_debug = v; });
                                    },
                                    option { value: "lean", selected: cur_debug == "lean", "Lean (line tables)" }
                                    option { value: "project", selected: cur_debug == "project", "Project default" }
                                }
                            }
                            if gov_about.mold_detected {
                                div { class: "flex flex-wrap items-center justify-between gap-2",
                                    div { class: "flex flex-col max-w-[340px]",
                                        span { class: "text-fg", "Use mold linker" }
                                        span { class: "text-faint text-[11px]", "Uses the installed mold linker via RUSTFLAGS (replaces rustflags in .cargo/config.toml and keeps separate Cargo cache fingerprints)." }
                                    }
                                    Toggle {
                                        name: "governance-use-mold".to_owned(),
                                        on: gov_cfg.use_mold,
                                        on_change: move |v: bool| {
                                            change(prefs, on_intent, move |s| { s.governance.use_mold = v; });
                                        }
                                    }
                                }
                            } else {
                                div { class: "governance-missing-mold px-3 py-2 rounded-[8px] border border-yellow/35 bg-yellow/10 text-yellow text-[11.5px] leading-snug",
                                    "Faster linking available (mold not found): Rust builds link much faster with mold. Install it with your package manager (for example: sudo pacman -S mold or sudo apt install mold)."
                                }
                            }

                            if sccache_flag_on {
                                div { class: "pt-2.5 mt-1 border-t border-raised flex flex-col gap-2.5",
                                    div { class: "flex flex-wrap items-center justify-between gap-2",
                                        div { class: "flex flex-col max-w-[340px]",
                                            span { class: "text-fg font-medium", "Shared project Rust cache (sccache)" }
                                            span { class: "text-faint text-[11px]", "Shares compiled crates across sibling worktrees of the same project inside a confined per-project cache. Disables incremental compilation so cached builds are ~2x faster across worktrees (tiny single-worktree edits may take slightly longer)." }
                                        }
                                        Toggle {
                                            name: "governance-rust-project-sccache".to_owned(),
                                            on: gov_cfg.rust_project_sccache_enabled && gov_about.sccache_detected && gov_about.sccache_confinement_ready,
                                            disabled: !gov_about.sccache_detected || !gov_about.sccache_confinement_ready,
                                            on_change: move |v: bool| {
                                                change(prefs, on_intent, move |s| { s.governance.rust_project_sccache_enabled = v; });
                                            }
                                        }
                                    }

                                    if !gov_about.sccache_detected {
                                        div { class: "governance-missing-sccache px-3 py-2 rounded-[8px] border border-yellow/35 bg-yellow/10 text-yellow text-[11.5px] leading-snug",
                                            "Shared worktree cache available (sccache not found): Sibling worktrees can share compiled Rust crates ~2x faster. Install sccache (for example: cargo install sccache or your package manager) to enable it."
                                        }
                                    } else if !gov_about.sccache_confinement_ready {
                                        div { class: "governance-missing-confinement px-3 py-2 rounded-[8px] border border-yellow/35 bg-yellow/10 text-yellow text-[11.5px] leading-snug",
                                            {gov_about.sccache_unavailable_reason.clone().unwrap_or_else(|| "Shared project cache requires OS file and network confinement on this host; using per-session isolation.".to_owned())}
                                        }
                                    } else {
                                        {
                                            let snap = sccache_snap.read().clone().unwrap_or_default();
                                            let mb = snap.total_cache_bytes as f64 / (1024.0 * 1024.0);
                                            let used_label = if mb >= 1024.0 {
                                                format!("{:.2} GB", mb / 1024.0)
                                            } else {
                                                format!("{:.1} MB", mb)
                                            };
                                            let proj_cap = gov_cfg.sccache_project_cap_gb;
                                            let glob_cap = gov_cfg.sccache_global_cap_gb;
                                            let clear_btn_text = if clearing_sccache() { "Clearing…" } else { "Clear cache & stop" };
                                            rsx! {
                                                div { class: "governance-sccache-stats flex flex-wrap items-center justify-between gap-2 px-3 py-2 rounded-[8px] border border-line2 bg-bg text-[11.5px]",
                                                    div { class: "flex flex-wrap items-center gap-3 text-fg-dim",
                                                        span { "Hits: ", strong { class: "text-fg-strong", "{snap.total_hits}" } }
                                                        span { "Misses: ", strong { class: "text-fg-strong", "{snap.total_misses}" } }
                                                        span { "Cache used: ", strong { class: "text-fg-strong", "{used_label}" } }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "governance-sccache-clear h-6 px-2.5 rounded-[6px] border border-line2 bg-card text-fg-dim text-[11px] cursor-pointer hover:text-fg hover:border-blue disabled:opacity-50",
                                                        disabled: clearing_sccache(),
                                                        onclick: move |_| {
                                                            clearing_sccache.set(true);
                                                            spawn(async move {
                                                                if let Some(body) = fetch_build_queue_json("POST", "/api/sccache/clear", Some("{}")).await {
                                                                    if let Ok(parsed) = serde_json::from_str::<wire::SccacheStatusSnapshot>(&body) {
                                                                        sccache_snap.set(Some(parsed));
                                                                    }
                                                                }
                                                                clearing_sccache.set(false);
                                                            });
                                                        },
                                                        "{clear_btn_text}"
                                                    }
                                                }
                                                div { class: "flex flex-wrap items-center justify-between gap-2",
                                                    span { class: "text-fg-dim text-[11.5px]", "Per-project cache limit" }
                                                    select {
                                                        class: "governance-sccache-proj-cap h-7 px-2 rounded-md border border-line2 bg-bg text-fg text-[12px]",
                                                        onchange: move |e| {
                                                            if let Ok(v) = e.value().parse::<u32>() {
                                                                change(prefs, on_intent, move |s| { s.governance.sccache_project_cap_gb = v; });
                                                            }
                                                        },
                                                        for gb in [2u32, 4, 8, 16] {
                                                            option { value: "{gb}", selected: proj_cap == gb, "{gb} GB" }
                                                        }
                                                    }
                                                }
                                                div { class: "flex flex-wrap items-center justify-between gap-2",
                                                    span { class: "text-fg-dim text-[11.5px]", "Total shared cache limit" }
                                                    select {
                                                        class: "governance-sccache-global-cap h-7 px-2 rounded-md border border-line2 bg-bg text-fg text-[12px]",
                                                        onchange: move |e| {
                                                            if let Ok(v) = e.value().parse::<u32>() {
                                                                change(prefs, on_intent, move |s| { s.governance.sccache_global_cap_gb = v; });
                                                            }
                                                        },
                                                        for gb in [8u32, 16, 32] {
                                                            option { value: "{gb}", selected: glob_cap == gb, "{gb} GB" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "pt-2 border-t border-raised flex justify-end",
                            button {
                                class: "governance-reset h-7 px-2.5 rounded-[6px] border border-line2 bg-card text-fg-dim text-[11.5px] cursor-pointer hover:text-fg hover:border-blue",
                                onclick: move |_| {
                                    change(prefs, on_intent, move |s| {
                                        s.governance.ram_hard_pct = None;
                                        s.governance.swap_gb = None;
                                        s.governance.build_slots = None;
                                        s.governance.jobs_per_build = None;
                                        s.governance.rust_debug = "lean".to_owned();
                                        s.governance.use_mold = true;
                                        s.governance.rust_project_sccache_enabled = true;
                                        s.governance.sccache_project_cap_gb = 4;
                                        s.governance.sccache_global_cap_gb = 16;
                                    });
                                },
                                "Reset to preset"
                            }
                        }
                    }
                }
            }
        }
    }
}

// ---- Agents (Registered Agents & Roll preferences, gated on `roll-agent-preview`) ----

#[component]
fn RosterAgentsSection() -> Element {
    let on_intent = use_context::<PaneCtx>().on_intent;
    let privacy = crate::features::privacy_hooks();
    let privacy_on = crate::safeshare::on();
    let helper_note = privacy.text("Registered Agents keep a durable role, mission, standing rules, and mailbox across fresh Roll sessions. Open the Agent Roster pane beside any chat to manage your directory.");
    rsx! {
        div { class: "settings-roster-agents min-w-0",
            div { class: "flex flex-wrap items-center gap-2 mb-2 min-w-0",
                h2 { class: "text-fg-strong font-semibold text-[16px]", "Agents" }
                button {
                    r#type: "button",
                    class: "open-agent-roster-btn ml-auto shrink-0 h-7 px-3 inline-flex items-center gap-1.5 rounded-[7px] bg-blue text-accent-ink font-semibold text-[12px] cursor-pointer hover:brightness-110",
                    onclick: move |_| on_intent.call(ChatIntent::Act(crate::model::PageAction::OpenAgentRoster)),
                    span { class: "flex", Glyph { name: "users" } }
                    "Open Agent Roster pane"
                }
            }
            div { class: "text-faint text-[12px] mb-4 max-w-[680px] min-w-0 break-words leading-relaxed",
                "{helper_note}"
            }
            if privacy_on {
                div { class: "mb-4 px-3 py-2 rounded-[8px] border border-line2 bg-bg/60 text-muted text-[12px] min-w-0 break-words",
                    "Privacy Mode is active: private-project agents are hidden and free-text details are masked in the Agent Roster pane."
                }
            }
            SectionHead { title: "ROLL & ROSTER DEFAULTS".to_owned(), note: String::new() }
            div { class: "rounded-xl border border-line2 bg-card p-3.5 min-w-0",
                div { class: "text-[12.5px] font-medium text-fg-strong", "Agent Roster & Roll" }
                div { class: "text-[12px] text-muted mt-0.5 min-w-0 break-words",
                    "Configure default Memory briefing depth, Token Max ceiling, and archive behavior on Roll."
                }
                crate::features::roll::PrototypeInlineSettings { flag: wire::devflags::ROLL_AGENT_PREVIEW.to_owned() }
            }
        }
    }
}

/// Which folder an agent keeps its settings, chats and sign-in in: system default or Pioneer's isolated folder.
#[component]
fn AgentFolderRow(agent: String, name: String, folder: wire::AgentFolder) -> Element {
    let prefs = use_context::<PrefsCtx>();
    let on_intent = use_context::<PaneCtx>().on_intent;
    let id = agent.clone();
    let dir = folder.dir.clone();
    rsx! {
        div { class: "agent-folder grid grid-cols-1 @[420px]:grid-cols-[96px_minmax(0,1fr)] gap-x-3 gap-y-1 pt-2 border-t border-raised text-[12px] min-w-0",
            "data-agent": "{agent}", "data-folder": if folder.pioneer { "pioneer" } else { "own" }, "data-forced": if folder.forced { "yes" } else { "no" },
            span { class: "text-faint text-[11.5px] pt-1", "Folder" }
            div { class: "flex flex-col gap-1 min-w-0",
                div { class: "flex flex-wrap items-center gap-x-2.5 gap-y-1 min-w-0",
                    if folder.forced {
                        span { class: "agent-folder-forced text-fg font-medium", title: "This instance keeps every agent in Pioneer's isolated folder", "Isolated (Pioneer only) · always on this instance" }
                    } else {
                        select { class: "agent-folder-choice max-w-full w-[210px] h-7 px-2 rounded-md border border-line2 bg-bg text-fg text-[12px]",
                            "data-agent": "{agent}", title: "Where {name} stores its settings and sign-in",
                            onchange: move |e| {
                                let v = Some(e.value()).filter(|v| v == "pioneer");
                                let id = id.clone();
                                change(prefs, on_intent, move |s| { s.agents.entry(id).or_default().folder = v; })
                            },
                            option { value: "own", selected: !folder.pioneer, "System default" }
                            option { value: "pioneer", selected: folder.pioneer, "Isolated (Pioneer only)" }
                        }
                    }
                    span { class: "agent-folder-dir font-mono text-faint text-[11px] truncate min-w-0 max-w-full", title: "{dir}", "{tail_short_path(&dir)}" }
                }
                div { class: "agent-folder-cost text-faint text-[11.5px] leading-snug min-w-0 break-words",
                    "Isolated folders keep sign-in and settings separate from your system install."
                    match folder.acp_lists {
                        Some(true) => rsx! { span { class: "agent-folder-recent", "data-lists": "acp", " Recent lists chats reported over ACP and can continue them." } },
                        Some(false) => rsx! { span { class: "agent-folder-recent", "data-lists": "acp", " Recent lists chats reported over ACP (read-only)." } },
                        None => rsx! {},
                    }
                }
                match folder.signed_in {
                    Some(false) => rsx! {
                        div { class: "agent-folder-login text-yellow text-[11.5px] leading-snug break-words",
                            "Sign in once in a terminal: "
                            code { class: "font-mono text-fg bg-card px-1 rounded select-all break-all", "{folder.login.clone().unwrap_or_default()}" }
                        }
                    },
                    Some(true) => rsx! { div { class: "agent-folder-login text-green text-[11.5px]", "Signed in (Pioneer-only folder)." } },
                    None => rsx! { div { class: "agent-folder-login text-faint text-[11.5px]", "Uses the same sign-in as your system install." } },
                }
            }
        }
    }
}

/// Prominent ACP protocol badge presentation for `Settings › Agents`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProtocolTone {
    LiveV2,
    LiveV1,
    LiveOther,
    Configured,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProtocolBadge {
    pub label: String,
    pub data_protocol: String,
    pub live: bool,
    pub tone: ProtocolTone,
    pub tooltip: String,
}

/// Derive the main-row ACP protocol badge from live `observed_capabilities` (preferred when
/// `protocol_version > 0`) or manifest-configured `declared_protocol` (before first handshake).
pub(crate) fn protocol_badge_info(a: &AgentEntry) -> Option<ProtocolBadge> {
    if let Some(caps) = &a.observed_capabilities {
        if caps.protocol_version > 0 {
            let v = caps.protocol_version;
            let tone = match v {
                2 => ProtocolTone::LiveV2,
                1 => ProtocolTone::LiveV1,
                _ => ProtocolTone::LiveOther,
            };
            let server_name = caps.server_name.trim();
            let server_version = caps.server_version.trim();
            let server_desc = match (server_name.is_empty(), server_version.is_empty()) {
                (true, true) => String::new(),
                (false, true) => server_name.to_owned(),
                (true, false) => server_version.to_owned(),
                (false, false) => format!("{server_name} {server_version}"),
            };
            let tooltip = if server_desc.is_empty() {
                format!("Live negotiated ACP v{v}")
            } else {
                format!("Live negotiated ACP v{v} · {server_desc}")
            };
            return Some(ProtocolBadge {
                label: format!("ACP v{v}"),
                data_protocol: format!("v{v}"),
                live: true,
                tone,
                tooltip,
            });
        }
    }
    let raw = a.declared_protocol.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    let stripped = lower.strip_prefix('v').unwrap_or(&lower);
    let (data_protocol, proto_text) = if !stripped.is_empty() && stripped.chars().all(|c| c.is_ascii_digit()) {
        (format!("v{stripped}"), format!("v{stripped}"))
    } else {
        (lower.clone(), lower)
    };
    Some(ProtocolBadge {
        label: format!("ACP {proto_text} · cfg"),
        data_protocol,
        live: false,
        tone: ProtocolTone::Configured,
        tooltip: format!("Configured ACP {proto_text} (live handshake recorded on first chat)"),
    })
}

fn protocol_badge_style(tone: ProtocolTone, enabled: bool) -> String {
    let base = match tone {
        ProtocolTone::LiveV2 => "font-size: 11px; padding: 3px 8px; color: var(--color-cyan); background: color-mix(in srgb, var(--color-cyan) 12%, transparent); border: 1px solid color-mix(in srgb, var(--color-cyan) 45%, transparent);",
        ProtocolTone::LiveV1 => "font-size: 11px; padding: 3px 8px; color: var(--color-purple); background: color-mix(in srgb, var(--color-purple) 12%, transparent); border: 1px solid color-mix(in srgb, var(--color-purple) 42%, transparent);",
        ProtocolTone::LiveOther => "font-size: 11px; padding: 3px 8px; color: var(--color-fg-dim); background: color-mix(in srgb, var(--color-fg-dim) 12%, transparent); border: 1px solid var(--color-line2);",
        ProtocolTone::Configured => "font-size: 11px; padding: 3px 8px; color: var(--color-fg-dim); background: transparent; border: 1px dashed var(--color-line2);",
    };
    if enabled {
        base.to_owned()
    } else {
        format!("{base} opacity: 0.55;")
    }
}

/// What an agent can do here:
/// renders the live observed ACP capability matrix directly from
/// `<state>/agent-capabilities.json` (`agent.observed_capabilities`).
#[component]
fn AgentCan(agent: AgentEntry) -> Element {
    rsx! {
        div { class: "agent-can grid grid-cols-1 @[420px]:grid-cols-[96px_minmax(0,1fr)] gap-x-3 gap-y-1 pt-2 border-t border-raised min-w-0", "data-agent": "{agent.id.0}", "data-live-caps": "yes",
            span { class: "text-faint text-[11.5px]", "Capabilities" }
            div { class: "flex flex-col gap-1 min-w-0",
                match &agent.observed_capabilities {
                    Some(caps) => rsx! {
                        for (label, offered, detail) in caps.matrix_rows() {
                            div { key: "{label}", class: "can-line flex flex-wrap items-baseline gap-x-2.5 gap-y-0.5 py-0.5 text-[12px] min-w-0",
                                "data-cap": "{label}", "data-offered": if offered { "yes" } else { "no" },
                                span { class: "text-fg-dim shrink-0", "{label}" }
                                span { class: "min-w-0 flex-1 text-fg font-mono text-[11.5px] break-all", "{detail}" }
                                span {
                                    class: if offered { "can-word shrink-0 text-[11.5px] text-green" } else { "can-word shrink-0 text-[11.5px] text-faint" },
                                    if offered { "yes" } else { "no" }
                                }
                            }
                        }
                    },
                    None => rsx! {
                        div { class: "text-[12px] text-faint",
                            "Live ACP capabilities will appear automatically after the first handshake."
                        }
                    },
                }
            }
        }
    }
}

// ---- Folders and projects ----

#[component]
fn FoldersSection(pane: String, folder: String, projects_page: bool, agents: Vec<AgentEntry>, listed: Vec<ListedFolder>) -> Element {
    let ctx = use_context::<PaneCtx>();
    let on_intent = ctx.on_intent;
    let layout_on = folders_layout_flag();

    if !layout_on {
        if projects_page {
            return rsx! { ProjectsPage {} };
        }
        let f = if folder.is_empty() { listed.first().map(|f| f.path.clone()).unwrap_or_default() } else { folder.clone() };
        if f.is_empty() {
            return rsx! { div { class: "text-faint text-[12.5px]", "No folders yet: Add folder in the list adds one." } };
        }
        return rsx! { FolderDetailPage { pane, f, agents, listed, show_legacy_narrow_select: true } };
    }

    let mut folder_filter = use_signal(String::new);
    let ws_snap = ctx.ws.read().clone();
    let sessions_snap = ctx.sessions.read().clone();
    let f = if folder.is_empty() {
        default_folder_for_tab(&ws_snap, &sessions_snap, &listed)
    } else {
        folder.clone()
    };
    let tab_paths = active_tab_folders(&ws_snap, &sessions_snap);
    let projects_count = ws_snap
        .projects
        .iter()
        .filter(|p| !crate::safeshare::project_absent(Some(&p.id)))
        .count();

    let fq = folder_filter().trim().to_lowercase();
    let matches_filter = |x: &ListedFolder| -> bool {
        if fq.is_empty() {
            return true;
        }
        let disp = crate::safeshare::name(&x.path, &x.name, false).to_lowercase();
        let sp = short_path(&x.path).to_lowercase();
        disp.contains(&fq)
            || x.name.to_lowercase().contains(&fq)
            || sp.contains(&fq)
            || x.path.to_lowercase().contains(&fq)
            || x.why.to_lowercase().contains(&fq)
    };
    let mut tab_group: Vec<&ListedFolder> = Vec::new();
    for tp in &tab_paths {
        if let Some(item) = listed.iter().find(|x| x.path == *tp && matches_filter(x)) {
            tab_group.push(item);
        }
    }
    let other_group: Vec<&ListedFolder> = listed
        .iter()
        .filter(|x| !tab_paths.iter().any(|tp| tp == &x.path) && matches_filter(x))
        .collect();

    let go_folder = {
        let pane = pane.clone();
        move |target: String| {
            on_intent.call(ChatIntent::PaneWidget {
                pane: pane.clone(),
                kind: Some(wire::WidgetKind::new("settings")),
                folder: Some(target),
                open: Some(vec![Section::Folders.id().into()]),
            });
        }
    };
    let go_projects = {
        let pane = pane.clone();
        let keep_folder = f.clone();
        move |_| {
            on_intent.call(ChatIntent::PaneWidget {
                pane: pane.clone(),
                kind: Some(wire::WidgetKind::new("settings")),
                folder: Some(keep_folder.clone()),
                open: Some(vec![Section::Folders.id().into(), "projects".into()]),
            });
        }
    };
    let go_folders_tab = {
        let go_folder = go_folder.clone();
        let keep_folder = f.clone();
        move |_| go_folder(keep_folder.clone())
    };
    let go_select = go_folder.clone();
    let go_row = go_folder.clone();

    let seg_btn = |active: bool, extra: &str| {
        if active {
            format!("{extra} flex-1 h-7 px-2 rounded-[6px] bg-raised text-fg-strong font-medium text-[12px] cursor-pointer inline-flex items-center justify-center gap-1.5 whitespace-nowrap")
        } else {
            format!("{extra} flex-1 h-7 px-2 rounded-[6px] text-muted text-[12px] cursor-pointer hover:text-fg inline-flex items-center justify-center gap-1.5 whitespace-nowrap")
        }
    };

    rsx! {
        div { class: "settings-folders-shell flex-1 min-h-0 flex flex-col @[960px]:flex-row",
            // Shared master column: compact top selector below 960px pane width, spacious 248px master list at/above 960px.
            aside { class: "settings-folders-master shrink-0 flex flex-col gap-2.5 pb-3 mb-3 border-b border-line @[960px]:w-[248px] @[960px]:min-h-0 @[960px]:pb-5 @[960px]:mb-0 @[960px]:border-b-0 @[960px]:border-r @[960px]:pr-4 @[960px]:mr-5",
                // Segmented Folders / Projects switch — always visible on BOTH pages in BOTH wide & narrow modes (Lock-In #2).
                div { class: "settings-folders-tabs shrink-0 inline-flex w-full rounded-[8px] border border-line2 bg-bg p-0.5 gap-0.5",
                    button {
                        class: "{seg_btn(!projects_page, \"settings-folders-tab\")}",
                        r#type: "button",
                        "aria-pressed": if !projects_page { "true" } else { "false" },
                        onclick: go_folders_tab,
                        span { "Folders" }
                        span { class: "text-[11px] text-faint", "{listed.len()}" }
                    }
                    button {
                        class: "{seg_btn(projects_page, \"settings-projects\")}",
                        r#type: "button",
                        "aria-pressed": if projects_page { "true" } else { "false" },
                        onclick: go_projects,
                        span { class: "text-faint flex", Glyph { name: "layers" } }
                        span { "Projects" }
                        span { class: "text-[11px] text-faint", "{projects_count}" }
                    }
                }
                // Narrow / mid-width dropdown (< 960px pane width, Lock-In #1 & #3).
                if !projects_page && !listed.is_empty() {
                    select {
                        class: "settings-folder-select @[960px]:hidden w-full h-8 px-2 rounded-md border border-line2 bg-bg text-fg text-[12.5px]",
                        onchange: move |e| go_select(e.value()),
                        for x in listed.iter() {
                            option {
                                key: "{x.path}",
                                value: "{x.path}",
                                selected: x.path == f,
                                "{crate::safeshare::name(&x.path, &x.name, false)} — {short_path(&x.path)}"
                            }
                        }
                    }
                }
                // Wide searchable folder list (>= 960px pane width, Lock-In #1 & #3).
                div { class: "hidden @[960px]:flex flex-1 min-h-0 flex-col gap-2",
                    div { class: "relative shrink-0",
                        span { class: "absolute left-2.5 top-1/2 -translate-y-1/2 text-faint flex", Glyph { name: "search" } }
                        input {
                            class: "settings-folder-filter w-full h-8 pl-8 pr-2 rounded-[8px] border border-line2 bg-bg text-fg text-[12px] outline-none focus:border-blue/70 placeholder:text-faint",
                            placeholder: "Filter folders…",
                            value: "{folder_filter}",
                            oninput: move |e| folder_filter.set(e.value()),
                            onkeydown: move |e: KeyboardEvent| {
                                if e.key() == Key::Escape && !folder_filter.peek().is_empty() {
                                    e.stop_propagation();
                                    folder_filter.set(String::new());
                                }
                            },
                        }
                    }
                    div { class: "settings-folder-list flex-1 min-h-0 overflow-y-auto flex flex-col gap-1 pr-1",
                        if !tab_group.is_empty() {
                            div { class: "settings-folder-group shrink-0 px-2 pt-0.5 pb-1 text-[10px] font-semibold uppercase tracking-[.08em] text-faint", "THIS TAB" }
                            for x in tab_group.iter() {
                                {
                                    let on = !projects_page && x.path == f;
                                    let p = x.path.clone();
                                    let go_r = go_row.clone();
                                    let sp = short_path(&x.path);
                                    let cls = if on {
                                        "settings-folder shrink-0 w-full min-h-[44px] py-1.5 px-2.5 rounded-[7px] bg-raised border border-blue/50 text-left cursor-pointer flex flex-col justify-center gap-0.5"
                                    } else {
                                        "settings-folder shrink-0 w-full min-h-[44px] py-1.5 px-2.5 rounded-[7px] border border-transparent text-left cursor-pointer hover:bg-raised flex flex-col justify-center gap-0.5"
                                    };
                                    rsx! {
                                        button {
                                            key: "tab-{x.path}",
                                            class: "{cls}",
                                            r#type: "button",
                                            "data-folder": "{x.path}",
                                            "data-group": "this-tab",
                                            title: "{sp}",
                                            onclick: move |_| go_r(p.clone()),
                                            span { class: "w-full flex items-center gap-1.5 min-w-0",
                                                span { class: if on { "text-blue shrink-0 flex" } else { "text-faint shrink-0 flex" }, FolderIcon { size: 13 } }
                                                span { class: if on { "text-fg-strong font-semibold text-[12.5px] truncate" } else { "text-fg text-[12.5px] truncate" }, "{crate::safeshare::name(&x.path, &x.name, false)}" }
                                            }
                                            span { class: "w-full font-mono text-[11px] text-faint truncate", "{sp}" }
                                        }
                                    }
                                }
                            }
                        }
                        if !other_group.is_empty() {
                            if !tab_group.is_empty() {
                                div { class: "settings-folder-group shrink-0 px-2 pt-2.5 pb-1 text-[10px] font-semibold uppercase tracking-[.08em] text-faint", "ALL FOLDERS" }
                            }
                            for x in other_group.iter() {
                                {
                                    let on = !projects_page && x.path == f;
                                    let p = x.path.clone();
                                    let go_r = go_row.clone();
                                    let sp = short_path(&x.path);
                                    let cls = if on {
                                        "settings-folder shrink-0 w-full min-h-[44px] py-1.5 px-2.5 rounded-[7px] bg-raised border border-blue/50 text-left cursor-pointer flex flex-col justify-center gap-0.5"
                                    } else {
                                        "settings-folder shrink-0 w-full min-h-[44px] py-1.5 px-2.5 rounded-[7px] border border-transparent text-left cursor-pointer hover:bg-raised flex flex-col justify-center gap-0.5"
                                    };
                                    rsx! {
                                        button {
                                            key: "all-{x.path}",
                                            class: "{cls}",
                                            r#type: "button",
                                            "data-folder": "{x.path}",
                                            "data-group": "all",
                                            title: "{sp}",
                                            onclick: move |_| go_r(p.clone()),
                                            span { class: "w-full flex items-center gap-1.5 min-w-0",
                                                span { class: if on { "text-blue shrink-0 flex" } else { "text-faint shrink-0 flex" }, FolderIcon { size: 13 } }
                                                span { class: if on { "text-fg-strong font-semibold text-[12.5px] truncate" } else { "text-fg text-[12.5px] truncate" }, "{crate::safeshare::name(&x.path, &x.name, false)}" }
                                            }
                                            span { class: "w-full font-mono text-[11px] text-faint truncate", "{sp}" }
                                        }
                                    }
                                }
                            }
                        }
                        if tab_group.is_empty() && other_group.is_empty() {
                            div { class: "settings-folder-empty shrink-0 px-2.5 py-3 text-faint text-[12px]",
                                if listed.is_empty() { "No folders yet" } else { "No matching folders" }
                            }
                        }
                    }
                }
            }
            // Right detail column: independently scrollable, never blanked while filtering (Lock-In #3).
            div { class: "settings-folders-detail flex-1 min-w-0 min-h-0 overflow-y-auto pb-5",
                if projects_page {
                    ProjectsPage {}
                } else if f.is_empty() {
                    div { class: "text-faint text-[12.5px]", "No folders yet: Add folder in the list adds one." }
                } else {
                    FolderDetailPage { pane, f, agents, listed, show_legacy_narrow_select: false }
                }
            }
        }
    }
}

#[component]
fn ProjectsPage() -> Element {
    let ctx = use_context::<PaneCtx>();
    let on_intent = ctx.on_intent;
    let projects: Vec<wire::Project> = ctx
        .ws
        .read()
        .projects
        .iter()
        .filter(|p| !crate::safeshare::project_absent(Some(&p.id)))
        .cloned()
        .collect();
    rsx! {
        div { class: "settings-projects-page",
            h2 { class: "text-fg-strong font-semibold text-[16px] mb-4", "Projects" }
            if projects.is_empty() {
                div { class: "text-faint text-[12.5px]", "No projects yet: + in the tab row makes one." }
            }
            Card {
                for p in projects {
                    {
                        let id = p.id.clone();
                        rsx! {
                            div { key: "{p.id}", class: "project-row flex items-center gap-3 px-4 py-2.5 border-b border-raised last:border-b-0 text-[12.5px]",
                                span { class: "text-muted flex", Glyph { name: "layers" } }
                                span { class: "text-fg-strong font-semibold", "{p.name}" }
                                span { class: "text-faint truncate", "{p.folders.iter().map(|f| folder_name(f)).collect::<Vec<_>>().join(\", \")}" }
                                button { class: "ml-auto h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                                    onclick: move |_| on_intent.call(ChatIntent::EditProject(id.clone())),
                                    "Edit project…"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// True if `folder` equals, sits inside, or contains (is a parent directory of) any folder
/// belonging to a `private: true` project.
fn folder_is_private_in_ws(folder: &str, projects: &[wire::Project]) -> bool {
    fn norm(p: &str) -> &str {
        let t = p.trim();
        if t == "/" {
            "/"
        } else {
            t.trim_end_matches('/')
        }
    }
    let f = norm(folder);
    if f.is_empty() {
        return false;
    }
    let contains = |ancestor: &str, descendant: &str| -> bool {
        if ancestor == descendant {
            return true;
        }
        if ancestor == "/" {
            return descendant.starts_with('/');
        }
        descendant
            .strip_prefix(ancestor)
            .is_some_and(|rest| rest.starts_with('/'))
    };
    for p in projects.iter().filter(|p| p.private) {
        for pf in &p.folders {
            let pfn = norm(pf);
            if !pfn.is_empty() && (contains(pfn, f) || contains(f, pfn)) {
                return true;
            }
        }
    }
    false
}

#[component]
fn FolderDetailPage(
    pane: String,
    f: String,
    agents: Vec<AgentEntry>,
    listed: Vec<ListedFolder>,
    show_legacy_narrow_select: bool,
) -> Element {
    let ctx = use_context::<PaneCtx>();
    let prefs = use_context::<PrefsCtx>();
    let on_intent = ctx.on_intent;
    let all = prefs.folders.read().folders.clone();
    let settings = all.iter().find(|s| s.path == f).cloned().unwrap_or_else(|| FolderSettings { path: f.clone(), display: short_path(&f), ..Default::default() });
    let projects: Vec<wire::Project> = ctx.ws.read().projects.iter().filter(|p| p.folders.contains(&f) && !crate::safeshare::project_absent(Some(&p.id))).cloned().collect();
    let branch = ctx.sessions.read().sessions.iter().find(|e| e.folder.path == f).and_then(|e| e.folder.branch.clone());
    let (f1, f2, f3) = (f.clone(), f.clone(), f.clone());
    let pane2 = pane.clone();
    let amber_set = settings.checkin_amber_min.is_some();
    let app_chat = prefs.state.read().settings.chat.clone();
    let pane3 = pane.clone();
    let perms_ctx = try_consume_context::<crate::perms::PermsCtx>();
    let mut folder_exc_path = use_signal(String::new);
    let mut folder_exc_access = use_signal(|| wire::perms::DiskAccess::READ);
    rsx! {
        div { class: "settings-folder-page", "data-folder": "{f}",
            if show_legacy_narrow_select {
                select { class: "settings-folder-select @[560px]:hidden mb-3 w-full h-8 px-2 rounded-md border border-line2 bg-bg text-fg text-[12.5px]",
                    onchange: move |e| on_intent.call(ChatIntent::PaneWidget { pane: pane3.clone(), kind: Some(wire::WidgetKind::new("settings")), folder: Some(e.value()), open: Some(vec![Section::Folders.id().into()]) }),
                    for x in listed.iter() {
                        option { key: "{x.path}", value: "{x.path}", selected: x.path == f, "{crate::safeshare::name(&x.path, &x.name, false)}" }
                    }
                }
            }
            div { class: "flex items-center gap-2.5 flex-wrap mb-1 min-w-0",
                span { class: "text-blue flex shrink-0", FolderIcon { size: 16 } }
                span { class: "text-fg-strong font-semibold text-[16px] truncate min-w-0", "{folder_name(&f)}" }
                span { class: "font-mono text-faint text-[11.5px] truncate min-w-0 max-w-full", title: "{short_path(&f)}", "{tail_short_path(&f)}" }
                if let Some(b) = branch {
                    span { class: "inline-flex items-center gap-1 text-faint text-[11.5px] shrink-0", BranchIcon { size: 12 } "{b}" }
                }
                span { class: "ml-auto" }
                button { class: "open-git shrink-0 h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                    onclick: move |_| on_intent.call(ChatIntent::OpenBeside { pane: pane2.clone(), kind: wire::WidgetKind::new("git"), folder: f1.clone() }),
                    "Open Git"
                }
                button { class: "new-chat-here shrink-0 h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                    onclick: move |_| on_intent.call(ChatIntent::NewChatIn { folder: f2.clone() }),
                    "New chat here"
                }
            }
            div { class: "text-faint text-[12px] mb-5",
                if projects.is_empty() {
                    "In no project"
                } else {
                    {format!("In {}", projects.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "))}
                }
                " · "
                button { class: "remove-from-list text-blue cursor-pointer hover:underline",
                    title: "Remove this folder from the list (no files or chats are deleted)",
                    onclick: move |_| on_intent.call(ChatIntent::ListFolder { path: f3.clone(), listed: false }),
                    "Remove"
                }
            }
            SectionHead { title: "DEFAULT MODE FOR NEW CHATS".to_owned() }
            Card {
                for a in visible_agents(&agents).iter() {
                    {
                        let set = settings.start_modes.iter().find(|(id, _)| id == &a.id).map(|(_, m)| m.clone());
                        let marked = set.is_some();
                        let app = app_start_mode(a, &prefs.state.read().settings);
                        let app_raw = prefs.state.read().settings.agent(&a.id.0).start_mode.clone().unwrap_or_default();
                        // The nearest folder wins: a folder this one is inside may set it.
                        let outer = wire::nearest_setting(&all, &f, |s| s.start_modes.iter().find(|(id, _)| id == &a.id).map(|(_, m)| m.clone())).filter(|(_, from)| *from != f);
                        let note = match (&set, &outer) {
                            (Some(_), _) => "Custom".to_owned(),
                            (None, Some((m, from))) => format!("From {} ({})", folder_name(from), mode_name(a, m)),
                            (None, None) => String::new(),
                        };
                        let ready = !a.modes.is_empty();
                        let agent = a.id.clone();
                        let path = f.clone();
                        let current = set.clone().unwrap_or_default();
                        let own_id = a.modes.first().map(|m| m.id.as_str()).unwrap_or("");
                        let eff_mode = set
                            .as_deref()
                            .or_else(|| outer.as_ref().map(|(m, _)| m.as_str()))
                            .or(if app_raw.is_empty() { None } else { Some(app_raw.as_str()) })
                            .unwrap_or(own_id);
                        let sb_active = perms_ctx.is_some_and(|c| c.state.read().sandbox_effective_for(&a.id));
                        let overridden = sb_active && wire::perms::is_bypass_mode(eff_mode);
                        rsx! {
                            Line { key: "{a.id.0}", label: a.label.clone(), marked, note, id: format!("start-{}", a.id.0), icon: Some(a.kind),
                                if ready {
                                    div { class: "flex items-center gap-1.5 min-w-0 max-w-full",
                                        select { class: "folder-start-mode w-[200px] max-w-full h-7 px-2 rounded-md border border-line2 bg-bg text-fg text-[12px]",
                                            "data-agent": "{a.id.0}",
                                            onchange: move |e| on_intent.call(ChatIntent::SetStartMode { folder: path.clone(), agent: agent.clone(), mode: e.value() }),
                                            option { value: "", selected: current.is_empty(), "Default ({app})" }
                                            for m in a.modes.iter() {
                                                option { value: "{m.id}", selected: m.id == current, "{m.name}" }
                                            }
                                        }
                                        if overridden {
                                            span {
                                                class: "start-mode-override-hint inline-flex items-center justify-center h-6 w-6 shrink-0 rounded-[6px] border border-yellow/40 bg-yellow/10 text-yellow cursor-help",
                                                "data-override": "yes",
                                                title: "File protection active — new chats ask before sensitive actions.",
                                                "aria-label": "File protection active — new chats ask before sensitive actions.",
                                                OverrideShieldGlyph {}
                                            }
                                        }
                                    }
                                } else {
                                    span { class: "text-ghost text-[12px]", if a.availability != Availability::Ready { "{a.availability.short()}" } else { "Modes appear after one chat runs here" } }
                                }
                            }
                        }
                    }
                }
            }
            SectionHead { title: "UNCOMMITTED CHANGES".to_owned() }
            Card {
                {
                    // The nearest folder that sets them wins: this one, else the nearest it is inside.
                    let near = wire::nearest_setting(&all, &f, |s| s.checkin_amber_min.map(|a| (a, s.checkin_red_min.unwrap_or(app_chat.checkin_red))));
                    let (amber, red) = near.as_ref().map(|(v, _)| *v).unwrap_or((app_chat.checkin_amber, app_chat.checkin_red));
                    let note = match &near {
                        Some((_, from)) if *from == f => "Custom".to_owned(),
                        Some((_, from)) => format!("from {}", folder_name(from)),
                        None => String::new(),
                    };
                    rsx! {
                        Line { label: "Git tab warning".to_owned(), marked: amber_set, id: "checkin".to_owned(), note,
                            Checkin { key: "{f}-{amber}-{red}-{app_chat.checkin_amber}-{app_chat.checkin_red}", folder: f.clone(), amber, red, set: amber_set, app: (app_chat.checkin_amber, app_chat.checkin_red) }
                        }
                    }
                }
            }
            SectionHead { title: "PERMISSIONS FOR THIS FOLDER".to_owned(), note: "managed centrally in Settings › Permissions".to_owned() }
            if let Some(pctx) = perms_ctx {
                {
                    let ps = pctx.state.read().clone();
                    let psend = pctx.send;
                    let go_pane = pane.clone();
                    let ff = f.clone();
                    let f_for_add = f.clone();
                    let matching_disks: Vec<wire::perms::DiskGrant> = ps
                        .disk_grants
                        .iter()
                        .filter(|g| match &g.scope {
                            wire::perms::GrantScope::Global => true,
                            wire::perms::GrantScope::Project { folder: pf } => pf == &f,
                            wire::perms::GrantScope::Chat { .. } => false,
                        })
                        .cloned()
                        .collect();
                    let matching_apps: Vec<wire::perms::AllowRow> = ps
                        .application_grants()
                        .into_iter()
                        .filter(|r| match &r.grant_scope {
                            None | Some(wire::perms::GrantScope::Global) => true,
                            Some(wire::perms::GrantScope::Project { folder: pf }) => pf == &f,
                            Some(wire::perms::GrantScope::Chat { .. }) => false,
                        })
                        .cloned()
                        .collect();
                    rsx! {
                        Card {
                            div { class: "folder-permissions-clean flex flex-col",
                                div { class: "px-4 py-2 border-b border-raised flex items-center gap-2 text-[12px]",
                                    span { class: "text-fg-strong font-semibold", "Folder exceptions" }
                                    span { class: "text-faint text-[11.5px]", "Extra folders accessible from chats in this project" }
                                    button { class: "manage-permissions-link ml-auto text-blue text-[12px] cursor-pointer hover:underline",
                                        onclick: move |_| on_intent.call(ChatIntent::PaneWidget {
                                            pane: go_pane.clone(),
                                            kind: Some(wire::WidgetKind::new("settings")),
                                            folder: Some(ff.clone()),
                                            open: Some(vec![Section::Permissions.id().into()]),
                                        }),
                                        "Manage permissions →"
                                    }
                                }
                                if matching_disks.is_empty() {
                                    div { class: "px-4 py-2 text-faint text-[12px] border-b border-raised", "No extra folder exceptions apply here beyond this project and its git worktrees." }
                                }
                                for g in matching_disks.iter() {
                                    {
                                        let gid = g.id.clone();
                                        let gid_acc = g.id.clone();
                                        let gid_rm = g.id.clone();
                                        let is_proj = matches!(g.scope, wire::perms::GrantScope::Project { .. });
                                        let scope_lbl = match &g.scope {
                                            wire::perms::GrantScope::Global => "All projects".to_owned(),
                                            wire::perms::GrantScope::Project { folder } => format!("{} only", folder_name(folder)),
                                            wire::perms::GrantScope::Chat { .. } => g.scope.label(),
                                        };
                                        let cur_acc = g.access;
                                        let is_missing = g.missing;
                                        rsx! {
                                            div { key: "fp-{g.id}", class: "flex flex-col gap-1.5 px-4 py-2 border-b border-raised text-[12px] min-w-0",
                                                div { class: "flex items-center gap-2 min-w-0",
                                                    code { class: "font-mono text-[11.5px] bg-code-inline px-1.5 py-0.5 rounded text-fg-strong truncate min-w-0 flex-1", title: "{short_path(&g.path)}", "{tail_short_path(&g.path)}" }
                                                    div { class: "shrink-0",
                                                        RwxChecks {
                                                            access: cur_acc,
                                                            on_change: move |next: wire::perms::DiskAccess| {
                                                                psend.call(wire::perms::PermissionsOp::SetDiskGrantAccess { id: gid_acc.clone(), access: next });
                                                            },
                                                        }
                                                    }
                                                    button { class: "shrink-0 h-6 px-2 rounded-md border border-line2 bg-card text-fg text-[11px] cursor-pointer hover:border-red",
                                                        onclick: move |_| psend.call(wire::perms::PermissionsOp::RemoveDiskGrant { id: gid_rm.clone() }),
                                                        "Remove"
                                                    }
                                                }
                                                div { class: "flex flex-wrap items-center gap-1.5 min-w-0",
                                                    span { class: "text-[10.5px] px-1.5 py-px rounded-[4px] border border-line2 bg-bg text-faint", "{scope_lbl}" }
                                                    if is_missing {
                                                        span { class: "perm-disk-missing text-[10.5px] font-semibold px-1.5 py-px rounded-[4px] border border-yellow/70 bg-yellow/15 text-yellow", "Path not found on disk" }
                                                    }
                                                    if is_proj {
                                                        button { class: "h-6 px-2 rounded-md border border-blue/50 bg-card text-blue text-[11px] cursor-pointer hover:border-blue",
                                                            onclick: move |_| psend.call(wire::perms::PermissionsOp::PromoteDiskGrant { id: gid.clone() }),
                                                            "Make global"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                form { class: "flex flex-wrap items-center gap-2 px-4 py-2 border-b border-raised",
                                    onsubmit: move |e| {
                                        e.prevent_default();
                                        let path = folder_exc_path.peek().trim().to_owned();
                                        if !path.is_empty() {
                                            psend.call(wire::perms::PermissionsOp::AddDiskGrant {
                                                path,
                                                access: folder_exc_access(),
                                                scope: wire::perms::GrantScope::Project { folder: f_for_add.clone() },
                                            });
                                            folder_exc_path.set(String::new());
                                        }
                                    },
                                    RwxChecks {
                                        access: folder_exc_access(),
                                        on_change: move |next: wire::perms::DiskAccess| folder_exc_access.set(next),
                                    }
                                    input { class: "folder-exc-input flex-1 min-w-[180px] h-7 px-2 rounded-md border border-line2 bg-bg text-fg font-mono text-[12px] placeholder:text-faint",
                                        placeholder: "Add folder exception for this project only…",
                                        value: "{folder_exc_path}",
                                        oninput: move |e| folder_exc_path.set(e.value()) }
                                    button { class: "h-7 px-2.5 rounded-md border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue", r#type: "submit", "Add for project" }
                                }
                                div { class: "px-4 py-2 text-[12px]",
                                    div { class: "text-fg-strong font-semibold mb-1", "Application grants" }
                                    if matching_apps.is_empty() {
                                        div { class: "text-faint text-[12px]", "No extra MCP or command-class grants saved yet." }
                                    } else {
                                        div { class: "flex flex-wrap gap-1.5",
                                            for r in matching_apps.iter() {
                                                {
                                                    let (kind, name, server) = wire::perms::clean_scope_cells(&r.scope);
                                                    let sc = r.grant_scope.as_ref().map(|g| g.label()).unwrap_or_else(|| "All Projects".into());
                                                    let label = match server {
                                                        Some(sv) => format!("{sv} / {name}"),
                                                        None => name,
                                                    };
                                                    rsx! {
                                                        span { key: "fa-{r.id}", class: "inline-flex items-center gap-1.5 px-2 py-0.5 rounded-md border border-line2 bg-raised text-[11.5px] text-fg",
                                                            code { class: "font-mono text-fg-strong", "{label}" }
                                                            span { class: "text-faint text-[10.5px]", "{kind} · {sc}" }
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
            }
            SectionHead { title: "FOLDING HERE".to_owned(), note: "a fold you make by hand always wins".to_owned() }
            FolderFolding { folder: f.clone() }
            SectionHead { title: "HARDWARE DEVICES HERE".to_owned(), note: "applies to new or restarted chats".to_owned() }
            FolderDevices { folder: f.clone() }
            if crate::agents::on(wire::devflags::SECURITY_POSTURES_PREVIEW) {
                {
                    let ws_snap = ctx.ws.read();
                    let folder_is_priv = folder_is_private_in_ws(&f, &ws_snap.projects);
                    rsx! {
                        SectionHead { title: "SECURITY POSTURE & DEV OPT-INS".to_owned(), note: "exact folder only · never inherited by subfolders or worktrees".to_owned() }
                        FolderPostureAndOptIns { folder: f.clone(), is_private: folder_is_priv }
                    }
                }
            }
            SectionHead { title: "PROJECTS".to_owned() }
            Card {
                if projects.is_empty() {
                    div { class: "px-4 py-2.5 text-faint text-[12.5px]", "Not in any project yet; add it to a project to work in it." }
                }
                for p in projects {
                    {
                        let id = p.id.clone();
                        rsx! {
                            div { key: "{p.id}", class: "flex items-center gap-2.5 px-4 py-2 border-b border-raised last:border-b-0 text-[12.5px]",
                                span { class: "text-muted flex", Glyph { name: "layers" } }
                                span { class: "text-fg", "{p.name}" }
                                button { class: "ml-auto h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                                    onclick: move |_| on_intent.call(ChatIntent::EditProject(id.clone())),
                                    "Edit project…"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// A folder's check-in thresholds: its own, or the app-wide ones.
#[component]
fn Checkin(folder: String, amber: u32, red: u32, set: bool, app: (u32, u32)) -> Element {
    let call = try_use_context::<super::widgets::GitCall>();
    let mut a = use_signal(|| amber.to_string());
    let mut r = use_signal(|| red.to_string());
    let mut saved = use_signal(|| false);
    let send = move |am: u32, rm: u32| {
        let Some(call) = call.clone() else { return };
        let folder = folder.clone();
        spawn(async move {
            let _ = super::widgets::ask::<serde_json::Value>(&call, wire::GitRequest::SetCheckin { folder, amber_min: am, red_min: rm }).await;
            saved.set(true);
        });
    };
    let send2 = send.clone();
    rsx! {
        span { class: "text-faint", "Warn after" }
        input { class: "checkin-amber w-14 h-7 px-2 rounded-[6px] border border-line2 bg-bg text-fg outline-none focus:border-blue", value: "{a}", oninput: move |e| { a.set(e.value()); saved.set(false); } }
        span { class: "text-faint", "min · Alert after" }
        input { class: "checkin-red w-14 h-7 px-2 rounded-[6px] border border-line2 bg-bg text-fg outline-none focus:border-blue", value: "{r}", oninput: move |e| { r.set(e.value()); saved.set(false); } }
        span { class: "text-faint", "min" }
        button { class: "checkin-save h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
            onclick: move |_| {
                if let (Ok(am), Ok(rm)) = (a.peek().trim().parse::<u32>(), r.peek().trim().parse::<u32>()) {
                    send(am.max(1), rm.max(1));
                }
            },
            "Save"
        }
        if set {
            button { class: "checkin-clear h-7 px-2 text-blue text-[12px] cursor-pointer hover:underline",
                title: "Use app default thresholds here",
                onclick: move |_| { a.set(app.0.to_string()); r.set(app.1.to_string()); send2(0, 0) },
                "Reset"
            }
        }
        if saved() { span { class: "text-green text-[12px]", "saved" } }
    }
}

/// A folder's own folding over the app-wide (sub-agents and tool cards).
#[component]
fn FolderFolding(folder: String) -> Element {
    let prefs = use_context::<PrefsCtx>();
    let on_intent = use_context::<PaneCtx>().on_intent;
    let app = prefs.state.read().settings.folding.clone();
    let all = prefs.folders.read().folders.clone();
    let own = all.iter().find(|s| s.path == folder).cloned().unwrap_or_default();
    let outer_sub = wire::nearest_setting(&all, &folder, |s| s.fold_subagents).filter(|(_, from)| *from != folder).map(|(v, from)| (v, folder_name(from)));
    let outer_tools = wire::nearest_setting(&all, &folder, |s| s.fold_tools).filter(|(_, from)| *from != folder).map(|(v, from)| (v, folder_name(from)));
    let words = |w: WhenDone| if w == WhenDone::Fold { "Fold" } else { "Keep open" };
    let rows: Vec<(&str, &str, Option<WhenDone>, WhenDone, Option<(WhenDone, String)>)> = vec![
        ("subagents", "Sub-agents, when they finish", own.fold_subagents, app.subagents, outer_sub),
        ("tools", "Tool cards, when they finish", own.fold_tools, app.tools, outer_tools),
    ];
    rsx! {
        Card {
            for (key, label, mine, app_v, outer) in rows {
                {
                    let value = mine.or(outer.as_ref().map(|o| o.0)).unwrap_or(app_v);
                    let note = match (mine, &outer) {
                        (Some(_), _) => format!("set here · app-wide is {}", words(app_v)),
                        (None, Some((_, from))) => format!("from {from} · app-wide is {}", words(app_v)),
                        (None, None) => "from app-wide".into(),
                    };
                    let (fa, fb) = (folder.clone(), folder.clone());
                    let (s0, t0) = (own.fold_subagents, own.fold_tools);
                    let set = move |f: String, v: Option<WhenDone>| {
                        let (s, t) = if key == "subagents" { (v, t0) } else { (s0, v) };
                        on_intent.call(ChatIntent::SetFolderPrefs { folder: f, subagents: s, tools: t });
                    };
                    let set2 = set.clone();
                    rsx! {
                        Line { key: "{key}", label: label.to_owned(), marked: mine.is_some(), note, id: format!("folder-fold-{key}"),
                            Segmented { name: format!("folder-{key}"), value: if value == WhenDone::Fold { "fold".to_owned() } else { "keep_open".to_owned() },
                                choices: vec![("fold".into(), "Fold".into()), ("keep_open".into(), "Keep open".into())],
                                on_pick: move |v: String| set(fa.clone(), Some(if v == "fold" { WhenDone::Fold } else { WhenDone::KeepOpen })),
                            }
                            if mine.is_some() {
                                button { class: "use-app-wide h-7 px-2 text-blue text-[12px] cursor-pointer hover:underline",
                                    onclick: move |_| set2(fb.clone(), None),
                                    "Use app-wide"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Per-folder hardware device overrides (`hardware-device-permissions`).
#[component]
fn FolderDevices(folder: String) -> Element {
    let Some(ctx) = try_use_context::<crate::perms::PermsCtx>() else { return rsx! {} };
    let p = ctx.state.read().clone();
    let send = ctx.send;
    let ov = p.folder_devices.get(&folder).copied().unwrap_or_default();
    let rows: &[(wire::perms::DeviceCategory, &str)] = &[
        (wire::perms::DeviceCategory::Gpu, "CUDA, Vulkan, ROCm, and hardware video encoding"),
        (wire::perms::DeviceCategory::Audio, "Speakers and microphones (PipeWire, PulseAudio, ALSA)"),
        (wire::perms::DeviceCategory::Camera, "Webcams and video capture devices"),
    ];
    rsx! {
        Card {
            for (cat, desc) in rows.iter().copied() {
                {
                    let app_on = p.devices.get(cat);
                    let mine = ov.get(cat);
                    let cur_val = match mine {
                        None => "",
                        Some(true) => "on",
                        Some(false) => "off",
                    };
                    let inherit_label = format!("from app-wide ({})", if app_on { "On" } else { "Off" });
                    let f_set = folder.clone();
                    rsx! {
                        div { key: "fd-{cat.id()}", class: "folder-device-row flex items-center gap-3 px-4 py-2.5 border-b border-raised last:border-b-0 text-[12.5px]",
                            "data-device": "{cat.id()}",
                            div { class: "flex flex-col min-w-0 flex-1",
                                span { class: "text-fg-strong font-medium", "{cat.label()}" }
                                span { class: "text-faint text-[11.5px]", "{desc}" }
                            }
                            select {
                                class: "folder-device-select h-7 px-2 rounded-md border border-line2 bg-card text-fg text-[12px] cursor-pointer",
                                "data-device": "{cat.id()}",
                                value: "{cur_val}",
                                onchange: move |e| {
                                    let next = match e.value().as_str() {
                                        "on" => Some(true),
                                        "off" => Some(false),
                                        _ => None,
                                    };
                                    send.call(wire::perms::PermissionsOp::SetFolderDevice {
                                        folder: f_set.clone(),
                                        category: cat,
                                        value: next,
                                    });
                                },
                                option { value: "", selected: mine.is_none(), "{inherit_label}" }
                                option { value: "on", selected: mine == Some(true), "On" }
                                option { value: "off", selected: mine == Some(false), "Off" }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Exact-folder execution posture selector, 1-click idle session refresh, and practical dev
/// opt-ins (`.env*`/`.envrc` + per-chat `.agents` / `.cargo/config.toml`) under
/// `security-postures-preview`.
#[component]
fn FolderPostureAndOptIns(folder: String, is_private: bool) -> Element {
    let pane_ctx = use_context::<PaneCtx>();
    let Some(ctx) = try_use_context::<crate::perms::PermsCtx>() else { return rsx! {} };
    let mut confirm_no_prompts = use_signal(|| false);
    let p = ctx.state.read().clone();
    let send = ctx.send;
    let current_posture = if is_private {
        wire::perms::SandboxPosture::OsSandboxed
    } else {
        p.folder_postures
            .get(&folder)
            .copied()
            .unwrap_or(wire::perms::SandboxPosture::OsSandboxed)
    };
    let env_opt_in = p.project_env_opt_ins.get(&folder).copied().unwrap_or(false);
    let sessions_here: Vec<wire::SessionEntry> = pane_ctx
        .sessions
        .read()
        .sessions
        .iter()
        .filter(|s| s.folder.path == folder && s.archived_at.is_none() && !crate::safeshare::absent_entry(s))
        .cloned()
        .collect();
    let idle_restart_count = sessions_here
        .iter()
        .filter(|s| {
            s.state == wire::SessionState::Idle
                && s.runtime_posture
                    .as_ref()
                    .is_some_and(|rp| rp.effective != rp.configured)
        })
        .count();
    let folder_for_sel = folder.clone();
    let folder_for_confirm = folder.clone();
    let folder_for_idle = folder.clone();
    let folder_for_env = folder.clone();
    rsx! {
        Card {
            div { class: "folder-posture-section flex flex-col text-[12.5px]",
                div { class: "px-4 py-2.5 border-b border-raised flex flex-col gap-2",
                    div { class: "flex flex-wrap items-center gap-2",
                        div { class: "flex flex-col min-w-0 flex-1",
                            span { class: "text-fg-strong font-medium", "Execution posture" }
                            span { class: "text-faint text-[11.5px]",
                                if is_private {
                                    "Private projects always stay OS Sandboxed."
                                } else {
                                    "Applies only to this exact folder (never inherited by subfolders, worktrees, or forks)."
                                }
                            }
                        }
                        select {
                            class: "folder-posture-select h-7 px-2 rounded-md border border-line2 bg-card text-fg text-[12px] cursor-pointer disabled:opacity-60",
                            disabled: is_private,
                            value: match current_posture {
                                wire::perms::SandboxPosture::OsSandboxed => "os_sandboxed",
                                wire::perms::SandboxPosture::HarnessNative => "harness_native",
                                wire::perms::SandboxPosture::HarnessNativeNoPrompts => "harness_native_no_prompts",
                            },
                            onchange: move |e| {
                                match e.value().as_str() {
                                    "os_sandboxed" => {
                                        confirm_no_prompts.set(false);
                                        send.call(wire::perms::PermissionsOp::SetFolderPosture {
                                            folder: folder_for_sel.clone(),
                                            posture: wire::perms::SandboxPosture::OsSandboxed,
                                        });
                                    }
                                    "harness_native" => {
                                        confirm_no_prompts.set(false);
                                        send.call(wire::perms::PermissionsOp::SetFolderPosture {
                                            folder: folder_for_sel.clone(),
                                            posture: wire::perms::SandboxPosture::HarnessNative,
                                        });
                                    }
                                    "harness_native_no_prompts" => {
                                        confirm_no_prompts.set(true);
                                    }
                                    _ => {}
                                }
                            },
                            option { value: "os_sandboxed", selected: current_posture == wire::perms::SandboxPosture::OsSandboxed, "OS Sandboxed" }
                            option { value: "harness_native", selected: current_posture == wire::perms::SandboxPosture::HarnessNative, "Harness Native · Agent asks first" }
                            option { value: "harness_native_no_prompts", selected: current_posture == wire::perms::SandboxPosture::HarnessNativeNoPrompts, "No sandbox · No prompts" }
                        }
                    }
                    if confirm_no_prompts() && !is_private {
                        div { class: "folder-posture-confirm p-2.5 rounded-md border border-yellow/60 bg-yellow/10 flex flex-col gap-2 text-[12px]",
                            span { class: "text-fg-strong font-medium",
                                "Confirm No sandbox · No prompts for this exact folder?"
                            }
                            span { class: "text-fg-dim text-[11.5px]",
                                "Chats in this folder will run without OS file protection and without routine approval prompts. Gateway secret env scrub and protected local service guards remain active."
                            }
                            div { class: "flex items-center gap-2",
                                button {
                                    r#type: "button",
                                    class: "confirm-no-prompts-btn h-7 px-2.5 rounded-md border border-yellow/70 bg-yellow/20 text-fg-strong text-[11.5px] font-semibold cursor-pointer hover:bg-yellow/30",
                                    onclick: move |_| {
                                        confirm_no_prompts.set(false);
                                        send.call(wire::perms::PermissionsOp::SetFolderPosture {
                                            folder: folder_for_confirm.clone(),
                                            posture: wire::perms::SandboxPosture::HarnessNativeNoPrompts,
                                        });
                                    },
                                    "Enable No sandbox · No prompts"
                                }
                                button {
                                    r#type: "button",
                                    class: "h-7 px-2.5 rounded-md border border-line2 bg-card text-fg text-[11.5px] cursor-pointer hover:border-blue",
                                    onclick: move |_| confirm_no_prompts.set(false),
                                    "Cancel"
                                }
                            }
                        }
                    }
                    if idle_restart_count > 0 {
                        div { class: "posture-idle-refresh flex flex-wrap items-center gap-2 pt-1 text-[11.5px]",
                            span { class: "text-faint", "Shut-down chats apply automatically on next start." }
                            button {
                                r#type: "button",
                                class: "restart-idle-posture-btn ml-auto h-7 px-2.5 rounded-md border border-blue/60 bg-blue/10 text-blue text-[11.5px] font-medium cursor-pointer hover:bg-blue/20",
                                onclick: move |_| {
                                    send.call(wire::perms::PermissionsOp::ApplyPostureToIdle {
                                        folder: Some(folder_for_idle.clone()),
                                    });
                                },
                                if idle_restart_count == 1 {
                                    "Restart 1 idle session now"
                                } else {
                                    "Restart {idle_restart_count} idle sessions now"
                                }
                            }
                        }
                    }
                }
                div { class: "px-4 py-2.5 border-b border-raised flex items-center gap-3",
                    div { class: "flex flex-col min-w-0 flex-1",
                        span { class: "text-fg-strong font-medium", "Allow in-project .env* and .envrc access" }
                        span { class: "text-faint text-[11.5px]", "Folder-scoped opt-in; takes effect and withdraws immediately. Keep secrets out of shared repos." }
                    }
                    PermBox {
                        on: env_opt_in,
                        name: format!("project-env-opt-in:{folder}"),
                        on_change: move |on: bool| {
                            send.call(wire::perms::PermissionsOp::SetProjectEnvOptIn {
                                folder: folder_for_env.clone(),
                                on,
                            });
                        },
                    }
                }
                if !sessions_here.is_empty() {
                    div { class: "px-4 py-2.5 flex flex-col gap-1.5",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-fg-strong font-medium", "Per-chat config opt-ins" }
                            span { class: "text-faint text-[11px]", ".mcp.json and .git/hooks stay locked · never copied on fork" }
                        }
                        for sess in sessions_here.iter().take(6) {
                            {
                                let sid = sess.session_id.0.to_string();
                                let label = sess.shown_name();
                                let opts = p.chat_config_opt_ins.get(&sid);
                                let agents_on = opts.is_some_and(|v| v.iter().any(|t| t == ".agents"));
                                let cargo_on = opts.is_some_and(|v| v.iter().any(|t| t == ".cargo/config.toml"));
                                let sid_a = sid.clone();
                                let sid_c = sid.clone();
                                rsx! {
                                    div { key: "cfg-opt-{sid}", class: "flex flex-wrap items-center gap-3 py-1 border-b border-raised last:border-b-0 text-[12px]",
                                        span { class: "text-fg truncate min-w-0 flex-1", "{label}" }
                                        label { class: "inline-flex items-center gap-1.5 cursor-pointer text-fg-dim",
                                            PermBox {
                                                on: agents_on,
                                                name: format!("chat-opt:{sid}:.agents"),
                                                on_change: move |on: bool| {
                                                    send.call(wire::perms::PermissionsOp::SetChatConfigOptIn {
                                                        session_id: sid_a.clone(),
                                                        target: ".agents".into(),
                                                        on,
                                                    });
                                                },
                                            }
                                            code { class: "font-mono text-[11px]", ".agents" }
                                        }
                                        label { class: "inline-flex items-center gap-1.5 cursor-pointer text-fg-dim",
                                            PermBox {
                                                on: cargo_on,
                                                name: format!("chat-opt:{sid}:.cargo/config.toml"),
                                                on_change: move |on: bool| {
                                                    send.call(wire::perms::PermissionsOp::SetChatConfigOptIn {
                                                        session_id: sid_c.clone(),
                                                        target: ".cargo/config.toml".into(),
                                                        on,
                                                    });
                                                },
                                            }
                                            code { class: "font-mono text-[11px]", ".cargo/config.toml" }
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

// ---- Permissions ----

/// Explicit `R` / `W` / `X` permission toggles for Folder Exceptions.
/// Prevents disabling all three bits simultaneously so every Folder Exception remains valid.
#[component]
fn RwxChecks(access: wire::perms::DiskAccess, on_change: EventHandler<wire::perms::DiskAccess>) -> Element {
    rsx! {
        div { class: "perm-rwx inline-flex items-center gap-1 shrink-0",
            button {
                r#type: "button",
                "data-perm": "r",
                "aria-pressed": "{access.read}",
                title: "Read files and list folders",
                class: if access.read { "h-6 px-1.5 rounded-[4px] border border-blue bg-blue/15 text-blue font-mono text-[11px] font-semibold cursor-pointer" } else { "h-6 px-1.5 rounded-[4px] border border-line2 bg-bg text-faint font-mono text-[11px] cursor-pointer hover:text-fg" },
                onclick: move |_| {
                    if !access.read || access.write || access.exec {
                        on_change.call(wire::perms::DiskAccess { read: !access.read, ..access });
                    }
                },
                "R"
            }
            button {
                r#type: "button",
                "data-perm": "w",
                "aria-pressed": "{access.write}",
                title: "Create, modify, and delete files",
                class: if access.write { "h-6 px-1.5 rounded-[4px] border border-blue bg-blue/15 text-blue font-mono text-[11px] font-semibold cursor-pointer" } else { "h-6 px-1.5 rounded-[4px] border border-line2 bg-bg text-faint font-mono text-[11px] cursor-pointer hover:text-fg" },
                onclick: move |_| {
                    if !access.write || access.read || access.exec {
                        on_change.call(wire::perms::DiskAccess { write: !access.write, ..access });
                    }
                },
                "W"
            }
            button {
                r#type: "button",
                "data-perm": "x",
                "aria-pressed": "{access.exec}",
                title: "Execute programs or scripts inside this folder",
                class: if access.exec { "h-6 px-1.5 rounded-[4px] border border-yellow bg-yellow/15 text-yellow font-mono text-[11px] font-semibold cursor-pointer" } else { "h-6 px-1.5 rounded-[4px] border border-line2 bg-bg text-faint font-mono text-[11px] cursor-pointer hover:text-fg" },
                onclick: move |_| {
                    if !access.exec || access.read || access.write {
                        on_change.call(wire::perms::DiskAccess { exec: !access.exec, ..access });
                    }
                },
                "X"
            }
        }
    }
}

/// Settings › Permissions: unified Two-Wall Permissions screen (OS file protection, Hardware Device Access,
/// Smooth Project Default + Folder Exceptions with Folder Picker, Cross-Harness Application Grants,
/// Protected Local Services, and Owner Break-Glass Ceiling).
#[component]
fn PermissionsSection(agents: Vec<AgentEntry>, #[props(default)] folder: String, #[props(default)] listed: Vec<ListedFolder>) -> Element {
    let pane_ctx = use_context::<PaneCtx>();
    let mut disk_path = use_signal(String::new);
    let mut disk_access = use_signal(|| wire::perms::DiskAccess::READ);
    // Selected scope value for new Folder Exceptions: "" = Global ("All projects"), otherwise a project folder path.
    let mut disk_scope_folder = use_signal({
        let f = folder.clone();
        move || f
    });
    let mut port_input = use_signal(String::new);
    let Some(ctx) = try_consume_context::<crate::perms::PermsCtx>() else { return rsx! {} };
    let on_intent = pane_ctx.on_intent;
    let p = ctx.state.read().clone();
    let send = ctx.send;
    // Exclude internal dev test stubs (builder/agent1) from Permissions toggles & columns.
    let perm_agents = {
        let ext = crate::agents::external_agents(&agents);
        if ext.is_empty() { agents.clone() } else { ext }
    };
    // Build the list of selectable project folders for Project-scoped Folder Exceptions.
    let mut scope_folders: Vec<(String, String)> = listed
        .iter()
        .map(|lf| (lf.path.clone(), lf.name.clone()))
        .collect();
    if !folder.is_empty() && !scope_folders.iter().any(|(fp, _)| fp == &folder) {
        scope_folders.insert(0, (folder.clone(), folder_name(&folder)));
    }
    let cols = format!("grid-template-columns: minmax(0,1fr) repeat({}, var(--box)) max(var(--box),44px) max-content", perm_agents.len());
    let head = "perm-row grid items-center min-h-[38px] px-3 border-b border-raised text-[12.5px]";
    let colhead = "perm-col flex flex-col items-center justify-end gap-0.5 min-w-0 text-[11px] leading-tight text-center";
    let safe_reads = p.safe_reads_on();
    let active_scope = move || {
        let chosen = disk_scope_folder();
        if chosen.is_empty() {
            wire::perms::GrantScope::Global
        } else {
            wire::perms::GrantScope::Project { folder: chosen }
        }
    };
    let app_grants: Vec<wire::perms::AllowRow> = p.application_grants().into_iter().cloned().collect();
    let legacy_count = p.legacy_row_count();
    rsx! {
        div { class: "settings-permissions",
            h2 { class: "text-fg-strong font-semibold text-[16px] mb-2", "Permissions" }
            div { class: "v010-security-disclosure mb-3 px-3 py-2 rounded-[8px] border border-line2 bg-panel/70 text-fg-dim text-[12px] leading-relaxed", role: "note",
                "Pioneer has no login (share only over a private network you trust, like Tailscale); OS file protection guards against stray file writes outside your project, not hostile local processes."
            }
            if let Some(t) = p.trouble.clone() {
                div { class: "perm-trouble mb-3 px-3 py-2 rounded-[8px] border border-red/50 bg-red/10 text-fg text-[12.5px]", role: "alert", "{t}" }
            }
            // OS file protection card: Master toggle + backend availability + Per-Agent toggles when ON.
            {
                let sb = p.sandbox.clone();
                let sb_on = p.sandbox_enabled;
                let unavailable = sb.as_ref().is_some_and(|s| s.kind == wire::perms::SandboxKind::None);
                let backend_label = sb.as_ref().map(|s| s.kind.label()).unwrap_or("OS sandbox");
                let card_cls = if sb_on && unavailable {
                    "perm-sandbox-warning settings-card mb-3 rounded-[10px] border border-red/70 bg-red/10 overflow-hidden text-[12.5px]"
                } else {
                    "perm-sandbox-status settings-card mb-3 rounded-[10px] border border-line bg-panel overflow-hidden text-[12.5px]"
                };
                rsx! {
                    div { class: "{card_cls}", "data-sandbox": "{backend_label}", "data-sandbox-enabled": if sb_on { "on" } else { "off" },
                        div { class: "px-3 py-2.5 flex items-start gap-3",
                            div { class: "flex flex-col gap-1 min-w-0 flex-1",
                                div { class: "flex flex-wrap items-center gap-2",
                                    span { class: "text-fg-strong font-semibold",
                                        if sb_on && !unavailable {
                                            "OS file protection active · {backend_label}"
                                        } else {
                                            "OS file protection"
                                        }
                                    }
                                    if sb_on && unavailable {
                                        span { class: "text-[10.5px] font-semibold px-1.5 py-px rounded-[4px] border border-red/70 text-red", "Unavailable" }
                                    } else if sb_on {
                                        span { class: "text-[10.5px] font-semibold px-1.5 py-px rounded-[4px] border border-green/70 text-green", "On" }
                                    } else if !unavailable {
                                        span { class: "text-[10.5px] font-semibold px-1.5 py-px rounded-[4px] border border-line2 text-faint", "Off · {backend_label} available" }
                                    } else {
                                        span { class: "text-[10.5px] font-semibold px-1.5 py-px rounded-[4px] border border-line2 text-faint", "Off" }
                                    }
                                }
                                span { class: "text-faint text-[11.5px]",
                                    if sb_on && unavailable {
                                        "{sb.as_ref().and_then(|s| s.warning.as_deref()).unwrap_or(\"OS file protection is unavailable on this system.\")}"
                                    } else {
                                        "Agents can only read and write inside the active project and your approved folders, enforced by your operating system. Applies to new or restarted chats."
                                    }
                                }
                            }
                            PermBox { on: sb_on, name: "sandbox-enabled".to_owned(),
                                on_change: move |v: bool| send.call(wire::perms::PermissionsOp::SetSandboxEnabled { on: v }) }
                        }
                        if !unavailable {
                            if let Some(note) = sb.as_ref().and_then(|s| s.dbus_filter_note.as_deref()) {
                                div {
                                    class: "perm-sandbox-note px-3 py-2 border-t border-raised text-faint text-[11.5px] leading-relaxed min-w-0 break-words",
                                    "data-sandbox-note": "dbus-filter",
                                    "{note}"
                                }
                            }
                            if let Some(note) = sb.as_ref().and_then(|s| s.unix_socket_note.as_deref()) {
                                div {
                                    class: "perm-sandbox-note px-3 py-2 border-t border-raised text-faint text-[11.5px] leading-relaxed min-w-0 break-words",
                                    "data-sandbox-note": "unix-socket",
                                    "{note}"
                                }
                            }
                        }
                        if sb_on && !perm_agents.is_empty() {
                            div { class: "px-3 py-2 border-t border-raised flex flex-wrap items-center gap-x-4 gap-y-2 text-[12px]",
                                span { class: "text-faint text-[11px] font-semibold tracking-wide uppercase", "Per agent" }
                                for a in perm_agents.iter() {
                                    {
                                        let enabled = p.sandbox_effective_for(&a.id);
                                        let aid = a.id.clone();
                                        rsx! {
                                            label { key: "sb-{a.id.0}", class: "perm-sandbox-agent inline-flex items-center gap-1.5 text-fg cursor-pointer", "data-agent": "{a.id.0}",
                                                PermBox { on: enabled, name: format!("sandbox-agent:{}", a.id.0),
                                                    on_change: move |v: bool| send.call(wire::perms::PermissionsOp::SetAgentSandbox { agent: aid.clone(), enabled: v }) }
                                                AgentIcon { kind: a.kind, size: 13 }
                                                span { "{a.label}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if crate::agents::on(wire::devflags::SECURITY_POSTURES_PREVIEW) {
                {
                    let idle_all = pane_ctx
                        .sessions
                        .read()
                        .sessions
                        .iter()
                        .filter(|s| {
                            s.state == wire::SessionState::Idle
                                && s.archived_at.is_none()
                                && s.runtime_posture
                                    .as_ref()
                                    .is_some_and(|rp| rp.effective != rp.configured)
                        })
                        .count();
                    let active_folder = folder.clone();
                    let folder_is_priv = {
                        let ws_snap = pane_ctx.ws.read();
                        !active_folder.is_empty()
                            && folder_is_private_in_ws(&active_folder, &ws_snap.projects)
                    };
                    rsx! {
                        if idle_all > 0 {
                            div { class: "perm-posture-refresh-banner settings-card mb-3 px-3 py-2 rounded-[10px] border border-blue/50 bg-blue/10 flex flex-wrap items-center gap-2 text-[12px]",
                                span { class: "text-fg-strong",
                                    if idle_all == 1 {
                                        "1 idle session is waiting to apply updated security posture."
                                    } else {
                                        "{idle_all} idle sessions are waiting to apply updated security posture."
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "restart-idle-posture-btn ml-auto h-7 px-2.5 rounded-md border border-blue/60 bg-card text-blue text-[11.5px] font-semibold cursor-pointer hover:bg-blue/15",
                                    onclick: move |_| send.call(wire::perms::PermissionsOp::ApplyPostureToIdle { folder: None }),
                                    if idle_all == 1 { "Restart 1 idle session now" } else { "Restart {idle_all} idle sessions now" }
                                }
                            }
                        }
                        if !active_folder.is_empty() {
                            div { class: "mb-3",
                                FolderPostureAndOptIns { folder: active_folder, is_private: folder_is_priv }
                            }
                        }
                    }
                }
            }
            // Hardware device access card.
            div { class: "perm-hardware-devices settings-card rounded-[10px] border border-line bg-panel overflow-hidden mb-3 text-[12.5px]",
                div { class: "px-3 h-7 flex items-center justify-between text-faint text-[10.5px] font-semibold tracking-[.12em] border-b border-raised",
                    span { "HARDWARE DEVICE ACCESS" }
                    span { class: "font-normal tracking-normal normal-case text-[11px]", "Applies to new or restarted chats." }
                }
                for (cat, desc) in [
                    (wire::perms::DeviceCategory::Gpu, "CUDA, Vulkan, ROCm, and hardware video encoding (NVIDIA, DRI, KFD)."),
                    (wire::perms::DeviceCategory::Audio, "Speakers and microphones via PipeWire, PulseAudio, and ALSA. Off by default for privacy."),
                    (wire::perms::DeviceCategory::Camera, "Webcams and video capture devices (/dev/video*). Off by default for privacy."),
                ] {
                    {
                        let on = p.devices.get(cat);
                        rsx! {
                            div { key: "hw-{cat.id()}", class: "perm-hardware-row px-3 py-2 border-b border-raised last:border-b-0 flex items-center gap-3",
                                "data-device": "{cat.id()}",
                                "data-enabled": if on { "on" } else { "off" },
                                div { class: "flex flex-col min-w-0 flex-1",
                                    span { class: "text-fg-strong font-semibold", "{cat.label()}" }
                                    span { class: "text-faint text-[11.5px]", "{desc}" }
                                }
                                PermBox { on, name: format!("device-default-{}", cat.id()),
                                    on_change: move |v: bool| send.call(wire::perms::PermissionsOp::SetDeviceDefault { category: cat, on: v }) }
                            }
                        }
                    }
                }
            }
            // Plain 3-tier approval rules summary.
            div { class: "perm-rules-summary settings-card rounded-[10px] border border-line bg-panel overflow-hidden mb-3",
                div { class: "px-3 h-7 flex items-center text-faint text-[10.5px] font-semibold tracking-[.12em] border-b border-raised truncate", "HOW APPROVALS WORK" }
                div { class: "px-3 py-2 flex flex-col gap-1.5 text-[12px] leading-snug",
                    div {
                        span { class: "font-semibold text-green", "Automatic in project: " }
                        span { class: "text-fg-dim",
                            if p.sandbox_enabled {
                                "Reading, editing, builds, tests, and local checks inside the active project run without prompts while OS file protection is on."
                            } else {
                                "Reading and editing inside the active project run smoothly; shell commands default to your agent's normal approval prompts (or your saved grants / \"Accept all\") while OS file protection is off."
                            }
                        }
                    }
                    div {
                        span { class: "font-semibold text-yellow", "Requires approval: " }
                        span { class: "text-fg-dim", "Accessing unapproved folders, changing git history, or running unfamiliar commands asks you once (with an option to remember)." }
                    }
                    div {
                        span { class: "font-semibold text-red", "Always requires manual approval: " }
                        span { class: "text-fg-dim", "Elevated or admin commands, changes to agent or tool settings, and writes to protected local services always ask you — even when \"Accept all\" is on." }
                    }
                }
            }
            // Safe reads toggle (single trusted click).
            div { class: "perm-safe-reads-card settings-card rounded-[10px] border border-line bg-panel px-3 py-2.5 mb-3 flex items-center gap-3 text-[12.5px]",
                div { class: "flex flex-col min-w-0 flex-1",
                    span { class: "text-fg-strong font-semibold", "Safe reads inside projects" }
                    span { class: "text-faint text-[11.5px]", "Allow non-sensitive file reads across your approved project folders without prompting, even if OS file protection is unavailable." }
                }
                PermBox { on: safe_reads, name: "safe-reads".to_owned(),
                    on_change: move |v: bool| send.call(wire::perms::PermissionsOp::SetSafeReads { on: v }) }
            }
            // Folder exceptions (Global vs Project) with native Folder Picker.
            div { class: "perm-disk-grants settings-card rounded-[10px] border border-line bg-panel overflow-hidden mb-3",
                div { class: "px-3 h-7 flex items-center text-faint text-[10.5px] font-semibold tracking-[.12em] border-b border-raised truncate", "FOLDER EXCEPTIONS" }
                div { class: "px-3 py-1.5 text-faint text-[11.5px] border-b border-raised",
                    "The active project and Pioneer's shared workspace folders are included automatically. Credential and key folders can never be added here. Applies to new or restarted chats."
                }
                if p.disk_grants.is_empty() {
                    div { class: "px-3 py-2.5 text-faint text-[12px] border-b border-raised", "No extra folders approved yet." }
                }
                for g in p.disk_grants.iter() {
                    {
                        let gid = g.id.clone();
                        let gid_promote = g.id.clone();
                        let gid_rm = g.id.clone();
                        let is_project_scoped = matches!(g.scope, wire::perms::GrantScope::Project { .. });
                        let scope_label = match &g.scope {
                            wire::perms::GrantScope::Global => "All projects".to_owned(),
                            wire::perms::GrantScope::Project { folder } => format!("{} only", folder_name(folder)),
                            wire::perms::GrantScope::Chat { .. } => g.scope.label(),
                        };
                        let cur_access = g.access;
                        let is_missing = g.missing;
                        rsx! {
                            div { key: "{g.id}", class: "perm-disk-row flex flex-col gap-1.5 px-3 py-2.5 border-b border-raised text-[12px] min-w-0", "data-disk-grant": "{g.id}",
                                // Line 1: tail-truncated path + R W X + Remove
                                div { class: "flex items-center gap-2 min-w-0",
                                    code { class: "font-mono text-[11.5px] bg-code-inline px-1.5 py-0.5 rounded text-fg-strong truncate min-w-0 flex-1", title: "{short_path(&g.path)}", "{tail_short_path(&g.path)}" }
                                    div { class: "perm-disk-access shrink-0",
                                        RwxChecks {
                                            access: cur_access,
                                            on_change: move |next: wire::perms::DiskAccess| send.call(wire::perms::PermissionsOp::SetDiskGrantAccess { id: gid.clone(), access: next }),
                                        }
                                    }
                                    button { class: "perm-disk-remove shrink-0 h-6 px-2 rounded-md border border-line2 bg-card text-fg text-[11px] cursor-pointer hover:border-red",
                                        onclick: move |_| send.call(wire::perms::PermissionsOp::RemoveDiskGrant { id: gid_rm.clone() }),
                                        "Remove"
                                    }
                                }
                                // Line 2: scope pill + missing path badge + Make global
                                div { class: "flex flex-wrap items-center gap-1.5 min-w-0",
                                    span { class: "perm-disk-scope-badge text-[10.5px] px-1.5 py-px rounded-[4px] border border-line2 bg-bg text-faint", "{scope_label}" }
                                    if is_missing {
                                        span { class: "perm-disk-missing text-[10.5px] font-semibold px-1.5 py-px rounded-[4px] border border-yellow/70 bg-yellow/15 text-yellow", "Path not found on disk" }
                                    }
                                    if is_project_scoped {
                                        button { class: "perm-disk-promote h-6 px-2 rounded-md border border-blue/50 bg-card text-blue text-[11px] cursor-pointer hover:border-blue",
                                            title: "Make this folder exception apply to all projects",
                                            onclick: move |_| send.call(wire::perms::PermissionsOp::PromoteDiskGrant { id: gid_promote.clone() }),
                                            "Make global"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "flex flex-wrap items-center gap-2 px-3 py-2",
                    div { class: "perm-disk-access-toggle",
                        RwxChecks {
                            access: disk_access(),
                            on_change: move |next: wire::perms::DiskAccess| disk_access.set(next),
                        }
                    }
                    select { class: "perm-disk-scope-select h-7 px-2 rounded-md border border-line2 bg-bg text-fg text-[11.5px] max-w-[220px]",
                        title: "Choose whether this folder exception applies to all projects or only one project",
                        onchange: move |e| disk_scope_folder.set(e.value()),
                        option { value: "", selected: disk_scope_folder().is_empty(), "Applies to all projects (Global)" }
                        for (fp, fname) in scope_folders.iter() {
                            option { key: "sc-{fp}", value: "{fp}", selected: disk_scope_folder() == *fp, "Only for {fname}" }
                        }
                    }
                    {
                        let pick_scope = active_scope;
                        rsx! {
                            button { class: "perm-disk-pick h-7 px-2.5 rounded-md border border-blue/60 bg-card text-blue text-[11.5px] font-medium cursor-pointer hover:bg-raised",
                                r#type: "button",
                                onclick: move |_| {
                                    let scope = pick_scope();
                                    on_intent.call(ChatIntent::OpenBox(Some(crate::model::OpenMode::Folder(
                                        crate::model::FolderPurpose::DiskGrant { access: disk_access(), scope }
                                    ))));
                                },
                                "Pick folder…"
                            }
                        }
                    }
                    form { class: "flex items-center gap-1.5 flex-1 min-w-[200px]",
                        onsubmit: move |e| {
                            e.prevent_default();
                            let path = disk_path.peek().trim().to_owned();
                            if !path.is_empty() {
                                send.call(wire::perms::PermissionsOp::AddDiskGrant { path, access: disk_access(), scope: active_scope() });
                                disk_path.set(String::new());
                            }
                        },
                        input { class: "perm-disk-input flex-1 min-w-0 h-7 px-2 rounded-md border border-line2 bg-bg text-fg font-mono text-[12px] placeholder:text-faint",
                            placeholder: "Full path to folder", value: "{disk_path}",
                            oninput: move |e| disk_path.set(e.value()) }
                        button { class: "perm-disk-add h-7 px-2.5 rounded-md border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue", r#type: "submit", "Add" }
                    }
                }
            }
            div { class: "settings-card perm-table @container rounded-[10px] border border-line bg-panel overflow-hidden mb-3",
                div { class: "[--box:32px] @[520px]:[--box:56px] @[760px]:[--box:84px]",
                div { class: "{head} min-h-[40px] py-1.5 text-fg-dim", style: "{cols}",
                    span {}
                    for a in perm_agents.iter() {
                        span { key: "{a.id.0}", class: "{colhead}", "data-agent": "{a.id.0}", title: "{a.label}",
                            AgentIcon { kind: a.kind, size: 13 }
                            span { class: "hidden @[520px]:block max-w-full truncate", "{a.label}" }
                        }
                    }
                    span { class: "{colhead} perm-col-all", title: "all agents, now and later", "all agents" }
                    span { class: "w-[52px]" }
                }
                div { class: "px-3 h-7 flex items-center text-faint text-[10.5px] font-semibold tracking-[.12em] border-b border-raised truncate",
                    "APPLICATION GRANTS"
                }
                div { class: "px-3 py-1.5 text-faint text-[11.5px] border-b border-raised",
                    "Third-party MCP servers, MCP tools, and reusable command classes across your agents (scoped to This Chat, This Project, or All Projects)."
                }
                if app_grants.is_empty() {
                    div { class: "px-3 py-3 text-faint text-[12.5px]",
                        "No third-party MCP or command-class grants saved yet."
                    }
                }
                for r in app_grants.iter() {
                    {
                        let (kind, name, server) = wire::perms::clean_scope_cells(&r.scope);
                        let row_id = r.id.clone();
                        let all = r.all;
                        let scope_badge = r.grant_scope.as_ref().map(|gs| gs.label()).or_else(|| Some("All Projects".into()));
                        let under = match (&server, &scope_badge) {
                            (Some(sv), Some(sc)) => format!("{kind} · {sv} · {sc}"),
                            (Some(sv), None) => format!("{kind} · {sv}"),
                            (None, Some(sc)) => format!("{kind} · {sc}"),
                            (None, None) => kind.to_string(),
                        };
                        rsx! {
                            div { key: "{r.id}", class: "{head} perm-rule py-1.5 last:border-b-0", style: "{cols}", "data-row": "{r.id}",
                                span { class: "flex flex-col items-start gap-0.5 min-w-0",
                                    code { class: "perm-name max-w-full mr-2 font-mono text-[11.5px] bg-code-inline px-1 rounded text-fg-strong truncate", title: "{name}", "{name}" }
                                    span { class: "perm-under max-w-full pr-2 text-faint text-[11px] truncate", title: "{under}", "{under}" }
                                }
                                for a in perm_agents.iter() {
                                    {
                                        let on = r.covers(&a.id);
                                        let (rid, aid) = (row_id.clone(), a.id.clone());
                                        rsx! {
                                            span { key: "{a.id.0}", class: "flex justify-center",
                                                title: a.label.clone(),
                                                PermBox { on, disabled: all, name: format!("{}:{}", r.id, a.id.0),
                                                    on_change: move |v: bool| send.call(wire::perms::PermissionsOp::Tick { row: rid.clone(), agent: aid.clone(), on: v }) }
                                            }
                                        }
                                    }
                                }
                                {
                                    let rid = row_id.clone();
                                    rsx! {
                                        span { class: "flex justify-center", title: "all agents",
                                            PermBox { on: all, name: format!("{}:all", r.id),
                                                on_change: move |v: bool| send.call(wire::perms::PermissionsOp::All { row: rid.clone(), on: v }) }
                                        }
                                    }
                                }
                                {
                                    let rid = row_id.clone();
                                    rsx! {
                                        span { class: "flex justify-end",
                                            button { class: "perm-delete h-6 w-[52px] rounded-md border border-line2 bg-card text-fg text-[11.5px] cursor-pointer hover:border-red",
                                                onclick: move |_| send.call(wire::perms::PermissionsOp::Delete { row: rid.clone() }),
                                                "Delete"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if legacy_count > 0 {
                    div { class: "perm-legacy-notice flex flex-wrap items-center gap-2 px-3 py-2 border-t border-raised bg-raised/40 text-[11.5px] text-faint",
                        span {
                            if legacy_count == 1 {
                                "1 legacy exact-command rule hidden from this view."
                            } else {
                                "{legacy_count} legacy exact-command rules hidden from this view."
                            }
                        }
                        button { class: "perm-clear-legacy ml-auto h-6 px-2.5 rounded-md border border-line2 bg-card text-fg text-[11px] cursor-pointer hover:border-red",
                            "data-name": "clear-legacy-rows",
                            onclick: move |_| send.call(wire::perms::PermissionsOp::ClearLegacyRows),
                            if legacy_count == 1 { "Clear 1 legacy rule" } else { "Clear {legacy_count} legacy rules" }
                        }
                    }
                }
                }
            }
            // Protected local services (dynamically reported by Gateway + user-added ports).
            div { class: "perm-ports settings-card rounded-[10px] border border-line bg-panel mb-3 overflow-hidden",
                div { class: "px-3 h-7 flex items-center text-faint text-[10.5px] font-semibold tracking-[.12em] border-b border-raised truncate", "PROTECTED LOCAL SERVICES" }
                div { class: "px-3 py-1.5 text-faint text-[11.5px] border-b border-raised",
                    "Your project's own managed services are trusted automatically. Writes to protected local services always require manual approval."
                }
                if p.protected_services.is_empty() && p.protected_ports.is_empty() {
                    div { class: "px-3 py-2 text-faint text-[12px] border-b border-raised", "No protected local services are currently configured." }
                } else {
                    div { class: "flex flex-wrap items-center gap-1.5 px-3 py-2 border-b border-raised",
                        for svc in p.protected_services.iter() {
                            span { key: "svc-{svc.port}", class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-md border border-line2 bg-raised text-[11.5px] text-fg-strong",
                                "{svc.label}"
                                span { class: "font-mono text-faint", ":{svc.port}" }
                            }
                        }
                        for port in p.protected_ports.iter().copied() {
                            span { key: "port-{port}", class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-md border border-red/50 bg-red/10 text-[11.5px] font-mono text-fg-strong",
                                ":{port}"
                                button { class: "text-faint hover:text-red cursor-pointer ml-0.5",
                                    onclick: move |_| send.call(wire::perms::PermissionsOp::ToggleProtectedPort { port, on: false }),
                                    "×"
                                }
                            }
                        }
                    }
                }
                form { class: "flex items-center gap-2 px-3 py-2",
                    onsubmit: move |e| {
                        e.prevent_default();
                        let parsed = port_input.peek().trim().parse::<u16>().ok();
                        if let Some(port) = parsed {
                            if port > 0 {
                                send.call(wire::perms::PermissionsOp::ToggleProtectedPort { port, on: true });
                                port_input.set(String::new());
                            }
                        }
                    },
                    input { class: "perm-port-input w-[160px] h-7 px-2 rounded-md border border-line2 bg-bg text-fg font-mono text-[12px] placeholder:text-faint",
                        placeholder: "Add port (e.g. 5432)", value: "{port_input}",
                        oninput: move |e| port_input.set(e.value()) }
                    button { class: "perm-port-add h-7 px-2.5 rounded-md border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue", r#type: "submit", "Protect port" }
                }
            }
            div { class: "text-faint text-[12px] leading-relaxed max-w-[75ch]",
                "One shared permission policy across every agent. Application grants and protected-port rules take effect immediately; OS file protection and folder exceptions apply to new or restarted chats."
            }
        }
    }
}

/// One box of the Permissions table.
#[component]
fn PermBox(on: bool, on_change: EventHandler<bool>, #[props(default)] name: String, #[props(default)] disabled: bool) -> Element {
    rsx! {
        button { class: if on { "perm-box size-[18px] rounded-[4px] grid place-items-center bg-blue text-bg text-[12px] font-bold cursor-pointer disabled:cursor-default" } else { "perm-box size-[18px] rounded-[4px] border border-line2 bg-bg cursor-pointer hover:border-blue/70 disabled:cursor-default" },
            role: "checkbox", "aria-checked": "{on}", "data-name": "{name}", disabled,
            onclick: move |_| if !disabled { on_change.call(!on) },
            if on { "✓" }
        }
    }
}

// ---- Appearance ----

#[component]
fn PaletteSwatchCard(
    spec: &'static crate::palettes::PaletteSpec,
    active: bool,
    on_pick: EventHandler<wire::Colours>,
) -> Element {
    let key = spec.id.key();
    let card_cls = if active {
        "seg palette-card group flex items-center gap-2.5 w-full min-w-0 px-2.5 py-2 rounded-[10px] border border-blue bg-raised ring-1 ring-blue/40 text-left cursor-pointer transition-colors"
    } else {
        "seg palette-card group flex items-center gap-2.5 w-full min-w-0 px-2.5 py-2 rounded-[10px] border border-line2 bg-panel text-left cursor-pointer hover:border-blue/60 hover:bg-card transition-colors"
    };
    rsx! {
        button {
            r#type: "button",
            role: "radio",
            class: "{card_cls}",
            "data-value": "{key}",
            "data-mode": if spec.is_light { "light" } else { "dark" },
            "aria-pressed": if active { "true" } else { "false" },
            "aria-checked": if active { "true" } else { "false" },
            title: "{spec.name} ({spec.tag})",
            onclick: move |_| on_pick.call(spec.id),
            // Miniature live preview swatch (sidebar + main pane + 2 lines + 3 semantic status dots)
            div {
                class: "palette-swatch shrink-0 w-[48px] h-[32px] rounded-[6px] border overflow-hidden flex",
                style: "background: {spec.bg}; border-color: {spec.line2};",
                div {
                    class: "w-[12px] h-full shrink-0 border-r",
                    style: "background: {spec.panel}; border-color: {spec.line};",
                }
                div { class: "flex-1 flex flex-col justify-between p-[5px] min-w-0",
                    div { class: "flex flex-col gap-[3px]",
                        div { class: "h-[3px] w-[75%] rounded-full", style: "background: {spec.blue};" }
                        div { class: "h-[2.5px] w-[55%] rounded-full", style: "background: {spec.fg_dim}; opacity: 0.75;" }
                    }
                    div { class: "flex items-center gap-[3px]",
                        span { class: "size-[4px] rounded-full", style: "background: {spec.green};" }
                        span { class: "size-[4px] rounded-full", style: "background: {spec.yellow};" }
                        span { class: "size-[4px] rounded-full", style: "background: {spec.red};" }
                    }
                }
            }
            div { class: "flex flex-col min-w-0 flex-1 gap-0.5",
                span { class: "text-[12.5px] font-semibold text-fg-strong truncate leading-tight", "{spec.name}" }
                if spec.is_default {
                    span { class: "self-start text-[10px] font-semibold px-1.5 py-[1px] rounded bg-blue text-accent-ink leading-tight", "{spec.tag}" }
                } else {
                    span { class: "text-[11px] text-faint truncate leading-tight", "{spec.tag}" }
                }
            }
        }
    }
}

#[component]
fn AppearanceSection() -> Element {
    let prefs = use_context::<PrefsCtx>();
    let on_intent = use_context::<PaneCtx>().on_intent;
    let a = prefs.state.read().settings.appearance.clone();
    let def = wire::Appearance::default();
    let palettes_on = crate::agents::on(wire::devflags::APPEARANCE_COLOR_PALETTES);
    let sizes: Vec<(&str, &str, f32, f32)> = vec![("ui", "Interface", a.ui_px, def.ui_px), ("chat", "Chat text", a.chat_px, def.chat_px), ("code", "Code", a.code_px, def.code_px)];
    let density = match a.density { Density::Comfortable => "comfortable", Density::Compact => "compact" };
    let width = match a.reply_width { ReplyWidth::Ch80 => "80", ReplyWidth::Ch100 => "100", ReplyWidth::Ch120 => "120", ReplyWidth::Pane => "pane" };
    let dark_palettes: Vec<&'static crate::palettes::PaletteSpec> = crate::palettes::PALETTES.iter().filter(|p| !p.is_light).collect();
    let light_palettes: Vec<&'static crate::palettes::PaletteSpec> = crate::palettes::PALETTES.iter().filter(|p| p.is_light).collect();
    rsx! {
        div { class: "settings-appearance min-w-0",
            h2 { class: if palettes_on { "text-fg-strong font-semibold text-[16px] mb-1" } else { "text-fg-strong font-semibold text-[16px] mb-4" }, "Appearance" }
            if palettes_on {
                div { class: "text-faint text-[12px] mb-4 max-w-[640px]",
                    "Choose a color palette and reading size. Changes apply right away."
                }
                div { class: "segmented palette-picker min-w-0", "data-name": "colours", role: "radiogroup", "aria-label": "Color palette",
                    SectionHead { title: format!("COLOR PALETTE · DARK ({})", dark_palettes.len()) }
                    div { class: "palette-grid-dark grid grid-cols-1 @[420px]:grid-cols-2 @[760px]:grid-cols-3 gap-2 mb-5 min-w-0",
                        for spec in dark_palettes {
                            PaletteSwatchCard {
                                key: "{spec.id.key()}",
                                spec,
                                active: a.colours == spec.id,
                                on_pick: move |c: wire::Colours| change(prefs, on_intent, move |s| s.appearance.colours = c),
                            }
                        }
                    }
                    SectionHead { title: format!("COLOR PALETTE · LIGHT ({})", light_palettes.len()) }
                    div { class: "palette-grid-light grid grid-cols-1 @[420px]:grid-cols-2 @[760px]:grid-cols-3 gap-2 mb-5 min-w-0",
                        for spec in light_palettes {
                            PaletteSwatchCard {
                                key: "{spec.id.key()}",
                                spec,
                                active: a.colours == spec.id,
                                on_pick: move |c: wire::Colours| change(prefs, on_intent, move |s| s.appearance.colours = c),
                            }
                        }
                    }
                }
            }
            SectionHead { title: "TEXT SIZE".to_owned(), note: "Ctrl +  Ctrl −  Ctrl 0: all three".to_owned() }
            Card {
                for (key, label, v, d) in sizes {
                    {
                        let changed = (v - d).abs() > 0.01;
                        let step = move |delta: f32| change(prefs, on_intent, move |s| {
                            let x = match key { "ui" => &mut s.appearance.ui_px, "chat" => &mut s.appearance.chat_px, _ => &mut s.appearance.code_px };
                            *x = (*x + delta).clamp(wire::Appearance::MIN, wire::Appearance::MAX);
                        });
                        let step2 = step.clone();
                        rsx! {
                            Line { key: "{key}", label: label.to_owned(), marked: changed, id: format!("size-{key}"),
                                note: if changed { format!("you changed it · usual {d} px") } else { "the usual size".into() },
                                div { class: "stepper inline-flex items-center rounded-[7px] border border-line2 overflow-hidden", "data-name": "{key}",
                                    button { class: "step-down h-7 w-8 text-fg-dim cursor-pointer hover:bg-raised", title: "Smaller", onclick: move |_| step(-wire::Appearance::STEP), "−" }
                                    span { class: "step-value h-7 min-w-[64px] px-2 grid place-items-center border-x border-line2 text-blue text-[12px]", "{v} px" }
                                    button { class: "step-up h-7 w-8 text-fg-dim cursor-pointer hover:bg-raised", title: "Larger", onclick: move |_| step2(wire::Appearance::STEP), "+" }
                                }
                            }
                        }
                    }
                }
                div { class: "flex flex-wrap items-center gap-2 px-4 py-2.5 text-[12px] text-faint",
                    span { class: "kbd", "Ctrl +" } span { class: "kbd", "Ctrl −" } span { class: "kbd", "Ctrl 0" }
                    span { class: "min-w-[200px] flex-1", "step all three together, or put them back; the browser's own zoom stays in its menu." }
                    button { class: "sizes-reset ml-auto h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                        onclick: move |_| change(prefs, on_intent, |s| s.appearance = s.appearance.reset_sizes()),
                        "Usual sizes"
                    }
                }
            }
            SectionHead { title: "LAYOUT".to_owned() }
            Card {
                Line { label: "Density".to_owned(), id: "density".to_owned(), marked: a.density != Density::Comfortable,
                    Segmented { name: "density".to_owned(), value: density.to_owned(),
                        choices: vec![("comfortable".into(), "Comfortable".into()), ("compact".into(), "Compact".into())],
                        on_pick: move |v: String| change(prefs, on_intent, move |s| s.appearance.density = if v == "compact" { Density::Compact } else { Density::Comfortable }),
                    }
                }
                if !palettes_on {
                    Line { label: "Colours".to_owned(), id: "colours".to_owned(), marked: a.colours != wire::Colours::TokyoNight,
                        Segmented { name: "colours".to_owned(), value: a.colours.key().to_owned(),
                            choices: vec![("tokyo-night".into(), "Tokyo Night".into()), ("noctis".into(), "Noctis".into())],
                            on_pick: move |v: String| change(prefs, on_intent, move |s| s.appearance.colours = wire::Colours::from_key(&v).unwrap_or(wire::Colours::TokyoNight)),
                        }
                    }
                }
                Line { label: "Reply width (characters)".to_owned(), id: "reply-width".to_owned(), marked: a.reply_width != ReplyWidth::Ch120,
                    note: "code, tables, diffs and output take the pane's width".to_owned(),
                    Segmented { name: "reply-width".to_owned(), value: width.to_owned(),
                        choices: vec![("80".into(), "80".into()), ("100".into(), "100".into()), ("120".into(), "120".into()), ("pane".into(), "Pane".into())],
                        on_pick: move |v: String| change(prefs, on_intent, move |s| s.appearance.reply_width = match v.as_str() { "80" => ReplyWidth::Ch80, "100" => ReplyWidth::Ch100, "pane" => ReplyWidth::Pane, _ => ReplyWidth::Ch120 }),
                    }
                }
                Line { label: "Panel Top Session Title".to_owned(), id: "panel-top-title".to_owned(), marked: a.panel_top_title != def.panel_top_title,
                    note: "the chat's name on its own line at the top of each chat pane".to_owned(),
                    Toggle { name: "panel-top-title".to_owned(), on: a.panel_top_title, on_change: move |v: bool| change(prefs, on_intent, move |s| s.appearance.panel_top_title = v) }
                }
            }
            SectionHead { title: "PREVIEW".to_owned() }
            div { class: "settings-preview rounded-[10px] border border-line bg-bg px-4 py-3 mb-5",
                div { class: "agent-text md text-fg", dangerous_inner_html: "<p>greet is in <code>greet.py</code>, line 2. It returns <strong>\"hello \" + name</strong>, and one test covers it; the reply wraps at the width you set, and code keeps the pane's.</p><pre><code>$ uv run pytest -q\n1 passed</code></pre>" }
            }
        }
    }
}

// ---- Folding ----

#[component]
fn FoldingSection(pane: String, folder: String, listed: Vec<ListedFolder>) -> Element {
    let prefs = use_context::<PrefsCtx>();
    let ctx = use_context::<PaneCtx>();
    let on_intent = ctx.on_intent;
    let f: Folding = prefs.state.read().settings.folding.clone();
    let d = Folding::default();
    let wd = |w: WhenDone| if w == WhenDone::Fold { "fold".to_owned() } else { "keep_open".to_owned() };
    let pick = |v: &str| if v == "fold" { WhenDone::Fold } else { WhenDone::KeepOpen };
    let lines = f.output_lines;
    let mut lines_text = use_signal(move || lines.map(|n| n.to_string()).unwrap_or_else(|| "40".into()));
    let here = if folder.is_empty() { listed.first().map(|x| x.path.clone()).unwrap_or_default() } else { folder.clone() };
    let pane2 = pane.clone();
    rsx! {
        div { class: "settings-folding",
            h2 { class: "text-fg-strong font-semibold text-[16px] mb-4", "Message display" }
            Card {
                Line { label: "Sub-agents, when they finish".to_owned(), id: "fold-subagents".to_owned(), marked: f.subagents != d.subagents,
                    Segmented { name: "subagents".to_owned(), value: wd(f.subagents), choices: vec![("fold".into(), "Fold".into()), ("keep_open".into(), "Keep open".into())],
                        on_pick: move |v: String| change(prefs, on_intent, move |s| s.folding.subagents = pick(&v)) }
                }
                Line { label: "Tool cards, when they finish".to_owned(), id: "fold-tools".to_owned(), marked: f.tools != d.tools,
                    note: "edits and commands; other cards start closed".to_owned(),
                    Segmented { name: "tools".to_owned(), value: wd(f.tools), choices: vec![("fold".into(), "Fold".into()), ("keep_open".into(), "Keep open".into())],
                        on_pick: move |v: String| change(prefs, on_intent, move |s| s.folding.tools = pick(&v)) }
                }
                Line { label: "Thinking".to_owned(), id: "fold-thinking".to_owned(), marked: f.thinking_open,
                    Segmented { name: "thinking".to_owned(), value: if f.thinking_open { "open".to_owned() } else { "folded".to_owned() },
                        choices: vec![("folded".into(), "Folded".into()), ("open".into(), "Open".into())],
                        on_pick: move |v: String| change(prefs, on_intent, move |s| s.folding.thinking_open = v == "open") }
                }
                Line { label: "Long output".to_owned(), id: "fold-output".to_owned(), marked: f.output_lines.is_some(),
                    note: if f.output_lines.is_some() { "over this many lines, or 8 KB".to_owned() } else { "over 8 KB it shows 40 lines".to_owned() },
                    Segmented { name: "output".to_owned(), value: if lines.is_some() { "lines".to_owned() } else { "bytes".to_owned() },
                        choices: vec![("bytes".into(), "Over 8 KB".into()), ("lines".into(), "Beyond a line count".into())],
                        on_pick: move |v: String| {
                            let n = lines_text.peek().trim().parse::<u32>().unwrap_or(40).max(1);
                            change(prefs, on_intent, move |s| s.folding.output_lines = (v == "lines").then_some(n))
                        } }
                    if lines.is_some() {
                        span { class: "text-faint", "fold beyond" }
                        input { class: "output-lines w-16 h-7 px-2 rounded-[6px] border border-line2 bg-bg text-fg outline-none focus:border-blue", value: "{lines_text}",
                            oninput: move |e| lines_text.set(e.value()),
                            onchange: move |e| {
                                if let Ok(n) = e.value().trim().parse::<u32>() {
                                    change(prefs, on_intent, move |s| s.folding.output_lines = Some(n.max(1)))
                                }
                            },
                        }
                        span { class: "text-faint", "lines" }
                    }
                }
                Line { label: "Remember what I open or close".to_owned(), id: "fold-remember".to_owned(), marked: !f.remember,
                    note: "kept per chat, in this browser".to_owned(),
                    Toggle { name: "remember".to_owned(), on: f.remember, on_change: move |v: bool| change(prefs, on_intent, move |s| s.folding.remember = v) }
                }
            }
            SectionHead { title: "THIS FOLDER".to_owned(), note: "a folder's own value wins there, marked".to_owned() }
            if here.is_empty() {
                div { class: "text-faint text-[12.5px]", "No folders yet." }
            } else {
                div { class: "flex items-center gap-2 mb-2",
                    select { class: "folding-folder h-7 px-2 rounded-md border border-line2 bg-bg text-fg text-[12px]",
                        onchange: move |e| on_intent.call(ChatIntent::PaneWidget { pane: pane2.clone(), kind: Some(wire::WidgetKind::new("settings")), folder: Some(e.value()), open: Some(vec![Section::Folding.id().into()]) }),
                        for x in listed.iter() {
                            option { key: "{x.path}", value: "{x.path}", selected: x.path == here, "{crate::safeshare::name(&x.path, &x.name, false)}" }
                        }
                    }
                    span { class: "text-faint text-[12px] font-mono", "{short_path(&here)}" }
                }
                div { key: "{here}", FolderFolding { folder: here.clone() } }
            }
        }
    }
}

// ---- Chat, Dictation, Notifications, Keyboard, Memory, About ----

#[component]
fn ChatSection() -> Element {
    let prefs = use_context::<PrefsCtx>();
    let on_intent = use_context::<PaneCtx>().on_intent;
    let c = prefs.state.read().settings.chat.clone();
    let d = wire::ChatDefaults::default();
    let mut amber = use_signal(move || c.checkin_amber.to_string());
    let mut red = use_signal(move || c.checkin_red.to_string());
    let mut idle = use_signal(move || minutes_text(c.idle_minutes));
    rsx! {
        div { class: "settings-chat",
            h2 { class: "text-fg-strong font-semibold text-[16px] mb-4", "Chat" }
            Card {
                Line { label: "Check-in thresholds new folders take".to_owned(), id: "chat-checkin".to_owned(),
                    marked: (c.checkin_amber, c.checkin_red) != (d.checkin_amber, d.checkin_red),
                    note: "a folder sets its own in Folders and projects, and that wins".to_owned(),
                    span { class: "text-faint", "amber after" }
                    input { class: "app-amber w-16 h-7 px-2 rounded-[6px] border border-line2 bg-bg text-fg outline-none focus:border-blue", value: "{amber}", oninput: move |e| amber.set(e.value()) }
                    span { class: "text-faint", "min, red after" }
                    input { class: "app-red w-16 h-7 px-2 rounded-[6px] border border-line2 bg-bg text-fg outline-none focus:border-blue", value: "{red}", oninput: move |e| red.set(e.value()) }
                    span { class: "text-faint", "min" }
                    button { class: "app-checkin-save h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                        onclick: move |_| {
                            if let (Ok(a), Ok(r)) = (amber.peek().trim().parse::<u32>(), red.peek().trim().parse::<u32>()) {
                                change(prefs, on_intent, move |s| { s.chat.checkin_amber = a.max(1); s.chat.checkin_red = r.max(a.max(1)); })
                            }
                        },
                        "Save"
                    }
                }
            }
            // Idle chats shut down by themselves: on or off, and the minutes.
            Card {
                Line { label: "Shut down idle chats".to_owned(), id: "chat-idle".to_owned(),
                    marked: (c.idle_shutdown, c.idle_minutes) != (d.idle_shutdown, d.idle_minutes),
                    note: "truly idle: no reply, background work or question open · Keep running on a chat's ⋯ menu keeps it up".to_owned(),
                    Toggle { name: "idle-shutdown".to_owned(), on: c.idle_shutdown, on_change: move |v: bool| change(prefs, on_intent, move |s| s.chat.idle_shutdown = v) }
                    span { class: if c.idle_shutdown { "text-faint" } else { "text-faint opacity-50" }, "after" }
                    input { class: "app-idle w-16 h-7 px-2 rounded-[6px] border border-line2 bg-bg text-fg outline-none focus:border-blue disabled:opacity-50",
                        value: "{idle}", disabled: !c.idle_shutdown, oninput: move |e| idle.set(e.value()) }
                    span { class: if c.idle_shutdown { "text-faint" } else { "text-faint opacity-50" }, "min idle" }
                    button { class: "app-idle-save h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue disabled:opacity-50 disabled:cursor-default",
                        disabled: !c.idle_shutdown,
                        onclick: move |_| {
                            if let Ok(m) = idle.peek().trim().parse::<f64>()
                                && m.is_finite()
                            {
                                change(prefs, on_intent, move |s| s.chat.idle_minutes = m.max(0.05))
                            }
                        },
                        "Save"
                    }
                }
            }
            OwnTabList { list: c.own_tab.clone() }
        }
    }
}

#[component]
fn OverrideShieldGlyph() -> Element {
    rsx! {
        svg {
            width: "13",
            height: "13",
            view_box: "0 0 16 16",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.45",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            "aria-hidden": "true",
            path { d: "M8 2.2 3.2 4.1v3.7c0 3 2 5.2 4.8 6 2.8-.8 4.8-3 4.8-6V4.1L8 2.2Z" }
            path { d: "M8 5.6v2.7" }
            path { d: "M8 10.6h.01" }
        }
    }
}

/// Minutes as Settings shows them: whole minutes plainly, a fraction to two places at most.
fn minutes_text(m: f64) -> String {
    if (m - m.round()).abs() < 1e-9 { format!("{}", m.round() as i64) } else { format!("{:.2}", m).trim_end_matches('0').trim_end_matches('.').to_owned() }
}

/// Settings › Agents (▸ Details for agents with `shows_pages == true`): "Pages outside the chat's folder",
/// controlling which inline visualization/page paths outside the chat's folder may open.
#[component]
fn PagesOutside(mode: wire::shows::PagesOutside, allowed: Vec<String>, #[props(default = false)] embedded: bool) -> Element {
    use wire::shows::PagesOutside as M;
    let prefs = use_context::<PrefsCtx>();
    let on_intent = use_context::<PaneCtx>().on_intent;
    let mut adding = use_signal(String::new);
    let mut add = move || {
        let raw = adding.peek().trim().trim_end_matches('/').to_owned();
        if !raw.is_empty() && (raw.starts_with('/') || raw.starts_with('~')) {
            change(prefs, on_intent, move |s| {
                if !s.chat.pages_allowed.contains(&raw) {
                    s.chat.pages_allowed.push(raw);
                }
            });
        }
        adding.set(String::new());
    };
    let ([(named, named_note), (any, any_note)], row_note) = crate::agents::pages_words(&crate::agents::all());
    let choices: [(M, String, String); 4] = [
        (M::FolderOnly, "Only this chat's folder".into(), "a page anywhere else keeps its chip, \"outside this chat's folder\"".into()),
        (M::Named, named, named_note),
        (M::Listed, "Folders on my allowed list".into(), "the folders below".into()),
        (M::Any, any, any_note),
    ];
    let inner = rsx! {
        div { class: "pages-outside", "data-mode": "{mode.id()}",
            div { class: "settings-row flex flex-col gap-0.5 px-4 py-2.5 border-b border-raised",
                span { class: "text-fg text-[12.5px]", "Pages outside the chat's folder" }
                span { class: "text-faint text-[11.5px]", "{row_note}" }
            }
            for (m, label, note) in choices {
                {
                    let on = m == mode;
                    rsx! {
                        button { key: "{m.id()}", class: "pages-mode w-full flex items-start gap-3 px-4 py-2.5 border-b border-raised text-left cursor-pointer hover:bg-card",
                            "data-value": "{m.id()}", "aria-pressed": if on { "true" } else { "false" },
                            onclick: move |_| change(prefs, on_intent, move |s| s.chat.pages_outside = m),
                            span { class: if on { "mt-[3px] size-3.5 shrink-0 rounded-full border-[4px] border-blue bg-bg" } else { "mt-[3px] size-3.5 shrink-0 rounded-full border border-line2" } }
                            span { class: "flex flex-col gap-0.5 min-w-0",
                                span { class: if on { "text-fg-strong text-[12.5px]" } else { "text-fg text-[12.5px]" }, "{label}"
                                    if m == M::Named { span { class: "ml-2 text-faint text-[11px]", "default" } }
                                }
                                span { class: "text-faint text-[11.5px]", "{note}" }
                            }
                        }
                    }
                }
            }
            div { class: "pages-allowed", "data-count": "{allowed.len()}",
                for d in allowed.iter() {
                    {
                        let d1 = d.clone();
                        rsx! {
                            div { key: "{d}", class: "pages-allowed-item flex items-center gap-2.5 h-[38px] px-4 border-b border-raised text-[12.5px]", "data-folder": "{d}",
                                span { class: "text-muted flex", Glyph { name: "folder" } }
                                span { class: "font-mono text-fg text-[12px] min-w-0 truncate", "{d}" }
                                button { class: "pages-allowed-remove ml-auto size-6 grid place-items-center rounded-[6px] border border-line2 text-muted cursor-pointer hover:text-fg hover:border-blue",
                                    title: "Take {d} off the allowed list",
                                    onclick: move |_| { let d = d1.clone(); change(prefs, on_intent, move |s| s.chat.pages_allowed.retain(|x| *x != d)) },
                                    Glyph { name: "close" }
                                }
                            }
                        }
                    }
                }
                div { class: "flex items-center gap-2 px-4 py-2.5",
                    input { class: "pages-allowed-input flex-1 min-w-0 h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg font-mono text-[12px] outline-none focus:border-blue",
                        placeholder: "Add a folder to the allowed list (/… or ~/…)", value: "{adding}", spellcheck: "false",
                        oninput: move |e| adding.set(e.value()),
                        onkeydown: move |e: KeyboardEvent| if e.key() == Key::Enter { add() },
                    }
                    button { class: "pages-allowed-add h-8 px-3.5 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                        onclick: move |_| add(), "Add" }
                }
            }
        }
    };
    if embedded {
        rsx! {
            div { class: "pt-2 border-t border-raised min-w-0",
                div { class: "rounded-[9px] border border-line2 bg-panel overflow-hidden min-w-0", {inner} }
            }
        }
    } else {
        rsx! { Card { {inner} } }
    }
}

/// Settings → Chat, "Open in their own tab": the domains whose links open in their own browser
/// tab; every other link opens in the browser pane. × takes one off; Add a domain adds one.
#[component]
fn OwnTabList(list: Vec<String>) -> Element {
    let on_intent = use_context::<PaneCtx>().on_intent;
    let mut adding = use_signal(String::new);
    let mut add = move || {
        let raw = adding.peek().trim().to_owned();
        let d = wire::web_domain(&if raw.contains("://") { raw.clone() } else { format!("https://{raw}") }).unwrap_or_default();
        if !d.is_empty() {
            on_intent.call(ChatIntent::OwnTab { domain: d, add: true });
        }
        adding.set(String::new());
    };
    rsx! {
        Card {
            div { class: "own-tab-list", "data-count": "{list.len()}",
                div { class: "settings-row flex flex-col gap-0.5 px-4 py-2.5 border-b border-raised",
                    span { class: "text-fg text-[12.5px]", "Open in their own tab" }
                    span { class: "text-faint text-[11.5px]", "every other link opens in the browser pane" }
                }
                for d in list.iter() {
                    {
                        let d1 = d.clone();
                        rsx! {
                            div { key: "{d}", class: "own-tab-item flex items-center gap-2.5 h-[38px] px-4 border-b border-raised text-[12.5px]", "data-domain": "{d}",
                                span { class: "text-muted flex", Glyph { name: "globe" } }
                                span { class: "font-mono text-fg text-[12px] min-w-0 truncate", "{d}" }
                                button { class: "own-tab-remove ml-auto size-6 grid place-items-center rounded-[6px] border border-line2 text-muted cursor-pointer hover:text-fg hover:border-blue",
                                    title: "Take {d} off the list: its links open in the browser pane",
                                    onclick: move |_| on_intent.call(ChatIntent::OwnTab { domain: d1.clone(), add: false }),
                                    Glyph { name: "close" }
                                }
                            }
                        }
                    }
                }
                div { class: "flex items-center gap-2 px-4 py-2.5",
                    input { class: "own-tab-add-input flex-1 min-w-0 h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg font-mono text-[12px] outline-none focus:border-blue",
                        placeholder: "Add a domain", value: "{adding}", spellcheck: "false",
                        oninput: move |e| adding.set(e.value()),
                        onkeydown: move |e: KeyboardEvent| if e.key() == Key::Enter { add() },
                    }
                    button { class: "own-tab-add h-8 px-3.5 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                        onclick: move |_| add(), "Add" }
                }
            }
        }
    }
}

#[component]
fn DictationSection() -> Element {
    let prefs = use_context::<PrefsCtx>();
    let on_intent = use_context::<PaneCtx>().on_intent;
    let fast_start = crate::agents::on(wire::devflags::DICTATION_FAST_START);
    let d = prefs.state.read().about.dictation.clone();
    let on = prefs.state.read().settings.switches.dictation;
    let saved = wire::SpeechTo::of(&prefs.state.read().settings);
    let saved_hotkey = prefs.state.read().settings.dictation_hotkey.clone();
    let instant_space = prefs.state.read().settings.dictation_instant_unfocused_space;
    let mut recording = use_signal(|| false);
    let mut hotkey_err = use_signal(|| None::<String>);
    // Lock-In #1: while the custom shortcut recorder is listening, suppress live push-to-talk
    // triggers globally and capture the next trusted keydown at document capture phase.
    use_effect(move || {
        use wasm_bindgen::{JsCast, closure::Closure};
        let active = recording();
        super::hold_space::set_recording_hotkey(active);
        if !active {
            return;
        }
        let Some(win) = web_sys::window() else { return };
        let Some(doc) = win.document() else { return };
        let kd = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |ev: web_sys::KeyboardEvent| {
            if !ev.is_trusted() || !*recording.peek() {
                return;
            }
            let code = ev.code();
            // Ignore pure modifier keys EXCEPT standalone Right Alt (`AltRight`, Lock-In #2).
            if matches!(
                code.as_str(),
                "ControlLeft" | "ControlRight" | "ShiftLeft" | "ShiftRight" | "AltLeft"
            ) {
                return;
            }
            ev.prevent_default();
            ev.stop_propagation();
            if code == "Escape" {
                hotkey_err.set(None);
                recording.set(false);
                super::hold_space::set_recording_hotkey(false);
                return;
            }
            if ev.meta_key() || matches!(code.as_str(), "MetaLeft" | "MetaRight" | "OSLeft" | "OSRight") {
                hotkey_err.set(Some("Super / Meta shortcuts are reserved for the desktop window manager".into()));
                return;
            }
            let candidate = if code == "AltRight" && !ev.ctrl_key() && !ev.shift_key() {
                wire::DictationHotkey::right_alt()
            } else {
                wire::DictationHotkey {
                    ctrl: ev.ctrl_key(),
                    alt: ev.alt_key(),
                    shift: ev.shift_key(),
                    code,
                }
            };
            match candidate.validate() {
                Ok(()) => {
                    let save_hk = candidate.clone();
                    change(prefs, on_intent, move |s| s.dictation_hotkey = save_hk.clone());
                    hotkey_err.set(None);
                    recording.set(false);
                    super::hold_space::set_recording_hotkey(false);
                }
                Err(msg) => {
                    hotkey_err.set(Some(msg.to_owned()));
                }
            }
        });
        let kd_js = kd.into_js_value();
        let _ = doc.add_event_listener_with_callback_and_bool("keydown", kd_js.unchecked_ref(), true);
        let bl = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
            if *recording.peek() {
                recording.set(false);
                super::hold_space::set_recording_hotkey(false);
            }
        });
        let bl_js = bl.into_js_value();
        let _ = win.add_event_listener_with_callback("blur", bl_js.unchecked_ref());
        // Keep listeners attached strictly while `recording()` stays true.
        let doc_rm = doc.clone();
        let win_rm = win.clone();
        spawn(async move {
            loop {
                crate::clock::sleep_ms(50).await;
                if !*recording.peek() {
                    let _ = doc_rm.remove_event_listener_with_callback_and_bool("keydown", kd_js.unchecked_ref(), true);
                    let _ = win_rm.remove_event_listener_with_callback("blur", bl_js.unchecked_ref());
                    super::hold_space::set_recording_hotkey(false);
                    break;
                }
            }
        });
    });
    use_drop(move || {
        super::hold_space::set_recording_hotkey(false);
    });
    // What is being filled in: until touched, the saved values.
    let mut kind = use_signal(|| None::<&'static str>);
    let mut folder = use_signal(|| None::<String>);
    let mut url = use_signal(|| None::<String>);
    let mut model = use_signal(|| None::<String>);
    let mut key_env = use_signal(|| None::<String>);
    let shown = kind().unwrap_or(saved.kind());
    let (s_folder, s_url, s_model, s_key) = match &saved {
        wire::SpeechTo::Local { folder } => (folder.clone(), String::new(), String::new(), String::new()),
        wire::SpeechTo::Service { url, model, key_env } => (String::new(), url.clone(), model.clone(), key_env.clone()),
        wire::SpeechTo::Nothing => Default::default(),
    };
    let v_folder = folder().unwrap_or(s_folder);
    let v_url = url().unwrap_or(s_url);
    let v_model = model().unwrap_or(s_model);
    let v_key = key_env().unwrap_or(s_key);
    let draft = match shown {
        "local" => wire::SpeechTo::Local { folder: v_folder.trim().to_owned() },
        "service" => wire::SpeechTo::Service { url: v_url.trim().to_owned(), model: v_model.trim().to_owned(), key_env: v_key.trim().to_owned() },
        _ => wire::SpeechTo::Nothing,
    };
    let unsaved = draft != saved;
    let is_saved_kind = shown == saved.kind();
    let input = "w-full max-w-[440px] min-w-0 h-7 px-2 rounded-[6px] border border-line2 bg-bg text-fg outline-none focus:border-blue placeholder:text-faint";
    let mut save = move |to: wire::SpeechTo| {
        change(prefs, on_intent, move |s| s.dictation = Some(to));
        kind.set(None);
        folder.set(None);
        url.set(None);
        model.set(None);
        key_env.set(None);
    };
    let kinds = [
        ("nothing", "Off", ""),
        ("local", "Local", "Runs offline on this computer."),
        ("service", "Remote API", "Sends audio when you stop speaking."),
    ];
    let presets = [
        ("ctrl-space", "Ctrl + Space", wire::DictationHotkey::ctrl_space()),
        ("alt-space", "Alt + Space", wire::DictationHotkey::alt_space()),
        ("right-alt", "Right Alt", wire::DictationHotkey::right_alt()),
    ];
    let is_default_hotkey = saved_hotkey == wire::DictationHotkey::default();
    let hk_display = saved_hotkey.display_label();
    let ready_ok = d.ready && is_saved_kind && !unsaved;
    rsx! {
        div { class: "settings-dictation min-w-0",
            h2 { class: "text-fg-strong font-semibold text-[16px] mb-4", "Dictation" }
            Card {
                Line { label: "Voice dictation".to_owned(), id: "dictation-on".to_owned(), marked: !on,
                    note: "Use your shortcut or click the mic in any chat box.".to_owned(),
                    Toggle { name: "dictation".to_owned(), on, on_change: move |v: bool| change(prefs, on_intent, move |s| s.switches.dictation = v) }
                }
                if fast_start {
                    Line { label: "Shortcut".to_owned(), id: "dictation-hotkey".to_owned(),
                        note: "Hold to speak, release to transcribe.".to_owned(),
                        div { class: "flex flex-col gap-2 w-full max-w-[460px] min-w-0",
                            div { class: "flex flex-wrap items-center gap-2 min-w-0",
                                span { class: "dictation-hotkey-badge kbd px-2.5 py-1 text-[12px] font-semibold text-fg-strong border-blue/50 bg-blue/10",
                                    "data-code": "{saved_hotkey.code}",
                                    "{hk_display}"
                                }
                                button {
                                    class: if recording() { "dictation-hotkey-record h-7 px-3 rounded-[7px] border border-yellow bg-yellow/15 text-yellow text-[12px] cursor-pointer" } else { "dictation-hotkey-record h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue/60" },
                                    "data-recording": if recording() { "yes" } else { "no" },
                                    onclick: move |_| {
                                        let next = !*recording.peek();
                                        hotkey_err.set(None);
                                        recording.set(next);
                                        super::hold_space::set_recording_hotkey(next);
                                    },
                                    if recording() { "Press shortcut… (Esc to cancel)" } else { "Change shortcut…" }
                                }
                                if !is_default_hotkey {
                                    button {
                                        class: "dictation-hotkey-reset h-7 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg-dim text-[12px] cursor-pointer hover:text-fg",
                                        onclick: move |_| {
                                            recording.set(false);
                                            super::hold_space::set_recording_hotkey(false);
                                            hotkey_err.set(None);
                                            change(prefs, on_intent, move |s| s.dictation_hotkey = wire::DictationHotkey::default());
                                        },
                                        "Reset"
                                    }
                                }
                            }
                            div { class: "flex flex-wrap items-center gap-1.5 min-w-0",
                                span { class: "text-faint text-[11.5px] mr-0.5", "Presets:" }
                                for (pid, plabel, phk) in presets {
                                    button {
                                        key: "{pid}",
                                        class: if saved_hotkey == phk { "dictation-hotkey-preset h-6 px-2.5 rounded-[6px] border border-blue bg-blue/15 text-fg text-[11.5px] cursor-pointer" } else { "dictation-hotkey-preset h-6 px-2.5 rounded-[6px] border border-line2 bg-card text-fg-dim text-[11.5px] cursor-pointer hover:text-fg" },
                                        "data-preset": "{pid}",
                                        "aria-pressed": if saved_hotkey == phk { "true" } else { "false" },
                                        onclick: move |_| {
                                            recording.set(false);
                                            super::hold_space::set_recording_hotkey(false);
                                            hotkey_err.set(None);
                                            let next = phk.clone();
                                            change(prefs, on_intent, move |s| s.dictation_hotkey = next.clone());
                                        },
                                        "{plabel}"
                                    }
                                }
                            }
                            if let Some(err) = hotkey_err() {
                                span { class: "dictation-hotkey-error text-red text-[11.5px]", role: "alert", "{err}" }
                            }
                        }
                    }
                    Line { label: "Hold Space to talk".to_owned(), id: "dictation-instant-space".to_owned(),
                        note: "Works anywhere outside text fields. Shift+Space still scrolls.".to_owned(),
                        Toggle {
                            name: "dictation-instant-space".to_owned(),
                            on: instant_space,
                            on_change: move |v: bool| change(prefs, on_intent, move |s| s.dictation_instant_unfocused_space = v),
                        }
                    }
                }
                Line { label: "Speech engine".to_owned(), id: "dictation-to".to_owned(),
                    div { class: "dictation-kinds flex flex-col w-full max-w-[420px] min-w-0 rounded-[7px] border border-line2 overflow-hidden",
                        for (k, label, what) in kinds {
                            button {
                                key: "{k}",
                                class: if shown == k { "dictation-kind flex items-start gap-2.5 px-3 py-2 text-left border-b border-line2 last:border-b-0 bg-blue/10 cursor-pointer" } else { "dictation-kind flex items-start gap-2.5 px-3 py-2 text-left border-b border-line2 last:border-b-0 bg-card cursor-pointer hover:bg-raised" },
                                "data-kind": "{k}",
                                "aria-pressed": if shown == k { "true" } else { "false" },
                                onclick: move |_| {
                                    if k == "nothing" {
                                        save(wire::SpeechTo::Nothing);
                                    } else {
                                        kind.set(Some(k));
                                    }
                                },
                                span { class: if shown == k { "mt-[3px] size-[11px] shrink-0 rounded-full border-[3px] border-blue bg-bg" } else { "mt-[3px] size-[11px] shrink-0 rounded-full border border-line2 bg-bg" } }
                                span { class: "flex flex-col min-w-0",
                                    span { class: if shown == k { "text-fg font-medium text-[12.5px]" } else { "text-fg-dim text-[12.5px]" }, "{label}" }
                                    if !what.is_empty() {
                                        span { class: "text-faint text-[11.5px]", "{what}" }
                                    }
                                }
                            }
                        }
                    }
                }
                if shown == "nothing" {
                    Line { label: "Get started".to_owned(), id: "dictation-setup".to_owned(),
                        div { class: "dictation-setup-card flex flex-col gap-2 w-full max-w-[460px] min-w-0 rounded-[8px] border border-line2 bg-bg/70 px-3.5 py-2.5 text-[12px] text-fg-dim leading-relaxed break-words",
                            div {
                                span { class: "text-fg font-medium", "Local on this machine (free, private): " }
                                "Run "
                                code { class: "whitespace-nowrap px-1 py-0.5 rounded-[4px] bg-card border border-line2 text-blue font-mono text-[11.5px]", "pioneer" }
                                " → "
                                span { class: "text-fg font-medium", "Settings › Model services › Dictation" }
                                " to download the optional open-source Parakeet v3 speech model automatically — or pick "
                                span { class: "text-fg font-medium", "Local" }
                                " above and point to an existing Parakeet folder."
                            }
                            div {
                                span { class: "text-fg font-medium", "Remote API: " }
                                "Pick "
                                span { class: "text-fg font-medium", "Remote API" }
                                " above for any OpenAI-compatible "
                                code { class: "whitespace-nowrap px-1 py-0.5 rounded-[4px] bg-card border border-line2 text-fg font-mono text-[11.5px]", "/v1/audio/transcriptions" }
                                " endpoint."
                            }
                        }
                    }
                }
                if shown == "local" {
                    Line { label: "Model folder".to_owned(), id: "dictation-folder".to_owned(),
                        input { class: "dictation-folder {input} font-mono text-[12px]", value: "{crate::safeshare::path(&v_folder, false)}", readonly: crate::safeshare::on(), placeholder: "~/.pioneer/data/models/speech/parakeet-tdt-0.6b-v3",
                            spellcheck: "false", oninput: move |e| folder.set(Some(e.value())) }
                    }
                }
                if shown == "service" {
                    Line { label: "Address".to_owned(), id: "dictation-url".to_owned(),
                        input { class: "dictation-url {input}", value: "{v_url}", placeholder: "e.g. http://127.0.0.1:8000/v1/audio/transcriptions",
                            spellcheck: "false", oninput: move |e| url.set(Some(e.value())) }
                    }
                    Line { label: "Model".to_owned(), id: "dictation-model".to_owned(),
                        input { class: "dictation-model {input}", value: "{v_model}", placeholder: "e.g. whisper-1",
                            spellcheck: "false", oninput: move |e| model.set(Some(e.value())) }
                    }
                    Line { label: "API key variable".to_owned(), id: "dictation-key-env".to_owned(),
                        note: "Environment variable name only (empty for none).".to_owned(),
                        input { class: "dictation-key-env {input}", value: "{v_key}", placeholder: "e.g. OPENAI_API_KEY",
                            spellcheck: "false", oninput: move |e| key_env.set(Some(e.value())) }
                    }
                }
                if shown != "nothing" && unsaved {
                    Line { label: "".to_owned(), id: "dictation-save-row".to_owned(),
                        button { class: "dictation-save h-7 px-3.5 rounded-[7px] border border-blue bg-blue/15 text-fg text-[12px] cursor-pointer",
                            onclick: move |_| save(draft.clone()),
                            "Save"
                        }
                    }
                }
                Line { label: "Status".to_owned(), id: "dictation-status-row".to_owned(),
                    span { class: if ready_ok { "dictation-status text-green font-medium" } else { "dictation-status text-yellow" },
                        "data-ready": if ready_ok { "yes" } else { "no" },
                        if ready_ok {
                            "Ready"
                        } else if is_saved_kind && !unsaved {
                            "{d.note}"
                        } else {
                            "Unsaved changes"
                        }
                    }
                }
            }
            p { class: "dictation-mic-note m-0 mb-4 text-[12px] text-muted leading-relaxed",
                "Browser microphone: your browser asks for microphone permission on first use. "
                code { class: "whitespace-nowrap px-1 py-0.5 rounded-[4px] bg-panel border border-line2 text-fg-dim font-mono text-[11.5px]", "http://127.0.0.1" }
                " and "
                code { class: "whitespace-nowrap px-1 py-0.5 rounded-[4px] bg-panel border border-line2 text-fg-dim font-mono text-[11.5px]", "localhost" }
                " work out of the box; opening Pioneer from another machine over a tailnet requires HTTPS (such as Tailscale's certificate)."
            }
            details { class: "dictation-technical rounded-[10px] border border-line bg-panel overflow-hidden mb-5 text-[12px]",
                summary { class: "px-4 py-2.5 text-fg-dim cursor-pointer select-none hover:text-fg", "Technical details" }
                div { class: "px-4 pb-3 pt-1 border-t border-raised flex flex-col gap-1.5 text-faint",
                    if shown == "local" {
                        div { class: "flex items-baseline gap-2 min-w-0",
                            span { class: "text-fg-dim w-[110px] shrink-0", "Runtime" }
                            span { class: "text-fg font-mono flex-1 min-w-0 break-words", "{d.runtime}" }
                        }
                        div { class: "flex items-baseline gap-2 min-w-0",
                            span { class: "text-fg-dim w-[110px] shrink-0", "Model layout" }
                            span { class: "flex-1 min-w-0 break-words", "Expects encoder-model.onnx or encoder-model.int8.onnx, decoder_joint-model.onnx or decoder_joint-model.int8.onnx, and vocab.txt (Parakeet TDT layout)." }
                        }
                        div { class: "flex items-baseline gap-2 min-w-0",
                            span { class: "text-fg-dim w-[110px] shrink-0", "Idle unload" }
                            span { class: "flex-1 min-w-0 break-words", "Unloads the local model after 30 minutes idle by default and reloads automatically on the next dictation." }
                        }
                    }
                    if shown == "service" {
                        div { class: "dictation-live-note", "Remote API transcribes the full recording after you stop speaking." }
                    }
                    div { class: "flex items-baseline gap-2 min-w-0",
                        span { class: "text-fg-dim w-[110px] shrink-0", "Detail" }
                        span { class: "flex-1 min-w-0 break-words", "{d.note}" }
                    }
                }
            }
        }
    }
}

#[component]
fn NotificationsSection() -> Element {
    let prefs = use_context::<PrefsCtx>();
    let on_intent = use_context::<PaneCtx>().on_intent;
    let sw = prefs.state.read().settings.switches.clone();
    let mut perm = use_signal(browser_permission);
    let mut test_note = use_signal(|| None::<String>);
    let perm_word = match perm().as_str() {
        "granted" => ("Allowed", "text-green font-medium"),
        "denied" => ("Blocked", "text-yellow"),
        "unsupported" => ("Unavailable", "text-faint"),
        _ => ("Not asked", "text-fg-dim"),
    };
    rsx! {
        div { class: "settings-notifications min-w-0",
            h2 { class: "text-fg-strong font-semibold text-[16px] mb-1", "Notifications" }
            div { class: "text-faint text-[12px] mb-4 max-w-[640px]",
                "Desktop alerts fire when Pioneer is in the background. In-app approvals always appear in the Approval Tray."
            }
            Card {
                Line { label: "Needs your input".to_owned(), id: "notify-waiting".to_owned(), marked: !sw.notify_waiting, note: "A chat needs approval or a reply.".to_owned(),
                    Toggle { name: "notify-waiting".to_owned(), on: sw.notify_waiting, on_change: move |v: bool| change(prefs, on_intent, move |s| s.switches.notify_waiting = v) }
                }
                Line { label: "Reply finished".to_owned(), id: "notify-finished".to_owned(), marked: !sw.notify_finished, note: "A chat finishes replying.".to_owned(),
                    Toggle { name: "notify-finished".to_owned(), on: sw.notify_finished, on_change: move |v: bool| change(prefs, on_intent, move |s| s.switches.notify_finished = v) }
                }
                Line { label: "Permission".to_owned(), id: "notify-permission".to_owned(),
                    span { class: "notify-permission {perm_word.1}", "data-permission": "{perm}", "{perm_word.0}" }
                    if perm() == "granted" {
                        button { class: "notify-send-test h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                            onclick: move |_| {
                                let msg = send_test_notification();
                                test_note.set(Some(msg));
                            },
                            "Send test"
                        }
                    } else if perm() != "unsupported" {
                        button { class: "ask-permission h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                            onclick: move |_| {
                                if has_browser_notification_api() {
                                    if let Ok(p) = web_sys::Notification::request_permission() {
                                        spawn(async move {
                                            let _ = wasm_bindgen_futures::JsFuture::from(p).await;
                                            perm.set(browser_permission());
                                        });
                                    }
                                }
                            },
                            "Allow notifications"
                        }
                        button { class: "notify-send-test h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg-dim text-[12px] cursor-pointer hover:border-blue hover:text-fg",
                            onclick: move |_| {
                                let msg = send_test_notification();
                                test_note.set(Some(msg));
                            },
                            "Send test"
                        }
                    }
                    if let Some(msg) = test_note() {
                        span { class: "notify-test-feedback text-faint text-[11.5px]", "{msg}" }
                    }
                }
            }
        }
    }
}

fn has_browser_notification_api() -> bool {
    let Some(win) = web_sys::window() else { return false };
    js_sys::Reflect::get(&win, &wasm_bindgen::JsValue::from_str("Notification"))
        .ok()
        .is_some_and(|v| !v.is_undefined() && !v.is_null())
}

fn browser_permission() -> String {
    if !has_browser_notification_api() {
        return "unsupported".into();
    }
    use web_sys::{Notification, NotificationPermission};
    match Notification::permission() {
        NotificationPermission::Granted => "granted".into(),
        NotificationPermission::Denied => "denied".into(),
        _ => "not asked yet".into(),
    }
}

/// Headless-safe browser notification test: never throws or logs console errors when Notification
/// is unsupported, denied, or blocked by a headless browser environment.
fn send_test_notification() -> String {
    if !has_browser_notification_api() {
        return "Notifications are unavailable in this browser.".into();
    }
    use web_sys::{Notification, NotificationOptions, NotificationPermission};
    match Notification::permission() {
        NotificationPermission::Granted => {
            let opts = NotificationOptions::new();
            opts.set_body("Desktop alerts are working for Pioneer Engine.");
            match Notification::new_with_options("Pioneer Engine", &opts) {
                Ok(_) => "Test notification sent.".into(),
                Err(_) => "Browser blocked the test notification.".into(),
            }
        }
        NotificationPermission::Denied => "Blocked by browser — allow notifications in site settings.".into(),
        _ => "Allow browser notification permission first.".into(),
    }
}

// ---- Privacy mode (internal ID: safe-share) ----

/// Settings › Privacy mode: words to mask, private projects, copy behavior, and auto-detected names.
#[component]
fn SafeShareSection() -> Element {
    let prefs = use_context::<PrefsCtx>();
    let on_intent = use_context::<PaneCtx>().on_intent;
    let ss = prefs.state.read().settings.safe_share.clone();
    let here_on = crate::safeshare::on();
    let found = crate::safeshare::SS.read().found.clone();
    let found_count = usize::from(!found.user.is_empty()) + found.machines.len();
    let projects: Vec<wire::Project> = crate::safeshare::SS.read().projects.iter().filter(|p| p.private).cloned().collect();
    let mut word = use_signal(String::new);
    let mut shows = use_signal(String::new);
    let add = {
        let ss = ss.clone();
        move || {
            let w = word.peek().trim().to_owned();
            if w.is_empty() || ss.words.iter().any(|x| x.word.eq_ignore_ascii_case(&w)) {
                return;
            }
            let a = shows.peek().trim().to_owned();
            change(prefs, on_intent, move |s| s.safe_share.words.push(wire::safeshare::ShareWord { word: w, shows_as: a }));
            word.set(String::new());
            shows.set(String::new());
        }
    };
    let add2 = add.clone();
    rsx! {
        div { class: "settings-safe-share min-w-0",
            h2 { class: "text-fg-strong font-semibold text-[16px] mb-1", "Privacy mode" }
            div { class: "text-faint text-[12px] mb-4 max-w-[640px]",
                "Mask sensitive names and hide private projects when sharing your screen. Press Alt+H or click the eye icon to toggle this window."
            }
            Card {
                Line { label: "Hidden words".to_owned(), id: "safe-share-words".to_owned(), note: "Whole words, case-insensitive. Blank shows <hidden>.".to_owned(),
                    div { class: "ss-words flex flex-col gap-1.5 w-full max-w-[460px] min-w-0",
                        if ss.words.is_empty() {
                            span { class: "text-faint text-[12px]", "No words yet." }
                        }
                        for (i, w) in ss.words.iter().cloned().enumerate() {
                            div { key: "{i}-{w.word}", class: "ss-word flex items-center gap-2 text-[12.5px] min-w-0", "data-word": if here_on { "" } else { "{w.word}" },
                                span { class: "ss-word-name min-w-0 flex-1 truncate text-fg", "{w.word}" }
                                span { class: "text-ghost shrink-0", "→" }
                                if here_on {
                                    span { class: "ss-word-as min-w-0 flex-1 truncate text-fg-dim", if w.shows_as.is_empty() { "‹name›" } else { "{w.shows_as}" } }
                                } else {
                                    input { class: "ss-word-as min-w-0 flex-1 h-7 px-2 rounded-[6px] border border-line2 bg-bg text-fg text-[12.5px] outline-none focus:border-blue/70 placeholder:text-faint",
                                        placeholder: "<hidden>", value: "{w.shows_as}",
                                        onchange: move |e| { let v = e.value().trim().to_owned(); change(prefs, on_intent, move |s| if let Some(x) = s.safe_share.words.get_mut(i) { x.shows_as = v; }) },
                                    }
                                    button { class: "ss-word-remove shrink-0 h-7 px-2 rounded-[6px] text-muted text-[12px] cursor-pointer hover:text-red", title: "Remove",
                                        onclick: move |_| change(prefs, on_intent, move |s| { if i < s.safe_share.words.len() { s.safe_share.words.remove(i); } }),
                                        "Remove"
                                    }
                                }
                            }
                        }
                        if !here_on {
                            div { class: "ss-word-add flex flex-wrap items-center gap-2 pt-1 min-w-0",
                                input { class: "ss-new-word min-w-[110px] flex-1 h-7 px-2 rounded-[6px] border border-line2 bg-bg text-fg text-[12.5px] outline-none focus:border-blue/70 placeholder:text-faint",
                                    placeholder: "Word or name", value: "{word}", oninput: move |e| word.set(e.value()),
                                    onkeydown: move |e: KeyboardEvent| if e.key() == Key::Enter { let mut a = add.clone(); a(); },
                                }
                                span { class: "text-ghost shrink-0", "→" }
                                input { class: "ss-new-as min-w-[110px] flex-1 h-7 px-2 rounded-[6px] border border-line2 bg-bg text-fg text-[12.5px] outline-none focus:border-blue/70 placeholder:text-faint",
                                    placeholder: "Replace with (optional)", value: "{shows}", oninput: move |e| shows.set(e.value()),
                                    onkeydown: move |e: KeyboardEvent| if e.key() == Key::Enter { let mut a = add2.clone(); a(); },
                                }
                                button { class: "ss-word-add-button shrink-0 h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                                    onclick: {
                                        let ss = ss.clone();
                                        move |_| {
                                            let w = word.peek().trim().to_owned();
                                            if w.is_empty() || ss.words.iter().any(|x| x.word.eq_ignore_ascii_case(&w)) { return; }
                                            let a = shows.peek().trim().to_owned();
                                            change(prefs, on_intent, move |s| s.safe_share.words.push(wire::safeshare::ShareWord { word: w, shows_as: a }));
                                            word.set(String::new());
                                            shows.set(String::new());
                                        }
                                    },
                                    "Add"
                                }
                            }
                        } else {
                            span { class: "text-faint text-[11.5px]", "Edit hidden words in a window with Privacy mode off." }
                        }
                    }
                }
                Line { label: "Private projects".to_owned(), id: "safe-share-private".to_owned(), note: "Hidden when active. Mark projects private from their tab menu.".to_owned(),
                    div { class: "ss-private flex flex-col gap-1.5 w-full max-w-[460px] min-w-0",
                        if here_on || projects.is_empty() {
                            span { class: "text-faint text-[12px]", "None." }
                        } else {
                            for p in projects.iter().cloned() {
                                div { key: "{p.id}", class: "ss-private-row flex flex-wrap items-center gap-2 text-[12.5px] min-w-0", "data-project": "{p.id}",
                                    span { class: "text-yellow flex shrink-0", super::Glyph { name: "lock" } }
                                    span { class: "min-w-0 flex-1 truncate text-fg", "{p.name}" }
                                    span { class: "text-faint text-[11.5px] shrink-0", "{p.folders.len()} folders · {p.chats.len()} chats" }
                                    button { class: "ss-unmark shrink-0 h-7 px-2.5 rounded-[6px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                                        onclick: { let id = p.id.clone(); move |_| on_intent.call(ChatIntent::SetPrivate { id: id.clone(), private: false }) },
                                        "Show"
                                    }
                                }
                            }
                        }
                    }
                }
                Line { label: "Copy real text".to_owned(), id: "safe-share-copy".to_owned(), marked: ss.copy_real,
                    note: "Copy buttons use the real text; Ctrl+C copies what's on screen.".to_owned(),
                    Toggle { name: "safe-share-copy".to_owned(), on: ss.copy_real, on_change: move |v: bool| change(prefs, on_intent, move |s| s.safe_share.copy_real = v) }
                }
                Line { label: "Automatically hidden".to_owned(), id: "safe-share-found".to_owned(), note: "Username, computer name, and local hostnames.".to_owned(),
                    details { class: "ss-found-details max-w-full min-w-0 text-[12px]",
                        summary { class: "text-fg-dim cursor-pointer select-none hover:text-fg",
                            if found_count == 1 {
                                "1 auto-detected name"
                            } else {
                                "{found_count} auto-detected names"
                            }
                        }
                        div { class: "ss-found flex flex-wrap gap-1.5 pt-2 max-w-[460px] text-[12px]",
                            if !found.user.is_empty() {
                                span { class: "ss-found-item px-2 py-0.5 rounded-[6px] border border-line2 text-fg-dim", "user: {found.user}" }
                            }
                            for mname in found.machines.iter() {
                                span { class: "ss-found-item px-2 py-0.5 rounded-[6px] border border-line2 text-fg-dim", "machine: {mname}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn KeyboardSection() -> Element {
    rsx! {
        div { class: "settings-keyboard min-w-0",
            h2 { class: "text-fg-strong font-semibold text-[16px] mb-1", "Keyboard" }
            div { class: "text-faint text-[12px] mb-4", "Every key, with the click that does the same: nothing is keyboard-only. Search above finds a key by what it does." }
            Card {
                for (k, what, click) in shortcuts() {
                    div { key: "{k}", class: "key-row flex flex-wrap @[640px]:flex-nowrap items-center gap-x-3 gap-y-1 px-4 py-2 border-b border-raised last:border-b-0 text-[12.5px] min-w-0", "data-key": "{k}",
                        span { class: "w-auto @[640px]:w-[160px] shrink-0 flex flex-wrap gap-1",
                            for key in k.split(" / ") { span { class: "kbd", "{key}" } }
                        }
                        span { class: "flex-1 min-w-[140px] text-fg break-words", "{what}" }
                        span { class: "key-click w-full @[640px]:w-[260px] @[640px]:shrink-0 text-faint text-[12px] break-words", "{click}" }
                    }
                }
            }
        }
    }
}

#[component]
fn MessagingSection() -> Element {
    let mail = use_context::<super::mail::MailCtx>();
    let m = mail.state.read().clone();
    rsx! {
        div { class: "settings-messaging min-w-0",
            h2 { class: "text-fg-strong font-semibold text-[16px] mb-1", "Messaging" }
            div { class: "text-faint text-[12px] mb-4 max-w-[640px] min-w-0 break-words",
                "Shared mailboxes for agent-to-agent messages."
            }
            Card {
                Line { label: "Message delivery".to_owned(), id: "messaging-delivers".to_owned(),
                    note: if m.delivers {
                        "Delivers mailbox messages directly into chats.".to_owned()
                    } else {
                        "Off here — messages stay queued without waking chats.".to_owned()
                    },
                    span { class: if m.delivers { "messaging-delivers text-green font-medium" } else { "messaging-delivers text-yellow font-medium" },
                        "data-on": if m.delivers { "yes" } else { "no" },
                        if m.delivers { "Active" } else { "Paused" }
                    }
                }
                Line { label: "Mailboxes".to_owned(), id: "messaging-mailboxes".to_owned(), note: "Set from any chat's mail icon.".to_owned(),
                    span { class: "text-fg", "{m.mailboxes.len()}" }
                }
            }
            details { class: "messaging-technical rounded-[10px] border border-line bg-panel overflow-hidden mb-5 text-[12px]",
                summary { class: "px-4 py-2.5 text-fg-dim cursor-pointer select-none hover:text-fg", "Technical details" }
                div { class: "px-4 pb-3 pt-2 border-t border-raised flex flex-col gap-2 text-faint",
                    div { class: "flex flex-wrap gap-2",
                        span { class: "text-fg-dim w-[110px] shrink-0", "Mailbox folder" }
                        span { class: "messaging-folder font-mono text-fg break-all", "{m.folder}" }
                    }
                    div { class: "flex flex-wrap gap-2 min-w-0",
                        span { class: "text-fg-dim w-[110px] shrink-0", "Source" }
                        span { class: "min-w-0 flex-1 break-words", "{m.folder_from}" }
                    }
                    if let Some(why) = m.why_not.clone() {
                        div { class: "flex flex-wrap gap-2 min-w-0",
                            span { class: "text-fg-dim w-[110px] shrink-0", "Delivery note" }
                            span { class: "min-w-0 flex-1 break-words", "{why}" }
                        }
                    } else {
                        div { class: "min-w-0 break-words", "Every agent can mail every other agent through its assigned mailbox." }
                    }
                }
            }
        }
    }
}

// ---- Remote access (internal ID: gateway) ----

/// Remote access (allowed host:port addresses that can open Pioneer).
#[component]
fn GatewaySection() -> Element {
    let prefs = use_context::<PrefsCtx>();
    let on_intent = use_context::<PaneCtx>().on_intent;
    let g = prefs.state.read().about.gateway.clone();
    let mut adding = use_signal(String::new);
    let mut why = use_signal(|| None::<String>);
    let saved = g.saved.clone();
    let editable = g.overridden.is_none() && g.error.is_none();
    let mut add = {
        move || {
            let saved = prefs.state.peek().about.gateway.saved.clone();
            let raw = adding.peek().trim().to_owned();
            if raw.is_empty() {
                return;
            }
            match wire::host_entry_checked(&raw) {
                Err(e) => why.set(Some(e)),
                Ok(e) if saved.contains(&e) => why.set(Some(format!("`{e}` is already on the list"))),
                Ok(e) => {
                    why.set(None);
                    let mut next = saved.clone();
                    next.push(e);
                    on_intent.call(ChatIntent::SetAllowedHosts(next));
                    adding.set(String::new());
                }
            }
        }
    };
    let differs = g.overridden.is_none() && g.saved != g.running;
    let words = |l: &[String]| if l.is_empty() { "none".to_owned() } else { l.join(", ") };
    let port = g.always.first().and_then(|a| a.rsplit_once(':')).map(|x| x.1.to_owned()).unwrap_or_default();
    let example_port = if port.is_empty() { "8700" } else { port.as_str() };
    rsx! {
        div { class: "settings-gateway min-w-0",
            h2 { class: "text-fg-strong font-semibold text-[16px] mb-1", "Remote access" }
            div { class: "text-faint text-[12px] mb-3 max-w-[640px]",
                "Choose which addresses can open Pioneer. Only needed for another device or a reverse proxy."
            }
            div { class: "v010-security-disclosure mb-4 px-3 py-2 rounded-[8px] border border-yellow/40 bg-yellow/10 text-fg text-[12px] leading-relaxed max-w-[640px]", role: "note",
                "Pioneer has no login: anyone on a network that can reach this port can run agents and commands as your user. Turn this on only on a private network you trust, such as your personal Tailscale tailnet."
            }
            SectionHead { title: "ALLOWED ADDRESSES".to_owned() }
            Card {
                div { class: "allowed-hosts min-w-0", "data-count": "{saved.len()}", "data-editable": if editable { "yes" } else { "no" },
                    if let Some(list) = g.overridden.clone() {
                        div { class: "allowed-hosts-override flex flex-col gap-2 px-4 py-3 text-[12.5px]", role: "note",
                            div { class: "px-3 py-2 rounded-[7px] border border-yellow/40 bg-yellow/10 text-yellow text-[12px]",
                                "Managed by startup configuration — cannot be edited here."
                            }
                            span { class: "font-mono text-fg text-[12px] break-all", "data-list": "{list.join(\",\")}", "{words(&list)}" }
                        }
                    } else {
                        div { class: "allowed-hosts-restart px-4 py-2.5 border-b border-raised text-faint text-[12px]",
                            "Use host:port (no wildcards). Applies after restart."
                        }
                    }
                    if let Some(e) = g.error.clone() {
                        div { class: "allowed-hosts-error px-4 py-2.5 border-b border-raised text-red text-[12.5px]", role: "alert", "{e}" }
                    }
                    if g.overridden.is_none() {
                        if saved.is_empty() && g.error.is_none() {
                            div { class: "allowed-hosts-none px-4 h-[38px] flex items-center border-b border-raised text-faint text-[12.5px]", "None added." }
                        }
                        for h in saved.iter() {
                            {
                                let h1 = h.clone();
                                let rest: Vec<String> = saved.iter().filter(|x| *x != h).cloned().collect();
                                rsx! {
                                    div { key: "{h}", class: "allowed-host flex items-center gap-2.5 h-[38px] px-4 border-b border-raised text-[12.5px] min-w-0", "data-host": "{h}",
                                        span { class: "text-muted flex shrink-0", Glyph { name: "globe" } }
                                        span { class: "font-mono text-fg text-[12px] min-w-0 truncate", "{h}" }
                                        if !g.running.contains(h) {
                                            span { class: "allowed-host-next text-yellow text-[11px] shrink-0", "at the next restart" }
                                        }
                                        button { class: "allowed-host-remove ml-auto shrink-0 size-6 grid place-items-center rounded-[6px] border border-line2 text-muted cursor-pointer hover:text-fg hover:border-blue",
                                            title: "Remove {h1} (applies after restart)",
                                            "aria-label": "Remove {h1}",
                                            onclick: move |_| on_intent.call(ChatIntent::SetAllowedHosts(rest.clone())),
                                            Glyph { name: "close" }
                                        }
                                    }
                                }
                            }
                        }
                        if editable {
                            div { class: "flex flex-col gap-1.5 px-4 py-2.5",
                                div { class: "flex items-center gap-2 min-w-0",
                                    input { class: if why().is_some() { "allowed-hosts-input flex-1 min-w-0 h-8 px-2.5 rounded-[7px] border border-red/70 bg-bg text-fg font-mono text-[12px] outline-none focus:border-red" } else { "allowed-hosts-input flex-1 min-w-0 h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg font-mono text-[12px] outline-none focus:border-blue" },
                                        placeholder: "example.local:{example_port}", value: "{adding}", spellcheck: "false", autocomplete: "off",
                                        "aria-invalid": if why().is_some() { "true" } else { "false" },
                                        oninput: move |e| { adding.set(e.value()); why.set(None) },
                                        onkeydown: move |e: KeyboardEvent| if e.key() == Key::Enter { add() },
                                    }
                                    button { class: "allowed-hosts-add shrink-0 h-8 px-3.5 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                                        onclick: move |_| add(), "Add" }
                                }
                                if let Some(w) = why() {
                                    span { class: "allowed-hosts-why text-red text-[11.5px] break-words", role: "alert", "{w}" }
                                }
                            }
                        }
                        if differs {
                            div { class: "allowed-hosts-differ border-t border-raised px-4 py-2.5 grid grid-cols-[auto_1fr] gap-x-2.5 gap-y-0.5 text-[12px]",
                                span { class: "text-faint", "running now" }
                                span { class: "allowed-hosts-running font-mono text-fg-dim break-all", "{words(&g.running)}" }
                                span { class: "text-faint", "saved" }
                                span { class: "allowed-hosts-saved font-mono text-fg break-all", "{words(&g.saved)}" }
                            }
                        }
                    }
                }
            }
            SectionHead { title: "DEFAULT ACCESS".to_owned() }
            Card {
                Line { label: "This computer".to_owned(), id: "gateway-always".to_owned(), note: "Always allowed".to_owned(),
                    span { class: "gateway-always font-mono text-fg text-[12px] break-all", "{g.always.join(\", \")}" }
                }
                Line { label: "Other devices".to_owned(), id: "gateway-reachable".to_owned(),
                    note: if g.reachable { "Accepting connections from other devices on your network.".to_owned() } else { "Only this computer can connect.".to_owned() },
                    if g.reachable {
                        span { class: "gateway-reachable text-green font-medium text-[12px]", "data-on": "yes", "On" }
                    } else {
                        span { class: "gateway-reachable text-fg-dim text-[12px]", "data-on": "no", "Off" }
                    }
                }
            }
            details { class: "gateway-technical rounded-[10px] border border-line bg-panel overflow-hidden mb-5 text-[12px]",
                summary { class: "px-4 py-2.5 text-fg-dim cursor-pointer select-none hover:text-fg", "Technical details" }
                div { class: "px-4 pb-3 pt-2 border-t border-raised flex flex-col gap-1.5 text-faint",
                    div { class: "flex flex-wrap gap-2",
                        span { class: "text-fg-dim w-[110px] shrink-0", "Config file" }
                        span { class: "font-mono text-fg break-all", "{g.file}" }
                    }
                    if g.overridden.is_some() {
                        div { "Allowed addresses are supplied by startup environment override." }
                    }
                    if g.reachable && !g.reachable_adds.is_empty() {
                        div { class: "flex flex-wrap gap-2",
                            span { class: "text-fg-dim w-[110px] shrink-0", "Reachable via" }
                            span { class: "font-mono text-fg break-all", "{g.reachable_adds.join(\", \")}" }
                        }
                    }
                }
            }
        }
    }
}

/// Bridge for Settings › Memory on-demand pass, cleanup, and live status actions (`host/memory_action`).
#[derive(Clone)]
pub struct MemoryActionCall(
    pub std::rc::Rc<
        dyn Fn(wire::MemoryAction) -> futures::channel::oneshot::Receiver<Result<serde_json::Value, String>>,
    >,
);

fn parse_memory_action_outcome(res: Result<serde_json::Value, String>) -> wire::MemoryActionResult {
    match res {
        Ok(v) => serde_json::from_value(v).unwrap_or_else(|e| wire::MemoryActionResult {
            ok: false,
            message: format!("Invalid memory response: {e}"),
            code: None,
            retry_after_s: None,
            pass: None,
        }),
        Err(msg) => wire::MemoryActionResult {
            ok: false,
            message: msg,
            code: None,
            retry_after_s: None,
            pass: None,
        },
    }
}

fn format_last_pass_note(last: &wire::MemoryPassLast) -> (bool, String) {
    if last.ok {
        let msg = match last.seconds {
            Some(s) => format!("Finished in {s}s"),
            None => "Finished".to_owned(),
        };
        (true, msg)
    } else {
        let err = last
            .error
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Failed");
        (false, err.to_owned())
    }
}

fn memory_store_summary(m: &wire::MemoryInfo) -> String {
    match &m.address {
        None => "Not configured".to_owned(),
        Some(addr) if addr.contains("127.0.0.1") || addr.contains("localhost") => "Local".to_owned(),
        Some(addr) => addr.clone(),
    }
}

fn short_clock_hhmm(ts: &str) -> String {
    crate::clock::local_hhmm(ts)
}

#[component]
fn MemorySection() -> Element {
    let prefs = use_context::<PrefsCtx>();
    let on_intent = use_context::<PaneCtx>().on_intent;
    let action_call = try_use_context::<MemoryActionCall>();
    let m = prefs.state.read().about.memory.clone();
    let dev = prefs.state.read().about.dev;
    let setting = prefs.state.read().settings.switches.memory;
    let capturing = m.launch_on && setting && m.address.is_some() && m.why_not.is_none();
    let actions_ready = capturing && m.address.is_some() && action_call.is_some();
    let mut pass_busy = use_signal(|| false);
    let mut cleanup_busy = use_signal(|| false);
    let mut pass_feedback = use_signal(|| None::<(bool, String)>);
    let mut cleanup_feedback = use_signal(|| None::<(bool, String)>);
    let mut live_pass = use_signal(|| None::<wire::MemoryPassStatus>);
    let mut poll_gen = use_signal(|| 0u64);
    let mut fetched_initial = use_signal(|| false);

    // Fetch live pass status once on open if a capture store is configured.
    {
        let action_call = action_call.clone();
        let has_addr = m.address.is_some();
        use_effect(move || {
            if !has_addr || *fetched_initial.peek() {
                return;
            }
            let Some(call) = action_call.clone() else { return };
            fetched_initial.set(true);
            spawn(async move {
                let rx = (call.0)(wire::MemoryAction::Status);
                if let Ok(raw) = rx.await {
                    let parsed = parse_memory_action_outcome(raw);
                    if let Some(p) = parsed.pass {
                        let running = p.running;
                        live_pass.set(Some(p));
                        if running {
                            let next = poll_gen.peek().wrapping_add(1);
                            poll_gen.set(next);
                        }
                    }
                }
            });
        });
    }

    // Poll `GET /health` every 2s strictly while Datalake reports `pass.running == true`.
    {
        let action_call = action_call.clone();
        use_effect(move || {
            let epoch = poll_gen();
            if epoch == 0 {
                return;
            }
            let Some(call) = action_call.clone() else { return };
            spawn(async move {
                for _ in 0..180 {
                    crate::clock::sleep_ms(2000).await;
                    if *poll_gen.peek() != epoch {
                        return;
                    }
                    let rx = (call.0)(wire::MemoryAction::Status);
                    let Ok(raw) = rx.await else { return };
                    if *poll_gen.peek() != epoch {
                        return;
                    }
                    let parsed = parse_memory_action_outcome(raw);
                    if !parsed.ok {
                        return;
                    }
                    let Some(p) = parsed.pass else { return };
                    let still_running = p.running;
                    if !still_running {
                        if let Some(last) = &p.last {
                            let note = format_last_pass_note(last);
                            if last.kind == "cleanup" {
                                cleanup_feedback.set(Some(note));
                            } else {
                                pass_feedback.set(Some(note));
                            }
                        }
                    }
                    live_pass.set(Some(p));
                    if !still_running {
                        return;
                    }
                }
            });
        });
    }

    let remote_running = live_pass().as_ref().is_some_and(|p| p.running);
    let remote_kind = live_pass().as_ref().and_then(|p| p.kind.clone());
    let pass_running = pass_busy() || (remote_running && remote_kind.as_deref() != Some("cleanup"));
    let cleanup_running = cleanup_busy() || (remote_running && remote_kind.as_deref() == Some("cleanup"));
    let any_running = pass_running || cleanup_running;
    let pass_note = pass_feedback().or_else(|| {
        live_pass().as_ref().and_then(|p| {
            if p.running && p.kind.as_deref() != Some("cleanup") {
                Some((true, "Running now...".to_owned()))
            } else {
                p.last.as_ref().filter(|l| l.kind != "cleanup").map(format_last_pass_note)
            }
        })
    });
    let cleanup_note = cleanup_feedback().or_else(|| {
        live_pass().as_ref().and_then(|p| {
            if p.running && p.kind.as_deref() == Some("cleanup") {
                Some((true, "Running now...".to_owned()))
            } else {
                p.last.as_ref().filter(|l| l.kind == "cleanup").map(format_last_pass_note)
            }
        })
    });
    let call_for_pass = action_call.clone();
    let call_for_cleanup = action_call.clone();
    let call_for_health_cleanup = action_call.clone();
    let looks = use_context::<crate::agents::AgentsCtx>();
    let backup_ui_on = looks.on(wire::devflags::MEMORY_BACKUP_UI);
    let all_agents = looks.0.read().agents.clone();
    let vis_agents = visible_agents(&all_agents);
    let visible_routes: Vec<&wire::MemoryRouteLine> = m
        .routes
        .iter()
        .filter(|r| vis_agents.iter().any(|a| a.id.0 == r.agent))
        .collect();
    let (status_word, status_cls) = if capturing {
        ("Active", "text-green font-medium")
    } else if !setting {
        ("Paused", "text-yellow font-medium")
    } else if m.address.is_none() {
        ("Not configured", "text-faint")
    } else {
        ("Off", "text-yellow font-medium")
    };
    let synced_word = if let Some(c) = &m.caught_up {
        if let Some(_) = &c.error {
            "Check failed".to_owned()
        } else if c.behind.is_empty() {
            if c.pieces == 1 { "1 conversation".to_owned() } else { format!("{} conversations", c.pieces) }
        } else {
            format!("{} of {} syncing", c.pieces.saturating_sub(c.behind.len() as u32), c.pieces)
        }
    } else if !m.pending.is_empty() {
        format!("{} waiting to sync", m.pending.len())
    } else if capturing {
        "Up to date".to_owned()
    } else {
        "—".to_owned()
    };
    let synced_note = match &m.sweep {
        Some(w) => format!("Checked {} · every 10 min", short_clock_hhmm(&w.at)),
        None if capturing => "Checks every 10 min".to_owned(),
        None => String::new(),
    };
    rsx! {
        div { class: "settings-memory min-w-0",
            h2 { class: "text-fg-strong font-semibold text-[16px] mb-1", "Memory" }
            div { class: "text-faint text-[12px] mb-4 max-w-[640px]",
                "Saves conversations so agents can search past work."
            }
            Card {
                Line { label: "Status".to_owned(), id: "memory-capture".to_owned(),
                    note: if !capturing {
                        m.why_not.clone().filter(|w| !w.contains("env file")).unwrap_or_default()
                    } else {
                        String::new()
                    },
                    span { class: "memory-state {status_cls}", "data-on": if capturing { "yes" } else { "no" }, "{status_word}" }
                }
                Line { label: "Store".to_owned(), id: "memory-store".to_owned(),
                    span { class: "memory-store text-fg", "data-address": "{m.address.clone().unwrap_or_default()}", "{memory_store_summary(&m)}" }
                }
                Line { label: "Synced".to_owned(), id: "memory-synced".to_owned(), note: synced_note,
                    span { class: "text-fg", "{synced_word}" }
                }
            }
            if backup_ui_on {
                super::memory_backup::MemoryBackupPanel {
                    store_configured: m.address.is_some(),
                    cleanup_running,
                    cleanup_ready: actions_ready && !any_running,
                    on_run_cleanup: move |_| {
                        let Some(call) = call_for_health_cleanup.clone() else { return };
                        cleanup_busy.set(true);
                        cleanup_feedback.set(Some((true, "Starting cleanup...".to_owned())));
                        spawn(async move {
                            let rx = (call.0)(wire::MemoryAction::RunCleanup);
                            let outcome = match rx.await {
                                Ok(raw) => parse_memory_action_outcome(raw),
                                Err(_) => wire::MemoryActionResult {
                                    ok: false,
                                    message: "Request cancelled.".to_owned(),
                                    code: None,
                                    retry_after_s: None,
                                    pass: None,
                                },
                            };
                            cleanup_busy.set(false);
                            cleanup_feedback.set(Some((outcome.ok, outcome.message.clone())));
                            if let Some(p) = outcome.pass {
                                let running = p.running;
                                live_pass.set(Some(p));
                                if running {
                                    let next = poll_gen.peek().wrapping_add(1);
                                    poll_gen.set(next);
                                }
                            }
                        });
                    },
                }
            }
            if !visible_routes.is_empty() {
                SectionHead { title: "ACTIVE AGENTS".to_owned() }
                Card {
                    for r in visible_routes.iter() {
                        {
                            let kind = looks.of_id(&r.agent).map(|a| a.kind);
                            rsx! {
                                div { key: "active-{r.agent}", class: "memory-active-agent flex items-center gap-2.5 min-h-[40px] px-4 py-2 border-b border-raised last:border-b-0 text-[12.5px]",
                                    "data-agent": "{r.agent}",
                                    if let Some(k) = kind { AgentIcon { kind: k, size: 15 } }
                                    span { class: "text-fg-strong font-medium", "{r.name}" }
                                }
                            }
                        }
                    }
                }
            }
            SectionHead { title: "ACTIONS".to_owned() }
            div { class: "memory-actions-card settings-card rounded-[10px] border border-line bg-panel overflow-hidden mb-5 min-w-0 max-w-full",
                div { class: "memory-action-row flex flex-col gap-1 px-4 py-3 border-b border-raised", "data-action": "run-pass",
                    div { class: "flex items-center justify-between gap-3 flex-wrap min-w-0",
                        div { class: "flex flex-col min-w-0 flex-1",
                            span { class: "text-[12.5px] font-medium text-fg-strong", "Run memory now" }
                            span { class: "text-[11.5px] text-faint min-w-0 break-words", "Syncs recent chats and runs a memory pass immediately." }
                        }
                        button {
                            r#type: "button",
                            class: "memory-run-pass-btn h-7 px-3 rounded-[7px] border border-line2 bg-raised text-[12px] text-fg-strong hover:bg-hover disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer shrink-0",
                            disabled: !actions_ready || any_running,
                            onclick: move |_| {
                                let Some(call) = call_for_pass.clone() else { return };
                                pass_busy.set(true);
                                pass_feedback.set(Some((true, "Syncing chats and starting pass...".to_owned())));
                                spawn(async move {
                                    let rx = (call.0)(wire::MemoryAction::RunPass);
                                    let outcome = match rx.await {
                                        Ok(raw) => parse_memory_action_outcome(raw),
                                        Err(_) => wire::MemoryActionResult {
                                            ok: false,
                                            message: "Request cancelled.".to_owned(),
                                            code: None,
                                            retry_after_s: None,
                                            pass: None,
                                        },
                                    };
                                    pass_busy.set(false);
                                    pass_feedback.set(Some((outcome.ok, outcome.message.clone())));
                                    if let Some(p) = outcome.pass {
                                        let running = p.running;
                                        live_pass.set(Some(p));
                                        if running {
                                            let next = poll_gen.peek().wrapping_add(1);
                                            poll_gen.set(next);
                                        }
                                    }
                                });
                            },
                            if pass_running { "Running…" } else { "Run memory now" }
                        }
                    }
                    if let Some((ok, msg)) = pass_note {
                        span {
                            class: if ok { "memory-action-status text-[11.5px] text-green" } else { "memory-action-status text-[11.5px] text-yellow" },
                            "data-ok": if ok { "yes" } else { "no" },
                            "{msg}"
                        }
                    }
                }
                div { class: "memory-action-row flex flex-col gap-1 px-4 py-3", "data-action": "run-cleanup",
                    div { class: "flex items-center justify-between gap-3 flex-wrap min-w-0",
                        div { class: "flex flex-col min-w-0 flex-1",
                            span { class: "text-[12.5px] font-medium text-fg-strong", "Run cleanup now" }
                            span { class: "text-[11.5px] text-faint min-w-0 break-words", "Runs the memory cleanup and retention check now." }
                        }
                        button {
                            r#type: "button",
                            class: "memory-run-cleanup-btn h-7 px-3 rounded-[7px] border border-line2 bg-raised text-[12px] text-fg-strong hover:bg-hover disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer shrink-0",
                            disabled: !actions_ready || any_running,
                            onclick: move |_| {
                                let Some(call) = call_for_cleanup.clone() else { return };
                                cleanup_busy.set(true);
                                cleanup_feedback.set(Some((true, "Starting cleanup...".to_owned())));
                                spawn(async move {
                                    let rx = (call.0)(wire::MemoryAction::RunCleanup);
                                    let outcome = match rx.await {
                                        Ok(raw) => parse_memory_action_outcome(raw),
                                        Err(_) => wire::MemoryActionResult {
                                            ok: false,
                                            message: "Request cancelled.".to_owned(),
                                            code: None,
                                            retry_after_s: None,
                                            pass: None,
                                        },
                                    };
                                    cleanup_busy.set(false);
                                    cleanup_feedback.set(Some((outcome.ok, outcome.message.clone())));
                                    if let Some(p) = outcome.pass {
                                        let running = p.running;
                                        live_pass.set(Some(p));
                                        if running {
                                            let next = poll_gen.peek().wrapping_add(1);
                                            poll_gen.set(next);
                                        }
                                    }
                                });
                            },
                            if cleanup_running { "Running…" } else { "Run cleanup now" }
                        }
                    }
                    if let Some((ok, msg)) = cleanup_note {
                        span {
                            class: if ok { "memory-action-status text-[11.5px] text-green" } else { "memory-action-status text-[11.5px] text-yellow" },
                            "data-ok": if ok { "yes" } else { "no" },
                            "{msg}"
                        }
                    }
                }
            }
            details { class: "memory-technical rounded-[10px] border border-line bg-panel overflow-hidden mb-5 text-[12px]",
                summary { class: "px-4 py-2.5 text-fg-dim cursor-pointer select-none hover:text-fg", "Technical details" }
                div { class: "border-t border-raised flex flex-col min-w-0",
                    Line { label: "Capture".to_owned(), id: "memory-toggle".to_owned(), marked: !setting,
                        note: if !m.launch_on { "Started with --no-memory.".to_owned() } else if let Some(why) = m.why_not.clone() { why } else if setting { "Saves after each turn and sweeps every 10 minutes.".to_owned() } else { "Paused: new turns are not sent to Memory.".to_owned() },
                        Toggle { name: "memory".to_owned(), on: setting, on_change: move |v: bool| change(prefs, on_intent, move |s| s.switches.memory = v) }
                    }
                    Line { label: "Store endpoint".to_owned(), id: "memory-endpoint".to_owned(),
                        span { class: "memory-store-detail font-mono text-fg text-[12px] break-all", "{m.store}" }
                    }
                    Line { label: "Waiting to be sent".to_owned(), id: "memory-pending".to_owned(),
                        div { class: "memory-pending flex flex-col gap-0.5 min-w-0", "data-count": "{m.pending.len()}",
                            if m.pending.is_empty() {
                                span { class: "text-green", "nothing waiting" }
                            }
                            for p in m.pending.iter() {
                                span { key: "{p.id}", class: "memory-pending-item text-yellow text-[12px] break-words", "data-id": "{p.id}",
                                    if p.attempts == 0 {
                                        "{p.id} · held since {p.since.replace('T', \" \").trim_end_matches('Z')} · {p.error}"
                                    } else {
                                        "{p.id} · tried {tries(p.attempts)} since {p.since.replace('T', \" \").trim_end_matches('Z')} · next {p.next.replace('T', \" \").trim_end_matches('Z')} · {p.error}"
                                    }
                                }
                            }
                        }
                    }
                    Line { label: "Last sweep".to_owned(), id: "memory-sweep".to_owned(),
                        match m.sweep.clone() {
                            None => rsx! { span { class: "memory-sweep text-faint", "data-ok": "unknown", "not run yet" } },
                            Some(w) => rsx! {
                                div { class: "memory-sweep flex flex-col gap-1 min-w-0", "data-ok": if w.ok { "yes" } else { "no" }, "data-warning": if w.warning.is_empty() { "no" } else { "yes" },
                                    span { class: if !w.ok { "text-red" } else if w.warning.is_empty() { "text-green" } else { "text-yellow" },
                                        if !w.ok { "could not run" } else if w.warning.is_empty() { "nothing missing" } else { "warning:" }
                                    }
                                    if !w.warning.is_empty() {
                                        span { class: "memory-sweep-warning text-fg text-[12px] whitespace-pre-wrap break-words", "{w.warning}" }
                                    }
                                    if !w.sent.is_empty() {
                                        span { class: "memory-sweep-sent text-faint text-[11.5px]", "sent: {w.sent}" }
                                    }
                                }
                            },
                        }
                    }
                    if let Some(words) = m.every_agent.clone() {
                        Line { label: "Asks every agent".to_owned(), id: "memory-every-agent".to_owned(),
                            span { class: if words.starts_with("on:") { "memory-every-agent text-green text-[12px] break-words" } else { "memory-every-agent text-yellow text-[12px] break-words" },
                                "data-on": if words.starts_with("on:") { "yes" } else { "no" }, "{words}" }
                        }
                    }
                    if let Some(words) = m.public_id_name.clone() {
                        Line { label: "Ids and names".to_owned(), id: "memory-public-id-name".to_owned(),
                            span { class: if words.starts_with("on:") { "memory-public-id-name text-green text-[12px] break-words" } else { "memory-public-id-name text-yellow text-[12px] break-words" },
                                "data-on": if words.starts_with("on:") { "yes" } else { "no" }, "{words}" }
                        }
                    }
                    Line { label: "Store check".to_owned(), id: "memory-caught-up".to_owned(),
                        match m.caught_up.clone() {
                            None => rsx! { span { class: "memory-caught-up text-faint", "data-clean": "unknown", "not read yet" } },
                            Some(c) => {
                                let clean = c.behind.is_empty() && c.error.is_none();
                                rsx! {
                                    div { class: "memory-caught-up flex flex-col gap-0.5 min-w-0", "data-clean": if clean { "yes" } else { "no" }, "data-behind": "{c.behind.len()}",
                                        if let Some(e) = &c.error {
                                            span { class: "text-red text-[12px] break-words", "could not run: {e}" }
                                        } else {
                                            span { class: if clean { "text-green" } else { "text-yellow" },
                                                if clean { "all {c.pieces} in, up to their end" } else { "{c.behind.len()} of {c.pieces} not in up to their end" }
                                            }
                                            if let Some(k) = c.kinds.filter(|_| !clean) {
                                                span { class: "memory-behind-kinds text-faint text-[11.5px]", "data-missing": "{k.missing}", "data-lost": "{k.lost}", "data-behind-only": "{k.behind}", "{k.words()}" }
                                            }
                                            if !c.unreadable.is_empty() {
                                                span { class: "memory-unreadable text-yellow text-[11.5px] break-words", "data-n": "{c.unreadable.len()}", "{c.unreadable.len()} memory's client cannot read: {c.unreadable.join(\"; \")}" }
                                            }
                                            if !c.refused.is_empty() {
                                                span { class: "memory-refused text-yellow text-[11.5px] break-words", "data-n": "{c.refused.len()}", "{c.refused.len()} memory's client refused: {c.refused.join(\"; \")}" }
                                            }
                                        }
                                        for b in c.behind.iter().take(8) {
                                            span { key: "{b.id}", class: "memory-behind font-mono text-faint text-[11px] break-all", "data-id": "{b.id}", "data-disk": "{b.disk}", "data-store": "{b.store}",
                                                "{b.id} · {b.what} · {b.how_far()}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    for r in m.routes.iter() {
                        {
                            let kind = looks.of_id(&r.agent).map(|a| a.kind);
                            rsx! {
                                div { key: "{r.agent}", class: "memory-route flex flex-wrap items-center gap-x-3 gap-y-1 min-h-[36px] px-4 py-1.5 border-t border-raised text-[12px]",
                                    "data-agent": "{r.agent}", "data-route": "{r.route}", "data-label": "{r.label}",
                                    if let Some(k) = kind { AgentIcon { kind: k, size: 14 } }
                                    span { class: "w-[90px] shrink-0 text-fg-strong font-medium", "{r.name}" }
                                    span { class: "min-w-[120px] flex-1 text-fg-dim", "{r.route}" }
                                    span { class: "ml-auto shrink-0 text-faint text-[11.5px]", "labelled " code { class: "font-mono text-[11.5px] bg-code-inline px-1 rounded text-fg-strong", "{r.label}" } }
                                }
                            }
                        }
                    }
                    if dev {
                        div { class: "px-4 py-2 border-t border-raised text-faint text-[11.5px] leading-relaxed",
                            {crate::agents::memory_note_dev(&crate::agents::all())}
                        }
                    }
                }
            }
        }
    }
}

/// "once", "twice", "3 times".
fn tries(n: u32) -> String {
    match n {
        1 => "once".into(),
        2 => "twice".into(),
        n => format!("{n} times"),
    }
}

fn format_built_date(iso: &str) -> String {
    let date_part = iso.split('T').next().unwrap_or(iso);
    let mut parts = date_part.split('-');
    let (Some(y), Some(m), Some(d)) = (parts.next(), parts.next(), parts.next()) else {
        return iso.replace('T', " ");
    };
    let month = match m {
        "01" => "Jan", "02" => "Feb", "03" => "Mar", "04" => "Apr",
        "05" => "May", "06" => "Jun", "07" => "Jul", "08" => "Aug",
        "09" => "Sep", "10" => "Oct", "11" => "Nov", "12" => "Dec",
        _ => return iso.replace('T', " "),
    };
    let day = d.trim_start_matches('0');
    format!("{month} {day}, {y}")
}

fn is_semver_tag(s: &str) -> bool {
    let core = s.split(['-', '+']).next().unwrap_or("");
    let mut parts = core.split('.');
    let (Some(major), Some(minor), Some(patch), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    [major, minor, patch]
        .iter()
        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn product_version(a: &wire::HostAbout) -> String {
    if let Some(r) = &a.release {
        let trimmed = r.tag.trim();
        let candidate = trimmed.strip_prefix('v').unwrap_or(trimmed);
        if is_semver_tag(candidate) {
            return candidate.to_owned();
        }
    }
    env!("CARGO_PKG_VERSION").to_owned()
}

#[component]
fn PrototypesSection() -> Element {
    let prefs = use_context::<PrefsCtx>();
    let on_intent = use_context::<PaneCtx>().on_intent;
    let octx = use_context::<super::open_box::OpenCtx>();
    let reg = octx.registry.read();
    let catalog = reg.prototype_catalog.clone();
    let active_flags = reg.dev_flags.clone();
    drop(reg);

    rsx! {
        div { class: "settings-prototypes min-w-0",
            h2 { class: "text-fg-strong font-semibold text-[16px] mb-2", "Prototypes" }
            div { class: "prototypes-notice mb-4 px-3.5 py-2.5 rounded-[10px] border border-yellow/35 bg-yellow/10 text-fg text-[12.5px] leading-relaxed",
                div { class: "font-medium text-yellow", "Prototype: built in the open, expect rough edges" }
                div { class: "text-fg-dim text-[12px] mt-0.5",
                    "Every prototype starts off by default, does not change permissions or OS file protection, and takes effect right away when toggled."
                }
            }
            if catalog.is_empty() {
                Card {
                    div { class: "px-4 py-4 text-muted text-[12.5px]",
                        "No prototypes are registered in this build."
                    }
                }
            } else {
                div { class: "prototypes-list flex flex-col gap-3 min-w-0 mb-5",
                    for entry in catalog.iter() {
                        {
                            let flag_name = entry.name.clone();
                            let is_on = active_flags.on(&entry.name);
                            let conflicts_labels = crate::features::conflicting_labels(&catalog, &entry.name);
                            let conflicts_flags = crate::features::conflicting_flags(&catalog, &entry.name);
                            let is_roll_proto = entry.name == wire::devflags::ROLL_AGENT_PREVIEW;
                            let adapter_off_note = try_consume_context::<crate::features::display_host::DisplayMountHost>()
                                .and_then(|h| h.flag_off_note(&entry.name))
                                .or_else(|| crate::features::feature_pane_off_note(&entry.name));
                            rsx! {
                                div {
                                    key: "{entry.name}",
                                    class: "prototype-row rounded-xl border border-line2 bg-card p-3.5 flex flex-col text-[12.5px] min-w-0",
                                    "data-prototype": "{entry.name}",
                                    "data-on": if is_on { "yes" } else { "no" },
                                    div { class: "flex items-start gap-3 min-w-0",
                                        div { class: "min-w-0 flex-1",
                                            div { class: "flex flex-wrap items-center gap-2",
                                                span { class: "font-medium text-fg-strong", "{entry.label}" }
                                                span { class: "px-1.5 py-0.5 rounded bg-yellow/15 text-yellow text-[10.5px] font-medium", "Prototype" }
                                                if is_on {
                                                    span { class: "px-1.5 py-0.5 rounded bg-blue/15 text-blue text-[10.5px] font-medium", "On" }
                                                }
                                            }
                                            div { class: "text-muted text-[12px] mt-1 leading-relaxed min-w-0 break-words", "{entry.summary}" }
                                            if let Some(note) = adapter_off_note {
                                                div { class: "text-faint text-[11.5px] mt-1 leading-relaxed min-w-0 break-words",
                                                    "{note}"
                                                }
                                            } else if is_roll_proto {
                                                div { class: "text-faint text-[11.5px] mt-1 leading-relaxed min-w-0 break-words",
                                                    "Note: Turning this prototype off resumes normal mail delivery for any paused retired agent's last chat."
                                                }
                                            }
                                            if !conflicts_labels.is_empty() {
                                                div { class: "text-yellow text-[11.5px] mt-1.5 min-w-0 break-words",
                                                    "Mutually exclusive with: {conflicts_labels.join(\", \")} (turning this on turns conflicting prototypes off)."
                                                }
                                            }
                                        }
                                        div { class: "shrink-0 pt-0.5",
                                            Toggle {
                                                on: is_on,
                                                name: format!("prototype.{}", entry.name),
                                                on_change: move |next| {
                                                    let name = flag_name.clone();
                                                    let disable = conflicts_flags.clone();
                                                    change(prefs, on_intent, move |s| {
                                                        if next {
                                                            for other in disable {
                                                                s.prototype.insert(other, false);
                                                            }
                                                        }
                                                        s.prototype.insert(name, next);
                                                    });
                                                },
                                            }
                                        }
                                    }
                                    if is_on
                                        && entry.name != wire::devflags::MEMORY_BACKUP_UI
                                        && entry.name != wire::devflags::PROJECT_FIRST_WORKSPACES
                                        && entry.name != wire::devflags::AGENT_BUILD_GOVERNANCE
                                        && entry.name != wire::devflags::AGENT_TEAMS_PREVIEW
                                        && entry.name != wire::devflags::UNIFIED_AGENT_IDENTITY
                                        && entry.name != wire::devflags::RUST_PROJECT_SCCACHE
                                        && entry.name != wire::devflags::CONTEXT_MENU_RETHINK
                                        && entry.name != wire::devflags::DICTATION_EVERYWHERE
                                        && entry.name != wire::devflags::SECURITY_POSTURES_PREVIEW
                                    {
                                        crate::features::roll::PrototypeInlineSettings { flag: entry.name.clone() }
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

#[component]
fn AboutSection() -> Element {
    let prefs = use_context::<PrefsCtx>();
    let a = prefs.state.read().about.clone();
    let mut copied = use_signal(|| false);
    let when = |r: &wire::ReleaseInfo| r.made.as_ref().map(|m| m.replace('T', " ")).unwrap_or_default();
    let short = |c: &Option<String>| c.as_ref().map(|c| c.chars().take(10).collect::<String>()).unwrap_or_default();
    let ver = product_version(&a);
    let built = a.release.as_ref().and_then(|r| r.made.as_deref()).map(format_built_date);
    let ver_line = match &built {
        Some(d) => format!("Version {ver} · Built {d}"),
        None => format!("Version {ver}"),
    };
    let is_test = a.env.eq_ignore_ascii_case("test");
    let copy_text = {
        let mut lines = vec![format!("Pioneer Engine {ver}")];
        if let Some(r) = &a.release {
            lines.push(format!("Build: {}", r.tag));
            let c = short(&r.commit);
            if !c.is_empty() {
                lines.push(format!("Commit: {c}"));
            }
        }
        lines.push(format!("Address: 127.0.0.1:{}", a.port));
        lines.push("License: Apache-2.0".to_owned());
        lines.join("\n")
    };
    rsx! {
        div { class: "settings-about min-w-0",
            h2 { class: "text-fg-strong font-semibold text-[16px] mb-4", "About" }
            if is_test {
                div { class: "about-test-banner mb-4 px-3.5 py-2.5 rounded-[9px] border border-yellow/40 bg-yellow/10 text-yellow text-[12.5px] leading-snug",
                    "Test build — settings reset on the next update from Production."
                }
            }
            Card {
                div { class: "px-4 py-4 flex flex-col items-start gap-1.5 text-[12.5px]",
                    div { class: "about-product text-fg-strong font-semibold text-[15px]", "Pioneer Engine" }
                    div { class: "text-fg-dim", "{ver_line}" }
                    div { class: "text-faint text-[12px]", "License: Apache-2.0" }
                    div { class: "pt-2 flex items-center gap-2",
                        button { class: "about-copy-version h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                            onclick: move |_| {
                                let txt = copy_text.clone();
                                if let Some(cb) = web_sys::window().map(|w| w.navigator().clipboard()) {
                                    let _ = cb.write_text(&txt);
                                }
                                copied.set(true);
                                spawn(async move {
                                    crate::clock::sleep_ms(1800).await;
                                    copied.set(false);
                                });
                            },
                            if copied() { "Copied" } else { "Copy version info" }
                        }
                    }
                }
            }
            details { class: "about-technical rounded-[10px] border border-line bg-panel overflow-hidden mb-5 text-[12px]",
                summary { class: "px-4 py-2.5 text-fg-dim cursor-pointer select-none hover:text-fg", "Technical details" }
                div { class: "border-t border-raised flex flex-col min-w-0",
                    if let Some(r) = a.release.clone() {
                        Line { label: "Build".to_owned(), id: "about-release".to_owned(), note: when(&r),
                            span { class: "about-release font-mono text-fg-strong break-all", "{r.tag}" }
                        }
                        Line { label: "Commit".to_owned(), id: "about-commit".to_owned(),
                            span { class: "font-mono text-fg", "{short(&r.commit)}" }
                        }
                    }
                    if a.env.is_empty() {
                        Line { label: "Address".to_owned(), id: "about-env".to_owned(),
                            span { class: "about-env font-mono text-fg-strong", "127.0.0.1:{a.port}" }
                        }
                    } else {
                        Line { label: "Environment".to_owned(), id: "about-env".to_owned(),
                            span { class: "about-env text-fg-strong", "{capitalise(&a.env)} · 127.0.0.1:{a.port}" }
                        }
                    }
                    Line { label: "Previous release".to_owned(), id: "about-previous".to_owned(),
                        match a.previous.clone() {
                            Some(p) => rsx! { span { class: "about-previous font-mono text-fg break-all", "{p.tag}" } span { class: "text-faint text-[11.5px]", "{when(&p)}" } },
                            None => rsx! { span { class: "text-faint", "none" } },
                        }
                    }
                    Line { label: "Data folder".to_owned(), id: "about-state".to_owned(),
                        span { class: "font-mono text-fg-dim text-[12px] break-all", "{a.state_dir}" }
                    }
                    if crate::agents::on(wire::devflags::AGENT_BUILD_GOVERNANCE) {
                        Line {
                            label: "Agent slice".to_owned(),
                            id: "about-agent-slice".to_owned(),
                            note: format!("CPUWeight={} · nice +{} · {}", a.governance.cpu_weight, a.governance.nice_increment, a.governance.ionice_summary),
                            span { class: "about-agent-slice font-mono text-fg-strong break-all", "{a.governance.slice_name}" }
                        }
                        if !a.governance.slice_active {
                            Line { label: "Resource limits".to_owned(), id: "about-governance-fallback".to_owned(),
                                span { class: "text-yellow",
                                    if let Some(reason) = a.governance.fallback_reason.clone() {
                                        "Basic mode ({reason})"
                                    } else {
                                        "Basic mode"
                                    }
                                }
                            }
                        }
                    }
                    if !a.env.is_empty() && !a.envs.is_empty() {
                        for (env, r) in a.envs.iter() {
                            Line { key: "{env}", label: format!("{} build", capitalise(env)), id: format!("about-env-{env}"), note: when(r),
                                span { class: "about-env-release font-mono text-fg-strong break-all", "data-env": "{env}", "{r.tag}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {

    /// Alt R only where Review changes exists (ux-documentation): left out when no agent's chats keep snapshots,
    /// named after its agents when some do; every other key as SHORTCUTS has it.
    #[test]
    fn alt_r_is_shown_only_where_review_changes_exists() {
        let none = super::shortcuts_here(&[]);
        assert!(none.iter().all(|(k, _, _)| *k != "Alt R"));
        assert_eq!(none.len(), super::SHORTCUTS.len() - 1);
        let two = super::shortcuts_here(&["builder".into(), "agent1".into()]);
        assert_eq!(two.len(), super::SHORTCUTS.len());
        let r = two.iter().find(|(k, _, _)| *k == "Alt R").unwrap();
        assert_eq!(r.1, "review this session's changes (in builder and agent1 chats only)");
        let one = super::shortcuts_here(&["builder".into()]);
        assert!(one.iter().any(|(k, w, _)| *k == "Alt R" && w.ends_with("(in builder chats only)")));
        for ((k, w, c), (k0, w0, c0)) in none.iter().zip(super::SHORTCUTS.iter().filter(|s| s.0 != "Alt R")) {
            assert_eq!((k, w.as_str(), c), (k0, *w0, c0));
        }
    }

    #[test]
    fn dictation_shortcuts_have_no_duplicate_keys() {
        for hk in [
            wire::DictationHotkey::ctrl_space(),
            wire::DictationHotkey::alt_space(),
            wire::DictationHotkey::right_alt(),
            wire::DictationHotkey { ctrl: false, alt: false, shift: false, code: "F9".into() },
        ] {
            let list = super::shortcuts_with_dictation(&["builder".into()], Some(&hk));
            let mut seen = std::collections::HashSet::new();
            for (k, _, _) in &list {
                for chip in k.split(" / ") {
                    let chip = chip.trim().to_owned();
                    assert!(seen.insert(chip.clone()), "duplicate shortcut chip {chip:?} for hotkey {hk:?}");
                }
            }
            assert!(list.iter().any(|(k, _, _)| k.starts_with(&hk.kbd_label())));
        }
    }
    use super::*;
    use wire::{AgentId, ModeInfo};

    #[test]
    fn product_version_accepts_semver_with_or_without_v_and_ignores_dev_release_tags() {
        let with_tag = |tag: Option<&str>| wire::HostAbout {
            release: tag.map(|t| wire::ReleaseInfo {
                tag: t.into(),
                commit: Some("abcdef1234".into()),
                made: Some("2026-01-15T00:00:00Z".into()),
            }),
            ..Default::default()
        };
        assert_eq!(product_version(&with_tag(Some("0.1.0"))), "0.1.0");
        assert_eq!(product_version(&with_tag(Some("v0.1.0"))), "0.1.0");
        assert_eq!(product_version(&with_tag(Some("v0.2.3-rc.1"))), "0.2.3-rc.1");
        assert_eq!(
            product_version(&with_tag(Some("r20260115-120000-abcdef1234"))),
            env!("CARGO_PKG_VERSION")
        );
        assert_eq!(product_version(&with_tag(None)), env!("CARGO_PKG_VERSION"));
        assert!(
            !product_version(&with_tag(None)).contains("-beta.1"),
            "fallback version must not carry a stale -beta.1 suffix"
        );
    }

    #[test]
    fn a_path_under_the_hosts_home_is_shown_with_a_tilde() {
        set_host_home(&["/home/stranger".into(), "/data/home/stranger".into()]);
        assert_eq!(home_short("/home/stranger/Projects/app"), "~/Projects/app");
        assert_eq!(home_short("/data/home/stranger/work"), "~/work");
        assert_eq!(home_short("/home/stranger"), "~");
        assert_eq!(home_short("/home/strangers/x"), "/home/strangers/x");
        assert_eq!(home_short("/srv/app"), "/srv/app");
        // Never rewrite a mid-string match like `/mnt/other/home/stranger` into `/mnt/other~`.
        assert_eq!(
            home_short("/mnt/other/home/stranger/Projects/app"),
            "/mnt/other/home/stranger/Projects/app"
        );
        if let Some(build_home) = HOME_SHORT.map(|h| h.trim_end_matches('/')).filter(|h| !h.is_empty()) {
            let mid = format!("/mnt/unrelated{build_home}/Projects/app");
            assert_eq!(home_short(&mid), mid, "build-time HOME_SHORT must not match mid-string");
        }
    }

    fn agent(id: &str, kind: AgentKind, modes: &[(&str, &str)]) -> AgentEntry {
        AgentEntry {
            id: AgentId(id.into()),
            kind,
            label: id.rsplit('/').next().unwrap().into(),
            availability: Availability::Ready,
            modes: modes.iter().map(|(i, n)| ModeInfo { id: (*i).into(), name: (*n).into(), description: None }).collect(),
            sign_in: None,
            source: Some("our harness".into()),
            models: vec![],
            efforts: vec![],
            look: None,
            contract: vec![],
            media: None,
            preset_modes: kind == AgentKind::of("harness"),
            learns_options: kind != AgentKind::of("harness"),
            reviews: kind == AgentKind::of("harness"),
            rules_here: None,
            sessions: None,
            folder: None,
            guide: None,
            shows_pages: false,
            mcp_bounded_approval: false,
            memory_label: None,
            permission_meta: None,
            page_marker: None,
            memory_capture: None,
            version_unread: None,
            observed_capabilities: None,
            declared_protocol: None,
        }
    }

    #[test]
    fn mode_finds_the_start_modes_in_harnesses_and_folders_and_shift_tab_in_keyboard() {
        let agents = vec![
            agent("harness/builder", AgentKind::of("harness"), &[("ask_first", "Ask first"), ("accept_edits", "Accept edits")]),
            agent("codex", AgentKind::of("codex"), &[("ask_first", "Ask first")]),
        ];
        let listed = vec![ListedFolder { path: "/p/try-here".into(), name: "try-here".into(), why: "it has chats".into() }];
        let idx = index(&agents, &listed, &SettingsState::default());
        let hits = search(&idx, "mode");
        let sections: std::collections::HashSet<Section> = hits.iter().map(|h| h.section).collect();
        assert!(sections.contains(&Section::Harnesses) && sections.contains(&Section::Folders) && sections.contains(&Section::Keyboard), "{hits:?}");
        assert!(hits.iter().any(|h| h.section == Section::Keyboard && h.label.starts_with("Shift Tab")));
        assert!(hits.iter().any(|h| h.section == Section::Folders && h.scope == "this folder" && h.folder.as_deref() == Some("/p/try-here")));
        assert!(hits.iter().any(|h| h.section == Section::Harnesses && h.label.contains("codex · start mode: Ask first")));
        // Internal dev harness stubs are excluded when external harnesses exist.
        assert!(!hits.iter().any(|h| h.label.contains("builder")));
        // Scratch-host fallback: when ONLY internal harnesses exist, they remain visible.
        let scratch_only = vec![agent("harness/builder", AgentKind::of("harness"), &[("ask_first", "Ask first")])];
        let scratch_idx = index(&scratch_only, &listed, &SettingsState::default());
        let scratch_hits = search(&scratch_idx, "mode");
        assert!(scratch_hits.iter().any(|h| h.section == Section::Harnesses && h.label.contains("builder · start mode: Ask first")));
        assert!(search(&idx, "").is_empty());
        assert!(search(&idx, "zzz-nothing").is_empty());
    }

    #[test]
    fn harnesses_and_prototype_gated_agents_search_work() {
        let agents = vec![agent("codex", AgentKind::of("codex"), &[("ask_first", "Ask first")])];
        let listed = vec![ListedFolder { path: "/p/app".into(), name: "app".into(), why: "it has chats".into() }];
        let st = SettingsState::default();
        let off_idx = index_with_flags(&agents, &listed, &st, true, false);
        assert!(search(&off_idx, "harnesses").iter().any(|h| h.section == Section::Harnesses));
        assert!(search(&off_idx, "agents").iter().any(|h| h.section == Section::Harnesses));
        assert!(!search(&off_idx, "roster").iter().any(|h| h.section == Section::Agents));

        let on_idx = index_with_flags(&agents, &listed, &st, true, true);
        assert!(search(&on_idx, "roster").iter().any(|h| h.section == Section::Agents));
        assert_eq!(Section::from_id("harnesses"), Some(Section::Harnesses));
        assert_eq!(Section::from_id("agents"), Some(Section::Agents));
    }

    #[test]
    fn legacy_search_aliases_and_hidden_messaging_work() {
        let agents = vec![agent("codex", AgentKind::of("codex"), &[("ask_first", "Ask first")])];
        let listed = vec![ListedFolder { path: "/p/app".into(), name: "app".into(), why: "it has chats".into() }];
        let st = SettingsState::default();
        let clean_idx = index_with(&agents, &listed, &st, false);
        assert!(search(&clean_idx, "safe-share").iter().any(|h| h.section == Section::SafeShare));
        assert!(search(&clean_idx, "gateway").iter().any(|h| h.section == Section::Gateway));
        assert!(search(&clean_idx, "about and releases").iter().any(|h| h.section == Section::About));
        assert!(search(&clean_idx, "folding").iter().any(|h| h.section == Section::Folding));
        assert!(search(&clean_idx, "folders and projects").iter().any(|h| h.section == Section::Folders));
        // Clean installs omit Messaging from Search.
        assert!(search(&clean_idx, "messaging").is_empty());
        // Configured installs include Messaging in Search.
        let mail_idx = index_with(&agents, &listed, &st, true);
        assert!(search(&mail_idx, "messaging").iter().any(|h| h.section == Section::Messaging));
        // Legacy saved-layout section IDs stay resolvable.
        assert_eq!(Section::from_id("safe-share"), Some(Section::SafeShare));
        assert_eq!(Section::from_id("gateway"), Some(Section::Gateway));
        assert_eq!(Section::from_id("about"), Some(Section::About));
        assert_eq!(Section::from_id("folding"), Some(Section::Folding));
        assert_eq!(Section::from_id("messaging"), Some(Section::Messaging));
        assert_eq!(Section::from_id("mail"), Some(Section::Messaging));
    }

    #[test]
    fn tail_short_path_and_built_date_format_cleanly() {
        assert_eq!(tail_short_path("/home/alice/work/apps/my-project"), "…/work/apps/my-project");
        assert_eq!(tail_short_path("/srv/app"), "/srv/app");
        assert_eq!(format_built_date("2026-12-18T17:40:42Z"), "Dec 18, 2026");
    }

    #[test]
    fn the_folders_listed_and_why() {
        let e = |p: &str| wire::SessionEntry {
            session_id: agent_client_protocol_schema::v1::SessionId::new(p.to_owned()), agent: AgentId("codex".into()), kind: AgentKind::of("codex"),
            folder: wire::Folder { path: p.into(), name: String::new(), display: String::new(), branch: None }, title: None, state: wire::SessionState::Closed,
            updated_at: String::new(), modes: None, subagents: vec![], config_options: None, usage: None, commands: vec![], name: None, archived_at: None,
            elsewhere: None, steering: None, prompt_caps: None, parent: None, tasks: vec![], agent_session: None, branches: vec![], icon: None, keep_running: false, chosen: Default::default(), commands_ref: None, options_ref: None, ran_in: None, held: None, runtime_posture: None,
        };
        let s = wire::Sessions { sessions: vec![e("/x/b"), e("/x/off")] };
        let folders = vec![FolderSettings { path: "/x/a".into(), listed: Some(true), ..Default::default() }, FolderSettings { path: "/x/off".into(), listed: Some(false), ..Default::default() }];
        let projects = vec![wire::Project { id: "p".into(), name: "Pioneer".into(), folders: vec!["/x/b".into()], ..Default::default() }];
        let l = listed_folders(&s, &folders, &projects);
        let got: Vec<(&str, &str)> = l.iter().map(|f| (f.name.as_str(), f.why.as_str())).collect();
        assert_eq!(got, vec![("a", "you added it to the list"), ("b", "it has chats · in Pioneer")]);
    }

    #[test]
    fn default_folder_for_tab_prefers_active_pane_then_project_then_fallback() {
        let sess = |sid: &str, folder: &str| wire::SessionEntry {
            session_id: agent_client_protocol_schema::v1::SessionId::new(sid.to_owned()),
            agent: AgentId("codex".into()),
            kind: AgentKind::of("codex"),
            folder: wire::Folder { path: folder.into(), name: folder_name(folder), display: folder.into(), branch: None },
            title: None,
            state: wire::SessionState::Idle,
            updated_at: String::new(),
            modes: None,
            subagents: vec![],
            config_options: None,
            usage: None,
            commands: vec![],
            name: None,
            archived_at: None,
            elsewhere: None,
            steering: None,
            prompt_caps: None,
            parent: None,
            tasks: vec![],
            agent_session: None,
            branches: vec![],
            icon: None,
            keep_running: false,
            chosen: Default::default(),
            commands_ref: None,
            options_ref: None,
            ran_in: None,
            held: None,
            runtime_posture: None,
        };
        let listed = vec![
            ListedFolder { path: "/p/3dArt-Department".into(), name: "3dArt-Department".into(), why: "listed".into() },
            ListedFolder { path: "/p/proto".into(), name: "proto".into(), why: "listed".into() },
            ListedFolder { path: "/tmp/mcTempy".into(), name: "mcTempy".into(), why: "in mcTempy".into() },
        ];
        let sessions = wire::Sessions {
            sessions: vec![sess("s-proto", "/p/proto"), sess("s-tmp", "/tmp/mcTempy")],
        };

        // 1. Active project tab `mcTempy` with only a Settings pane open -> picks project's folder `/tmp/mcTempy` (NOT `3dArt-Department`).
        let ws_proj = wire::Workspace {
            projects: vec![wire::Project {
                id: "proj-mc".into(),
                name: "mcTempy".into(),
                folders: vec!["/tmp/mcTempy".into()],
                ..Default::default()
            }],
            tabs: vec![wire::WorkspaceTab {
                id: "t-mc".into(),
                project: Some("proj-mc".into()),
                layout: wire::Layout::Pane {
                    id: "p1".into(),
                    session: None,
                    widget: Some(wire::PaneWidget {
                        kind: wire::WidgetKind::new("settings"),
                        folder: String::new(),
                        open: vec!["folders".into()],
                        at: None,
                    }),
                    locked: false,
                },
                focused: "p1".into(),
                floats: vec![],
            }],
            active: "t-mc".into(),
            safe_share: false,
        };
        assert_eq!(default_folder_for_tab(&ws_proj, &sessions, &listed), "/tmp/mcTempy");
        assert_eq!(active_tab_folders(&ws_proj, &sessions), vec!["/tmp/mcTempy"]);

        // 2. Active tab has a live chat pane beside Settings -> picks the chat pane's folder `/p/proto`.
        let ws_split = wire::Workspace {
            projects: vec![],
            tabs: vec![wire::WorkspaceTab {
                id: "t-ev".into(),
                project: None,
                layout: wire::Layout::Split {
                    dir: wire::SplitDir::Row,
                    ratio: 0.5,
                    a: Box::new(wire::Layout::Pane {
                        id: "p-chat".into(),
                        session: Some("s-proto".into()),
                        widget: None,
                        locked: false,
                    }),
                    b: Box::new(wire::Layout::Pane {
                        id: "p-set".into(),
                        session: None,
                        widget: Some(wire::PaneWidget {
                            kind: wire::WidgetKind::new("settings"),
                            folder: String::new(),
                            open: vec!["folders".into()],
                            at: None,
                        }),
                        locked: false,
                    }),
                },
                focused: "p-set".into(),
                floats: vec![],
            }],
            active: "t-ev".into(),
            safe_share: false,
        };
        assert_eq!(default_folder_for_tab(&ws_split, &sessions, &listed), "/p/proto");

        // 3. `Everything` tab with no foldered pane -> falls back cleanly to alphabetical first (`3dArt-Department`).
        let ws_everything = wire::Workspace {
            projects: vec![],
            tabs: vec![wire::WorkspaceTab {
                id: "t-ev".into(),
                project: None,
                layout: wire::Layout::Pane {
                    id: "p-set".into(),
                    session: None,
                    widget: Some(wire::PaneWidget {
                        kind: wire::WidgetKind::new("settings"),
                        folder: String::new(),
                        open: vec!["folders".into()],
                        at: None,
                    }),
                    locked: false,
                },
                focused: "p-set".into(),
                floats: vec![],
            }],
            active: "t-ev".into(),
            safe_share: false,
        };
        assert_eq!(default_folder_for_tab(&ws_everything, &sessions, &listed), "/p/3dArt-Department");
        assert!(active_tab_folders(&ws_everything, &sessions).is_empty());
    }

    #[test]
    fn protocol_badge_formats_live_configured_future_and_empty_server_cleanly() {
        // 1. Live negotiated ACP v2 takes precedence over declared_protocol and includes server info.
        let mut claude = agent("claude", AgentKind::of("claude"), &[]);
        claude.declared_protocol = Some("v1".into());
        claude.observed_capabilities = Some(wire::ObservedCapabilities {
            protocol_version: 2,
            server_name: "claude-agent-acp".into(),
            server_version: "0.117.1".into(),
            ..Default::default()
        });
        let b = protocol_badge_info(&claude).unwrap();
        assert_eq!(b.label, "ACP v2");
        assert_eq!(b.data_protocol, "v2");
        assert!(b.live);
        assert_eq!(b.tone, ProtocolTone::LiveV2);
        assert_eq!(b.tooltip, "Live negotiated ACP v2 · claude-agent-acp 0.117.1");

        // 2. Live negotiated ACP v1 with empty server_name & server_version omits trailing " · " (Lock-In #1).
        let mut agy = agent("antigravity", AgentKind::of("antigravity"), &[]);
        agy.observed_capabilities = Some(wire::ObservedCapabilities {
            protocol_version: 1,
            server_name: String::new(),
            server_version: String::new(),
            ..Default::default()
        });
        let b = protocol_badge_info(&agy).unwrap();
        assert_eq!(b.label, "ACP v1");
        assert_eq!(b.data_protocol, "v1");
        assert!(b.live);
        assert_eq!(b.tone, ProtocolTone::LiveV1);
        assert_eq!(b.tooltip, "Live negotiated ACP v1");

        // 3. Unknown future protocol_version > 2 renders gracefully as ACP v{v} with neutral tone (Lock-In #1).
        let mut future = agent("future", AgentKind::of("codex"), &[]);
        future.observed_capabilities = Some(wire::ObservedCapabilities {
            protocol_version: 3,
            server_name: "next-acp".into(),
            server_version: String::new(),
            ..Default::default()
        });
        let b = protocol_badge_info(&future).unwrap();
        assert_eq!(b.label, "ACP v3");
        assert_eq!(b.data_protocol, "v3");
        assert!(b.live);
        assert_eq!(b.tone, ProtocolTone::LiveOther);
        assert_eq!(b.tooltip, "Live negotiated ACP v3 · next-acp");

        // 4. Configured declared_protocol strips leading 'v'/'V' (never "ACP vv1") and falls back when protocol_version == 0.
        for (raw, expected_label, expected_data) in [
            ("v1", "ACP v1 · cfg", "v1"),
            ("1", "ACP v1 · cfg", "v1"),
            ("V2", "ACP v2 · cfg", "v2"),
            ("auto", "ACP auto · cfg", "auto"),
        ] {
            let mut a = agent("oc", AgentKind::of("codex"), &[]);
            a.declared_protocol = Some(raw.into());
            a.observed_capabilities = Some(wire::ObservedCapabilities { protocol_version: 0, ..Default::default() });
            let b = protocol_badge_info(&a).unwrap();
            assert_eq!(b.label, expected_label, "raw={raw}");
            assert_eq!(b.data_protocol, expected_data, "raw={raw}");
            assert!(!b.live);
            assert_eq!(b.tone, ProtocolTone::Configured);
            assert!(!b.label.contains("vv"), "must never emit vv: {}", b.label);
        }

        // 5. Neither observed nor declared -> None.
        let empty = agent("plain", AgentKind::of("codex"), &[]);
        assert_eq!(protocol_badge_info(&empty), None);

        // 6. Disabled agent retains opacity: 0.55.
        assert!(protocol_badge_style(ProtocolTone::LiveV2, false).contains("opacity: 0.55"));
        assert!(!protocol_badge_style(ProtocolTone::LiveV2, true).contains("opacity: 0.55"));
    }
}
