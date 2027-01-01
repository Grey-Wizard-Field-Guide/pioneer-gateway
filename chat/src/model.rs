//! What the chat consumes and what it emits.
//!
//! **Consumes:** for the open session, a [`SessionLog`] fed with that session's ACP updates
//! (`agent_client_protocol_schema::v1::SessionUpdate`, unchanged) as they arrive, its permission
//! requests, and the turn's end (ACP `StopReason`); for the views around it, the host's
//! [`wire::Registry`], [`wire::Sessions`], [`wire::Folders`] and a [`wire::Review`]; and the
//! [`LinkState`] of the connection to the host.
//!
//! **Emits:** [`ChatIntent`]. The mount turns intents into socket messages; no component touches
//! the socket.

use std::collections::HashMap;

use agent_client_protocol_schema::{
    MaybeUndefined,
    v1::{
        ContentBlock, PermissionOption, PlanEntry, RequestId, SessionId, SessionModeState, SessionUpdate,
        StateUpdate, StopReason, ToolCallContent, ToolCallStatus, ToolCallUpdateFields, ToolKind,
    },
};
use dioxus::prelude::*;
use serde_json::Value;
use wire::{AgentId, Rule, SessionEntry};

/// What a folder picked in the add-folder browser is for.
#[derive(Clone, PartialEq, Debug)]
pub enum AddTarget {
    /// The Folders list (Everything): no project.
    List,
    /// A project (and the list).
    Project(String),
    /// A Git or Code widget in this pane that has no folder yet (and the open tab's project).
    Widget(String),
}

/// What Open… is open for: anything, or choosing a folder.
#[derive(Clone, PartialEq, Debug)]
pub enum OpenMode {
    Anything,
    Folder(FolderPurpose),
}

/// What a folder chosen in the one folder chooser is for.
#[derive(Clone, PartialEq, Debug)]
pub enum FolderPurpose {
    /// New chat: then the agent.
    NewChat,
    /// Add folder: to the list, a project, or a view with no folder.
    Add(AddTarget),
    /// A Git or Code view in this pane that has no folder yet.
    View { pane: String, kind: wire::WidgetKind },
    /// Add a Wall 1 Disk Guard grant in Settings › Permissions (`acp-clean-core`).
    DiskGrant { access: wire::perms::DiskAccess, scope: wire::perms::GrantScope },
}

/// A section of Settings, in the order the view lists them.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Section {
    Harnesses,
    Agents,
    Folders,
    Approvals,
    /// Pioneer's permission overrides (`pioneer-permission-overrides`; listed only with the flag on).
    Permissions,
    Appearance,
    Folding,
    Chat,
    SafeShare,
    Dictation,
    Notifications,
    Keyboard,
    Memory,
    Messaging,
    Hub,
    Gateway,
    Prototypes,
    About,
}

impl Section {
    pub const ALL: [Section; 18] = [
        Section::Harnesses, Section::Agents, Section::Folders, Section::Approvals, Section::Permissions, Section::Appearance, Section::Folding, Section::Chat, Section::SafeShare,
        Section::Dictation, Section::Notifications, Section::Keyboard, Section::Memory, Section::Messaging, Section::Hub, Section::Gateway, Section::Prototypes,
        Section::About,
    ];

    /// As kept in the Settings pane's record.
    pub fn id(self) -> &'static str {
        match self {
            Section::Harnesses => "harnesses",
            Section::Agents => "agents",
            Section::Folders => "folders",
            Section::Approvals => "approvals",
            Section::Permissions => "permissions",
            Section::Appearance => "appearance",
            Section::Folding => "folding",
            Section::Chat => "chat",
            Section::SafeShare => "safe-share",
            Section::Dictation => "dictation",
            Section::Notifications => "notifications",
            Section::Keyboard => "keyboard",
            Section::Memory => "memory",
            Section::Messaging => "messaging",
            Section::Hub => "hub",
            Section::Gateway => "gateway",
            Section::Prototypes => "prototypes",
            Section::About => "about",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Section::Harnesses => "Harnesses",
            Section::Agents => "Agents",
            Section::Folders => "Folders",
            Section::Approvals => "Approvals",
            Section::Permissions => "Permissions",
            Section::Appearance => "Appearance",
            Section::Folding => "Message display",
            Section::Chat => "Chat",
            Section::SafeShare => "Privacy mode",
            Section::Dictation => "Dictation",
            Section::Notifications => "Notifications",
            Section::Keyboard => "Keyboard",
            Section::Memory => "Memory",
            Section::Messaging => "Messaging",
            Section::Hub => "Pioneer Hub",
            Section::Gateway => "Remote access",
            Section::Prototypes => "Prototypes",
            Section::About => "About",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        if id == "mail" {
            return Some(Section::Messaging);
        }
        Self::ALL.into_iter().find(|s| s.id() == id)
    }

    /// Sections listed in Settings: legacy `Approvals` is retired and redirects to `Permissions`.
    pub fn listed() -> impl Iterator<Item = Section> {
        Self::ALL.into_iter().filter(|s| *s != Section::Approvals)
    }
}

/// The page's own actions, each with its key; Open… lists them, so none is keyboard-only.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PageAction {
    NewChat,
    AddFolder,
    SplitRight,
    SplitDown,
    ClosePane,
    /// Float the focused pane, or put it back: Alt P.
    FloatPane,
    PrevPane,
    NextPane,
    PrevChat,
    NextChat,
    Review,
    FolderSettings,
    Rename,
    Shutdown,
    Archive,
    GoTab(usize),
    Shortcuts,
    /// Safe-Share this window (Alt H): on only; a click on its badge turns it off.
    SafeShare,
    /// The focused chat's paperclip.
    Attach,
    /// Hide or show the list.
    ToggleRail,
    /// Settings: `Ctrl,`, the top bar's gear.
    Settings,
    /// Settings at one section (Open… lists each).
    SettingsAt(Section),
    /// Open or focus the Agent Roster workspace pane (strictly while `roll-agent-preview` is on).
    OpenAgentRoster,
    /// Open or focus the Pioneer Hub workspace pane (strictly while `pioneer-hub-preview` is on).
    OpenPioneerHub,
    /// Text sizes, all three together: `Ctrl +`, `Ctrl −`, `Ctrl 0`.
    TextBigger,
    TextSmaller,
    TextReset,
    /// Back to the bottom: the focused chat's thread to its latest (`Ctrl End`).
    ToLatest,
}

