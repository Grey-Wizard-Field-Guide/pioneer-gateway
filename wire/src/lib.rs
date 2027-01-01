//! The one local WebSocket between the agent host and the chat page.
//!
//! Every frame is one JSON-RPC 2.0 message, as text. ACP messages are carried **unchanged**: the
//! same method names and the same params/result shapes the agent speaks on its stdio, typed here
//! with the ACP schema crate (`agent-client-protocol-schema` 1.11.0, protocol v1). The host adds
//! only the few things ACP does not have, under methods named `host/…`:
//!
//! | Direction | Method | Kind | What |
//! |---|---|---|---|
//! | host → page | `session/update` | ACP notification | one session update, as the agent sent it (the live stream) |
//! | host → page | `session/request_permission` | ACP request | group 2: the gate; the page answers with the same id |
//! | host → page | (response) | ACP response | the result of the page's `session/prompt` (the turn's end, `stopReason`) |
//! | host → page | `host/registry` | host notification | the agents the host can start, and recent folders; sent on connect |
//! | host → page | `host/sessions` | host notification | the one session list across all agents; sent on connect (each agent's commands and options once, by key) |
//! | host → page | `host/sessions_changed` | host notification | only what changed in the list since: the changed chats' entries and where each now is, the chats gone (remote lag, item 65) |
//! | host → page | (response) | host response | the result of the page's `host/start_session` |
//! | page → host | `session/prompt` | ACP request | a prompt; the reply streams back as `session/update`, the response ends the turn |
//! | page → host | `session/cancel` | ACP notification | stop the running turn |
//! | page → host | (response) | ACP response | group 2: the answer to a `session/request_permission` |
//! | page → host | `host/start_session` | host request | start a session in a folder with an agent |
//! | page → host | `session/set_mode` | ACP request | switch the session's mode (agents with legacy modes) |
//! | page → host | `session/set_config_option` | ACP request | set one of the agent's own options: mode, model, effort, … |
//! | host → page | `host/folders` | host notification | every folder's kept "always" answers and start modes; on connect and on change |
//! | host → page | `host/auto_answered` | host notification | the host answered a permission request from a kept rule |
//! | page → host | `host/revoke` | host request | take back one kept rule |
//! | page → host | `host/set_start_mode` | host request | the mode new sessions of an agent start in, in a folder |
//! | page → host | `host/review` | host request | the files a session changed, before and after (result `Review`) |
//! | page → host | `host/review_decide` | host request | accept a file, or reject it (put back as before); result `Review` |
//! | page → host | `host/open_in_editor` | host notification | open a file in the person's editor, at a line |
//! | page → host | `host/dismiss_subagents` | host notification | take finished sub-agents off the rail (history stays) |
//! | page → host | `host/showing_chats` | host notification | the chats this window shows in its panes now (none while the window is hidden); a chat shown in any window has no agents finished unseen, and its agents that finish then never count |
//! | page → host | `host/history` | host request | a page of a session's recorded events (result `HistoryPage`) |
//! | page → host | `host/shutdown` · `host/archive` · `host/rename` · `host/resume` · `host/keep_running` | host requests | stop a chat's agent (the chat stays); archive or restore (`archived`); the person's name (`name`, empty for the automatic one); start a shut-down chat again; Keep running on or off (`on`: never shut down for being idle) |
//! | page → host | `host/recent` · `host/import` · `host/read_only` | host requests | Recent across the machine (Claude Code, Codex, terminal harness runs, Zed threads), paged; bring a Claude Code or Codex conversation in and start it; read a terminal run or Zed thread |
//! | host → page | `host/workspace` | host notification | on connect: the shared projects, and this browser window's tabs and split layouts (the window is named in the socket's URL, `/ws?window=<id>`) |
//! | page → host | `host/project` | host notification | one change to the shared projects (create, rename, add or remove a folder, delete); applied once, in the host |
//! | host → page | `host/projects` | host notification | the shared projects after a change, to every page |
//! | page → host | `host/save_layout` | host notification | this window's tabs, layouts and open tab after a change; kept per window in `state/workspace.json` |
//! | page → host | `host/queue_op` | host notification | add, drop or send now one queued message of a chat; the host holds the queue and sends at the turn's end |
//! | host → page | `host/queue` | host notification | a chat's queued messages after a change (and on connect), to every page |
//! | host → page | `host/turn` | host notification | a chat's turn started, or ended (its stop reason or error), to every page |
//! | host → page | `host/answered` | host notification | a permission request was answered (from any page), to every page |
//! | page → host | `host/key_log` | host notification | with `?debug=keys`: one composer key/input event, appended to `state/key-events.log` |
//! | page → host | `host/list_dirs` | host request | a folder's subfolders (folders only, read-only) for the new-session folder browser (result `DirListing`) |
//! | page → host | `host/dictation_start` / `host/dictation_stop` | host notifications | dictation; the audio is binary frames, 16 kHz mono f32le |
//! | host → page | `host/dictation` | host notification | the words so far (`DictationText`) |
//! | page → host | `host/resolve_paths` | host request | which of these paths are files inside the session's folder (result `ResolvedPaths`) |
//!
//! Besides the socket, the host serves each session's folder read-only at `/files/<session id>/<path>`
//! ([`FILES_PATH`]), so a page the agent made opens in a browser tab with its relative links working.
//!
//! Request ids on this socket belong to the page; the host maps them to its own ids on each
//! agent's stdio. A session id names its agent connection: the host routes by it.

use agent_client_protocol_schema::v1::{
    CancelNotification, Error as AcpError, PromptRequest, RequestId, RequestPermissionRequest,
    RequestPermissionResponse, SessionConfigOption, SessionId, SessionModeState, SessionNotification,
    SetSessionConfigOptionRequest, SetSessionModeRequest,
};

pub mod caps;
pub mod devflags;
pub mod diff;
pub mod icon;
pub mod mail;
pub mod perms;
pub use caps::ObservedCapabilities;
pub mod shows;
pub mod safeshare;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use agent_client_protocol_schema as acp;
pub use devflags::{DevFlags, FEATURE_DISABLED_CODE, FlagSpec, FlagTier, PrototypeInfo, UiSurface};

/// The WebSocket's path on the host.
pub const WS_PATH: &str = "/ws";

/// Where the host serves a session's folder, read-only: `/files/<session id>/<path in the folder>`.
pub const FILES_PATH: &str = "/files";

/// Where the host serves a folder it knows, read-only, for Code's image and Markdown views:
/// `/folder-files/<the folder's absolute path, UTF-8 bytes as hex>/<path in the folder>`. Keyed by a
/// folder, as a Code view may have no chat; sandboxed as `/files` is.
pub const FOLDER_FILES_PATH: &str = "/folder-files";

/// A folder as one segment of a [`FOLDER_FILES_PATH`] address: its UTF-8 bytes as lowercase hex.
pub fn folder_key(folder: &str) -> String {
    folder.bytes().map(|b| format!("{b:02x}")).collect()
}

/// A [`folder_key`] back to the folder; `None` if it is not one.
pub fn folder_of_key(key: &str) -> Option<String> {
    if key.len() % 2 != 0 {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..key.len()).step_by(2).map(|i| u8::from_str_radix(key.get(i..i + 2)?, 16).ok()).collect();
    String::from_utf8(bytes?).ok()
}

/// ACP method names carried on the socket (the ACP spec's own names).
pub mod method {
    pub const SESSION_UPDATE: &str = "session/update";
    pub const SESSION_REQUEST_PERMISSION: &str = "session/request_permission";
    pub const SESSION_PROMPT: &str = "session/prompt";
    pub const SESSION_CANCEL: &str = "session/cancel";
    /// Host-only.
    pub const HOST_REGISTRY: &str = "host/registry";
    /// Host-only.
    pub const HOST_SESSIONS: &str = "host/sessions";
    /// Host-only: only what changed in the session list (remote lag, item 65).
    pub const HOST_SESSIONS_CHANGED: &str = "host/sessions_changed";
    /// Host-only.
    pub const HOST_START_SESSION: &str = "host/start_session";
    pub const SESSION_SET_MODE: &str = "session/set_mode";
    pub const SESSION_SET_CONFIG_OPTION: &str = "session/set_config_option";
    pub const HOST_FOLDERS: &str = "host/folders";
    pub const HOST_AUTO_ANSWERED: &str = "host/auto_answered";
    pub const HOST_REVOKE: &str = "host/revoke";
    pub const HOST_SET_START_MODE: &str = "host/set_start_mode";
    /// The Gateway's allowed hosts (`gateway.allowed_hosts` in `~/.pioneer/config`): held for a person's Allow.
    pub const HOST_SET_ALLOWED_HOSTS: &str = "host/set_allowed_hosts";
    pub const HOST_GIT: &str = "host/git";
    /// The Session viewer's reads of the memory, answered with the Memory Service's own JSON.
    pub const HOST_MEMORY: &str = "host/memory";
    /// Settings › Memory on-demand actions (Run memory now, Run cleanup now, live pass status).
    pub const HOST_MEMORY_ACTION: &str = "host/memory_action";
    /// Pushed: the memory says a session's blocks may have changed (`{ session }`).
    pub const HOST_MEMORY_CHANGED: &str = "host/memory_changed";
    pub const HOST_REVIEW: &str = "host/review";
    pub const HOST_REVIEW_DECIDE: &str = "host/review_decide";
    pub const HOST_OPEN_IN_EDITOR: &str = "host/open_in_editor";
    pub const HOST_RESOLVE_PATHS: &str = "host/resolve_paths";
    pub const HOST_DISMISS_SUBAGENTS: &str = "host/dismiss_subagents";
    pub const HOST_SHOWING_CHATS: &str = "host/showing_chats";
    pub const HOST_HISTORY: &str = "host/history";
    pub const HOST_LIST_DIRS: &str = "host/list_dirs";
    pub const HOST_CREATE_DIR: &str = "host/create_dir";
    pub const HOST_KEY_LOG: &str = "host/key_log";
    pub const HOST_SHUTDOWN: &str = "host/shutdown";
    pub const HOST_ARCHIVE: &str = "host/archive";
    pub const HOST_RENAME: &str = "host/rename";
    pub const HOST_ICON: &str = "host/icon";
    pub const HOST_RESUME: &str = "host/resume";
    pub const HOST_KEEP_RUNNING: &str = "host/keep_running";
    pub const HOST_FORK: &str = "host/fork";
    pub const HOST_REWIND: &str = "host/rewind";
    pub const HOST_RECENT: &str = "host/recent";
    pub const HOST_WORKSPACE: &str = "host/workspace";
    pub const HOST_PROJECT: &str = "host/project";
    pub const HOST_FOLDER_LISTED: &str = "host/folder_listed";
    pub const HOST_PROJECTS: &str = "host/projects";
    pub const HOST_SAVE_LAYOUT: &str = "host/save_layout";
    pub const HOST_QUEUE_OP: &str = "host/queue_op";
    pub const HOST_QUEUE: &str = "host/queue";
    pub const HOST_MAIL: &str = "host/mail";
    pub const HOST_MAIL_STATE: &str = "host/mail_state";
    /// Pushed: every project's services as they are now.
    pub const HOST_SERVICES: &str = "host/services";
    /// Safe-Share: what the Gateway found on this machine, and whether any window is on (host → page).
    pub const HOST_SAFE_SHARE: &str = "host/safe_share";
    /// Safe-Share: one window turned on or off (page → host).
    pub const HOST_SET_SAFE_SHARE: &str = "host/set_safe_share";
    pub const HOST_TURN: &str = "host/turn";
    pub const HOST_ANSWERED: &str = "host/answered";
    /// Pioneer's permission overrides as they are now (host → page; `pioneer-permission-overrides`).
    pub const HOST_PERMISSIONS: &str = "host/permissions";
    /// One change to them (page → host, a request).
    pub const HOST_PERMISSIONS_OP: &str = "host/permissions_op";
    /// A call the Editor answered itself under B (host → page).
    pub const HOST_PIONEER_ANSWERED: &str = "host/pioneer_answered";
    pub const HOST_IMPORT: &str = "host/import";
    pub const HOST_BRING_IN: &str = "host/bring_in";
    pub const HOST_STEER: &str = "host/steer";
    pub const HOST_READ_ONLY: &str = "host/read_only";
    pub const HOST_DICTATION_START: &str = "host/dictation_start";
    pub const HOST_DICTATION_STOP: &str = "host/dictation_stop";
    pub const HOST_DICTATION: &str = "host/dictation";
    pub const HOST_SETTINGS: &str = "host/settings";
    pub const HOST_SET_SETTINGS: &str = "host/set_settings";
    pub const HOST_SET_FOLDER_PREFS: &str = "host/set_folder_prefs";
    pub const HOST_CHECK_AGENTS: &str = "host/check_agents";
    pub const HOST_PENDING: &str = "host/pending";
    pub const HOST_ANSWER_CHANGE: &str = "host/answer_change";
    pub const HOST_DISMISS_CHANGE: &str = "host/dismiss_change";
    /// Isolated prototype feature RPC router (fail-closed with `-32004` when the flag is OFF).
    pub const HOST_FEATURE_RPC: &str = "host/feature_rpc";
    /// Agent Roster / Hierarchy / Proposals state changed; open Roster views reload immediately.
    pub const HOST_ROSTER_CHANGED: &str = "host/roster_changed";
}

// ---------------------------------------------------------------------------------------------
// Host-only data
// ---------------------------------------------------------------------------------------------

// The types the agents' entries share with the page's messages live in `agent-types` (the agent crates
// use them without this crate); re-exported here at their old paths.
pub use agent_types::{AgentKind, AgentLook, AgentRule, Availability, Decision, HistoryEvent, ModeInfo, RanIn, SignIn, SlotLine, SubagentAbout};

/// A registry key: `harness/builder`, `harness/agent1`, `codex`, `claude`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AgentId(pub String);

/// One agent the host can start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentEntry {
    pub id: AgentId,
    pub kind: AgentKind,
    /// The name shown: `builder`, `agent1`, `codex`, `claude`.
    pub label: String,
    pub availability: Availability,
    /// The agent's own modes, in its order, by its names (empty if it has none or is not started yet).
    #[serde(default)]
    pub modes: Vec<ModeInfo>,
    /// Whether the agent's own login is in place, and how to sign in if not.
    #[serde(default)]
    pub sign_in: Option<SignIn>,
    /// Where it comes from: "our harness", or the adapter and its version (Settings).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// An outside agent's models and efforts, as its chats reported them (empty until one has run).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ModeInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<ModeInfo>,
    /// How it is shown: its name, icon and colour, from its entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub look: Option<AgentLook>,
    /// What it can do here: one line per slot of its entry, offered or not, in words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contract: Vec<SlotLine>,
    /// What the message box may send it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<MediaCaps>,
    /// Its modes are known before a chat, and the first is its default.
    #[serde(default)]
    pub preset_modes: bool,
    /// Its models and efforts are learned from its chats and set for new ones.
    #[serde(default)]
    pub learns_options: bool,
    /// A chat of it has Review changes: it keeps snapshots of what it changes where the host reads them.
    #[serde(default)]
    pub reviews: bool,
    /// How its "always" answers read in a folder's settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules_here: Option<RulesHere>,
    /// Its past conversations in Recent: their source key, what they are called, and whether one
    /// can be brought in and continued here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<SessionsInfo>,
    /// Which folder it runs on: only with the `agent-folders` flag on, and only for an agent whose folder can
    /// be moved; `None` otherwise, and the page shows no choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<AgentFolder>,
    /// Where to get it and its terms, from its agents.toml table: only with the `agent-guidance` flag on,
    /// and only for an agent whose table has any; `None` otherwise, and the page shows none of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guide: Option<AgentGuide>,
    /// It names pages for the Editor to show beside the chat ("show this page"): its entry's quirks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shows_pages: bool,
    /// Whether permission approvals for this agent are subject to a bounded MCP tool timeout.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mcp_bounded_approval: bool,
    /// The label its chats carry in the memory (`codex`, `claude-code`, `pioneer`): its entry's memory route (step 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_label: Option<String>,
    /// The key of its own extension on a permission request's `_meta` that says what an "always" answer covers
    /// (`harness`): its entry's (step 6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_meta: Option<String>,
    /// The opening of its older page reference (`<opening>file="x.html"}`): its entry's `page_marker` (B14), read in its
    /// own chats' replies only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_marker: Option<String>,
    /// How its chats reach the memory, as its entry declares (sent only with `agents-declare-route-and-label` on, B3):
    /// the memory reads the agent's own files, or this app sends its own record. `None`: not sent, or not captured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_capture: Option<MemoryCapture>,
    /// The person's own agent was found, but its `--version` did not answer a version with exit 0 (sent only with
    /// `agent-version-unread-shown` on): it is offered, not held to the minimum, and Settings › Agents says its
    /// version couldn't be read. `None`: not sent, or its version was read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_unread: Option<VersionUnread>,
    /// Live ACP capabilities observed during the most recent `initialize` handshake (`state/agent-capabilities.json`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_capabilities: Option<ObservedCapabilities>,
    /// Manifest-configured ACP protocol (e.g. `"v1"`, `"v2"`, `"auto"`), populated only when
    /// `settings-agents-protocol-badge` is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_protocol: Option<String>,
}

/// An own agent's `--version` that gave no version ([`AgentEntry::version_unread`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VersionUnread {
    /// Its exit code; `None` when it gave none (stopped by a signal, or no answer in time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
}

impl VersionUnread {
    /// "its version couldn't be read (exit 1)".
    pub fn words(&self) -> String {
        match self.exit {
            Some(n) => format!("its version couldn't be read (exit {n})"),
            None => "its version couldn't be read (no exit code)".into(),
        }
    }
}

/// How an agent's chats reach the memory, as its entry declares ([`AgentEntry::memory_capture`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MemoryCapture {
    /// The memory's client reads the agent's own conversation files.
    OwnFiles,
    /// This app sends each chat from its own record.
    Record,
}

/// An agent's maker's links and note, from its agents.toml table (behind `agent-guidance`). Pioneer does not
/// install or update agents: the person gets it from `download` and installs it themselves.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AgentGuide {
    /// The maker's own install page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download: Option<String>,
    /// The maker's terms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub licence: Option<String>,
    /// What the person should know before using it (Antigravity: Google's use of its interactions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// An agent's folder as Settings › Agents shows it (behind `agent-folders`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AgentFolder {
    /// It runs on Pioneer's own folder for it now (else its own install's).
    pub pioneer: bool,
    /// The instance holds every agent to Pioneer's folders (`PIONEER_CHAT_AGENT_FOLDERS=pioneer`): no choice.
    pub forced: bool,
    /// Pioneer's own folder for it (`<the instance's data folder>/agents/<agent id>`).
    pub dir: String,
    /// Whether it is signed in in Pioneer's folder (`None`: it has nothing to sign in to there, or its sign-in is
    /// not kept in a folder, as Antigravity's keyring login).
    pub signed_in: Option<bool>,
    /// The command to sign in in Pioneer's folder, run by the person in a terminal (`CLAUDE_CONFIG_DIR=… claude`, then
    /// /login).
    pub login: Option<String>,
    /// Recent lists its past conversations as it lists them over ACP (`session/list`, `agent-acp-first`) from the folder it
    /// runs on, and whether one can be opened and continued here (it offers `session/load`): sent only with
    /// `agent-acp-first` on and once it has answered a list; `None` otherwise, and the page says what it said before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_lists: Option<bool>,
}

/// An agent's past conversations as Recent and Open… show them.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SessionsInfo {
    /// Recent's source key: `claude-code`, `codex`, `harness-cli`.
    pub source: String,
    /// What they are called: "Claude Code", "Codex", "harness".
    pub label: String,
    pub bring_in: bool,
}

/// How an agent's "always" answers read in a folder's settings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RulesHere {
    /// Where they are counted from: `host` (this host's, per folder), `folder` (the agent's own, in
    /// this folder), `machine` (the agent's own, every folder).
    pub source: String,
    /// With none, and with `{n}`.
    pub none: String,
    pub some: String,
    pub every_folder: bool,
    /// Kept in the agent's own files, shared with every program on this machine.
    pub shared: bool,
    /// The marks' tooltip.
    pub shared_title: String,
}

/// What the message box may send an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MediaCaps {
    pub images: bool,
    pub files: bool,
    /// A file's bytes; without it, files go as links.
    pub blobs: bool,
    /// The most it takes of one image, in base64 characters (its entry's, step 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_limit: Option<u64>,
}

/// A folder a session works in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    /// Absolute path; sent to the agent as ACP `cwd`.
    pub path: String,
    /// Last path segment, shown in lists.
    pub name: String,
    /// The path as shown: `~/…` under the home folder, else the path.
    #[serde(default)]
    pub display: String,
    /// The folder's current git branch, if it is a git checkout.
    pub branch: Option<String>,
}

/// `host/registry` params.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Registry {
    pub agents: Vec<AgentEntry>,
    /// Recent folders, newest first, offered first by the new-session picker.
    pub recent_folders: Vec<Folder>,
    /// Git folders found on this machine (under ~/Projects), most recently changed first.
    #[serde(default)]
    pub machine_folders: Vec<Folder>,
    /// The host's home folder (as `HOME` names it, and its real place when that is a link), which the page
    /// shows as `~` in every path (a release's page is built knowing no folder of any machine).
    #[serde(default)]
    pub homes: Vec<String>,
    /// The development flags that are on for this host (`devflags.rs`): the page's `on(name)` reads them. Not
    /// sent when none is on, so the message is as it was before flags.
    #[serde(default, skip_serializing_if = "DevFlags::is_empty")]
    pub dev_flags: DevFlags,
    /// Registered `FlagTier::Prototype` catalog sent on every build so Settings -> Prototypes renders
    /// directly from `wire::devflags::KNOWN` without per-prototype edits to Settings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prototype_catalog: Vec<PrototypeInfo>,
    /// How many times "Check agent harness" has found the agents again (behind `agent-guidance`): the page's button
    /// says it is checking until this moves. Not sent while 0, so the message is as before.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub agents_checked: u32,
    /// How the sources of read-only conversations that are not agents are shown (Zed's threads), by their kind (step 3;
    /// not sent when empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<SourceLook>,
    /// The sources of read-only conversations that are not agents (Zed's threads), as their entries say: each one's
    /// Recent source, its name and what Recent calls its rows (B8 to B10; not sent when empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_only_sources: Vec<ReadOnlySource>,
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

/// A source of read-only conversations, not an agent (Zed's threads), as its entry says (B8 to B10): its rows' source in
/// Recent (`RecentRow::source`), the kind they are drawn as, its name where a row says where it came from (Open…), and
/// what Recent calls one of its rows. Its rows open read-only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadOnlySource {
    pub source: String,
    pub kind: AgentKind,
    pub name: String,
    pub called: String,
}

/// A source of read-only conversations, not an agent (Zed's threads): its kind and how it is shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLook {
    pub kind: AgentKind,
    pub look: AgentLook,
}

/// A session's context and spend, as its agent reports them.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Usage {
    /// Context used and its size, in tokens (`usage_update`).
    pub used: Option<u64>,
    pub size: Option<u64>,
    pub cost: Option<f64>,
    pub currency: Option<String>,
    /// Summed over the session's turns (the prompt responses' usage), as each agent reports them.
    /// Agents differ in `input_tokens`: Claude's and Codex's adapters count only the input that
    /// missed the cache (cache reads and writes are separate), our harness counts all of it. So the
    /// input the model read is `total_tokens - output_tokens` (see [`Usage::input_read`]).
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub cached_read_tokens: u64,
    #[serde(default)]
    pub cached_write_tokens: u64,
    #[serde(default)]
    pub thought_tokens: u64,
}

impl Usage {
    /// All the input the model read over the chat's turns, cached or not. Before totals were kept
    /// (usage saved by older hosts) it falls back to `input_tokens`.
    pub fn input_read(&self) -> u64 {
        if self.total_tokens > 0 { self.total_tokens.saturating_sub(self.output_tokens).max(self.input_tokens) } else { self.input_tokens }
    }
}

/// One of the agent's own slash commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandInfo {
    pub name: String,
    pub description: String,
    pub hint: Option<String>,
}

/// `host/history` params: the newest page (no `before`, no `from`), the page before `before`, or
/// the events from `from` on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRequest {
    pub session_id: String,
    pub before: Option<u64>,
    pub from: Option<u64>,
    pub limit: u32,
}

/// `host/history` result, oldest first.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct HistoryPage {
    pub session_id: String,
    pub events: Vec<HistoryEvent>,
    /// Whether older events remain before the first one here.
    pub has_more: bool,
    /// For a read-only conversation (`host/read_only`): its row, so a pane restored after a reload
    /// can draw it without Recent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row: Option<RecentRow>,
    /// For a sub-agent's first page: its title and task, from its parent's entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<SubagentAbout>,
}

/// `host/git` `List` result: one entry of a folder in a session's folder, for `@` path
/// completion. Folders end the walk segment by segment.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PathEntry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    /// Git ignores it (the Code tree dims it). Written only when so.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ignored: bool,
}

/// `host/git` `Attach` result: a file pasted or dropped by its path (a file manager's
/// `text/uri-list`), as the composer needs it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AttachFile {
    /// The absolute path, as given.
    pub path: String,
    pub name: String,
    pub size: u64,
    pub mime: String,
    /// Its path relative to the session's folder, when it is inside it; `None`: outside (marked).
    #[serde(default)]
    pub rel: Option<String>,
    /// Its text, for a small text file inside the folder (sent embedded).
    #[serde(default)]
    pub text: Option<String>,
    /// Its bytes in base64, for an image (it goes to the tray).
    #[serde(default)]
    pub image: Option<String>,
    /// Why it can't be attached (missing, a folder, hidden, too big).
    #[serde(default)]
    pub error: Option<String>,
}

/// `host/git` `Upload` result: the file's id in the host's state (`<session>/<sha>/<name>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Uploaded {
    pub id: String,
    pub size: u64,
}

/// `host/git` `KeepImage` result: where the host keeps the image, `<session>/<sha256>.<ext>`
/// under its state's images (served at `/images/<file>`), and its size in bytes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KeptImage {
    pub file: String,
    pub size: u64,
}

/// `host/git` `CopyIn` result: where it went, or that the name is taken (and a free one to offer).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Copied {
    #[serde(default)]
    pub rel: Option<String>,
    #[serde(default)]
    pub exists: bool,
    #[serde(default)]
    pub suggestion: Option<String>,
}

/// The largest file uploaded from the browser (bytes, before base64): base64 makes it
/// about 13.4 MB, under the socket's 16 MB frame.
pub const MAX_UPLOAD: u64 = 10 * 1024 * 1024;
/// The largest file copied into a folder from elsewhere on the machine.
pub const MAX_COPY: u64 = 100 * 1024 * 1024;
/// A Code view's folder that stands for every folder of the tab's project.
pub const PROJECT_FOLDERS: &str = "@project";

/// The largest image the composer takes (bytes, before base64).
pub const MAX_IMAGE: u64 = 10 * 1024 * 1024;
/// A pasted image's long side at most, in pixels (the design rule: big images
/// cost tokens, mostly on Codex). Attached files stay full size.
pub const PASTE_MAX_SIDE: u32 = 2048;
/// The largest text file sent embedded; bigger ones go as links.
pub const MAX_EMBED: u64 = 100 * 1024;
/// Where the host serves a chat's pasted images, kept in its state: `/images/<session id>/<file>`.
pub const IMAGES_PATH: &str = "/images";

/// The stored image a recorded image block stands for (`_meta.agentChat.image`: `<session>/<file>`,
/// turn 47). The record keeps the image as a file in the host's state, not its bytes.
pub fn stored_image(block: &agent_client_protocol_schema::v1::ContentBlock) -> Option<String> {
    match block {
        agent_client_protocol_schema::v1::ContentBlock::Image(i) => {
            i.meta.as_ref()?.get("agentChat")?.get("image")?.as_str().map(str::to_owned)
        }
        _ => None,
    }
}

/// An image file name the host stores and serves: a hex digest and a raster type, nothing else.
pub fn image_name_ok(name: &str) -> bool {
    let Some((stem, ext)) = name.split_once('.') else { return false };
    stem.len() >= 16 && stem.bytes().all(|b| b.is_ascii_hexdigit()) && matches!(ext, "png" | "jpg" | "gif" | "webp")
}

/// The extension for a raster image type, or `None` for anything else (SVG is not an image here).
pub fn image_ext(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

/// `host/list_dirs` params: the folder to list (`None`: home), and whether hidden folders are shown.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListDirs {
    pub path: Option<String>,
    #[serde(default)]
    pub hidden: bool,
}

/// `host/create_dir` params (`file-browser-improvements`): create one subfolder `name` inside existing `parent`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateDir {
    pub parent: String,
    pub name: String,
    #[serde(default)]
    pub hidden: bool,
}

/// One subfolder in a listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    /// A git checkout, and its branch when HEAD names one.
    pub git: bool,
    pub branch: Option<String>,
    pub hidden: bool,
    /// The host may open it.
    pub readable: bool,
    /// Protected credential or system-key folder (never opened, created inside, or granted).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub protected: bool,
}

/// `host/list_dirs` result: folders only, never file contents.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DirListing {
    /// The folder listed, as navigated (absolute, symlinks kept so `~/…` stays `~/…`).
    pub path: String,
    /// The same folder with symlinks resolved: what a session starts in.
    pub real: String,
    /// The path as shown (`~/…`).
    pub display: String,
    /// The breadcrumb: (name, path) from `/` down to this folder.
    pub crumbs: Vec<(String, String)>,
    pub parent: Option<String>,
    pub git: bool,
    pub branch: Option<String>,
    pub dirs: Vec<DirEntry>,
    /// Hidden folders left out of `dirs` (when `hidden` was off).
    pub hidden_count: usize,
    /// Why the folder could not be listed, if it could not.
    pub error: Option<String>,
    /// When the requested folder is a protected credential/system-key folder, why it is blocked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_reason: Option<String>,
    /// When the requested path did not exist and fell back to its direct existing parent, the valid single folder name that may be created there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing_tail: Option<String>,
    /// When this folder cannot be added as a Folder Exception (`AddDiskGrant`), the reason (mirrors `host/src/perms.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_grant_blocked: Option<String>,
}

/// The workspaces: projects, the tab row and each tab's split layout (`host/workspace`), as one page
/// sees them. Projects are shared by every page and changed by [`ProjectOp`]s; the tabs, layouts and
/// open tab belong to one browser window ([`WindowLayout`]), like a monitor of its own.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Workspace {
    pub projects: Vec<Project>,
    pub tabs: Vec<WorkspaceTab>,
    /// The open tab's id.
    pub active: String,
    /// This window's Safe-Share switch (off for a window the Gateway has not seen).
    #[serde(default)]
    pub safe_share: bool,
}

/// `host/set_safe_share` params: one window's Safe-Share switch.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SetSafeShare {
    pub window: String,
    pub on: bool,
}

/// `host/save_layout` params: one browser window's tabs, their layouts and the open tab.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct WindowLayout {
    /// The window's id (the page keeps it in `sessionStorage`: the same after a reload, its own per tab).
    pub window: String,
    pub tabs: Vec<WorkspaceTab>,
    pub active: String,
}

/// `host/project` params: one change to the shared projects. Each is safe to apply twice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ProjectOp {
    /// A new project (ignored if its id exists).
    Create { project: Project },
    Rename { id: String, name: String },
    /// A folder joins the project. It brings no chat in (P6): its earlier sessions wait in the
    /// project's Recent.
    AddFolder { id: String, path: String },
    /// A folder leaves the project, and every chat in it (or in a folder inside it) not held by another
    /// of the project's folders leaves the project's list (P3a). No chat or file is touched.
    RemoveFolder { id: String, path: String },
    /// A chat joins the project's list (P2): started in its tab, Add to this project, or a fork of a chat
    /// on the list. `folder` (its folder; "" for none) joins the project, clean, when none of the
    /// project's folders holds it.
    AddChat { id: String, session_id: String, #[serde(default)] folder: String },
    /// A chat leaves the project's list (P3: Remove from this project; the move-over's review). Other
    /// projects and Everything are untouched.
    RemoveChat { id: String, session_id: String },
    /// The move-over's review is answered (Keep all): the chats still under review stay on the list, and
    /// the review never comes back.
    KeepReview { id: String },
    /// The project is deleted: its name and folder grouping only. Its tabs close
    /// in every window; folders, chats and folder settings are untouched. Everything is no project
    /// and can't be deleted.
    Delete {
        id: String,
        /// Stop its services as well (asked in the same question).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        stop_services: bool,
    },
    /// The project's range of ports for services: set from its Services view,
    /// or a block the Gateway gave it from the pool.
    SetPorts { id: String, ports: Vec<PortBlock> },
    /// Safe-Share: the project is marked private (absent in every window that is on), or unmarked.
    SetPrivate { id: String, private: bool },
}

/// `host/projects` params.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Projects {
    pub projects: Vec<Project>,
}

/// One queued message of a chat, with the host's id for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Queued {
    pub id: String,
    pub text: String,
    /// Its attachments: images, files and `@` references, sent after the text. A message
    /// with attachments waits for the turn's end rather than being told mid-turn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<agent_client_protocol_schema::v1::ContentBlock>,
    /// Told to the running turn as new information: shown in-flight in the thread, and never sent
    /// again at the turn's end once confirmed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mid_turn: bool,
    /// Correlation id of the in-flight steer carrying this queued item, while awaiting adapter ack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steer_id: Option<String>,
    /// Mail the Gateway Service brought in: its chip says who from; it is never the owner's message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail: Option<mail::MailMeta>,
}

/// One mid-turn steer currently in flight to the agent adapter, rendered directly in the thread
/// immediately (zero disappearing-message gap) until confirmed as a permanent transcript message
/// or restored to the queue on cancel/refusal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InflightSteer {
    pub steer_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queue_ids: Vec<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<agent_client_protocol_schema::v1::ContentBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail_from: Option<String>,
}

/// `host/queue` params: a chat's queued messages, in the order they will be sent.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueState {
    pub session_id: String,
    pub items: Vec<Queued>,
    /// Mid-turn steers currently dispatched to the agent and awaiting delivery at its next step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inflight_steers: Vec<InflightSteer>,
    /// Why the queued messages could not be told to the running turn, when they couldn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// `host/queue_op` params.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum QueueOp {
    /// Queue a message (with its attachments); sent at once if the chat's turn has already ended.
    Add {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        blocks: Vec<agent_client_protocol_schema::v1::ContentBlock>,
    },
    Drop { id: String },
    /// This message goes first, and the running turn is stopped (it is sent when the turn has ended).
    SendNow { id: String },
    /// Interrupt the running turn now and immediately send the earliest waiting or in-flight message
    /// as a fresh turn (works even when all waiting messages are already in-flight steers).
    InterruptAndSend,
    /// Tell the running turn now: every queued message not yet told goes to the supervisor
    /// as new information at its next step (ACP `_session/steering`); running sub-agents go on.
    TellNow,
}

/// `host/turn` params: a chat's turn started (`running`), or ended with a stop reason or an error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnNote {
    pub session_id: String,
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<agent_client_protocol_schema::v1::StopReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Running, but held open only by background agents it started (Claude's own answer is
    /// in): the chat counts as idle, and a message goes straight in as a new prompt.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
}

/// `host/answered` params: the option a page chose for a tool call's permission request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Answered {
    pub session_id: String,
    pub tool_call_id: String,
    pub option_id: String,
}

/// A project (the specification approved): a name, its folders and its list of chats. The list is
/// the only thing that decides what the project shows (P1); it changes only by the project's own
/// actions (P2, P3), never by a chat's activity, its folder, or time (P4).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    /// Absolute paths; a folder may be in several projects. Where a new chat here can start, and where
    /// its Recent looks (with the folders inside them).
    pub folders: Vec<String>,
    /// The chats on the project's list (their session ids), as written (P10).
    #[serde(default)]
    pub chats: Vec<String>,
    /// The chats the move-over put on the list only by the old rule (shown, not brought in), offered to
    /// the owner once to keep or remove. Empty once answered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review: Vec<String>,
    /// Its range of ports for services: blocks from the Gateway's services
    /// pool, the first given when its first service is asked for, another when it fills. Empty: none yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<PortBlock>,
    /// Safe-Share: a private project is absent in a window that is on (its tab, folders, chats, mail,
    /// services); in a window that is off its tab carries a lock.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private: bool,
}

/// A block of ports, first to last inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PortBlock {
    pub first: u16,
    pub last: u16,
}

impl PortBlock {
    pub fn contains(&self, port: u16) -> bool {
        (self.first..=self.last).contains(&port)
    }

    /// "8720-8739" (or one port), as written in `~/.pioneer/config` and the Services view.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let (a, b) = s.split_once(['-', '\u{2013}']).unwrap_or((s, s));
        let (first, last) = (a.trim().parse::<u16>().ok()?, b.trim().parse::<u16>().ok()?);
        (first > 0 && first <= last).then_some(Self { first, last })
    }

    pub fn len(&self) -> usize {
        (self.last - self.first) as usize + 1
    }
}

impl std::fmt::Display for PortBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.first == self.last { write!(f, "{}", self.first) } else { write!(f, "{}\u{2013}{}", self.first, self.last) }
    }
}

/// A project's ranges written as the Services view shows them: "8720–8739, 8740–8759".
pub fn ports_text(blocks: &[PortBlock]) -> String {
    blocks.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(", ")
}

/// Ranges typed as "8720-8739, 8740-8759"; `None` if any part is not one.
pub fn parse_ports(s: &str) -> Option<Vec<PortBlock>> {
    let v: Option<Vec<PortBlock>> = s.split(',').filter(|x| !x.trim().is_empty()).map(PortBlock::parse).collect();
    v.filter(|v| !v.is_empty())
}

/// Per-service startup recovery policy:
/// controls what the Gateway does on startup / after a host reboot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupPolicy {
    /// Default: start on Gateway boot only if it was running before shutdown (crashed/stopped stay stopped).
    #[default]
    ResumeLastKnown,
    /// Always enabled in systemd and started on Gateway boot.
    AlwaysStart,
    /// Never auto-started on Gateway boot or OS reboot.
    NeverStart,
}

impl StartupPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            StartupPolicy::ResumeLastKnown => "resume_last_known",
            StartupPolicy::AlwaysStart => "always_start",
            StartupPolicy::NeverStart => "never_start",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            StartupPolicy::ResumeLastKnown => "Resume last known state",
            StartupPolicy::AlwaysStart => "Always start",
            StartupPolicy::NeverStart => "Never start",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            StartupPolicy::ResumeLastKnown => "Resume last",
            StartupPolicy::AlwaysStart => "Always start",
            StartupPolicy::NeverStart => "Never start",
        }
    }
}

/// One service of a project: what the Gateway runs for it, as the Services view
/// and the agent's tool see it. The same fields as the installer's service records, plus who asked.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ServiceRow {
    /// Its name, as the agent asked; with `folder`, what it is known by within its project.
    pub name: String,
    /// The projects it is on (every project that held the asking chat), the first the one whose range
    /// gave its port.
    pub projects: Vec<String>,
    /// The first project's name when it was asked (shown for a project since deleted).
    #[serde(default)]
    pub project_name: String,
    pub folder: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// The chat that asked: its id and its title then.
    #[serde(default)]
    pub chat: String,
    #[serde(default)]
    pub chat_title: String,
    /// Who asked: "agent" (through the tool) or "you".
    #[serde(default)]
    pub asked_by: String,
    /// When it was asked (ms since the epoch).
    #[serde(default)]
    pub asked_ms: u64,
    /// "starting", "running", "stopped" or "exited".
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// When it last started (running) or last stopped or ended (ms).
    #[serde(default)]
    pub since_ms: u64,
    /// "Starts on its own after a restart": kept by the system (its user service enabled), read there.
    #[serde(default)]
    pub auto: bool,
    /// Per-service startup recovery policy (`gateway-restart-recovery`).
    /// When absent in legacy TOML files, `effective_startup_policy()` migrates `auto=true -> AlwaysStart`,
    /// `auto=false -> ResumeLastKnown`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_startup: Option<StartupPolicy>,
    /// Whether this service was last intentionally running (persisted for `ResumeLastKnown`,
    /// updated on explicit start/stop/crash and monotonically promoted on SIGTERM).
    #[serde(default)]
    pub last_known_running: bool,
    /// Its user service's name (`pioneer-svc-…`).
    #[serde(default)]
    pub unit: String,
}

impl ServiceRow {
    pub fn on(&self, project: &str) -> bool {
        self.projects.iter().any(|p| p == project)
    }

    pub fn address(&self) -> Option<String> {
        self.port.map(|p| format!("http://127.0.0.1:{p}/"))
    }

    pub fn running(&self) -> bool {
        matches!(self.state.as_str(), "running" | "starting")
    }

    /// Resolved startup policy, migrating legacy catalog files where `on_startup` is absent:
    /// `auto == true -> AlwaysStart`, `auto == false -> ResumeLastKnown`.
    pub fn effective_startup_policy(&self) -> StartupPolicy {
        self.on_startup.unwrap_or(if self.auto {
            StartupPolicy::AlwaysStart
        } else {
            StartupPolicy::ResumeLastKnown
        })
    }
}

/// `host/services` params: every service this Gateway runs, every project's.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ServicesState {
    pub services: Vec<ServiceRow>,
    /// The services pool, as configured ("8720–8899").
    #[serde(default)]
    pub pool: String,
}

/// Whether `folder` is `parent` or inside it.
pub fn folder_within(folder: &str, parent: &str) -> bool {
    let p = parent.trim_end_matches('/');
    folder == parent || folder.trim_end_matches('/') == p || (folder.starts_with(p) && folder[p.len()..].starts_with('/'))
}

impl Project {
    /// The one membership function (P1): is this chat on the project's list? Every view asks this.
    pub fn has(&self, chat: &str) -> bool {
        self.chats.iter().any(|c| c == chat)
    }

    /// Whether one of the project's folders is `folder` or holds it.
    pub fn holds(&self, folder: &str) -> bool {
        self.folders.iter().any(|f| folder_within(folder, f))
    }

    /// Add a folder (no change if it is already in). No chat comes in (P6).
    pub fn add_folder(&mut self, path: &str) -> bool {
        if path.is_empty() || self.folders.iter().any(|f| f == path) {
            return false;
        }
        self.folders.push(path.to_owned());
        true
    }

    /// Take a folder off (P3a): the chats in it, or in a folder inside it, leave the list unless another
    /// of the project's folders holds them. `places(chat)` is where a chat lives: its folder, and its
    /// repository's main folder when the folder is a copy (a worktree).
    pub fn remove_folder(&mut self, path: &str, places: &dyn Fn(&str) -> Vec<String>) -> bool {
        let before = self.folders.len();
        self.folders.retain(|f| f != path);
        if before == self.folders.len() {
            return false;
        }
        let folders = self.folders.clone();
        let in_removed = |c: &str| places(c).iter().any(|f| folder_within(f, path));
        let still_held = |c: &str| places(c).iter().any(|f| folders.iter().any(|x| folder_within(f, x)));
        let gone: Vec<String> = self.chats.iter().filter(|c| in_removed(c) && !still_held(c)).cloned().collect();
        self.chats.retain(|c| !gone.contains(c));
        self.review.retain(|c| !gone.contains(c));
        true
    }

    /// Put a chat on the list (P2). `places` are where it lives (its folder first, then its repository's
    /// main folder for a copy); when the project holds none of them, its folder joins, clean.
    pub fn add_chat(&mut self, chat: &str, places: &[String]) -> bool {
        let mut changed = false;
        if let Some(first) = places.first().filter(|f| !f.is_empty()) {
            if !places.iter().any(|f| self.holds(f)) {
                changed |= self.add_folder(first);
            }
        }
        if !self.has(chat) {
            self.chats.push(chat.to_owned());
            changed = true;
        }
        changed
    }

    /// Take a chat off the list (P3), and out of the review.
    pub fn remove_chat(&mut self, chat: &str) -> bool {
        let before = (self.chats.len(), self.review.len());
        self.chats.retain(|c| c != chat);
        self.review.retain(|c| c != chat);
        before != (self.chats.len(), self.review.len())
    }

    /// The review answered: what is still under review stays on the list.
    pub fn keep_review(&mut self) -> bool {
        let changed = !self.review.is_empty();
        self.review.clear();
        changed
    }
}

/// The folder settings that hold in `path` (the nearest folder wins): the value
/// `get` reads from the nearest folder that sets one, `path` itself first, then the folders it is in,
/// nearest first; with the folder it came from. `None`: no folder sets it (the app-wide value holds).
pub fn nearest_setting<'a, T>(folders: &'a [FolderSettings], path: &str, get: impl Fn(&'a FolderSettings) -> Option<T>) -> Option<(T, &'a str)> {
    folders
        .iter()
        .filter(|f| !f.path.is_empty() && folder_within(path, &f.path))
        .filter_map(|f| get(f).map(|v| (v, f)))
        .max_by_key(|(_, f)| f.path.trim_end_matches('/').len())
        .map(|(v, f)| (v, f.path.as_str()))
}

/// One tab: a project (or Everything, `project: None`), its layout and its focused pane.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceTab {
    pub id: String,
    pub project: Option<String>,
    pub layout: Layout,
    pub focused: String,
    /// The tab's floating panes, in the order they were floated; each sits above the layout.
    /// A file from before floating panes reads as none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub floats: Vec<Float>,
}

/// A floating pane: its own small layout (usually one pane), its place and size as shares of
/// the pane area, its place in the stack (higher in front), and where in the layout it came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Float {
    pub id: String,
    pub layout: Layout,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// Back to front: the highest is in front.
    #[serde(default)]
    pub z: u32,
    /// Where it was taken from, for Put back (`None`: it was the only pane).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<FloatFrom>,
}

/// Where a floated pane sat in the layout: beside the part holding `beside` (its panes, in reading
/// order), on that side (`dir`, and whether it came first), at the share it had.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FloatFrom {
    pub beside: Vec<String>,
    pub dir: SplitDir,
    pub first: bool,
    pub ratio: f32,
}

/// A tab's panes: one pane, or two parts side by side (`Row`) or stacked (`Column`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Layout {
    Pane {
        id: String,
        session: Option<String>,
        /// A Git or Code widget instead of a chat; `None` is a chat pane.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        widget: Option<PaneWidget>,
        /// Pane lock: the list, Open… and links never replace what it shows. Kept with the
        /// layout; moves with what the pane shows.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        locked: bool,
    },
    Split { dir: SplitDir, ratio: f32, a: Box<Layout>, b: Box<Layout> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitDir {
    /// Side by side: a on the left, b on the right.
    Row,
    /// Stacked: a above, b below.
    Column,
}

/// `host/recent` params: a page of the machine's recent conversations, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RecentRequest {
    pub offset: u32,
    pub limit: u32,
    /// Words that must all be in the row's title, folder (its full path) or agent; empty for all.
    #[serde(default)]
    pub query: String,
    /// Only rows in these folders (a project tab's); `None` for the whole machine.
    #[serde(default)]
    pub folders: Option<Vec<String>>,
    /// Only this agent's rows.
    #[serde(default)]
    pub kind: Option<AgentKind>,
}

/// One conversation in Recent: a chat in this manager, or one found on the machine (Claude Code,
/// Codex, a terminal harness run, a Zed agent thread).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecentRow {
    /// The conversation's own id (the agent's session id; a file name for a terminal run).
    pub id: String,
    pub kind: AgentKind,
    /// `chat` (already here), `claude-code`, `codex`, `harness-cli`, `zed`.
    pub source: String,
    pub title: String,
    pub folder: Folder,
    pub updated_at: String,
    /// Already a chat in this manager.
    #[serde(default)]
    pub entry: Option<SessionEntry>,
    /// Can be started here (`session/load` in its own folder).
    pub resumable: bool,
    /// Why it is read-only, or that it is open somewhere else.
    pub note: Option<String>,
    /// A Codex session another Codex app holds open.
    #[serde(default)]
    pub open_elsewhere: bool,
    /// A terminal run (launched from a terminal, nobody at it), with the marker that says so. The host
    /// leaves these out of every page it sends; the marker is how it knows them.
    #[serde(default)]
    pub terminal_run: Option<String>,
}

/// `host/recent` result.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RecentPage {
    pub rows: Vec<RecentRow>,
    pub total: u32,
    pub has_more: bool,
}

/// `host/dictation` params: the words so far, replacing the last; `done` after the last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DictationText {
    pub id: u32,
    pub text: String,
    pub done: bool,
    pub error: Option<String>,
}

/// The host's sequence number of a forwarded `session/update`, carried in its `_meta`.
pub fn seq_of(n: &SessionNotification) -> Option<u64> {
    n.meta.as_ref()?.get("agentChat")?.get("seq")?.as_u64()
}

/// The host marked an update as told to a running turn (`_meta.agentChat.midTurn`).
/// The mail a recorded user chunk carries: the Gateway Service marks the chunk of a delivered
/// message with `_meta.agentChatMail`, so the page draws it as mail, never as the owner's message.
pub fn mail_of(c: &agent_client_protocol_schema::v1::ContentChunk) -> Option<mail::MailMeta> {
    c.meta.as_ref()?.get("agentChatMail").and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// Metadata stamped onto Gateway-originated system / wake / auto-continue prompts (`_meta.agentChatSystem`),
/// so Memory capture emits `("system", "system_notice")` instead of human `("user", "message")`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemNoticeMeta {
    pub kind: String,
    #[serde(default)]
    pub origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<u64>,
}

/// Read Gateway-originated system notice metadata from a recorded user chunk (`_meta.agentChatSystem`).
pub fn system_notice_of(c: &agent_client_protocol_schema::v1::ContentChunk) -> Option<SystemNoticeMeta> {
    c.meta.as_ref()?.get("agentChatSystem").and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// Build `_meta` carrying `agentChatSystem` for Gateway-originated system / wake / auto-continue chunks.
pub fn system_notice_meta(kind: &str, origin: &str) -> serde_json::Map<String, serde_json::Value> {
    let mut meta = serde_json::Map::new();
    meta.insert("agentChatSystem".into(), serde_json::json!({ "kind": kind, "origin": origin }));
    meta
}

/// Build `_meta` carrying `agentChatSystem` with an explicit epoch-ms timestamp (e.g. `restart-wake`).
pub fn system_notice_meta_at(kind: &str, origin: &str, at_ms: u64) -> serde_json::Map<String, serde_json::Value> {
    let mut meta = serde_json::Map::new();
    meta.insert("agentChatSystem".into(), serde_json::json!({ "kind": kind, "origin": origin, "at_ms": at_ms }));
    meta
}

pub fn mid_turn_of(n: &SessionNotification) -> bool {
    n.meta.as_ref().and_then(|m| m.get("agentChat")).and_then(|a| a.get("midTurn")).and_then(|v| v.as_bool()).unwrap_or(false)
}

/// When the host recorded an update, in ms since the epoch (`_meta.agentChat.at`); events recorded
/// before it stamped them have none.
pub fn at_of(n: &SessionNotification) -> Option<f64> {
    n.meta.as_ref()?.get("agentChat")?.get("at")?.as_f64()
}

/// A session's state, drawn as the dot: working (blue), waiting on you (amber), done (green), idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Starting,
    Idle,
    Working,
    WaitingOnYou,
    Done,
    Closed,
}