/// What the person did, for the mount to carry out.
#[derive(Debug, Clone, PartialEq)]
pub enum ChatIntent {
    /// Send a prompt in a session (ACP `session/prompt`).
    Prompt { session_id: SessionId, text: String },
    /// A prompt with attachments: images, files and `@` references, as ACP blocks after
    /// the text.
    PromptWith { session_id: SessionId, text: String, blocks: Vec<ContentBlock> },
    /// A file the agent named, opened in a new Code view to the right of the focused pane.
    OpenFileRight { session_id: String, rel: String, line: Option<u32> },
    /// Stop the running turn (ACP `session/cancel`).
    Cancel { session_id: SessionId },
    /// Start a session in a folder with an agent (`host/start_session`).
    /// `project`: the tab's project it was started in (P2: it joins that project's list); set by the page.
    NewSession { folder: String, agent: AgentId, project: Option<String> },
    /// Show another session (local; the mount swaps which log the thread reads).
    Open { session_id: SessionId },
    /// Roll completion: swap any pane currently showing `old_session_id` (even if locked, keeping
    /// its lock ON) to `new_session_id` and focus it; otherwise open in an unlocked focused pane
    /// or split beside a locked pane showing a different chat.
    OpenRolled { old_session_id: Option<SessionId>, new_session_id: SessionId },
    /// Answer a permission request with one of the agent's own options.
    Answer { session_id: SessionId, tool_call_id: String, request_id: RequestId, option_id: String },
    /// An answer to a card with Pioneer's answers (`pioneer-permission-overrides`): the agents an Always allow is for.
    /// `rules`: on a card judged by risk (`always-allow-by-risk`), the rule picked for each part an Always allow saves.
    AnswerPioneer {
        session_id: SessionId,
        tool_call_id: String,
        request_id: RequestId,
        option_id: String,
        mask: wire::perms::Mask,
        rules: Vec<Option<wire::Scope>>,
        host_auth: Option<String>,
        grant_scope: Option<wire::perms::GrantScope>,
        folder_grant_choice: Option<wire::perms::InlineFolderGrantChoice>,
    },
    /// Switch the session's mode (ACP `session/set_mode`, for agents with legacy modes).
    SetMode { session_id: SessionId, mode_id: String },
    /// Set one of the agent's own options: its mode, model, effort, … (ACP `session/set_config_option`).
    SetConfigOption { session_id: SessionId, config_id: String, value: String },
    /// Take back a kept "always" answer.
    Revoke { rule_id: String },
    /// The mode new sessions of an agent start in, in a folder.
    SetStartMode { folder: String, agent: AgentId, mode: String },
    /// The chat's ⋯ → Icon…: its icon picker, above the message box of `pane` (the pane whose
    /// header menu it was; from the list, the pane showing the chat, else the focused pane, opened there).
    PickIcon { session_id: SessionId, pane: Option<String> },
    /// Open, refresh or close the review of a session's changes.
    OpenReview { session_id: SessionId },
    CloseReview,
    /// Keep a changed file, or put it back as it was.
    ReviewDecide { session_id: SessionId, path: String, accept: bool },
    /// Open a file in the person's editor.
    OpenInEditor { path: String },
    /// Open a file the agent named: in a browser tab if the browser shows it, else (or with
    /// `editor`) in the person's editor at `line`.
    OpenFile { session_id: String, rel: String, abs: String, line: Option<u32>, editor: bool },
    /// Show an address in the tab's one Browser pane, or a new one to the right of `from` (else
    /// the focused pane): a web address (a domain on Settings' own-tab list opens in its own browser tab;
    /// any other is checked by the host first, and one that refuses opens in its own tab, the pane saying
    /// so), or one of our own file routes (`/files/…`, `/folder-files/…`), whose `folder` the pane names.
    OpenInBrowser { url: String, folder: Option<String>, from: Option<String> },
    /// The tab's Services view, with `unit`'s row open: the one in the tab if there
    /// is one, else a new pane to the right of `from` (else the focused pane).
    OpenServices { unit: Option<String>, from: Option<String> },
    /// The Browser pane's ← and →: its place in what it opened.
    BrowserStep { pane: String, to: u32 },
    /// Add a domain to Settings' "Open in their own tab" list, or take it off.
    OwnTab { domain: String, add: bool },
    /// A pane's widget: Git or Code bound to a folder (`None` kind: a chat pane again);
    /// `open` replaces the Code widget's open files when given.
    PaneWidget { pane: String, kind: Option<wire::WidgetKind>, folder: Option<String>, open: Option<Vec<String>> },
    /// Change what a pane shows (turns 38, 39): `to` is a registry id ("chat", "git", …). A widget
    /// keeps the folder; from a chat it takes its folder; to a chat it offers that folder's chats.
    /// The chat that leaves the pane keeps running in the list.
    ChangePane { pane: String, to: String },
    /// Clear a pane's view: the pane goes empty; its chat or folder is untouched.
    ClearView { pane: String },
    /// Show another of the same kind in a pane: Open… for a chat, the folder chooser for a view.
    ShowAnother { pane: String },
    /// Move a pane by clicks: it follows the pointer; a click on another pane's edge places it.
    MovePane { pane: String },
    /// Lock or unlock a pane: while locked, the list, Open… and links never replace what it shows.
    LockPane { pane: String, on: bool },
    /// Open… opened in a mode, or closed (`None`).
    OpenBox(Option<OpenMode>),
    /// One of the page's actions, from its key, Open… or a button.
    Act(PageAction),
    /// Open…'s "On this machine": a `host/recent` page for the query.
    SearchMachine { query: String },
    /// A folder chosen in the one folder chooser.
    FolderPicked { purpose: FolderPurpose, path: String },
    /// The folder pill: a Git or Code view of the folder in a new pane to the right of `pane`.
    OpenBeside { pane: String, kind: wire::WidgetKind, folder: String },
    /// Open…: a Git or Code view of a folder, in the focused pane or a new one to its right.
    ViewFolder { kind: wire::WidgetKind, folder: String, right: bool },
    /// The branch menu: a Git view of `folder` in `pane` or to its right, on one branch's
    /// history (`history:<branch>`) or a comparison (`compare:<a>...<b>`) when `mode` says.
    OpenGitView { pane: String, folder: String, mode: Option<String>, right: bool },
    /// The branch menu and the list: a copy of a repository, in `pane` or to its right: its
    /// newest chat, or its Git view when it has none.
    OpenCopy { pane: String, path: String, right: bool },
    /// The folder pill: New chat here (straight to the agent).
    NewChatIn { folder: String },
    /// The folder pill: the folder's header in the list, brought into view.
    RevealFolder { path: String },
    /// The folder pill: the folder's settings.
    FolderSettings { path: String },
    /// The folder pill on a view: choose another folder for it (the chooser, this one first).
    ChooseFolder { pane: String },
    /// Show a file in a Code widget: the tab's for that folder, or a new one to the right. An empty
    /// `folder` means `from_pane`'s widget's folder.
    OpenInCode { folder: String, path: String, line: Option<u32>, from_pane: Option<String> },
    /// The viewer over a chat's Open in Code: the picture in Code beside the chat, as a click
    /// on it did before the viewer.
    PictureInCode { folder: String, path: String, from_pane: Option<String> },
    /// Add a folder: the folder browser, for the open tab's project (or the Folders list in
    /// Everything); `project` names another target.
    AddFolder { project: Option<Option<String>> },
    /// Take a folder off the open tab's project, or off the Folders list in Everything. No
    /// conversation is touched.
    RemoveFolder { path: String },
    /// The host's Folders list (`host/folder_listed`).
    ListFolder { path: String, listed: bool },
    /// The conversations found on the machine in these folders, for the Folders list.
    LoadFolderRows { folders: Vec<String> },
    /// Fetch the page of history before the oldest loaded (rule 6).
    LoadOlder { session_id: SessionId },
    /// Fetch an evicted row's body back by its span (rule 7).
    Rehydrate { session_id: SessionId, row_id: u64, from: u64, to: u64 },
    /// Write a message while the agent works: it waits as a chip and goes when the turn ends.
    Queue { session_id: SessionId, text: String, blocks: Vec<ContentBlock> },
    /// Tell the running turn now: the queued messages not yet told go to the supervisor as
    /// new information at its next step; running sub-agents go on.
    TellNow { session_id: SessionId },
    /// Drop a queued message, or send it now (stopping the running turn first).
    Unqueue { session_id: SessionId, index: usize },
    SendNow { session_id: SessionId, index: usize },
    /// Stop the running turn now and immediately send the earliest in-flight or queued message.
    InterruptAndSend { session_id: SessionId },
    /// Dictation into the composer: start listening, stop (keep the words), or throw them away.
    StartDictation,
    /// Dictation started in a specific session/pane (`dictation-queue` ON).
    StartDictationIn { session_id: SessionId, pane: String },
    /// Dictation into any non-composer text input or textarea (`dictation-everywhere` ON).
    StartFieldDictation { target_id: u64 },
    StopDictation { discard: bool },
    /// The finished words of dictation `generation` went into the box: they are taken (cleared).
    DictationTaken { generation: u32 },
    /// Clear the visible dictation error banner (global and/or per-session queue error).
    DismissDictationError { session_id: Option<SessionId> },
    /// Clear a non-composer field dictation error banner.
    DismissFieldDictationError { target_id: Option<u64> },
    /// Clear the composer's inline config-option error banner for this session.
    DismissConfigError { session_id: SessionId },
    /// Open the new-session picker (the chat's `/new`).
    OpenPicker,
    /// Stop a chat's agent; the chat stays, greyed. A working chat asks first (`confirmed` after).
    ShutdownChat { session_id: SessionId, confirmed: bool },
    /// Put a chat away (shutting it down if it runs), with Undo. A working chat asks first.
    ArchiveChat { session_id: SessionId, confirmed: bool },
    /// Back from the archive into its folder.
    RestoreChat { session_id: SessionId },
    /// Keep running on or off: a ticked chat is never shut down for being idle.
    KeepRunning { session_id: SessionId, on: bool },
    /// The person's name for a chat; `None` or empty: the automatic name.
    RenameChat { session_id: SessionId, name: Option<String> },
    /// Start a shut-down chat's agent and open the chat.
    StartChat { session_id: SessionId },
    /// Fork a chat: a new chat with the same conversation, its agent ready and nothing sent,
    /// opened in a new pane to the right of the original's (else of the focused pane), focused (turn
    /// 104). The original and its pane are not touched; a pane lock never blocks it.
    ForkChat { session_id: SessionId },
    /// A log for this chat, with its history, without moving any pane (a restored pane asks).
    EnsureLog { session_id: SessionId },
    /// Show a chat in the focused pane (`None`), or in a new pane beside it.
    OpenIn { session_id: SessionId, dir: Option<wire::SplitDir> },
    /// Split a pane (a new empty pane beside it), or close it (the chat keeps running in the list).
    PaneSplit { pane: String, dir: wire::SplitDir },
    PaneClose { pane: String },
    /// Float a pane out of the layout, or put a floating one back where it came from.
    FloatPane { pane: String },
    /// The projects, tabs and layouts changed: the host keeps them.
    SaveWorkspace(wire::Workspace),
    /// A page of Recent across the machine (`offset` 0 refreshes from the top).
    /// `query` is Recent's search; a change starts the list again from the top. (Terminal runs are
    /// never in it: the host leaves them out)
    LoadRecent { offset: u32, query: String, folders: Option<Vec<String>>, kind: Option<wire::AgentKind> },
    /// Bring a Claude Code or Codex conversation found on the machine into this manager and start it.
    ImportChat { source: String, id: String },
    /// "Add to this project": bring a conversation into the open tab's view, shut down,
    /// starting nothing. `source` is "chat" for a chat already here; `folder` is its folder, which
    /// joins the project (or the list, in Everything) if it is missing.
    BringIn { source: String, id: String, folder: String },
    /// "Remove from this project": the chat leaves this project's list and counts only;
    /// it keeps running, and stays in every other project and in Everything. `project` is its id.
    RemoveFromProject { session_id: SessionId, project: String },
    /// The removed bar's Undo: the chat is back in that project's list.
    UndoRemove { session_id: SessionId, project: String },
    /// The move-over's review answered with Keep all: the chats still under review stay on the list.
    KeepReview { project: String },
    /// "Get recent" on an empty folder: Recent, narrowed to that folder's conversations.
    GetRecent { folder: String },
    /// Read a conversation that can't be continued here (a terminal run, a Zed thread).
    OpenReadOnly { row: wire::RecentRow },
    /// Rewind to here: the person's message numbered `seq` (its first event), whose words are
    /// `text`. The thread shows what came before it and the box holds the words; nothing is sent yet.
    RewindTo { session_id: SessionId, seq: u64, text: String },
    /// The rewind bar's Cancel: the whole conversation back, the box as it was.
    RewindCancel { session_id: SessionId },
    /// Read a chat's earlier branch, by its record (`<chat>~<n>`), read only.
    OpenBranch { record: String },
    /// With `?debug=keys`: one composer key or input event, for the host's `state/key-events.log`.
    KeyLog(String),
    /// List a folder's subfolders for the new-session folder browser (`None`: home).
    ListDirs { path: Option<String>, hidden: bool },
    /// Create one subfolder inside an existing allowed directory (`file-browser-improvements`).
    CreateDir { parent: String, name: String, hidden: bool },
    /// Take finished sub-agents of a session off the rail (their cards stay in the thread).
    DismissSubagents { session_id: SessionId, children: Vec<String> },
    /// Show a sub-agent full width, or go back to its parent.
    OpenSubagent { session_id: SessionId },
    CloseSubagent,
    /// Settings: the tab's Settings view focused at a section (and a folder in Folders and
    /// projects), or a new one to the right of the focused pane.
    OpenSettings { section: Option<Section>, folder: Option<String> },
    /// The app-wide settings as they now are (`host/set_settings`).
    SetSettings(wire::AppSettings),
    /// Safe-Share: mark a project private, or unmark it (`ProjectOp::SetPrivate`).
    SetPrivate { id: String, private: bool },
    /// The Gateway's allowed hosts, the whole new list (`host/set_allowed_hosts`): held for Allow.
    SetAllowedHosts(Vec<String>),
    /// A folder's own folding (`host/set_folder_prefs`); `None` takes the app-wide value.
    SetFolderPrefs { folder: String, subagents: Option<wire::WhenDone>, tools: Option<wire::WhenDone> },
    /// "Check agent harness" (`host/check_agents`, behind `agent-guidance`): find the agents and their sign-in again.
    CheckAgents,
    /// The project editor for a project (from Settings' Folders and projects).
    EditProject(String),
    /// Delete a project: asked first (`confirmed` false opens the confirmation); confirmed,
    /// the page drops it and its tabs here and the host deletes it for every window. Its folders,
    /// chats and folder settings are untouched.
    /// `stop_services`: its services stopped as well (asked in the same question; the services page).
    DeleteProject { id: String, confirmed: bool, stop_services: bool },
    /// A sub-agent's own record, read-only, in the focused pane (or a new one to the right): its
    /// task, every step and its result; nothing is started.
    ShowSubagent { parent: SessionId, child: SessionId, right: bool },
}

/// Dictation as the composer shows it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Dictation {
    pub listening: bool,
    /// Waiting for the browser to open the microphone (its permission prompt, the first time).
    pub asking: bool,
    /// The microphone's level, 0–1, for the meter.
    pub level: f32,
    /// The words so far (replaced as they come), and whether they are the last.
    pub text: String,
    pub done: bool,
    pub error: Option<String>,
    /// Bumped at each start, so the composer knows a new dictation began.
    pub generation: u32,
    /// The finished words went into the box (taken once, by the box that started it): they are
    /// cleared, and nothing more from this dictation is shown, so no box put on the page later can
    /// put them in again.
    pub taken: bool,
    /// Dictation was asked for with no model chosen: the composer says to choose one in Settings.
    pub needs_model: bool,
    /// The microphone opened only after the hold was released, so nothing was recorded (`mic-opened-too-late`):
    /// the composer says so.
    pub opened_late: bool,
    /// True ONLY when this generation was explicitly discarded (`StopDictation { discard: true }`),
    /// so under `dictation-queue` the composer reverts live interim text on explicit Escape/discard
    /// and NEVER on normal `Recording -> Transcribing` release (``).
    pub discarded: bool,
    /// True once the first real audio frame has arrived for this generation (`dictation-fast-start`):
    /// distinguishes amber `Opening mic…` (`false`) from red pulsing `Recording` (`true`).
    pub receiving_audio: bool,
    /// True when `asking` has lasted > 800 ms (`dictation-fast-start`), surfacing the browser
    /// permission prompt hint instead of a short `Opening mic…` indicator.
    pub slow_open: bool,
}

/// The connection to the host, as the status line shows it.
#[derive(Debug, Clone, PartialEq)]
pub enum LinkState {
    Connecting,
    Open { address: String },
    Closed { reason: String },
}

/// Where the open session's turn is.
#[derive(Debug, Clone, PartialEq)]
pub enum TurnState {
    Idle,
    Running,
    /// Cancel sent; waiting for the agent's `cancelled` stop reason.
    Stopping,
    Ended(StopReason),
}

/// A chat's sub-agents working besides its own turn, where this page can stop them: not shut down, archived or
/// read-only here (see `SessionLog::others_working`). Background commands are not counted: nothing over ACP v1
/// stops one, so Stop shows only while there is a reply or a sub-agent to stop (spike-the-agent-chat-stopping.md,
/// turn 129).
fn others_working_of(entry: &SessionEntry, read_only: bool) -> bool {
    !read_only && entry.archived_at.is_none() && entry.state != wire::SessionState::Closed && entry.agents_working() > 0
}

/// Where a tool call is, as its card says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolLine {
    Pending,
    /// The agent asked permission; the gate is open on the card. Until answered it holds the turn.
    WaitingForApproval,
    Running,
    Completed,
    Failed,
    /// Asked for approval and never run: refused, or the turn ended first.
    NotRun,
}

impl ToolLine {
    pub fn words(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::WaitingForApproval => "waiting for approval",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::NotRun => "not run",
        }
    }

    /// The card after an ACP status arrives. A call that was waiting for approval and then
    /// "fails" never ran: the library fails a refused or cancelled call.
    fn after(self, status: &ToolCallStatus) -> Self {
        match (self, status) {
            (Self::WaitingForApproval | Self::NotRun, ToolCallStatus::Failed) => Self::NotRun,
            (Self::WaitingForApproval, ToolCallStatus::Pending) => Self::WaitingForApproval,
            (_, ToolCallStatus::Pending) => Self::Pending,
            (_, ToolCallStatus::InProgress) => Self::Running,
            (_, ToolCallStatus::Completed) => Self::Completed,
            (_, ToolCallStatus::Failed) => Self::Failed,
            (s, _) => s,
        }
    }
}

/// An edit's change, as the agent described it (ACP `diff` content).
#[derive(Debug, Clone, PartialEq)]
pub struct DiffContent {
    pub path: String,
    pub old: Option<String>,
    pub new: String,
}

/// An open permission request on a card.
#[derive(Debug, Clone, PartialEq)]
pub struct Gate {
    pub request_id: RequestId,
    pub options: Vec<PermissionOption>,
    /// What the built-in agent says the call is: `edit`, `command` or `other` (empty for other agents).
    pub category: String,
    pub tool: String,
    pub command: Option<String>,
    /// When the gate opened (ms since epoch), for "waiting on you · 0:42" and countdowns.
    pub since_ms: f64,
    /// Authoritative server timeout window in seconds (`_meta.agentChatTimeoutSecs`), when server-timed.
    pub timeout_secs: Option<u64>,
    /// Authoritative server UTC epoch ms deadline (`_meta.agentChatDeadlineMs`), when server-timed.
    pub deadline_ms: Option<u64>,
    /// A card the Editor shaped with Pioneer's answers (its request's `_meta.pioneerCard`, set only by the Gateway).
    pub pioneer: bool,
    /// How the Gateway judged the command or read (`_meta.pioneerRisk`, only on a Pioneer card; `always-allow-by-risk`).
    pub risk: Option<wire::perms::RiskCard>,
    /// Owner-Only Break-Glass metadata (`_meta.pioneerBreakGlass`, `acp-clean-core`).
    pub break_glass: Option<wire::perms::BreakGlassInfo>,
    /// Honest inline folder exception metadata (`_meta.pioneerFolderGrant`).
    pub folder_grant: Option<wire::perms::InlineFolderGrantInfo>,
}