/// One row of the one session list across all agents.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionEntry {
    /// The agent's own ACP session id.
    pub session_id: SessionId,
    pub agent: AgentId,
    pub kind: AgentKind,
    pub folder: Folder,
    /// From the agent's `session_info_update`, when it sends one.
    pub title: Option<String>,
    pub state: SessionState,
    /// RFC 3339, the last time anything happened in it.
    pub updated_at: String,
    /// The session's modes as the agent reported them (`session/new`, then `current_mode_update`).
    #[serde(default)]
    pub modes: Option<SessionModeState>,
    /// Sub-agents the session's agent launched, newest last.
    #[serde(default)]
    pub subagents: Vec<SubagentEntry>,
    /// The agent's own options (mode, model, effort, …) as it last reported them.
    #[serde(default)]
    pub config_options: Option<Vec<SessionConfigOption>>,
    #[serde(default)]
    pub usage: Option<Usage>,
    /// The agent's own slash commands, as it last reported them.
    #[serde(default)]
    pub commands: Vec<CommandInfo>,
    /// The person's own name for the chat; it wins over `title`. `None`: the automatic name.
    #[serde(default)]
    pub name: Option<String>,
    /// RFC 3339, when the person archived it; `None` while it is in Folders and Recent.
    #[serde(default)]
    pub archived_at: Option<String>,
    /// Where it is running outside this manager ("Claude Code", "Zed", "Codex"), while it is.
    #[serde(default)]
    pub elsewhere: Option<String>,
    /// Its agent takes new information during a turn (`InitializeResponse._meta.steering.supported`,
    /// turn 46); `None` until it has run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steering: Option<bool>,
    /// What its agent takes in a prompt besides text (`InitializeResponse.agentCapabilities.
    /// promptCapabilities`: images, embedded files); `None` until it has run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_caps: Option<agent_client_protocol_schema::v1::PromptCapabilities>,
    /// A fork's parent: the chat it was forked from. `None` for every other chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<ForkParent>,
    /// Commands its agent, or one of its sub-agents, moved into the background, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<TaskEntry>,
    /// A chat rewound in place: the agent's own session it goes on in now. `None`: the chat's
    /// own id (every chat never rewound). The chat keeps its id (its row, name, panes and record); only
    /// what the host asks its agent goes to this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_session: Option<SessionId>,
    /// Its earlier branches, oldest first: what came after each message it was rewound to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<EarlierBranch>,
    /// The icon the person chose for the chat: one emoji, or a picture of their own
    /// kept with the chat. `None`: no icon, the message box as it always was. A fork gets a copy; a
    /// rename, a rewind, archiving and a restart leave it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<icon::Icon>,
    /// Keep running: the person ticked it on the chat's ⋯ menu, so it is never shut down for being
    /// idle. Kept with the chat, as its name is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_running: bool,
    /// The person's own choices for the session's settings (a reopened chat came back on its
    /// agent's default model, not the one chosen for it): each ACP session config option they changed (model,
    /// effort, mode, whatever an agent offers), by the option's id, at the value they chose; a legacy mode under
    /// [`CHOSEN_SESSION_MODE`]. Recorded by the Gateway when the agent takes the change, never read from any agent's
    /// own files; set back on every reopen where the agent reports another. Empty until the first change: a new
    /// chat, or one brought in from elsewhere, keeps what its agent reports. A fork and a rewind keep the chat's.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub chosen: std::collections::BTreeMap<String, agent_client_protocol_schema::v1::SessionConfigOptionValue>,
    /// The agent folder it ran in (behind `agent-folders`): set only with the flag on; `None` (every chat
    /// with the flag off, and every one from before it) reads as its agent's own install's folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ran_in: Option<RanIn>,
    /// Why it opens read-only here (behind `agent-folders`): it ran in the person's own agent folder and this
    /// instance holds every agent to Pioneer's. Worked out by the Gateway at its start; `None` with the flag off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<String>,
    /// On the socket only (remote lag, item 65): `commands` left out and named by its key in [`SharedLists`],
    /// which the page fills back in ([`SessionEntry::hydrate`]). Never set in the Gateway's own record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commands_ref: Option<String>,
    /// On the socket only, as `commands_ref`: `config_options` (when `Some`) named by its key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options_ref: Option<String>,
    /// Runtime-only security posture snapshot (`Now` vs `After restart`, `security-postures-preview`).
    /// Omitted when the feature flag is off and never persisted to `sessions.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_posture: Option<perms::RuntimePosture>,
}

/// The key in [`SessionEntry::chosen`] for a mode chosen through ACP's legacy `session/set_mode` (an agent that
/// offers modes and no mode config option: our harness).
pub const CHOSEN_SESSION_MODE: &str = "acp:session/set_mode";

/// An earlier branch of a chat: what the chat was when it was rewound, kept to read and never
/// deleted. Stored in the chat's entry when it is rewound, never worked out afterwards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EarlierBranch {
    /// The agent's own session the branch is (the chat's id, or an earlier `agent_session`).
    pub agent_session: SessionId,
    /// The host's record of the branch, the whole chat as it was: `<chat id>~<n>`, n from 1.
    pub record: String,
    /// Where it left the chat: the number of the message rewound to. The events numbered below it are
    /// the same in the chat and the branch.
    pub seq: u64,
    /// RFC 3339, when it was rewound.
    pub at: String,
    /// The message rewound to, as it was (its first line, cut at 120 characters).
    pub to: String,
}

/// The id a read-only pane shows an earlier branch under: `branch:<record>`.
pub fn branch_view_id(record: &str) -> String {
    format!("branch:{record}")
}

/// Where a fork came from: the chat it was forked from, its name and the time then, and
/// where the copied history ends. The memory reads it too: a fork is not sent until the store can
/// link it to this parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkParent {
    pub session_id: SessionId,
    /// The original's shown name when it was forked.
    pub name: String,
    /// RFC 3339, when it was forked.
    pub at: String,
    /// The copied history's length: its events are numbered below this; the fork's own from here.
    pub seq: u64,
    /// Held right under the original in the list until either has a new turn.
    #[serde(default)]
    pub under: bool,
}

impl SessionEntry {
    /// The name shown: the person's, else the agent's title, else "New session".
    pub fn shown_name(&self) -> String {
        self.name.clone().or_else(|| self.title.clone()).unwrap_or_else(|| "New session".into())
    }

    /// The agent's own session this chat goes on in: its `agent_session`, else its id.
    pub fn agent_session_id(&self) -> &SessionId {
        self.agent_session.as_ref().unwrap_or(&self.session_id)
    }

    /// Whether an agent's session is this chat's: its id, the session it goes on in, or one of its
    /// earlier branches. A conversation found on the machine with one of these ids is this chat.
    pub fn owns(&self, agent_session: &str) -> bool {
        self.session_id.0.as_ref() == agent_session
            || self.agent_session.as_ref().is_some_and(|s| s.0.as_ref() == agent_session)
            || self.branches.iter().any(|b| b.agent_session.0.as_ref() == agent_session)
    }

    /// The earlier branches still on the chat's line, for marking where each left it: a branch
    /// left at a message a later rewind went back before is inside that later branch, not on this line.
    pub fn branches_on_line(&self) -> Vec<&EarlierBranch> {
        let b = &self.branches;
        b.iter().enumerate().filter(|(i, x)| b[i + 1..].iter().all(|later| later.seq >= x.seq)).map(|(_, x)| x).collect()
    }
}

/// A sub-agent of a session, as announced by `subagent_update`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubagentEntry {
    pub session_id: SessionId,
    pub title: String,
    /// `running` or `idle` (done), as the agent last said.
    pub state: String,
    /// Why it went idle (the state's `stopReason`: `end_turn`, `cancelled`…), when the agent said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<String>,
    pub started_at: String,
    /// Dismissed from the rail by the person (kept by the host); its card stays in the thread.
    #[serde(default)]
    pub dismissed: bool,
    /// Its colour, 0–3 (violet, teal, pink, ice): given by the host in the order the chat's
    /// sub-agents start, and kept, so it is the same everywhere and after a restart.
    #[serde(default)]
    pub colour: Option<u8>,
    /// Other ids the agent gave this same sub-agent (Claude names one by its tool call when
    /// it replays the parent, and by its agent id when it runs), so it is listed once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<SessionId>,
    /// Started in the background: Claude's Agent call answered `async_launched` (JetBrains AIR's
    /// form, until turn 111; kept for the records from then).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub background: bool,
    /// It finished while no window showed its chat, and none has shown it since: counted in
    /// the chat's row as "n finished". (Earlier `new` is not read: agents recorded before count as seen.)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unseen: bool,
    /// The agent lets the client cancel its current work (the subagents RFD: `capabilities.cancel` in its
    /// `subagent_update`): Stop sends it its own `session/cancel`, since a parent's cancel may spare it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancel: bool,
}

/// The agent a sub-agent id names, without its run: an agent that picks up again is
/// announced as `<agent>:generation:<n>` (claude-agent-acp and codex-acp); every run is the same agent.
pub fn subagent_base(id: &str) -> &str {
    match id.rfind(":generation:") {
        Some(i) if id[i + 12..].parse::<u32>().is_ok() => &id[..i],
        _ => id,
    }
}

impl SubagentEntry {
    /// Whether `id` names this sub-agent (its own id or one of its aliases).
    pub fn is(&self, id: &str) -> bool {
        self.session_id.0.as_ref() == id || self.aliases.iter().any(|a| a.0.as_ref() == id)
    }

    /// How many runs it has had: its first, and each `:generation:<n>` it picked up again in.
    pub fn runs(&self) -> usize {
        1 + self.aliases.iter().filter(|a| subagent_base(a.0.as_ref()) != a.0.as_ref()).count()
    }

    /// The id of its newest run (its record and steps are under that id).
    pub fn latest(&self) -> SessionId {
        self.aliases.iter().rev().find(|a| subagent_base(a.0.as_ref()) != a.0.as_ref()).cloned().unwrap_or_else(|| self.session_id.clone())
    }
}

impl SessionEntry {
    /// Its agents working now, its own reply or not.
    pub fn agents_working(&self) -> usize {
        self.subagents.iter().filter(|c| c.state == "running").count()
    }

    /// Its commands running in the background now, its sub-agents' included.
    pub fn commands_working(&self) -> usize {
        self.tasks.iter().filter(|t| t.running()).count()
    }

    /// Anything of it working besides its own reply: agents or background commands.
    pub fn others_working(&self) -> bool {
        self.agents_working() + self.commands_working() > 0
    }

    /// Its agents and commands that finished while no window showed it: the chat row's "n finished".
    pub fn finished_unseen(&self) -> usize {
        self.subagents.iter().filter(|c| c.unseen && !c.dismissed && c.state != "running").count()
            + self.tasks.iter().filter(|t| t.unseen && !t.dismissed && !t.running()).count()
    }
}

/// A command an agent moved into the background: the adapters' `async_task_spawned`,
/// `async_task_progress` and `async_task_state_update` (outside the schema; read in the host's `compat.rs`),
/// kept by the host under the chat whose agent (or sub-agent) runs it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskEntry {
    /// The adapter's `asyncTaskId`.
    pub id: String,
    /// The session the adapter named it under: the chat's own, or one of its sub-agents'.
    pub owner: String,
    /// The card of the command that went into the background, when the adapter names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Its name as the agent gave it (the command's title, or the command).
    pub name: String,
    /// The adapter's `taskType` ("shell").
    #[serde(default)]
    pub kind: String,
    /// `running`, then `completed`, `failed` or `stopped`.
    pub state: String,
    /// The agent's one line about how it ended (Claude names one; Codex none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Where its output is written (Claude names one; Codex none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_path: Option<String>,
    /// Its exit code, when the agent gives one (its card's `terminal_exit`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    /// RFC 3339 and ms since the epoch, when the host first heard of it; and when it ended.
    pub started_at: String,
    #[serde(default)]
    pub started_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_ms: Option<f64>,
    /// The host stopped following it (it restarted, or the chat's agent was shut down) before the agent
    /// said it ended: shown stopped, and back to running if the agent lists it again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unfollowed: bool,
    /// It ended while no window showed its chat ("n finished").
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unseen: bool,
    /// Taken off the left list by the person ("clear"); its card stays in the thread.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dismissed: bool,
}

impl TaskEntry {
    pub fn running(&self) -> bool {
        self.state == "running"
    }

    /// How it ended, in the card's and the list's words: finished, failed or stopped.
    pub fn end_word(&self) -> &'static str {
        match self.state.as_str() {
            "running" => "running",
            "completed" => "finished",
            "failed" => "failed",
            _ => "stopped",
        }
    }
}

/// The key under a card's `tool_call_update._meta` where the host puts a background command's state:
/// the host lists a command its card's terminal leaves running past its turn and carries its state as an
/// update of the card (the record and every page get it, and a reload rebuilds the card from the record).
pub const TASK_META: &str = "asyncTask";

/// The background command on a card, as the host put it there (`TASK_META`).
pub fn task_of(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Option<TaskEntry> {
    serde_json::from_value(meta?.get(TASK_META)?.clone()).ok()
}

impl SessionEntry {
    /// A sub-agent's colour, 0–3: the one the host gave, else its place in the chat's list.
    pub fn subagent_colour(&self, child: &str) -> Option<u8> {
        let i = self.subagents.iter().position(|s| s.session_id.0.as_ref() == child)?;
        Some(self.subagents[i].colour.unwrap_or((i % 4) as u8))
    }
}

/// What an "always" answer covers (the plan's specified for our harness).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Scope {
    /// Edits to any file in the folder.
    Edits,
    /// That exact command.
    Command { command: String },
    /// That tool, whatever its input.
    Tool { name: String },
    /// That one tool of that one MCP server, whatever its input (`always-allow-for-every-agent`).
    McpTool { server: String, tool: String },
    /// Every tool of that one MCP server (`harness-phase1-permissions`; additive for rollback safety).
    McpServer { server: String },
    /// Every safe read, inside your projects (`always-allow-by-risk`).
    SafeReads,
    /// A command by its first words, program and subcommand (`git commit …`); each part of a command is matched on its
    /// own (`always-allow-by-risk`).
    Prefix { words: Vec<String> },
    /// One exact part of a command, its words as they run (`always-allow-by-risk`; the card's narrowest choice).
    Exact { command: String },
    /// Reading files in one folder outside your projects (`always-allow-by-risk`).
    ReadFolder { folder: String },
}

/// One kept "always" answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    pub agent: AgentId,
    pub decision: Decision,
    pub scope: Scope,
    pub created_at: String,
}

/// One folder's settings: its kept answers and the mode each agent starts in.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FolderSettings {
    pub path: String,
    pub display: String,
    pub rules: Vec<Rule>,
    /// Codex's and Claude's own "always" answers that hold here.
    #[serde(default)]
    pub agent_rules: Vec<AgentRule>,
    /// (agent, mode id) for agents whose start mode was set here.
    pub start_modes: Vec<(AgentId, String)>,
    /// The check-in status turns amber when changes have sat this many minutes since the last
    /// commit (default 60), and red after `checkin_red_min` (default 240).
    #[serde(default)]
    pub checkin_amber_min: Option<u32>,
    #[serde(default)]
    pub checkin_red_min: Option<u32>,
    /// On the Folders list by the person: `Some(true)` added (shown even with no chat
    /// here), `Some(false)` taken off (hidden even with chats), `None` shown when it has chats.
    #[serde(default)]
    pub listed: Option<bool>,
    /// When it was added to the list (RFC 3339): the conversations found in it from before
    /// then count as archived in Everything's view. `None` for a folder added before, which
    /// keeps showing them all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listed_since: Option<String>,
    /// This folder's own folding (Settings): `None` takes the app-wide value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fold_subagents: Option<WhenDone>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fold_tools: Option<WhenDone>,
}

// ---------------------------------------------------------------------------------------------
// Settings: the app-wide settings file in the host's state, and the host's own facts
// ---------------------------------------------------------------------------------------------

/// The app-wide settings, kept by the host in `state/settings.json` (one readable file). Every
/// value defaults to the app's behaviour before Settings existed, so an empty file changes nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub appearance: Appearance,
    pub folding: Folding,
    /// Each agent's defaults for new chats, and whether New chat offers it (part 2), by agent id.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub agents: std::collections::BTreeMap<String, AgentDefaults>,
    /// What new folders take, and how links and pages open.
    pub chat: ChatDefaults,
    /// Dictation, notifications and memory capture.
    pub switches: Switches,
    /// Where dictation's speech goes (Settings › Dictation). `None` only before the host's first
    /// start on this build, which carries the previous build's model over once and records the
    /// result; the page reads `None` as nothing chosen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dictation: Option<SpeechTo>,
    /// Push-to-talk keyboard shortcut (`dictation-fast-start`).
    /// Defaults to `Ctrl + Space`.
    pub dictation_hotkey: DictationHotkey,
    /// When true (default), holding bare `Space` outside text boxes/controls starts dictation at `0 ms`
    /// (`dictation-fast-start`).
    pub dictation_instant_unfocused_space: bool,
    /// Settings › Safe-Share: the words and the copy choice every window shares.
    pub safe_share: safeshare::SafeShareSettings,
    /// Settings › Harnesses: agent CPU/RAM/swap and Rust build-queue throttle preferences (`agent-build-governance`).
    #[serde(default)]
    pub governance: GovernanceSettings,
    /// Persisted `prototype.<flag>` toggles from Settings -> Prototypes (always OFF unless enabled).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub prototype: std::collections::BTreeMap<String, bool>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            appearance: Appearance::default(),
            folding: Folding::default(),
            agents: std::collections::BTreeMap::new(),
            chat: ChatDefaults::default(),
            switches: Switches::default(),
            dictation: None,
            dictation_hotkey: DictationHotkey::default(),
            dictation_instant_unfocused_space: true,
            safe_share: safeshare::SafeShareSettings::default(),
            governance: GovernanceSettings::default(),
            prototype: std::collections::BTreeMap::new(),
        }
    }
}

/// Agent resource governance & Rust build throttle preferences persisted in `settings.json`
/// (`governance.*`, active when `agent-build-governance` is enabled).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GovernanceSettings {
    /// Preset: `"quiet"`, `"balanced"` (default), or `"fast"`.
    pub preset: String,
    /// Optional custom shared RAM hard cap percentage (`50..=85`; `None` uses preset default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_hard_pct: Option<u32>,
    /// Optional custom swap spill cap in GB (`2..=8`; `None` uses preset default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swap_gb: Option<u32>,
    /// Optional custom concurrent Rust build slots (`1..=4`; `None` uses preset default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_slots: Option<u32>,
    /// Optional custom jobs per active Rust build (`1..=16`, server-clamped; `None` = Auto/preset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jobs_per_build: Option<u32>,
    /// Agent Rust dev/test debug info mode: `"lean"` (line-tables-only, default) or `"project"`.
    pub rust_debug: String,
    /// Optional `mold` linker (auto-ON by default whenever `mold` is detected on `PATH`).
    #[serde(default = "default_true_flag")]
    pub use_mold: bool,
    /// Shared per-project kernel-confined `sccache` (auto-ON when `rust-project-sccache` flag is
    /// enabled and `sccache` + host confinement are supported; user may still toggle OFF).
    #[serde(default = "default_true_flag")]
    pub rust_project_sccache_enabled: bool,
    /// Per-project `sccache` disk cap in GB (`2`, `4`, `8`, or `16`; default `4`).
    #[serde(default = "default_sccache_project_cap_gb")]
    pub sccache_project_cap_gb: u32,
    /// Global `sccache` disk cap across all projects in GB (`8`, `16`, or `32`; default `16`).
    #[serde(default = "default_sccache_global_cap_gb")]
    pub sccache_global_cap_gb: u32,
}

fn default_true_flag() -> bool {
    true
}

fn default_sccache_project_cap_gb() -> u32 {
    4
}

fn default_sccache_global_cap_gb() -> u32 {
    16
}

impl Default for GovernanceSettings {
    fn default() -> Self {
        Self {
            preset: "balanced".to_owned(),
            ram_hard_pct: None,
            swap_gb: None,
            build_slots: None,
            jobs_per_build: None,
            rust_debug: "lean".to_owned(),
            use_mold: true,
            rust_project_sccache_enabled: true,
            sccache_project_cap_gb: 4,
            sccache_global_cap_gb: 16,
        }
    }
}

/// Host-observed resource governance status and toolchain detection for Settings › Harnesses & About.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GovernanceAbout {
    /// True when Linux systemd slice + per-agent scopes are active; false in Basic mode.
    pub slice_active: bool,
    /// Exact dash-free slice name (e.g. `pioneeragents.slice`, `pioneeragentstest.slice`).
    pub slice_name: String,
    /// Calm plain-English reason when running in Basic mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    /// Calm notice if the last live `systemctl set-property` call failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apply_warning: Option<String>,
    /// Effective server-clamped limits currently applied.
    pub effective_ram_soft_pct: u32,
    pub effective_ram_hard_pct: u32,
    pub effective_swap_gb: u32,
    pub effective_build_slots: u32,
    pub effective_jobs_per_build: u32,
    pub max_jobs_allowed: u32,
    /// Detected machine total RAM in GiB (used for RAM-scaled default build slots).
    pub total_ram_gb: u32,
    /// Whether `cargo` was detected on this machine (`PATH` or `~/.cargo/bin/cargo`).
    pub rust_detected: bool,
    /// Compact detected Rust version (e.g. `"1.95.0"`), if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rust_version: Option<String>,
    /// Whether `mold` was detected on `PATH`.
    pub mold_detected: bool,
    /// Whether `sccache` was detected on trusted `PATH` / `~/.cargo/bin`.
    pub sccache_detected: bool,
    /// Whether this host supports full OS confinement for shared per-project `sccache` daemons.
    pub sccache_confinement_ready: bool,
    /// Calm plain-English reason when shared per-project `sccache` cannot run on this host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sccache_unavailable_reason: Option<String>,
    /// Whether the Gateway's read-only `cargo` shim is active and ready.
    pub shim_ready: bool,
    /// Always-ON probe: whether a local `sccache` server answered on `127.0.0.1:4226`.
    pub host_sccache_detected: bool,
    /// Effective slice CPUWeight (default 20).
    pub cpu_weight: u32,
    /// Nice increment applied to spawned agents (default 10).
    pub nice_increment: i32,
    /// Disk I/O priority label for Technical details (`"ionice -c 2 -n 7"` or `"not available"`).
    pub ionice_summary: String,
}

/// Bounded numeric stats for one per-project confined `sccache` cache instance.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectSccacheStats {
    pub project_key: String,
    pub project_label: String,
    pub running: bool,
    pub attached_sessions: usize,
    pub compile_requests: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_writes: u64,
    pub cache_size_bytes: u64,
}

/// Live summary returned by `GET /api/sccache/status` (bounded counters only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SccacheStatusSnapshot {
    pub enabled: bool,
    pub sccache_detected: bool,
    pub confinement_ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
    pub total_hits: u64,
    pub total_misses: u64,
    pub total_writes: u64,
    pub total_cache_bytes: u64,
    pub project_cap_gb: u32,
    pub global_cap_gb: u32,
    pub active_daemons: usize,
    pub projects: Vec<ProjectSccacheStats>,
}

/// Live local Rust build queue snapshot returned by `GET /api/build-queue/status`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BuildQueueSnapshot {
    pub active_slots: usize,
    pub max_slots: usize,
    pub waiting_count: usize,
    pub jobs_per_slot: usize,
    pub active: Vec<ActiveSlotInfo>,
}

/// One active build slot shown in Settings › Harnesses (server-side Privacy Mode masked).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActiveSlotInfo {
    pub lease_id: u64,
    pub label: String,
    pub subcommand: String,
    pub elapsed_secs: u64,
}

/// Push-to-talk hotkey for voice dictation (
/// `dictation-fast-start`). Always matched on `KeyboardEvent.code` so Linux XKB layouts
/// (e.g. `AltRight` emitting `key = "AltGraph"`) behave consistently.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DictationHotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// `KeyboardEvent.code` (e.g. `"Space"`, `"AltRight"`, `"KeyD"`, `"Backquote"`, `"F9"`).
    pub code: String,
}

impl Default for DictationHotkey {
    fn default() -> Self {
        Self::ctrl_space()
    }
}

impl DictationHotkey {
    pub fn ctrl_space() -> Self {
        Self { ctrl: true, alt: false, shift: false, code: "Space".into() }
    }

    pub fn alt_space() -> Self {
        Self { ctrl: false, alt: true, shift: false, code: "Space".into() }
    }

    pub fn right_alt() -> Self {
        Self { ctrl: false, alt: false, shift: false, code: "AltRight".into() }
    }

    /// Standalone `AltRight` (matched on `code == "AltRight"` ignoring `altKey` because XKB AltGr
    /// leaves `altKey == false` while US layouts set `altKey == true`).
    pub fn is_standalone_right_alt(&self) -> bool {
        !self.ctrl && !self.alt && !self.shift && self.code == "AltRight"
    }

    /// Whether `code` is a function key `F1`..=`F12`.
    pub fn is_function_key(code: &str) -> bool {
        code.strip_prefix('F')
            .and_then(|n| n.parse::<u8>().ok())
            .is_some_and(|n| (1..=12).contains(&n))
    }

    /// Short key label matching the Editor's `.kbd` chips (e.g. `"Ctrl Space"`, `"Alt Space"`,
    /// `"Right Alt"`, `"Ctrl Shift Space"`, `"F9"`).
    pub fn kbd_label(&self) -> String {
        if self.is_standalone_right_alt() {
            return "Right Alt".into();
        }
        let mut parts: Vec<String> = Vec::new();
        if self.ctrl {
            parts.push("Ctrl".into());
        }
        if self.alt {
            parts.push("Alt".into());
        }
        if self.shift {
            parts.push("Shift".into());
        }
        parts.push(Self::code_label(&self.code));
        parts.join(" ")
    }

    /// Human-readable label with `+` separators for Settings badges (e.g. `"Ctrl + Space"`,
    /// `"Alt + Space"`, `"Right Alt"`).
    pub fn display_label(&self) -> String {
        if self.is_standalone_right_alt() {
            return "Right Alt".into();
        }
        let mut parts: Vec<String> = Vec::new();
        if self.ctrl {
            parts.push("Ctrl".into());
        }
        if self.alt {
            parts.push("Alt".into());
        }
        if self.shift {
            parts.push("Shift".into());
        }
        parts.push(Self::code_label(&self.code));
        parts.join(" + ")
    }

    pub fn code_label(code: &str) -> String {
        if let Some(c) = code.strip_prefix("Key") {
            return c.to_owned();
        }
        if let Some(d) = code.strip_prefix("Digit") {
            return d.to_owned();
        }
        match code {
            "Space" => "Space".into(),
            "AltRight" => "Right Alt".into(),
            "Backquote" => "`".into(),
            "Minus" => "-".into(),
            "Equal" => "=".into(),
            "BracketLeft" => "[".into(),
            "BracketRight" => "]".into(),
            "Backslash" => "\\".into(),
            "Semicolon" => ";".into(),
            "Quote" => "'".into(),
            "Comma" => ",".into(),
            "Period" => ".".into(),
            "Slash" => "/".into(),
            other => other.to_owned(),
        }
    }

    /// Single-source-of-truth validation shared by Settings › Dictation's shortcut recorder and
    /// Stage-1 `SetSettings` validation (`host/src/settings.rs`).
    pub fn validate(&self) -> Result<(), &'static str> {
        let code = self.code.as_str();
        if code.is_empty() || code.len() > 32 || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err("choose a valid keyboard key code");
        }
        if matches!(
            code,
            "Escape"
                | "Tab"
                | "Enter"
                | "NumpadEnter"
                | "Backspace"
                | "Delete"
                | "CapsLock"
                | "MetaLeft"
                | "MetaRight"
                | "OSLeft"
                | "OSRight"
                | "ControlLeft"
                | "ControlRight"
                | "ShiftLeft"
                | "ShiftRight"
                | "AltLeft"
        ) {
            return Err("that key cannot be used as a push-to-talk shortcut");
        }
        if code == "AltRight" {
            if self.ctrl || self.alt || self.shift {
                return Err("Right Alt is supported as a standalone key without extra modifiers");
            }
            return Ok(());
        }
        let is_fn = Self::is_function_key(code);
        if !self.ctrl && !self.alt {
            if is_fn && !self.shift {
                if code == "F2" {
                    return Err("F2 is already used to rename the current chat");
                }
                return Ok(());
            }
            return Err("include Ctrl or Alt (or choose Right Alt or a function key) so normal typing is unaffected");
        }
        // Reserved browser and Editor shortcuts.
        if self.ctrl && !self.alt && !self.shift {
            if matches!(
                code,
                "KeyC"
                    | "KeyV"
                    | "KeyX"
                    | "KeyZ"
                    | "KeyK"
                    | "KeyN"
                    | "KeyB"
                    | "Comma"
                    | "Equal"
                    | "Minus"
                    | "Digit0"
                    | "End"
            ) {
                return Err("that shortcut is reserved by the browser or Editor");
            }
        }
        if !self.ctrl && self.alt && !self.shift {
            if matches!(
                code,
                "KeyW"
                    | "KeyP"
                    | "KeyS"
                    | "KeyA"
                    | "KeyR"
                    | "KeyF"
                    | "KeyU"
                    | "KeyH"
                    | "BracketLeft"
                    | "BracketRight"
                    | "Backslash"
                    | "Minus"
                    | "ArrowUp"
                    | "ArrowDown"
                    | "ArrowLeft"
            ) {
                return Err("that shortcut is reserved by the Editor");
            }
        }
        if self.ctrl && self.alt && !self.shift && code.starts_with("Digit") {
            return Err("Ctrl + Alt + digits switch workspace tabs");
        }
        Ok(())
    }
}

/// Where dictation's speech goes: chosen by the person in Settings › Dictation. Speech to text is
/// one more model task; which model runs it is theirs to say.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpeechTo {
    /// Nothing chosen: the microphone says to choose a model here.
    #[default]
    Nothing,
    /// A model folder on this machine (the layout `parakeet-rs` reads: `encoder-model.onnx`,
    /// `decoder_joint-model.onnx`, `vocab.txt`), run by the Gateway Service's own ONNX Runtime.
    /// Read again while the person speaks, so the words appear as they talk.
    Local { folder: String },
    /// A speech-to-text HTTP endpoint taking the usual `audio/transcriptions` form (a WAV `file`
    /// and a `model`) and answering `{"text": ...}`. The key is named by an environment variable of
    /// the Gateway Service's (empty: no key), never kept here. Read once, when the person stops.
    Service { url: String, model: String, key_env: String },
}

impl SpeechTo {
    /// The settings' choice, `None` read as nothing chosen.
    pub fn of(s: &AppSettings) -> SpeechTo {
        s.dictation.clone().unwrap_or_default()
    }

    pub fn chosen(&self) -> bool {
        !matches!(self, SpeechTo::Nothing)
    }

    /// The kind's name, as the settings file and the page say it.
    pub fn kind(&self) -> &'static str {
        match self {
            SpeechTo::Nothing => "nothing",
            SpeechTo::Local { .. } => "local",
            SpeechTo::Service { .. } => "service",
        }
    }
}

impl AppSettings {
    /// An agent's defaults (on, and its own defaults, when it has none set).
    pub fn agent(&self, id: &str) -> AgentDefaults {
        self.agents.get(id).cloned().unwrap_or_default()
    }
}

/// An agent's defaults for new chats. `None`: the agent's own default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentDefaults {
    /// Offered in New chat (off only hides it there; a running chat keeps running).
    pub on: bool,
    pub start_mode: Option<String>,
    /// For the outside agents (our harness's agents carry theirs on disk).
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Which folder the agent keeps its settings, chats and sign-in in (behind `agent-folders`): `pioneer`,
    /// Pioneer's own for it; `None` (or `own`): its own install's, as before. Not written while unset, so a file
    /// and the page's settings are as before the flag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Its terms were shown at its first New chat and the person went on (behind `agent-guidance`). Not written
    /// while false, so a file and the page's settings are as before the flag.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub terms_seen: bool,
}

impl Default for AgentDefaults {
    fn default() -> Self {
        Self { on: true, start_mode: None, model: None, effort: None, folder: None, terms_seen: false }
    }
}

/// What new folders take, and how links and pages open. (Terminal runs never show,: the
/// `terminal_runs` default once here is ignored when an older settings file has it.)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatDefaults {
    pub checkin_amber: u32,
    pub checkin_red: u32,
    /// Domains whose links open in their own browser tab, never the Browser pane: a link
    /// to one of them or a name under it (`gist.github.com` under `github.com`).
    pub own_tab: Vec<String>,
    /// Pages Codex shows that are outside the chat's folder: which it may open.
    pub pages_outside: shows::PagesOutside,
    /// The folders "folders on my allowed list" opens pages from.
    pub pages_allowed: Vec<String>,
    /// Chats left truly idle shut down by themselves: no turn running, no background command or
    /// sub-agent working, nothing waiting on the person.
    pub idle_shutdown: bool,
    /// How long a chat sits truly idle before it shuts down, in minutes (fractions allowed).
    pub idle_minutes: f64,
    /// Pinned favorite folders shown in the Folder Picker.
    #[serde(default)]
    pub favorite_folders: Vec<String>,
}

/// The sites known to refuse being shown inside another page (checked), the list's start.
pub const OWN_TAB_START: [&str; 6] = ["github.com", "google.com", "x.com", "news.ycombinator.com", "docs.anthropic.com", "ollama.com"];

impl Default for ChatDefaults {
    fn default() -> Self {
        Self { checkin_amber: 60, checkin_red: 240, own_tab: OWN_TAB_START.iter().map(|d| d.to_string()).collect(), pages_outside: shows::PagesOutside::Named, pages_allowed: vec![], idle_shutdown: true, idle_minutes: 30.0, favorite_folders: vec![] }
    }
}

/// A link's domain as the list and the pane name it: its host, lower case, without `www.`; `None` for
/// an address that is not http(s).
pub fn web_domain(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or(host);
    let host = if host.starts_with('[') { host.split(']').next().map(|h| format!("{h}]")).unwrap_or_default() } else { host.split(':').next().unwrap_or("").to_owned() };
    let host = host.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_owned();
    (!host.is_empty()).then_some(host)
}

/// Whether a domain is on the list: itself or a name under one on it.
pub fn on_own_tab_list(list: &[String], domain: &str) -> bool {
    list.iter().map(|d| d.trim().trim_start_matches("www.").to_ascii_lowercase()).any(|d| !d.is_empty() && (domain == d || domain.ends_with(&format!(".{d}"))))
}

/// `host/git` `Frame` result: whether the address may be shown inside another page, as its
/// answer's `X-Frame-Options` and CSP `frame-ancestors` say; whether it is a PDF; and why, in words.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FrameAnswer {
    pub allows: bool,
    #[serde(default)]
    pub pdf: bool,
    #[serde(default)]
    pub why: String,
}

/// The switches (all on: today's behaviour).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Switches {
    pub dictation: bool,
    pub notify_waiting: bool,
    pub notify_finished: bool,
    /// Capture this host's harness chats into the memory; a `--no-memory` launch always wins.
    pub memory: bool,
}

impl Default for Switches {
    fn default() -> Self {
        Self { dictation: true, notify_waiting: true, notify_finished: true, memory: true }
    }
}

/// Text sizes (px), density and the reply line width.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    /// Menus, lists, headers: everything but chat text and code.
    pub ui_px: f32,
    /// Replies, your messages and thinking.
    pub chat_px: f32,
    /// Code blocks, tool output, the Code view.
    pub code_px: f32,
    pub density: Density,
    pub reply_width: ReplyWidth,
    /// The colour scheme (`appearance.colours`; stage 1 settings format).
    pub colours: Colours,
    /// Panel Top Session Title: each chat pane's name on its own line at the top of its header.
    /// Read only while the `panel-top-title` development flag is on; on unless switched off (the owner's answer,
    /// so settings written before it read as on.
    pub panel_top_title: bool,
}

/// The Editor's colour scheme (14 Dark + 6 Light). Default `TokyoNight` keeps the exact
/// `"tokyo-night"` key (`#0d1017` Pioneer Dark) for seamless compatibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Colours {
    #[default]
    #[serde(rename = "tokyo-night")]
    TokyoNight,
    #[serde(rename = "tokyo-night-storm")]
    TokyoNightStorm,
    #[serde(rename = "catppuccin-mocha")]
    CatppuccinMocha,
    #[serde(rename = "catppuccin-macchiato")]
    CatppuccinMacchiato,
    #[serde(rename = "gruvbox-dark")]
    GruvboxDark,
    #[serde(rename = "nord")]
    Nord,
    #[serde(rename = "dracula")]
    Dracula,
    #[serde(rename = "one-dark-pro")]
    OneDarkPro,
    #[serde(rename = "solarized-dark")]
    SolarizedDark,
    #[serde(rename = "rose-pine")]
    RosePine,
    #[serde(rename = "kanagawa")]
    Kanagawa,
    #[serde(rename = "everforest-dark")]
    EverforestDark,
    #[serde(rename = "noctis")]
    Noctis,
    #[serde(rename = "high-contrast-dark")]
    HighContrastDark,
    #[serde(rename = "pioneer-light")]
    PioneerLight,
    #[serde(rename = "catppuccin-latte")]
    CatppuccinLatte,
    #[serde(rename = "solarized-light")]
    SolarizedLight,
    #[serde(rename = "gruvbox-light")]
    GruvboxLight,
    #[serde(rename = "rose-pine-dawn")]
    RosePineDawn,
    #[serde(rename = "github-light")]
    GitHubLight,
}

impl Colours {
    pub const ALL: &'static [Colours] = &[
        Colours::TokyoNight,
        Colours::TokyoNightStorm,
        Colours::CatppuccinMocha,
        Colours::CatppuccinMacchiato,
        Colours::GruvboxDark,
        Colours::Nord,
        Colours::Dracula,
        Colours::OneDarkPro,
        Colours::SolarizedDark,
        Colours::RosePine,
        Colours::Kanagawa,
        Colours::EverforestDark,
        Colours::Noctis,
        Colours::HighContrastDark,
        Colours::PioneerLight,
        Colours::CatppuccinLatte,
        Colours::SolarizedLight,
        Colours::GruvboxLight,
        Colours::RosePineDawn,
        Colours::GitHubLight,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Colours::TokyoNight => "tokyo-night",
            Colours::TokyoNightStorm => "tokyo-night-storm",
            Colours::CatppuccinMocha => "catppuccin-mocha",
            Colours::CatppuccinMacchiato => "catppuccin-macchiato",
            Colours::GruvboxDark => "gruvbox-dark",
            Colours::Nord => "nord",
            Colours::Dracula => "dracula",
            Colours::OneDarkPro => "one-dark-pro",
            Colours::SolarizedDark => "solarized-dark",
            Colours::RosePine => "rose-pine",
            Colours::Kanagawa => "kanagawa",
            Colours::EverforestDark => "everforest-dark",
            Colours::Noctis => "noctis",
            Colours::HighContrastDark => "high-contrast-dark",
            Colours::PioneerLight => "pioneer-light",
            Colours::CatppuccinLatte => "catppuccin-latte",
            Colours::SolarizedLight => "solarized-light",
            Colours::GruvboxLight => "gruvbox-light",
            Colours::RosePineDawn => "rose-pine-dawn",
            Colours::GitHubLight => "github-light",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|c| c.key() == key)
    }

    pub fn is_light(self) -> bool {
        matches!(
            self,
            Colours::PioneerLight
                | Colours::CatppuccinLatte
                | Colours::SolarizedLight
                | Colours::GruvboxLight
                | Colours::RosePineDawn
                | Colours::GitHubLight
        )
    }
}

impl Default for Appearance {
    fn default() -> Self {
        Self { ui_px: Self::UI, chat_px: Self::CHAT, code_px: Self::CODE, density: Density::Comfortable, reply_width: ReplyWidth::Ch120, colours: Colours::TokyoNight, panel_top_title: true }
    }
}

impl Appearance {
    /// Today's sizes, before Settings.
    pub const UI: f32 = 13.0;
    pub const CHAT: f32 = 13.0;
    pub const CODE: f32 = 11.5;
    /// The steppers' bounds and step.
    pub const MIN: f32 = 10.0;
    pub const MAX: f32 = 22.0;
    pub const STEP: f32 = 0.5;

    /// Each size stepped by `steps` (Ctrl + is 1, Ctrl − is −1), within the bounds.
    pub fn stepped(&self, steps: f32) -> Self {
        let s = |v: f32| (v + steps * Self::STEP).clamp(Self::MIN, Self::MAX);
        Self { ui_px: s(self.ui_px), chat_px: s(self.chat_px), code_px: s(self.code_px), ..self.clone() }
    }

    /// The three sizes back to today's (Ctrl 0); density and width stay.
    pub fn reset_sizes(&self) -> Self {
        Self { ui_px: Self::UI, chat_px: Self::CHAT, code_px: Self::CODE, ..self.clone() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Density {
    #[default]
    Comfortable,
    Compact,
}

/// How wide prose in a reply runs; code, tables, diffs and output always take the pane's width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ReplyWidth {
    #[serde(rename = "80")]
    Ch80,
    #[serde(rename = "100")]
    Ch100,
    #[default]
    #[serde(rename = "120")]
    Ch120,
    #[serde(rename = "pane")]
    Pane,
}

/// What folds by itself. A fold made by hand always wins.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Folding {
    /// A sub-agent's branch when it finishes (today: it folds).
    pub subagents: WhenDone,
    /// An edit's or a command's card when it finishes (today: it stays open; other cards start closed).
    pub tools: WhenDone,
    /// Thinking starts open (today: folded).
    pub thinking_open: bool,
    /// Long output: `None` folds output over 8 KB to 40 lines (today); `Some(n)` folds output over
    /// n lines (or 8 KB) to n lines.
    pub output_lines: Option<u32>,
    /// What you open or close is kept per chat (today: yes).
    pub remember: bool,
}

impl Default for Folding {
    fn default() -> Self {
        Self { subagents: WhenDone::Fold, tools: WhenDone::KeepOpen, thinking_open: false, output_lines: None, remember: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhenDone {
    #[default]
    Fold,
    KeepOpen,
}

/// One release, as the host finds it on disk.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReleaseInfo {
    /// `r20261014-130523-ff0435c164`, or "working tree" for a dev host.
    pub tag: String,
    pub commit: Option<String>,
    /// When it was built (from the tag), as RFC 3339.
    pub made: Option<String>,
}

/// Dictation on this host: whether the chosen place can take speech, and what it lacks.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DictationInfo {
    /// The speech runtime the Gateway Service carries, for a model on this machine.
    pub runtime: String,
    /// The chosen model folder holds a model, or the service has an address and its key's
    /// variable (if named) is set. False with nothing chosen.
    pub ready: bool,
    /// What it is, or what it lacks, in plain words.
    pub note: String,
}

/// Memory capture on this host.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemoryInfo {
    /// The host was started to capture (no `--no-memory`).
    pub launch_on: bool,
    /// Where captured chats go, in words.
    pub store: String,
    /// This instance's store address, from its env file; `None`: it captures nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// Why nothing is captured right now, in words, if so: the env file turns it off,
    /// `~/.pioneer/config` names no Datalake Service, or the memory client is not installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_not: Option<String>,
    /// Each agent's capture route.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<MemoryRouteLine>,
    /// The after-switch check, the last time it ran: what isn't in the store up to its end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caught_up: Option<MemoryCaughtUp>,
    /// Sends of our harness's chats waiting to be tried again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<MemoryPending>,
    /// The last sweep's answer, its warning whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sweep: Option<MemorySweep>,
    /// With `memory-sweep-every-agent` on: whether the sweep asks every agent, or why it can't yet (memory's client
    /// doesn't take the list), in words. `None` with the flag off: nothing shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every_agent: Option<String>,
    /// With `memory-public-id-name` on: whether the viewer's id and a chat's name go through memory's public commands
    /// (`dt id`, `dt name`), or why not yet, in words. `None` with the flag off: nothing shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_id_name: Option<String>,
    /// Live Memory Service processing health rolled up from `GET {store}/health`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_health: Option<MemoryServiceHealth>,
}

/// Overall health status of the configured Memory Service (`GET /health`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryHealthStatus {
    Ok,
    Warning,
    Error,
    Unreachable,
    Checking,
}

/// Severity of one plain-English Memory health issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryIssueSeverity {
    Warning,
    Error,
}

/// One sanitized, plain-English issue reported by Memory Service `GET /health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryHealthIssue {
    pub code: String,
    pub severity: MemoryIssueSeverity,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
}

/// Sanitized snapshot of the configured Memory Service's processing health.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryServiceHealth {
    pub status: MemoryHealthStatus,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<MemoryHealthIssue>,
    pub checked_at: String,
}

/// A send that has not got in yet.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemoryPending {
    pub id: String,
    pub since: String,
    pub attempts: u32,
    pub error: String,
    /// When it is tried next.
    pub next: String,
}

/// What the last sweep said.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemorySweep {
    pub at: String,
    /// It ran (the store answered).
    pub ok: bool,
    /// Its warning, whole (or why it failed); empty when it had none.
    pub warning: String,
    /// Its report (JSON, as the client wrote it).
    pub report: String,
    /// What the chat then sent of what it found, by outcome (the chat sends it itself).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sent: String,
}

/// The after-switch check, read only: every Claude and Codex conversation on this machine
/// and every harness chat, against the store; anything not in it up to its end is listed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemoryCaughtUp {
    /// When it ran (RFC 3339).
    pub at: String,
    /// Pieces looked at (conversations, their sub-agents and side files, harness chats).
    pub pieces: u32,
    /// In the store up to their end.
    pub caught_up: u32,
    /// Not in it up to their end, furthest behind first among those the store has none of.
    pub behind: Vec<MemoryBehind>,
    /// Pieces that could not be read, with why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unreadable: Vec<String>,
    /// Entries memory's client refused (a label it doesn't take, a file gone), with why (`memory-sweep-every-agent`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<String>,
    /// Of those not in, how many the store holds none of, fewer than once sent, or fewer of otherwise, as memory's
    /// client counts them (`memory-sweep-every-agent`; `None`: not counted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<MemoryBehindKinds>,
    /// Why it could not run, when it could not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One piece the store is behind on: what it is, the rows on disk and the rows the store holds.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemoryBehind {
    pub id: String,
    pub what: String,
    pub disk: u64,
    pub store: u64,
}

/// The memory service's own counts of the pieces not in the store up to their end (its `dt behind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemoryBehindKinds {
    /// The store holds none of it.
    pub missing: u64,
    /// The store holds fewer rows than were once sent.
    pub lost: u64,
    /// Anything else short.
    pub behind: u64,
}

impl MemoryBehindKinds {
    /// "1 missing, 0 lost, 2 behind".
    pub fn words(&self) -> String {
        format!("{} missing, {} lost, {} behind", self.missing, self.lost, self.behind)
    }
}

impl MemoryBehind {
    /// "not in the store (0 of 4 rows)", "2 rows behind (the store holds 2 of 4)".
    pub fn how_far(&self) -> String {
        if self.store == 0 {
            format!("not in the store (0 of {} rows)", self.disk)
        } else {
            let n = self.disk.saturating_sub(self.store);
            format!("{n} row{} behind (the store holds {} of {})", if n == 1 { "" } else { "s" }, self.store, self.disk)
        }
    }
}

/// One agent's capture route, as Settings, Memory shows it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemoryRouteLine {
    pub agent: String,
    pub name: String,
    /// "this app" (every agent), or "not yet".
    pub route: String,
    /// The store's source label: `pioneer`, `codex`, `claude-code`.
    pub label: String,
}

/// On-demand actions triggered from Settings › Memory against this instance's capture store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryAction {
    /// Flush pending captures, run a sweep, then trigger `POST /pass/run`.
    RunPass,
    /// Trigger `POST /cleanup/run`.
    RunCleanup,
    /// Query `GET /health` for live `pass` progress.
    Status,
}

/// Summary of the most recent completed pass/cleanup reported by Datalake `GET /health`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemoryPassLast {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub started: Option<String>,
    #[serde(default)]
    pub finished: Option<String>,
    #[serde(default)]
    pub seconds: Option<u64>,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
}

/// Live pass/cleanup status from Datalake `GET /health` (`"pass"` object).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemoryPassStatus {
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub started: Option<String>,
    #[serde(default)]
    pub last: Option<MemoryPassLast>,
}

/// Result returned for `PageToHost::MemoryAction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryActionResult {
    pub ok: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass: Option<MemoryPassStatus>,
}

/// One warning entry inside `storage_health.warnings`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StorageHealthWarning {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub message: String,
}

/// Extracted `storage_health` object from Datalake `GET /health`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct StorageHealth {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub checked_at_unix: Option<i64>,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub live_bytes: u64,
    #[serde(default)]
    pub bloat_ratio: f64,
    #[serde(default)]
    pub table_count: u32,
    #[serde(default)]
    pub stale_tags: Vec<String>,
    #[serde(default)]
    pub has_fresh_tag: bool,
    #[serde(default)]
    pub missing_from_catalog: Vec<String>,
    #[serde(default)]
    pub local_free_gib: Option<f64>,
    #[serde(default)]
    pub seaweedfs_garbage_bytes: Option<u64>,
    #[serde(default)]
    pub seaweedfs_max_volume_garbage_pct: Option<f64>,
    #[serde(default)]
    pub warnings: Vec<StorageHealthWarning>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Gateway response for `GET /api/memory/storage-health`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct StorageHealthResponse {
    pub available: bool,
    #[serde(default)]
    pub storage_health: Option<StorageHealth>,
}

/// Snapshot retention counts (`daily` and `weekly`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupRetention {
    #[serde(default = "default_retention_daily")]
    pub daily: u32,
    #[serde(default = "default_retention_weekly")]
    pub weekly: u32,
}

fn default_retention_daily() -> u32 {
    7
}

fn default_retention_weekly() -> u32 {
    4
}

impl Default for BackupRetention {
    fn default() -> Self {
        Self {
            daily: default_retention_daily(),
            weekly: default_retention_weekly(),
        }
    }
}

/// Live progress reported while a Memory backup is running.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BackupProgress {
    #[serde(default, alias = "stage")]
    pub phase: Option<String>,
    #[serde(default)]
    pub tables_done: Option<u32>,
    #[serde(default)]
    pub tables_total: Option<u32>,
    #[serde(default, alias = "percent")]
    pub progress_pct: Option<u8>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub bytes_written: Option<u64>,
    #[serde(default)]
    pub elapsed_s: Option<u64>,
}

/// Receipt of the most recent completed or failed Memory backup.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BackupLast {
    #[serde(default)]
    pub started: Option<String>,
    #[serde(default)]
    pub finished: Option<String>,
    #[serde(default)]
    pub seconds: Option<u64>,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub snapshot_id: Option<String>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub tables: Option<u32>,
    #[serde(default)]
    pub error_code: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// One verified or recorded snapshot entry inside `backup/status`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BackupSnapshot {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub pinned: bool,
}

/// Cached backup status returned by Datalake `GET /backup/status` and proxied by Gateway.
/// Accepts both nested (`retention`, `progress`, `last`) and flat fields for forward compatibility.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MemoryBackupStatus {
    #[serde(default)]
    pub store_id: Option<String>,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub started: Option<String>,
    #[serde(default)]
    pub destination: Option<String>,
    #[serde(default)]
    pub destination_reachable: Option<bool>,
    #[serde(default)]
    pub destination_free_gib: Option<f64>,
    #[serde(default)]
    pub permissions_enforced: Option<bool>,
    #[serde(default)]
    pub schedule: Option<String>,
    #[serde(default)]
    pub next_scheduled: Option<String>,
    #[serde(default)]
    pub retention: Option<BackupRetention>,
    #[serde(default)]
    pub retention_daily: Option<u32>,
    #[serde(default)]
    pub retention_weekly: Option<u32>,
    #[serde(default)]
    pub progress: Option<BackupProgress>,
    #[serde(default, alias = "stage")]
    pub phase: Option<String>,
    #[serde(default, alias = "percent")]
    pub progress_pct: Option<u8>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub tables_done: Option<u32>,
    #[serde(default)]
    pub tables_total: Option<u32>,
    #[serde(default)]
    pub bytes_written: Option<u64>,
    #[serde(default)]
    pub elapsed_s: Option<u64>,
    #[serde(default)]
    pub last: Option<BackupLast>,
    #[serde(default)]
    pub last_backup: Option<BackupLast>,
    #[serde(default)]
    pub snapshots: Vec<BackupSnapshot>,
}