/// How a card's permission was settled.
#[derive(Debug, Clone, PartialEq)]
pub enum Settled {
    /// The person chose an option (its name and kind, e.g. "Always allow", `allow_always`).
    Answered { name: String, kind: String },
    /// A kept "always" answer answered it.
    Kept { rule: Rule },
    /// The Editor answered it under Pioneer's overrides (B): accept-all in this chat, or an always-allowed row.
    /// `auto`: answered without a card; else picked on the card (same words, no "auto").
    Pioneer { by: wire::perms::AnsweredBy, auto: bool },
}

/// One tool call, everything the agent said about it.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolInfo {
    pub id: String,
    pub title: String,
    pub kind: ToolKind,
    pub status: ToolLine,
    pub raw_input: Option<Value>,
    pub raw_output: Option<Value>,
    pub diffs: Vec<DiffContent>,
    pub text: Vec<String>,
    pub locations: Vec<(String, Option<u32>)>,
    pub gate: Option<Gate>,
    pub settled: Option<Settled>,
    /// A command's output as it streams (the adapters' `_meta.terminal_output(_delta)`).
    pub terminal: String,
    /// Its exit code, when the adapter reports one (`_meta.terminal_exit`).
    pub exit_code: Option<i64>,
    /// The output was dropped from memory far from the view; this many bytes are fetched back.
    pub evicted: Option<usize>,
    /// The pictures it returned, kept by the host: shown on the card from `/images/<file>`.
    pub images: Vec<wire::shows::ToolImage>,
    /// The background command it became (its terminal still open when its turn ended, or
    /// handed off), as the host last told (`wire::TASK_META`): its own status no longer says whether it runs.
    pub task: Option<wire::TaskEntry>,
    /// Redacted OS-protection auto-deny notice (`_meta.agentChatBlocked`, `perm-auto-deny-secret-roots`).
    pub blocked: Option<wire::perms::OsBlockedNotice>,
}

impl ToolInfo {
    pub(crate) fn new(id: String) -> Self {
        Self {
            id,
            title: String::new(),
            kind: ToolKind::Other,
            status: ToolLine::Pending,
            raw_input: None,
            raw_output: None,
            diffs: vec![],
            text: vec![],
            locations: vec![],
            gate: None,
            settled: None,
            terminal: String::new(),
            exit_code: None,
            evicted: None,
            images: vec![],
            task: None,
            blocked: None,
        }
    }

    /// A command in the background that has not ended yet.
    pub fn in_background(&self) -> bool {
        self.task.as_ref().is_some_and(|t| t.running())
    }

    /// The adapters' command output conventions (Zed's `_meta` keys): chunks to append, and the exit.
    fn read_meta(&mut self, meta: Option<&serde_json::Map<String, Value>>) {
        let Some(m) = meta else { return };
        let images = wire::shows::tool_images(Some(m));
        if !images.is_empty() {
            self.images = images;
        }
        for key in ["terminal_output_delta", "terminal_output"] {
            if let Some(d) = m.get(key).and_then(|o| o.get("data")).and_then(|d| d.as_str()) {
                self.terminal.push_str(d);
            }
        }
        if let Some(t) = wire::task_of(Some(m)) {
            self.task = Some(t);
        }
        if let Some(code) = m.get("terminal_exit").and_then(|e| e.get("exit_code")).and_then(|c| c.as_i64()) {
            self.exit_code = Some(code);
        }
        if let Some(notice) = wire::perms::os_blocked_of(Some(m)) {
            self.blocked = Some(notice);
            self.gate = None;
            self.status = ToolLine::NotRun;
            self.settled = Some(Settled::Pioneer { by: wire::perms::AnsweredBy::OsProtectionBlocked, auto: true });
        }
    }

    fn set_content(&mut self, content: &[ToolCallContent]) {
        self.diffs.clear();
        self.text.clear();
        for c in content {
            match c {
                ToolCallContent::Diff(d) => self.diffs.push(DiffContent {
                    path: d.path.display().to_string(),
                    old: d.old_text.clone(),
                    new: d.new_text.clone(),
                }),
                ToolCallContent::Content(c) => {
                    if let ContentBlock::Text(t) = &c.content {
                        self.text.push(t.text.clone());
                    }
                }
                _ => {}
            }
        }
    }

    fn merge(&mut self, f: &ToolCallUpdateFields) {
        if let Some(t) = &f.title {
            self.title = t.clone();
        }
        if let Some(k) = f.kind {
            self.kind = k;
        }
        if let Some(s) = &f.status {
            self.status = self.status.after(s);
            if matches!(s, ToolCallStatus::Completed | ToolCallStatus::Failed) {
                self.gate = None;
            }
        }
        if let Some(c) = &f.content {
            if !c.is_empty() {
                self.set_content(c);
            }
        }
        if let Some(l) = &f.locations {
            if !l.is_empty() {
                self.locations = l.iter().map(|l| (l.path.display().to_string(), l.line)).collect();
            }
        }
        if let Some(i) = &f.raw_input {
            self.raw_input = Some(i.clone());
        }
        if let Some(o) = &f.raw_output {
            self.raw_output = Some(o.clone());
        }
    }
}

/// A sub-agent's card in its parent's thread.
#[derive(Debug, Clone, PartialEq)]
pub struct SubagentInfo {
    pub session_id: SessionId,
    pub title: String,
    pub task: String,
    /// `running` or `idle`.
    pub state: String,
    pub stop: Option<String>,
    pub started_ms: f64,
    pub ended_ms: Option<f64>,
    /// Every run of this agent, first to newest: its first id, then each
    /// `<id>:generation:<n>` it picked up again in. Each run's steps are in its own log.
    pub runs: Vec<SessionId>,
    /// Started in the background (Claude's `async_launched`, JetBrains AIR's form until turn 111): it may work
    /// on after the reply. The protocol's own form does not say; nothing sets it now.
    pub background: bool,
}

impl SubagentInfo {
    /// The id of its newest run: whose steps and result the card shows.
    pub fn latest(&self) -> &SessionId {
        self.runs.last().unwrap_or(&self.session_id)
    }
}

/// One row of the thread.
#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    /// `mid_turn`: told to a running turn as new information; `atts`: its images and
    /// files.
    User { text: String, mid_turn: bool, atts: Vec<Att> },
    /// Mail the Gateway Service brought in: drawn as a card on the left, never as the owner's
    /// message.
    Mail { mail: wire::mail::MailMeta, mid_turn: bool },
    Agent { text: String },
    Thought { text: String },
    /// One tool call, one card, updated in place by its `toolCallId`.
    Tool(ToolInfo),
    /// The agent's plan, replaced whole on every update (one card per session, updated in place).
    Plan { entries: Vec<PlanEntry> },
    /// A sub-agent the agent launched; its own steps live in its own log.
    Subagent(SubagentInfo),
    /// The turn's end when it was not a plain end of turn: "stopped", refusal, limits.
    TurnEnd { reason: StopReason },
    /// An error the host or the agent returned, in their words.
    Error { text: String },
    /// A line the Editor marks in the chat (accept-all in this chat turned on or off), amber.
    Mark { text: String },
    /// A calm Gateway restart auto-wake notice (`_meta.agentChatSystem.kind == "restart-wake"`), blue.
    SystemWake { text: String, at_ms: Option<u64> },
    /// A session update kind this build does not draw yet, with its kind name.
    Unsupported { kind: String },
    /// A large body dropped from memory far from the view (rule 7); fetched back by its span when
    /// the reader comes near. `thought` says which kind it was.
    Evicted { thought: bool, bytes: usize },
}

/// What a person's message carried besides its words.
#[derive(Debug, Clone, PartialEq)]
pub enum Att {
    /// An image: its address (`/images/…` once recorded, a `data:` address as sent) and token.
    Image { src: String, token: String },
    /// A file: its name, size, and a note ("embedded", "outside the folder").
    File { name: String, note: String },
}

/// A message's non-text block as the bubble shows it, or `None` (an `@` reference already in its
/// words, or a kind with nothing to show).
pub fn att_of(block: &ContentBlock, text: &str) -> Option<Att> {
    let meta_of = |m: &Option<serde_json::Map<String, Value>>, k: &str| m.as_ref().and_then(|m| m.get("agentChat")).and_then(|a| a.get(k)).cloned();
    match block {
        ContentBlock::Image(i) => {
            let src = match wire::stored_image(block) {
                Some(f) => format!("{}/{f}", wire::IMAGES_PATH),
                None if !i.data.is_empty() => format!("data:{};base64,{}", i.mime_type, i.data),
                None => return None,
            };
            let token = meta_of(&i.meta, "token").and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
            Some(Att::Image { src, token })
        }
        ContentBlock::ResourceLink(l) => {
            if text.contains(&format!("@{}", l.name)) {
                return None;
            }
            let size = l.size.map(|s| crate::attach::human_size(s.max(0) as u64)).unwrap_or_default();
            let outside = l.description.as_deref() == Some("outside the session's folder");
            let note = match (size.is_empty(), outside) {
                (false, true) => format!("{size} · outside the folder"),
                (false, false) => size,
                (true, true) => "outside the folder".into(),
                (true, false) => String::new(),
            };
            Some(Att::File { name: l.name.clone(), note })
        }
        ContentBlock::Resource(r) => {
            let name = meta_of(&r.meta, "name").and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_else(|| match &r.resource {
                agent_client_protocol_schema::v1::EmbeddedResourceResource::TextResourceContents(t) => t.uri.rsplit('/').next().unwrap_or(&t.uri).to_owned(),
                agent_client_protocol_schema::v1::EmbeddedResourceResource::BlobResourceContents(b) => b.uri.rsplit('/').next().unwrap_or(&b.uri).to_owned(),
                _ => "file".into(),
            });
            let size = meta_of(&r.meta, "size").and_then(|v| v.as_u64()).map(crate::attach::human_size);
            Some(Att::File { name, note: size.map(|s| format!("{s} · embedded")).unwrap_or_else(|| "embedded".into()) })
        }
        _ => None,
    }
}

/// The page's clock, in ms since the epoch (the browser's).
pub fn now_ms() -> f64 {
    js_sys::Date::now()
}