impl MemoryBackupStatus {
    pub fn effective_schedule(&self) -> &str {
        match self.schedule.as_deref() {
            Some("daily") => "daily",
            _ => "off",
        }
    }

    pub fn effective_retention(&self) -> BackupRetention {
        let base = self.retention.clone().unwrap_or_default();
        BackupRetention {
            daily: self.retention_daily.unwrap_or(base.daily),
            weekly: self.retention_weekly.unwrap_or(base.weekly),
        }
    }

    pub fn effective_phase(&self) -> Option<&str> {
        self.progress
            .as_ref()
            .and_then(|p| p.phase.as_deref())
            .or(self.phase.as_deref())
            .filter(|s| !s.trim().is_empty())
    }

    pub fn effective_detail(&self) -> Option<&str> {
        self.progress
            .as_ref()
            .and_then(|p| p.detail.as_deref())
            .or(self.detail.as_deref())
            .filter(|s| !s.trim().is_empty())
    }

    pub fn effective_tables_done(&self) -> Option<u32> {
        self.progress
            .as_ref()
            .and_then(|p| p.tables_done)
            .or(self.tables_done)
    }

    pub fn effective_tables_total(&self) -> Option<u32> {
        self.progress
            .as_ref()
            .and_then(|p| p.tables_total)
            .or(self.tables_total)
    }

    pub fn effective_bytes_written(&self) -> Option<u64> {
        self.progress
            .as_ref()
            .and_then(|p| p.bytes_written)
            .or(self.bytes_written)
    }

    pub fn effective_elapsed_s(&self) -> Option<u64> {
        self.progress
            .as_ref()
            .and_then(|p| p.elapsed_s)
            .or(self.elapsed_s)
    }

    pub fn effective_progress_pct(&self) -> u8 {
        if let Some(pct) = self
            .progress
            .as_ref()
            .and_then(|p| p.progress_pct)
            .or(self.progress_pct)
        {
            return pct.min(100);
        }
        if let (Some(done), Some(total)) = (self.effective_tables_done(), self.effective_tables_total()) {
            if total > 0 {
                return ((u64::from(done) * 100) / u64::from(total)).min(100) as u8;
            }
        }
        0
    }

    pub fn effective_last(&self) -> Option<&BackupLast> {
        self.last.as_ref().or(self.last_backup.as_ref())
    }
}

/// The host's own facts, for About and releases, Dictation and Memory.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HostAbout {
    /// The instance's own name for itself ("production", "test", "scratch": the checks' throwaway
    /// host, "dev"), as its files say (`PIONEER_CHAT_INSTANCE`); empty for a release install, which is
    /// just the Editor and names no environment.
    pub env: String,
    /// The development flag (`--dev`, `PIONEER_DEV`): only then does Settings show what only this
    /// project's own instances can act on (deploy scripts, our harness's labels).
    #[serde(default)]
    pub dev: bool,
    pub port: u16,
    /// The release this host runs (a dev host: the working tree and its commit).
    pub release: Option<ReleaseInfo>,
    /// The release this environment ran before.
    pub previous: Option<ReleaseInfo>,
    /// What each environment runs now: ("production", …), ("test", …).
    pub envs: Vec<(String, ReleaseInfo)>,
    pub state_dir: String,
    pub dictation: DictationInfo,
    pub memory: MemoryInfo,
    /// The allowed hosts (Settings › Gateway): saved, running, and what is always allowed.
    #[serde(default)]
    pub gateway: GatewayHosts,
    /// Agent resource governance, Rust/mold detection, and host sccache notice (Settings › Harnesses & About).
    #[serde(default)]
    pub governance: GovernanceAbout,
}

/// The Gateway's allowed hosts: `gateway.allowed_hosts` in `~/.pioneer/config`, read at
/// the Gateway's start. Settings shows the list the file holds, the list this Gateway runs with, and what is
/// always allowed; a change is written to the file and takes effect at the next start.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GatewayHosts {
    /// The file, as shown (`~/.pioneer/config`).
    pub file: String,
    /// What the file holds now (`gateway.allowed_hosts`), each as [`host_entry`] writes it.
    pub saved: Vec<String>,
    /// What this Gateway started with (the file's list then, or the override's).
    pub running: Vec<String>,
    /// Always allowed: `localhost:<port>`, `127.0.0.1:<port>`.
    pub always: Vec<String>,
    /// `gateway.reachable` as this Gateway started.
    pub reachable: bool,
    /// What reachable adds by name: `<hostname>:<port>`, `<hostname>.local:<port>`.
    pub reachable_adds: Vec<String>,
    /// `PIONEER_CHAT_ALLOWED_HOSTS` replaces the file's list for this instance: its list (Settings shows it
    /// and does not edit the file).
    pub overridden: Option<Vec<String>>,
    /// The file could not be read as TOML (or its list is not valid): why. Nothing is written then.
    pub error: Option<String>,
}

/// `host/set_allowed_hosts` params: the whole new list.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SetAllowedHosts {
    pub hosts: Vec<String>,
}

/// One allowed host, or a Host header, as compared: `name:port`, the name lower case with a trailing dot
/// dropped, the port a number from 1 to 65535. None when it isn't one: no port, an empty name, a wildcard
/// or any character a host name or IP address doesn't have. (The Gateway's guard and its bootstrap file
/// use this one rule; Settings checks an entry with it before sending.)
pub fn host_entry(s: &str) -> Option<String> {
    let s = s.trim().to_ascii_lowercase();
    let (name, port) = s.rsplit_once(':')?;
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) || port.len() > 5 {
        return None;
    }
    let port: u16 = port.parse().ok().filter(|p| *p > 0)?;
    if let Some(ip6) = name.strip_prefix('[').and_then(|n| n.strip_suffix(']')) {
        return ip6.parse::<std::net::Ipv6Addr>().is_ok().then(|| format!("[{ip6}]:{port}"));
    }
    let name = name.strip_suffix('.').unwrap_or(name);
    let labels_ok = !name.is_empty()
        && name.split('.').all(|l| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') && !l.starts_with('-') && !l.ends_with('-'));
    labels_ok.then(|| format!("{name}:{port}"))
}

/// [`host_entry`], with the reason when an entry is refused, in the bootstrap file's words.
pub fn host_entry_checked(s: &str) -> Result<String, String> {
    if let Some(e) = host_entry(s) {
        return Ok(e);
    }
    let t = s.trim();
    let why = if t.is_empty() {
        "empty".to_owned()
    } else if t.contains('*') {
        "no wildcards: name the host exactly".to_owned()
    } else if t.contains("://") || t.contains('/') {
        "a host and its port only, no scheme or path".to_owned()
    } else if !t.contains(':') || t.ends_with(':') || t.ends_with(']') {
        "the port is required".to_owned()
    } else if t.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().ok().filter(|p| *p > 0).is_none()) {
        "the port must be a number from 1 to 65535".to_owned()
    } else {
        "not a host name or IP address".to_owned()
    };
    Err(format!("`{t}` must be \"name:port\", exact (no wildcards; the port required): {why}"))
}

/// `host/settings` params: the app-wide settings and the host's facts.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SettingsState {
    pub settings: AppSettings,
    pub about: HostAbout,
    /// The Gateway Service's settings revision these were read at (it counts every change): the page's
    /// writes carry it as their `base_rev`.
    #[serde(default)]
    pub rev: u64,
    /// The page's own: why its last change was not saved (a stale write), until its next change.
    #[serde(skip)]
    pub refused: Option<String>,
}

/// `host/set_settings` params: the Editor's change, one entry per setting it changed (the list's keys,
/// as [`app_setting_values`] names them), with the revision the page last read. A key another writer
/// changed since then is refused (stale), never overwritten.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SetSettings {
    pub base_rev: u64,
    pub changes: Vec<SettingChange>,
}

/// A change of an Editor-only setting the Gateway Service holds until a person allows it in an Editor page
/// `models.dictation`, `harness.agents.*`, a folder's kept rules or agents' rules.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PendingChange {
    pub id: String,
    /// What changes, in plain words.
    pub what: String,
    pub from: String,
    pub to: String,
    /// Who or what asked: "the Editor's Settings page", "an Always answer in a chat", "another connection".
    pub requested_by: String,
    /// `settings`, `approval` or `connection`.
    pub origin: String,
    /// This page's own request.
    #[serde(default)]
    pub yours: bool,
    pub at_ms: u64,
    pub expires_ms: u64,
    /// `open` or `expired`.
    pub state: String,
    /// The one-time token Allow and Refuse carry; only a connection that loaded the page gets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// `host/pending`: every change waiting on a person (and those that expired unanswered).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PendingList {
    pub items: Vec<PendingChange>,
    /// How long one waits before it expires, in seconds.
    #[serde(default)]
    pub secs: u64,
}

/// `host/answer_change` params: a person's Allow or Refuse, with the pending change's one-time token.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AnswerChange {
    pub pending: String,
    pub token: String,
    pub allow: bool,
}

/// One setting's new value; `None` (absent): back to its default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingChange {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
}

/// The app-wide settings as the Gateway Service's settings list names them (Stage 1 of the settings
/// format): `appearance.ui_px`, `agents.<id>.start_mode`, `models.dictation`, … each with its value.
/// `models.dictation` only once dictation's choice is recorded.
pub fn app_setting_values(s: &AppSettings) -> std::collections::BTreeMap<String, serde_json::Value> {
    let mut out = std::collections::BTreeMap::new();
    let Ok(serde_json::Value::Object(top)) = serde_json::to_value(s) else { return out };
    for (sec, v) in top {
        match (sec.as_str(), v) {
            ("agents", serde_json::Value::Object(agents)) => {
                for (id, d) in agents {
                    if let serde_json::Value::Object(d) = d {
                        for (k, x) in d {
                            out.insert(format!("agents.{id}.{k}"), x);
                        }
                    }
                }
            }
            ("dictation", x) => {
                out.insert("models.dictation".into(), x);
            }
            ("dictation_hotkey", x) => {
                out.insert("dictation.hotkey".into(), x);
            }
            ("dictation_instant_unfocused_space", x) => {
                out.insert("dictation.instant_unfocused_space".into(), x);
            }
            (_, serde_json::Value::Object(fields)) => {
                for (k, x) in fields {
                    out.insert(format!("{sec}.{k}"), x);
                }
            }
            _ => {}
        }
    }
    out
}

/// Where a key of the list sits in [`AppSettings`]' JSON (`agents.<id>.on` → agents, id, on;
/// `models.dictation` → dictation); `None` for a key that is not one of the app-wide settings.
pub fn app_setting_path(key: &str) -> Option<Vec<String>> {
    if key == "models.dictation" {
        return Some(vec!["dictation".into()]);
    }
    if key == "dictation.hotkey" {
        return Some(vec!["dictation_hotkey".into()]);
    }
    if key == "dictation.instant_unfocused_space" {
        return Some(vec!["dictation_instant_unfocused_space".into()]);
    }
    if let Some(rest) = key.strip_prefix("agents.") {
        let (id, field) = rest.rsplit_once('.')?;
        return (!id.is_empty() && ["on", "start_mode", "model", "effort", "folder", "terms_seen"].contains(&field)).then(|| vec!["agents".into(), id.into(), field.into()]);
    }
    if let Some(flag) = key.strip_prefix("prototype.") {
        return (!flag.is_empty() && !flag.contains('.')).then(|| vec!["prototype".into(), flag.into()]);
    }
    let (sec, field) = key.split_once('.')?;
    (["appearance", "folding", "chat", "switches", "safe_share", "governance"].contains(&sec) && !field.contains('.')).then(|| vec![sec.into(), field.into()])
}

/// The per-key changes from `before` to `after` (the Editor's whole-settings change, made per key).
pub fn settings_changes(before: &AppSettings, after: &AppSettings) -> Vec<SettingChange> {
    let (a, b) = (app_setting_values(before), app_setting_values(after));
    let mut out: Vec<SettingChange> = b.iter().filter(|(k, v)| a.get(*k) != Some(*v)).map(|(k, v)| SettingChange { key: k.clone(), value: Some(v.clone()) }).collect();
    out.extend(a.keys().filter(|k| !b.contains_key(*k)).map(|k| SettingChange { key: k.clone(), value: None }));
    out
}

/// A pane's widget other than a chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneWidget {
    pub kind: WidgetKind,
    /// The folder it is bound to (absolute).
    pub folder: String,
    /// The Code widget's open files (relative to the folder), in tab order; the Browser pane's
    /// addresses, in the order it opened them.
    #[serde(default)]
    pub open: Vec<String>,
    /// The Browser pane's place in `open` (← and →); `None`: the last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u32>,
}

/// A widget's kind: its id in the page's widget registry ("git", "code", …). A string, so a
/// new widget needs no change here or to what is saved.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WidgetKind(pub String);

impl WidgetKind {
    pub fn new(id: &str) -> Self {
        Self(id.to_owned())
    }
    pub fn id(&self) -> &str {
        &self.0
    }
}

/// `host/memory` params (the Session viewer): what the pane asks the Memory Service this instance
/// captures to, through the Gateway Service, read only. The answers are the the memory service's own JSON, passed on;
/// nothing is worked out on the way (no cover, no fill, no token count).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum MemoryRequest {
    /// A chat's id in the memory and the memory's record of it (its beats, its messages, how far narrated).
    Chat { chat: String },
    /// A session's blocks, rank by rank, as the memory holds them, with its record.
    Pyramid { session: String },
    /// The the memory service's own read of the session (or of beats `start`..`end`) at `budget`, with each block's text.
    Express {
        session: String,
        budget: u32,
        shape: Shape,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end: Option<u32>,
        /// The building rank, for `Shape::RankTarget` only (the memory requires it there: 4, 16, 64, 256).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        build_rank: Option<u32>,
    },
}

/// The read's shape, as the memory names it: uniform over the span, recent (detail on the newest), or rank
/// target (the read a building rank would take).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    #[default]
    Uniform,
    Recent,
    RankTarget,
}

impl Shape {
    /// The the memory service's own word for it (`mode` in its express).
    pub fn mode(self) -> &'static str {
        match self {
            Shape::Uniform => "uniform",
            Shape::Recent => "recent",
            Shape::RankTarget => "rank_target",
        }
    }

    /// Its name on the page.
    pub fn label(self) -> &'static str {
        match self {
            Shape::Uniform => "uniform",
            Shape::Recent => "recent",
            Shape::RankTarget => "rank target",
        }
    }
}

/// `host/memory_changed`: the memory says this session's blocks may have changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryChanged {
    pub session: String,
}

/// `host/git` params.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum GitRequest {
    /// The history: every branch, or `range` only: one branch's history (`main`), or a
    /// comparison (`main...side`).
    Log {
        folder: String,
        limit: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        range: Option<String>,
    },
    Show { folder: String, sha: String },
    Status { folder: String },
    Diff { folder: String, path: String, staged: bool },
    /// One level of the Code view's tree: `dir` relative to `folder` ("" for the folder
    /// itself), folders first, then files. Result: `Vec<PathEntry>`.
    Level {
        folder: String,
        dir: String,
        #[serde(default)]
        show_hidden: bool,
    },
    /// Names matching `query` across the folder's whole tree, a slice at a time: no `search` starts
    /// one; its id goes on, until `done`. Result: `FindPage`.
    Find {
        folder: String,
        query: String,
        #[serde(default)]
        search: Option<u64>,
        #[serde(default)]
        show_hidden: bool,
    },
    /// Create one subfolder `name` inside `parent` (relative to `folder`, "" for root) (`file-browser-improvements`).
    CreateDir { folder: String, parent: String, name: String },
    Read { folder: String, path: String },
    Stat { folder: String, path: String },
    Write { folder: String, path: String, text: String },
    SetCheckin { folder: String, amber_min: u32, red_min: u32 },
    /// One folder's entries in `folder` (`dir` relative, "" for the folder itself), for `@` path
    /// completion. Result: `Vec<PathEntry>`.
    List { folder: String, dir: String },
    /// Files pasted or dropped by their absolute paths. Result: `Vec<AttachFile>`.
    Attach { folder: String, paths: Vec<String> },
    /// A file the browser gave without a path, its bytes in base64, kept with the chat in
    /// the host's state. Result: `Uploaded`.
    Upload { folder: String, session: String, name: String, mime: String, data: String },
    /// An image for the tray, its bytes in base64, kept with the chat in the host's state
    /// at once, so the unsent message holds only a reference to it. Result: `KeptImage`.
    KeepImage { folder: String, session: String, mime: String, data: String },
    /// Copy an uploaded file (`upload`, its id) or a file elsewhere (`path`, absolute) into the
    /// folder at `to` (relative; ending in `/` keeps the name). Never overwrites. Result: `Copied`.
    CopyIn {
        folder: String,
        #[serde(default)]
        upload: Option<String>,
        #[serde(default)]
        path: Option<String>,
        to: String,
    },
    /// May a web address be shown inside another page? The host asks the site once per
    /// origin and reads its answer's headers. Result: `FrameAnswer`.
    Frame { url: String },
    /// File heat: every file changed since the last check-in with its lines added and
    /// removed against `HEAD`, and its recent activity (lines changed, fading over the host's few
    /// minutes). Paths relative to the repository's top, as `Status`'s. Result: `FolderHeat`.
    Heat { folder: String },
    /// Every service of every project. Result: `ServicesState`.
    Services,
    /// One thing done to a service from the Services view: "start", "stop", "restart", "remove", "auto_on",
    /// "auto_off". Result: its `ServiceRow` (none after remove).
    ServiceAct { project: String, name: String, folder: String, act: String },
    /// The end of a service's log. Result: the text.
    ServiceLog { project: String, name: String, folder: String, lines: u32 },
    /// A project's range of ports, typed in its Services view ("8720-8739, 8740-8759"). Result: the
    /// ranges as kept, or a refusal saying why.
    ServicePorts { project: String, ports: String },
    /// A page Codex named in a chat: whether the host will show it. Result: `shows:VisAnswer`.
    Visualization { session: String, path: String },
    /// The branch menu: the folder's branches, its changes put aside, its repository's
    /// copies. Result: `BranchMenu`.
    Branches { folder: String },
    /// A repository's copies (git worktrees), asked of any folder in it. Result: `RepoCopies`.
    Copies { folder: String },
    /// Switch the folder to an existing branch. `carry`: "ask" (refused with
    /// `uncommitted:<n>` when there are changes), "bring" or "stash". Refused while an agent works
    /// there (`working:…`) and when the branch is in a copy (`in-copy:<path>`). Result: `SwitchDone`.
    Switch { folder: String, branch: String, carry: String },
    /// A new branch from the folder's current one, switched to. Result: `SwitchDone`.
    NewBranch { folder: String, name: String },
    /// Bring back changes put aside on the folder's branch (`stash@{n}`). Result: the files' count.
    BringBack { folder: String, stash: String },
    /// A new copy of the folder's repository, next to it: a new `branch` made from `from` (the
    /// folder's branch when `None`), or, `existing`, a branch not checked out anywhere. Result: `NewCopy`.
    NewCopy {
        folder: String,
        branch: String,
        #[serde(default)]
        from: Option<String>,
        #[serde(default)]
        existing: bool,
    },
    /// Finishing a copy (no GitHub): what merging it into `into` (the branch
    /// it came from when `None` and git records it) and removing it would do, and what stops them.
    /// `sizes`: also measure its largest ignored folders. Result: `FinishInfo`.
    Finish {
        folder: String,
        #[serde(default)]
        into: Option<String>,
        #[serde(default)]
        sizes: bool,
    },
    /// Everything on the copy's branch against `into` (since they parted). Result: `GitShow`.
    Review { folder: String, into: String },
    /// Merge the copy's branch into `into`, in the folder where `into` is checked out: only when that
    /// folder is clean and no agent works there; a conflict is stopped and undone (`conflict:<files>`).
    /// Result: `MergeDone`.
    Merge { folder: String, into: String },
    /// Remove the copy's folder (never forced): refused while an agent works there (`working:…`) or
    /// with uncommitted files (`uncommitted:<n>`). Its branch is kept, unless `delete_branch` and it
    /// is merged into `into`. Result: `RemoveDone`.
    RemoveCopy {
        folder: String,
        #[serde(default)]
        delete_branch: bool,
        #[serde(default)]
        into: Option<String>,
    },
}

/// `host/git` `Finish` result.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FinishInfo {
    /// The copy's folder and its repository's main folder.
    pub copy: String,
    pub root: String,
    /// The main folder's branch.
    #[serde(default)]
    pub root_branch: Option<String>,
    pub branch: Option<String>,
    /// The branch it was made from, when git records it and it is still here.
    pub came_from: Option<String>,
    /// The branch this answer is about: the one asked, else `came_from`.
    pub into: Option<String>,
    /// The branches it could go into (every local branch but its own).
    pub branches: Vec<String>,
    /// Commits on its branch not in `into`; merged when none.
    pub commits: u32,
    pub merged: bool,
    /// Where `into` is checked out (the merge happens there), its uncommitted changes, and the
    /// agent working there (`working:…`), if any.
    pub into_folder: Option<String>,
    pub into_uncommitted: u32,
    pub into_working: Option<String>,
    /// The copy's own uncommitted changes (untracked files included) and the agent working in it.
    pub uncommitted: u32,
    pub working: Option<String>,
    /// With `sizes`: the copy's largest ignored folders (biggest first), what git ignores in all,
    /// and the whole folder, in bytes.
    #[serde(default)]
    pub ignored: Vec<SizedPath>,
    #[serde(default)]
    pub ignored_bytes: u64,
    #[serde(default)]
    pub folder_bytes: u64,
    /// Whether the sizes were measured.
    #[serde(default)]
    pub sized: bool,
}

/// A path (relative to its folder) and its size in bytes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SizedPath {
    pub path: String,
    pub bytes: u64,
}

/// `host/git` `Merge` result.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MergeDone {
    pub branch: String,
    pub into: String,
    /// The folder it was merged in.
    pub folder: String,
    pub commits: u32,
    /// Moved forward only (no merge commit needed).
    pub fast_forward: bool,
}

/// `host/git` `RemoveCopy` result.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RemoveDone {
    pub copy: String,
    pub branch: Option<String>,
    pub branch_deleted: bool,
    /// Why the branch stays, when it was asked to go and git said no.
    #[serde(default)]
    pub branch_kept: Option<String>,
}

/// `host/git` `Branches` result.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BranchMenu {
    /// The folder's own top.
    pub folder: String,
    pub current: Option<String>,
    /// Uncommitted changes, untracked files included.
    pub uncommitted: u32,
    /// The current branch first, then the others newest first.
    pub branches: Vec<BranchRow>,
    /// Changes put aside on the current branch, offered back.
    #[serde(default)]
    pub stashes: Vec<StashRow>,
    /// The main folder, when this folder is a copy.
    #[serde(default)]
    pub copy_of: Option<String>,
    pub copies: RepoCopies,
}

/// One branch in the menu: behind and ahead of the folder's branch; merged when it has nothing of its
/// own; `copy`: the folder it is checked out in, when that is another.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BranchRow {
    pub name: String,
    /// Its last commit, seconds since the epoch.
    pub at: i64,
    pub ahead: u32,
    pub behind: u32,
    pub merged: bool,
    #[serde(default)]
    pub copy: Option<String>,
    /// Which tool made that copy ("Claude Code"), when not by hand or by us.
    #[serde(default)]
    pub copy_by: Option<String>,
}

/// Changes put aside on a branch (a stash this app made).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StashRow {
    pub stash: String,
    pub branch: String,
    pub at: i64,
    pub files: u32,
}

/// A repository's copies: every worktree git lists except the main folder.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RepoCopies {
    /// The main folder.
    pub root: String,
    pub root_branch: Option<String>,
    pub copies: Vec<CopyRow>,
}

/// One copy: its folder, its branch, uncommitted changes, ahead and behind the main folder's branch,
/// merged (nothing of its own left to bring back), and who made it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CopyRow {
    pub path: String,
    pub name: String,
    pub branch: Option<String>,
    pub uncommitted: u32,
    pub ahead: u32,
    pub behind: u32,
    pub merged: bool,
    #[serde(default)]
    pub made_by: Option<String>,
    /// Git still lists it but its folder is gone.
    #[serde(default)]
    pub missing: bool,
    /// Removed from the chat: no longer a worktree; listed only while chats that
    /// worked there remain, marked "worktree removed".
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

impl CopyRow {
    /// The list's rule 3 (accepted): a copy needs you when it has a chat, uncommitted files,
    /// or work not merged back; the rest wait under "merged".
    pub fn needs_you(&self, has_chat: bool) -> bool {
        has_chat || self.uncommitted > 0 || !self.merged
    }
}

/// `host/git` `Switch` / `NewBranch` result.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SwitchDone {
    pub branch: String,
    /// The branch the changes were put aside on, when they were.
    #[serde(default)]
    pub stashed: Option<String>,
    /// Changes put aside on the branch switched to, offered back.
    #[serde(default)]
    pub waiting: Vec<StashRow>,
}

/// `host/git` `NewCopy` result: the copy's folder and branch, and its repository's main folder.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NewCopy {
    pub path: String,
    pub branch: String,
    pub root: String,
}

/// `host/git` `Find` result: the next matches of a search (paths relative to the folder; a
/// folder ends in `/`), how many folders it has looked through, and whether it is done.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FindPage {
    pub search: u64,
    pub matches: Vec<String>,
    /// Of `matches`, the ones git ignores (the page dims them).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignored: Vec<String>,
    pub scanned: u64,
    pub done: bool,
}

/// One commit in the Git widget's history.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GitCommit {
    pub sha: String,
    pub parents: Vec<String>,
    /// Branch and tag names pointing here (`HEAD -> main`, `origin/main`, `tag: v1`).
    pub refs: Vec<String>,
    pub author: String,
    /// Seconds since the epoch.
    pub at: i64,
    pub subject: String,
}

/// `host/git` Log result.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GitLog {
    pub branch: Option<String>,
    pub head: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub commits: Vec<GitCommit>,
}

/// A file in a commit or the status: its path, git's code (`M`, `A`, `D`, `??`, …) and lines.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GitFile {
    pub path: String,
    pub code: String,
    pub added: u32,
    pub removed: u32,
}

/// `host/git` Show result.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GitShow {
    pub files: Vec<GitFile>,
    pub diff: String,
}

/// `host/git` Status result.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GitStatus {
    /// `false` when the folder is not a git repository.
    pub repo: bool,
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// The files, each list capped at 500; untracked folders are one entry ending in `/` (as `git
    /// status` shows them).
    pub staged: Vec<GitFile>,
    pub changed: Vec<GitFile>,
    pub untracked: Vec<GitFile>,
    /// The full counts, whatever the caps.
    #[serde(default)]
    pub n_staged: u32,
    #[serde(default)]
    pub n_changed: u32,
    #[serde(default)]
    pub n_untracked: u32,
    /// The branch's last commit (seconds since the epoch).
    pub last_commit_at: Option<i64>,
    /// Commits not on the upstream.
    pub unpushed: u32,
    pub amber_min: u32,
    pub red_min: u32,
    /// The repository's main folder, when this folder is a copy of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_of: Option<String>,
}

/// `host/git` Heat result.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FolderHeat {
    /// `false` when the folder is not a git repository (no heat).
    pub repo: bool,
    /// The repository's top folder (the paths are relative to it).
    #[serde(default)]
    pub top: String,
    /// How long recent activity takes to fade to nothing, in seconds.
    pub fade_secs: u32,
    pub files: Vec<FileHeat>,
}

/// One changed file's heat: since the check-in, its lines added and removed; recently, the lines
/// its edits changed, each edit fading from its full count to none over `fade_secs`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FileHeat {
    pub path: String,
    pub added: u32,
    pub removed: u32,
    pub recent: f64,
}

/// `host/git` Read / Write result.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FileText {
    pub text: String,
    pub mtime_ms: u64,
}

/// `host/folders` params.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Folders {
    pub folders: Vec<FolderSettings>,
    /// The "always" answers that hold in every folder (Codex's own rules), so Approvals lists
    /// them whatever folders the host knows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub machine_rules: Vec<AgentRule>,
}

/// `host/auto_answered` params.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoAnswered {
    pub session_id: SessionId,
    pub tool_call_id: String,
    pub rule: Rule,
}

/// `host/set_start_mode` params.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetStartMode {
    pub folder: String,
    pub agent: AgentId,
    pub mode: String,
}

/// A file's decision in a review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileDecision {
    Undecided,
    Accepted,
    Rejected,
}

/// One file a session changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFile {
    /// Absolute path.
    pub path: String,
    /// Relative to the folder.
    pub display: String,
    /// The content before the session first touched it; `None` if it did not exist.
    pub before: Option<String>,
    /// The content now; `None` if it does not exist.
    pub after: Option<String>,
    pub decision: FileDecision,
}

/// `host/review` result.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Review {
    pub session_id: String,
    pub folder: String,
    pub files: Vec<ReviewFile>,
}

/// One path the page asked about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPath {
    /// As the page sent it.
    pub raw: String,
    /// Relative to the session's folder, if it is a file inside it (symlinks followed).
    pub rel: Option<String>,
    /// Absolute, if it is.
    pub abs: Option<String>,
}

/// `host/resolve_paths` result.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ResolvedPaths {
    pub results: Vec<ResolvedPath>,
}

/// `host/review_decide` params.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDecide {
    pub session_id: String,
    pub path: String,
    pub accept: bool,
}

/// The one session list as the page holds it, newest first: every entry whole (its commands and options
/// filled back in from [`SharedLists`]).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Sessions {
    pub sessions: Vec<SessionEntry>,
}

/// The lists many chats carry the same (remote lag, item 65: 2.8 MB of a 4.3 MB list was each chat's copy of
/// its agent's commands): each sent once on the socket under a key made from its content, and named by that
/// key in each entry (`commands_ref`, `options_ref`). Content, not the agent, is the key: two chats of one
/// agent may hold different lists (a folder's own commands, the options' current values).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SharedLists {
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub commands: std::collections::BTreeMap<String, Vec<CommandInfo>>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub options: std::collections::BTreeMap<String, Vec<SessionConfigOption>>,
}

impl SharedLists {
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty() && self.options.is_empty()
    }

    /// Takes in the lists another message carried (a key always names the same content).
    pub fn merge(&mut self, other: SharedLists) {
        self.commands.extend(other.commands);
        self.options.extend(other.options);
    }
}

/// A key for a list's content: FNV-1a (64 bits) over its JSON. The same content gives the same key in the
/// same build; only the Gateway makes keys, the page only looks them up.
pub fn list_key<T: Serialize>(prefix: char, v: &T) -> String {
    let bytes = serde_json::to_vec(v).unwrap_or_default();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{prefix}{h:016x}")
}

impl SessionEntry {
    /// The key its commands go under on the socket (`None`: it has none).
    pub fn commands_key(&self) -> Option<String> {
        (!self.commands.is_empty()).then(|| list_key('c', &self.commands))
    }

    /// The key its options go under on the socket (`None`: it has none reported).
    pub fn options_key(&self) -> Option<String> {
        self.config_options.as_ref().map(|o| list_key('o', o))
    }

    /// The entry as the socket carries it: its commands and options named by key, not carried. The lists
    /// are added to `lists` unless `known(key)` says the page already holds them.
    pub fn to_wire(&self, lists: &mut SharedLists, known: impl Fn(&str) -> bool) -> SessionEntry {
        let mut w = self.clone();
        if let Some(k) = self.commands_key() {
            if !known(&k) {
                lists.commands.entry(k.clone()).or_insert_with(|| self.commands.clone());
            }
            w.commands = vec![];
            w.commands_ref = Some(k);
        }
        if let (Some(k), Some(o)) = (self.options_key(), w.config_options.take()) {
            if !known(&k) {
                lists.options.entry(k.clone()).or_insert(o);
            }
            w.options_ref = Some(k);
        }
        w
    }

    /// The entry whole again, its commands and options looked up by key (the page, on receiving it).
    pub fn hydrate(&mut self, lists: &SharedLists) {
        if let Some(k) = self.commands_ref.take() {
            self.commands = lists.commands.get(&k).cloned().unwrap_or_default();
        }
        if let Some(k) = self.options_ref.take() {
            self.config_options = Some(lists.options.get(&k).cloned().unwrap_or_default());
        }
    }
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// `host/sessions` params: the whole list, newest first, on connect (and so on every reconnect). `rev` is the
/// list's revision: a [`SessionsChanged`] at or below it is already in it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SessionsFull {
    /// Not sent when 0: with the remote optimization off (`devflags`), the message is the whole list as before.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rev: u64,
    pub sessions: Vec<SessionEntry>,
    #[serde(default, skip_serializing_if = "SharedLists::is_empty")]
    pub lists: SharedLists,
}

/// One changed chat's entry, and where it now is: right after `after` (`None`: at the top).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangedEntry {
    pub entry: SessionEntry,
    #[serde(default)]
    pub after: Option<SessionId>,
}

/// `host/sessions_changed` params (remote lag, item 65): only what changed since revision `rev - 1`: the
/// changed chats' entries, in list order; the chats gone; and the whole order (ids only) only when placing
/// the changed entries does not give it. A chat that only moves is one changed entry (its `updated_at`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SessionsChanged {
    pub rev: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<ChangedEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<Vec<SessionId>>,
    #[serde(default, skip_serializing_if = "SharedLists::is_empty")]
    pub lists: SharedLists,
}

/// Puts `item` right after the element whose id is `after` (at the top when `after` is `None` or not there),
/// taking out any element with the same id first. The page places a changed entry with it; the Gateway
/// runs the same on ids to know whether the order needs sending.
pub fn place_after<T>(v: &mut Vec<T>, item: T, after: Option<&SessionId>, id: impl Fn(&T) -> &SessionId) {
    let me = id(&item).clone();
    v.retain(|x| *id(x) != me);
    let at = after.and_then(|a| v.iter().position(|x| id(x) == a)).map(|i| i + 1).unwrap_or(0);
    v.insert(at, item);
}

/// Applies a [`SessionsChanged`] to a list of whole entries (the page): the removed go, each changed entry
/// is placed (filled from `lists`, which takes in the message's lists first), then the order, if sent.
pub fn apply_changed(list: &mut Vec<SessionEntry>, lists: &mut SharedLists, ch: SessionsChanged) {
    lists.merge(ch.lists);
    if !ch.removed.is_empty() {
        list.retain(|e| !ch.removed.contains(&e.session_id));
    }
    for c in ch.changed {
        let mut e = c.entry;
        e.hydrate(lists);
        place_after(list, e, c.after.as_ref(), |e| &e.session_id);
    }
    if let Some(order) = ch.order {
        let pos: std::collections::HashMap<&SessionId, usize> = order.iter().enumerate().map(|(i, s)| (s, i)).collect();
        list.sort_by_key(|e| pos.get(&e.session_id).copied().unwrap_or(usize::MAX));
    }
}

/// `host/start_session` params. The result is a [`SessionEntry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartSession {
    /// Absolute path of the folder; the host starts the agent there and fences it to it.
    pub folder: String,
    pub agent: AgentId,
    /// The project whose tab it was started in (P2): the chat joins that project's list (its folder
    /// joins, clean, when the project does not hold it). `None`: started in Everything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// The frames
// ---------------------------------------------------------------------------------------------

/// Everything the host sends the page.
#[derive(Debug, Clone, PartialEq)]
pub enum HostToPage {
    /// `host/workspace`: the shared projects and this window's tabs and layouts, on connect.
    Workspace(Workspace),
    /// `host/projects`: the shared projects after a change.
    Projects(Projects),
    /// `host/queue`: a chat's queued messages after a change.
    Queue(QueueState),
    /// `host/turn`: a chat's turn started or ended.
    Turn(TurnNote),
    /// `host/answered`: a permission request was answered.
    Answered(Answered),
    /// ACP `session/update`, unchanged.
    SessionUpdate(SessionNotification),
    /// ACP `session/request_permission`, unchanged (group 2).
    RequestPermission { id: RequestId, request: RequestPermissionRequest },
    /// `host/registry`.
    Registry(Registry),
    /// `host/sessions`: the whole list, on connect.
    Sessions(SessionsFull),
    /// `host/sessions_changed`: only what changed in it since.
    SessionsChanged(SessionsChanged),
    /// `host/folders`.
    Folders(Folders),
    /// `host/dictation`.
    Dictation(DictationText),
    /// `host/auto_answered`.
    AutoAnswered(AutoAnswered),
    /// `host/settings`: the app-wide settings and the host's facts.
    Settings(SettingsState),
    /// `host/pending`: the changes waiting on a person's Allow.
    Pending(PendingList),
    /// `host/memory_changed`: a session's blocks in the memory may have changed.
    MemoryChanged(MemoryChanged),
    /// `host/mail_state`: the mailboxes, what waits and is held, the grants.
    MailState(mail::MailState),
    /// `host/services`: every project's services, whenever one changes.
    Services(ServicesState),
    /// `host/safe_share`: what the Gateway found on this machine, and whether any window is on.
    SafeShare(safeshare::Found),
    /// `host/permissions` (`pioneer-permission-overrides`): Pioneer's overrides, on connect and after each change.
    Permissions(perms::Permissions),
    /// `host/pioneer_answered`: a call the Editor answered itself under B.
    PioneerAnswered(perms::PioneerAnswered),
    /// `host/roster_changed`: Agent Roster, Hierarchy, or pending proposals changed on the host.
    RosterChanged,
    /// The response to a page request (`session/prompt` → ACP `PromptResponse`;
    /// `host/start_session` → [`SessionEntry`]). The page knows which by the id it sent.
    Response { id: RequestId, outcome: Result<Value, AcpError> },
}

/// Everything the page sends the host.
#[derive(Debug, Clone, PartialEq)]
pub enum PageToHost {
    /// ACP `session/prompt`, unchanged.
    Prompt { id: RequestId, request: PromptRequest },
    /// ACP `session/cancel`, unchanged.
    Cancel(CancelNotification),
    /// The answer to a `session/request_permission` (group 2).
    PermissionAnswer { id: RequestId, response: RequestPermissionResponse },
    /// `host/start_session`.
    StartSession { id: RequestId, request: StartSession },
    /// ACP `session/set_mode`, unchanged.
    SetMode { id: RequestId, request: SetSessionModeRequest },
    /// `host/revoke`.
    Revoke { id: RequestId, rule_id: String },
    /// `host/set_start_mode`.
    SetStartMode { id: RequestId, request: SetStartMode },
    /// `host/set_allowed_hosts`: held for a person's Allow, like every Editor-only setting.
    SetAllowedHosts { id: RequestId, request: SetAllowedHosts },
    /// `host/git`: the Git and Code widgets' reads and the Code widget's saves.
    Git { id: RequestId, request: GitRequest },
    /// `host/memory`: the Session viewer's reads of the memory.
    Memory { id: RequestId, request: MemoryRequest },
    /// `host/memory_action`: Settings › Memory on-demand pass, cleanup, and status actions.
    MemoryAction { id: RequestId, action: MemoryAction },
    /// `host/review`.
    Review { id: RequestId, session_id: String },
    /// `host/review_decide`.
    ReviewDecide { id: RequestId, request: ReviewDecide },
    /// `host/open_in_editor`.
    OpenInEditor { path: String, line: Option<u32> },
    /// `host/resolve_paths`.
    ResolvePaths { id: RequestId, session_id: String, paths: Vec<String> },
    /// ACP `session/set_config_option`, unchanged.
    SetConfigOption { id: RequestId, request: SetSessionConfigOptionRequest },
    /// `host/dismiss_subagents`: finished sub-agents of a session leave the rail.
    DismissSubagents { session_id: String, children: Vec<String> },
    /// `host/permissions_op` (`pioneer-permission-overrides`): one change to Pioneer's overrides; the answer says
    /// whether it was held for the person's Allow (`{"held": [id]}`), or why it was refused.
    Permissions { id: RequestId, op: perms::PermissionsOp },
    /// `host/showing_chats` (notification): the chats this window shows now, every pane of its
    /// open tab (empty while the window is hidden). Sent whenever that changes and on connect.
    ShowingChats { sessions: Vec<String> },
    /// `host/history`.
    History { id: RequestId, request: HistoryRequest },
    /// `host/list_dirs`: a folder's subfolders, for the new-session folder browser.
    ListDirs { id: RequestId, request: ListDirs },
    /// `host/create_dir`: create one subfolder inside an existing allowed folder (`file-browser-improvements`).
    CreateDir { id: RequestId, request: CreateDir },
    /// `host/key_log` (notification): one composer key or input event, when the page runs with
    /// `?debug=keys`; the host appends it to `state/key-events.log`.
    KeyLog { line: String },
    /// `host/shutdown`: stop the chat's agent (cancelling a running turn) and free it; the chat stays.
    Shutdown { id: RequestId, session_id: String },
    /// `host/archive`: archive (shutting down if running) or restore a chat. Nothing is deleted.
    Archive { id: RequestId, session_id: String, archived: bool },
    /// `host/rename`: the person's name for a chat; `None` or empty brings back the automatic one.
    Rename { id: RequestId, session_id: String, name: Option<String> },
    /// `host/icon`: the chat's icon set to an emoji or a picture; `None` removes it. A value
    /// that is not one emoji, or bytes that are not a picture, are refused.
    SetIcon { id: RequestId, session_id: String, icon: Option<icon::IconInput> },
    /// `host/resume`: start a shut-down chat's agent again (`session/load`), ready to carry on.
    Resume { id: RequestId, session_id: String },
    /// `host/keep_running`: tick or untick Keep running on a chat; a ticked chat is never shut down
    /// for being idle.
    KeepRunning { id: RequestId, session_id: String, on: bool },
    /// `host/fork`: a new chat with the same conversation as this one, its agent started and
    /// waiting; the answer is its entry. The original is not touched.
    Fork { id: RequestId, session_id: String },
    /// `host/rewind`: the chat goes on from the person's message numbered `seq` (its first
    /// event in the chat's record), in place: its agent forks the conversation from just before that
    /// message, and what came after is kept as an earlier branch. Nothing is sent to the agent's model;
    /// the page sends the message itself once this is answered. The answer is the chat's entry.
    Rewind { id: RequestId, session_id: String, seq: u64 },
    /// `host/project` (notification): one change to the shared projects.
    Project(ProjectOp),
    /// `host/folder_listed` (notification): a folder added to the Folders list (`true`) or
    /// taken off it (`false`); no conversation is touched.
    FolderListed { path: String, listed: bool },
    /// `host/save_layout` (notification): this window's tabs and layouts as they are now.
    SaveLayout(WindowLayout),
    /// `host/set_safe_share`: a window's Safe-Share switch.
    SetSafeShare(SetSafeShare),
    /// `host/queue_op` (notification): one change to a chat's queue.
    QueueOp { session_id: String, op: QueueOp },
    /// `host/recent`: a page of Recent across the machine.
    Recent { id: RequestId, request: RecentRequest },
    /// `host/import`: bring a Claude Code or Codex conversation into this manager and start it
    /// (`session/load` in its own folder). Result: its `SessionEntry`.
    Import { id: RequestId, source: String, session_id: String },
    /// `host/steer`: the host's own command to a chat's agent, never sent by a page: tell the
    /// running turn `text` now (ACP `_session/steering` or v2 concurrent `session/prompt`). A page
    /// asks with `QueueOp::TellNow`. `steer_id` and `turn_epoch` correlate the async RPC response
    /// so late cancel rejections never clobber a newer turn.
    Steer {
        session_id: String,
        steer_id: String,
        turn_epoch: u64,
        text: String,
        prompt: Vec<agent_client_protocol_schema::v1::ContentBlock>,
    },
    /// `host/bring_in`: bring a Claude Code or Codex conversation in as a shut-down chat,
    /// starting nothing; its folder joins the folders. Result: its `SessionEntry`.
    BringIn { id: RequestId, source: String, session_id: String },
    /// `host/read_only`: a terminal run's or a Zed thread's messages, to read. Result: `HistoryPage`.
    ReadOnly { id: RequestId, source: String, session_id: String },
    /// `host/dictation_start`; the audio follows as binary frames.
    DictationStart { id: u32 },
    /// `host/dictation_stop`; `discard` drops the words.
    DictationStop { id: u32, discard: bool },
    /// `host/set_settings` (per key with a base revision since Stage 1 of the settings format):
    /// the settings the page changed; the host saves them and tells every page. A stale one is refused.
    SetSettings { id: RequestId, request: SetSettings },
    /// `host/set_folder_prefs` (notification): a folder's own folding (`None`: app-wide).
    SetFolderPrefs { folder: String, subagents: Option<WhenDone>, tools: Option<WhenDone> },
    /// `host/answer_change`: Allow or Refuse a pending change, with its one-time token.
    AnswerChange { id: RequestId, request: AnswerChange },
    /// `host/dismiss_change` (notification): put away an expired pending change.
    DismissChange { pending: String },
    /// `host/mail`: one thing asked of the mail.
    Mail { id: RequestId, op: mail::MailOp },
    /// `host/check_agents` (notification, behind `agent-guidance`): find the agents and their sign-in again; the
    /// registry follows, its `agents_checked` one more.
    CheckAgents,
    /// `host/feature_rpc`: dispatch one RPC call to an isolated prototype feature handler.
    FeatureRpc { id: RequestId, request: FeatureRpcCall },
}

/// `host/feature_rpc` params: route one call to a registered feature slot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeatureRpcCall {
    pub flag: String,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// A frame that is not one of this socket's messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireError(pub String);

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for WireError {}

fn bad(e: impl std::fmt::Display) -> WireError {
    WireError(e.to_string())
}

fn notification(method: &str, params: impl Serialize) -> String {
    json!({ "jsonrpc": "2.0", "method": method, "params": params }).to_string()
}

fn request(id: &RequestId, method: &str, params: impl Serialize) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string()
}

fn response(id: &RequestId, outcome: Result<Value, &AcpError>) -> String {
    match outcome {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string(),
        Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error }).to_string(),
    }
}

/// The parts of one JSON-RPC frame, before its method decides its type.
struct Frame {
    id: Option<RequestId>,
    method: Option<String>,
    params: Value,
    result: Option<Value>,
    error: Option<Value>,
}

fn parse(text: &str) -> Result<Frame, WireError> {
    let mut v: Value = serde_json::from_str(text).map_err(bad)?;
    let obj = v.as_object_mut().ok_or_else(|| bad("frame is not a JSON object"))?;
    let id = match obj.remove("id") {
        Some(id) => Some(serde_json::from_value(id).map_err(bad)?),
        None => None,
    };
    Ok(Frame {
        id,
        method: obj.remove("method").and_then(|m| m.as_str().map(str::to_owned)),
        params: obj.remove("params").unwrap_or(Value::Null),
        result: obj.remove("result"),
        error: obj.remove("error"),
    })
}

fn params<T: for<'de> Deserialize<'de>>(f: &Frame) -> Result<T, WireError> {
    serde_json::from_value(f.params.clone()).map_err(bad)
}

fn str_param(f: &Frame, key: &str) -> Result<String, WireError> {
    f.params.get(key).and_then(|v| v.as_str()).map(str::to_owned).ok_or_else(|| bad(format!("missing {key}")))
}

impl HostToPage {
    pub fn to_frame(&self) -> String {
        match self {
            Self::SessionUpdate(n) => notification(method::SESSION_UPDATE, n),
            Self::RequestPermission { id, request: r } => {
                request(id, method::SESSION_REQUEST_PERMISSION, r)
            }
            Self::Registry(r) => notification(method::HOST_REGISTRY, r),
            Self::Workspace(w) => notification(method::HOST_WORKSPACE, w),
            Self::Projects(p) => notification(method::HOST_PROJECTS, p),
            Self::Queue(q) => notification(method::HOST_QUEUE, q),
            Self::Turn(t) => notification(method::HOST_TURN, t),
            Self::Answered(a) => notification(method::HOST_ANSWERED, a),
            Self::Sessions(s) => notification(method::HOST_SESSIONS, s),
            Self::SessionsChanged(s) => notification(method::HOST_SESSIONS_CHANGED, s),
            Self::Folders(f) => notification(method::HOST_FOLDERS, f),
            Self::Dictation(d) => notification(method::HOST_DICTATION, d),
            Self::AutoAnswered(a) => notification(method::HOST_AUTO_ANSWERED, a),
            Self::Settings(x) => notification(method::HOST_SETTINGS, x),
            Self::Pending(x) => notification(method::HOST_PENDING, x),
            Self::MemoryChanged(x) => notification(method::HOST_MEMORY_CHANGED, x),
            Self::MailState(x) => notification(method::HOST_MAIL_STATE, x),
            Self::Services(x) => notification(method::HOST_SERVICES, x),
            Self::SafeShare(x) => notification(method::HOST_SAFE_SHARE, x),
            Self::Permissions(x) => notification(method::HOST_PERMISSIONS, x),
            Self::PioneerAnswered(x) => notification(method::HOST_PIONEER_ANSWERED, x),
            Self::RosterChanged => notification(method::HOST_ROSTER_CHANGED, json!({})),
            Self::Response { id, outcome } => response(id, outcome.as_ref().map(Clone::clone)),
        }
    }

    pub fn from_frame(text: &str) -> Result<Self, WireError> {
        let f = parse(text)?;
        match (f.method.as_deref(), &f.id) {
            (Some(method::SESSION_UPDATE), None) => Ok(Self::SessionUpdate(params(&f)?)),
            (Some(method::SESSION_REQUEST_PERMISSION), Some(id)) => {
                Ok(Self::RequestPermission { id: id.clone(), request: params(&f)? })
            }
            (Some(method::HOST_REGISTRY), None) => Ok(Self::Registry(params(&f)?)),
            (Some(method::HOST_WORKSPACE), None) => Ok(Self::Workspace(params(&f)?)),
            (Some(method::HOST_PROJECTS), None) => Ok(Self::Projects(params(&f)?)),
            (Some(method::HOST_QUEUE), None) => Ok(Self::Queue(params(&f)?)),
            (Some(method::HOST_TURN), None) => Ok(Self::Turn(params(&f)?)),
            (Some(method::HOST_ANSWERED), None) => Ok(Self::Answered(params(&f)?)),
            (Some(method::HOST_SESSIONS), None) => Ok(Self::Sessions(params(&f)?)),
            (Some(method::HOST_SESSIONS_CHANGED), None) => Ok(Self::SessionsChanged(params(&f)?)),
            (Some(method::HOST_FOLDERS), None) => Ok(Self::Folders(params(&f)?)),
            (Some(method::HOST_DICTATION), None) => Ok(Self::Dictation(params(&f)?)),
            (Some(method::HOST_AUTO_ANSWERED), None) => Ok(Self::AutoAnswered(params(&f)?)),
            (Some(method::HOST_SETTINGS), None) => Ok(Self::Settings(params(&f)?)),
            (Some(method::HOST_PENDING), None) => Ok(Self::Pending(params(&f)?)),
            (Some(method::HOST_MEMORY_CHANGED), None) => Ok(Self::MemoryChanged(params(&f)?)),
            (Some(method::HOST_MAIL_STATE), None) => Ok(Self::MailState(params(&f)?)),
            (Some(method::HOST_SERVICES), None) => Ok(Self::Services(params(&f)?)),
            (Some(method::HOST_SAFE_SHARE), None) => Ok(Self::SafeShare(params(&f)?)),
            (Some(method::HOST_PERMISSIONS), None) => Ok(Self::Permissions(params(&f)?)),
            (Some(method::HOST_PIONEER_ANSWERED), None) => Ok(Self::PioneerAnswered(params(&f)?)),
            (Some(method::HOST_ROSTER_CHANGED), None) => Ok(Self::RosterChanged),
            (None, Some(id)) => {
                let outcome = match (f.result, f.error) {
                    (Some(r), None) => Ok(r),
                    (None, Some(e)) => Err(serde_json::from_value(e).map_err(bad)?),
                    _ => return Err(bad("response needs exactly one of result and error")),
                };
                Ok(Self::Response { id: id.clone(), outcome })
            }
            (m, _) => Err(bad(format!("not a host-to-page message: method {m:?}"))),
        }
    }
}