/// A session's event log: the truth the thread renders from.
///
/// Each row is its own signal, so a streamed chunk appended to the last row re-renders that row
/// and nothing else (the chat design's buffering rule 4); adding a row touches only the list.
#[derive(Clone, Copy, PartialEq)]
pub struct SessionLog {
    pub entry: Signal<SessionEntry>,
    pub rows: Signal<Vec<Signal<Row>>>,
    pub turn: Signal<TurnState>,
    /// The agent's modes and the current one (from `session/new`, then `current_mode_update`).
    pub modes: Signal<Option<SessionModeState>>,
    /// The agent's own options (mode, model, effort, …), from `session/new`, then `config_option_update`.
    pub options: Signal<Option<Vec<agent_client_protocol_schema::v1::SessionConfigOption>>>,
    /// Sub-agents' own logs, by their session id.
    pub children: Signal<HashMap<String, SessionLog>>,
    /// Tool-call rows by their ACP `toolCallId`, so updates land on their card.
    tools: Signal<HashMap<String, Signal<Row>>>,
    plan: Signal<Option<Signal<Row>>>,
    subagent_rows: Signal<HashMap<String, Signal<Row>>>,
    /// Stable row ids, parallel to `rows` (not reactive: the list's own signal is).
    pub ids: CopyValue<Vec<u64>>,
    /// Each row's span of host sequence numbers (first, last), by row id, for fetching an evicted
    /// body back. Rows the page drew itself (the person's prompt) have none.
    pub spans: CopyValue<HashMap<u64, (u64, u64)>>,
    /// Tool rows' ids by `toolCallId`.
    tool_rows: CopyValue<HashMap<String, u64>>,
    next_id: CopyValue<u64>,
    /// The host sequence number of the event being applied, if any.
    cur_seq: CopyValue<Option<u64>>,
    /// How many rows were ever put in front (older pages), for the list's anchor.
    pub prepended: CopyValue<usize>,
    /// History paging: the oldest sequence number loaded, whether older ones remain, a fetch running.
    pub oldest_seq: CopyValue<Option<u64>>,
    pub has_more: Signal<bool>,
    /// When the oldest event this log holds happened (ms), when the host stamped it.
    oldest_at: CopyValue<Option<f64>>,
    /// A sub-agent's latest update, held while its card is in the history not loaded yet (its chat's
    /// older pages): applied to the card when that page comes (see `card_is_older`).
    held_subs: CopyValue<HashMap<String, agent_client_protocol_schema::v1::SubagentUpdate>>,
    pub loading_older: Signal<bool>,
    /// The session's history has been asked for (once per log).
    pub history_asked: CopyValue<bool>,
    /// The newest page has been asked for and has not come yet: live updates wait for it, so an
    /// agent's replay that arrives first (Codex's `session/load`) is not shown twice.
    pub awaiting_history: CopyValue<bool>,
    buffered: CopyValue<Vec<(SessionUpdate, Option<u64>, Option<f64>, bool)>>,
    /// The event being applied was told mid-turn.
    cur_mid: CopyValue<bool>,
    /// The highest host sequence number applied: an update at or below it is already shown.
    newest_seq: CopyValue<Option<u64>>,
    /// Messages written while the agent works, sent in order when the turn ends. The host holds
    /// the queue (every page shows the same, and it sends them once); this is its copy.
    pub queue: Signal<Vec<String>>,
    /// The host's id of each queued message, parallel to `queue`.
    pub queue_ids: CopyValue<Vec<String>>,
    /// Each queued message's attachments (its pictures, files and `@` paths), parallel to `queue`:
    /// one taken back by Esc comes back into the box with them.
    pub queue_blocks: CopyValue<Vec<Vec<agent_client_protocol_schema::v1::ContentBlock>>>,
    /// Which queued messages were told mid-turn, parallel to `queue`.
    pub queue_mid: Signal<Vec<bool>>,
    /// Which queued messages are mail, by their sender, parallel to `queue`.
    pub queue_mail: Signal<Vec<Option<String>>>,
    /// Mid-turn steers currently in flight to the adapter, rendered directly in the thread.
    pub inflight_steers: Signal<Vec<wire::InflightSteer>>,
    /// Why they couldn't be told mid-turn, when they couldn't.
    pub queue_note: Signal<Option<String>>,
    /// Shown to read only (a terminal run, a Zed thread), and why.
    pub read_only: Signal<Option<String>>,
    /// The cards the person opened or closed, by each card's stable key (`folds.rs`), kept in the
    /// page's local storage per chat. Rows read it; they hold no open state of their own.
    pub folds: Signal<crate::folds::Folds>,
    /// When each row's first and last events happened (ms), by row id; events recorded before the
    /// host stamped them have none, and so neither do their rows.
    pub ats: CopyValue<HashMap<u64, (f64, f64)>>,
    /// The time of the event being applied, if it has one.
    cur_at: CopyValue<Option<f64>>,
    /// The thread's filter: `None` shows everyone.
    pub who: Signal<Option<Who>>,
    /// Folds are kept in the browser's storage ("remember what I open or close"; the page's own).
    pub keep: Signal<bool>,
    /// A sub-agent's title and task from its parent's entry, as the host read them.
    pub about: Signal<Option<crate::wire::SubagentAbout>>,
    /// The message not sent yet: the chat's, not one box's, so every box showing the chat
    /// shows it and it outlives any of them; kept in the page's local storage (`drafts.rs`).
    pub draft: Signal<crate::drafts::Draft>,
    /// Up in an empty box (prompt recall): which prompt back is shown (1 = the latest) and what was
    /// put in. The chat's, as the text it put in is; it steers Up and Down only while the draft still
    /// holds exactly that.
    pub recall: Signal<Option<(usize, String)>>,
    /// A dictation going into this chat's draft: what the draft held and the selection range
    /// `[start..end]` where the words go in, for the dictation it belongs to (its generation).
    /// Kept here, so a box put back mid-dictation goes on from it rather than putting the words
    /// so far in twice.
    pub dictation_base: Signal<Option<(crate::dictation_queue::DictationAnchor, u32)>>,
    /// Number of queued voice dictation clips currently transcribing/waiting for this session (`dictation-queue`).
    pub dictation_pending: Signal<usize>,
    /// Latest queued dictation error for this session, if any (`dictation-queue`).
    pub dictation_error: Signal<Option<String>>,
    /// Latest config-option error (e.g. rejected model/effort switch) for this session, shown inline in the composer.
    pub config_error: Signal<Option<String>>,
    /// Target UTF-8 byte caret position signaled when queued dictation commits or reverts into `draft`
    /// Each mounted composer tracks `last_applied_seq` so
    /// every pane showing this chat applies a commit strictly once.
    pub dictation_caret: Signal<Option<DictationCaret>>,
    /// The last turn ended and nothing was drawn since: an agent's words now are a reply of its own between
    /// turns (Claude's, when a background command ends), not more of the last one.
    closed: CopyValue<bool>,
    /// The `messageId` of the agent's last words, when its adapter gives one.
    last_message: CopyValue<Option<String>>,
    /// The last user message's `message_id`, so distinct back-to-back mid-turn steers never merge
    /// into a single bubble even when their sequence numbers are adjacent.
    last_user_msg_id: CopyValue<Option<String>>,
    /// The running turn is held open only by background agents it started (the host's
    /// `TurnNote.held`: Claude's own answer is in): the chat counts as idle, and a message goes
    /// straight in as a new prompt. Reset at each prompt and turn end.
    pub held: Signal<bool>,
    /// A rewind being made, until the message is sent or Cancel.
    pub rewind: Signal<Option<Rewinding>>,
    /// Pages Codex asked to show in a turn that just ended live, each with its message's key
    /// (`<session>|<first seq>|<path>`): the chat's pane opens them beside it once, then empties this.
    pub shows: Signal<Vec<(wire::shows::VisRef, String)>>,
}

/// Monotonic post-commit dictation caret/selection target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DictationCaret {
    pub seq: u64,
    pub byte_offset: usize,
    pub selection_end: usize,
    pub spliced_at_anchor: bool,
}

/// A rewind being made: the person chose Rewind to here on his message numbered `seq`; the
/// thread shows only what came before it and the box holds the message, until he sends (the chat is
/// rewound, then the message goes) or cancels (`draft`, the box as it was, back).
#[derive(Debug, Clone, PartialEq)]
pub struct Rewinding {
    pub seq: u64,
    pub draft: crate::drafts::Draft,
}

/// Whose steps the thread shows.
#[derive(Debug, Clone, PartialEq)]
pub enum Who {
    Supervisor,
    /// A sub-agent, by its session id.
    Sub(String),
}

fn text_of(block: &ContentBlock) -> Option<&str> {
    match block {
        ContentBlock::Text(t) => Some(&t.text),
        _ => None,
    }
}

impl SessionLog {
    /// Folds are kept per chat only while `keep` is on ("remember what I open or close", Settings);
    /// with it off, the chat starts at the defaults and nothing is written.
    pub fn with_keep(mut self, keep: Signal<bool>) -> Self {
        self.keep = keep;
        if !*keep.peek() {
            let mut f = self.folds;
            f.set(crate::folds::Folds::default());
        }
        self
    }

    /// A new, empty log for a session the host has just started or opened.
    pub fn new(entry: SessionEntry) -> Self {
        let folds = crate::folds::load(&entry.session_id.0);
        let draft = crate::drafts::load(&entry.session_id.0);
        let modes = entry.modes.clone();
        let options = entry.config_options.clone();
        Self {
            entry: Signal::new(entry),
            rows: Signal::new(Vec::new()),
            turn: Signal::new(TurnState::Idle),
            modes: Signal::new(modes),
            options: Signal::new(options),
            children: Signal::new(HashMap::new()),
            tools: Signal::new(HashMap::new()),
            plan: Signal::new(None),
            subagent_rows: Signal::new(HashMap::new()),
            ids: CopyValue::new(Vec::new()),
            spans: CopyValue::new(HashMap::new()),
            tool_rows: CopyValue::new(HashMap::new()),
            next_id: CopyValue::new(1),
            cur_seq: CopyValue::new(None),
            prepended: CopyValue::new(0),
            oldest_seq: CopyValue::new(None),
            has_more: Signal::new(false),
            oldest_at: CopyValue::new(None),
            held_subs: CopyValue::new(HashMap::new()),
            loading_older: Signal::new(false),
            history_asked: CopyValue::new(false),
            awaiting_history: CopyValue::new(false),
            buffered: CopyValue::new(Vec::new()),
            cur_mid: CopyValue::new(false),
            newest_seq: CopyValue::new(None),
            queue: Signal::new(Vec::new()),
            queue_ids: CopyValue::new(Vec::new()),
            queue_blocks: CopyValue::new(Vec::new()),
            queue_mid: Signal::new(Vec::new()),
            queue_mail: Signal::new(Vec::new()),
            inflight_steers: Signal::new(Vec::new()),
            queue_note: Signal::new(None),
            read_only: Signal::new(None),
            folds: Signal::new(folds),
            ats: CopyValue::new(HashMap::new()),
            cur_at: CopyValue::new(None),
            who: Signal::new(None),
            keep: Signal::new(true),
            about: Signal::new(None),
            draft: Signal::new(draft),
            recall: Signal::new(None),
            dictation_base: Signal::new(None),
            dictation_pending: Signal::new(0),
            dictation_error: Signal::new(None),
            config_error: Signal::new(None),
            dictation_caret: Signal::new(None),
            closed: CopyValue::new(false),
            last_message: CopyValue::new(None),
            last_user_msg_id: CopyValue::new(None),
            held: Signal::new(false),
            shows: Signal::new(Vec::new()),
            rewind: Signal::new(None),
        }
    }

    /// Signal a monotonic post-commit dictation caret offset to any mounted composer showing this chat.
    pub fn set_dictation_caret(&self, byte_offset: usize, spliced_at_anchor: bool) {
        self.set_dictation_selection(byte_offset, byte_offset, spliced_at_anchor);
    }