impl PageToHost {
    pub fn to_frame(&self) -> String {
        match self {
            Self::Prompt { id, request: r } => request(id, method::SESSION_PROMPT, r),
            Self::Cancel(c) => notification(method::SESSION_CANCEL, c),
            Self::PermissionAnswer { id, response: r } => {
                response(id, Ok(serde_json::to_value(r).unwrap_or(Value::Null)))
            }
            Self::StartSession { id, request: r } => request(id, method::HOST_START_SESSION, r),
            Self::SetMode { id, request: r } => request(id, method::SESSION_SET_MODE, r),
            Self::Revoke { id, rule_id } => request(id, method::HOST_REVOKE, json!({ "ruleId": rule_id })),
            Self::SetStartMode { id, request: r } => request(id, method::HOST_SET_START_MODE, r),
            Self::SetAllowedHosts { id, request: r } => request(id, method::HOST_SET_ALLOWED_HOSTS, r),
            Self::Git { id, request: r } => request(id, method::HOST_GIT, r),
            Self::Memory { id, request: r } => request(id, method::HOST_MEMORY, r),
            Self::MemoryAction { id, action } => request(id, method::HOST_MEMORY_ACTION, json!({ "action": action })),
            Self::Review { id, session_id } => request(id, method::HOST_REVIEW, json!({ "sessionId": session_id })),
            Self::ReviewDecide { id, request: r } => request(id, method::HOST_REVIEW_DECIDE, r),
            Self::OpenInEditor { path, line } => {
                notification(method::HOST_OPEN_IN_EDITOR, json!({ "path": path, "line": line }))
            }
            Self::SetConfigOption { id, request: r } => request(id, method::SESSION_SET_CONFIG_OPTION, r),
            Self::History { id, request: r } => request(id, method::HOST_HISTORY, r),
            Self::ListDirs { id, request: r } => request(id, method::HOST_LIST_DIRS, r),
            Self::CreateDir { id, request: r } => request(id, method::HOST_CREATE_DIR, r),
            Self::KeyLog { line } => notification(method::HOST_KEY_LOG, json!({ "line": line })),
            Self::Shutdown { id, session_id } => request(id, method::HOST_SHUTDOWN, json!({ "sessionId": session_id })),
            Self::Archive { id, session_id, archived } => {
                request(id, method::HOST_ARCHIVE, json!({ "sessionId": session_id, "archived": archived }))
            }
            Self::Rename { id, session_id, name } => request(id, method::HOST_RENAME, json!({ "sessionId": session_id, "name": name })),
            Self::SetIcon { id, session_id, icon } => request(id, method::HOST_ICON, json!({ "sessionId": session_id, "icon": icon })),
            Self::Resume { id, session_id } => request(id, method::HOST_RESUME, json!({ "sessionId": session_id })),
            Self::KeepRunning { id, session_id, on } => request(id, method::HOST_KEEP_RUNNING, json!({ "sessionId": session_id, "on": on })),
            Self::Fork { id, session_id } => request(id, method::HOST_FORK, json!({ "sessionId": session_id })),
            Self::Rewind { id, session_id, seq } => request(id, method::HOST_REWIND, json!({ "sessionId": session_id, "seq": seq })),
            Self::Recent { id, request: r } => request(id, method::HOST_RECENT, r),
            Self::Project(op) => notification(method::HOST_PROJECT, op),
            Self::FolderListed { path, listed } => notification(method::HOST_FOLDER_LISTED, json!({ "path": path, "listed": listed })),
            Self::SaveLayout(l) => notification(method::HOST_SAVE_LAYOUT, l),
            Self::SetSafeShare(x) => notification(method::HOST_SET_SAFE_SHARE, x),
            Self::QueueOp { session_id, op } => {
                let mut v = serde_json::to_value(op).unwrap_or(Value::Null);
                if let Some(o) = v.as_object_mut() {
                    o.insert("sessionId".into(), json!(session_id));
                }
                notification(method::HOST_QUEUE_OP, v)
            }
            Self::Import { id, source, session_id } => request(id, method::HOST_IMPORT, json!({ "source": source, "sessionId": session_id })),
            Self::BringIn { id, source, session_id } => request(id, method::HOST_BRING_IN, json!({ "source": source, "sessionId": session_id })),
            Self::Steer { session_id, steer_id, turn_epoch, text, prompt } => notification(
                method::HOST_STEER,
                json!({
                    "sessionId": session_id,
                    "steerId": steer_id,
                    "turnEpoch": turn_epoch,
                    "text": text,
                    "prompt": prompt,
                }),
            ),
            Self::ReadOnly { id, source, session_id } => request(id, method::HOST_READ_ONLY, json!({ "source": source, "sessionId": session_id })),
            Self::DictationStart { id } => notification(method::HOST_DICTATION_START, json!({ "id": id })),
            Self::DictationStop { id, discard } => {
                notification(method::HOST_DICTATION_STOP, json!({ "id": id, "discard": discard }))
            }
            Self::SetSettings { id, request: r } => request(id, method::HOST_SET_SETTINGS, r),
            Self::SetFolderPrefs { folder, subagents, tools } => {
                notification(method::HOST_SET_FOLDER_PREFS, json!({ "folder": folder, "subagents": subagents, "tools": tools }))
            }
            Self::AnswerChange { id, request: r } => request(id, method::HOST_ANSWER_CHANGE, r),
            Self::DismissChange { pending } => notification(method::HOST_DISMISS_CHANGE, json!({ "pending": pending })),
            Self::Mail { id, op } => request(id, method::HOST_MAIL, op),
            Self::CheckAgents => notification(method::HOST_CHECK_AGENTS, json!({})),
            Self::FeatureRpc { id, request: r } => request(id, method::HOST_FEATURE_RPC, r),
            Self::DismissSubagents { session_id, children } => notification(
                method::HOST_DISMISS_SUBAGENTS,
                json!({ "sessionId": session_id, "children": children }),
            ),
            Self::ShowingChats { sessions } => notification(method::HOST_SHOWING_CHATS, json!({ "sessions": sessions })),
            Self::Permissions { id, op } => request(id, method::HOST_PERMISSIONS_OP, op),
            Self::ResolvePaths { id, session_id, paths } => {
                request(id, method::HOST_RESOLVE_PATHS, json!({ "sessionId": session_id, "paths": paths }))
            }
        }
    }