    /// Signal a monotonic post-commit/revert dictation selection range to any mounted composer showing this chat.
    pub fn set_dictation_selection(&self, start_byte: usize, end_byte: usize, spliced_at_anchor: bool) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);
        let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
        let end_byte = end_byte.max(start_byte);
        let mut c = self.dictation_caret;
        c.set(Some(DictationCaret { seq, byte_offset: start_byte, selection_end: end_byte, spliced_at_anchor }));
    }

    /// The chat was rewound to the person's message numbered `seq`: its rows from that message
    /// on go (they are the earlier branch now), and what it says next is numbered from `seq`.
    pub fn truncate_from(&self, seq: u64) {
        let cut = {
            let spans = self.spans.peek();
            let ids = self.ids.peek();
            ids.iter().position(|id| spans.get(id).is_some_and(|(first, _)| *first >= seq))
        };
        if let Some(i) = cut {
            let mut ids = self.ids;
            let gone: std::collections::HashSet<u64> = ids.write().drain(i..).collect();
            let mut rows = self.rows;
            let removed: Vec<Signal<Row>> = rows.write().drain(i..).collect();
            let mut spans = self.spans;
            spans.write().retain(|id, _| !gone.contains(id));
            let mut ats = self.ats;
            ats.write().retain(|id, _| !gone.contains(id));
            let mut tool_rows = self.tool_rows;
            tool_rows.write().retain(|_, id| !gone.contains(id));
            let mut tools = self.tools;
            tools.write().retain(|_, sig| !removed.contains(sig));
            let mut subs = self.subagent_rows;
            subs.write().retain(|_, sig| !removed.contains(sig));
            let mut plan = self.plan;
            if plan.peek().is_some_and(|p| removed.contains(&p)) {
                plan.set(None);
            }
        }
        // Told twice (the host's list and its answer to this page come apart, in either order): the second
        // finds nothing from that message on and changes nothing, so a message sent in between stays.
        if cut.is_some() || self.newest_seq.peek().is_some_and(|n| n >= seq) {
            let mut newest = self.newest_seq;
            newest.set(seq.checked_sub(1));
        }
        if cut.is_some() {
            let mut turn = self.turn;
            turn.set(TurnState::Idle);
        }
    }

    /// Change the unsent message: every box showing the chat follows, and it is kept in the page's
    /// local storage. The only place a draft is written (a box's [`crate::drafts::Field`]s come here).
    pub fn edit_draft(&self, f: impl FnOnce(&mut crate::drafts::Draft)) {
        let mut s = self.draft;
        let mut d = s.peek().clone();
        f(&mut d);
        if *s.peek() != d {
            crate::drafts::save(&self.entry.peek().session_id.0, &d);
            s.set(d);
        }
    }

    /// Another window of this browser changed it (the storage event); an image held here whose
    /// token is still in its text stays (`Draft:taken_from`).
    pub fn replace_draft(&self, d: crate::drafts::Draft) {
        let mut s = self.draft;
        let d = s.peek().taken_from(d);
        if *s.peek() != d {
            s.set(d);
        }
    }

    /// When a row's first event happened, if known.
    pub fn at_of(&self, id: u64) -> Option<f64> {
        self.ats.peek().get(&id).map(|a| a.0)
    }

    /// The person's `n`th prompt back in this chat (1 = the latest), from its rows: the ones this
    /// page sent, another tab's, and the history after a reload. Scans from the end, on a key press.
    pub fn prompt_back(&self, n: usize) -> Option<String> {
        if n == 0 {
            return None;
        }
        self.rows
            .peek()
            .iter()
            .rev()
            .filter_map(|r| match &*r.peek() {
                Row::User { text, .. } if !text.trim().is_empty() => Some(text.clone()),
                _ => None,
            })
            .nth(n - 1)
    }

    /// The host's queue for this chat, as it now is.
    pub fn set_queue(&self, items: &[wire::Queued]) {
        let mut ids = self.queue_ids;
        ids.set(items.iter().map(|m| m.id.clone()).collect());
        let mut blocks = self.queue_blocks;
        blocks.set(items.iter().map(|m| m.blocks.clone()).collect());
        let mut q = self.queue;
        let texts: Vec<String> = items.iter().map(|m| m.text.clone()).collect();
        if *q.peek() != texts {
            q.set(texts);
        }
        let mut mid = self.queue_mid;
        let flags: Vec<bool> = items.iter().map(|m| m.mid_turn).collect();
        if *mid.peek() != flags {
            mid.set(flags);
        }
        let mut mail = self.queue_mail;
        let from: Vec<Option<String>> = items.iter().map(|m| m.mail.as_ref().map(|x| x.header.from.clone())).collect();
        if *mail.peek() != from {
            mail.set(from);
        }
    }

    pub fn set_inflight_steers(&self, steers: &[wire::InflightSteer]) {
        let mut s = self.inflight_steers;
        if *s.peek() != steers {
            s.set(steers.to_vec());
        }
    }

    pub fn set_queue_note(&self, note: Option<String>) {
        let mut n = self.queue_note;
        if *n.peek() != note {
            n.set(note);
        }
    }

    /// Esc's take-back: the latest queued message of the person's own (not told
    /// mid-turn already, not mail) goes back into the box, its text and attachments with it, joined to
    /// whatever the box holds so nothing is lost. Its index in the queue, for the host to drop it.
    pub fn take_back_latest(&self) -> Option<usize> {
        let i = crate::esc::latest_own(&self.queue_mid.peek(), &self.queue_mail.peek())?;
        let text = self.queue.peek().get(i).cloned()?;
        let blocks = self.queue_blocks.peek().get(i).cloned().unwrap_or_default();
        let back = crate::drafts::Draft::of_message(&text, &blocks);
        self.edit_draft(|d| d.take_back(back));
        Some(i)
    }

    /// A queued message gone from this page's copy at once (taken back), before the host's new queue
    /// comes, so a quick second Esc never takes the same one twice.
    pub fn forget_queued(&self, i: usize) {
        fn cut<T: Clone>(v: &[T], i: usize) -> Vec<T> {
            v.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, x)| x.clone()).collect()
        }
        let (mut q, mut ids, mut mid, mut mail, mut blocks) = (self.queue, self.queue_ids, self.queue_mid, self.queue_mail, self.queue_blocks);
        if i >= q.peek().len() {
            return;
        }
        let v = cut(&q.peek(), i);
        q.set(v);
        let v = cut(&ids.peek(), i);
        ids.set(v);
        let v = cut(&mid.peek(), i);
        mid.set(v);
        let v = cut(&mail.peek(), i);
        mail.set(v);
        let v = cut(&blocks.peek(), i);
        blocks.set(v);
    }

    /// The host's id of the queued message at `index`.
    pub fn queued_id(&self, index: usize) -> Option<String> {
        self.queue_ids.peek().get(index).cloned()
    }

    /// The host says a turn started (from this page or another).
    pub fn turn_running(&self) {
        let mut turn = self.turn;
        if !matches!(*turn.peek(), TurnState::Running | TurnState::Stopping) {
            turn.set(TurnState::Running);
        }
    }

    /// The host says the turn ended; once per turn, whichever page sent it.
    pub fn turn_note_ended(&self, stop: Option<StopReason>, error: Option<String>) {
        let action = {
            let cur = self.turn.peek().clone();
            resolve_turn_end(&cur, stop, error)
        };
        match action {
            TurnEndAction::Ignore => {}
            TurnEndAction::End(r) => self.turn_ended(r),
            TurnEndAction::Fail(e) => self.failed(e),
        }
    }

    /// Another tab of this browser changed this chat's folds (the storage event).
    pub fn replace_folds(&self, folds: crate::folds::Folds) {
        if !*self.keep.peek() {
            return;
        }
        let mut f = self.folds;
        if *f.peek() != folds {
            f.set(folds);
        }
    }

    /// The key of one fold of the row with id `row_id`: the row's first event, and the part.
    pub fn fold_key(&self, row_id: u64, part: &str) -> String {
        crate::folds::key(self.spans.peek().get(&row_id).map(|s| s.0), row_id, part)
    }

    /// Whether a fold is open: the person's choice, else `default`. Subscribes the reader.
    pub fn is_open(&self, key: &str, default: bool) -> bool {
        self.folds.read().open(key, default)
    }

    /// The person opened or closed a fold.
    pub fn set_open(&self, key: &str, open: bool) {
        let mut f = self.folds;
        f.write().set_open(key, open);
        if *self.keep.peek() {
            crate::folds::save(&self.entry.peek().session_id.0, &f.peek());
        }
    }

    /// A pager's page (`None`: collapsed). Subscribes the reader.
    pub fn page(&self, key: &str) -> Option<usize> {
        self.folds.read().page(key)
    }

    pub fn set_page(&self, key: &str, page: Option<usize>) {
        let mut f = self.folds;
        f.write().set_page(key, page);
        if *self.keep.peek() {
            crate::folds::save(&self.entry.peek().session_id.0, &f.peek());
        }
    }

    fn new_id(&self) -> u64 {
        let mut n = self.next_id;
        let id = *n.peek();
        n.set(id + 1);
        id
    }

    /// Note that row `id` holds the event being applied.
    fn touch_span(&self, id: u64) {
        if let Some(at) = *self.cur_at.peek() {
            let mut ats = self.ats;
            let mut w = ats.write();
            let e = w.entry(id).or_insert((at, at));
            e.0 = e.0.min(at);
            e.1 = e.1.max(at);
        }
        let Some(seq) = *self.cur_seq.peek() else { return };
        let mut spans = self.spans;
        let mut w = spans.write();
        let e = w.entry(id).or_insert((seq, seq));
        e.0 = e.0.min(seq);
        e.1 = e.1.max(seq);
    }

    fn push(&self, row: Row) -> Signal<Row> {
        let mut closed = self.closed;
        closed.set(false);
        let sig = Signal::new(row);
        let id = self.new_id();
        let mut ids = self.ids;
        ids.write().push(id);
        self.touch_span(id);
        let mut rows = self.rows;
        rows.write().push(sig);
        sig
    }

    /// The row id at an index.
    pub fn id_at(&self, i: usize) -> u64 {
        self.ids.peek().get(i).copied().unwrap_or(0)
    }

    /// Apply an update the host numbered `seq` (its place in the transcript of record).
    /// `at` is when it happened (the host's stamp, else now).
    pub fn apply_seq(&self, update: &SessionUpdate, seq: Option<u64>, at: Option<f64>) -> Option<(SessionId, String)> {
        self.apply_seq_mid(update, seq, at, false)
    }

    /// The same, for an event the host marked as told mid-turn (`wire::mid_turn_of`).
    pub fn apply_seq_mid(&self, update: &SessionUpdate, seq: Option<u64>, at: Option<f64>, mid: bool) -> Option<(SessionId, String)> {
        if seq.is_some() {
            if *self.awaiting_history.peek() {
                let mut b = self.buffered;
                b.write().push((update.clone(), seq, at, mid));
                return None;
            }
        }
        self.apply_at(update, seq, at, mid)
    }

    /// Apply a frame-coalesced text or thought chunk while preserving the exact `(first_seq,
    /// last_seq)` and `(first_at, last_at)` span boundaries of the merged chunks.
    pub fn apply_coalesced_chunk(
        &self,
        update: &SessionUpdate,
        first_seq: Option<u64>,
        last_seq: Option<u64>,
        first_at: Option<f64>,
        last_at: Option<f64>,
        mid: bool,
    ) -> Option<(SessionId, String)> {
        if !*self.awaiting_history.peek() {
            if let Some(s) = first_seq {
                if self.newest_seq.peek().is_some_and(|n| s <= n) {
                    // Already covered by an earlier event or history page: do not advance
                    // `newest_seq` to `last_seq` when the coalesced payload was skipped.
                    return None;
                }
            }
        }
        let r = self.apply_seq_mid(update, first_seq, first_at, mid);
        if !*self.awaiting_history.peek() && (last_seq != first_seq || last_at != first_at) {
            if let Some(s) = last_seq {
                let advance = self.newest_seq.peek().is_none_or(|n| s > n);
                if advance {
                    let mut n = self.newest_seq;
                    n.set(Some(s));
                }
            }
            if let Some(id) = self.ids.peek().last().copied() {
                let mut cur_seq = self.cur_seq;
                let mut cur_at = self.cur_at;
                cur_seq.set(last_seq);
                cur_at.set(last_at);
                self.touch_span(id);
                cur_seq.set(None);
                cur_at.set(None);
            }
        }
        r
    }

    /// The highest recorded sequence number already applied to this log, if any.
    pub fn newest_recorded_seq(&self) -> Option<u64> {
        *self.newest_seq.peek()
    }

    fn apply_at(&self, update: &SessionUpdate, seq: Option<u64>, at: Option<f64>, mid: bool) -> Option<(SessionId, String)> {
        let mut cur = self.cur_at;
        cur.set(at);
        let mut m = self.cur_mid;
        m.set(mid);
        let r = self.apply_recorded(update, seq);
        cur.set(None);
        m.set(false);
        r
    }

    /// Apply one numbered event now (a history page's, or a live one once the page is in), unless
    /// it is already shown.
    fn apply_recorded(&self, update: &SessionUpdate, seq: Option<u64>) -> Option<(SessionId, String)> {
        if let Some(s) = seq {
            if self.newest_seq.peek().is_some_and(|n| s <= n) {
                return None;
            }
            let mut n = self.newest_seq;
            n.set(Some(s));
        }
        let mut cur = self.cur_seq;
        cur.set(seq);
        let r = self.apply(update);
        cur.set(None);
        r
    }

    /// Apply a page of recorded events, oldest first, at the end (the newest page, on opening a
    /// session) and return the sub-agents they announce.
    pub fn load_events(&self, events: &[wire::HistoryEvent], has_more: bool) -> Vec<(SessionId, String)> {
        let mut children = Vec::new();
        // Where this history starts, known before its events are applied (`card_is_older` reads it).
        self.note_oldest(events, has_more);
        for e in events {
            if let Some(n) = &e.update {
                if let Some(c) = self.apply_at(&n.update, Some(e.seq), wire::at_of(n), wire::mid_turn_of(n)) {
                    children.push(c);
                }
            } else if let Some(r) = e.turn_end {
                self.mark_turn_end(r, Some(e.seq));
            }
        }
        let mut oldest = self.oldest_seq;
        if let Some(first) = events.first() {
            oldest.set(Some(first.seq));
        }
        let mut more = self.has_more;
        more.set(has_more);
        if let Some(last) = events.last() {
            let mut n = self.newest_seq;
            if n.peek().is_none_or(|v| last.seq > v) {
                n.set(Some(last.seq));
            }
        }
        // Then what arrived live while the page was on its way, minus what it already held.
        let mut aw = self.awaiting_history;
        if *aw.peek() {
            aw.set(false);
            let mut b = self.buffered;
            let held = std::mem::take(&mut *b.write());
            for (u, seq, at, mid) in held {
                if let Some(c) = self.apply_at(&u, seq, at, mid) {
                    children.push(c);
                }
            }
        }
        children
    }

    /// The first event this log has not shown: where a reconnected page asks the host to go on from.
    pub fn next_seq(&self) -> u64 {
        self.newest_seq.peek().map_or(0, |n| n + 1)
    }

    /// What the host recorded while the page was away (it connected again): applied after what is
    /// shown, each event once. Returns the sub-agents they announce.
    pub fn catch_up(&self, events: &[wire::HistoryEvent]) -> Vec<(SessionId, String)> {
        let mut children = Vec::new();
        for e in events {
            if let Some(n) = &e.update {
                if let Some(c) = self.apply_at(&n.update, Some(e.seq), wire::at_of(n), wire::mid_turn_of(n)) {
                    children.push(c);
                }
            } else if let Some(r) = e.turn_end {
                if self.newest_seq.peek().is_some_and(|n| e.seq <= n) {
                    continue;
                }
                let mut n = self.newest_seq;
                n.set(Some(e.seq));
                self.mark_turn_end(r, Some(e.seq));
            }
        }
        children
    }

    /// The host no longer runs this chat's turn (it restarted, or the turn ended while the page was
    /// away): shown as a reload would show it, no turn running and no gate open.
    pub fn turn_gone(&self) {
        if !matches!(*self.turn.peek(), TurnState::Running | TurnState::Stopping) {
            return;
        }
        for sig in self.tools.peek().values() {
            let mut sig = *sig;
            let open = matches!(&*sig.peek(), Row::Tool(t) if t.gate.is_some());
            if open {
                if let Row::Tool(t) = &mut *sig.write() {
                    t.gate = None;
                    if t.status == ToolLine::WaitingForApproval {
                        t.status = ToolLine::NotRun;
                    }
                }
            }
        }
        let mut turn = self.turn;
        turn.set(TurnState::Idle);
        self.set_held(false);
    }

    /// Put an older page in front: its rows are built apart, then spliced before the first row.
    /// Returns the sub-agents it announces.
    pub fn prepend_events(&self, events: &[wire::HistoryEvent], has_more: bool) -> Vec<(SessionId, String)> {
        let scratch = SessionLog::new(self.entry.peek().clone());
        let children = scratch.load_events(events, has_more);
        let new_rows: Vec<Signal<Row>> = scratch.rows.peek().clone();
        let n = new_rows.len();
        // Fresh ids for the scratch rows, so they never collide with this log's.
        let scratch_ids = scratch.ids.peek().clone();
        let mut map = HashMap::new();
        let mut fresh = Vec::with_capacity(n);
        for old in scratch_ids {
            let id = self.new_id();
            map.insert(old, id);
            fresh.push(id);
        }
        {
            let mut spans = self.spans;
            let mut w = spans.write();
            for (old, span) in scratch.spans.peek().iter() {
                if let Some(id) = map.get(old) {
                    w.insert(*id, *span);
                }
            }
            let mut ats = self.ats;
            let mut aw = ats.write();
            for (old, at) in scratch.ats.peek().iter() {
                if let Some(id) = map.get(old) {
                    aw.insert(*id, *at);
                }
            }
        }
        {
            let mut tools = self.tools;
            let mut tw = tools.write();
            let mut trows = self.tool_rows;
            let mut trw = trows.write();
            for (k, v) in scratch.tools.peek().iter() {
                tw.entry(k.clone()).or_insert(*v);
            }
            for (k, v) in scratch.tool_rows.peek().iter() {
                if let Some(id) = map.get(v) {
                    trw.entry(k.clone()).or_insert(*id);
                }
            }
            let mut subs = self.subagent_rows;
            let mut sw = subs.write();
            for (k, v) in scratch.subagent_rows.peek().iter() {
                sw.entry(k.clone()).or_insert(*v);
            }
            // Updates for cards older still wait on; this log's own (from newer pages) are the later.
            let mut held = self.held_subs;
            let mut hw = held.write();
            for (k, v) in scratch.held_subs.peek().iter() {
                hw.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        // The updates held for cards this page brought in: applied to them now.
        let arrived: Vec<agent_client_protocol_schema::v1::SubagentUpdate> = {
            let rows = self.subagent_rows.peek();
            let mut held = self.held_subs;
            let mut hw = held.write();
            let ids: Vec<String> = hw.keys().filter(|k| rows.contains_key(*k)).cloned().collect();
            ids.into_iter().filter_map(|k| hw.remove(&k)).collect()
        };
        for u in arrived {
            self.subagent(&u);
        }
        let mut ids = self.ids;
        ids.write().splice(0..0, fresh);
        let mut pre = self.prepended;
        let total = *pre.peek() + n;
        pre.set(total);
        let mut rows = self.rows;
        rows.write().splice(0..0, new_rows);
        let mut oldest = self.oldest_seq;
        if let Some(first) = events.first() {
            oldest.set(Some(first.seq));
        }
        let mut more = self.has_more;
        more.set(has_more);
        self.note_oldest(events, has_more);
        children
    }

    /// The history's extent: whether older events remain, and when the oldest one held happened.
    fn note_oldest(&self, events: &[wire::HistoryEvent], has_more: bool) {
        let mut more = self.has_more;
        if *more.peek() != has_more {
            more.set(has_more);
        }
        if let Some(at) = events.iter().find_map(|e| e.update.as_ref().and_then(wire::at_of)) {
            let mut o = self.oldest_at;
            if o.peek().is_none_or(|v| at < v) {
                o.set(Some(at));
            }
        }
    }

    /// Whether an update names a sub-agent whose card is in this chat's older history, not loaded yet: it
    /// does not announce one (no title, no task; the protocol's first update for an unknown child
    /// announces it, a later one only changes it), older history remains, and the chat's list has the
    /// sub-agent as started before the oldest event this log holds. Such an update changes that card; it
    /// never draws a new one at the end (a load's current states,: six "background" rows and their
    /// "answered" chips under the last message).
    fn card_is_older(&self, s: &agent_client_protocol_schema::v1::SubagentUpdate) -> bool {
        if !matches!(s.title, MaybeUndefined::Undefined) || !matches!(s.description, MaybeUndefined::Undefined) || !*self.has_more.peek() {
            return false;
        }
        let Some(oldest) = *self.oldest_at.peek() else { return false };
        let id = s.session_id.0.as_ref();
        self.entry
            .peek()
            .subagents
            .iter()
            .find(|c| c.is(id))
            .and_then(|c| crate::clock::parse_rfc3339(&c.started_at))
            // Its start is to the second; the oldest event's to the millisecond.
            .is_some_and(|secs| ((secs + 1) * 1000) as f64 <= oldest)
    }

    /// The body of an evicted row, rebuilt from its span's events.
    pub fn rehydrate(&self, id: u64, events: &[wire::HistoryEvent]) {
        let Some(i) = self.ids.peek().iter().position(|x| *x == id) else { return };
        let Some(mut sig) = self.rows.peek().get(i).copied() else { return };
        let scratch = SessionLog::new(self.entry.peek().clone());
        scratch.load_events(events, false);
        let current = sig.peek().clone();
        let found = scratch.rows.peek().iter().find_map(|r| {
            let r = r.peek().clone();
            match (&current, &r) {
                (Row::Evicted { thought: false, .. }, Row::Agent { .. }) => Some(r),
                (Row::Evicted { thought: true, .. }, Row::Thought { .. }) => Some(r),
                (Row::Tool(a), Row::Tool(b)) if a.id == b.id => Some(r),
                _ => None,
            }
        });
        if let Some(r) = found {
            sig.set(r);
        }
    }

    /// Drop a large body from memory (rule 7); its span is kept to fetch it back. Returns whether
    /// anything was dropped.
    pub fn evict(&self, i: usize) -> bool {
        const LARGE: usize = 4096;
        let Some(mut sig) = self.rows.peek().get(i).copied() else { return false };
        let id = self.id_at(i);
        if !self.spans.peek().contains_key(&id) {
            return false;
        }
        let replacement = match &*sig.peek() {
            Row::Agent { text } if text.len() > LARGE => Some(Row::Evicted { thought: false, bytes: text.len() }),
            Row::Thought { text } if text.len() > LARGE => Some(Row::Evicted { thought: true, bytes: text.len() }),
            Row::Tool(t) => {
                let out = t.raw_output.as_ref().map(|o| o.to_string().len()).unwrap_or(0) + t.terminal.len();
                (out > LARGE && t.evicted.is_none()).then(|| {
                    let mut t = t.clone();
                    t.raw_output = None;
                    t.terminal.clear();
                    t.evicted = Some(out);
                    Row::Tool(t)
                })
            }
            _ => None,
        };
        match replacement {
            Some(r) => {
                sig.set(r);
                true
            }
            None => false,
        }
    }

    /// Whether the row at `i` waits for its body to come back.
    pub fn is_evicted(&self, i: usize) -> bool {
        self.rows.peek().get(i).is_some_and(|s| matches!(&*s.peek(), Row::Evicted { .. } | Row::Tool(ToolInfo { evicted: Some(_), .. })))
    }

    /// A row's span of host sequence numbers.
    pub fn span(&self, id: u64) -> Option<(u64, u64)> {
        self.spans.peek().get(&id).copied()
    }

    /// Append streamed text to the last row if it is the same kind, else start a new row.
    fn append(&self, text: &str, thought: bool) {
        let last = if *self.closed.peek() { None } else { self.rows.peek().last().copied() };
        if let Some(mut sig) = last {
            let mut row = sig.write();
            match (&mut *row, thought) {
                (Row::Agent { text: t }, false) | (Row::Thought { text: t }, true) => {
                    t.push_str(text);
                    let id = self.ids.peek().last().copied().unwrap_or(0);
                    drop(row);
                    self.touch_span(id);
                    return;
                }
                _ => {}
            }
        }
        self.push(if thought { Row::Thought { text: text.into() } } else { Row::Agent { text: text.into() } });
    }

    /// The person's own prompt, as sent.
    pub fn push_user(&self, text: String) {
        self.push_user_with(text, vec![]);
    }

    /// The person's message with what it carries.
    pub fn push_user_with(&self, text: String, atts: Vec<Att>) {
        let mut cur = self.cur_at;
        cur.set(Some(now_ms()));
        self.push(Row::User { text, mid_turn: false, atts });
        cur.set(None);
        let mut turn = self.turn;
        turn.set(TurnState::Running);
        self.set_held(false);
    }

    /// The host says the running turn is held open only by its background agents, or no longer.
    pub fn set_held(&self, v: bool) {
        let mut r = self.held;
        if *r.peek() != v {
            r.set(v);
        }
    }

    /// Held: running for the host, idle for the person.
    pub fn held_open(&self) -> bool {
        *self.held.read() && matches!(*self.turn.read(), TurnState::Running)
    }

    /// Its own turn over, and some of its sub-agents still working (turns 127, 129): Stop and Esc Esc still stop
    /// them, as when Codex does not wait for its sub-agent. Background commands alone don't count (Stop can't
    /// reach them; `spike-the-agent-chat-stopping.md`). Not for a chat shut down, archived or read-only here.
    pub fn others_working(&self) -> bool {
        others_working_of(&self.entry.read(), self.read_only.read().is_some())
    }

    /// Whether Stop (and Esc Esc) has something to stop now: a turn running (held open too), or its others still
    /// working. Read without subscribing, for a key handler.
    pub fn stoppable_now(&self) -> bool {
        matches!(*self.turn.peek(), TurnState::Running) || others_working_of(&self.entry.peek(), self.read_only.peek().is_some())
    }

    /// The card of a tool call, made on first sight.
    fn tool(&self, id: &str) -> Signal<Row> {
        let found = self.tools.peek().get(id).copied();
        match found {
            Some(sig) => {
                if let Some(rid) = self.tool_rows.peek().get(id).copied() {
                    self.touch_span(rid);
                }
                sig
            }
            None => {
                let sig = self.push(Row::Tool(ToolInfo::new(id.to_owned())));
                let rid = self.ids.peek().last().copied().unwrap_or(0);
                let mut tr = self.tool_rows;
                tr.write().insert(id.to_owned(), rid);
                let mut tools = self.tools;
                tools.write().insert(id.to_owned(), sig);
                sig
            }
        }
    }

    fn edit_tool(&self, id: &str, f: impl FnOnce(&mut ToolInfo)) {
        let mut sig = self.tool(id);
        if let Row::Tool(t) = &mut *sig.write() {
            f(t);
        }
    }

    /// Apply one ACP session update, as it arrives. A new sub-agent's id is returned, so the mount
    /// can give it a log of its own.
    pub fn apply(&self, update: &SessionUpdate) -> Option<(SessionId, String)> {
        match update {
            SessionUpdate::AgentMessageChunk(c) => {
                // A message of its own (another `messageId`, as both adapters stamp their chunks) is its own
                // paragraph: Claude's words when a background agent comes back, in a turn its adapter held.
                let id = c.message_id.as_ref().map(|m| m.0.to_string());
                let mut last = self.last_message;
                let new_message = id.is_some() && last.peek().is_some() && *last.peek() != id;
                if id.is_some() {
                    last.set(id);
                }
                if let Some(t) = text_of(&c.content) {
                    if new_message {
                        let mut closed = self.closed;
                        closed.set(true);
                    }
                    self.append(t, false)
                }
            }
            SessionUpdate::AgentThoughtChunk(c) => {
                if let Some(t) = text_of(&c.content) {
                    self.append(t, true)
                }
            }
            // The client draws its own prompt when it sends it; a user chunk is a replay. One told
            // mid-turn is drawn where it landed, while the turn runs; so is one sent from
            // another page while the turn was held (the sending page is running again).
            // Mail: its own card, whatever the turn is doing (a page never sends one itself).
            SessionUpdate::UserMessageChunk(c) if wire::mail_of(c).is_some() => {
                if let Some(mail) = wire::mail_of(c) {
                    let mid_turn = *self.cur_mid.peek();
                    self.push(Row::Mail { mail, mid_turn });
                }
            }
            SessionUpdate::UserMessageChunk(c)
                if wire::system_notice_of(c).is_some_and(|s| s.kind == "restart-wake") =>
            {
                let at_ms = wire::system_notice_of(c).and_then(|s| s.at_ms);
                self.push(Row::SystemWake {
                    text: "Gateway restarted mid-turn — woke automatically".into(),
                    at_ms,
                });
            }
            SessionUpdate::UserMessageChunk(c) => {
                if *self.cur_mid.peek() || *self.held.peek() || !matches!(*self.turn.peek(), TurnState::Running | TurnState::Stopping) {
                    // The chunks of one prompt (its text, then its images and files) make one row.
                    let last = self.rows.peek().last().copied();
                    let last_id = self.ids.peek().last().copied().unwrap_or(0);
                    let follows = match (*self.cur_seq.peek(), self.spans.peek().get(&last_id)) {
                        (Some(seq), Some((_, l))) => *l + 1 == seq,
                        _ => false,
                    };
                    let msg_id = c.message_id.as_ref().map(|m| m.0.to_string());
                    let same_user_msg = match (&msg_id, &*self.last_user_msg_id.peek()) {
                        (Some(a), Some(b)) => a == b,
                        (Some(_), None) | (None, Some(_)) => false,
                        (None, None) => true,
                    };
                    let mut lum = self.last_user_msg_id;
                    lum.set(msg_id);
                    let joins = matches!(last, Some(sig) if follows && same_user_msg && matches!(&*sig.peek(), Row::User { .. }));
                    match (&c.content, last) {
                        (ContentBlock::Text(t), Some(mut sig)) if joins => {
                            if let Row::User { text, .. } = &mut *sig.write() {
                                text.push(' ');
                                text.push_str(&t.text);
                            }
                            self.touch_span(last_id);
                        }
                        (ContentBlock::Text(t), _) => {
                            let mid_turn = *self.cur_mid.peek();
                            self.push(Row::User { text: t.text.clone(), mid_turn, atts: vec![] });
                        }
                        (block, Some(mut sig)) if joins => {
                            let text = match &*sig.peek() {
                                Row::User { text, .. } => text.clone(),
                                _ => String::new(),
                            };
                            if let Some(a) = att_of(block, &text) {
                                if let Row::User { atts, .. } = &mut *sig.write() {
                                    atts.push(a);
                                }
                            }
                            self.touch_span(last_id);
                        }
                        (block, _) => {
                            if let Some(a) = att_of(block, "") {
                                let mid_turn = *self.cur_mid.peek();
                                self.push(Row::User { text: String::new(), mid_turn, atts: vec![a] });
                            }
                        }
                    }
                } else if let Some(seq) = *self.cur_seq.peek() {
                    // This page's own prompt, as the host recorded it: the row it drew takes its number
                    // (Rewind to here names a message by it).
                    let found = self.rows.peek().iter().rposition(|r| matches!(&*r.peek(), Row::User { .. }));
                    if let Some(i) = found {
                        let id = self.id_at(i);
                        let fits = self.spans.peek().get(&id).is_none_or(|(_, l)| *l + 1 == seq);
                        if fits {
                            self.touch_span(id);
                        }
                    }
                }
            }
            SessionUpdate::ToolCall(tc) => self.edit_tool(&tc.tool_call_id.0, |t| {
                t.title = tc.title.clone();
                t.kind = tc.kind;
                t.status = t.status.after(&tc.status);
                t.set_content(&tc.content);
                t.locations = tc.locations.iter().map(|l| (l.path.display().to_string(), l.line)).collect();
                t.raw_input = tc.raw_input.clone();
                t.raw_output = tc.raw_output.clone();
                t.read_meta(tc.meta.as_ref());
            }),
            SessionUpdate::ToolCallUpdate(u) => {
                // A background command's state belongs to a card already drawn; it never makes one.
                if crate::wire::task_of(u.meta.as_ref()).is_some() && !self.tools.peek().contains_key(u.tool_call_id.0.as_ref()) {
                    return None;
                }
                self.edit_tool(&u.tool_call_id.0, |t| {
                    t.merge(&u.fields);
                    t.read_meta(u.meta.as_ref());
                })
            }
            SessionUpdate::ConfigOptionUpdate(c) => {
                let mut options = self.options;
                options.set(Some(c.config_options.clone()));
            }
            SessionUpdate::Plan(p) => {
                let existing = *self.plan.peek();
                match existing {
                    Some(mut sig) => sig.set(Row::Plan { entries: p.entries.clone() }),
                    None => {
                        let sig = self.push(Row::Plan { entries: p.entries.clone() });
                        let mut plan = self.plan;
                        plan.set(Some(sig));
                    }
                }
            }
            SessionUpdate::CurrentModeUpdate(m) => {
                let mut modes = self.modes;
                if let Some(s) = modes.write().as_mut() {
                    s.current_mode_id = m.current_mode_id.clone();
                }
            }
            SessionUpdate::SubagentUpdate(s) => return self.subagent(s),
            SessionUpdate::SessionMessage(m) => self.session_message(m),
            // Drawn elsewhere (the header's title and the usage come from the host; whether the
            // turn is held, too: `TurnNote.held`) or in later groups.
            SessionUpdate::UsageUpdate(_) | SessionUpdate::SessionInfoUpdate(_) | SessionUpdate::AvailableCommandsUpdate(_) => {}
            other => {
                let kind = serde_json::to_value(other)
                    .ok()
                    .and_then(|v| v.get("sessionUpdate").and_then(|k| k.as_str()).map(str::to_owned))
                    .unwrap_or_else(|| "unknown".into());
                self.push(Row::Unsupported { kind });
            }
        }
        None
    }

    fn subagent(&self, s: &agent_client_protocol_schema::v1::SubagentUpdate) -> Option<(SessionId, String)> {
        // Another name of a sub-agent already listed: its card is that one's.
        // (Not a later run of an agent: that is its own run of the same card, below.)
        let is_run = crate::wire::subagent_base(s.session_id.0.as_ref()) != s.session_id.0.as_ref();
        let canonical = (!is_run).then(|| self.entry.peek().subagents.iter().find(|c| c.aliases.iter().any(|a| *a == s.session_id)).map(|c| c.session_id.clone())).flatten();
        if let Some(main) = canonical {
            let mut s = s.clone();
            s.session_id = main;
            return self.subagent(&s);
        }
        let id = s.session_id.0.to_string();
        // The same agent picking up again: its card, working again, one run more. The
        // run's own steps go to a log of its own (returned, so the mount makes it).
        let base = crate::wire::subagent_base(&id).to_owned();
        let main_of_base = self.entry.peek().subagents.iter().find(|c| c.is(&base)).map(|c| c.session_id.0.to_string()).unwrap_or(base.clone());
        let run_of = (base != id && !self.subagent_rows.peek().contains_key(&id)).then(|| self.subagent_rows.peek().get(&main_of_base).copied()).flatten();
        if let Some(mut sig) = run_of {
            let mut title = String::new();
            if let Row::Subagent(info) = &mut *sig.write() {
                info.runs.push(s.session_id.clone());
                if matches!(&s.state, MaybeUndefined::Value(StateUpdate::Running(_)) | MaybeUndefined::Undefined | MaybeUndefined::Null) {
                    info.state = "running".into();
                    info.stop = None;
                    info.started_ms = self.cur_at.peek().unwrap_or_else(now_ms);
                    info.ended_ms = None;
                }
                title = info.title.clone();
            }
            let mut rows = self.subagent_rows;
            rows.write().insert(id, sig);
            return Some((s.session_id.clone(), title));
        }
        let state = match &s.state {
            MaybeUndefined::Value(StateUpdate::Running(_)) => Some(("running".to_owned(), None)),
            MaybeUndefined::Value(StateUpdate::Idle(i)) => Some((
                "idle".to_owned(),
                i.stop_reason.as_ref().and_then(|r| serde_json::to_value(r).ok()).and_then(|v| {
                    v.get("stopReason").and_then(|x| x.as_str()).map(str::to_owned).or_else(|| v.as_str().map(str::to_owned))
                }),
            )),
            MaybeUndefined::Value(_) => Some(("unknown".to_owned(), None)),
            _ => None,
        };
        let found = self.subagent_rows.peek().get(&id).copied();
        match found {
            Some(mut sig) => {
                if let Row::Subagent(info) = &mut *sig.write() {
                    if let MaybeUndefined::Value(t) = &s.title {
                        info.title = t.clone();
                    }
                    if let Some((st, stop)) = state {
                        if st == "idle" && info.ended_ms.is_none() {
                            info.ended_ms = Some(self.cur_at.peek().unwrap_or_else(now_ms));
                        }
                        info.state = st;
                        info.stop = stop;
                    }
                }
                None
            }
            None if self.card_is_older(s) => {
                let mut held = self.held_subs;
                held.write().insert(id, s.clone());
                None
            }
            None => {
                let title = match &s.title {
                    MaybeUndefined::Value(t) => t.clone(),
                    _ => "sub-agent".into(),
                };
                let task = match &s.description {
                    MaybeUndefined::Value(t) => t.clone(),
                    _ => String::new(),
                };
                let (st, stop) = state.unwrap_or(("running".into(), None));
                let sig = self.push(Row::Subagent(SubagentInfo {
                    session_id: s.session_id.clone(),
                    title: title.clone(),
                    task,
                    state: st,
                    stop,
                    started_ms: self.cur_at.peek().unwrap_or_else(now_ms),
                    ended_ms: None,
                    runs: vec![s.session_id.clone()],
                    background: false,
                }));
                let mut rows = self.subagent_rows;
                rows.write().insert(id, sig);
                Some((s.session_id.clone(), title))
            }
        }
    }

    /// A message between this chat and another (the protocol's `session_message`: Claude's
    /// adapter sends a sub-agent's task and its reply so, each under both chats). This chat's own message
    /// to one of its sub-agents is that sub-agent's task, shown on its card; its message to anyone else is
    /// its reply (a sub-agent's, to its parent), drawn as its words. A message it receives is drawn by
    /// the chat that sent it.
    fn session_message(&self, m: &agent_client_protocol_schema::v1::SessionMessage) {
        let me = self.entry.peek().session_id.clone();
        let (MaybeUndefined::Value(sender), MaybeUndefined::Value(content)) = (&m.sender_session_id, &m.content) else { return };
        if *sender != me {
            return;
        }
        let text = content.iter().filter_map(text_of).collect::<Vec<_>>().join("\n\n");
        let to = match &m.recipient_session_id {
            MaybeUndefined::Value(r) => Some(r.0.to_string()),
            _ => None,
        };
        let card = to.as_ref().and_then(|r| self.subagent_rows.peek().get(r).copied());
        match card {
            Some(mut sig) => {
                // Its first run's task (a later run's message is the notice it picked up again).
                if let Row::Subagent(info) = &mut *sig.write() {
                    if to.as_deref() == Some(info.session_id.0.as_ref()) {
                        info.task = text;
                    }
                }
            }
            None if !text.is_empty() => {
                self.push(Row::Agent { text });
            }
            None => {}
        }
    }

    /// Give a sub-agent's log to its parent, so the parent's card can show its steps.
    pub fn adopt(&self, child: SessionLog) {
        let mut children = self.children;
        let id = child.entry.peek().session_id.0.to_string();
        children.write().insert(id, child);
    }

    /// True while any tool row in this session currently holds an unanswered approval gate.
    pub fn has_pending_gate(&self) -> bool {
        let rows = self.rows.read();
        rows.iter()
            .any(|r| matches!(&*r.read(), Row::Tool(t) if t.gate.is_some()))
    }

    /// The agent asked permission for a call: the card opens its gate.
    pub fn held(&self, request: &agent_client_protocol_schema::v1::RequestPermissionRequest, request_id: RequestId) {
        // What an "always" answer would cover, in the chat's own agent's extension (its entry's key, step 6; audit E28:
        // never another agent's).
        let agent = self.entry.peek().agent.0.clone();
        let meta = request.tool_call.meta.as_ref().and_then(|m| crate::agents::permission_meta_of(&agent).and_then(|k| m.get(&k).cloned()));
        let get = |k: &str| meta.as_ref().and_then(|h| h.get(k)).and_then(|v| v.as_str()).map(str::to_owned);
        let requested_at_ms = wire::perms::requested_at_ms(request.meta.as_ref());
        let timeout_secs = wire::perms::timeout_secs(request.meta.as_ref());
        let deadline_ms = wire::perms::effective_deadline_ms(request.meta.as_ref());
        let gate = Gate {
            request_id,
            options: request.options.clone(),
            category: get("category").unwrap_or_default(),
            tool: get("tool").unwrap_or_default(),
            command: get("command"),
            since_ms: requested_at_ms.map(|ms| ms as f64).unwrap_or_else(now_ms),
            timeout_secs,
            deadline_ms,
            pioneer: request.meta.as_ref().and_then(|m| m.get(wire::perms::CARD_META)).and_then(|v| v.as_bool()).unwrap_or(false),
            risk: wire::perms::RiskCard::from_meta(request.meta.as_ref()),
            break_glass: wire::perms::BreakGlassInfo::from_meta(request.meta.as_ref()),
            folder_grant: wire::perms::InlineFolderGrantInfo::from_meta(request.meta.as_ref()),
        };
        self.edit_tool(&request.tool_call.tool_call_id.0, |t| {
            t.merge(&request.tool_call.fields);
            t.status = ToolLine::WaitingForApproval;
            t.gate = Some(gate);
        });
    }

    /// The person answered a card's gate.
    pub fn answered(&self, tool_call_id: &str, option_id: &str) {
        self.edit_tool(tool_call_id, |t| {
            if let Some(g) = t.gate.take() {
                if let Some(o) = g.options.iter().find(|o| o.option_id.0.as_ref() == option_id) {
                    let kind = serde_json::to_value(o.kind).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
                    if kind.starts_with("reject") {
                        t.status = ToolLine::NotRun;
                    } else {
                        t.status = ToolLine::Running;
                    }
                    // A Pioneer answer picked on the card reads as the automatic ones do, less "auto".
                    t.settled = Some(match wire::perms::AnsweredBy::of_option(option_id).filter(|_| g.pioneer) {
                        Some(by) => Settled::Pioneer { by, auto: false },
                        None => Settled::Answered { name: o.name.clone(), kind },
                    });
                }
            }
        });
    }

    /// A kept "always" answer answered a call.
    pub fn kept(&self, tool_call_id: &str, rule: Rule) {
        self.edit_tool(tool_call_id, |t| {
            // A kept reject means the call never runs; the library then reports it failed.
            t.status = if rule.decision == wire::Decision::Reject { ToolLine::NotRun } else { ToolLine::Running };
            t.settled = Some(Settled::Kept { rule });
        });
    }

    /// The Editor answered a call itself under Pioneer's overrides (B): the card runs, marked so;
    /// for `OsProtectionBlocked`, the call never runs (`ToolLine::NotRun`) and shows a calm auto-deny notice.
    pub fn pioneer(&self, tool_call_id: &str, by: wire::perms::AnsweredBy, reason: Option<String>) {
        self.edit_tool(tool_call_id, |t| {
            t.gate = None;
            if by == wire::perms::AnsweredBy::OsProtectionBlocked {
                t.status = ToolLine::NotRun;
                if t.blocked.is_none() {
                    let msg = reason.unwrap_or_else(|| "Protected secret directory is blocked by OS file protection and auto-denied immediately.".into());
                    let root = msg
                        .split_once('(')
                        .and_then(|(_, rest)| rest.split_once(')'))
                        .map(|(s, _)| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "protected secret directory".into());
                    t.blocked = Some(wire::perms::OsBlockedNotice { root, reason: msg });
                }
            } else {
                t.status = ToolLine::Running;
            }
            t.settled = Some(Settled::Pioneer { by, auto: true });
        });
    }

    /// A line marked in the chat by the Editor (accept-all in this chat on or off).
    pub fn mark(&self, text: String) {
        self.push(Row::Mark { text });
    }

    /// The pending gate in this session, if any: (tool call id, gate).
    pub fn open_gate(&self) -> Option<(String, Gate)> {
        self.tools.peek().values().find_map(|sig| match &*sig.peek() {
            Row::Tool(t) => t.gate.clone().map(|g| (t.id.clone(), g)),
            _ => None,
        })
    }

    /// The person asked to stop: the turn is stopping until the agent answers `cancelled`.
    pub fn stopping(&self) {
        let mut turn = self.turn;
        if matches!(*turn.peek(), TurnState::Running) {
            turn.set(TurnState::Stopping);
        }
    }

    /// A recorded turn end (history): only the "stopped" line, not the live state.
    fn mark_turn_end(&self, reason: StopReason, seq: Option<u64>) {
        let mut closed = self.closed;
        closed.set(true);
        if reason != StopReason::EndTurn {
            let mut cur = self.cur_seq;
            cur.set(seq);
            self.push(Row::TurnEnd { reason });
            cur.set(None);
        }
    }

    /// The response to `session/prompt` arrived: the turn is over.
    pub fn turn_ended(&self, reason: StopReason) {
        // A call still waiting, or never started, did not run: the turn is over.
        for sig in self.tools.peek().values() {
            let mut sig = *sig;
            let open = matches!(&*sig.peek(), Row::Tool(t) if t.gate.is_some() || matches!(t.status, ToolLine::WaitingForApproval | ToolLine::Pending));
            if open {
                if let Row::Tool(t) = &mut *sig.write() {
                    if matches!(t.status, ToolLine::WaitingForApproval | ToolLine::Pending) {
                        t.status = ToolLine::NotRun;
                    }
                    t.gate = None;
                }
            }
        }
        if reason != StopReason::EndTurn {
            self.push(Row::TurnEnd { reason });
        }
        let mut closed = self.closed;
        closed.set(true);
        let mut turn = self.turn;
        turn.set(TurnState::Ended(reason));
        self.set_held(false);
        self.note_shows();
    }

    /// The pages Codex asked to show in the turn that just ended (its agent messages since the person's
    /// last message), for the pane to open beside the chat once. Live only: a history page
    /// or a replay never comes here.
    fn note_shows(&self) {
        if !crate::agents::shows_pages(self.entry.peek().kind) {
            return;
        }
        let sid = self.entry.peek().session_id.0.to_string();
        let markers = crate::agents::page_markers(self.entry.peek().kind);
        let rows = self.rows.peek();
        let ids = self.ids.peek();
        let spans = self.spans.peek();
        let mut found: Vec<(wire::shows::VisRef, String)> = Vec::new();
        for (i, r) in rows.iter().enumerate().rev() {
            match &*r.peek() {
                Row::User { mid_turn: false, .. } => break,
                Row::Agent { text } => {
                    let key = ids.get(i).and_then(|id| spans.get(id)).map(|s| s.0.to_string()).unwrap_or_else(|| format!("row{i}"));
                    let code = crate::visualize::code_ranges(text);
                    let mut here: Vec<_> = wire::shows::find_refs(text, &code, &markers)
                        .into_iter()
                        .filter_map(|(_, f)| match f {
                            wire::shows::Found::Show(v) => Some(v),
                            _ => None,
                        })
                        .map(|v| {
                            let k = format!("{sid}|{key}|{}", v.path);
                            (v, k)
                        })
                        .collect();
                    here.extend(found.drain(..));
                    found = here;
                }
                _ => {}
            }
        }
        drop((rows, ids, spans));
        if !found.is_empty() {
            let mut s = self.shows;
            s.write().extend(found);
        }
    }

    /// The prompt failed: the host's or the agent's own words.
    pub fn failed(&self, text: String) {
        // Any open gate cannot be answered once the turn or agent failed.
        for sig in self.tools.peek().values() {
            let mut sig = *sig;
            let open = matches!(&*sig.peek(), Row::Tool(t) if t.gate.is_some() || matches!(t.status, ToolLine::WaitingForApproval | ToolLine::Pending));
            if open {
                if let Row::Tool(t) = &mut *sig.write() {
                    if matches!(t.status, ToolLine::WaitingForApproval | ToolLine::Pending) {
                        t.status = ToolLine::NotRun;
                    }
                    t.gate = None;
                }
            }
        }
        self.push(Row::Error { text });
        let mut turn = self.turn;
        turn.set(TurnState::Idle);
        self.set_held(false);
    }

    /// The pictures this chat's tools returned, in the thread's order (Code's ‹ › step through them).
    pub fn pictures(&self) -> Vec<wire::shows::ToolImage> {
        let mut out: Vec<wire::shows::ToolImage> = Vec::new();
        for r in self.rows.peek().iter() {
            if let Row::Tool(t) = &*r.peek() {
                for i in &t.images {
                    if !out.iter().any(|x| x.file == i.file) {
                        out.push(i.clone());
                    }
                }
            }
        }
        out
    }

    /// The last thing the agent said (a sub-agent's result).
    pub fn last_text(&self) -> Option<String> {
        self.rows.peek().iter().rev().find_map(|r| match &*r.peek() {
            Row::Agent { text } => Some(text.clone()),
            _ => None,
        })
    }
}

/// Resolution of a turn-end notification against the page's current `TurnState`.
/// When the user already requested stop (`TurnState::Stopping`), any trailing error from the
/// cancelled request settles cleanly as `StopReason::Cancelled` instead of flashing a red error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TurnEndAction {
    Ignore,
    End(StopReason),
    Fail(String),
}

fn is_cancel_error_text(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("cancel") || lower.contains("aborted") || lower.contains("interrupted")
}

pub(crate) fn resolve_turn_end(
    current: &TurnState,
    stop: Option<StopReason>,
    error: Option<String>,
) -> TurnEndAction {
    if !matches!(current, TurnState::Running | TurnState::Stopping) {
        return TurnEndAction::Ignore;
    }
    match (stop, error) {
        (Some(r), _) => TurnEndAction::End(r),
        (None, Some(e)) if matches!(current, TurnState::Stopping) && is_cancel_error_text(&e) => {
            TurnEndAction::End(StopReason::Cancelled)
        }
        (None, Some(e)) => TurnEndAction::Fail(e),
        (None, None) => TurnEndAction::End(StopReason::EndTurn),
    }
}

#[cfg(test)]
mod stop_tests {
    use super::*;

    fn entry(tasks: &str, agents: &str) -> SessionEntry {
        let task = |s: &str| serde_json::json!({ "id": "t1", "owner": "s1", "name": "npm run dev", "kind": "shell", "state": s, "started_at": "2026-11-14T10:00:00Z", "started_ms": 1.0 });
        let agent = |s: &str| serde_json::json!({ "session_id": "s1-a", "title": "a", "state": s, "started_at": "2026-11-14T10:00:00Z" });
        serde_json::from_value(serde_json::json!({
            "session_id": "s1", "agent": "claude", "kind": "claude",
            "folder": { "path": "/f", "name": "f", "display": "/f", "branch": null },
            "title": "t", "state": "idle", "updated_at": "2026-11-14T10:00:00Z",
            "tasks": if tasks.is_empty() { serde_json::json!([]) } else { serde_json::json!([task(tasks)]) },
            "subagents": if agents.is_empty() { serde_json::json!([]) } else { serde_json::json!([agent(agents)]) },
        }))
        .unwrap()
    }