    pub fn from_frame(text: &str) -> Result<Self, WireError> {
        let f = parse(text)?;
        match (f.method.as_deref(), &f.id) {
            (Some(method::SESSION_PROMPT), Some(id)) => {
                Ok(Self::Prompt { id: id.clone(), request: params(&f)? })
            }
            (Some(method::SESSION_CANCEL), None) => Ok(Self::Cancel(params(&f)?)),
            (Some(method::HOST_START_SESSION), Some(id)) => {
                Ok(Self::StartSession { id: id.clone(), request: params(&f)? })
            }
            (Some(method::SESSION_SET_MODE), Some(id)) => Ok(Self::SetMode { id: id.clone(), request: params(&f)? }),
            (Some(method::SESSION_SET_CONFIG_OPTION), Some(id)) => {
                Ok(Self::SetConfigOption { id: id.clone(), request: params(&f)? })
            }
            (Some(method::HOST_REVOKE), Some(id)) => Ok(Self::Revoke { id: id.clone(), rule_id: str_param(&f, "ruleId")? }),
            (Some(method::HOST_SET_ALLOWED_HOSTS), Some(id)) => Ok(Self::SetAllowedHosts { id: id.clone(), request: params(&f)? }),
            (Some(method::HOST_SET_START_MODE), Some(id)) => {
                Ok(Self::SetStartMode { id: id.clone(), request: params(&f)? })
            }
            (Some(method::HOST_GIT), Some(id)) => Ok(Self::Git { id: id.clone(), request: params(&f)? }),
            (Some(method::HOST_MEMORY), Some(id)) => Ok(Self::Memory { id: id.clone(), request: params(&f)? }),
            (Some(method::HOST_MEMORY_ACTION), Some(id)) => {
                let raw = f.params.get("action").cloned().ok_or_else(|| bad("host/memory_action: missing action"))?;
                let action: MemoryAction = serde_json::from_value(raw).map_err(|e| bad(format!("host/memory_action: {e}")))?;
                Ok(Self::MemoryAction { id: id.clone(), action })
            }
            (Some(method::HOST_REVIEW), Some(id)) => {
                Ok(Self::Review { id: id.clone(), session_id: str_param(&f, "sessionId")? })
            }
            (Some(method::HOST_REVIEW_DECIDE), Some(id)) => {
                Ok(Self::ReviewDecide { id: id.clone(), request: params(&f)? })
            }
            (Some(method::HOST_OPEN_IN_EDITOR), None) => Ok(Self::OpenInEditor {
                path: str_param(&f, "path")?,
                line: f.params.get("line").and_then(|l| l.as_u64()).map(|l| l as u32),
            }),
            (Some(method::HOST_HISTORY), Some(id)) => Ok(Self::History { id: id.clone(), request: params(&f)? }),
            (Some(method::HOST_SHUTDOWN), Some(id)) => Ok(Self::Shutdown { id: id.clone(), session_id: str_param(&f, "sessionId")? }),
            (Some(method::HOST_ARCHIVE), Some(id)) => Ok(Self::Archive {
                id: id.clone(),
                session_id: str_param(&f, "sessionId")?,
                archived: f.params.get("archived").and_then(|v| v.as_bool()).unwrap_or(true),
            }),
            (Some(method::HOST_RENAME), Some(id)) => Ok(Self::Rename {
                id: id.clone(),
                session_id: str_param(&f, "sessionId")?,
                name: f.params.get("name").and_then(|v| v.as_str()).map(str::to_owned),
            }),
            (Some(method::HOST_ICON), Some(id)) => Ok(Self::SetIcon {
                id: id.clone(),
                session_id: str_param(&f, "sessionId")?,
                icon: match f.params.get("icon") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| bad(format!("host/icon: {e}")))?),
                },
            }),
            (Some(method::HOST_PROJECT), None) => Ok(Self::Project(params(&f)?)),
            (Some(method::HOST_FOLDER_LISTED), None) => Ok(Self::FolderListed {
                path: str_param(&f, "path")?,
                listed: f.params.get("listed").and_then(|v| v.as_bool()).unwrap_or(true),
            }),
            (Some(method::HOST_SAVE_LAYOUT), None) => Ok(Self::SaveLayout(params(&f)?)),
            (Some(method::HOST_SET_SAFE_SHARE), None) => Ok(Self::SetSafeShare(params(&f)?)),
            (Some(method::HOST_QUEUE_OP), None) => Ok(Self::QueueOp { session_id: str_param(&f, "sessionId")?, op: params(&f)? }),
            (Some(method::HOST_RECENT), Some(id)) => Ok(Self::Recent { id: id.clone(), request: params(&f)? }),
            (Some(method::HOST_IMPORT), Some(id)) => Ok(Self::Import { id: id.clone(), source: str_param(&f, "source")?, session_id: str_param(&f, "sessionId")? }),
            (Some(method::HOST_STEER), None) => Ok(Self::Steer {
                session_id: str_param(&f, "sessionId")?,
                steer_id: f.params.get("steerId").and_then(|v| v.as_str()).unwrap_or_default().to_owned(),
                turn_epoch: f.params.get("turnEpoch").and_then(|v| v.as_u64()).unwrap_or(0),
                text: str_param(&f, "text")?,
                prompt: f.params.get("prompt").and_then(|p| serde_json::from_value(p.clone()).ok()).unwrap_or_default(),
            }),
            (Some(method::HOST_BRING_IN), Some(id)) => Ok(Self::BringIn { id: id.clone(), source: str_param(&f, "source")?, session_id: str_param(&f, "sessionId")? }),
            (Some(method::HOST_READ_ONLY), Some(id)) => Ok(Self::ReadOnly { id: id.clone(), source: str_param(&f, "source")?, session_id: str_param(&f, "sessionId")? }),
            (Some(method::HOST_RESUME), Some(id)) => Ok(Self::Resume { id: id.clone(), session_id: str_param(&f, "sessionId")? }),
            (Some(method::HOST_KEEP_RUNNING), Some(id)) => Ok(Self::KeepRunning {
                id: id.clone(),
                session_id: str_param(&f, "sessionId")?,
                on: f.params.get("on").and_then(|v| v.as_bool()).unwrap_or(true),
            }),
            (Some(method::HOST_FORK), Some(id)) => Ok(Self::Fork { id: id.clone(), session_id: str_param(&f, "sessionId")? }),
            (Some(method::HOST_REWIND), Some(id)) => Ok(Self::Rewind {
                id: id.clone(),
                session_id: str_param(&f, "sessionId")?,
                seq: f.params.get("seq").and_then(|v| v.as_u64()).ok_or_else(|| bad("missing seq"))?,
            }),
            (Some(method::HOST_KEY_LOG), None) => Ok(Self::KeyLog { line: str_param(&f, "line")? }),
            (Some(method::HOST_LIST_DIRS), Some(id)) => Ok(Self::ListDirs { id: id.clone(), request: params(&f)? }),
            (Some(method::HOST_CREATE_DIR), Some(id)) => Ok(Self::CreateDir { id: id.clone(), request: params(&f)? }),
            (Some(method::HOST_DICTATION_START), None) => {
                Ok(Self::DictationStart { id: f.params.get("id").and_then(|v| v.as_u64()).unwrap_or(0) as u32 })
            }
            (Some(method::HOST_DICTATION_STOP), None) => Ok(Self::DictationStop {
                id: f.params.get("id").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
                discard: f.params.get("discard").and_then(|v| v.as_bool()).unwrap_or(false),
            }),
            (Some(method::HOST_SET_SETTINGS), Some(id)) => Ok(Self::SetSettings { id: id.clone(), request: params(&f)? }),
            (Some(method::HOST_ANSWER_CHANGE), Some(id)) => Ok(Self::AnswerChange { id: id.clone(), request: params(&f)? }),
            (Some(method::HOST_DISMISS_CHANGE), None) => Ok(Self::DismissChange { pending: str_param(&f, "pending")? }),
            (Some(method::HOST_MAIL), Some(id)) => Ok(Self::Mail { id: id.clone(), op: params(&f)? }),
            (Some(method::HOST_CHECK_AGENTS), None) => Ok(Self::CheckAgents),
            (Some(method::HOST_FEATURE_RPC), Some(id)) => Ok(Self::FeatureRpc { id: id.clone(), request: params(&f)? }),
            (Some(method::HOST_SET_FOLDER_PREFS), None) => Ok(Self::SetFolderPrefs {
                folder: str_param(&f, "folder")?,
                subagents: f.params.get("subagents").cloned().map(serde_json::from_value).transpose().map_err(bad)?.flatten(),
                tools: f.params.get("tools").cloned().map(serde_json::from_value).transpose().map_err(bad)?.flatten(),
            }),
            (Some(method::HOST_DISMISS_SUBAGENTS), None) => Ok(Self::DismissSubagents {
                session_id: str_param(&f, "sessionId")?,
                children: f.params.get("children").cloned().map(serde_json::from_value).transpose().map_err(bad)?.unwrap_or_default(),
            }),
            (Some(method::HOST_PERMISSIONS_OP), Some(id)) => Ok(Self::Permissions { id: id.clone(), op: params(&f)? }),
            (Some(method::HOST_SHOWING_CHATS), None) => Ok(Self::ShowingChats {
                sessions: f.params.get("sessions").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default(),
            }),
            (Some(method::HOST_RESOLVE_PATHS), Some(id)) => Ok(Self::ResolvePaths {
                id: id.clone(),
                session_id: str_param(&f, "sessionId")?,
                paths: f.params.get("paths").cloned().map(serde_json::from_value).transpose().map_err(bad)?.unwrap_or_default(),
            }),
            (None, Some(id)) => {
                let result = f.result.ok_or_else(|| bad("permission answer needs a result"))?;
                Ok(Self::PermissionAnswer {
                    id: id.clone(),
                    response: serde_json::from_value(result).map_err(bad)?,
                })
            }
            (m, _) => Err(bad(format!("not a page-to-host message: method {m:?}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_session_viewers_asks_and_the_change_cross_the_socket() {
        use super::*;
        let id = RequestId::Number(7);
        for r in [
            MemoryRequest::Chat { chat: "c1".into() },
            MemoryRequest::Pyramid { session: "s".into() },
            MemoryRequest::Express { session: "s".into(), budget: 3000, shape: Shape::Uniform, start: None, end: None, build_rank: None },
            MemoryRequest::Express { session: "s".into(), budget: 1500, shape: Shape::Recent, start: Some(96), end: Some(144), build_rank: None },
            MemoryRequest::Express { session: "s".into(), budget: 8000, shape: Shape::RankTarget, start: Some(64), end: Some(300), build_rank: Some(64) },
        ] {
            let m = PageToHost::Memory { id: id.clone(), request: r };
            assert_eq!(PageToHost::from_frame(&m.to_frame()).unwrap(), m);
        }
        let c = HostToPage::MemoryChanged(MemoryChanged { session: "s".into() });
        assert_eq!(HostToPage::from_frame(&c.to_frame()).unwrap(), c);
        assert!(PageToHost::Memory { id, request: MemoryRequest::Express { session: "s".into(), budget: 1, shape: Shape::Recent, start: None, end: None, build_rank: None } }
            .to_frame()
            .contains(r#""shape":"recent""#));
    }

    #[test]
    fn memory_action_round_trips_and_serializes_result() {
        use super::*;
        let id = RequestId::Number(19);
        for action in [MemoryAction::RunPass, MemoryAction::RunCleanup, MemoryAction::Status] {
            let m = PageToHost::MemoryAction { id: id.clone(), action };
            let frame = m.to_frame();
            assert!(frame.contains(method::HOST_MEMORY_ACTION), "{frame}");
            assert_eq!(PageToHost::from_frame(&frame).unwrap(), m);
        }
        let res = MemoryActionResult {
            ok: true,
            message: "Synced and started pass".into(),
            code: None,
            retry_after_s: None,
            pass: Some(MemoryPassStatus {
                running: true,
                kind: Some("pass".into()),
                started: Some("2025-01-01T00:05:00Z".into()),
                last: Some(MemoryPassLast {
                    kind: "pass".into(),
                    started: Some("2025-01-01T00:00:00Z".into()),
                    finished: Some("2025-01-01T00:00:18Z".into()),
                    seconds: Some(18),
                    ok: true,
                    error: None,
                }),
            }),
        };
        let back: MemoryActionResult = serde_json::from_str(&serde_json::to_string(&res).unwrap()).unwrap();
        assert_eq!(back, res);
    }


    #[test]
    fn a_chats_icon_is_kept_in_its_entry_and_set_by_host_icon_and_turn_106s_avatars_are_not_read() {
        use super::{PageToHost, icon::{Icon, IconInput}};
        // A record from turn 106 (a random colour and glyph): read as no icon, and not written back.
        let old = r#"{"session_id":"s1","agent":"claude","kind":"claude","folder":{"path":"/p","name":"p","display":"p"},"state":"idle","updated_at":"","avatar":{"colour":3,"glyph":5}}"#;
        let e: super::SessionEntry = serde_json::from_str(old).unwrap();
        assert_eq!(e.icon, None);
        let t = serde_json::to_string(&e).unwrap();
        assert!(!t.contains("avatar") && !t.contains("icon"), "{t}");
        let with = super::SessionEntry { icon: Some(Icon::Emoji("🧠".into())), ..e };
        let back: super::SessionEntry = serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
        assert_eq!(back.icon, Some(Icon::Emoji("🧠".into())));
        // host/icon both ways: an emoji, a picture, none.
        for icon in [Some(IconInput::Emoji("🐛".into())), Some(IconInput::Picture { mime: "image/png".into(), data: "AA==".into() }), None] {
            let m = PageToHost::SetIcon { id: agent_client_protocol_schema::v1::RequestId::Number(4), session_id: "s1".into(), icon: icon.clone() };
            let text = m.to_frame();
            match PageToHost::from_frame(&text).unwrap() {
                PageToHost::SetIcon { session_id, icon: got, .. } => assert!(session_id == "s1" && got == icon, "{text}"),
                _ => panic!("{text}"),
            }
        }
    }

    #[test]
    fn a_chats_chosen_settings_are_kept_in_its_entry_and_an_older_entry_has_none() {
        use agent_client_protocol_schema::v1::SessionConfigOptionValue as V;
        let old = r#"{"session_id":"s1","agent":"codex","kind":"codex","folder":{"path":"/p","name":"p","display":"p"},"state":"idle","updated_at":""}"#;
        let e: super::SessionEntry = serde_json::from_str(old).unwrap();
        assert!(e.chosen.is_empty());
        assert!(!serde_json::to_string(&e).unwrap().contains("chosen"));
        let mut with = e.clone();
        with.chosen.insert("model".into(), V::value_id("gpt-5.4-mini"));
        with.chosen.insert("fast".into(), V::boolean(true));
        with.chosen.insert(super::CHOSEN_SESSION_MODE.into(), V::value_id("ask"));
        let back: super::SessionEntry = serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
        assert_eq!(back.chosen, with.chosen);
    }

    #[test]
    fn dictation_kinds_are_kept_in_the_settings_file_and_an_older_file_has_none() {
        use super::{AppSettings, SpeechTo};
        let old: AppSettings = serde_json::from_str(r#"{"switches":{"dictation":true,"notify_waiting":true,"notify_finished":true,"memory":true}}"#).unwrap();
        assert_eq!(old.dictation, None);
        assert_eq!(SpeechTo::of(&old), SpeechTo::Nothing);
        assert!(!serde_json::to_string(&old).unwrap().contains("dictation\":{"));
        for to in [
            SpeechTo::Nothing,
            SpeechTo::Local { folder: "/m/parakeet".into() },
            SpeechTo::Service { url: "http://127.0.0.1:9/v1/audio/transcriptions".into(), model: "m".into(), key_env: "K".into() },
        ] {
            let s = AppSettings { dictation: Some(to.clone()), ..Default::default() };
            let text = serde_json::to_string(&s).unwrap();
            assert!(text.contains(&format!("\"kind\":\"{}\"", to.kind())), "{text}");
            let back: AppSettings = serde_json::from_str(&text).unwrap();
            assert_eq!(back.dictation, Some(to.clone()));
            assert_eq!(SpeechTo::of(&back).chosen(), to != SpeechTo::Nothing);
        }
    }

    #[test]
    fn a_project_shows_exactly_its_list_and_a_folder_off_takes_its_chats_off() {
        let at = |f: &str| -> Vec<String> { vec![f.to_owned()] };
        let places = |c: &str| -> Vec<String> {
            match c {
                "a1" => at("/a"),
                "ai" => at("/a/inner"),
                "b1" => at("/b"),
                "copy" => vec!["/wt/a-copy".to_owned(), "/a".to_owned()],
                _ => vec![],
            }
        };
        let mut p = Project { id: "p".into(), name: "P".into(), ..Default::default() };
        // Started in a folderless project: on the list, its folder joins.
        assert!(p.add_chat("b1", &places("b1")));
        assert_eq!(p.folders, vec!["/b".to_string()]);
        assert!(p.has("b1") && !p.has("a1"));
        // A folder brings nothing in (P6).
        assert!(p.add_folder("/a"));
        assert!(!p.has("a1") && !p.add_folder("/a"));
        // A chat in a folder inside one of its folders, or a copy of its repository: no new folder.
        assert!(p.add_chat("ai", &places("ai")) && p.add_chat("copy", &places("copy")) && p.add_chat("a1", &places("a1")));
        assert_eq!(p.folders, vec!["/b".to_string(), "/a".to_string()]);
        assert!(!p.add_chat("a1", &places("a1")));
        // Its folder off: every chat in it (and inside it, and its copies) leaves; b's stays (P3a).
        p.review = vec!["a1".into(), "b1".into()];
        assert!(p.remove_folder("/a", &places));
        assert_eq!(p.chats, vec!["b1".to_string()]);
        assert_eq!(p.review, vec!["b1".to_string()]);
        // Back on: clean.
        assert!(p.add_folder("/a") && p.chats == vec!["b1".to_string()]);
        // A chat held by another of the project's folders stays when one folder goes.
        let mut q = Project { id: "q".into(), name: "Q".into(), folders: vec!["/a".into(), "/a/inner".into()], chats: vec!["ai".into(), "a1".into()], review: vec![], ports: vec![], private: false };
        q.remove_folder("/a", &places);
        assert_eq!(q.chats, vec!["ai".to_string()]);
        // Remove and the review.
        assert!(p.remove_chat("b1") && p.review.is_empty() && !p.remove_chat("b1"));
        p.review = vec!["x".into()];
        assert!(p.keep_review() && !p.keep_review());
        // Saved as written (P10): the list round-trips; an empty review is not written.
        let t = serde_json::to_string(&p).unwrap();
        assert!(t.contains("\"chats\":[]") && !t.contains("review") && !t.contains("since"));
        assert_eq!(serde_json::from_str::<Project>(&t).unwrap(), p);
        assert!(folder_within("/a/inner", "/a") && folder_within("/a", "/a") && !folder_within("/ab", "/a") && folder_within("/x", "/"));
    }

    #[test]
    fn the_nearest_folder_setting_wins() {
        let f = |path: &str, amber: Option<u32>| FolderSettings { path: path.into(), checkin_amber_min: amber, ..Default::default() };
        let all = vec![f("/a", Some(7)), f("/a/b", None), f("/a/b/c", Some(3)), f("/ab", Some(1))];
        let get = |s: &FolderSettings| s.checkin_amber_min;
        assert_eq!(nearest_setting(&all, "/a/b", get), Some((7, "/a")));
        assert_eq!(nearest_setting(&all, "/a/b/c/d", get), Some((3, "/a/b/c")));
        assert_eq!(nearest_setting(&all, "/a", get), Some((7, "/a")));
        assert_eq!(nearest_setting(&all, "/abc", get), None);
        assert_eq!(nearest_setting(&all, "/z", get), None);
    }
    #[test]
    fn a_links_domain_and_the_own_tab_list() {
        assert_eq!(super::web_domain("https://www.GitHub.com/a/b?x#y").as_deref(), Some("github.com"));
        assert_eq!(super::web_domain("http://127.0.0.1:8399/allow").as_deref(), Some("127.0.0.1"));
        assert_eq!(super::web_domain("mailto:a@b.c"), None);
        let list: Vec<String> = super::OWN_TAB_START.iter().map(|d| d.to_string()).collect();
        assert!(super::on_own_tab_list(&list, "gist.github.com"));
        assert!(super::on_own_tab_list(&list, "x.com"));
        assert!(!super::on_own_tab_list(&list, "notx.com"));
        assert!(!super::on_own_tab_list(&list, "docs.rs"));
        // Saved settings from before keep the start list (and their old terminal_runs choice is
        // ignored: terminal runs never show); an emptied list stays empty.
        let old: super::ChatDefaults = serde_json::from_str(r#"{"checkin_amber":60,"checkin_red":240,"terminal_runs":true}"#).unwrap();
        assert_eq!(old, super::ChatDefaults::default());
        // A page from before still asks in a shape the host reads (its terminal_runs flag ignored).
        let req: super::RecentRequest = serde_json::from_str(r#"{"offset":0,"limit":60,"query":"","terminal_runs":true}"#).unwrap();
        assert_eq!((req.limit, req.query.as_str()), (60, ""));
        assert_eq!(old.own_tab.len(), 6);
        let none: super::ChatDefaults = serde_json::from_str(r#"{"own_tab":[]}"#).unwrap();
        assert!(none.own_tab.is_empty());
    }

    #[test]
    fn input_read_counts_cached_input_whatever_the_agent() {
        // Claude's adapter: input is the uncached part; cache reads and writes are separate.
        let claude = Usage { input_tokens: 16, output_tokens: 2900, cached_read_tokens: 250_000, cached_write_tokens: 12_000, total_tokens: 16 + 2900 + 250_000 + 12_000, ..Default::default() };
        assert_eq!(claude.input_read(), 262_016);
        // Our harness (pydantic-ai): input already includes the cache; total = input + output.
        let harness = Usage { input_tokens: 5000, output_tokens: 300, cached_read_tokens: 4000, total_tokens: 5300, ..Default::default() };
        assert_eq!(harness.input_read(), 5000);
        // Saved by an older host (no total): the input as it was.
        assert_eq!(Usage { input_tokens: 20, output_tokens: 4878, ..Default::default() }.input_read(), 20);
        // Old saved usage still reads.
        let old: Usage = serde_json::from_str(r#"{"used":1,"size":2,"cost":null,"currency":null,"input_tokens":20,"output_tokens":5}"#).unwrap();
        assert_eq!((old.total_tokens, old.input_read()), (0, 20));
    }

    use super::*;
    use agent_client_protocol_schema::v1::{ContentBlock, ContentChunk, SessionUpdate};

    #[test]
    fn session_update_is_carried_unchanged() {
        // The exact frame shape an ACP agent writes on stdio for a text chunk.
        let acp = r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}}}}"#;
        let m = HostToPage::from_frame(acp).unwrap();
        let expect = SessionNotification::new(
            "s1",
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from("hi"))),
        );
        assert_eq!(m, HostToPage::SessionUpdate(expect));
        let back: Value = serde_json::from_str(&m.to_frame()).unwrap();
        assert_eq!(back, serde_json::from_str::<Value>(acp).unwrap());
    }

    /// The kind is an open id (step 3): it travels as the same text the closed list was sent as, a kind read from text
    /// is the entry's own, and a kind no entry declares (a removed agent) still reads and writes back unchanged.
    #[test]
    fn a_kind_is_its_text() {
        for k in ["harness", "codex", "claude", "zed", "antigravity", "gone"] {
            let read: AgentKind = serde_json::from_str(&format!("\"{k}\"")).unwrap();
            assert_eq!(read.key(), k);
            assert_eq!(serde_json::to_string(&read).unwrap(), format!("\"{k}\""));
        }
        let read: AgentKind = serde_json::from_str("\"claude\"").unwrap();
        assert_eq!(read, AgentKind::of("claude"));
        assert_eq!(serde_json::to_string(&Some(AgentKind::of("codex"))).unwrap(), "\"codex\"");
        // Printed as the closed list's variants were (the rail's filters write it into the page).
        assert_eq!((format!("{:?}", AgentKind::of("harness")), format!("{:?}", AgentKind::of("antigravity"))), ("Harness".into(), "Antigravity".into()));
    }

    #[test]
    fn terms_seen_is_an_agent_key_written_only_once_set() {
        //  (behind `agent-guidance`): not written while false, so a file and the page's settings are as before.
        assert!(!app_setting_values(&AppSettings { agents: [("x".to_owned(), AgentDefaults::default())].into(), ..Default::default() }).keys().any(|k| k.ends_with(".terms_seen")));
        let seen = AppSettings { agents: [("x".to_owned(), AgentDefaults { terms_seen: true, ..Default::default() })].into(), ..Default::default() };
        assert_eq!(app_setting_values(&seen).get("agents.x.terms_seen"), Some(&serde_json::json!(true)));
        assert_eq!(app_setting_path("agents.x.terms_seen"), Some(vec!["agents".into(), "x".into(), "terms_seen".into()]));
    }

    #[test]
    fn host_messages_round_trip() {
        let m = HostToPage::Registry(Registry {
            agents: vec![AgentEntry {
                id: AgentId("harness/builder".into()),
                kind: AgentKind::of("harness"),
                label: "builder".into(),
                availability: Availability::Ready,
                modes: vec![],
                sign_in: None,
                source: None,
                models: vec![],
                efforts: vec![],
                look: Some(AgentLook { name: "builder".into(), short: "our harness".into(), icon: "hexagon".into(), colour: "agent-harness".into(), hex: "#9ece6a".into(), path: String::new() }),
                contract: vec![SlotLine { slot: "history".into(), name: "Reading without starting".into(), offered: false, says: "this app's own record".into(), fault: None }],
                media: Some(MediaCaps { images: true, files: true, blobs: true, image_limit: None }),
                preset_modes: true,
                learns_options: false,
                reviews: false,
                rules_here: Some(RulesHere { source: "host".into(), none: "none given to our harness here".into(), some: "{n} given to our harness here".into(), ..Default::default() }),
                sessions: Some(SessionsInfo { source: "harness-cli".into(), label: "harness".into(), bring_in: false }),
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
            }],
            recent_folders: vec![],
            machine_folders: vec![],
            homes: vec![],
            dev_flags: DevFlags::none(),
            prototype_catalog: vec![],
            agents_checked: 0,
            sources: vec![],
            read_only_sources: vec![],
        });
        assert_eq!(HostToPage::from_frame(&m.to_frame()).unwrap(), m);
        // No flag on: the message is as before flags (no `dev_flags` key); one on: it round-trips.
        assert!(!m.to_frame().contains("dev_flags"));
        // Agent guidance off: no `guide`, no `agents_checked`; the message is as before the flag.
        assert!(!m.to_frame().contains("guide") && !m.to_frame().contains("agents_checked"));
        // Protocol badge off: `declared_protocol` omitted when `None`; round-trips when `Some`.
        assert!(!m.to_frame().contains("declared_protocol"));
        let HostToPage::Registry(mut r) = m.clone() else { unreachable!() };
        r.agents[0].declared_protocol = Some("v2".into());
        let with_proto = HostToPage::Registry(r.clone());
        assert!(with_proto.to_frame().contains(r#""declared_protocol":"v2""#));
        assert_eq!(HostToPage::from_frame(&with_proto.to_frame()).unwrap(), with_proto);
        r.agents[0].declared_protocol = None;
        r.dev_flags = DevFlags::parse([devflags::MAIL_SIGNED_BY_ITS_MAILBOX]).0;
        let on = HostToPage::Registry(r);
        assert!(on.to_frame().contains(r#""dev_flags":["mail-signed-by-its-mailbox"]"#));
        assert_eq!(HostToPage::from_frame(&on.to_frame()).unwrap(), on);
        // The remote optimization off: the whole list as before (no revision, no shared lists); on, its revision.
        let plain = HostToPage::Sessions(SessionsFull { rev: 0, sessions: vec![], lists: Default::default() });
        assert_eq!(plain.to_frame().contains("\"rev\""), false);
        assert_eq!(HostToPage::from_frame(&plain.to_frame()).unwrap(), plain);
        let revd = HostToPage::Sessions(SessionsFull { rev: 3, sessions: vec![], lists: Default::default() });
        assert!(revd.to_frame().contains("\"rev\":3"));
        let s = PageToHost::StartSession {
            id: RequestId::Number(1),
            request: StartSession { folder: "/tmp".into(), agent: AgentId("harness/agent1".into()), project: Some("p1".into()) },
        };
        assert_eq!(PageToHost::from_frame(&s.to_frame()).unwrap(), s);
        let c = PageToHost::Cancel(CancelNotification::new("s1"));
        assert_eq!(PageToHost::from_frame(&c.to_frame()).unwrap(), c);
        let h = PageToHost::SetAllowedHosts { id: RequestId::Number(2), request: SetAllowedHosts { hosts: vec!["a.lan:1".into()] } };
        assert_eq!(PageToHost::from_frame(&h.to_frame()).unwrap(), h);
        assert!(h.to_frame().contains("host/set_allowed_hosts"));
    }

    #[test]
    fn sync_messages_round_trip() {
        let page = [
            PageToHost::Project(ProjectOp::Create { project: Project { id: "p1".into(), name: "P".into(), folders: vec!["/a".into()], ..Default::default() } }),
            PageToHost::Project(ProjectOp::Rename { id: "p1".into(), name: "Q".into() }),
            PageToHost::Project(ProjectOp::RemoveFolder { id: "p1".into(), path: "/a".into() }),
            PageToHost::Project(ProjectOp::AddFolder { id: "p1".into(), path: "/b".into() }),
            PageToHost::Project(ProjectOp::AddChat { id: "p1".into(), session_id: "s".into(), folder: "/b".into() }),
            PageToHost::Project(ProjectOp::RemoveChat { id: "p1".into(), session_id: "s".into() }),
            PageToHost::Project(ProjectOp::KeepReview { id: "p1".into() }),
            PageToHost::Project(ProjectOp::Delete { id: "p1".into(), stop_services: false }),
            PageToHost::BringIn { id: RequestId::Number(9), source: "codex".into(), session_id: "t".into() },
            PageToHost::Fork { id: RequestId::Number(10), session_id: "s".into() },
            PageToHost::Rewind { id: RequestId::Number(11), session_id: "s".into(), seq: 7 },
            PageToHost::SaveLayout(WindowLayout { window: "w1".into(), tabs: vec![], active: "everything".into() }),
            PageToHost::QueueOp { session_id: "s1".into(), op: QueueOp::Add { text: "next".into(), blocks: vec![] } },
            PageToHost::QueueOp { session_id: "s1".into(), op: QueueOp::Add { text: "see [image1]".into(), blocks: vec![
                agent_client_protocol_schema::v1::ContentBlock::Image(agent_client_protocol_schema::v1::ImageContent::new("iVBORw==", "image/png")),
            ] } },
            PageToHost::QueueOp { session_id: "s1".into(), op: QueueOp::SendNow { id: "q1".into() } },
            PageToHost::QueueOp { session_id: "s1".into(), op: QueueOp::InterruptAndSend },
            // A mid-turn message with its image.
            PageToHost::Steer {
                session_id: "s1".into(),
                steer_id: "st-1".into(),
                turn_epoch: 3,
                text: "see [image1]".into(),
                prompt: vec![
                    agent_client_protocol_schema::v1::ContentBlock::from("see [image1]".to_owned()),
                    agent_client_protocol_schema::v1::ContentBlock::Image(agent_client_protocol_schema::v1::ImageContent::new("iVBORw==", "image/png")),
                ],
            },
        ];
        for m in page {
            assert_eq!(PageToHost::from_frame(&m.to_frame()).unwrap(), m);
        }
        let host = [
            HostToPage::Projects(Projects { projects: vec![] }),
            HostToPage::Queue(QueueState {
                session_id: "s1".into(),
                items: vec![Queued { id: "q1".into(), text: "t".into(), blocks: vec![], mid_turn: false, steer_id: None, mail: None }],
                inflight_steers: vec![InflightSteer {
                    steer_id: "st-1".into(),
                    queue_ids: vec!["q0".into()],
                    text: "steer now".into(),
                    blocks: vec![],
                    mail_from: None,
                }],
                note: None,
            }),
            HostToPage::Turn(TurnNote { session_id: "s1".into(), running: false, stop_reason: Some(agent_client_protocol_schema::v1::StopReason::Cancelled), error: None, held: false }),
            HostToPage::Turn(TurnNote { session_id: "s1".into(), running: true, stop_reason: None, error: None, held: true }),
            HostToPage::Answered(Answered { session_id: "s1".into(), tool_call_id: "t1".into(), option_id: "allow".into() }),
            HostToPage::Pending(PendingList { items: vec![PendingChange { id: "pc-1".into(), what: "w".into(), state: "open".into(), token: Some("t".into()), ..Default::default() }], secs: 300 }),
        ];
        for m in [PageToHost::AnswerChange { id: RequestId::Number(9), request: AnswerChange { pending: "pc-1".into(), token: "t".into(), allow: true } },
                  PageToHost::DismissChange { pending: "pc-1".into() }] {
            assert_eq!(PageToHost::from_frame(&m.to_frame()).unwrap(), m);
        }
        for m in host {
            assert_eq!(HostToPage::from_frame(&m.to_frame()).unwrap(), m);
        }
    }

    #[test]
    fn settings_round_trip_and_an_empty_file_is_todays_behaviour() {
        let none: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(none, AppSettings::default());
        assert_eq!((none.appearance.ui_px, none.appearance.chat_px, none.appearance.code_px), (13.0, 13.0, 11.5));
        assert_eq!(none.folding, Folding { subagents: WhenDone::Fold, tools: WhenDone::KeepOpen, thinking_open: false, output_lines: None, remember: true });
        let mut s = AppSettings::default();
        s.appearance.chat_px = 16.0;
        s.appearance.reply_width = ReplyWidth::Pane;
        s.folding.output_lines = Some(12);
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""reply_width":"pane""#), "{json}");
        let changes = settings_changes(&AppSettings::default(), &s);
        assert_eq!(changes.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(), ["appearance.chat_px", "appearance.reply_width", "folding.output_lines"]);
        for m in [PageToHost::SetSettings { id: RequestId::Number(4), request: SetSettings { base_rev: 7, changes } },
                  PageToHost::SetFolderPrefs { folder: "/a".into(), subagents: Some(WhenDone::KeepOpen), tools: None },
                  PageToHost::CheckAgents] {
            assert_eq!(PageToHost::from_frame(&m.to_frame()).unwrap(), m);
        }
        let h = HostToPage::Settings(SettingsState { settings: s, about: HostAbout { env: "test".into(), port: 8700, ..Default::default() }, rev: 3, refused: None });
        assert_eq!(HostToPage::from_frame(&h.to_frame()).unwrap(), h);
        // A partial appearance keeps the rest at today's values.
        // Part 2's values: absent means today's behaviour (all on, agents on, 60 and 240).
        assert!(none.switches.dictation && none.switches.memory && none.switches.notify_waiting && none.switches.notify_finished);
        assert_eq!((none.chat.checkin_amber, none.chat.checkin_red), (60, 240));
        assert!(none.agent("harness/agent1").on);
        let off: AppSettings = serde_json::from_str(r#"{"agents":{"harness/agent1":{"on":false}},"switches":{"memory":false}}"#).unwrap();
        assert!(!off.agent("harness/agent1").on && off.agent("harness/builder").on && !off.switches.memory && off.switches.dictation);
        let a: Appearance = serde_json::from_str(r#"{"chat_px":15}"#).unwrap();
        assert_eq!((a.ui_px, a.chat_px, a.reply_width), (13.0, 15.0, ReplyWidth::Ch120));
        // Ctrl + steps all three; Ctrl 0 puts them back and keeps the rest.
        let up = a.stepped(1.0);
        assert_eq!((up.ui_px, up.chat_px, up.code_px), (13.5, 15.5, 12.0));
        assert_eq!(up.reset_sizes(), Appearance::default());
    }

    #[test]
    fn panel_top_session_title_is_on_unless_switched_off_and_older_settings_read_as_on() {
        // Settings written before the option (no `panel_top_title`): on, the owner's answer.
        let old: AppSettings = serde_json::from_str(r#"{"appearance":{"ui_px":13.0,"chat_px":13.0,"code_px":11.5,"density":"comfortable","reply_width":"120"}}"#).unwrap();
        assert!(old.appearance.panel_top_title);
        assert!(Appearance::default().panel_top_title && AppSettings::default().appearance.panel_top_title);
        // Switched off, it is kept off; the rest of Appearance as it was.
        let mut s = AppSettings::default();
        s.appearance.panel_top_title = false;
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""panel_top_title":false"#), "{json}");
        let back: AppSettings = serde_json::from_str(&json).unwrap();
        assert!(!back.appearance.panel_top_title);
        assert_eq!(back.appearance, Appearance { panel_top_title: false, ..Appearance::default() });
        // Ctrl + / Ctrl 0 keep it.
        assert!(!back.appearance.stepped(1.0).panel_top_title && !back.appearance.reset_sizes().panel_top_title);
        // Its flag is a flag of this build, off unless set.
        assert!(devflags::known(devflags::MAIL_SIGNED_BY_ITS_MAILBOX) && !DevFlags::none().on(devflags::MAIL_SIGNED_BY_ITS_MAILBOX));
    }

    #[test]
    fn a_background_command_counts_until_it_ends() {
        let t: TaskEntry = serde_json::from_value(json!({"id": "t", "owner": "s", "name": "npm run dev", "state": "completed", "started_at": ""})).unwrap();
        assert_eq!(t.end_word(), "finished");
        let mut e: SessionEntry = serde_json::from_value(json!({"session_id": "s", "agent": "codex", "kind": "codex",
            "folder": {"path": "/f", "name": "f", "display": "/f", "branch": null}, "title": null, "state": "idle", "updated_at": ""})).unwrap();
        assert!(!e.others_working());
        e.tasks.push(TaskEntry { state: "running".into(), ..t.clone() });
        assert_eq!((e.agents_working(), e.commands_working()), (0, 1));
        assert!(e.others_working());
        let mut m = serde_json::Map::new();
        m.insert(TASK_META.into(), serde_json::to_value(&t).unwrap());
        assert!(task_of(Some(&m)) == Some(t));
    }

    #[test]
    fn an_agent_that_picks_up_again_is_one_agent_with_its_runs() {
        assert_eq!(subagent_base("a41c141b7fcf7f0c2:generation:7"), "a41c141b7fcf7f0c2");
        assert_eq!(subagent_base("a41c141b7fcf7f0c2"), "a41c141b7fcf7f0c2");
        assert_eq!(subagent_base("x:generation:"), "x:generation:");
        assert_eq!(subagent_base("p:replay-subagent:toolu_1"), "p:replay-subagent:toolu_1");
        let mut e = SubagentEntry { session_id: SessionId::new("a1"), title: "t".into(), state: "running".into(), stop: None, started_at: String::new(),
            dismissed: false, colour: None, aliases: vec![SessionId::new("toolu_1")], background: true, unseen: false, cancel: false };
        assert_eq!((e.runs(), e.latest().0.to_string()), (1, "a1".to_owned()));
        e.aliases.push(SessionId::new("a1:generation:2"));
        e.aliases.push(SessionId::new("a1:generation:3"));
        assert_eq!((e.runs(), e.latest().0.to_string()), (3, "a1:generation:3".to_owned()));
        // Old records read as before: not background, not unseen; earlier "new" counts as seen.
        let old: SubagentEntry = serde_json::from_value(json!({"session_id": "a", "title": "t", "state": "idle", "started_at": ""})).unwrap();
        assert!(!old.background && !old.unseen);
        assert!(serde_json::to_value(&old).unwrap().get("unseen").is_none());
        let t73: SubagentEntry = serde_json::from_value(json!({"session_id": "a", "title": "t", "state": "idle", "started_at": "", "new": true})).unwrap();
        assert!(!t73.unseen);
    }

    #[test]
    fn the_chats_a_window_shows_go_to_the_host() {
        let n = PageToHost::ShowingChats { sessions: vec!["s1".into(), "s2".into()] };
        let back = PageToHost::from_frame(&n.to_frame()).unwrap();
        assert_eq!(back, n);
    }

    #[test]
    fn dictation_hotkey_validation_and_settings_compat() {
        // Older settings.json without dictation_hotkey / dictation_instant_unfocused_space deserializes to defaults.
        let old: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.dictation_hotkey, DictationHotkey::ctrl_space());
        assert!(old.dictation_instant_unfocused_space);
        assert_eq!(old.dictation_hotkey.kbd_label(), "Ctrl Space");
        assert_eq!(old.dictation_hotkey.display_label(), "Ctrl + Space");
        assert_eq!(DictationHotkey::alt_space().kbd_label(), "Alt Space");
        assert_eq!(DictationHotkey::right_alt().kbd_label(), "Right Alt");
        assert!(DictationHotkey::right_alt().is_standalone_right_alt());

        // Accepted shortcuts.
        assert!(DictationHotkey::ctrl_space().validate().is_ok());
        assert!(DictationHotkey::alt_space().validate().is_ok());
        assert!(DictationHotkey::right_alt().validate().is_ok());
        assert!(DictationHotkey { ctrl: true, alt: false, shift: true, code: "Space".into() }.validate().is_ok());
        assert!(DictationHotkey { ctrl: true, alt: true, shift: false, code: "KeyD".into() }.validate().is_ok());
        assert!(DictationHotkey { ctrl: false, alt: false, shift: false, code: "F9".into() }.validate().is_ok());

        // Rejected bare keys, reserved shortcuts, and F2.
        assert!(DictationHotkey { ctrl: false, alt: false, shift: false, code: "Space".into() }.validate().is_err());
        assert!(DictationHotkey { ctrl: false, alt: false, shift: false, code: "KeyA".into() }.validate().is_err());
        assert!(DictationHotkey { ctrl: false, alt: false, shift: true, code: "KeyA".into() }.validate().is_err());
        assert!(DictationHotkey { ctrl: false, alt: false, shift: false, code: "Escape".into() }.validate().is_err());
        assert!(DictationHotkey { ctrl: false, alt: false, shift: false, code: "F2".into() }.validate().is_err());
        assert!(DictationHotkey { ctrl: true, alt: false, shift: false, code: "KeyK".into() }.validate().is_err());
        assert!(DictationHotkey { ctrl: true, alt: false, shift: false, code: "KeyC".into() }.validate().is_err());
        assert!(DictationHotkey { ctrl: false, alt: true, shift: false, code: "KeyW".into() }.validate().is_err());
        assert!(DictationHotkey { ctrl: true, alt: true, shift: false, code: "Digit1".into() }.validate().is_err());

        // App setting paths & diffs.
        assert_eq!(app_setting_path("dictation.hotkey"), Some(vec!["dictation_hotkey".into()]));
        assert_eq!(app_setting_path("dictation.instant_unfocused_space"), Some(vec!["dictation_instant_unfocused_space".into()]));
        assert_eq!(app_setting_path("prototype.roll-agent-preview"), Some(vec!["prototype".into(), "roll-agent-preview".into()]));
        assert_eq!(app_setting_path("prototype."), None);
        assert_eq!(app_setting_path("prototype.a.b"), None);

        let before = AppSettings::default();
        let mut after = before.clone();
        after.prototype.insert(devflags::ROLL_AGENT_PREVIEW.into(), true);
        let diff = settings_changes(&before, &after);
        assert_eq!(diff.len(), 1);
        assert_eq!(diff[0].key, format!("prototype.{}", devflags::ROLL_AGENT_PREVIEW));
        assert_eq!(diff[0].value, Some(json!(true)));

        let rpc = PageToHost::FeatureRpc {
            id: RequestId::Number(9),
            request: FeatureRpcCall {
                flag: devflags::ROLL_AGENT_PREVIEW.into(),
                method: "settings".into(),
                params: json!({}),
            },
        };
        let frame = rpc.to_frame();
        assert_eq!(PageToHost::from_frame(&frame).unwrap(), rpc);
        let mut next = old.clone();
        next.dictation_hotkey = DictationHotkey::right_alt();
        next.dictation_instant_unfocused_space = false;
        let changes = settings_changes(&old, &next);
        assert!(changes.iter().any(|c| c.key == "dictation.hotkey"));
        assert!(changes.iter().any(|c| c.key == "dictation.instant_unfocused_space" && c.value == Some(json!(false))));

        let roster_frame = HostToPage::RosterChanged.to_frame();
        assert_eq!(HostToPage::from_frame(&roster_frame).unwrap(), HostToPage::RosterChanged);
    }
}