    /// Stop shows only while there is a reply or a sub-agent to stop (spike-the-agent-chat-stopping.md):
    /// a background command alone, which nothing over ACP v1 can stop, makes the chat not stoppable.
    #[test]
    fn only_sub_agents_keep_a_finished_turn_stoppable() {
        assert!(!others_working_of(&entry("running", ""), false));
        assert!(others_working_of(&entry("", "running"), false));
        assert!(others_working_of(&entry("running", "running"), false));
        assert!(!others_working_of(&entry("", "idle"), false));
        assert!(!others_working_of(&entry("", "running"), true));
    }

    #[test]
    fn stopping_turn_settles_trailing_error_as_cancelled_without_error_flash() {
        assert_eq!(
            resolve_turn_end(&TurnState::Stopping, None, Some("Request cancelled".into())),
            TurnEndAction::End(StopReason::Cancelled)
        );
        assert_eq!(
            resolve_turn_end(&TurnState::Stopping, None, Some("Authentication required".into())),
            TurnEndAction::Fail("Authentication required".into())
        );
        assert_eq!(
            resolve_turn_end(&TurnState::Stopping, Some(StopReason::Cancelled), None),
            TurnEndAction::End(StopReason::Cancelled)
        );
        assert_eq!(
            resolve_turn_end(&TurnState::Running, None, Some("model overloaded".into())),
            TurnEndAction::Fail("model overloaded".into())
        );
        assert_eq!(
            resolve_turn_end(&TurnState::Idle, None, Some("late error".into())),
            TurnEndAction::Ignore
        );
    }

    #[test]
    fn held_preserves_server_timestamps_and_failed_and_terminal_updates_clear_gates() {
        use agent_client_protocol_schema::v1::{
            PermissionOption, PermissionOptionKind, RequestPermissionRequest, ToolCallId,
            ToolCallUpdate, ToolCallUpdateFields,
        };
        use dioxus::prelude::*;

        let mut dom = VirtualDom::new(|| {
            let log = SessionLog::new(entry("", ""));

            // 1. `held()` reads `_meta.agentChatRequestedAtMs`, `agentChatTimeoutSecs`, and `agentChatDeadlineMs`.
            let tc1 = ToolCallUpdate::new(ToolCallId::new("tc-1"), ToolCallUpdateFields::new());
            let mut req1 = RequestPermissionRequest::new(
                SessionId::new("s1"),
                tc1,
                vec![PermissionOption::new("allow_once", "Allow once", PermissionOptionKind::AllowOnce)],
            );
            let mut meta1 = serde_json::Map::new();
            meta1.insert(wire::perms::REQUESTED_AT_MS_META.into(), serde_json::Value::from(1_700_000_000_000u64));
            meta1.insert(wire::perms::TIMEOUT_SECS_META.into(), serde_json::Value::from(180u64));
            meta1.insert(wire::perms::DEADLINE_MS_META.into(), serde_json::Value::from(1_700_000_180_000u64));
            req1.meta = Some(meta1);
            log.held(&req1, RequestId::Str("req-1".into()));

            let open_after_held = log.open_gate().expect("gate must be open");
            assert_eq!(open_after_held.0, "tc-1");
            assert_eq!(open_after_held.1.since_ms, 1_700_000_000_000.0);
            assert_eq!(open_after_held.1.timeout_secs, Some(180));
            assert_eq!(open_after_held.1.deadline_ms, Some(1_700_000_180_000));

            // 2. Incoming `ToolCallUpdate(Completed)` clears `t.gate` (e.g. on WS reconnect/catch-up).
            let mut done_fields = ToolCallUpdateFields::new();
            done_fields.status = Some(ToolCallStatus::Completed);
            let upd = SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(ToolCallId::new("tc-1"), done_fields));
            log.apply(&upd);
            assert!(log.open_gate().is_none(), "ToolCallUpdate(Completed) must clear open gate");

            // 3. `SessionLog::failed()` clears open gates (e.g. when agent stops mid-approval).
            let tc2 = ToolCallUpdate::new(ToolCallId::new("tc-2"), ToolCallUpdateFields::new());
            let req2 = RequestPermissionRequest::new(
                SessionId::new("s1"),
                tc2,
                vec![PermissionOption::new("allow_once", "Allow once", PermissionOptionKind::AllowOnce)],
            );
            log.held(&req2, RequestId::Str("req-2".into()));
            assert!(log.open_gate().is_some());

            // Also verify `ToolCallUpdate(Failed)` clears a third gate cleanly.
            let tc3 = ToolCallUpdate::new(ToolCallId::new("tc-3"), ToolCallUpdateFields::new());
            let req3 = RequestPermissionRequest::new(
                SessionId::new("s1"),
                tc3,
                vec![PermissionOption::new("allow_once", "Allow once", PermissionOptionKind::AllowOnce)],
            );
            log.held(&req3, RequestId::Str("req-3".into()));
            let mut fail_fields = ToolCallUpdateFields::new();
            fail_fields.status = Some(ToolCallStatus::Failed);
            log.apply(&SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(ToolCallId::new("tc-3"), fail_fields)));
            // tc-2 is still open while tc-3 cleared:
            assert_eq!(log.open_gate().map(|(id, _)| id).as_deref(), Some("tc-2"));

            log.failed("its agent stopped".into());
            assert!(log.open_gate().is_none(), "SessionLog::failed must clear all open gates");
            rsx! {}
        });
        dom.rebuild_in_place();
    }
}
