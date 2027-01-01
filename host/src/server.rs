//! The page, the one WebSocket, and the host's state.

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, atomic::{AtomicU64, AtomicUsize, Ordering}},
};

use agent_client_protocol_schema::v1::{Error as AcpError, RequestId, SessionId};
use axum::{
    Router,
    extract::{
        Path as UrlPath, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use futures::{SinkExt, StreamExt};
use tokio::sync::{RwLock, broadcast};
use tower_http::services::ServeDir;
use wire::{
    AgentId, Decision, FileDecision, Folder, FolderSettings, HostToPage, PageToHost, Registry, Scope, SessionEntry, SessionState,
    SubagentEntry, WS_PATH,
};

use crate::{agents::AgentConnection, folders::FolderStore, registry::AgentRegistry, review};

mod mailserve;
mod services_serve;
pub(crate) use services_serve::Asker;

/// How the host is started.
#[derive(Debug, Clone)]
pub struct HostConfig {
    /// Where it listens: a loopback address, or every interface when `gateway.reachable` is on.
    pub addr: SocketAddr,
    /// More `name:port` it answers to, exactly (`gateway.allowed_hosts`, `guard.rs`).
    pub allowed_hosts: Vec<String>,
    /// The home whose `~/.pioneer/config` Settings › Gateway edits (its `gateway.allowed_hosts`).
    pub config_home: PathBuf,
    /// `PIONEER_CHAT_ALLOWED_HOSTS` set the list for this instance (the file's is not used, so not edited).
    pub allowed_hosts_override: bool,
    /// The built page (`dx bundle` output, `public/`).
    pub page_dir: PathBuf,
    pub registry: AgentRegistry,
    /// Folders offered first by the new-session picker, newest first.
    pub recent_folders: Vec<Folder>,
    /// Where the recent folders are kept between runs (a JSON list of paths).
    pub recent_file: Option<PathBuf>,
    /// The host's own state: `folders.json` (kept answers, start modes) and `review/` (snapshots).
    pub state_dir: PathBuf,
    /// The checkout agents run from (their entries' `checkout`; B15), whose records their readers read (for Recent);
    /// empty when they are off (no development flag) or no checkout is configured.
    pub checkout: PathBuf,
    /// Capture into the memory (no `--no-memory`); where to, `memory_store` says.
    pub memory: bool,
    /// This instance's memory store, from its env file (`PIONEER_CHAT_MEMORY`); none: no capture.
    pub memory_store: crate::memory::Memory,
    /// The app's folder (a release, or the working tree), for About and releases.
    pub root: PathBuf,
    /// The mailbox folder and whether this instance delivers.
    pub mail: crate::mail::MailConfig,
    /// The services pool (`gateway.service_ports`) and the folder every instance lists its catalog in (the
    /// services page).
    pub service_pool: wire::PortBlock,
    pub service_shared: PathBuf,
    /// Optional folder for browser GUI experiments served at `/lab/<name>/` (`gateway.labs_dir` or `PIONEER_CHAT_LABS_DIR`).
    pub labs_dir: Option<PathBuf>,
    /// Opt-in independent Bearer token (`<state>/ws-key`) for non-browser `/ws` clients (`gateway.native_ws_token` or `PIONEER_CHAT_NATIVE_WS_TOKEN`).
    pub native_ws_token: bool,
    /// Optional `[stack]` config from `~/.pioneer/config` for preferred greenfield stack standing guidance.
    pub stack: crate::bootstrap::StackConfig,
    /// Optional `[dictation]` config from `~/.pioneer/config` (runtime fallback when Editor dictation is unset).
    pub dictation: crate::bootstrap::DictationConfig,
    /// The development flag (`--dev`, `PIONEER_DEV=on`): Settings shows this project's own lines.
    pub dev: bool,
    /// The development flags that are on (rule 8, `wire::devflags`): `[dev_flags]` or `PIONEER_CHAT_DEV_FLAGS`.
    pub dev_flags: wire::DevFlags,
}

/// Shared by every connected page.
/// The agents whose conversations can be brought in here, by name ("Codex and Claude").
fn bring_in_names() -> String {
    let names: Vec<&str> = crate::agent::families().collect::<Vec<_>>().into_iter().rev().filter(|d| d.sessions.as_ref().is_some_and(|s| s.bring_in)).map(|d| d.look.name).collect();
    names.join(" and ")
}

/// A chat's sub-agents listed once: for an agent that names one sub-agent two ways (its
/// entry's sub-agent key: Claude's tool call, or its agent id for it), entries naming the same one
/// become one, the first listed, with the others as aliases.
pub fn merge_subagents(g: &crate::agent::SlotGuard, e: &mut SessionEntry, home: &crate::agent::Home) {
    merge_generations(e);
    let has_key = crate::agent::of_kind(e.kind).and_then(|d| d.subagents.as_ref()).is_some_and(|s| s.key.is_some());
    if e.subagents.len() < 2 || !has_key {
        return;
    }
    let kind = e.kind;
    let pid = e.session_id.0.to_string();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<wire::SubagentEntry> = Vec::new();
    for c in std::mem::take(&mut e.subagents) {
        match crate::agent::subagent_key(g, kind, home, &pid, c.session_id.0.as_ref()) {
            Some(k) if seen.contains_key(&k) => {
                let main = &mut out[seen[&k]];
                main.aliases.push(c.session_id.clone());
                main.aliases.extend(c.aliases);
                main.dismissed |= c.dismissed;
            }
            k => {
                if let Some(k) = k {
                    seen.insert(k, out.len());
                }
                out.push(c);
            }
        }
    }
    e.subagents = out;
}

/// Whether a sub-agent counts as finished unseen after a state change: it does when it goes
/// from working to finished while nothing shows its chat (`unnoticed`: no page shows it and its agent
/// is not replaying a load); working again clears it; anything else leaves it as it was.
/// A chat's background commands still running when the host stops following them (it starts, or the chat's
/// agent is shut down): stopped, `unfollowed`; the agent lists them again if they still run when it next opens
/// the chat. Returns their cards' updates, for the record and the pages.
pub fn unfollow(e: &mut SessionEntry) -> Vec<agent_client_protocol_schema::v1::SessionNotification> {
    let mut notes = Vec::new();
    for t in e.tasks.iter_mut().filter(|t| t.running()) {
        t.state = "stopped".into();
        t.unfollowed = true;
        t.ended_ms = Some(crate::now_ms() as f64);
        if let Some(n) = task_notification(t) {
            notes.push(n);
        }
    }
    notes
}

/// A background command's card update (`compat::task_note`), stamped as the host stamps what it forwards.
pub fn task_notification(t: &wire::TaskEntry) -> Option<agent_client_protocol_schema::v1::SessionNotification> {
    let mut n: agent_client_protocol_schema::v1::SessionNotification = serde_json::from_value(crate::compat::task_note(t)?).ok()?;
    let mut meta = serde_json::Map::new();
    meta.insert("agentChat".into(), serde_json::json!({ "at": crate::now_ms() }));
    n.meta = Some(meta);
    Some(n)
}

pub fn finished_unseen(before: &str, now: &str, unnoticed: bool, was: bool) -> bool {
    match now {
        "running" => false,
        "idle" if before == "running" => unnoticed,
        _ => was,
    }
}

/// An agent's later runs (`<agent>:generation:<n>`) listed under its first, as aliases: one
/// row per agent, its runs counted. Records from before kept each run as an entry of its own.
pub fn merge_generations(e: &mut SessionEntry) {
    let mut out: Vec<wire::SubagentEntry> = Vec::new();
    for c in std::mem::take(&mut e.subagents) {
        let base = wire::subagent_base(c.session_id.0.as_ref()).to_owned();
        match out.iter_mut().find(|o| base != c.session_id.0.as_ref() && o.is(&base)) {
            Some(main) => {
                main.aliases.push(c.session_id.clone());
                main.aliases.extend(c.aliases);
                // The newest run says how it is now.
                main.state = c.state;
                main.unseen = c.unseen;
                main.dismissed = c.dismissed;
                main.background |= c.background;
            }
            None => out.push(c),
        }
    }
    e.subagents = out;
}

/// Default timeout for Gateway-native manual-approval gates (`pioneer/host_exec` and gated
/// service approvals), aligned with the 3-minute MCP client tool-call window.
pub const HOST_EXEC_APPROVAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

/// Final resolution of a Gateway-native manual-approval gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostExecOutcome {
    Approved,
    Denied,
    TimedOut,
    Cancelled,
}

/// Owner decision returned from a Gateway-native `pioneer/host_exec` manual-approval card.
pub struct HostExecDecision {
    pub approved: bool,
    pub cancelled: bool,
    pub timed_out: bool,
    pub outcome: HostExecOutcome,
    pub password: Option<String>,
    pub tool_call_id: String,
}

impl Drop for HostExecDecision {
    fn drop(&mut self) {
        if let Some(pw) = self.password.take() {
            crate::policy::zeroize_string(pw);
        }
    }
}

/// Pending Gateway-native manual-approval gate stored in `HostState::host_exec_gates`.
pub(crate) struct HostExecGate {
    pub session_id: SessionId,
    pub tool_call_id: String,
    pub deadline: std::time::Instant,
    pub tx: tokio::sync::oneshot::Sender<HostExecDecision>,
}

/// Cancellation handle for an approved, currently executing `pioneer/host_exec` background task.
pub(crate) struct RunningHostExec {
    pub session_id: SessionId,
    pub cancel_tx: tokio::sync::oneshot::Sender<String>,
}

/// Lifecycle state of an active MCP `tools/call` request tracked for `notifications/cancelled`.
pub(crate) enum McpInFlight {
    Started,
    WaitingGate(String),
    Running(String),
    Cancelled,
}

/// One mid-turn steer currently dispatched to the agent adapter and awaiting its async RPC ack.
#[derive(Debug, Clone)]
struct InflightSteerRecord {
    steer_id: String,
    queue_ids: Vec<String>,
    text: String,
    blocks: Vec<agent_client_protocol_schema::v1::ContentBlock>,
    mail: Vec<(String, wire::mail::MailMeta)>,
    mail_from: Option<String>,
}

impl InflightSteerRecord {
    fn to_wire(&self) -> wire::InflightSteer {
        wire::InflightSteer {
            steer_id: self.steer_id.clone(),
            queue_ids: self.queue_ids.clone(),
            text: self.text.clone(),
            blocks: self.blocks.clone(),
            mail_from: self.mail_from.clone(),
        }
    }
}

pub struct HostState {
    pub registry: AgentRegistry,
    /// Shared live development and prototype flags (`wire::devflags`): all backend consumers read
    /// from this lock so runtime `Settings -> Prototypes` toggles propagate immediately without restart.
    pub dev_flags: Arc<std::sync::RwLock<wire::DevFlags>>,
    /// Each agent's own folder or Pioneer's.
    pub agent_folders: crate::agent::folder::Folders,
    /// Agent guidance: "Check agent harness" finds the agents again (`guidance.rs`).
    pub agent_guidance: crate::guidance::Recheck,
    recent_file: Option<PathBuf>,
    pub recent_folders: RwLock<Vec<Folder>>,
    /// The one session list across all agents.
    pub sessions: RwLock<Vec<SessionEntry>>,
    /// Everything the host streams to pages; each socket subscribes.
    pub to_page: broadcast::Sender<HostToPage>,
    /// The session list as every page holds it (remote lag, item 65): a change sends only what differs.
    published: std::sync::Mutex<crate::publish::Published>,
    /// The running agents, by their session id.
    pub connections: RwLock<HashMap<SessionId, AgentConnection>>,
    /// Live runtime posture snapshot (`(sandbox_active, effective_posture)`) for running sessions.
    live_postures: std::sync::Mutex<HashMap<SessionId, (bool, wire::perms::SandboxPosture)>>,
    /// Gateway-state protected boundary rules (`<state_dir>/protected-boundary.json`).
    pub protected_boundary: crate::policy::ProtectedBoundaryConfig,
    permission_ids: AtomicU64,
    /// The folder list (`folders.json`); each folder's own settings are in `settings`.
    pub folders: std::sync::Mutex<FolderStore>,
    /// Where an agent that keeps review snapshots keeps them, per session (its entry's `reviews`).
    pub review_dir: PathBuf,
    pub review_decisions: std::sync::Mutex<review::Decisions>,
    /// File heat: what each watched folder's changed files last held, and their recent edits.
    pub heat: Arc<crate::heat::Book>,
    /// Each outside agent's modes, as its sessions reported them (kept in `agent-modes.json`), so the
    /// folder view can offer them before a session starts.
    agent_modes: std::sync::Mutex<HashMap<AgentId, Vec<wire::ModeInfo>>>,
    /// Each outside agent's models and efforts, as its chats reported them (`agent-options.json`).
    agent_options: std::sync::Mutex<HashMap<AgentId, (Vec<wire::ModeInfo>, Vec<wire::ModeInfo>)>>,
    pub(crate) state_dir: PathBuf,
    /// Sub-agents dismissed from the rail, per parent session (kept in `dismissed.json`).
    dismissed: std::sync::Mutex<HashMap<String, std::collections::BTreeSet<String>>>,
    /// Command cards with a terminal on them whose end has not come, by the session the
    /// card is in and its tool call: what becomes a background command when its turn leaves it running.
    terminals: std::sync::Mutex<HashMap<(String, String), TermCard>>,
    /// Every session's events, numbered: the transcript of record.
    pub transcripts: crate::transcript::Transcripts,
    /// Where the folders an agent's start is handed are kept (B15: the app's own folder, the state, the review folder);
    /// each start's own come from `agent::start_folders`.
    pub start_at: crate::agent::FoldersAt,
    /// Canonical checkout directory agents with `def.checkout` run from (e.g. a local harness repo),
    /// empty when `--dev` is off or unconfigured. Granted strictly read-only to Landlocked harness agents.
    pub checkout: PathBuf,
    /// Recent conversations found on the machine (Claude Code, Codex, harness talks, Zed; terminal runs are
    /// indexed so they can be left out).
    pub machine: Arc<std::sync::Mutex<crate::machine::MachineIndex>>,
    /// Whether chats are captured into the memory (`HostConfig::memory`).
    memory: bool,
    /// This instance's memory store.
    pub memory_store: crate::memory::Memory,
    /// The after-switch check, as last run.
    pub caught_up: std::sync::Mutex<Option<wire::MemoryCaughtUp>>,
    /// One lock per session sent to the memory: the end-of-turn send, a waiting send's
    /// retry and the sweep never send the same session at once (`memory::lock_key`).
    send_locks: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Sends of our harness's chats that have not got in yet, tried again with backoff.
    pub memory_pending: std::sync::Mutex<crate::memory::PendingFile>,
    /// Names given to chats that have not got in yet, the latest per chat, tried again with backoff.
    pub names_pending: std::sync::Mutex<crate::memory::PendingFile>,
    /// The last sweep's answer, warning whole.
    pub last_sweep: std::sync::Mutex<Option<wire::MemorySweep>>,
    /// With `memory-sweep-every-agent` on: whether the sweep asks every agent, or why not yet (Settings › Memory).
    pub every_agent: std::sync::Mutex<Option<String>>,
    /// Live Memory Service processing health (`GET {store}/health`), single-flight probed.
    pub memory_health: crate::memory::MemoryHealthTracker,
    /// What the host has learnt of each site the Browser pane showed or refused.
    pub frames: crate::frame::FrameChecks,
    /// The pages each chat's agent named to show, for the host's own check.
    pub vis: crate::vis::Vis,
    /// The Code view's searches going on, by id.
    pub searches: std::sync::Mutex<HashMap<u64, crate::tree::Search>>,
    search_ids: AtomicU64,
    /// Sessions being reloaded whose replay is not forwarded (the host has their transcript).
    replaying: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Sessions whose agent is loading them (`session/load`, transcript or not): what it replays is
    /// history, so an agent it says finished is never counted as finished unseen.
    loading: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Per-Gateway anti-spam & refusal-pause tracker for `crew_request` / `propose_team_edit`.
    pub(crate) team_requests: std::sync::Mutex<crate::features::teams_comms::TeamRequestTracker>,
    /// The chats each connected page shows now, by its connection (`host/showing_chats`).
    showing: std::sync::Mutex<HashMap<u64, std::collections::HashSet<String>>>,
    page_ids: AtomicU64,
    /// The session list needs writing to `sessions.json`.
    sessions_dirty: std::sync::atomic::AtomicBool,
    /// Git folders on this machine, for the picker.
    pub machine_folders: RwLock<Vec<Folder>>,
    /// The shared projects and each browser window's layout (`state/workspace.json`).
    pub(crate) workspace: std::sync::Mutex<crate::workspace::WorkspaceFile>,
    /// Each chat's queued messages, sent by the host at its turn's end (`state/queues.json`).
    queues: std::sync::Mutex<HashMap<String, Vec<wire::Queued>>>,
    queue_ids: AtomicU64,
    /// Chats whose turn is running (a prompt sent, its result not back).
    running: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Sessions where the user explicitly requested cancel (`PageToHost::Cancel`, shutdown, or Stop and send)
    /// during the current turn, cleared when the turn finishes or a new turn starts.
    cancel_requested: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Sessions where `QueueOp::SendNow` or `QueueOp::InterruptAndSend` ("Stop & send now")
    /// requested stopping the active turn so `turn_finished` drains the promoted queued message
    /// immediately (unlike plain Escape cancel).
    send_now_pending: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Specific queued item id to promote to the front when `turn_finished` drains after Stop & send now.
    send_now_promote: std::sync::Mutex<HashMap<String, String>>,
    /// Per-session monotonic turn epoch bumped on `turn_started` and `turn_finished` so late
    /// `-32800` cancel rejections from an earlier turn never clobber a newer turn or flash errors.
    turn_epochs: std::sync::Mutex<HashMap<String, u64>>,
    steer_ids: AtomicU64,
    /// Mid-turn steers currently in flight per session (FIFO order), surfaced immediately to pages.
    inflight_steers: std::sync::Mutex<HashMap<String, Vec<InflightSteerRecord>>>,
    /// Per-session monotonic restart epoch: bumped on
    /// `restart_session_with_continue`, external `shutdown()`, and manual user prompt/queue arrival
    /// so any concurrent user action cancels an in-flight auto-continue prompt cleanly.
    restart_epochs: std::sync::Mutex<HashMap<String, u64>>,
    /// Per-session state tracking sandbox secret-root auto-denials (`OsProtectionBlocked`) across a
    /// user-turn chain so Pioneer can wake an agent that stops silently after a refusal while
    /// strictly enforcing the loop-breaker cap.
    sandbox_autodeny: std::sync::Mutex<HashMap<String, SandboxAutoDenyTurnState>>,
    /// Generic agent IDs whose `[auth].retry_env` fallback succeeded after an initial `-32000`
    /// sign-in probe, latched so subsequent chat launches via `on_its_folder` receive `retry_env`.
    auth_retry_active: std::sync::Mutex<std::collections::HashSet<&'static str>>,
    /// Each chat's running turn as the host follows it: which prompt is the latest.
    turns: std::sync::Mutex<HashMap<String, TurnHold>>,
    /// Permission requests waiting on the person, by the host's request id: sent again to a page
    /// that connects (a reload, another tab), so any page can answer.
    pub open_gates: std::sync::Mutex<Vec<(String, agent_client_protocol_schema::v1::RequestPermissionRequest)>>,
    /// Gateway-native `pioneer/host_exec` manual-approval gates awaiting the user's click over `/ws`.
    pub(crate) host_exec_gates: std::sync::Mutex<HashMap<String, HostExecGate>>,
    /// Approved `pioneer/host_exec` commands currently running in spawned background tasks, keyed by `tool_call_id`.
    pub(crate) running_host_execs: std::sync::Mutex<HashMap<String, RunningHostExec>>,
    /// Set whenever a passworded break-glass host command runs so shutdown can run synchronous `sudo -k` once.
    sudo_break_glass_used: std::sync::atomic::AtomicBool,
    /// Active MCP `tools/call` request IDs mapped to their approval gate or running command for `notifications/cancelled`.
    pub(crate) mcp_inflight: std::sync::Mutex<HashMap<(String, String), McpInFlight>>,
    host_exec_seq: AtomicU64,
    /// Persistent live ACP capabilities (`<state>/agent-capabilities.json`).
    pub capabilities: std::sync::Mutex<crate::capabilities::CapabilitiesStore>,
    /// Turns that ended, for the loop in `serve` (an agent's callback can't send the next prompt
    /// itself: that would start agents from inside an agent's own task).
    turn_done: tokio::sync::mpsc::UnboundedSender<TurnDone>,
    turn_done_rx: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<TurnDone>>>,
    /// Chats whose queue should be sent now (a mid-turn message that arrived after its
    /// turn ended), for the same loop.
    drain: tokio::sync::mpsc::UnboundedSender<SessionId>,
    drain_rx: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<SessionId>>>,
    /// The next steer, once the one on its way has landed: the chat and whether only mail asked.
    steer_next: tokio::sync::mpsc::UnboundedSender<(String, bool)>,
    steer_next_rx: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<(String, bool)>>>,
    /// Who may talk to this host: its own page only (`guard.rs`).
    pub guard: crate::guard::Guard,
    /// Each Claude Code or Codex chat's place in its agent's own file (`state/mirrors.json`).
    pub mirrors: std::sync::Mutex<crate::mirror::Mirrors>,
    /// Each finished sub-agent's place in its own record while the host runs (C5): a second open reads only what was
    /// appended.
    pub subs: Arc<crate::mirror::SubPlaces>,
    /// What was read of each read-only record (a talk record) while the host runs (C10).
    pub talks: Arc<crate::machine::Talks>,
    /// The Gateway Service's settings, by its list's keys (`state/settings.json`; Stage 1 of the
    /// settings format): the app-wide ones and each folder's own.
    pub settings: std::sync::Mutex<crate::settings::Settings>,
    /// Pioneer's permission overrides (`pioneer-permission-overrides`; `state/permissions.json`, the chats with accept-all
    /// on in memory only).
    pub perms: std::sync::Mutex<crate::perms::Perms>,
    /// Active OS kernel-enforced Disk Guard backend (Stage 2 Wall 1, `acp-clean-core`).
    pub sandbox: Arc<crate::sandbox::ActiveSandbox>,
    /// Gateway-managed cooperative Rust build slot pool.
    pub build_queue: Arc<crate::build_queue::LocalBuildPool>,
    /// Gateway-managed Linux resource slice, per-agent scopes, and Rust/mold/sccache detection.
    pub governance: Arc<crate::governance::GovernanceManager>,
    /// Gateway-managed kernel-confined per-project `sccache` daemon pool (`rust-project-sccache`).
    pub sccache_pool: Arc<crate::sccache_pool::ProjectSccachePool>,
    /// Option B runtime `<data>/cache/shims` directory populated by `sync_cache_shims` at startup
    /// (`None` when running from a working tree or when `shims/cargo` is absent/unverified).
    pub cache_shims_dir: Option<PathBuf>,
    /// Changes of the Editor-only settings waiting on a person's Allow.
    pub confirms: std::sync::Mutex<crate::confirm::Confirms>,
    /// The host's own facts, read at start.
    pub about: wire::HostAbout,
    /// The allowed hosts this Gateway started with, the home whose `~/.pioneer/config` holds them, and
    /// whether `PIONEER_CHAT_ALLOWED_HOSTS` set them instead (Settings › Gateway).
    pub hosts_running: Vec<String>,
    pub hosts_home: PathBuf,
    pub hosts_override: bool,
    /// Mail: where the folder is and whether this instance delivers; the records and the ledger;
    /// one arrival handled at a time; mail told mid-turn, by chat (its words, its card) for the record.
    pub mail_cfg: crate::mail::MailConfig,
    /// Optional preferred stack config injected into session standing instructions.
    pub stack_cfg: crate::bootstrap::StackConfig,
    /// Optional `[dictation]` config from `~/.pioneer/config` (fallback when Editor `models.dictation` is unset).
    pub dictation_cfg: crate::bootstrap::DictationConfig,
    /// Configured local Pioneer infrastructure ports from `~/.pioneer/config`.
    pub infra_ports: crate::bootstrap::InfraPorts,
    /// Whether this Gateway was started with `--dev`.
    pub dev_mode: bool,
    /// Lazily mounted in-process Pioneer Hub instance (`pioneer-hub-preview`).
    pub(crate) hub_mount: crate::features::hub_adapter::HubMountSlot,
    /// Lock-order invariant: acquire `mail_lock.lock().await` -> `HostState.mail` -> `FEATURE_STORE_LOCK` -> `ROLLING_AGENTS`.
    pub(crate) mail: std::sync::Mutex<crate::mail::Records>,
    pub(crate) mail_lock: tokio::sync::Mutex<()>,
    steer_mail: std::sync::Mutex<HashMap<String, Vec<(String, wire::mail::MailMeta)>>>,
    /// Chats with mail on its way in as a steer: mail arriving meanwhile goes with it.
    pub(crate) mail_steer_pending: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Chats with a Tell it now waiting behind a steer still on its way: `true` when only mail asked.
    steer_again: std::sync::Mutex<HashMap<String, bool>>,
    /// The windows an Editor page (one the host rendered) has open now, with how many pages: a project is
    /// open in the Editor when one of them shows its tab.
    open_windows: std::sync::Mutex<HashMap<String, u32>>,
    /// Safe-Share: what was found on this machine (asked at start and when a window is turned on).
    safe_found: std::sync::Mutex<wire::safeshare::Found>,
    /// The idle clock: when anything last happened in each running chat or one of its sub-agents,
    /// by session id. Activity starts it again; a chat not running here has none.
    idle_clock: std::sync::Mutex<HashMap<String, std::time::Instant>>,
    /// Project services: the catalog and the user services this Gateway runs.
    pub services: Arc<crate::services::Services>,
    /// Each chat's service tool key (its MCP address carries it), to the chat it names.
    mcp_keys: std::sync::Mutex<HashMap<String, String>>,
    /// The starts going on, by chat (a session exists once): every path that needs a chat running
    /// (Start, a message, mail, a page, an import) awaits the one start there is; a second one is never sent.
    /// A rewind's swap of its chat's agent is one too.
    opening: std::sync::Mutex<HashMap<String, Opening>>,
    /// Chats whose last start failed: what nothing but the person may retry before its time, and why.
    start_failed: std::sync::Mutex<HashMap<String, StartFailed>>,
    /// Optional folder for browser GUI experiments served at `/lab/<name>/` (resolved dynamically per request).
    pub labs_dir: Option<PathBuf>,
    /// Whether `GET /_diag/io` is enabled (explicit allow-list: only `scratch` and `test` instances; fail-closed in
    /// `production` and standalone release installs where `PIONEER_CHAT_INSTANCE` is unset).
    pub diag_io_allowed: bool,
    /// One-shot startup background probes still running (4 unconditional + up to 3 conditional memory probes).
    /// Incremented synchronously before `axum::serve(...)` accepts connections; decremented via `StartupProbeGuard::drop`.
    startup_probes_pending: AtomicUsize,
    /// All background probes currently running (startup probes + on-demand `HostState::recent` ACP list refresh
    /// and `HostState::check_agents`). Never incremented for real user chat starts (`ensure_running`/`start_existing`).
    background_probes_pending: AtomicUsize,
    /// Pioneer shared data root (`<data>`, default `~/.pioneer/data`) used to locate local service key files.
    pub(crate) data_dir: PathBuf,
    /// Short-TTL cache for `GET /api/memory/storage-health` so Settings reads never block the UI.
    pub(crate) storage_health_cache: std::sync::Mutex<Option<(std::time::Instant, wire::StorageHealthResponse)>>,
}

/// RAII guard for one-shot startup probes: increments both `startup_probes_pending` and
/// `background_probes_pending` synchronously before `tokio::spawn` and decrements both on drop (normal
/// return, early return, or panic unwind), logging once on the `1 -> 0` transition.
struct StartupProbeGuard(Arc<HostState>);

impl StartupProbeGuard {
    fn acquire(state: &Arc<HostState>) -> Self {
        state.startup_probes_pending.fetch_add(1, Ordering::AcqRel);
        state.background_probes_pending.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(state))
    }
}

impl Drop for StartupProbeGuard {
    fn drop(&mut self) {
        self.0.background_probes_pending.fetch_sub(1, Ordering::AcqRel);
        if self.0.startup_probes_pending.fetch_sub(1, Ordering::AcqRel) == 1 {
            eprintln!("startup: all background probes settled");
        }
    }
}

/// RAII guard for on-demand background probes (`HostState::recent` `ask_acp_lists(false)`,
/// `HostState::check_agents`): increments `background_probes_pending` synchronously before spawning
/// and decrements on drop (normal return, early return, or panic unwind).
struct BackgroundProbeGuard(Arc<HostState>);

impl BackgroundProbeGuard {
    fn acquire(state: &Arc<HostState>) -> Self {
        state.background_probes_pending.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(state))
    }
}

impl Drop for BackgroundProbeGuard {
    fn drop(&mut self) {
        self.0.background_probes_pending.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A chat whose start failed: how many times in a row, when a start of its own (mail, a retry round)
/// may try again, and why it failed. `same`: how many of those in a row its agent refused to reopen the session
/// with the same words; `gone`: the agent says the session does not exist (see [`session_gone`]), so no start of
/// the Gateway's own tries it again, only one the person asks for.
#[derive(Debug, Clone)]
struct StartFailed {
    tries: u32,
    next: std::time::Instant,
    why: String,
    /// The error's own line, as the agent gave it (`why` adds what the Gateway does about it).
    words: String,
    same: u32,
    gone: bool,
}

/// Why a chat's start failed: its words, and the agent's own error code when the agent refused to reopen the
/// session (its answer to `session/load` or `session/resume`).
#[derive(Debug, Clone)]
pub struct StartErr {
    pub words: String,
    pub refused: Option<i32>,
}

impl From<String> for StartErr {
    fn from(words: String) -> Self {
        Self { words, refused: None }
    }
}

impl From<&str> for StartErr {
    fn from(words: &str) -> Self {
        Self { words: words.to_owned(), refused: None }
    }
}

/// ACP's "resource not found" (JSON-RPC -32002): what an agent should answer for a session it does not have.
pub const RESOURCE_NOT_FOUND: i32 = -32002;

/// How many times in a row an agent refuses to reopen a session with the same words before the Gateway takes it
/// that the session does not exist.
pub const SAME_REFUSALS_GONE: u32 = 3;

/// Whether the agent says a chat's session does not exist, the same rule for every agent: the agent
/// refused to reopen it with ACP's resource-not-found code (-32002), or, since adapters do not all send that code
/// (codex-acp answers "Internal error" with "no rollout found for thread id …" / "thread not loaded"), it refused
/// to reopen it with the same words [`SAME_REFUSALS_GONE`] times in a row. Only the agent's own answer to the reopen
/// counts: an agent that could not be started or reached is not a session that does not exist. No agent's words
/// are matched.
pub fn session_gone(refused: Option<i32>, same: u32) -> bool {
    match refused {
        Some(RESOURCE_NOT_FOUND) => true,
        Some(_) => same >= SAME_REFUSALS_GONE,
        None => false,
    }
}

/// How long a chat whose start failed `tries` times in a row waits before a start of its own tries again:
/// 2 s, doubling, at most 5 minutes.
pub fn start_backoff(tries: u32) -> std::time::Duration {
    std::time::Duration::from_secs((2u64 << tries.saturating_sub(1).min(8)).min(300))
}

/// An agent's error in a line: an adapter's `details` when it gives them (codex-acp: "no rollout found for
/// thread id …"), else the first line with words.
pub fn error_words(e: &str) -> String {
    if let Some(i) = e.find("\"details\"") {
        let rest = &e[i + 9..];
        if let Some(a) = rest.find('"') {
            if let Some(b) = rest[a + 1..].find('"') {
                return rest[a + 1..a + 1 + b].to_owned();
            }
        }
    }
    e.lines().map(str::trim).find(|l| !l.is_empty() && *l != "{").unwrap_or("it did not start").trim_end_matches(['{', ':', ' ']).to_owned()
}

/// A chat's failed start after `before` (its last failed one, if any): counted, backed off, and marked gone when
/// the agent says the session does not exist ([`session_gone`]). `words`: the error's line (`error_words`), which
/// the mail waiting for the chat shows; a gone one says that nothing but the person's start tries it again.
fn start_failed_next(before: Option<&StartFailed>, words: &str, refused: Option<i32>) -> StartFailed {
    start_failed_next_at(before, words, refused, std::time::Instant::now())
}

fn start_failed_next_at(before: Option<&StartFailed>, words: &str, refused: Option<i32>, now: std::time::Instant) -> StartFailed {
    let tries = before.map(|f| f.tries + 1).unwrap_or(1);
    let same = match (before, refused) {
        (Some(f), Some(_)) if f.same > 0 && f.words == words => f.same + 1,
        (_, Some(_)) => 1,
        _ => 0,
    };
    let gone = session_gone(refused, same);
    let why = if gone { format!("{words} (the agent says this session does not exist: it is not tried again until the chat is started)") } else { words.to_owned() };
    StartFailed { tries, next: now + start_backoff(tries), why, words: words.to_owned(), same, gone }
}

/// A chat's start going on, shared by everything that waits for it (`HostState::ensure_running`).
type Opening = futures::future::Shared<futures::future::BoxFuture<'static, Result<(), String>>>;

/// Where a chat runs now (a session exists once): the one state every path asks before it opens one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunState {
    /// No agent holds it: a start may open it.
    NotRunning,
    /// Its one start is going on: wait for it.
    Starting,
    /// Its agent runs in this Gateway.
    Running,
    /// Another app holds it (its words): never opened here; its mail waits.
    Elsewhere(String),
}

/// A running chat as the idle check reads it.
struct IdleView {
    /// The chat's id and every name of its sub-agents.
    ids: Vec<String>,
    /// Working on anything now.
    busy: bool,
    /// Marked Keep running.
    keep: bool,
}

/// What a chat's entry says it is working on: a turn (working, starting) or a question waiting on the
/// person, or a sub-agent or background command still running.
pub fn entry_busy(e: &SessionEntry) -> bool {
    matches!(e.state, SessionState::Working | SessionState::WaitingOnYou | SessionState::Starting) || e.others_working()
}

/// A command card's terminal still open: not ended, not failed.
fn live_card(status: Option<agent_client_protocol_schema::v1::ToolCallStatus>) -> bool {
    use agent_client_protocol_schema::v1::ToolCallStatus;
    !matches!(status, Some(ToolCallStatus::Completed | ToolCallStatus::Failed))
}

/// A chat whose turn ended, and how.
pub type TurnDone = (SessionId, Result<agent_client_protocol_schema::v1::StopReason, String>);

/// Maximum consecutive sandbox-auto-deny auto-wakes permitted in a single user-turn chain.
pub const MAX_SANDBOX_AUTODENY_WAKES: u8 = 2;
/// Minimum non-whitespace characters of assistant text observed after an `OsProtectionBlocked`
/// refusal to treat the agent as having already recovered with a substantive reply.
pub const MIN_SUBSTANTIVE_POST_DENY_CHARS: usize = 12;

/// Per-session tracker for sandbox secret-root auto-denials (`OsProtectionBlocked`).
#[derive(Debug, Default, Clone)]
struct SandboxAutoDenyTurnState {
    /// Distinct blocked root labels (e.g. `~/.ssh`) auto-denied during the active turn, in order.
    blocked_this_turn: Vec<String>,
    /// Non-whitespace assistant reply chars emitted *after* the latest auto-deny in this turn.
    post_deny_reply_chars: usize,
    /// Set when the owner explicitly cancelled/stopped this turn (`PageToHost::Cancel` or `shutdown`).
    user_cancelled: bool,
    /// Consecutive auto-wakes dispatched in the current user-turn chain (reset on real user prompt).
    wake_count: u8,
    /// Blocked root labels already auto-woken in the current user-turn chain (never re-woken).
    woken_roots: Vec<String>,
}

/// One chat's running turn, as the host follows it.
///
/// Claude's adapter may answer a prompt after a later one was sent (it holds a turn open while agents it
/// started in the background still run, for any client but JetBrains' own); that earlier answer then
/// ends nothing here (`superseded`).
#[derive(Debug, Default)]
struct TurnHold {
    /// The latest prompt sent to the chat's agent; a prompt's answer counts only if it is this one's.
    latest: u64,
}

/// A command card with a terminal on it (the adapters' terminal display, `_meta.terminal_info`), not ended yet.
#[derive(Debug, Clone, Default)]
struct TermCard {
    /// The card's title as last sent (the command).
    title: String,
    status: Option<agent_client_protocol_schema::v1::ToolCallStatus>,
    /// Listed as a background command already.
    listed: bool,
    /// True once `_meta.terminal_exit` has been observed, so a subsequent `status: Completed`
    /// (ACP v2 emits `terminal_update(exitStatus)` before `tool_call_update(Completed)`) cleans up
    /// instead of misclassifying the finished command as a background task.
    exited: bool,
}

/// What a card says of its command: it goes on in the background, or it ended.
enum CardNews {
    Background { title: String },
    Ended { code: Option<i64>, failed: bool },
}

/// Whether the agent's `_session/steering` takes a message's images and files with its words
/// Its entry says (Claude's and Codex's adapters take content blocks as a prompt does, our
/// harness tells the words only).
fn steer_takes_attachments(kind: wire::AgentKind) -> bool {
    crate::agent::of_kind(kind).is_some_and(|d| d.steer_attachments)
}

impl HostState {
    /// Look up the raw registry spec for `agent`, returning the exact `TURNED_OFF` / `REMOVED`
    /// error when an agent is disabled or no longer registered.
    fn raw_spec_of<'a>(
        &self,
        reg: &'a AgentRegistry,
        agent: &AgentId,
    ) -> Result<&'a crate::registry::AgentSpec, &'static str> {
        if let Some(s) = reg.get(agent) {
            return Ok(s);
        }
        match crate::agent::by_id(&agent.0) {
            Some(d) if !crate::agent::offered(d, &self.dev_flags_snapshot()) => Err(crate::agent::TURNED_OFF),
            // No entry has its agent any more (audit, 8): read-only, never started.
            None => Err(crate::agent::REMOVED),
            _ => Err("its agent is not in the registry"),
        }
    }

    /// Snapshot of currently active development and prototype flags.
    pub fn dev_flags_snapshot(&self) -> wire::DevFlags {
        self.dev_flags.read().unwrap().clone()
    }

    /// Whether `name` is currently enabled in the shared live flag set.
    pub fn flag_on(&self, name: &str) -> bool {
        self.dev_flags.read().unwrap().on(name)
    }

    /// Fail-closed gate for prototype/feature endpoints: returns `FeatureError::Disabled`
    /// (JSON-RPC `-32004`, HTTP `404`) whenever `flag` is OFF.
    pub fn require_flag(&self, flag: &str) -> Result<(), feature_slots::FeatureError> {
        if self.flag_on(flag) {
            Ok(())
        } else {
            Err(feature_slots::FeatureError::Disabled { flag: flag.to_owned() })
        }
    }

    /// Synchronize changed `prototype.*` flags from `settings.json` into live `dev_flags`.
    fn sync_prototype_flags(&self, keys: &[String]) {
        let overrides: std::collections::HashMap<String, bool> = self
            .settings
            .lock()
            .unwrap()
            .prototype_overrides()
            .into_iter()
            .collect();
        let mut flags = self.dev_flags.write().unwrap();
        for key in keys {
            if let Some(flag) = key.strip_prefix("prototype.") {
                let on = overrides.get(flag).copied().unwrap_or(false);
                flags.set_prototype(flag, on);
            }
        }
    }

    /// Single spec builder used by every launch path (new chat, resume, fork, rewind, session import,
    /// ACP list, and sign-in probe): clones `spec`, applies folder redirection when `folder_dir` is
    /// given, and appends latched `[auth].retry_env` when `apply_auth_retry` is true (never
    /// overwriting an existing key).
    fn build_spec(
        &self,
        spec: &crate::registry::AgentSpec,
        folder_dir: Option<&std::path::Path>,
        apply_auth_retry: bool,
    ) -> crate::registry::AgentSpec {
        let mut s = spec.clone();
        let def = s.def();
        if let (Some(m), Some(dir)) = (def.folder.as_ref(), folder_dir) {
            crate::agent::folder::apply(m, dir, &mut s.argv, &mut s.env);
        }
        if apply_auth_retry && self.auth_retry_active.lock().unwrap().contains(def.id) {
            if let Some(signs_in) = def.signs_in {
                for &(k, v) in signs_in.retry_env {
                    if !s.env.iter().any(|(ek, _)| ek == k) {
                        s.env.push((k.to_owned(), v.to_owned()));
                    }
                }
            }
        }
        s
    }

    /// The agent a chat runs on, to start it. An agent behind a development flag that is off (rule 8) is not in
    /// the registry; its existing chats stay listed and readable as they were (the safest choice: nothing of
    /// the person's disappears, and nothing of the agent's runs), but they cannot start, prompt, fork or rewind:
    /// each says only "this agent is turned off".
    pub(crate) fn spec_of(&self, agent: &AgentId) -> Result<crate::registry::AgentSpec, &'static str> {
        let reg = self.registry_now();
        let spec = self.raw_spec_of(&reg, agent)?;
        Ok(self.on_its_folder(spec))
    }

    /// Return the live allowed model list for `agent` combining the registry entry's models
    /// with any models reported by sessions in `agent_options`.
    pub(crate) fn allowed_models_for(&self, agent: &AgentId) -> Vec<wire::ModeInfo> {
        let mut out = self
            .spec_of(agent)
            .map(|s| s.entry.models)
            .unwrap_or_default();
        if let Some((cached, _)) = self.agent_options.lock().unwrap().get(agent) {
            for m in cached {
                if !out.iter().any(|x| x.id == m.id) {
                    out.push(m.clone());
                }
            }
        }
        out
    }

    #[cfg(test)]
    pub(crate) fn set_agent_models_for_test(&self, agent: AgentId, models: Vec<wire::ModeInfo>) {
        self.agent_options
            .lock()
            .unwrap()
            .insert(agent, (models, Vec::new()));
    }

    /// The agents as found now: at start, or by the last "Check agent harness".
    fn registry_now(&self) -> std::borrow::Cow<'_, AgentRegistry> {
        match self.agent_guidance.current() {
            Some(r) => std::borrow::Cow::Owned(r),
            None => std::borrow::Cow::Borrowed(&self.registry),
        }
    }

    /// "Check agent harness": find the agents and their sign-in again, off the async
    /// threads, then tell every page.
    pub async fn check_agents(self: &Arc<Self>) {
        let _probe_guard = BackgroundProbeGuard::acquire(self);
        let me = self.clone();
        let _ = tokio::task::spawn_blocking(move || {
            me.agent_guidance.run();
        })
        .await;
        // Each agent's sign-in asked over ACP again (step 7), from the agents just found.
        self.ask_sign_ins().await;
        let _ = self.to_page.send(self.registry_msg().await);
    }

    /// How the agent is started now: on Pioneer's own folder for it when it runs on that,
    /// plus any latched `[auth].retry_env` fallback env vars when active for that agent.
    pub fn on_its_folder(&self, spec: &crate::registry::AgentSpec) -> crate::registry::AgentSpec {
        self.on_its_folder_with_auth_retry(spec, true)
    }

    fn on_its_folder_with_auth_retry(
        &self,
        spec: &crate::registry::AgentSpec,
        apply_auth_retry: bool,
    ) -> crate::registry::AgentSpec {
        let dir = self.agent_folders.in_use(spec.def(), &self.settings.lock().unwrap().get());
        self.build_spec(spec, dir.as_deref(), apply_auth_retry)
    }

    /// Say which agents run on Pioneer's own folders now, so their records are read there.
    fn publish_agent_folders(&self) {
        let defs: Vec<&'static crate::agent::AgentDef> = self.registry.specs.iter().map(|s| s.def()).collect();
        let app = self.settings.lock().unwrap().get();
        let (vars, dirs) = (self.agent_folders.vars(&defs, &app), self.agent_folders.dirs(&defs, &app));
        eprintln!(
            "agent folders: {}{}",
            if vars.is_empty() { "every agent on its own install's folder".to_owned() } else { vars.iter().map(|(k, v)| format!("{k}={}", v.display())).collect::<Vec<_>>().join(", ") },
            if self.agent_folders.forced { " (this instance holds every agent to Pioneer's)" } else { "" }
        );
        crate::agent::folder::publish(vars, dirs);
    }

    /// The Home for this chat: its agent's records as kept in the folder the chat ran in, never just the folder
    /// in use now. Every reader of an existing chat's own records (its file, history, sub-agents, saved settings) goes
    /// through this one seam. With `agent-folders` off it is exactly [`crate::agent::Home::env`], as before.
    pub fn home_for(&self, entry: &SessionEntry) -> crate::agent::Home {
        let def = crate::agent::by_id(&entry.agent.0).or_else(|| crate::agent::of_kind(entry.kind));
        crate::agent::folder::home_for(&self.agent_folders, def, entry.ran_in.as_ref())
    }

    /// The entry of a listed chat's agent (its own id's, else its family's, as [`Self::home_for`] finds it); `None` for a
    /// chat not listed or an agent no longer in the list.
    pub async fn chat_def(&self, chat: &SessionId) -> Option<&'static crate::agent::AgentDef> {
        let e = self.sessions.read().await.iter().find(|e| &e.session_id == chat).map(|e| (e.agent.clone(), e.kind))?;
        crate::agent::by_id(&e.0.0).or_else(|| crate::agent::of_kind(e.1))
    }

    /// [`Self::home_for`] by the chat's id; a chat not listed reads the folder in use now, as before.
    pub async fn home_of(&self, chat: &SessionId) -> crate::agent::Home {
        match self.sessions.read().await.iter().find(|e| &e.session_id == chat) {
            Some(e) => self.home_for(e),
            None => crate::agent::home(),
        }
    }

    /// The record a chat gets when its agent starts a new session for it (a new chat, a fork, a rewind, one opened
    /// anew): the folder its agent runs on now. `None` with the flag off (no record, as before).
    pub fn ran_in_now(&self, agent: &AgentId) -> Option<wire::RanIn> {
        let def = crate::agent::by_id(&agent.0)?;
        self.agent_folders.ran_in_now(def, &self.settings.lock().unwrap().get())
    }

    /// The agent an existing chat goes on with (the owner's rules: in the folder it ran in, never just the
    /// folder in use now), and that folder as its record. `Err`: it can't start (its agent turned off, or it ran in the
    /// person's own folder on an instance holding every agent to Pioneer's: read-only here, saying so).
    fn spec_for_chat(&self, entry: &SessionEntry) -> Result<(crate::registry::AgentSpec, Option<wire::RanIn>), String> {
        let reg = self.registry_now();
        let spec = self.raw_spec_of(&reg, &entry.agent).map_err(str::to_owned)?;
        let def = spec.def();
        let app = self.settings.lock().unwrap().get();
        let dir = self.agent_folders.continues_in(def, entry.ran_in.as_ref(), &app)?;
        let ran_in = match &dir {
            Some(d) => Some(wire::RanIn::Pioneer(d.display().to_string())),
            None if def.folder.is_some() => Some(wire::RanIn::Own),
            None => self.agent_folders.ran_in_now(def, &app),
        };
        Ok((self.build_spec(spec, dir.as_deref(), true), ran_in))
    }

    pub fn new(cfg: &HostConfig) -> Arc<Self> {
        crate::sandbox::register_gateway_state_dir(&cfg.state_dir);
        crate::sandbox::register_gateway_mail_dir(&cfg.mail.folder);
        // Reconcile any incomplete crash-safe Agent Roster disk-move journal before loading
        // RollStore or mail::Records so disk and stores always start consistent.
        if let Err(e) = crate::features::roster_proposal_adapter::reconcile_roster_apply_journal(
            &cfg.state_dir,
            &cfg.mail.folder,
        ) {
            eprintln!("roster-apply-journal: startup reconciliation warning: {e}");
        }
        // Clean up any vestigial icon-pending queue from older installs (icons stay strictly local).
        let _ = std::fs::remove_file(cfg.state_dir.join("memory-icons-pending.json"));
        let (to_page, _) = broadcast::channel(1024);
        let (turn_done, turn_done_rx) = tokio::sync::mpsc::unbounded_channel();
        let (drain, drain_rx) = tokio::sync::mpsc::unbounded_channel();
        let (steer_next, steer_next_rx) = tokio::sync::mpsc::unbounded_channel();
        let loaded_settings = crate::settings::Settings::load(&cfg.state_dir);
        let mut initial_flags = cfg.dev_flags.clone();
        // Overlay persisted `prototype.<flag>` toggles from `settings.json` onto startup flags
        // (even when `PIONEER_CHAT_DEV_FLAGS` is set) so toggles survive restarts uniformly.
        for (flag, on) in loaded_settings.prototype_overrides() {
            initial_flags.set_prototype(&flag, on);
        }
        let initial_gov_on = initial_flags.on(wire::devflags::AGENT_BUILD_GOVERNANCE);
        let initial_gov_settings = loaded_settings.get().governance;
        let governance = Arc::new(crate::governance::GovernanceManager::new(
            crate::about::instance().as_deref(),
            cfg.addr.port(),
            &cfg.config_home,
            &initial_gov_settings,
            initial_gov_on,
        ));
        let sccache_pool = Arc::new(crate::sccache_pool::ProjectSccachePool::new(
            &cfg.state_dir,
            &cfg.config_home,
            governance.sccache_path.clone(),
            governance.mold_path.clone(),
            crate::sccache_pool::ConfinementProbe {
                ready: governance.sccache_confinement_ready,
                bwrap_unshare_net: governance.sccache_bwrap_net,
                reason: governance.sccache_unavailable_reason.clone(),
            },
        ));
        let initial_limits = governance.effective_limits(&initial_gov_settings);
        let dev_flags = Arc::new(std::sync::RwLock::new(initial_flags));
        let state = Arc::new(Self {
            registry: cfg.registry.clone(),
            dev_flags: dev_flags.clone(),
            agent_folders: crate::agent::folder::Folders::from_env(&cfg.state_dir),
            agent_guidance: crate::guidance::Recheck::new(dev_flags, cfg.root.clone(), cfg.state_dir.clone(), cfg.dev, cfg.registry.guard.store()),
            recent_file: cfg.recent_file.clone(),
            recent_folders: RwLock::new(cfg.recent_folders.clone()),
            sessions: RwLock::new(Vec::new()),
            to_page,
            published: Default::default(),
            connections: RwLock::new(HashMap::new()),
            permission_ids: AtomicU64::new(1),
            folders: std::sync::Mutex::new(FolderStore::load(cfg.state_dir.join("folders.json"))),
            review_dir: crate::agent::folders_at(&cfg.root, &cfg.state_dir).review,
            review_decisions: std::sync::Mutex::new(HashMap::new()),
            heat: Arc::new(crate::heat::Book::from_env()),
            agent_modes: std::sync::Mutex::new(
                std::fs::read_to_string(cfg.state_dir.join("agent-modes.json"))
                    .ok()
                    .and_then(|t| serde_json::from_str(&t).ok())
                    .unwrap_or_default(),
            ),
            agent_options: std::sync::Mutex::new(
                std::fs::read_to_string(cfg.state_dir.join("agent-options.json"))
                    .ok()
                    .and_then(|t| serde_json::from_str(&t).ok())
                    .unwrap_or_default(),
            ),
            state_dir: cfg.state_dir.clone(),
            dismissed: std::sync::Mutex::new(
                std::fs::read_to_string(cfg.state_dir.join("dismissed.json"))
                    .ok()
                    .and_then(|t| serde_json::from_str(&t).ok())
                    .unwrap_or_default(),
            ),
            terminals: Default::default(),
            transcripts: crate::transcript::Transcripts::new(cfg.state_dir.join("transcripts")),
            start_at: crate::agent::folders_at(&cfg.root, &cfg.state_dir),
            checkout: if cfg.checkout.as_os_str().is_empty() {
                PathBuf::new()
            } else {
                cfg.checkout.canonicalize().unwrap_or_else(|_| cfg.checkout.clone())
            },
            machine: Arc::new(std::sync::Mutex::new(crate::machine::MachineIndex::new(
                cfg.state_dir.join("machine-cache"),
                // The checkout agents run from (their entries' `checkout`), whose records their readers read.
                cfg.checkout.canonicalize().unwrap_or_else(|_| cfg.checkout.clone()),
                cfg.registry.guard.clone(),
            ))),
            memory: cfg.memory,
            memory_store: cfg.memory_store.clone(),
            caught_up: std::sync::Mutex::new(None),
            send_locks: std::sync::Mutex::new(HashMap::new()),
            memory_pending: std::sync::Mutex::new(crate::memory::PendingFile::load(cfg.state_dir.join("memory-pending.json"))),
            names_pending: std::sync::Mutex::new(crate::memory::PendingFile::load(cfg.state_dir.join("memory-names-pending.json"))),
            frames: Default::default(),
            last_sweep: std::sync::Mutex::new(None),
            every_agent: std::sync::Mutex::new(None),
            memory_health: crate::memory::MemoryHealthTracker::new(),
            searches: std::sync::Mutex::new(HashMap::new()),
            search_ids: AtomicU64::new(1),
            replaying: std::sync::Mutex::new(Default::default()),
            loading: std::sync::Mutex::new(Default::default()),
            team_requests: std::sync::Mutex::new(Default::default()),
            showing: std::sync::Mutex::new(HashMap::new()),
            page_ids: AtomicU64::new(1),
            sessions_dirty: std::sync::atomic::AtomicBool::new(false),
            machine_folders: RwLock::new(Vec::new()),
            workspace: std::sync::Mutex::new(crate::workspace::WorkspaceFile::load(cfg.state_dir.join("workspace.json"))),
            queues: std::sync::Mutex::new(Self::load_queues_file(&cfg.state_dir.join("queues.json"))),
            queue_ids: AtomicU64::new(1),
            running: std::sync::Mutex::new(Default::default()),
            cancel_requested: std::sync::Mutex::new(Default::default()),
            send_now_pending: std::sync::Mutex::new(Default::default()),
            send_now_promote: std::sync::Mutex::new(HashMap::new()),
            turn_epochs: std::sync::Mutex::new(HashMap::new()),
            steer_ids: AtomicU64::new(1),
            inflight_steers: std::sync::Mutex::new(HashMap::new()),
            restart_epochs: std::sync::Mutex::new(HashMap::new()),
            sandbox_autodeny: std::sync::Mutex::new(HashMap::new()),
            auth_retry_active: std::sync::Mutex::new(std::collections::HashSet::new()),
            turns: std::sync::Mutex::new(HashMap::new()),
            open_gates: std::sync::Mutex::new(Vec::new()),
            host_exec_gates: std::sync::Mutex::new(HashMap::new()),
            running_host_execs: std::sync::Mutex::new(HashMap::new()),
            sudo_break_glass_used: std::sync::atomic::AtomicBool::new(false),
            mcp_inflight: std::sync::Mutex::new(HashMap::new()),
            host_exec_seq: AtomicU64::new(1),
            capabilities: std::sync::Mutex::new(crate::capabilities::CapabilitiesStore::load(&cfg.state_dir)),
            turn_done,
            turn_done_rx: std::sync::Mutex::new(Some(turn_done_rx)),
            drain,
            drain_rx: std::sync::Mutex::new(Some(drain_rx)),
            steer_next,
            steer_next_rx: std::sync::Mutex::new(Some(steer_next_rx)),
            guard: crate::guard::Guard::listening(cfg.addr.port(), !cfg.addr.ip().is_loopback(), &cfg.allowed_hosts)
                .with_native_ws_token(cfg.native_ws_token),
            mirrors: std::sync::Mutex::new(crate::mirror::Mirrors::load(cfg.state_dir.join("mirrors.json"))),
            subs: Default::default(),
            talks: Default::default(),
            confirms: std::sync::Mutex::new(crate::confirm::Confirms::default()),
            settings: std::sync::Mutex::new(loaded_settings),
            perms: std::sync::Mutex::new(crate::perms::Perms::load(&cfg.state_dir)),
            live_postures: std::sync::Mutex::new(HashMap::new()),
            protected_boundary: crate::policy::ProtectedBoundaryConfig::load_or_init(
                &cfg.state_dir,
                crate::about::instance().as_deref(),
                &crate::policy::boundary::dev_unprotected_ports_from_env(),
            ),
            sandbox: {
                let sb = crate::sandbox::ActiveSandbox::detect();
                eprintln!("sandbox: {} ({})", sb.info.kind.label(), sb.info.detail);
                if let Some(w) = &sb.info.warning {
                    eprintln!("sandbox WARNING: {w}");
                }
                Arc::new(sb)
            },
            build_queue: crate::build_queue::LocalBuildPool::new(
                initial_limits.build_slots as usize,
                initial_limits.jobs_per_build as usize,
            ),
            governance,
            sccache_pool,
            cache_shims_dir: crate::agent::sync_cache_shims(&cfg.root, &cfg.state_dir),
            vis: crate::vis::Vis::default(),
            mail_cfg: cfg.mail.clone(),
            stack_cfg: cfg.stack.clone(),
            dictation_cfg: cfg.dictation.clone(),
            infra_ports: crate::bootstrap::Bootstrap::load(&cfg.config_home)
                .map(|b| b.infra_ports)
                .unwrap_or_default(),
            dev_mode: cfg.dev,
            hub_mount: crate::features::hub_adapter::HubMountSlot::new(cfg.page_dir.clone(), cfg.addr.port()),
            mail: std::sync::Mutex::new(crate::mail::Records::load(&cfg.state_dir)),
            mail_lock: tokio::sync::Mutex::new(()),
            steer_mail: std::sync::Mutex::new(HashMap::new()),
            mail_steer_pending: std::sync::Mutex::new(std::collections::HashSet::new()),
            steer_again: std::sync::Mutex::new(HashMap::new()),
            open_windows: std::sync::Mutex::new(HashMap::new()),
            safe_found: std::sync::Mutex::new(wire::safeshare::Found::default()),
            idle_clock: std::sync::Mutex::new(HashMap::new()),
            services: Arc::new(crate::services::Services::new(cfg.state_dir.join("services"), cfg.service_shared.clone(), cfg.addr.port(), cfg.service_pool)),
            mcp_keys: std::sync::Mutex::new(HashMap::new()),
            opening: std::sync::Mutex::new(HashMap::new()),
            start_failed: std::sync::Mutex::new(HashMap::new()),
            labs_dir: cfg.labs_dir.clone(),
            diag_io_allowed: diag_io_allowed_for_instance(crate::about::instance().as_deref()),
            startup_probes_pending: AtomicUsize::new(0),
            background_probes_pending: AtomicUsize::new(0),
            data_dir: cfg
                .service_shared
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| cfg.config_home.join(".pioneer/data")),
            storage_health_cache: std::sync::Mutex::new(None),
            hosts_running: cfg.allowed_hosts.clone(),
            hosts_home: cfg.config_home.clone(),
            hosts_override: cfg.allowed_hosts_override,
            about: {
                let mut a = crate::about::detect(
                    crate::about::instance().as_deref(),
                    &cfg.state_dir,
                    &cfg.root,
                    std::env::current_exe().ok().as_deref(),
                    cfg.addr.port(),
                    cfg.memory,
                    &cfg.memory_store,
                    wire::DictationInfo::default(),
                    cfg.dev,
                );
                // Only the agents this host offers (the native harness's only with the development flag).
                a.memory.routes.retain(|r| cfg.registry.get(&AgentId(r.agent.clone())).is_some());
                a
            },
        });
        // Sweep dead-PID per-session disk caches, orphaned per-launch runtime-session dirs,
        // and legacy `/tmp/pioneer-npm-cache-*` folders safely, and pre-create standard benign
        // `~/.cache` subdirs once (keeping SessionAccessModel pure).
        crate::agent::sweep_stale_session_caches(&cfg.state_dir);
        crate::agent::sweep_stale_runtime_sessions(&cfg.state_dir);
        crate::sandbox::model::ensure_standard_cache_subdirs(&cfg.config_home);
        // The agents on Pioneer's own folders, for every reader of their records (nothing with the flag off).
        state.publish_agent_folders();
        // The session list from the last run: nothing is running yet; each resumes on its next prompt.
        let sessions_path = cfg.state_dir.join("sessions.json");
        let (loaded_sessions, should_seed_default) = match std::fs::read_to_string(&sessions_path) {
            Ok(t) => match serde_json::from_str::<Vec<SessionEntry>>(&t) {
                Ok(list) => (Some(list), true),
                Err(e) => {
                    eprintln!(
                        "projects: skipping Default project seeding because {} could not be parsed: {e}",
                        sessions_path.display()
                    );
                    (None, false)
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, true),
            Err(e) => {
                eprintln!(
                    "projects: skipping Default project seeding because {} could not be read: {e}",
                    sessions_path.display()
                );
                (None, false)
            }
        };
        let mut seed_chats: Vec<crate::workspace::SeedChat> = Vec::new();
        if let Some(list) = loaded_sessions {
            let list: Vec<SessionEntry> = list
                .into_iter()
                .map(|mut e| {
                    e.state = SessionState::Closed;
                    for c in &mut e.subagents {
                        if c.state == "running" {
                            c.state = "idle".into();
                        }
                    }
                    let home = state.home_for(&e);
                    merge_subagents(&state.registry.guard, &mut e, &home);
                    // Read-only here when it ran in the person's own folder and this instance holds every agent to
                    // Pioneer's (never with the flag off); and when no entry has its agent any more (audit, 8:
                    // "agent removed", its files and its memory untouched).
                    e.held = match crate::agent::by_id(&e.agent.0) {
                        Some(d) => state.agent_folders.held(d, e.ran_in.as_ref()),
                        None => Some(crate::agent::REMOVED.to_owned()),
                    };
                    // Background commands: no agent runs yet, so none is followed; their cards
                    // say so in the record too.
                    for t in unfollow(&mut e) {
                        state.transcripts.update(&t);
                    }
                    e
                })
                .collect();
            // Once: a chat retitled before a title was set once gets its first real title back.
            let mut list = list;
            let marker = cfg.state_dir.join("titles-repaired");
            let mut saved = true;
            if !crate::title::repair(&mut list, |id| state.transcripts.path(id), &marker).is_empty() {
                let tmp = cfg.state_dir.join("sessions.json.tmp");
                saved = std::fs::write(&tmp, serde_json::to_string(&list).unwrap_or_default()).is_ok()
                    && std::fs::rename(tmp, cfg.state_dir.join("sessions.json")).is_ok();
            }
            if saved && !marker.exists() {
                let _ = std::fs::write(&marker, format!("{}\n", crate::now_rfc3339()));
            }
            // Once: today's projects move over to lists of their own (the projects specification).
            {
                let seen: Vec<crate::workspace::Seen> = list
                    .iter()
                    .map(|e| crate::workspace::Seen { id: e.session_id.0.as_ref(), folder: &e.folder.path, updated: crate::workspace::secs(&e.updated_at), archived: e.archived_at.is_some() })
                    .collect();
                state.workspace.lock().unwrap().move_over(&seen);
            }
            // Collect unassigned chats for one-shot Default project seeding below.
            if state.flag_on(wire::devflags::PROJECT_FIRST_WORKSPACES) {
                seed_chats = list
                    .iter()
                    .map(|e| {
                        let mut places = vec![e.folder.path.clone()];
                        if let Some(root) = crate::branches::root_of(std::path::Path::new(&e.folder.path))
                            .map(|r| r.display().to_string())
                        {
                            if root != e.folder.path {
                                places.push(root);
                            }
                        }
                        crate::workspace::SeedChat {
                            id: e.session_id.0.to_string(),
                            folder: e.folder.path.clone(),
                            places,
                            archived: e.archived_at.is_some(),
                        }
                    })
                    .collect();
            }
            if let Ok(mut s) = state.sessions.try_write() {
                *s = list;
            }
        }
        // Once when `project-first-workspaces` is on: seed normal Default project both on fresh
        // installs (no `sessions.json` yet) and on upgrades from existing unassigned chats. Skip
        // seeding when `sessions.json` exists on disk but could not be read or parsed so a later
        // repair/restore can still adopt those chats.
        if should_seed_default && state.flag_on(wire::devflags::PROJECT_FIRST_WORKSPACES) {
            let listed: Vec<String> = state.folders.lock().unwrap().listed_paths();
            state.workspace.lock().unwrap().seed_default_project(&seed_chats, &listed);
        }
        // Restore sticky per-chat Accept All bindings that strictly match loaded sessions when
        // `security-postures-preview` and OS file protection are active, so startup UI immediately
        // displays active Accept All badges.
        {
            let sessions_snap = state.sessions.try_read().map(|s| s.clone()).unwrap_or_default();
            let projects_snap = state.workspace.lock().unwrap().store.projects.clone();
            let postures_on = state.flag_on(wire::devflags::SECURITY_POSTURES_PREVIEW);
            let sb_avail = state.sandbox.info.kind != wire::perms::SandboxKind::None;
            state.perms.lock().unwrap().restore_sticky_accept_all(
                &sessions_snap,
                &projects_snap,
                postures_on,
                sb_avail,
            );
        }
        state
    }

    /// The agent is loading this session: see `loading`.
    pub fn set_loading(&self, session: &SessionId, on: bool) {
        let mut l = self.loading.lock().unwrap();
        if on {
            l.insert(session.0.to_string());
        } else {
            l.remove(session.0.as_ref());
        }
    }

    pub fn is_loading(&self, session: &SessionId) -> bool {
        self.loading.lock().unwrap().contains(session.0.as_ref())
    }

    /// Some connected page shows this chat now.
    pub fn is_showing(&self, session: &str) -> bool {
        self.showing.lock().unwrap().values().any(|s| s.contains(session))
    }

    /// A page's chats in view now (`host/showing_chats`; empty when it goes): a chat shown anywhere has
    /// no agents finished unseen any more.
    pub async fn set_showing(&self, page: u64, sessions: Vec<String>) {
        let now: std::collections::HashSet<String> = sessions.into_iter().collect();
        {
            let mut m = self.showing.lock().unwrap();
            if now.is_empty() {
                m.remove(&page);
            } else {
                m.insert(page, now.clone());
            }
        }
        let seen: Vec<String> = self
            .sessions
            .read()
            .await
            .iter()
            .filter(|e| now.contains(e.session_id.0.as_ref()) && (e.subagents.iter().any(|c| c.unseen) || e.tasks.iter().any(|t| t.unseen)))
            .map(|e| e.session_id.0.to_string())
            .collect();
        for sid in seen {
            self.update_entry(&SessionId::new(sid), |e| {
                e.subagents.iter_mut().for_each(|c| c.unseen = false);
                e.tasks.iter_mut().for_each(|t| t.unseen = false);
            })
            .await;
        }
    }

    pub fn next_page_id(&self) -> u64 {
        self.page_ids.fetch_add(1, Ordering::Relaxed)
    }

    /// Whether what `session` (a chat, or a sub-agent of one) sends now is its chat's load replaying history: the
    /// agent is loading the chat (`session/load`, before its answer) or replaying it unforwarded. Nothing such a
    /// replay carries is work going on now (a chat started again lit every sub-agent it ever ran,
    /// then marked them all done).
    pub async fn in_load(&self, session: &str) -> bool {
        // Asked of every event an agent sends: nothing starting, loading or replaying anywhere is the usual
        // answer, given without reading the session list (production's is 17 MB).
        if self.opening.lock().unwrap().is_empty() && self.loading.lock().unwrap().is_empty() && self.replaying.lock().unwrap().is_empty() {
            return false;
        }
        let base = wire::subagent_base(session).to_owned();
        let root = self
            .sessions
            .read()
            .await
            .iter()
            .find(|e| e.session_id.0.as_ref() == session || e.subagents.iter().any(|c| c.is(session) || c.is(&base)))
            .map(|e| e.session_id.0.to_string());
        // Anything that arrives while a chat starts (its one start, or a rewind's swap) is history:
        // its tasks and sub-agents too.
        root.is_some_and(|r| self.starting(&r) || self.loading.lock().unwrap().contains(&r) || self.replaying.lock().unwrap().contains(&r))
    }

    /// Whether a chat's one start (or a rewind's swap of its agent) is going on.
    pub fn starting(&self, chat: &str) -> bool {
        self.opening.lock().unwrap().contains_key(chat)
    }

    pub fn is_replaying(&self, session: &SessionId) -> bool {
        self.replaying.lock().unwrap().contains(session.0.as_ref())
    }

    /// What a load's replay must not record again, the host holding it already: the chat, and each of
    /// its sub-agents (by any of its names) whose own record the host holds.
    pub async fn replay_set(&self, chat: &SessionId) -> Vec<SessionId> {
        let names: Vec<SessionId> = self
            .sessions
            .read()
            .await
            .iter()
            .find(|e| e.session_id == *chat)
            .map(|e| e.subagents.iter().flat_map(|c| std::iter::once(c.session_id.clone()).chain(c.aliases.iter().cloned())).collect())
            .unwrap_or_default();
        std::iter::once(chat.clone()).chain(names.into_iter().filter(|n| self.transcripts.exists(&n.0))).collect()
    }

    pub fn set_replaying(&self, session: &SessionId, on: bool) {
        let mut r = self.replaying.lock().unwrap();
        if on {
            r.insert(session.0.to_string());
        } else {
            r.remove(session.0.as_ref());
        }
    }

    /// Write the session list if it changed (called by a timer every 2 s; never per update).
    pub async fn save_sessions(&self) {
        if !self.sessions_dirty.swap(false, std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let list = self.sessions.read().await.clone();
        let tmp = self.state_dir.join("sessions.json.tmp");
        if std::fs::write(&tmp, serde_json::to_string(&list).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(tmp, self.state_dir.join("sessions.json"));
        }
    }

    fn mark_dirty(&self) {
        self.sessions_dirty.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Persist `sessions.json` immediately (used when minting/forking/rewinding a `pio_*` session so
    /// the `pio_<uuid> -> agent_session` ownership mapping is durable before any restart or sweep).
    pub(crate) async fn flush_sessions_now(&self) {
        self.mark_dirty();
        self.save_sessions().await;
    }

    /// Whether `session_id` should stamp additive RFC 3339 UTC `Line.at` timestamps on live transcript
    /// writes (always on when `uniform-memory-capture` is enabled OR for any existing `pio_*` session
    /// even after a flag-off rollback).
    fn stamp_live_at(&self, session_id: &str) -> bool {
        self.flag_on(wire::devflags::UNIFORM_MEMORY_CAPTURE)
            || crate::memory_capture::is_pio_session(session_id)
    }

    /// Resolve a `pio_*` fork's parent to its store session ID (`pio_<uuid>` for a `pio_*` parent,
    /// `name_for` session ID for a legacy record-captured parent, or fallback to parent session ID).
    async fn resolve_forked_from(self: &Arc<Self>, entry: &SessionEntry) -> String {
        let Some(parent) = entry.parent.as_ref().filter(|p| !p.session_id.0.is_empty()) else {
            return String::new();
        };
        if crate::memory_capture::is_pio_session(&parent.session_id.0) {
            return parent.session_id.0.to_string();
        }
        let parent_entry = self.sessions.read().await.iter().find(|e| e.session_id == parent.session_id).cloned();
        if let Some(pe) = parent_entry {
            if let Ok(crate::memory::NameFor::Session(id)) = self.name_for(&pe).await {
                return id;
            }
            return pe.agent_session_id().0.to_string();
        }
        parent.session_id.0.to_string()
    }

    /// Canonical `Delta.source` label for `entry` derived declaratively from its agent definition.
    fn live_source_for(&self, entry: &SessionEntry) -> &'static str {
        crate::agent::by_id(&entry.agent.0)
            .or_else(|| crate::agent::of_kind(entry.kind))
            .map(crate::memory_capture::live_source_label)
            .unwrap_or(crate::memory::PIONEER_LABEL)
    }

    /// Uniform `O(delta)` live capture for a Pioneer-owned (`pio_*`) chat and its quiescent sub-agents.
    pub async fn capture_pio_chat(self: &Arc<Self>, entry: &SessionEntry, flush_eof: bool) {
        let Some(store) = self.memory_store.store.clone() else { return };
        let sid = entry.session_id.0.to_string();
        let source = self.live_source_for(entry);
        let external_id = entry.agent_session.as_ref().map(|s| s.0.to_string()).unwrap_or_default();
        let forked_from = self.resolve_forked_from(entry).await;
        let _held = self.send_lock(&crate::memory_capture::lock_key(&sid), "uniform live capture").await;

        let parent_meta = crate::memory_capture::live::CaptureMeta {
            store_id: sid.clone(),
            transcript_key: sid.clone(),
            session_id: sid.clone(),
            external_id: external_id.clone(),
            source: source.to_owned(),
            title: entry.shown_name(),
            project: entry.folder.path.clone(),
            kind: "conversation".into(),
            parent: String::new(),
            is_subagent: false,
            forked_from,
            flush_eof,
            structured_roles: self.memory_store.structured_roles,
        };
        let mut overall_res: Result<String, String> = match crate::memory_capture::live::capture_transcript(
            &store,
            &self.state_dir,
            &self.transcripts,
            &parent_meta,
        )
        .await
        {
            Ok(crate::memory_capture::live::CaptureOutcome::UpToDate) => Ok("up to date".into()),
            Ok(crate::memory_capture::live::CaptureOutcome::Sent { messages, chunks, count }) => {
                Ok(format!("sent {messages} msg(s) in {chunks} chunk(s), total {count}"))
            }
            Err(e) => Err(e),
        };

        // Capture quiescent/terminal sub-agents under the same parent lock with `flush_eof = true`.
        // Skip sub-agents that are still actively running so we never commit a half-streamed line.
        if overall_res.is_ok() {
            for c in &entry.subagents {
                if c.state == "running" {
                    continue;
                }
                let child_key = c.session_id.0.to_string();
                if !self.transcripts.exists(&child_key) {
                    continue;
                }
                let child_store_id = crate::memory::child_id(&sid, &child_key);
                let child_meta = crate::memory_capture::live::CaptureMeta {
                    store_id: child_store_id.clone(),
                    transcript_key: child_key.clone(),
                    session_id: child_key.clone(),
                    external_id: child_key.clone(),
                    source: source.to_owned(),
                    title: if c.title.is_empty() { entry.shown_name() } else { c.title.clone() },
                    project: entry.folder.path.clone(),
                    kind: "sub-agent".into(),
                    parent: sid.clone(),
                    is_subagent: true,
                    forked_from: String::new(),
                    flush_eof: true,
                    structured_roles: self.memory_store.structured_roles,
                };
                if let Err(e) = crate::memory_capture::live::capture_transcript(
                    &store,
                    &self.state_dir,
                    &self.transcripts,
                    &child_meta,
                )
                .await
                {
                    overall_res = Err(format!("sub-agent {child_store_id}: {e}"));
                    break;
                }
            }
        }

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let changed = {
            let mut p = self.memory_pending.lock().unwrap();
            match &overall_res {
                Ok(_) => p.done(&sid),
                Err(e) => {
                    p.failed_live(
                        &sid,
                        &sid,
                        &entry.agent.0,
                        source,
                        &entry.folder.path,
                        &entry.shown_name(),
                        &external_id,
                        e.lines().next().unwrap_or(e),
                        now,
                        retry_base(),
                    );
                    true
                }
            }
        };
        match overall_res {
            Ok(a) => eprintln!("memory: {sid} → {}: {a}", crate::memory::store_name(Some(&store))),
            Err(e) => eprintln!("memory: {sid} not in yet, kept to try again: {}", e.lines().next().unwrap_or("")),
        }
        if changed {
            let _ = self.to_page.send(self.settings_msg());
        }
    }

    /// Capture an archived earlier branch of a rewound `pio_*` chat directly via `/intake/session`.
    async fn capture_pio_branch(self: &Arc<Self>, entry: &SessionEntry, branch_idx: usize, branch: &wire::EarlierBranch) {
        let Some(store) = self.memory_store.store.clone() else { return };
        let sid = entry.session_id.0.to_string();
        let store_id = crate::memory_capture::branch_store_id(&sid, branch_idx);
        let source = self.live_source_for(entry);
        let _held = self.send_lock(&crate::memory_capture::lock_key(&store_id), "an earlier branch's uniform capture").await;
        let meta = crate::memory_capture::live::CaptureMeta {
            store_id: store_id.clone(),
            transcript_key: branch.record.clone(),
            session_id: sid.clone(),
            external_id: branch.agent_session.0.to_string(),
            source: source.to_owned(),
            title: entry.shown_name(),
            project: entry.folder.path.clone(),
            kind: "conversation".into(),
            parent: String::new(),
            is_subagent: false,
            forked_from: sid.clone(),
            flush_eof: true,
            structured_roles: self.memory_store.structured_roles,
        };
        match crate::memory_capture::live::capture_transcript(&store, &self.state_dir, &self.transcripts, &meta).await {
            Ok(crate::memory_capture::live::CaptureOutcome::UpToDate) => {
                eprintln!("memory: {sid} (earlier branch {}) → {}: up to date", branch.record, crate::memory::store_name(Some(&store)));
            }
            Ok(crate::memory_capture::live::CaptureOutcome::Sent { messages, chunks, count }) => {
                eprintln!(
                    "memory: {sid} (earlier branch {} as {store_id}) → {}: sent {messages} msg(s) in {chunks} chunk(s), total {count}",
                    branch.record,
                    crate::memory::store_name(Some(&store)),
                );
            }
            Err(e) => {
                eprintln!("memory: {sid} (earlier branch {}) not captured: {}", branch.record, e.lines().next().unwrap_or(""));
            }
        }
    }

    /// Retry a pending `pio_*` capture whose entry is no longer listed in `sessions.json`
    /// (reads `<state>/transcripts/<sid>.jsonl` directly with persisted metadata instead of
    /// dropping on a missing legacy spool file).
    async fn retry_orphan_pio(self: &Arc<Self>, sid: &str) {
        let Some(store) = self.memory_store.store.clone() else { return };
        let item = self.memory_pending.lock().unwrap().items.iter().find(|p| p.session == sid).cloned();
        let Some(item) = item else { return };
        if !self.transcripts.exists(sid) {
            self.memory_pending.lock().unwrap().done(sid);
            let _ = self.to_page.send(self.settings_msg());
            return;
        }
        let store_id = if item.id.is_empty() { sid.to_owned() } else { item.id.clone() };
        let source = if item.source.is_empty() {
            crate::agent::by_id(&item.agent)
                .map(crate::memory_capture::live_source_label)
                .unwrap_or(crate::memory::PIONEER_LABEL)
                .to_owned()
        } else {
            item.source.clone()
        };
        let _held = self.send_lock(&crate::memory_capture::lock_key(&store_id), "a waiting uniform capture").await;
        let meta = crate::memory_capture::live::CaptureMeta {
            store_id: store_id.clone(),
            transcript_key: sid.to_owned(),
            session_id: sid.to_owned(),
            external_id: item.external_id.clone(),
            source: source.clone(),
            title: item.title.clone(),
            project: item.project.clone(),
            kind: "conversation".into(),
            parent: String::new(),
            is_subagent: false,
            forked_from: String::new(),
            flush_eof: true,
            structured_roles: self.memory_store.structured_roles,
        };
        let res = crate::memory_capture::live::capture_transcript(&store, &self.state_dir, &self.transcripts, &meta).await;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        {
            let mut p = self.memory_pending.lock().unwrap();
            match &res {
                Ok(_) => {
                    p.done(sid);
                }
                Err(e) => {
                    p.failed_live(
                        sid,
                        &store_id,
                        &item.agent,
                        &source,
                        &item.project,
                        &item.title,
                        &item.external_id,
                        e.lines().next().unwrap_or(e),
                        now,
                        retry_base(),
                    );
                }
            }
        }
        match res {
            Ok(_) => eprintln!("memory: {sid} (pending uniform) → {}: caught up", crate::memory::store_name(Some(&store))),
            Err(e) => eprintln!("memory: {sid} (pending uniform) not in yet: {}", e.lines().next().unwrap_or("")),
        }
        let _ = self.to_page.send(self.settings_msg());
    }

    /// Whether a `pio_*` session is currently quiescent (no active turn running or waiting),
    /// so sweep catch-up and pending retries can safely flush trailing events (`flush_eof = true`)
    /// from an aborted or interrupted turn without splitting a live stream.
    fn is_pio_quiescent(&self, e: &SessionEntry) -> bool {
        !self.running.lock().unwrap().contains(e.session_id.0.as_ref())
            && !matches!(e.state, SessionState::Working | SessionState::WaitingOnYou | SessionState::Starting)
    }

    /// Stat-first `O(1)` sweep catch-up for all existing `pio_*` chats (and their quiescent sub-agents
    /// and rewind branches). Runs unconditionally whenever `pio_*` entries exist (rollback-safe).
    async fn catchup_pio_sessions(self: &Arc<Self>, entries: &[SessionEntry]) {
        if self.memory_store.store.is_none() {
            return;
        }
        for e in entries.iter().filter(|e| crate::memory_capture::is_pio_session(&e.session_id.0)) {
            let sid = e.session_id.0.as_ref();
            let parent_needs = crate::memory_capture::live::needs_catchup(&self.state_dir, &self.transcripts, sid, sid);
            let child_needs = e.subagents.iter().any(|c| {
                c.state != "running"
                    && crate::memory_capture::live::needs_catchup(
                        &self.state_dir,
                        &self.transcripts,
                        &crate::memory::child_id(sid, c.session_id.0.as_ref()),
                        c.session_id.0.as_ref(),
                    )
            });
            if parent_needs || child_needs {
                let parent_quiescent = self.is_pio_quiescent(e);
                self.capture_pio_chat(e, parent_quiescent).await;
                self.send_name_if_waiting(&e.session_id).await;
            }
            for (idx, b) in e.branches.iter().enumerate() {
                let bid = crate::memory_capture::branch_store_id(sid, idx);
                if crate::memory_capture::live::needs_catchup(&self.state_dir, &self.transcripts, &bid, &b.record) {
                    self.capture_pio_branch(e, idx, b).await;
                }
            }
        }
    }

    pub async fn set_context_usage(&self, session: &SessionId, u: &agent_client_protocol_schema::v1::UsageUpdate) {
        let (used, size) = (u.used, u.size);
        let cost = u.cost.as_ref().map(|c| (c.amount, c.currency.clone()));
        self.update_entry(session, |e| {
            let x = e.usage.get_or_insert_with(Default::default);
            x.used = Some(used);
            x.size = Some(size);
            if let Some((a, c)) = cost {
                x.cost = Some(a);
                x.currency = Some(c);
            }
        })
        .await;
    }

    /// One turn's usage (a prompt response's), added to the chat's totals.
    pub async fn add_turn_usage(&self, session: &SessionId, u: &agent_client_protocol_schema::v1::Usage) {
        let u = u.clone();
        self.update_entry(session, |e| {
            let x = e.usage.get_or_insert_with(Default::default);
            x.input_tokens += u.input_tokens;
            x.output_tokens += u.output_tokens;
            x.total_tokens += u.total_tokens;
            x.cached_read_tokens += u.cached_read_tokens.unwrap_or(0);
            x.cached_write_tokens += u.cached_write_tokens.unwrap_or(0);
            x.thought_tokens += u.thought_tokens.unwrap_or(0);
        })
        .await;
    }

    pub async fn set_commands(&self, session: &SessionId, c: &agent_client_protocol_schema::v1::AvailableCommandsUpdate) {
        let list: Vec<wire::CommandInfo> = c
            .available_commands
            .iter()
            .map(|a| wire::CommandInfo {
                name: a.name.clone(),
                description: a.description.clone(),
                hint: a.input.as_ref().and_then(|i| serde_json::to_value(i).ok()).and_then(|v| v.get("hint").and_then(|h| h.as_str()).map(str::to_owned)),
            })
            .collect();
        self.update_entry(session, |e| e.commands = list).await;
    }

    /// Whether this host captures now: its instance names a store, its launch allows it and the
    /// Memory switch is on.
    pub fn capturing_now(&self) -> bool {
        self.memory_store.store.is_some() && crate::memory::capturing(self.memory, self.settings.lock().unwrap().get().switches.memory)
    }

    fn send_lock_of(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut all = self.send_locks.lock().unwrap();
        // Locks no one holds or waits on go (each sender takes its own handle while it sends).
        all.retain(|k, l| k == key || Arc::strong_count(l) > 1);
        all.entry(key.to_owned()).or_default().clone()
    }

    /// The session's send lock, waited for; `who` says who waits, in the log.
    pub async fn send_lock(&self, key: &str, who: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self.send_lock_of(key);
        match lock.clone().try_lock_owned() {
            Ok(g) => g,
            Err(_) => {
                eprintln!("memory: {who} waits: {key} is being sent");
                let g = lock.lock_owned().await;
                eprintln!("memory: {who} goes: {key}");
                g
            }
        }
    }

    /// The session's send lock if no one holds it.
    pub fn try_send_lock(&self, key: &str) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        self.send_lock_of(key).try_lock_owned().ok()
    }

    /// After a turn: the chat goes to this instance's memory store, by its agent's route:
    /// our harness's as this app's spool document; Codex's and Claude's own session file, the whole
    /// session it belongs to (whatever the store already holds is not sent again). In the background;
    /// a failure is logged.
    pub async fn capture_memory(self: &Arc<Self>, session: &SessionId) {
        if !self.capturing_now() {
            return;
        }
        let entry = self.sessions.read().await.iter().find(|e| &e.session_id == session).cloned();
        let Some(entry) = entry else { return };
        let me = self.clone();
        let sid = session.clone();
        if crate::memory_capture::is_pio_session(&entry.session_id.0) {
            tokio::spawn(async move {
                me.capture_pio_chat(&entry, false).await;
                me.send_name_if_waiting(&sid).await;
            });
            return;
        }
        let Some(def) = crate::agent::of_kind(entry.kind) else { return };
        tokio::spawn(async move {
            let mem = me.memory_store.clone();
            // Its route and label (`agents-declare-route-and-label`: as its entry declares them; off, from its shape).
            let out = match crate::memory::capture_of(true, def) {
                // Sent from this app's record of the chat (our built-in agent keeps no file of its own).
                Some(crate::agent::Capture::Record { .. }) => {
                    me.send_harness_chat(&entry).await;
                    me.send_name_if_waiting(&sid).await;
                    return;
                }
                Some(crate::agent::Capture::OwnFiles { label }) => match me.own_file(&entry).await {
                    Some(f) => {
                        let _held = me.send_lock(&crate::memory::lock_key_in(&me.registry.guard, label, &f), "the turn's send").await;
                        crate::memory::send_file(&mem, label, &f).await
                    }
                    None => Err("its own file was not found".into()),
                },
                None => return,
            };
            match out {
                Ok(a) => eprintln!("memory: {} → {}: {}", sid.0, crate::memory::store_name(mem.store.as_deref()), a.lines().next().unwrap_or("")),
                Err(e) => eprintln!("memory: {} not captured: {}", sid.0, e.lines().next().unwrap_or("")),
            }
            // A name that waited for the chat's first send goes now.
            me.send_name_if_waiting(&sid).await;
        });
    }

    /// A Claude or Codex chat's own file, by its entry (through Recent's index when that is where it is
    /// named); `None` until the agent has written it.
    async fn own_file(self: &Arc<Self>, entry: &SessionEntry) -> Option<std::path::PathBuf> {
        let (me, entry) = (self.clone(), entry.clone());
        tokio::task::spawn_blocking(move || me.own_file_now(&entry)).await.ok().flatten()
    }

    /// A Claude or Codex chat's own file now (blocking): the file of the session its agent goes on in, in the
    /// folder the chat ran in ([`Self::home_for`]); through Recent's index when that is where it is named.
    fn own_file_now(&self, entry: &SessionEntry) -> Option<std::path::PathBuf> {
        let (home, id, found) = self.own_record(entry)?;
        crate::agent::history_file(&self.registry.guard, entry.kind, &home, &id, found.as_ref())
    }

    /// The folder a chat ran in, the id its agent goes on in, and its Recent row when its own record is
    /// found through Recent's index (blocking).
    fn own_record(&self, entry: &SessionEntry) -> Option<(crate::agent::Home, String, Option<crate::machine::Found>)> {
        let def = crate::agent::of_kind(entry.kind)?;
        let h = def.history.as_ref()?;
        let id = entry.agent_session_id().0.to_string();
        let home = self.home_for(entry);
        let found = match (h.needs_index, def.sessions.as_ref()) {
            (true, Some(src)) => {
                let mut m = self.machine.lock().unwrap();
                m.refresh(false);
                m.get_in(&home, src.source, &id)
            }
            _ => None,
        };
        Some((home, id, found))
    }

    /// Whose session in the store a chat's name is for: a harness chat's store id, or a Claude or
    /// Codex chat's own file (the memory client reads its id from it). `Err` says why it can't go now.
    pub(crate) async fn name_for(self: &Arc<Self>, entry: &SessionEntry) -> Result<crate::memory::NameFor, String> {
        // Pioneer-owned (`pio_*`) sessions always live under their primary `pio_<uuid>` store ID
        // (unconditionally, so rolling back `uniform-memory-capture` never breaks renames or DT links).
        if crate::memory_capture::is_pio_session(&entry.session_id.0) {
            return Ok(crate::memory::NameFor::Session(entry.session_id.0.to_string()));
        }
        let def = crate::agent::of_kind(entry.kind).ok_or("its agent isn't known")?;
        match crate::memory::capture_of(true, def) {
            Some(crate::agent::Capture::Record { .. }) => Ok(crate::memory::NameFor::Session(crate::memory::store_id(&entry.agent.0, &entry.agent_session_id().0))),
            Some(crate::agent::Capture::OwnFiles { label }) => match self.own_file(entry).await {
                Some(path) => Ok(crate::memory::NameFor::File { host: label.to_owned(), path }),
                None => Err("never sent yet (its agent has written no file): the name goes with its first send".into()),
            },
            None => Err(match def.memory {
                crate::agent::MemoryRoute::NotYet(why) => format!("this agent's chats don't go to the memory: {why}"),
                crate::agent::MemoryRoute::Host { .. } => "this agent's chats don't go to the memory: its entry declares no route".into(),
            }),
        }
    }

    /// The chat's name, sent to the memory: the latest name it has when the send goes, one post
    /// with the name and no messages for its session. A send that fails, or a chat never sent yet, waits
    /// (Settings shows it) and is tried again with backoff, and after the chat's next send. An automatic
    /// name (a rename to nothing) sends nothing: the store keeps the last name given.
    pub async fn send_name(self: &Arc<Self>, session: &SessionId) {
        let sid = session.0.to_string();
        if !self.capturing_now() || self.memory_store.store.is_none() {
            return;
        }
        let _held = self.send_lock(&format!("name:{sid}"), "a rename").await;
        let entry = self.sessions.read().await.iter().find(|e| e.session_id == *session).cloned();
        let Some((entry, name)) = entry.and_then(|e| e.name.clone().map(|n| (e, n))) else {
            if self.names_pending.lock().unwrap().done(&sid) {
                let _ = self.to_page.send(self.settings_msg());
            }
            return;
        };
        let res = match self.name_for(&entry).await {
            Ok(t) => crate::memory::give_name(&self.memory_store, &t, &name).await,
            Err(e) if e.starts_with("this agent's chats don't go") => {
                eprintln!("memory: name of {sid} not sent: {e}");
                return;
            }
            Err(e) => Err((sid.clone(), e)),
        };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        let changed = {
            let mut p = self.names_pending.lock().unwrap();
            match &res {
                Ok(_) => p.done(&sid),
                Err((id, e)) => {
                    p.name_failed(&sid, if id.is_empty() { &sid } else { id }, &name, e.lines().next().unwrap_or(e), now, retry_base());
                    true
                }
            }
        };
        match &res {
            Ok(id) => eprintln!("memory: name of {id} → {}: \"{name}\", shown after the store's next save", crate::memory::store_name(self.memory_store.store.as_deref())),
            Err((id, e)) => eprintln!("memory: name of {id} not in yet, kept to try again: {}", e.lines().next().unwrap_or("")),
        }
        if changed {
            let _ = self.to_page.send(self.settings_msg());
        }
    }

    /// After a chat's send: a name that waited for it goes.
    async fn send_name_if_waiting(self: &Arc<Self>, session: &SessionId) {
        let waits = self.names_pending.lock().unwrap().items.iter().any(|p| p.session == session.0.as_ref());
        if waits {
            self.send_name(session).await;
        }
    }

    /// One of our harness's chats, sent; a failed send is kept pending and tried again with backoff,
    /// across restarts, until it is in.
    pub async fn send_harness_chat(self: &Arc<Self>, entry: &SessionEntry) {
        let sid = entry.session_id.0.to_string();
        let mem = self.memory_store.clone();
        // Its sub-agents (the explorer), each sent as a child of the chat with its own steps (each record read
        // one event at a time).
        let children: Vec<(String, String)> = entry
            .subagents
            .iter()
            .filter(|c| !self.transcripts.page(c.session_id.0.as_ref(), None, None, 1).0.is_empty())
            .map(|c| (c.session_id.0.to_string(), c.title.clone()))
            .collect();
        // A rewound chat goes as the conversation its agent goes on in.
        let store_sid = entry.agent_session_id().0.to_string();
        let _held = self.send_lock(&crate::memory::chat_lock_key(&crate::memory::store_id(&entry.agent.0, &store_sid)), "the turn's send").await;
        let res = crate::memory::send_chat(&mem, &self.state_dir, entry, &self.transcripts, &children).await;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        let changed = {
            let mut p = self.memory_pending.lock().unwrap();
            match &res {
                Ok(_) => p.done(&sid),
                Err(e) => {
                    let id = crate::memory::store_id(&entry.agent.0, &store_sid);
                    let file = crate::memory::spool_path(&self.state_dir, &id).display().to_string();
                    p.failed_for(&sid, &id, &file, &entry.agent.0, e.lines().next().unwrap_or(e), now, retry_base());
                    true
                }
            }
        };
        match res {
            Ok(a) => eprintln!("memory: {sid} → {}: {}", crate::memory::store_name(mem.store.as_deref()), a.lines().next().unwrap_or("")),
            Err(e) => eprintln!("memory: {sid} not in yet, kept to try again: {}", e.lines().next().unwrap_or("")),
        }
        if changed {
            let _ = self.to_page.send(self.settings_msg());
        }
    }

    /// The sweep, every ten minutes: asks every agent via memory's M1 (`dt behind` / `dt sync --pieces -`).
    /// If the client is missing or does not support M1, records honest `every_agent` / `last_sweep` / `caught_up`
    /// errors AND still runs `catchup_pio_sessions`.
    pub async fn memory_sweep(self: &Arc<Self>) {
        match crate::sweep::m1::takes(&self.memory_store).await {
            Ok(()) => self.memory_sweep_every().await,
            Err(why) => {
                let entries: Vec<SessionEntry> = self.sessions.read().await.clone();
                let now = crate::rfc3339(
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0),
                );
                eprintln!("memory: sweep unavailable (every-agent client check failed): {why}");
                *self.every_agent.lock().unwrap() = Some(why.clone());
                *self.last_sweep.lock().unwrap() = Some(wire::MemorySweep {
                    at: now.clone(),
                    ok: false,
                    sent: String::new(),
                    warning: why.clone(),
                    report: String::new(),
                });
                *self.caught_up.lock().unwrap() = Some(wire::MemoryCaughtUp {
                    at: now,
                    error: Some(why),
                    ..Default::default()
                });
                self.catchup_pio_sessions(&entries).await;
                let _ = self.to_page.send(self.settings_msg());
            }
        }
    }

    /// The sweep asking every agent (`memory-sweep-every-agent`, `crate::sweep`): each agent asked which conversations
    /// it has, in every folder in use, through the guard; one list to memory's client, which answers what the store
    /// lacks; that sent with `dt sync`, each session under its lock key as before; then the client asked again for the
    /// after-switch check. No agent is named and nothing is split by kind.
    async fn memory_sweep_every(self: &Arc<Self>) {
        let mem = self.memory_store.clone();
        let entries: Vec<SessionEntry> = self.sessions.read().await.clone();
        let pio_owned = crate::memory_capture::pio_owned_external_ids(&entries);
        let flags = self.dev_flags_snapshot();
        let labels = crate::sweep::spool_labels(&mem, &flags, &entries).await;
        let (g, folders, state_dir) = (self.registry.guard.clone(), self.agent_folders.clone(), self.state_dir.clone());
        let entries_for_ask = entries.clone();
        let asked = tokio::task::spawn_blocking(move || crate::sweep::ask_every_agent(&g, &flags, &folders, &state_dir, &entries_for_ask, &labels)).await.unwrap_or_default();
        let now = || crate::rfc3339(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0));
        let answer = crate::sweep::m1::behind(&mem, &asked.conversations).await;
        let mut sw = crate::sweep::sweep_of(now(), &answer);
        eprintln!("memory: sweep (every agent: {} conversations) → {}: {}{}", asked.conversations.len(), crate::memory::store_name(mem.store.as_deref()), if sw.ok { "ran" } else { "failed" },
            if sw.warning.is_empty() { String::new() } else { format!("; {}", sw.warning) });
        for f in &asked.faulty {
            eprintln!("memory: the sweep left out {f}; asked again next time");
        }
        let (pieces, given) = answer.map(|b| (b.pieces, b.given)).unwrap_or_default();
        let guard = self.registry.guard.clone();
        // Layer B post-expansion dedup: skip any piece expanded from a directory root (e.g. projects/)
        // that belongs to a `pio_*` session (its transcript, sub-agents, or tool-results).
        let pieces: Vec<_> = pieces
            .into_iter()
            .filter(|p| !crate::memory_capture::piece_owned_by_pio(p, &crate::sweep::key_of(&asked, &guard, p), &pio_owned))
            .collect();
        sw.sent = self.send_swept(&mem, pieces, |p| crate::sweep::key_of(&asked, &guard, p), &given).await;
        self.catchup_pio_sessions(&entries).await;
        *self.last_sweep.lock().unwrap() = Some(sw);
        let after = crate::sweep::m1::behind(&mem, &asked.conversations).await.map(|mut b| {
            if !pio_owned.is_empty() {
                b.pieces.retain(|p| !crate::memory_capture::piece_owned_by_pio(p, &crate::sweep::key_of(&asked, &guard, p), &pio_owned));
            }
            b
        });
        let c = crate::sweep::caught_up_of(now(), after);
        eprintln!("memory: in the store up to its end: {} of {} pieces; {} not{}", c.caught_up, c.pieces, c.behind.len(),
            c.error.as_ref().map(|e| format!("; could not run: {e}")).unwrap_or_default());
        *self.caught_up.lock().unwrap() = Some(c);
        *self.every_agent.lock().unwrap() = Some(crate::sweep::on_words(&asked.faulty));
        let _ = self.to_page.send(self.settings_msg());
        if !asked.faulty.is_empty() {
            let _ = self.to_page.send(self.registry_msg().await);
        }
    }

    /// The sweep's pieces sent by memory's M1 (`dt sync --pieces -`), one session a call, holding each session's lock.
    async fn send_swept(
        self: &Arc<Self>,
        mem: &crate::memory::Memory,
        pieces: Vec<crate::memory::SweepPiece>,
        key_of: impl Fn(&crate::memory::SweepPiece) -> String,
        given: &std::collections::HashMap<String, serde_json::Value>,
    ) -> String {
        // By session, in the order listed.
        let mut groups: Vec<(String, Vec<crate::memory::SweepPiece>)> = Vec::new();
        for p in pieces {
            let k = key_of(&p);
            match groups.iter_mut().find(|(g, _)| *g == k) {
                Some((_, v)) => v.push(p),
                None => groups.push((k, vec![p])),
            }
        }
        let mut outcomes: std::collections::BTreeMap<String, u32> = Default::default();
        // Memory's M1: `dt sync --pieces -`'s outcomes counted.
        fn tally_m1(outcomes: &mut std::collections::BTreeMap<String, u32>, res: Result<crate::sweep::m1::Synced, String>, n: usize) {
            match res {
                Ok(s) => {
                    for (k, v) in s.done {
                        *outcomes.entry(k).or_default() += v as u32;
                    }
                }
                Err(e) => *outcomes.entry(format!("failed ({})", e.lines().next().unwrap_or(""))).or_default() += n as u32,
            }
        }
        let mut busy = Vec::new();
        let mut rest = groups.into_iter().peekable();
        while rest.peek().is_some() {
            let mut held = Vec::new();
            let mut batch = Vec::new();
            let mut sessions = 0;
            while sessions < 1 {
                let Some((k, ps)) = rest.next() else { break };
                match self.try_send_lock(&k) {
                    Some(g) => {
                        eprintln!("memory: the sweep sends {k} ({} piece{})", ps.len(), if ps.len() == 1 { "" } else { "s" });
                        held.push(g);
                        batch.extend(ps);
                        sessions += 1;
                    }
                    None => busy.push((k, ps)),
                }
            }
            if !batch.is_empty() {
                tally_m1(&mut outcomes, crate::sweep::m1::sync(mem, given, &batch).await, batch.len());
            }
            drop(held);
        }
        // Sessions a turn was sending: after it.
        for (k, ps) in busy {
            let _g = self.send_lock(&k, "the sweep").await;
            eprintln!("memory: the sweep sends {k} ({} piece{})", ps.len(), if ps.len() == 1 { "" } else { "s" });
            tally_m1(&mut outcomes, crate::sweep::m1::sync(mem, given, &ps).await, ps.len());
        }
        let sent = outcomes.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", ");
        if !sent.is_empty() {
            eprintln!("memory: the sweep sent: {sent}");
        }
        sent
    }

    /// Every harness chat's rows (and its explorers'), as the after-switch check reads them.
    pub async fn harness_chat_rows(&self) -> Vec<crate::memory::ChatRows> {
        let entries: Vec<SessionEntry> = self.sessions.read().await.clone();
        crate::memory::harness_chat_rows_with_roles(&self.state_dir, &self.transcripts, &entries, true, self.memory_store.structured_roles)
    }

    /// A pending send whose chat isn't listed: its spool document, sent again as it was written.
    async fn send_pending_file(self: &Arc<Self>, sid: &str) {
        let file = self.memory_pending.lock().unwrap().items.iter().find(|p| p.session == sid).map(|p| p.file.clone());
        let Some(file) = file.filter(|f| std::path::Path::new(f).is_file()) else {
            self.memory_pending.lock().unwrap().done(sid);
            let _ = self.to_page.send(self.settings_msg());
            return;
        };
        let (id, agent) = self.memory_pending.lock().unwrap().items.iter().find(|p| p.session == sid).map(|p| (p.id.clone(), p.agent.clone())).unwrap_or_default();
        let _held = self.send_lock(&crate::memory::chat_lock_key(&id), "a waiting send").await;
        let res = crate::memory::send_spool(&self.memory_store, std::path::Path::new(&file), &agent).await;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        {
            let mut p = self.memory_pending.lock().unwrap();
            match &res {
                Ok(_) => {
                    p.done(sid);
                }
                Err(e) => {
                    let id = p.items.iter().find(|x| x.session == sid).map(|x| x.id.clone()).unwrap_or_default();
                    p.failed(sid, &id, &file, e.lines().next().unwrap_or(e), now, retry_base());
                }
            }
        }
        match res {
            Ok(a) => eprintln!("memory: {sid} (pending) → {}: {}", crate::memory::store_name(self.memory_store.store.as_deref()), a.lines().next().unwrap_or("")),
            Err(e) => eprintln!("memory: {sid} (pending) not in yet: {}", e.lines().next().unwrap_or("")),
        }
        let _ = self.to_page.send(self.settings_msg());
    }

    /// Flush all pending memory sends and chat names immediately (used by Settings › Memory "Run memory now").
    pub async fn flush_pending_memory(self: &Arc<Self>) {
        if !self.capturing_now() {
            return;
        }
        let names: Vec<String> = self
            .names_pending
            .lock()
            .unwrap()
            .items
            .iter()
            .map(|p| p.session.clone())
            .collect();
        for sid in names {
            self.send_name(&SessionId::new(sid)).await;
        }
        let pending: Vec<(String, bool)> = self
            .memory_pending
            .lock()
            .unwrap()
            .items
            .iter()
            .map(|p| (p.session.clone(), p.live_capture))
            .collect();
        for (sid, is_live_pending) in pending {
            let entry = self
                .sessions
                .read()
                .await
                .iter()
                .find(|e| e.session_id.0.as_ref() == sid)
                .cloned();
            match entry {
                Some(e) if crate::memory_capture::is_pio_session(&e.session_id.0) => {
                    let flush_eof = self.is_pio_quiescent(&e);
                    self.capture_pio_chat(&e, flush_eof).await;
                }
                Some(e) => self.send_harness_chat(&e).await,
                None if crate::memory_capture::is_pio_session(&sid) || is_live_pending => {
                    self.retry_orphan_pio(&sid).await;
                }
                None => self.send_pending_file(&sid).await,
            }
        }
    }

    /// Read Datalake's `settings-key` directly at call time (never cached on disk, never logged).
    pub(crate) fn datalake_settings_key(&self) -> Option<crate::memory::DatalakeSecret> {
        crate::memory::read_datalake_settings_key(
            self.memory_store.datalake_settings_key_file.as_deref(),
            Some(&self.data_dir),
            Some(&self.hosts_home),
        )
    }

    /// Probe configured Memory Service `GET {store}/health` (single-flight) and broadcast updated
    /// `Settings` to connected pages whenever the health summary changes.
    pub async fn probe_memory_health(self: &Arc<Self>) {
        let Some(store) = self.memory_store.store.clone() else {
            return;
        };
        let Some(_permit) = self.memory_health.try_begin_probe() else {
            if self.memory_health.check_staleness_changed(true) {
                let _ = self.to_page.send(self.settings_msg());
            }
            return;
        };
        let outcome = crate::memory::fetch_service_health(&store).await;
        if self.memory_health.record_probe(outcome) {
            let _ = self.to_page.send(self.settings_msg());
        }
    }

    /// Execute an on-demand Settings › Memory action strictly against this instance's capture store
    /// (`self.memory_store.store`), never `PIONEER_CHAT_VIEWER_STORE`.
    pub async fn handle_memory_action(
        self: &Arc<Self>,
        action: wire::MemoryAction,
    ) -> Result<wire::MemoryActionResult, String> {
        let Some(store) = self.memory_store.store.clone() else {
            return Err("Memory store is not configured on this instance.".into());
        };
        let res = match action {
            wire::MemoryAction::Status => crate::memory::fetch_pass_status(&store).await,
            wire::MemoryAction::RunPass => {
                if !self.capturing_now() {
                    return Err("Memory capture is paused or disabled on this instance.".into());
                }
                self.flush_pending_memory().await;
                self.memory_sweep().await;
                crate::memory::trigger_pass(&store).await
            }
            wire::MemoryAction::RunCleanup => {
                if !self.capturing_now() {
                    return Err("Memory capture is paused or disabled on this instance.".into());
                }
                crate::memory_backup::invalidate_storage_health_cache(self);
                let secret = self.datalake_settings_key();
                crate::memory::trigger_cleanup_with_auth(&store, secret.as_ref()).await
            }
        };
        self.probe_memory_health().await;
        res
    }

    /// Codex's and Claude's own sessions in the recent folders (`session/list`), added to the rail as
    /// not running; opening one shows its history once it is loaded with the agent's own `session/load`.
    pub async fn import_outside_sessions(&self) {
        let folders = self.recent_folders.read().await.clone();
        let reg = self.registry_now();
        // With `recent-standard-list-first` on (group 3): every agent whose report says it loads a chat (`brings_in`).
        let g = &self.registry.guard;
        for spec in reg.specs.iter().filter(|s| crate::agent::brings_in_here(g, s.def()) && s.entry.availability == wire::Availability::Ready) {
            let spec = &self.on_its_folder(spec);
            for folder in &folders {
                match crate::agents::list_sessions(spec, folder).await {
                    Ok(list) => {
                        let mut added = 0;
                        let mut all = self.sessions.write().await;
                        for info in list {
                            if all.iter().any(|e| e.owns(info.session_id.0.as_ref())) {
                                continue;
                            }
                            all.push(SessionEntry {
                                session_id: info.session_id.clone(),
                                agent: spec.entry.id.clone(),
                                kind: spec.entry.kind,
                                folder: folder.clone(),
                                title: info.title.clone(),
                                state: SessionState::Closed,
                                updated_at: info.updated_at.clone().unwrap_or_default(),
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
                                parent: None, tasks: vec![], agent_session: None, branches: vec![], icon: None, keep_running: false, chosen: Default::default(), commands_ref: None, options_ref: None, held: None, runtime_posture: None,
                                // Listed by its agent on the folder it runs on now.
                                ran_in: self.ran_in_now(&spec.entry.id),
                            });
                            added += 1;
                        }
                        all.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                        crate::fork::place(&mut all);
                        if added > 0 {
                            self.mark_dirty();
                            self.publish_sessions(&all);
                        }
                        drop(all);
                        eprintln!("sessions: {} lists {added} new session(s) in {}", spec.entry.label, folder.display);
                    }
                    Err(e) => eprintln!("sessions: {} could not list {}: {}", spec.entry.label, folder.display, e.0),
                }
            }
        }
    }

    /// Where a chat runs now: running here, its one start going on, held by another app (as last
    /// probed), or not running.
    pub async fn run_state(&self, session: &SessionId) -> RunState {
        if self.connections.read().await.contains_key(session) {
            return RunState::Running;
        }
        if self.opening.lock().unwrap().contains_key(session.0.as_ref()) {
            return RunState::Starting;
        }
        match self.sessions.read().await.iter().find(|e| &e.session_id == session).and_then(|e| e.elsewhere.clone()) {
            Some(app) => RunState::Elsewhere(app),
            None => RunState::NotRunning,
        }
    }

    /// Make sure a session's agent is running (a session exists once): a chat not running here is
    /// started once, whoever asks; everyone else asking meanwhile waits for that start and shares its outcome.
    /// A chat another app holds is never opened.
    pub async fn ensure_running(self: &Arc<Self>, session: &SessionId) -> Result<(), String> {
        // A swap in progress (a rewind) is waited for, then looked at again.
        for _ in 0..3 {
            if self.connections.read().await.contains_key(session) {
                return Ok(());
            }
            let (start, mine) = {
                let mut all = self.opening.lock().unwrap();
                match all.get(session.0.as_ref()) {
                    Some(s) => (s.clone(), false),
                    None => {
                        let (me, sid) = (self.clone(), session.clone());
                        // Its own task: a start is never cut short because whoever asked went away.
                        let task = tokio::spawn(async move {
                            let r = me.start_existing(&sid).await;
                            me.opening.lock().unwrap().remove(sid.0.as_ref());
                            me.start_outcome(&sid, &r);
                            r.map_err(|e| e.words)
                        });
                        let s: Opening = futures::FutureExt::shared(futures::FutureExt::boxed(async move { task.await.unwrap_or_else(|e| Err(e.to_string())) }));
                        all.insert(session.0.to_string(), s.clone());
                        (s, true)
                    }
                }
            };
            if !mine {
                eprintln!("sessions: {} is starting already: waiting for that start", session.0);
            }
            let r = start.await;
            if mine || r.is_err() || self.connections.read().await.contains_key(session) {
                return r;
            }
        }
        Err("it is being started elsewhere in this Gateway".into())
    }

    /// A start nobody asked for just now (mail, a retry round): never sooner than its backoff after a
    /// failed one. `Err` says why it waits or failed.
    pub async fn ensure_running_auto(self: &Arc<Self>, session: &SessionId) -> Result<(), String> {
        if !self.connections.read().await.contains_key(session) {
            if let Some(f) = self.start_failed.lock().unwrap().get(session.0.as_ref()).filter(|f| f.gone || std::time::Instant::now() < f.next) {
                return Err(f.why.clone());
            }
        }
        // A failed start says what the Gateway does about it (a gone session: not tried again on its own).
        self.ensure_running(session).await.map_err(|e| self.start_failed.lock().unwrap().get(session.0.as_ref()).map(|f| f.why.clone()).unwrap_or(e))
    }

    /// Whether a start of its own may try `chat` now (no failed start, or its backoff is over; never a chat whose
    /// agent says its session does not exist).
    pub fn start_due(&self, chat: &str) -> bool {
        self.start_failed.lock().unwrap().get(chat).is_none_or(|f| !f.gone && std::time::Instant::now() >= f.next)
    }

    /// The person asked for the chat (a message, Start, opening it): a failed start is tried again at once.
    /// A chat whose agent says its session does not exist stays so: the person's start tries it anyway
    /// (`ensure_running` never waits on a failed start), and only a start that succeeds clears it, so a refused one
    /// does not set the Gateway's own starts going again.
    pub fn start_asked(&self, chat: &str) {
        let mut all = self.start_failed.lock().unwrap();
        if all.get(chat).is_some_and(|f| !f.gone) {
            all.remove(chat);
        }
    }

    fn start_outcome(&self, session: &SessionId, r: &Result<(), StartErr>) {
        let mut all = self.start_failed.lock().unwrap();
        match r {
            Ok(()) => {
                all.remove(session.0.as_ref());
            }
            Err(e) => {
                let words = error_words(&e.words);
                let next = start_failed_next(all.get(session.0.as_ref()), &words, e.refused);
                if next.gone {
                    eprintln!("sessions: {} could not start ({words}): its agent says the session does not exist; no start of the Gateway's own tries it again, only one asked for", session.0);
                } else {
                    eprintln!("sessions: {} could not start ({words}); a start of its own tries again in {} s at the soonest", session.0, start_backoff(next.tries).as_secs());
                }
                all.insert(session.0.to_string(), next);
            }
        }
    }

    /// Hold a chat's start while its agent is swapped (a rewind): every start waits for it. `None` when a
    /// start is going on already.
    fn hold_opening(&self, session: &SessionId) -> Option<tokio::sync::oneshot::Sender<Result<(), String>>> {
        let mut all = self.opening.lock().unwrap();
        if all.contains_key(session.0.as_ref()) {
            return None;
        }
        let (tx, rx) = tokio::sync::oneshot::channel::<Result<(), String>>();
        let s: Opening = futures::FutureExt::shared(futures::FutureExt::boxed(async move { rx.await.unwrap_or_else(|_| Err("its start was dropped".into())) }));
        all.insert(session.0.to_string(), s);
        Some(tx)
    }

    fn release_opening(&self, session: &SessionId, held: tokio::sync::oneshot::Sender<Result<(), String>>, r: Result<(), String>) {
        self.opening.lock().unwrap().remove(session.0.as_ref());
        let _ = held.send(r);
    }

    /// The one start of a chat that is not running here: a chat whose record the Gateway holds is resumed
    /// (`session/resume`, nothing sent back), else loaded once (`session/load`), in its folder. A chat never
    /// spoken in has nothing to reopen: it starts a new session in its folder, which it goes on in.
    async fn start_existing(self: &Arc<Self>, session: &SessionId) -> Result<(), StartErr> {
        if self.connections.read().await.contains_key(session) {
            return Ok(());
        }
        // A fresh look at what runs elsewhere: never a second agent on a live conversation.
        let kind = self.sessions.read().await.iter().find(|e| &e.session_id == session).map(|e| e.kind);
        // (Agents whose conversations other programs run: their entry can bring one in and probe for it.)
        let g = &self.registry.guard;
        if kind.and_then(crate::agent::of_kind).is_some_and(|d| d.elsewhere.is_some() && crate::agent::brings_in_here(g, d)) {
            self.mark_elsewhere().await;
        }
        let entry = self.sessions.read().await.iter().find(|e| &e.session_id == session).cloned().ok_or("no such session")?;
        if let Some(app) = &entry.elsewhere {
            return Err(crate::machine::open_elsewhere_note(app).into());
        }
        let (spec, ran_in_used) = self.spec_for_chat(&entry)?;
        // What was said elsewhere since it last ran here goes into the transcript first, so the
        // agent's replay is not needed.
        self.sync_mirror(session, true).await;
        // A chat never spoken in (the Gateway's own record: no turn ended, nothing after the person's first
        // message): its agent may keep nothing to reopen (Codex writes a thread only at its first message), so it
        // starts a new session in the chat's folder, which the chat goes on in under its own id (`agent_session`, as
        // a rewound chat does): its id, title, mailbox and kept settings stay; the kept settings are set back as on
        // any reopen. The same for every agent.
        let anew = {
            let (me, id) = (self.clone(), session.0.to_string());
            tokio::task::spawn_blocking(move || me.transcripts.never_answered(&id)).await.unwrap_or(false)
        };
        // The record's events by identity, read now (one pass) so the agent's first event doesn't wait on it.
        {
            let me = self.clone();
            let ids: Vec<String> = std::iter::once(session.0.to_string()).collect();
            let _ = tokio::task::spawn_blocking(move || {
                for id in ids {
                    me.transcripts.learn(&id);
                }
            })
            .await;
        }
        // Opening is not new work: the session keeps its place in the list.
        self.update_entry(session, |e| e.state = SessionState::Starting).await;
        // A rewound or Pioneer-owned chat goes on in its agent's session of another id; so does one opened anew.
        let alias = (anew || entry.agent_session.is_some()).then(|| crate::agents::Alias { chat: session.clone(), rewind: None, is_new: false });
        let open = if anew { crate::agents::Open::New } else { crate::agents::Open::Load(entry.agent_session_id().clone()) };
        if anew {
            eprintln!("sessions: {} starts ({}): never spoken in, so a new session in its folder", session.0, entry.agent.0);
        } else {
            eprintln!("sessions: {} starts ({})", session.0, entry.agent.0);
        }
        let (conn, fresh) = match AgentConnection::start(&spec, &entry.folder, self.clone(), open, alias).await {
            Ok(x) => x,
            Err(e) => {
                // It did not start: back to "shut down" (it stayed "starting" before), nothing of it running.
                self.closed(session).await;
                return Err(StartErr { words: e.0, refused: e.1 });
            }
        };
        self.record_live_posture(session, conn.sandbox_active, conn.effective_posture);
        self.connections.write().await.insert(session.clone(), conn);
        self.idle_touch(session.0.as_ref());
        self.mirror_running_here(session, true);
        let ran_in = if anew { ran_in_used } else { None };
        self.update_entry(session, |e| {
            e.state = SessionState::Idle;
            if anew {
                e.agent_session = Some(fresh.agent_session_id().clone());
                // Its new session is in the folder its agent runs on now.
                if ran_in.is_some() {
                    e.ran_in = ran_in.clone();
                }
            }
            if fresh.modes.is_some() {
                e.modes = fresh.modes.clone();
            }
            if fresh.config_options.is_some() {
                e.config_options = fresh.config_options.clone();
            }
            // What its agent's initialize said it takes (turns 46, 47). Every start of an existing
            // chat comes here (Start, a prompt, a bring-in, a restored or shut-down chat), so one brought
            // in, from before those turns, or reopened keeps steering and its prompt capabilities.
            e.steering = fresh.steering;
            e.prompt_caps = fresh.prompt_caps.clone();
        })
        .await;
        if anew && crate::memory_capture::is_pio_session(session.0.as_ref()) {
            self.flush_sessions_now().await;
        }
        Ok(())
    }

    /// A chat no agent holds here any more: shut down, its sub-agents not working, every background
    /// command it had stopped and no longer followed. Its record's identities are let go (read again when it
    /// next opens).
    async fn closed(&self, session: &SessionId) {
        self.clear_live_posture(session);
        let mut notes = Vec::new();
        let mut subs = Vec::new();
        self.update_entry(session, |e| {
            e.state = SessionState::Closed;
            for c in e.subagents.iter_mut() {
                subs.push(c.session_id.0.to_string());
                if c.state == "running" {
                    c.state = "idle".into();
                }
            }
            notes = unfollow(e);
        })
        .await;
        for n in notes {
            self.forward_note(n);
        }
        self.transcripts.forget(session.0.as_ref());
        for s in subs {
            self.transcripts.forget(&s);
        }
        // Any mid-turn steer still marked in flight on a dropped or shut-down connection will
        // never get an adapter RPC reply: restore it to queued (and its mail ledger back to
        // "queued") immediately so nothing stalls.
        self.restore_inflight_steers(session.0.as_ref());
    }

    /// A chat's agent connection ended: if it is the one the chat holds, the chat is no longer running
    /// here. One shut down, replaced or still starting is left to whoever did that.
    pub async fn agent_ended(&self, session: &SessionId, opening: u32) {
        let ours = {
            let mut all = self.connections.write().await;
            match all.get(session) {
                Some(c) if c.opening == opening => {
                    all.remove(session);
                    true
                }
                _ => false,
            }
        };
        if !ours {
            return;
        }
        eprintln!("sessions: {} is no longer running: its agent's connection ended", session.0);
        let was_running = self.running.lock().unwrap().remove(session.0.as_ref());
        self.cancel_host_exec_gates(session);
        self.clear_open_gates_for_session(session);
        if was_running {
            let _ = self.to_page.send(HostToPage::Turn(wire::TurnNote { session_id: session.0.to_string(), running: false, stop_reason: None, error: Some("its agent stopped".into()), held: false }));
        }
        self.mirror_running_here(session, false);
        self.build_queue.revoke_session(session.0.as_ref());
        {
            let gov = Arc::clone(&self.governance);
            let sid = session.0.to_string();
            tokio::task::spawn_blocking(move || gov.stop_scopes_for_session(&sid));
        }
        self.closed(session).await;
    }

    /// Take finished sub-agents of a session off the rail. Running ones stay; history is untouched.
    pub async fn dismiss_subagents(&self, session: &str, children: &[String]) {
        let mut list = self.sessions.write().await;
        let Some(e) = list.iter_mut().find(|s| s.session_id.0.as_ref() == session) else { return };
        let mut kept = self.dismissed.lock().unwrap();
        let set = kept.entry(session.to_owned()).or_default();
        for c in e.subagents.iter_mut() {
            if c.state != "running" && children.iter().any(|x| c.is(x)) {
                c.dismissed = true;
                set.insert(c.session_id.0.to_string());
            }
        }
        // Finished background commands go with them; kept in the entry itself.
        for t in e.tasks.iter_mut() {
            if !t.running() && children.iter().any(|x| *x == t.id) {
                t.dismissed = true;
            }
        }
        let _ = std::fs::write(self.state_dir.join("dismissed.json"), serde_json::to_string_pretty(&*kept).unwrap_or_default());
        drop(kept);
        self.publish_sessions(&list);
        drop(list);
    }

    /// Remember an agent's modes from a session it opened.
    pub fn learn_modes(
        &self,
        agent: &AgentId,
        modes: Option<&agent_client_protocol_schema::v1::SessionModeState>,
        options: Option<&[agent_client_protocol_schema::v1::SessionConfigOption]>,
    ) {
        let list: Vec<wire::ModeInfo> = match options.and_then(crate::agents::mode_option) {
            Some(o) => crate::agents::choices(o)
                .into_iter()
                .map(|(id, name, description)| wire::ModeInfo { id, name, description })
                .collect(),
            None => modes
                .map(|m| {
                    m.available_modes
                        .iter()
                        .map(|x| wire::ModeInfo { id: x.id.0.to_string(), name: x.name.clone(), description: x.description.clone() })
                        .collect()
                })
                .unwrap_or_default(),
        };
        if self.registry.get(agent).is_some_and(|s| s.def().learns_options) {
            if let Some(o) = options {
                self.learn_options(agent, o);
            }
        }
        // An agent whose modes are known before a chat (its entry's) doesn't learn them.
        if list.is_empty() || self.registry.get(agent).is_some_and(|s| !crate::agent::modes_of(&self.registry.guard, s.def()).is_empty()) {
            return;
        }
        let mut all = self.agent_modes.lock().unwrap();
        if all.get(agent) == Some(&list) {
            return;
        }
        all.insert(agent.clone(), list);
        let _ = std::fs::write(self.state_dir.join("agent-modes.json"), serde_json::to_string_pretty(&*all).unwrap_or_default());
    }

    /// An agent's start was answered "Authentication required" (`true`), or one of its starts succeeded
    /// (`false`): the pages are told when that changes what they show. It is what the agent answered over ACP (step 7),
    /// told to the guard (`SlotGuard::heard`), with `methods`, the sign-in methods its `initialize` named; a prompt's
    /// answer (`at_prompt`: "Authentication required", or answered) counts too.
    pub async fn signed_in_at_start(&self, agent: &AgentId, needs: bool, methods: Vec<String>, at_prompt: bool) {
        let g = &self.registry.guard;
        let changed = match self.registry.get(agent).map(|s| s.def()) {
            Some(def) => g.heard(def, !needs, methods),
            None => return,
        };
        if changed {
            let (what, why) = if at_prompt { ("a message", "a message was answered Authentication required") } else { ("a start", "its start was answered Authentication required") };
            eprintln!("agents: {} {}", agent.0, if needs { format!("needs sign-in ({why})") } else { format!("signed in ({what} succeeded)") });
            let _ = self.to_page.send(self.registry_msg().await);
        }
    }

    /// Ask each outside agent for its past conversations over ACP (`session/list`), for Recent (`agent-acp-first`, step
    /// 8): at the Gateway's start (`start`), and while Recent is read, each agent at most once a minute
    /// (`agent::acp::EVERY`). Off: nothing is asked, nothing started. Process cost: one short start of each installed
    /// outside agent due, all at once, each stopped as soon as it has answered (`agent::acp`, at most 30 s); no
    /// session is opened and no prompt is sent. Our harness is not started for it. What each answered is kept by the
    /// guard ([`SlotGuard::listed`](crate::agent::SlotGuard::listed)); Recent reads it at its next refresh.
    pub async fn ask_acp_lists(self: &Arc<Self>, start: bool) {
        let g = self.registry.guard.clone();
        let scratch = self.state_dir.join("acp-list");
        let specs: Vec<crate::registry::AgentSpec> = self
            .registry
            .specs
            .iter()
            .filter(|s| s.def().own.is_some() && s.entry.availability.install_words().is_none() && g.list_due(s.def(), start))
            .map(|s| self.on_its_folder(s))
            .collect();
        if specs.is_empty() {
            return;
        }
        let g2 = g.clone();
        let changed = tokio::task::spawn_blocking(move || {
            std::thread::scope(|t| {
                let jobs: Vec<_> = specs.iter().map(|s| t.spawn(|| (s.def(), crate::agent::acp::list(&s.argv, &s.env, &scratch)))).collect();
                let mut changed = false;
                for (def, answer) in jobs.into_iter().filter_map(|j| j.join().ok()) {
                    match &answer {
                        Ok(Some(l)) => eprintln!("sessions: {} lists {} conversation(s) over ACP{}", def.id, l.rows.len(), if l.loads { "" } else { " (it can't load one)" }),
                        Ok(None) => eprintln!("sessions: {} doesn't offer session/list; its file reader lists its conversations", def.id),
                        Err(e) => eprintln!("sessions: {} could not list over ACP: {e}", def.id),
                    }
                    changed |= g2.listed(def, answer);
                }
                changed
            })
        })
        .await
        .unwrap_or(false);
        if changed {
            eprintln!("sessions: Recent reads what the agents list over ACP");
            // Settings › Agents says where Recent's rows come from (`AgentFolder::acp_lists`): the pages hear it now.
            let _ = self.to_page.send(self.registry_msg().await);
        }
    }

    /// Ask each outside agent over ACP whether it is signed in, before any chat (the design rule,
    /// At the Gateway's start and on "Check agent harness". Process cost: one short start of each agent that declares how it signs in (`signs_in`) and is
    /// installed, all at once, each stopped as soon as it answers (`agent::ask`, at most 30 s); never a prompt. Our
    /// harness, with nothing to sign in to, is not started. An agent that can't tell stays unsaid. The pages are told.
    pub async fn ask_sign_ins(self: &Arc<Self>) {
        let scratch = self.state_dir.join("signin-ask");
        // Always probe normally first WITHOUT any previously latched `retry_env` so desktop
        // keyring users never have fallback env vars injected.
        let specs: Vec<crate::registry::AgentSpec> = self
            .registry_now()
            .specs
            .iter()
            .filter(|s| s.def().signs_in.is_some() && s.entry.availability.install_words().is_none())
            .map(|s| self.on_its_folder_with_auth_retry(s, false))
            .collect();
        let asked = tokio::task::spawn_blocking(move || {
            std::thread::scope(|t| {
                let jobs: Vec<_> = specs
                    .iter()
                    .map(|s| {
                        t.spawn(|| {
                            let def = s.def();
                            let proto = crate::acp_core::AcpProtocol::parse(def.acp_protocol);
                            let steer = def.steer_route == crate::agent::SteerRoute::Prompt
                                && matches!(def.steering, agent_slots::Offered::Yes(_));
                            let sys_meta = match def.instruction_route {
                                crate::agent::InstructionRoute::Meta(k) => Some(k),
                                _ => None,
                            };
                            let hand_env = def.own.and_then(|o| match o.hand {
                                agent_slots::own::Hand::Env(v) => Some(v),
                                _ => None,
                            });
                            let (result, latched_retry) = probe_sign_in_with_retry(
                                def,
                                &s.env,
                                |k| std::env::var_os(k).is_some(),
                                |env, sleep_before_plain_retry| {
                                    if sleep_before_plain_retry {
                                        std::thread::sleep(std::time::Duration::from_secs(1));
                                    }
                                    crate::agent::ask::ask_with(
                                        &s.argv,
                                        env,
                                        &scratch,
                                        proto,
                                        steer,
                                        def.subagent_tool.is_some(),
                                        sys_meta,
                                        hand_env,
                                    )
                                },
                            );
                            (def, result, latched_retry)
                        })
                    })
                    .collect();
                jobs.into_iter().filter_map(|j| j.join().ok()).collect::<Vec<_>>()
            })
        })
        .await
        .unwrap_or_default();
        let live_agents: std::collections::HashSet<String> = {
            let live_ids: std::collections::HashSet<SessionId> = self.connections.read().await.keys().cloned().collect();
            let sess = self.sessions.read().await;
            sess.iter()
                .filter(|e| live_ids.contains(&e.session_id))
                .map(|e| e.agent.0.clone())
                .collect()
        };
        let mut changed = false;
        for (def, a, latched_retry) in asked {
            {
                let mut active = self.auth_retry_active.lock().unwrap();
                if latched_retry {
                    active.insert(def.id);
                    eprintln!("agents: {} signed in with [auth].retry_env fallback; latched for launches", def.id);
                } else {
                    active.remove(def.id);
                }
            }
            let detail_suffix = a
                .detail
                .as_deref()
                .map(|d| format!(" ({d})"))
                .unwrap_or_default();
            eprintln!(
                "agents: {} asked its sign-in over ACP ({}): {:?}{}{}",
                def.id,
                a.by,
                a.answer,
                detail_suffix,
                if a.methods.is_empty() { String::new() } else { format!(", it offers {}", a.methods.join(", ")) }
            );
            if let Some(caps) = a.capabilities {
                changed |= self.record_capabilities(def.id, caps);
            }
            match a.answer {
                crate::agent::ask::Answer::SignedIn => changed |= self.registry.guard.heard(def, true, a.methods),
                crate::agent::ask::Answer::SignedOut => {
                    if live_agents.contains(def.id) {
                        eprintln!("agents: {} already has a live session open; ignoring startup SignedOut", def.id);
                    } else {
                        changed |= self.registry.guard.heard(def, false, a.methods);
                    }
                }
                crate::agent::ask::Answer::CantTell => {}
            }
        }
        if changed {
            let _ = self.to_page.send(self.registry_msg().await);
        }
    }

    /// Persist observed live ACP capabilities into `<state>/agent-capabilities.json`.
    pub fn record_capabilities(&self, agent_id: &str, caps: wire::ObservedCapabilities) -> bool {
        self.capabilities.lock().unwrap().record(agent_id, caps)
    }

    /// Remember an outside agent's models and efforts from a chat's options (for Settings' defaults).
    pub fn learn_options(&self, agent: &AgentId, options: &[agent_client_protocol_schema::v1::SessionConfigOption]) {
        use agent_client_protocol_schema::v1::SessionConfigOptionCategory as C;
        let pick = |cat: C| -> Vec<wire::ModeInfo> {
            options
                .iter()
                .find(|o| o.category.as_ref() == Some(&cat))
                .map(|o| crate::agents::choices(o).into_iter().map(|(id, name, description)| wire::ModeInfo { id, name, description }).collect())
                .unwrap_or_default()
        };
        let (models, efforts) = (pick(C::Model), pick(C::ThoughtLevel));
        if models.is_empty() && efforts.is_empty() {
            return;
        }
        let mut all = self.agent_options.lock().unwrap();
        let cur = all.get(agent).cloned().unwrap_or_default();
        let next = (if models.is_empty() { cur.0.clone() } else { models }, if efforts.is_empty() { cur.1.clone() } else { efforts });
        if next == cur {
            return;
        }
        all.insert(agent.clone(), next);
        let _ = std::fs::write(self.state_dir.join("agent-options.json"), serde_json::to_string_pretty(&*all).unwrap_or_default());
    }

    pub async fn set_config_options(&self, session: &SessionId, options: Vec<agent_client_protocol_schema::v1::SessionConfigOption>) {
        self.update_entry(session, |e| e.config_options = Some(options)).await;
    }

    /// Build cached model/effort options for a shut-down session whose `config_options` is `None`:
    /// prefers another session of the same agent (preserving exact option IDs and grouped options)
    /// and falls back to `agent-options.json` (`self.agent_options`). Applies the folder/app default
    /// model & effort when offered.
    fn seeded_config_options_for(
        &self,
        agent: &AgentId,
        list: &[SessionEntry],
    ) -> Option<Vec<agent_client_protocol_schema::v1::SessionConfigOption>> {
        use agent_client_protocol_schema::v1::{
            SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory as C,
            SessionConfigSelectOption, SessionConfigSelectOptions,
        };
        let mut opts: Vec<SessionConfigOption> = Vec::new();
        for cat in [C::Model, C::ThoughtLevel] {
            if let Some(opt) = list.iter().rev().find_map(|other| {
                (&other.agent == agent)
                    .then_some(other.config_options.as_deref())
                    .flatten()
                    .and_then(|os| os.iter().find(|o| o.category.as_ref() == Some(&cat)).cloned())
            }) {
                opts.push(opt);
            }
        }
        let has_model = opts.iter().any(|o| o.category == Some(C::Model));
        let has_effort = opts.iter().any(|o| o.category == Some(C::ThoughtLevel));
        if !has_model || !has_effort {
            let cached = self.agent_options.lock().unwrap().get(agent).cloned();
            if let Some((models, efforts)) = cached {
                let to_select = |id: &str, name: &str, cat: C, items: &[wire::ModeInfo]| -> Option<SessionConfigOption> {
                    let first = items.first()?;
                    let choices: Vec<SessionConfigSelectOption> = items
                        .iter()
                        .map(|m| {
                            let mut s = SessionConfigSelectOption::new(m.id.clone(), m.name.clone());
                            if let Some(desc) = &m.description {
                                s = s.description(desc.clone());
                            }
                            s
                        })
                        .collect();
                    Some(
                        SessionConfigOption::select(id.to_owned(), name, first.id.clone(), SessionConfigSelectOptions::Ungrouped(choices))
                            .category(cat),
                    )
                };
                if !has_model {
                    if let Some(m) = to_select("model", "Model", C::Model, &models) {
                        opts.insert(0, m);
                    }
                }
                if !has_effort {
                    if let Some(e) = to_select("thought_level", "Effort", C::ThoughtLevel, &efforts) {
                        opts.push(e);
                    }
                }
            }
        }
        if opts.is_empty() {
            return None;
        }
        let defaults = self.settings.lock().unwrap().get().agent(&agent.0);
        for o in &mut opts {
            let want = match o.category {
                Some(C::Model) => defaults.model.as_deref(),
                Some(C::ThoughtLevel) => defaults.effort.as_deref(),
                _ => None,
            };
            let offered = crate::agents::choices(o);
            if let SessionConfigKind::Select(sel) = &mut o.kind {
                if let Some(w) = want.filter(|w| offered.iter().any(|(id, _, _)| id == w)) {
                    sel.current_value = w.to_owned().into();
                } else if let Some((first_id, _, _)) = offered.first() {
                    sel.current_value = first_id.clone().into();
                }
            }
        }
        Some(opts)
    }

    /// Project cached model/effort options onto `Closed` sessions that have not yet reported
    /// `config_options`, without mutating `self.sessions` so `settings_record_for` still treats
    /// untouched imported sessions as unrecorded.
    fn project_for_page(&self, list: &[SessionEntry]) -> Vec<SessionEntry> {
        let postures_on = self.flag_on(wire::devflags::SECURITY_POSTURES_PREVIEW);
        let (perms_snap, projects_snap, live_snap) = if postures_on {
            (
                Some(self.perms.lock().unwrap().state().clone()),
                Some(self.workspace.lock().unwrap().store.projects.clone()),
                Some(self.live_postures.lock().unwrap().clone()),
            )
        } else {
            (None, None, None)
        };
        list.iter()
            .map(|e| {
                let mut out = e.clone();
                if out.state == SessionState::Closed && out.config_options.is_none() {
                    out.config_options = self.seeded_config_options_for(&out.agent, list);
                }
                if let (Some(perms), Some(projects), Some(live)) = (&perms_snap, &projects_snap, &live_snap) {
                    let fp = std::path::Path::new(&out.folder.path);
                    let is_private = crate::perms::folder_is_private(fp, projects);
                    let configured = crate::perms::effective_posture_for(
                        perms,
                        Some(out.session_id.0.as_ref()),
                        fp,
                        is_private,
                        true,
                    );
                    let (sandbox_active, effective) = live
                        .get(&out.session_id)
                        .copied()
                        .unwrap_or((false, configured));
                    out.runtime_posture = Some(wire::perms::RuntimePosture {
                        sandbox_active,
                        effective,
                        configured,
                    });
                } else {
                    out.runtime_posture = None;
                }
                out
            })
            .collect()
    }

    pub(crate) fn record_live_posture(
        &self,
        session: &SessionId,
        sandbox_active: bool,
        effective: wire::perms::SandboxPosture,
    ) {
        self.live_postures
            .lock()
            .unwrap()
            .insert(session.clone(), (sandbox_active, effective));
    }

    pub(crate) fn clear_live_posture(&self, session: &SessionId) {
        self.live_postures.lock().unwrap().remove(session);
    }

    /// True if `folder` equals, sits inside, or contains (is a parent directory of) any folder
    /// belonging to a `private: true` project.
    pub fn folder_is_private(&self, folder: &std::path::Path) -> bool {
        let w = self.workspace.lock().unwrap();
        crate::perms::folder_is_private(folder, &w.store.projects)
    }

    /// True if `folder` is a linked secondary git worktree AND no other live unarchived chat uses
    /// a folder equal to, inside (`other.starts_with(wt)`), or above (`wt.starts_with(other)`) it.
    pub fn is_exclusive_secondary_worktree(
        &self,
        chat_id: &str,
        folder: &std::path::Path,
        home: &std::path::Path,
    ) -> bool {
        if !crate::sandbox::is_secondary_git_worktree(folder, home) {
            return false;
        }
        let Ok(list) = self.sessions.try_read() else {
            return false;
        };
        let target_r = crate::sandbox::resolve_path_strict(folder);
        !list.iter().any(|s| {
            if s.session_id.0.as_ref() == chat_id
                || s.archived_at.is_some()
                || s.state == SessionState::Closed
                || s.folder.path.is_empty()
            {
                return false;
            }
            let other_r = crate::sandbox::resolve_path_strict(std::path::Path::new(&s.folder.path));
            other_r == target_r || other_r.starts_with(&target_r) || target_r.starts_with(&other_r)
        })
    }

    /// Restart all live idle sessions whose running runtime posture differs from their configured
    /// posture (optionally filtered to one canonical folder), without interrupting streaming turns.
    pub async fn apply_posture_to_idle(
        self: &Arc<Self>,
        folder_filter: Option<String>,
    ) -> usize {
        if !self.flag_on(wire::devflags::SECURITY_POSTURES_PREVIEW) {
            return 0;
        }
        let norm_filter = folder_filter
            .as_deref()
            .filter(|f| !f.trim().is_empty())
            .map(|f| crate::sandbox::resolve_path_strict(std::path::Path::new(f)));
        let perms = self.perms.lock().unwrap().state().clone();
        let projects = self.workspace.lock().unwrap().store.projects.clone();
        let live_postures = self.live_postures.lock().unwrap().clone();
        let running = self.running.lock().unwrap().clone();
        let connected_ids: std::collections::HashSet<SessionId> =
            self.connections.read().await.keys().cloned().collect();
        let to_restart: Vec<SessionId> = self
            .sessions
            .read()
            .await
            .iter()
            .filter(|e| {
                connected_ids.contains(&e.session_id)
                    && e.state == SessionState::Idle
                    && e.archived_at.is_none()
                    && !running.contains(e.session_id.0.as_ref())
            })
            .filter(|e| {
                if let Some(ref nf) = norm_filter {
                    crate::sandbox::resolve_path_strict(std::path::Path::new(&e.folder.path)) == *nf
                } else {
                    true
                }
            })
            .filter(|e| {
                let fp = std::path::Path::new(&e.folder.path);
                let is_private = crate::perms::folder_is_private(fp, &projects);
                let configured = crate::perms::effective_posture_for(
                    &perms,
                    Some(e.session_id.0.as_ref()),
                    fp,
                    is_private,
                    true,
                );
                let desired_sb = perms.sandbox_effective_for(&e.agent)
                    && configured == wire::perms::SandboxPosture::OsSandboxed
                    && self.sandbox.info.kind != wire::perms::SandboxKind::None;
                match live_postures.get(&e.session_id) {
                    Some(&(sb_active, eff)) => eff != configured || sb_active != desired_sb,
                    None => false,
                }
            })
            .map(|e| e.session_id.clone())
            .collect();
        let count = to_restart.len();
        for sid in to_restart {
            tokio::spawn(self.restart_session(sid));
        }
        count
    }

    /// Apply a `SetConfigOption` choice while a chat's agent is shut down: validates the option &
    /// value against the session's saved options (or cached `agent_options`), updates
    /// `config_options` and `chosen`, broadcasts to pages, and persists to `sessions.json` so the
    /// choice is replayed automatically when the chat starts.
    pub async fn set_config_option_offline(
        &self,
        request: agent_client_protocol_schema::v1::SetSessionConfigOptionRequest,
    ) -> Result<serde_json::Value, String> {
        use agent_client_protocol_schema::v1::{SessionConfigKind, SessionConfigOptionValue as V};
        let updated = {
            let mut list = self.sessions.write().await;
            let Some(idx) = list.iter().position(|e| e.session_id == request.session_id) else {
                return Err(format!("no session {}", request.session_id.0));
            };
            let mut opts = match list[idx].config_options.clone() {
                Some(o) if !o.is_empty() => o,
                _ => match self.seeded_config_options_for(&list[idx].agent, &list) {
                    Some(seeded) => seeded,
                    None => return Err("No model or effort options are available for this chat yet.".into()),
                },
            };
            let Some(opt) = opts.iter_mut().find(|o| o.id == request.config_id) else {
                return Err(format!("Unknown option: {}", request.config_id.0));
            };
            match (&mut opt.kind, &request.value) {
                (SessionConfigKind::Select(sel), V::ValueId { value }) => {
                    let offered = match &sel.options {
                        agent_client_protocol_schema::v1::SessionConfigSelectOptions::Ungrouped(v) => {
                            v.iter().any(|c| c.value == *value)
                        }
                        agent_client_protocol_schema::v1::SessionConfigSelectOptions::Grouped(g) => {
                            g.iter().flat_map(|x| &x.options).any(|c| c.value == *value)
                        }
                        _ => false,
                    };
                    if !offered {
                        return Err(format!("{} is not offered for {}", value.0, opt.name));
                    }
                    sel.current_value = value.clone();
                }
                (SessionConfigKind::Boolean(b), V::Boolean { value }) => {
                    b.current_value = *value;
                }
                _ => return Err(format!("Unsupported value for {}", opt.name)),
            }
            list[idx].config_options = Some(opts.clone());
            list[idx].chosen.insert(request.config_id.0.to_string(), request.value);
            self.mark_dirty();
            self.publish_sessions(&list);
            opts
        };
        self.save_sessions().await;
        Ok(serde_json::json!({ "configOptions": updated }))
    }

    /// The person changed one of the session's settings and its agent took it: kept on the chat's entry,
    /// by the option's id ([`wire::CHOSEN_SESSION_MODE`] for a legacy mode), and set back on every reopen.
    pub async fn record_choice(&self, session: &SessionId, id: &str, value: agent_client_protocol_schema::v1::SessionConfigOptionValue) {
        let id = id.to_owned();
        self.update_entry(session, |e| {
            e.chosen.insert(id, value);
        })
        .await;
        // Written now, not at the next tick: a choice is rare, and a restart right after it keeps it.
        self.save_sessions().await;
    }

    /// The person's recorded choices for a chat (empty: none yet).
    pub async fn chosen_of(&self, session: &SessionId) -> std::collections::BTreeMap<String, agent_client_protocol_schema::v1::SessionConfigOptionValue> {
        self.sessions.read().await.iter().find(|e| &e.session_id == session).map(|e| e.chosen.clone()).unwrap_or_default()
    }

    /// The config options last recorded on a session entry (used as option-id lookup fallback when `session/fork`
    /// opens a session live without echoing `configOptions` in its response).
    pub async fn config_options_of(&self, session: &SessionId) -> Option<Vec<agent_client_protocol_schema::v1::SessionConfigOption>> {
        self.sessions.read().await.iter().find(|e| &e.session_id == session).and_then(|e| e.config_options.clone())
    }

    /// The first candidate session id that currently exists in `self.sessions` (Lock-In #1 of
    ///
    pub async fn first_existing_session(&self, keys: &[SessionId]) -> Option<SessionId> {
        let sessions = self.sessions.read().await;
        keys.iter().find(|k| sessions.iter().any(|e| &e.session_id == *k)).cloned()
    }

    /// The settings a chat is opened again on (`reopens-on-its-model`), from its entry: [`crate::agents::settings_at_open`]
    /// of the options its agent last reported and the person's choices. Never read from the agent's own files. Empty:
    /// nothing to carry.
    pub async fn settings_at_open(&self, session: &SessionId) -> Vec<(agent_slots::AtOpen, String)> {
        self.settings_record_for(session).await.unwrap_or_default()
    }

    /// Distinguishes "Pioneer already has a record (`config_options` or `chosen`) for this chat" (`Some(...)`, even
    /// when `settings_at_open` intentionally returns `vec![]` for an unoffered explicit `chosen` value) from
    /// "Pioneer has no recorded options/choices for this chat yet" (`None`, eligible for `AgentDef::saved_settings`
    /// rollout fallback on imported sessions).
    pub async fn settings_record_for(&self, session: &SessionId) -> Option<Vec<(agent_slots::AtOpen, String)>> {
        let sessions = self.sessions.read().await;
        let e = sessions.iter().find(|e| &e.session_id == session)?;
        let opts = e.config_options.as_deref().unwrap_or_default();
        if opts.is_empty() && e.chosen.is_empty() {
            return None;
        }
        Some(crate::agents::settings_at_open(opts, &e.chosen))
    }

    /// `host/safe_share`: what was found on this machine, and whether any open window is on.
    pub fn safe_share_msg(&self) -> HostToPage {
        let mut f = self.safe_found.lock().unwrap().clone();
        let open: Vec<String> = self.open_windows.lock().unwrap().keys().cloned().collect();
        let w = self.workspace.lock().unwrap();
        f.any_on = open.iter().any(|o| w.store.safe_share_on(o));
        HostToPage::SafeShare(f)
    }

    /// Ask this machine again what it is called (its tailnet among it), then tell every page.
    pub async fn safe_share_refresh(self: &Arc<Self>) {
        let homes = Self::homes();
        if let Ok(f) = tokio::task::spawn_blocking(move || crate::safeshare::found_now(&homes)).await {
            *self.safe_found.lock().unwrap() = f;
        }
        let _ = self.to_page.send(self.safe_share_msg());
    }

    /// The masker for a window that is on: the shared words, what was found here, the private projects.
    pub fn safe_share_masker(&self) -> wire::safeshare::Masker {
        let settings = self.settings.lock().unwrap().get().safe_share;
        let found = self.safe_found.lock().unwrap().clone();
        let projects = self.workspace.lock().unwrap().store.projects.clone();
        wire::safeshare::Masker::new(&settings, &found, &projects)
    }

    /// Whether a window (by its id, as a pane's address carries it) is on.
    pub fn safe_share_on(&self, window: Option<&String>) -> bool {
        window.is_some_and(|w| self.workspace.lock().unwrap().store.safe_share_on(w))
    }

    /// True if any currently connected live Editor window has Privacy Mode enabled
    /// (ignores closed/historical window records persisted in `workspace.json`).
    pub(crate) fn any_live_window_safe_share(&self) -> bool {
        let live: Vec<String> = self.open_windows.lock().unwrap().keys().cloned().collect();
        if live.is_empty() {
            return false;
        }
        let w = self.workspace.lock().unwrap();
        live.iter().any(|id| w.store.safe_share_on(id))
    }

    #[cfg(test)]
    pub(crate) fn set_test_open_window(&self, window: &str, open: bool) {
        let mut ow = self.open_windows.lock().unwrap();
        if open {
            ow.insert(window.to_owned(), 1);
        } else {
            ow.remove(window);
        }
    }

    /// If a direct symlink `home/<entry_name>` points to `<prefix><home>/<entry_name>` (e.g.
    /// `/home/alice/Projects -> /srv/vol/home/alice/Projects`), return `<prefix><home>`.
    /// Returns `None` for unrelated symlink targets like `/home/alice/work -> /opt/work`.
    fn mirrored_home_root(home: &str, entry_name: &std::ffi::OsStr, target: &std::path::Path) -> Option<String> {
        let home = home.trim_end_matches('/');
        if !home.starts_with('/') || home.len() <= 1 {
            return None;
        }
        if target.file_name() != Some(entry_name) {
            return None;
        }
        let parent = target.parent()?.display().to_string();
        let parent = parent.trim_end_matches('/');
        if parent.len() > home.len() && parent.ends_with(home) {
            Some(parent.to_owned())
        } else {
            None
        }
    }

    /// Resolve the host's home prefixes from `home`: `home` itself, its canonical path when `$HOME`
    /// is a symlink, and any mirrored home root backing symlinked subdirectories of `home`.
    fn homes_for(home: &str) -> Vec<String> {
        let home = home.trim_end_matches('/');
        if home.is_empty() {
            return Vec::new();
        }
        let mut out = vec![home.to_owned()];
        let push = |v: &mut Vec<String>, cand: String| {
            let trimmed = cand.trim_end_matches('/').to_owned();
            if !trimmed.is_empty() && !v.contains(&trimmed) {
                v.push(trimmed);
            }
        };
        if let Ok(real) = std::fs::canonicalize(home) {
            push(&mut out, real.display().to_string());
        }
        if let Ok(entries) = std::fs::read_dir(home) {
            for entry in entries.flatten() {
                if !entry.file_type().ok().is_some_and(|t| t.is_symlink()) {
                    continue;
                }
                let Ok(target) = std::fs::canonicalize(entry.path()) else { continue };
                if let Some(root) = Self::mirrored_home_root(home, &entry.file_name(), &target) {
                    push(&mut out, root);
                }
            }
        }
        out
    }

    /// The home folder as `HOME` names it, its real place when that is a link, and any mirrored
    /// data-partition home root backing symlinked subdirectories of `$HOME`.
    fn homes() -> Vec<String> {
        let home = std::env::var("HOME").unwrap_or_default();
        Self::homes_for(&home)
    }

    /// Pioneer's centralized permissions layer is unconditionally active.
    pub fn permissions_on(&self) -> bool {
        true
    }

    /// Build the Wall 2 [`crate::policy::ServicePorts`] snapshot for a chat's project folder:
    /// project port blocks from `workspace.json`, live managed service ports from `host/src/services.rs`,
    /// and any custom protected ports from `permissions.json`.
    pub fn service_ports_for(&self, folder: &str) -> crate::policy::ServicePorts {
        let mut project_ranges = Vec::new();
        let mut project_ids = Vec::new();
        {
            let w = self.workspace.lock().unwrap();
            for p in &w.store.projects {
                if p.holds(folder) {
                    project_ids.push(p.id.clone());
                    project_ranges.extend(p.ports.iter().copied());
                }
            }
        }
        let mut project_service_ports = Vec::new();
        for row in self.services.rows() {
            if row.projects.iter().any(|p| project_ids.contains(p))
                || wire::folder_within(folder, &row.folder)
                || wire::folder_within(&row.folder, folder)
            {
                if let Some(port) = row.port {
                    if !project_service_ports.contains(&port) {
                        project_service_ports.push(port);
                    }
                }
            }
        }
        let custom_protected = self.perms.lock().unwrap().state().protected_ports.clone();
        let runtime_gw = if self.dev_mode { None } else { Some(self.about.port) };
        let mut sp = crate::policy::ServicePorts::from_infra(
            &self.infra_ports,
            runtime_gw,
            self.memory_store.store.as_deref(),
        );
        sp.project_ranges = project_ranges;
        sp.project_service_ports = project_service_ports;
        sp.custom_protected = custom_protected;
        for &port in &self.protected_boundary.protected_ports {
            if port > 0 && !sp.is_dev_unprotected(port) {
                if !sp.infra_protected.contains(&port) {
                    sp.infra_protected.push(port);
                }
                if !sp.strict_infra_ports.contains(&port) {
                    sp.strict_infra_ports.push(port);
                }
            }
        }
        sp
    }

    /// Protected local services known to this Gateway (sent live to Settings › Permissions, never persisted).
    /// Surfaces configured Pioneer Gateway, Memory, Pipeline, SeaweedFS, and Local Models ports accurately
    /// matching `policy::boundary`, honoring `PIONEER_DEV_UNPROTECTED_PORTS` exemptions on dev/test hosts.
    pub fn protected_services(&self) -> Vec<wire::perms::ProtectedService> {
        let exempt = crate::policy::boundary::dev_unprotected_ports_from_env();
        let is_exempt = |p: u16| exempt.iter().any(|b| b.contains(p));
        let mut out: Vec<wire::perms::ProtectedService> = Vec::new();
        let mut push_unique = |label: &str, port: u16| {
            if port > 0 && !is_exempt(port) && !out.iter().any(|s| s.port == port) {
                out.push(wire::perms::ProtectedService { label: label.into(), port });
            }
        };

        let runtime_mem_port = self
            .memory_store
            .store
            .as_deref()
            .and_then(crate::bootstrap::local_url_port);
        let show_customer = self.infra_ports.from_config || !self.dev_mode;

        if !self.dev_mode && self.about.port > 0 {
            push_unique("Pioneer Gateway", self.about.port);
        } else if show_customer {
            push_unique("Pioneer Gateway", self.infra_ports.gateway);
        }

        if let Some(p) = runtime_mem_port {
            push_unique("Memory service", p);
        }
        if show_customer || self.infra_ports.datalake_here || crate::services::bound_now(self.infra_ports.datalake) {
            push_unique("Memory service", self.infra_ports.datalake);
        }
        if show_customer || self.infra_ports.memory_builder_here || self.infra_ports.datalake_here || crate::services::bound_now(self.infra_ports.memory_builder) {
            push_unique("Memory pipeline", self.infra_ports.memory_builder);
        }
        let customer_sw = [
            (self.infra_ports.seaweedfs_s3, "SeaweedFS S3"),
            (self.infra_ports.seaweedfs_catalog, "SeaweedFS Catalog"),
            (self.infra_ports.seaweedfs_admin, "SeaweedFS Admin"),
        ];
        let any_customer_sw = show_customer
            || self.infra_ports.datalake_here
            || customer_sw.iter().any(|(p, _)| crate::services::bound_now(*p));
        if any_customer_sw {
            for (port, label) in customer_sw {
                push_unique(label, port);
            }
        }
        if show_customer || crate::services::bound_now(self.infra_ports.models) {
            push_unique("Local models", self.infra_ports.models);
        }
        out
    }

    /// Stamp the authoritative Gateway UTC epoch millisecond timestamp onto a permission request's
    /// `_meta` so page reloads and secondary windows see honest elapsed/countdown age, and strip any
    /// agent-supplied timeout/deadline fields so only the Gateway can declare a server deadline.
    pub fn stamp_gate_requested_at(req: &mut agent_client_protocol_schema::v1::RequestPermissionRequest) -> u64 {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let meta = req.meta.get_or_insert_with(Default::default);
        meta.insert(wire::perms::REQUESTED_AT_MS_META.into(), serde_json::Value::from(now_ms));
        meta.remove(wire::perms::TIMEOUT_SECS_META);
        meta.remove(wire::perms::DEADLINE_MS_META);
        now_ms
    }

    /// Stamp an authoritative server timeout and deadline onto a Gateway-timed permission request.
    pub fn stamp_gate_deadline(
        req: &mut agent_client_protocol_schema::v1::RequestPermissionRequest,
        requested_at_ms: u64,
        timeout: std::time::Duration,
    ) -> u64 {
        let timeout_ms = timeout.as_millis().min(u64::MAX as u128) as u64;
        let deadline_ms = requested_at_ms.saturating_add(timeout_ms);
        let timeout_secs = if timeout.subsec_nanos() > 0 {
            timeout.as_secs().saturating_add(1)
        } else {
            timeout.as_secs()
        };
        let meta = req.meta.get_or_insert_with(Default::default);
        meta.insert(wire::perms::TIMEOUT_SECS_META.into(), serde_json::Value::from(timeout_secs));
        meta.insert(wire::perms::DEADLINE_MS_META.into(), serde_json::Value::from(deadline_ms));
        deadline_ms
    }

    fn should_restore_working(&self, session_id: &SessionId) -> bool {
        if !self.running.lock().unwrap().contains(session_id.0.as_ref()) {
            return false;
        }
        !self
            .open_gates
            .lock()
            .unwrap()
            .iter()
            .any(|(_, req)| &req.session_id == session_id)
    }

    /// Restore `SessionState::Working` when a turn is still running and no open gates remain.
    pub(crate) async fn restore_working_if_unblocked(&self, session_id: &SessionId) {
        if self.should_restore_working(session_id) {
            self.touch(session_id, Some(SessionState::Working)).await;
        }
    }

    /// Attempt to restore `SessionState::Working` synchronously via `try_write` (safe inside `Drop`
    /// and sync callers). Returns `false` only if `sessions` lock was contended.
    fn try_restore_working_sync(&self, session_id: &SessionId) -> bool {
        if !self.should_restore_working(session_id) {
            return true;
        }
        let Ok(mut list) = self.sessions.try_write() else {
            return false;
        };
        if let Some(i) = list.iter().position(|s| &s.session_id == session_id) {
            let mut entry = list.remove(i);
            let mut changed = i != 0 || entry.state != SessionState::Working;
            entry.state = SessionState::Working;
            entry.updated_at = crate::now_rfc3339();
            list.insert(0, entry);
            changed |= crate::fork::release(&mut list, session_id.0.as_ref());
            crate::fork::place(&mut list);
            if changed {
                self.mark_dirty();
                self.publish_sessions(&list);
            }
        }
        true
    }

    /// Clear all remaining `open_gates` for `session` and broadcast `HostToPage::Answered(reject_once)`
    /// for every cleared gate so no page retains a stale inline card or Global Approval Tray entry.
    pub(crate) fn clear_open_gates_for_session(&self, session: &SessionId) {
        let removed: Vec<String> = {
            let mut gates = self.open_gates.lock().unwrap();
            let mut ids = Vec::new();
            gates.retain(|(_, req)| {
                if &req.session_id == session {
                    let tcid = req.tool_call.tool_call_id.0.to_string();
                    if !ids.contains(&tcid) {
                        ids.push(tcid);
                    }
                    false
                } else {
                    true
                }
            });
            ids
        };
        if !removed.is_empty() {
            self.flush_restart_recovery_sync();
            for tool_call_id in removed {
                let _ = self.to_page.send(HostToPage::Answered(wire::Answered {
                    session_id: session.0.to_string(),
                    tool_call_id,
                    option_id: "reject_once".into(),
                }));
            }
        }
    }

    /// Open a Gateway-native manual-approval card in `session_id` for `pioneer/host_exec` and await the user's click.
    pub async fn request_host_exec_approval(
        self: &Arc<Self>,
        session_id: &SessionId,
        command: &str,
        cwd: Option<&str>,
        reason: &str,
    ) -> HostExecDecision {
        self.request_host_exec_approval_with_timeout(
            session_id,
            command,
            cwd,
            reason,
            HOST_EXEC_APPROVAL_TIMEOUT,
        )
        .await
    }

    pub(crate) async fn request_host_exec_approval_with_timeout(
        self: &Arc<Self>,
        session_id: &SessionId,
        command: &str,
        cwd: Option<&str>,
        reason: &str,
        timeout: std::time::Duration,
    ) -> HostExecDecision {
        self.request_host_exec_approval_with_timeout_and_mcp(
            session_id,
            command,
            cwd,
            reason,
            timeout,
            None,
        )
        .await
    }

    pub(crate) async fn request_host_exec_approval_with_timeout_and_mcp(
        self: &Arc<Self>,
        session_id: &SessionId,
        command: &str,
        cwd: Option<&str>,
        reason: &str,
        timeout: std::time::Duration,
        mcp_req: Option<(&str, &str)>,
    ) -> HostExecDecision {
        use agent_client_protocol_schema::v1::{
            PermissionOption, PermissionOptionKind, RequestPermissionRequest, ToolCallId, ToolCallUpdate,
            ToolCallUpdateFields, ToolKind,
        };

        /// RAII cleanup guard ensuring that if an MCP HTTP client disconnects and Hyper/Axum drops
        /// this future mid-await, the pending gate is removed immediately, the card is settled, and
        /// `SessionState::Working` is restored when no other gates remain.
        struct HostExecGateDropGuard {
            host: Arc<HostState>,
            req_id_str: String,
            session_id: SessionId,
            tool_call_id: String,
            armed: bool,
        }

        impl Drop for HostExecGateDropGuard {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let removed = self.host.host_exec_gates.lock().unwrap().remove(&self.req_id_str).is_some();
                self.host.open_gates.lock().unwrap().retain(|(k, _)| k != &self.req_id_str);
                self.host.flush_restart_recovery_sync();
                if removed {
                    let _ = self.host.to_page.send(HostToPage::Answered(wire::Answered {
                        session_id: self.session_id.0.to_string(),
                        tool_call_id: self.tool_call_id.clone(),
                        option_id: "reject_once".into(),
                    }));
                    self.host.finish_host_exec(
                        &self.session_id,
                        &self.tool_call_id,
                        false,
                        "Approval cancelled (caller disconnected)",
                    );
                } else {
                    // Narrow race: another thread removed the gate (e.g. answered Approved) right
                    // as the caller disconnected before this future resumed to execute it. Settle
                    // cleanly so the card cannot stick as "approved" without running.
                    self.host.finish_host_exec(
                        &self.session_id,
                        &self.tool_call_id,
                        false,
                        "Approval cancelled (caller disconnected)",
                    );
                }
                if !self.host.try_restore_working_sync(&self.session_id) {
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        let host = Arc::clone(&self.host);
                        let sid = self.session_id.clone();
                        handle.spawn(async move {
                            host.restore_working_if_unblocked(&sid).await;
                        });
                    }
                }
            }
        }

        let n = self.host_exec_seq.fetch_add(1, Ordering::Relaxed);
        let req_id_str = format!("host-exec-{n}");
        let tool_call_id = ToolCallId::new(req_id_str.clone());
        if let Some((mcp_key, id_key)) = mcp_req {
            let inflight = self.mcp_inflight.lock().unwrap();
            let k = (mcp_key.to_owned(), id_key.to_owned());
            if matches!(inflight.get(&k), Some(McpInFlight::Cancelled)) {
                return HostExecDecision {
                    approved: false,
                    cancelled: true,
                    timed_out: false,
                    outcome: HostExecOutcome::Cancelled,
                    password: None,
                    tool_call_id: tool_call_id.0.to_string(),
                };
            }
        }

        let cwd_clean = cwd.map(str::trim).filter(|s| !s.is_empty());
        let mut fields = ToolCallUpdateFields::new();
        fields.title = Some(command.to_owned());
        fields.kind = Some(ToolKind::Execute);
        fields.raw_input = Some(match cwd_clean {
            Some(dir) => serde_json::json!({ "CommandLine": command, "Cwd": dir }),
            None => serde_json::json!({ "CommandLine": command }),
        });
        let tc = ToolCallUpdate::new(tool_call_id.clone(), fields);
        let base_req = RequestPermissionRequest::new(
            session_id.clone(),
            tc,
            vec![
                PermissionOption::new("allow_once", "Allow once", PermissionOptionKind::AllowOnce),
                PermissionOption::new("reject_once", "Deny", PermissionOptionKind::RejectOnce),
            ],
        );
        let display_reason = match cwd_clean {
            Some(dir) => format!("{reason} · Working directory: {dir}"),
            None => reason.to_owned(),
        };
        let bg = wire::perms::BreakGlassInfo {
            category: wire::perms::BreakGlassCategory::HostPrivilege,
            reason: display_reason.clone(),
            host_exec: true,
            hard_block: false,
        };
        let card = wire::perms::RiskCard {
            risk: wire::perms::Risk::Dangerous,
            reason: format!("Manual approval required ({}): {display_reason}", bg.category.title()),
            badge: Some("Manual approval required".into()),
            pieces: vec![wire::perms::RiskPiece {
                text: command.to_owned(),
                risk: wire::perms::Risk::Dangerous,
                reason: display_reason,
                allowed_by: None,
                chips: Vec::new(),
                chosen: 0,
                is_read_only: false,
            }],
        };
        let mut req = crate::perms::break_glass_card(base_req, &card, &bg);
        let requested_at_ms = Self::stamp_gate_requested_at(&mut req);
        let _deadline_ms = Self::stamp_gate_deadline(&mut req, requested_at_ms, timeout);
        let deadline = std::time::Instant::now() + timeout;
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        self.host_exec_gates.lock().unwrap().insert(
            req_id_str.clone(),
            HostExecGate {
                session_id: session_id.clone(),
                tool_call_id: tool_call_id.0.to_string(),
                deadline,
                tx,
            },
        );
        self.open_gates.lock().unwrap().push((req_id_str.clone(), req.clone()));

        // Register `WaitingGate` ONLY after inserting into `host_exec_gates` (and re-check for
        // `Cancelled`) so a `notifications/cancelled` arriving in the microsecond window never
        // misses the gate or opens a 180s card.
        if let Some((mcp_key, id_key)) = mcp_req {
            let mut inflight = self.mcp_inflight.lock().unwrap();
            let k = (mcp_key.to_owned(), id_key.to_owned());
            if matches!(inflight.get(&k), Some(McpInFlight::Cancelled)) {
                drop(inflight);
                self.host_exec_gates.lock().unwrap().remove(&req_id_str);
                self.open_gates.lock().unwrap().retain(|(gk, _)| gk != &req_id_str);
                self.flush_restart_recovery_sync();
                return HostExecDecision {
                    approved: false,
                    cancelled: true,
                    timed_out: false,
                    outcome: HostExecOutcome::Cancelled,
                    password: None,
                    tool_call_id: tool_call_id.0.to_string(),
                };
            }
            inflight.insert(k, McpInFlight::WaitingGate(req_id_str.clone()));
        }
        self.flush_restart_recovery_sync();

        let mut guard = HostExecGateDropGuard {
            host: Arc::clone(self),
            req_id_str: req_id_str.clone(),
            session_id: session_id.clone(),
            tool_call_id: tool_call_id.0.to_string(),
            armed: true,
        };

        self.touch(session_id, Some(SessionState::WaitingOnYou)).await;
        if self.host_exec_gates.lock().unwrap().contains_key(&req_id_str) {
            let _ = self.to_page.send(HostToPage::RequestPermission {
                id: RequestId::Str(req_id_str.clone()),
                request: req,
            });
        }

        let decision = match tokio::time::timeout(timeout, &mut rx).await {
            Ok(Ok(dec)) => dec,
            Ok(Err(_)) => {
                let removed = self.host_exec_gates.lock().unwrap().remove(&req_id_str).is_some();
                self.open_gates.lock().unwrap().retain(|(k, _)| k != &req_id_str);
                self.flush_restart_recovery_sync();
                if removed {
                    let _ = self.to_page.send(HostToPage::Answered(wire::Answered {
                        session_id: session_id.0.to_string(),
                        tool_call_id: tool_call_id.0.to_string(),
                        option_id: "reject_once".into(),
                    }));
                    self.finish_host_exec(session_id, tool_call_id.0.as_ref(), false, "Approval cancelled");
                }
                HostExecDecision {
                    approved: false,
                    cancelled: true,
                    timed_out: false,
                    outcome: HostExecOutcome::Cancelled,
                    password: None,
                    tool_call_id: tool_call_id.0.to_string(),
                }
            }
            Err(_) => {
                let removed = self.host_exec_gates.lock().unwrap().remove(&req_id_str).is_some();
                self.open_gates.lock().unwrap().retain(|(k, _)| k != &req_id_str);
                self.flush_restart_recovery_sync();
                if removed {
                    let _ = self.to_page.send(HostToPage::Answered(wire::Answered {
                        session_id: session_id.0.to_string(),
                        tool_call_id: tool_call_id.0.to_string(),
                        option_id: "reject_once".into(),
                    }));
                    self.finish_host_exec(session_id, tool_call_id.0.as_ref(), false, "Approval timed out");
                    HostExecDecision {
                        approved: false,
                        cancelled: true,
                        timed_out: true,
                        outcome: HostExecOutcome::TimedOut,
                        password: None,
                        tool_call_id: tool_call_id.0.to_string(),
                    }
                } else if let Ok(dec) = rx.try_recv() {
                    // Another path (answer or cancel) won the lock immediately before timeout removal.
                    dec
                } else {
                    // Narrow race: gate was already removed before timeout removal and no decision
                    // was delivered. Settle cleanly so the card cannot stick as "approved".
                    self.finish_host_exec(session_id, tool_call_id.0.as_ref(), false, "Approval timed out");
                    HostExecDecision {
                        approved: false,
                        cancelled: true,
                        timed_out: true,
                        outcome: HostExecOutcome::TimedOut,
                        password: None,
                        tool_call_id: tool_call_id.0.to_string(),
                    }
                }
            }
        };
        guard.armed = false;
        self.restore_working_if_unblocked(session_id).await;
        decision
    }

    /// Settle a `pioneer/host_exec` UI card with `Completed` / `Failed` status and its real stdout/stderr output
    /// (matching the raw-`sudo` fallback path so the card never stays stuck in `running ▸`).
    pub fn finish_host_exec(&self, session_id: &SessionId, tool_call_id: &str, ok: bool, output_text: &str) {
        use agent_client_protocol_schema::v1::{
            Content, ContentBlock, SessionNotification, SessionUpdate, TextContent, ToolCallContent,
            ToolCallId, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
        };
        let mut fields = ToolCallUpdateFields::new();
        fields.status = Some(if ok { ToolCallStatus::Completed } else { ToolCallStatus::Failed });
        fields.content = Some(vec![ToolCallContent::Content(Content::new(ContentBlock::Text(
            TextContent::new(output_text.to_owned()),
        )))]);
        fields.raw_output = Some(serde_json::json!({ "hostOutput": output_text }));
        let update = SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
            ToolCallId::new(tool_call_id.to_owned()),
            fields,
        ));
        let notif = SessionNotification::new(session_id.clone(), update);
        let line_at = self.stamp_live_at(session_id.0.as_ref()).then(crate::now_rfc3339);
        let _ = self.transcripts.record_at(&notif, line_at);
        let _ = self.to_page.send(HostToPage::SessionUpdate(notif));
    }

    /// Cancel one specific pending `pioneer/host_exec` gate by its request id (e.g. from MCP
    /// `notifications/cancelled`), settling the card immediately and waking the awaiting call.
    pub(crate) fn cancel_host_exec_gate_by_id(&self, req_id_str: &str, reason: &str) -> bool {
        let Some(gate) = self.host_exec_gates.lock().unwrap().remove(req_id_str) else {
            return false;
        };
        self.open_gates.lock().unwrap().retain(|(k, _)| k != req_id_str);
        self.flush_restart_recovery_sync();
        let HostExecGate { session_id, tool_call_id, tx, .. } = gate;
        let _ = self.to_page.send(HostToPage::Answered(wire::Answered {
            session_id: session_id.0.to_string(),
            tool_call_id: tool_call_id.clone(),
            option_id: "reject_once".into(),
        }));
        self.finish_host_exec(&session_id, &tool_call_id, false, reason);
        let _ = tx.send(HostExecDecision {
            approved: false,
            cancelled: true,
            timed_out: false,
            outcome: HostExecOutcome::Cancelled,
            password: None,
            tool_call_id,
        });
        let _ = self.try_restore_working_sync(&session_id);
        true
    }

    /// Record that a passworded break-glass host command ran so shutdown can run synchronous `sudo -k`.
    pub fn note_sudo_break_glass_used(&self) {
        self.sudo_break_glass_used.store(true, Ordering::Release);
    }

    /// Cancel one specific approved, currently running `pioneer/host_exec` task by its `tool_call_id`.
    pub(crate) fn cancel_running_host_exec_by_id(&self, tool_call_id: &str, reason: &str) -> bool {
        let Some(running) = self.running_host_execs.lock().unwrap().remove(tool_call_id) else {
            return false;
        };
        let _ = running.cancel_tx.send(reason.to_owned());
        true
    }

    /// Handle an MCP `notifications/cancelled` for `(mcp_key, id_key)` by cancelling any pending
    /// manual-approval gate OR already-approved running host command owned by that request (or
    /// marking the request cancelled before a gate opens).
    pub(crate) fn cancel_mcp_request(&self, mcp_key: &str, id_key: &str) -> bool {
        enum CancelTarget {
            Gate(String),
            Running(String),
            None,
        }
        let target = {
            let mut inflight = self.mcp_inflight.lock().unwrap();
            let k = (mcp_key.to_owned(), id_key.to_owned());
            match inflight.get_mut(&k) {
                Some(state) => {
                    let prev = std::mem::replace(state, McpInFlight::Cancelled);
                    match prev {
                        McpInFlight::WaitingGate(gid) => CancelTarget::Gate(gid),
                        McpInFlight::Running(tid) => CancelTarget::Running(tid),
                        McpInFlight::Started | McpInFlight::Cancelled => CancelTarget::None,
                    }
                }
                None => CancelTarget::None,
            }
        };
        match target {
            CancelTarget::Gate(gid) => self.cancel_host_exec_gate_by_id(&gid, "Approval cancelled by caller"),
            CancelTarget::Running(tid) => self.cancel_running_host_exec_by_id(&tid, "Host command cancelled by caller"),
            CancelTarget::None => false,
        }
    }

    /// Cancel all pending `pioneer/host_exec` approval gates AND any running approved `host_exec`
    /// commands for `session_id` immediately (e.g. on `Esc Esc` `PageToHost::Cancel`, `turn_finished`,
    /// or session shutdown) so neither approval waits nor running commands hang.
    pub fn cancel_host_exec_gates(&self, session_id: &SessionId) {
        let running_cancels: Vec<tokio::sync::oneshot::Sender<String>> = {
            let mut map = self.running_host_execs.lock().unwrap();
            let run_keys: Vec<String> = map
                .iter()
                .filter(|(_, r)| &r.session_id == session_id)
                .map(|(k, _)| k.clone())
                .collect();
            run_keys
                .into_iter()
                .filter_map(|k| map.remove(&k).map(|r| r.cancel_tx))
                .collect()
        };
        for cancel_tx in running_cancels {
            let _ = cancel_tx.send("Cancelled by owner".into());
        }

        let keys: Vec<String> = {
            let gates = self.host_exec_gates.lock().unwrap();
            gates
                .iter()
                .filter(|(_, g)| &g.session_id == session_id)
                .map(|(k, _)| k.clone())
                .collect()
        };
        if keys.is_empty() {
            return;
        }
        let mut cancelled = Vec::new();
        {
            let mut gates = self.host_exec_gates.lock().unwrap();
            for k in &keys {
                if let Some(entry) = gates.remove(k) {
                    cancelled.push((k.clone(), entry));
                }
            }
        }
        self.open_gates.lock().unwrap().retain(|(k, _)| !keys.contains(k));
        self.flush_restart_recovery_sync();
        for (_req_id, HostExecGate { session_id: sid, tool_call_id, tx, .. }) in cancelled {
            let _ = self.to_page.send(HostToPage::Answered(wire::Answered {
                session_id: sid.0.to_string(),
                tool_call_id: tool_call_id.clone(),
                option_id: "reject_once".into(),
            }));
            self.finish_host_exec(&sid, &tool_call_id, false, "Cancelled by owner");
            let _ = tx.send(HostExecDecision {
                approved: false,
                cancelled: true,
                timed_out: false,
                outcome: HostExecOutcome::Cancelled,
                password: None,
                tool_call_id,
            });
        }
        let _ = self.try_restore_working_sync(session_id);
    }

    /// Answer a pending `pioneer/host_exec` gate if `id` matches one. Takes `response` mutably so any
    /// one-time host elevation secret is moved (never cloned) out of `_meta` and zeroized on refusal,
    /// deny, expiry, or dropped receiver.
    pub fn answer_host_exec_gate(
        &self,
        id: &RequestId,
        response: &mut agent_client_protocol_schema::v1::RequestPermissionResponse,
        rendered: bool,
    ) -> bool {
        let key = match id {
            RequestId::Str(s) => s.clone(),
            other => other.to_string(),
        };
        let has = self.host_exec_gates.lock().unwrap().contains_key(&key);
        if !has {
            return false;
        }
        let secret = crate::policy::take_host_auth_secret(&mut response.meta);
        if !rendered {
            if let Some(pw) = secret {
                crate::policy::zeroize_string(pw);
            }
            eprintln!("host_exec: answer from an unrendered connection refused ({key})");
            return true;
        }
        let Some(gate) = self.host_exec_gates.lock().unwrap().remove(&key) else {
            if let Some(pw) = secret {
                crate::policy::zeroize_string(pw);
            }
            return false;
        };
        self.open_gates.lock().unwrap().retain(|(k, _)| k != &key);
        self.flush_restart_recovery_sync();

        let HostExecGate { session_id, tool_call_id, deadline, tx } = gate;

        // Hard server-side expiry check: once past the authoritative deadline, NEVER approve.
        if std::time::Instant::now() >= deadline {
            if let Some(pw) = secret {
                crate::policy::zeroize_string(pw);
            }
            let _ = self.to_page.send(HostToPage::Answered(wire::Answered {
                session_id: session_id.0.to_string(),
                tool_call_id: tool_call_id.clone(),
                option_id: "reject_once".into(),
            }));
            self.finish_host_exec(&session_id, &tool_call_id, false, "Approval timed out");
            let _ = tx.send(HostExecDecision {
                approved: false,
                cancelled: true,
                timed_out: true,
                outcome: HostExecOutcome::TimedOut,
                password: None,
                tool_call_id,
            });
            let _ = self.try_restore_working_sync(&session_id);
            return true;
        }

        let picked = match &response.outcome {
            agent_client_protocol_schema::v1::RequestPermissionOutcome::Selected(s) => s.option_id.0.to_string(),
            _ => String::new(),
        };
        let approved = picked == wire::perms::BREAK_GLASS_ID;
        let password = if approved {
            secret
        } else {
            if let Some(pw) = secret {
                crate::policy::zeroize_string(pw);
            }
            None
        };
        let decision = HostExecDecision {
            approved,
            cancelled: false,
            timed_out: false,
            outcome: if approved { HostExecOutcome::Approved } else { HostExecOutcome::Denied },
            password,
            tool_call_id: tool_call_id.clone(),
        };
        match tx.send(decision) {
            Ok(()) => {
                if !picked.is_empty() {
                    let _ = self.to_page.send(HostToPage::Answered(wire::Answered {
                        session_id: session_id.0.to_string(),
                        tool_call_id: tool_call_id.clone(),
                        option_id: picked,
                    }));
                }
                if approved {
                    let _ = self.to_page.send(HostToPage::PioneerAnswered(wire::perms::PioneerAnswered {
                        session_id: session_id.0.to_string(),
                        tool_call_id: tool_call_id.clone(),
                        by: wire::perms::AnsweredBy::BreakGlass,
                        reason: None,
                    }));
                }
            }
            Err(_returned) => {
                // Receiver already dropped (timeout/disconnect): `_returned` drops here and zeroizes
                // any password via `Drop for HostExecDecision`, and we settle cleanly without
                // leaving the card spinning in `running`.
                let _ = self.to_page.send(HostToPage::Answered(wire::Answered {
                    session_id: session_id.0.to_string(),
                    tool_call_id: tool_call_id.clone(),
                    option_id: "reject_once".into(),
                }));
                self.finish_host_exec(
                    &session_id,
                    &tool_call_id,
                    false,
                    "Approval expired or caller disconnected",
                );
            }
        }
        let _ = self.try_restore_working_sync(&session_id);
        true
    }

    /// Route an incoming `PageToHost::PermissionAnswer` from WS ingress:
    /// 1. First checks Gateway-native `pioneer/host_exec` gates (moving/zeroizing any one-time password).
    /// 2. Refuses unrendered Pioneer answers (zeroizing any secret immediately).
    /// 3. Routes ACP answers strictly to the SINGLE owning session found in `open_gates` (never cloning or
    ///    broadcasting a plaintext `BREAK_GLASS_SECRET_META` password across unrelated session channels!).
    /// 4. For any stale/unowned gate not in `open_gates`, strips and zeroizes `BREAK_GLASS_SECRET_META` first
    ///    before fallback delivery.
    pub async fn route_permission_answer(
        &self,
        id: RequestId,
        mut response: agent_client_protocol_schema::v1::RequestPermissionResponse,
        rendered: bool,
    ) {
        if self.answer_host_exec_gate(&id, &mut response, rendered) {
            return;
        }
        if !rendered && pioneer_answer(&response) {
            if let Some(pw) = crate::policy::take_host_auth_secret(&mut response.meta) {
                crate::policy::zeroize_string(pw);
            }
            eprintln!("permissions: Pioneer's answer from a connection the Editor did not render, refused");
            return;
        }
        let key = match &id {
            RequestId::Str(s) => s.clone(),
            other => other.to_string(),
        };
        let owner_sid = self
            .open_gates
            .lock()
            .unwrap()
            .iter()
            .find(|(k, _)| k == &key)
            .map(|(_, req)| req.session_id.clone());
        if let Some(sid) = owner_sid {
            let conns = self.connections.read().await;
            if let Some(conn) = conns.get(&sid) {
                conn.send(PageToHost::PermissionAnswer { id, response });
                return;
            }
        }
        // Fallback when owner is not in `open_gates` (e.g. sub-agent or already-cleared gate):
        // ALWAYS strip and zeroize any plaintext host elevation password before broadcasting.
        if let Some(pw) = crate::policy::take_host_auth_secret(&mut response.meta) {
            crate::policy::zeroize_string(pw);
        }
        for c in self.connections.read().await.values() {
            c.send(PageToHost::PermissionAnswer { id: id.clone(), response: response.clone() });
        }
    }

    /// Pioneer's permission overrides as they are now (`pioneer-permission-overrides` / `acp-clean-core`).
    pub fn permissions_msg(&self) -> HostToPage {
        let mut p = self.perms.lock().unwrap().state().clone();
        for g in &mut p.disk_grants {
            g.missing = !std::path::Path::new(&g.path).exists();
        }
        p.sandbox = Some(self.sandbox.info.clone());
        p.protected_services = self.protected_services();
        HostToPage::Permissions(p)
    }

    /// Every page hears Pioneer's permissions state again.
    pub fn permissions_changed(&self) {
        let _ = self.to_page.send(self.permissions_msg());
    }

    /// One change to Pioneer's permissions from a page the Editor rendered (never from a connection that only speaks
    /// the socket: an agent's own requests must not be able to allow themselves). A rendered Editor page applies
    /// changes on a single trusted click while still refusing any unrendered socket connection.
    pub fn permissions_op(&self, op: wire::perms::PermissionsOp, rendered: bool, _page: Option<u64>) -> Result<serde_json::Value, String> {
        if !rendered {
            eprintln!("permissions: a change from a connection the Editor did not render, refused: {op:?}");
            return Err("not changed: only a click in the Editor's page changes permissions".into());
        }
        if matches!(op, wire::perms::PermissionsOp::AcceptAll { on: true, .. }) {
            return Err("accept-all is turned on from a card only".into());
        }
        if let wire::perms::PermissionsOp::AddProject { folder } = &op {
            let p = std::path::Path::new(folder);
            if !p.is_absolute() || !p.is_dir() {
                return Err(format!("{folder} is not a folder (give its full path)"));
            }
        }
        if let wire::perms::PermissionsOp::SetFolderPosture { folder, posture } = &op {
            if posture.is_unsandboxed() && self.folder_is_private(std::path::Path::new(folder)) {
                return Err("Harness Native cannot be enabled on a private project folder".into());
            }
        }
        if let wire::perms::PermissionsOp::SetChatPosture { session_id, posture } = &op {
            if posture.is_some_and(wire::perms::SandboxPosture::is_unsandboxed) {
                match self.sessions.try_read() {
                    Ok(list) => {
                        if let Some(sess) = list.iter().find(|s| s.session_id.0.as_ref() == session_id) {
                            if self.folder_is_private(std::path::Path::new(&sess.folder.path)) {
                                return Err("Harness Native cannot be enabled on a private project chat".into());
                            }
                        }
                    }
                    Err(_) => {
                        return Err(
                            "cannot verify private-folder status while sessions are busy; please retry"
                                .into(),
                        );
                    }
                }
            }
        }
        // A change applied at once is the newest intent: any pending widening of the same thing goes.
        let target = crate::confirm::Held::Permissions { op: op.clone() }.target();
        if self.confirms.lock().unwrap().drop_target(&target) {
            eprintln!("confirm: a pending change to {target} replaced by a newer one");
            self.pending_changed();
        }
        let done = self.perms.lock().unwrap().apply(&op);
        self.permissions_changed();
        done.map(|_| serde_json::json!({}))
    }

    /// Async wrapper for `host/permissions_op` supporting `ApplyPostureToIdle`, authoritative
    /// private-folder checks on `SetChatPosture`, and live `runtime_posture` session broadcasts.
    pub async fn permissions_op_async(
        self: &Arc<Self>,
        op: wire::perms::PermissionsOp,
        rendered: bool,
        page: Option<u64>,
    ) -> Result<serde_json::Value, String> {
        if !rendered {
            eprintln!("permissions: a change from a connection the Editor did not render, refused: {op:?}");
            return Err("not changed: only a click in the Editor's page changes permissions".into());
        }
        if let wire::perms::PermissionsOp::ApplyPostureToIdle { folder } = op {
            let restarted = self.apply_posture_to_idle(folder).await;
            return Ok(serde_json::json!({ "restarted": restarted }));
        }
        if let wire::perms::PermissionsOp::SetChatPosture { ref session_id, posture } = op {
            if posture.is_some_and(wire::perms::SandboxPosture::is_unsandboxed) {
                let list = self.sessions.read().await;
                if let Some(sess) = list.iter().find(|s| s.session_id.0.as_ref() == session_id) {
                    if self.folder_is_private(std::path::Path::new(&sess.folder.path)) {
                        return Err("Harness Native cannot be enabled on a private project chat".into());
                    }
                }
            }
        }
        let affects_posture = matches!(
            op,
            wire::perms::PermissionsOp::SetFolderPosture { .. }
                | wire::perms::PermissionsOp::SetChatPosture { .. }
                | wire::perms::PermissionsOp::SetSandboxEnabled { .. }
                | wire::perms::PermissionsOp::SetAgentSandbox { .. }
        );
        let res = self.permissions_op(op, rendered, page)?;
        if affects_posture && self.flag_on(wire::devflags::SECURITY_POSTURES_PREVIEW) {
            let list = self.sessions.read().await;
            self.publish_sessions(&list);
        }
        Ok(res)
    }

    /// Re-read the folder state and tell the pages.
    pub fn refresh_folders(&self) {
        let _ = self.to_page.send(self.folders_msg());
    }

    /// Resolve the effective dictation target without mutating `state/settings.json`:
    /// explicit Editor choice (`settings.dictation = Some(...)`, including `Some(SpeechTo::Nothing)`)
    /// always wins; when unset (`None`), falls back to `~/.pioneer/config`'s `[dictation]` target.
    pub fn effective_dictation(&self, settings: &wire::AppSettings) -> wire::SpeechTo {
        settings
            .dictation
            .clone()
            .or_else(|| self.dictation_cfg.target.clone())
            .unwrap_or(wire::SpeechTo::Nothing)
    }

    /// The app-wide settings and the host's facts.
    pub fn settings_msg(&self) -> HostToPage {
        let mut about = self.about.clone();
        crate::about::refresh(&mut about);
        // The client may have been installed (or removed) since the start.
        about.memory.why_not = self.memory_store.why_not();
        about.memory.caught_up = self.caught_up.lock().unwrap().clone();
        about.memory.pending = self.memory_pending.lock().unwrap().shown();
        about.memory.pending.extend(self.names_pending.lock().unwrap().shown());
        about.memory.sweep = self.last_sweep.lock().unwrap().clone();
        about.memory.public_id_name = Some(crate::memory::m2::words(&self.memory_store));
        about.memory.every_agent = Some(self.every_agent.lock().unwrap().clone().unwrap_or_else(|| "not asked yet: memory's client is asked whether it takes the list a minute after start".to_owned()));
        about.memory.service_health = self.memory_health.effective_snapshot(self.memory_store.store.is_some());
        for r in about.memory.routes.iter_mut() {
            let spool = crate::agent::AGENTS.iter().any(|d| d.id == r.agent && crate::memory::capture_of(true, d).is_some_and(|c| c.from_record()));
            if spool {
                r.label = crate::memory::spool_host_now(&self.memory_store, &r.agent);
            }
        }
        let (mut settings, rev) = {
            let s = self.settings.lock().unwrap();
            (s.get(), s.rev())
        };
        let eff_dictation = self.effective_dictation(&settings);
        if settings.dictation.is_none() && !matches!(eff_dictation, wire::SpeechTo::Nothing) {
            settings.dictation = Some(eff_dictation.clone());
        }
        about.dictation = crate::speech::info(&eff_dictation);
        about.gateway = self.gateway_hosts();
        about.governance = self.governance.about(
            &settings.governance,
            self.flag_on(wire::devflags::AGENT_BUILD_GOVERNANCE),
            self.cache_shims_dir.is_some(),
        );
        HostToPage::Settings(wire::SettingsState { settings, about, rev, refused: None })
    }

    /// The folder list with each folder's own settings laid on (a folder with settings but not on the
    /// list yet joins it, as before).
    fn folders_msg(&self) -> HostToPage {
        let mut all = self.folders.lock().unwrap().snapshot();
        let own = self.settings.lock().unwrap().folder_overrides();
        for o in own {
            match all.folders.iter_mut().find(|f| f.path == o.path) {
                Some(f) => {
                    let (display, listed, since) = (f.display.clone(), f.listed, f.listed_since.clone());
                    *f = FolderSettings { display, listed, listed_since: since, ..o };
                }
                None => {
                    let display = crate::home_relative(std::path::Path::new(&o.path));
                    all.folders.push(FolderSettings { display, ..o });
                }
            }
        }
        HostToPage::Folders(all)
    }

    /// An "always" answer for a folder: kept as the folder's rule only once a person allows it in an
    /// Editor page (the answer itself has already answered this call once).
    pub fn keep_rule(&self, folder: &Folder, agent: &AgentId, decision: Decision, scope: Scope) {
        self.folders.lock().unwrap().touch(folder);
        let what = format!("Keep {}'s Always answer as a rule in {}: {}", crate::confirm::agent_short(&agent.0), folder.display, crate::confirm::scope_words(&scope));
        let held = crate::confirm::Held::Keep { folder: folder.path.clone(), agent: agent.clone(), decision, scope };
        let id = self.confirms.lock().unwrap().hold(held, what, "asked each time".into(), crate::confirm::decided(decision).into(), crate::confirm::Origin::Approval, None);
        eprintln!("confirm: {id} held (an Always answer kept as a rule in {})", folder.path);
        self.pending_changed();
    }

    /// Every page hears the pending changes again (each socket sends its own view: tokens to rendered pages only).
    pub fn pending_changed(&self) {
        let _ = self.to_page.send(HostToPage::Pending(wire::PendingList::default()));
    }

    /// Hold a change of an Editor-only setting, described in plain words.
    pub fn hold_write(&self, key: &str, value: Option<serde_json::Value>, origin: crate::confirm::Origin, page: Option<u64>) -> String {
        use crate::confirm::{scope_words, service_words, speech_words};
        let (old, default) = {
            let s = self.settings.lock().unwrap();
            let entry = s.entry(key).ok();
            let def = entry.as_ref().map(|e| e.default.clone()).unwrap_or_default();
            let cur = if key == "models.dictation" && entry.as_ref().is_none_or(|e| !e.set) {
                serde_json::to_value(self.effective_dictation(&s.get())).unwrap_or_else(|_| def.clone())
            } else {
                entry.map(|e| e.value).unwrap_or_default()
            };
            (cur, def)
        };
        let new = value.clone().unwrap_or(default);
        let (what, from, to) = if key == "models.dictation" {
            ("Dictation: where your speech is sent".to_owned(), speech_words(&old), speech_words(&new))
        } else if let Some((c, id)) = crate::agent::AGENTS.iter().find_map(|d| d.checkout.and_then(|c| Some((c, key.strip_prefix(c.settings)?)))) {
            (format!("{}: the model service it runs on", c.settings_say.replace("{id}", id)), service_words(&old, c.unset), service_words(&new, c.unset))
        } else if let Some(path) = key.strip_prefix("folders.") {
            let rules = |v: &serde_json::Value| {
                let p: crate::settings::FolderPrefs = serde_json::from_value(v.clone()).unwrap_or_default();
                let mut w: Vec<String> = p.rules.iter().map(|r| format!("{} · {} {}", crate::confirm::agent_short(&r.agent.0), scope_words(&r.scope), crate::confirm::decided(r.decision))).collect();
                w.extend(p.agent_rules.iter().map(|r| r.text.clone()));
                if w.is_empty() { "none".to_owned() } else { w.join("; ") }
            };
            (format!("Kept approvals in {}", crate::home_relative(std::path::Path::new(path))), rules(&old), rules(&new))
        } else {
            (key.to_owned(), old.to_string(), new.to_string())
        };
        let held = crate::confirm::Held::Write { key: key.to_owned(), value, old };
        let id = self.confirms.lock().unwrap().hold(held, what, from, to, origin, page);
        eprintln!("confirm: {id} held ({key})");
        self.pending_changed();
        id
    }

    /// The allowed hosts for Settings › Gateway: the file's list now, the list this Gateway runs with, and
    /// what is always allowed (read from the file each time: it may have been edited by hand).
    pub fn gateway_hosts(&self) -> wire::GatewayHosts {
        let g = &self.guard;
        let (saved, error) = match crate::bootstrap::saved_allowed_hosts(&self.hosts_home) {
            Ok(v) => (v, None),
            Err(e) => (Vec::new(), Some(e)),
        };
        wire::GatewayHosts {
            file: crate::home_relative(&crate::bootstrap::config_path(&self.hosts_home)),
            saved,
            running: self.hosts_running.clone(),
            always: vec![format!("localhost:{}", g.port), format!("127.0.0.1:{}", g.port)],
            reachable: g.reachable,
            reachable_adds: if g.reachable && !g.hostname.is_empty() { vec![format!("{}:{}", g.hostname, g.port), format!("{}.local:{}", g.hostname, g.port)] } else { Vec::new() },
            overridden: self.hosts_override.then(|| self.hosts_running.clone()),
            error,
        }
    }

    /// Hold a change of the allowed hosts (`gateway.allowed_hosts` in `~/.pioneer/config`) for a person's
    /// Allow, like every Editor-only setting: never written by a message alone. Refused when an entry isn't
    /// `name:port` (the start's own rule, its reason said), when `PIONEER_CHAT_ALLOWED_HOSTS` sets this
    /// instance's list, when the file can't be read, or when nothing would change.
    pub fn hold_allowed_hosts(&self, hosts: &[String], origin: crate::confirm::Origin, page: Option<u64>) -> Result<String, String> {
        if self.hosts_override {
            return Err("PIONEER_CHAT_ALLOWED_HOSTS sets this instance's allowed hosts, so ~/.pioneer/config's list is not used here and is not changed from here.".into());
        }
        let list = crate::bootstrap::checked_hosts(hosts)?;
        let old = crate::bootstrap::saved_allowed_hosts(&self.hosts_home)?;
        if list == old {
            return Err("Nothing to change: ~/.pioneer/config already holds this list.".into());
        }
        let words = |l: &[String]| if l.is_empty() { "none".to_owned() } else { l.join(", ") };
        let (from, to) = (words(&old), words(&list));
        let what = "The Gateway's allowed hosts (~/.pioneer/config; takes effect at the next restart)".to_owned();
        let id = self.confirms.lock().unwrap().hold(crate::confirm::Held::AllowedHosts { hosts: list, old }, what, from, to, origin, page);
        eprintln!("confirm: {id} held (gateway.allowed_hosts)");
        self.pending_changed();
        Ok(id)
    }

    /// Hold a revoke of a kept rule (ours or an agent's own), described in plain words.
    pub fn hold_revoke(&self, rule_id: &str, origin: crate::confirm::Origin, page: Option<u64>) -> Result<String, String> {
        let what = if let Some(owner) = crate::agent::rules_owner(rule_id) {
            let HostToPage::Folders(all) = self.folders_msg() else { unreachable!() };
            let r = all.machine_rules.iter().chain(all.folders.iter().flat_map(|f| &f.agent_rules)).find(|r| r.id == rule_id).cloned();
            let Some(r) = r else { return Err("that rule is no longer there".into()) };
            let who = owner.look.name;
            (format!("Revoke {who}'s own kept answer {} (kept in {}, shared on this machine)", r.text, r.source), crate::confirm::decided(r.decision).to_owned())
        } else {
            let s = self.settings.lock().unwrap();
            let found = s.folder_overrides().into_iter().find_map(|f| f.rules.iter().find(|r| r.id == rule_id).cloned().map(|r| (f.path.clone(), r)));
            let Some((path, r)) = found else { return Err(format!("no rule {rule_id}")) };
            (
                format!("Revoke a kept approval in {}: {} · {}", crate::home_relative(std::path::Path::new(&path)), crate::confirm::agent_short(&r.agent.0), crate::confirm::scope_words(&r.scope)),
                crate::confirm::decided(r.decision).to_owned(),
            )
        };
        let id = self.confirms.lock().unwrap().hold(crate::confirm::Held::Revoke { rule_id: rule_id.to_owned() }, what.0, what.1, "asked each time".into(), origin, page);
        eprintln!("confirm: {id} held (revoke {rule_id})");
        self.pending_changed();
        Ok(id)
    }

    /// A person allowed a held change: apply it now.
    pub async fn apply_held(&self, held: crate::confirm::Held) -> Result<(), String> {
        use crate::confirm::Held;
        use crate::settings::Writer;
        match held {
            Held::Write { key, value, old } => {
                let done = {
                    let mut s = self.settings.lock().unwrap();
                    let now = s.entry(&key).map(|e| e.value).unwrap_or_default();
                    if now != old {
                        return Err(format!("Not changed: {key} was changed elsewhere after this was asked; make the change again if you still want it."));
                    }
                    s.write(&[(key.clone(), value)], "editor", None, Writer::Editor)
                };
                done.map_err(|e| e.plain())?;
                self.settings_changed(&[key]).await;
                Ok(())
            }
            Held::Revoke { rule_id } if crate::agent::rules_owner(&rule_id).is_some() => {
                let r = crate::agent_rules::revoke(&rule_id);
                let _ = self.to_page.send(self.folders_msg());
                match r {
                    Ok(true) => Ok(()),
                    Ok(false) => Err("that rule is no longer there".into()),
                    Err(e) => Err(e),
                }
            }
            Held::Revoke { rule_id } => {
                let found = self.settings.lock().unwrap().revoke(&rule_id, Writer::Editor);
                self.settings_changed(&["folders.".into()]).await;
                if found { Ok(()) } else { Err(format!("no rule {rule_id}")) }
            }
            Held::AllowedHosts { hosts, old } => {
                let r = crate::bootstrap::save_allowed_hosts(&self.hosts_home, &hosts, &old);
                if let Ok(l) = &r {
                    eprintln!("gateway.allowed_hosts written: {} (takes effect at the next start)", if l.is_empty() { "none".into() } else { l.join(", ") });
                }
                let _ = self.to_page.send(self.settings_msg());
                r.map(|_| ())
            }
            Held::Permissions { op } => {
                let done = self.perms.lock().unwrap().apply(&op);
                self.permissions_changed();
                done.map(|_| ())
            }
            Held::Keep { folder, agent, decision, scope } => {
                self.settings.lock().unwrap().add_rule(&folder, &agent, decision, scope, Writer::Editor);
                let _ = self.to_page.send(self.folders_msg());
                let _ = self.to_page.send(self.settings_msg());
                Ok(())
            }
            Held::MemoryBackupSetting { key, value, old } => {
                crate::memory_backup::apply_confirmed_setting(self, &key, &value, &old).await
            }
        }
    }

    /// Settings changed (by a call, a page or the host): every page hears, the folder list when a folder's
    /// own changed, the agents when an agent's defaults did.
    pub async fn settings_changed(&self, keys: &[String]) {
        let mut broadcast_registry = false;
        let pfw_key = format!("prototype.{}", wire::devflags::PROJECT_FIRST_WORKSPACES);
        let pfw_changed = keys.iter().any(|k| k == &pfw_key);
        if keys.iter().any(|k| k.starts_with("prototype.")) {
            self.sync_prototype_flags(keys);
            crate::features::on_prototype_flags_changed(self, keys);
            broadcast_registry = true;
        }
        // Check updated Prototype flag AFTER `sync_prototype_flags` so toggling
        // `prototype.rust-project-sccache` ON -> OFF immediately tears down running daemons.
        if keys.iter().any(|k| k == "prototype.rust-project-sccache")
            && !self.flag_on(wire::devflags::RUST_PROJECT_SCCACHE)
        {
            self.sccache_pool.stop_all_daemons();
        }
        if pfw_changed && self.flag_on(wire::devflags::PROJECT_FIRST_WORKSPACES) {
            self.seed_default_project_async().await;
        }
        let postures_flag_key = format!("prototype.{}", wire::devflags::SECURITY_POSTURES_PREVIEW);
        if keys.iter().any(|k| k == &postures_flag_key) {
            let postures_on = self.flag_on(wire::devflags::SECURITY_POSTURES_PREVIEW);
            let sessions_snap = self.sessions.read().await.clone();
            let projects_snap = self.workspace.lock().unwrap().store.projects.clone();
            let sb_avail = self.sandbox.info.kind != wire::perms::SandboxKind::None;
            if postures_on {
                self.perms.lock().unwrap().restore_sticky_accept_all(
                    &sessions_snap,
                    &projects_snap,
                    true,
                    sb_avail,
                );
            } else {
                self.perms.lock().unwrap().clear_sticky_in_memory();
            }
            self.permissions_changed();
            self.publish_sessions(&sessions_snap);
        }
        let gov_flag_key = format!("prototype.{}", wire::devflags::AGENT_BUILD_GOVERNANCE);
        let gov_changed = keys.iter().any(|k| k.starts_with("governance.") || k == &gov_flag_key);
        if gov_changed {
            let gov_settings = self.settings.lock().unwrap().get().governance;
            if !gov_settings.rust_project_sccache_enabled {
                self.sccache_pool.stop_all_daemons();
            }
            if self.flag_on(wire::devflags::AGENT_BUILD_GOVERNANCE) {
                use crate::build_queue::BuildScheduler;
                let limits = self.governance.effective_limits(&gov_settings);
                self.build_queue
                    .set_limits(limits.build_slots as usize, limits.jobs_per_build as usize);
                let gov_mgr = Arc::clone(&self.governance);
                let _ = tokio::task::spawn_blocking(move || gov_mgr.apply_live_limits(&gov_settings)).await;
            }
        }
        let _ = self.to_page.send(self.settings_msg());
        if keys.iter().any(|k| k.starts_with("folders.")) {
            let _ = self.to_page.send(self.folders_msg());
        }
        if keys.iter().any(|k| k.starts_with("agents.")) {
            if keys.iter().any(|k| k.starts_with("agents.") && k.ends_with(".folder")) {
                self.publish_agent_folders();
            }
            broadcast_registry = true;
        }
        if broadcast_registry {
            let _ = self.to_page.send(self.registry_msg().await);
        }
        if pfw_changed {
            // Each connected page socket intercepts this sentinel and sends its own window's
            // workspace for the new project-first mode.
            let _ = self.to_page.send(HostToPage::Workspace(wire::Workspace::default()));
        }
    }

    /// Notify connected pages that Agent Roster, Hierarchy, or pending proposals changed so open
    /// Roster views refresh immediately without a browser reload.
    pub(crate) fn roster_changed(&self) {
        let _ = self.to_page.send(HostToPage::RosterChanged);
    }

    /// Run one-shot idempotent Default project seeding asynchronously (resolving worktree main
    /// repo roots off Tokio worker threads).
    async fn seed_default_project_async(&self) {
        let needs = {
            let w = self.workspace.lock().unwrap();
            !w.store.default_seeded
                && !w
                    .store
                    .deleted
                    .iter()
                    .any(|d| d == crate::workspace::DEFAULT_PROJECT_ID)
        };
        if !needs {
            return;
        }
        let raw: Vec<(String, String, bool)> = self
            .sessions
            .read()
            .await
            .iter()
            .map(|e| (e.session_id.0.to_string(), e.folder.path.clone(), e.archived_at.is_some()))
            .collect();
        let seed_chats = tokio::task::spawn_blocking(move || {
            raw.into_iter()
                .map(|(id, folder, archived)| {
                    let mut places = vec![folder.clone()];
                    if let Some(root) = crate::branches::root_of(std::path::Path::new(&folder))
                        .map(|r| r.display().to_string())
                    {
                        if root != folder {
                            places.push(root);
                        }
                    }
                    crate::workspace::SeedChat { id, folder, places, archived }
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        let listed = self.folders.lock().unwrap().listed_paths();
        self.workspace
            .lock()
            .unwrap()
            .seed_default_project(&seed_chats, &listed);
    }

    /// Attach a newly discovered external/CLI session under `project-first-workspaces` priority.
    async fn attach_discovered_session(&self, session_id: &str, folder: &str) {
        if !self.flag_on(wire::devflags::PROJECT_FIRST_WORKSPACES) {
            return;
        }
        let folder_owned = folder.to_owned();
        let places = tokio::task::spawn_blocking(move || {
            let mut at = if folder_owned.is_empty() { vec![] } else { vec![folder_owned.clone()] };
            if !folder_owned.is_empty() {
                if let Some(root) = crate::branches::root_of(std::path::Path::new(&folder_owned))
                    .map(|r| r.display().to_string())
                {
                    if root != folder_owned {
                        at.push(root);
                    }
                }
            }
            at
        })
        .await
        .unwrap_or_default();
        let msg = {
            let mut w = self.workspace.lock().unwrap();
            if !w.store.attach_discovered_session(session_id, folder, &places) {
                return;
            }
            w.save();
            HostToPage::Projects(wire::Projects { projects: w.store.projects.clone() })
        };
        let _ = self.to_page.send(msg);
    }

    /// Bump and return a session's monotonic restart epoch (Lock-In #1).
    pub fn bump_restart_epoch(&self, session: &str) -> u64 {
        let mut map = self.restart_epochs.lock().unwrap();
        let next = map.get(session).copied().unwrap_or(0).saturating_add(1);
        map.insert(session.to_owned(), next);
        next
    }

    fn restart_epoch_of(&self, session: &str) -> u64 {
        self.restart_epochs.lock().unwrap().get(session).copied().unwrap_or(0)
    }

    /// Stop a chat's agent and free it: a running turn is cancelled first (the page gets its turn
    /// end), then the connection is dropped, which ends the agent's program (and its sub-agents,
    /// which run inside it). The chat stays, not running.
    ///
    /// External `shutdown()` bumps `restart_epoch` so any in-flight `restart_session_with_continue`
    /// aborts cleanly instead of sending a continuation prompt after a manual shutdown.
    pub async fn shutdown(&self, session: &SessionId) {
        self.bump_restart_epoch(session.0.as_ref());
        self.note_user_cancel(session.0.as_ref());
        self.shutdown_inner(session).await;
    }

    async fn shutdown_inner(&self, session: &SessionId) {
        let was_running = self.running.lock().unwrap().remove(session.0.as_ref());
        self.cancel_host_exec_gates(session);
        self.clear_open_gates_for_session(session);
        if self.running_host_execs.lock().unwrap().is_empty()
            && self.sudo_break_glass_used.swap(false, Ordering::AcqRel)
        {
            crate::policy::invalidate_sudo_timestamp_sync(&self.state_dir);
        }
        if was_running {
            let _ = self.to_page.send(HostToPage::Turn(wire::TurnNote { session_id: session.0.to_string(), running: false, stop_reason: Some(agent_client_protocol_schema::v1::StopReason::Cancelled), error: None, held: false }));
        }
        self.flush_restart_recovery_async().await;
        let conn = self.connections.write().await.remove(session);
        if let Some(c) = conn {
            c.send(wire::PageToHost::Cancel(agent_client_protocol_schema::v1::CancelNotification::new(session.clone())));
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            drop(c);
        }
        self.mirror_running_here(session, false);
        self.build_queue.revoke_session(session.0.as_ref());
        {
            let gov = Arc::clone(&self.governance);
            let sid = session.0.to_string();
            tokio::task::spawn_blocking(move || gov.stop_scopes_for_session(&sid));
        }
        self.closed(session).await;
        eprintln!("sessions: {} shut down", session.0);
    }

    /// Restart a running chat cleanly so newly saved Folder Exceptions take effect under a fresh
    /// kernel OS-file-protection ruleset.
    pub fn restart_session(
        self: &Arc<Self>,
        session: SessionId,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        self.restart_session_with_continue(session, None)
    }

    /// Restart a running chat cleanly and, when `PERM_SAVE_RESTART_AUTO_CONTINUE` is enabled and
    /// `continue_ctx` is provided, dispatch a single loop-safe system continuation prompt once the
    /// agent cleanly comes back under the updated OS sandbox.
    pub fn restart_session_with_continue(
        self: &Arc<Self>,
        session: SessionId,
        continue_ctx: Option<RestartContinueContext>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        let me = self.clone();
        Box::pin(async move {
            let epoch = me.bump_restart_epoch(session.0.as_ref());
            me.shutdown_inner(&session).await;
            if let Err(e) = me.start_existing(&session).await {
                eprintln!("sessions: restart {} failed: {}", session.0, e.words);
                return;
            }
            if let Some(ctx) = continue_ctx {
                let _ = me.maybe_dispatch_restart_continue(&session, epoch, &ctx).await;
            }
        })
    }

    /// Check all pre-dispatch abort guards atomically and send the single system continuation
    /// prompt iff every guard holds (Lock-Ins #1, #2, #3).
    pub async fn maybe_dispatch_restart_continue(
        self: &Arc<Self>,
        session: &SessionId,
        expected_epoch: u64,
        ctx: &RestartContinueContext,
    ) -> bool {
        if !self.flag_on(wire::devflags::PERM_SAVE_RESTART_AUTO_CONTINUE) {
            return false;
        }
        if self.restart_epoch_of(session.0.as_ref()) != expected_epoch {
            return false;
        }
        if !self.connections.read().await.contains_key(session) {
            return false;
        }
        let session_eligible = {
            let list = self.sessions.read().await;
            list.iter().find(|e| &e.session_id == session).is_some_and(|e| {
                e.archived_at.is_none() && e.elsewhere.is_none() && e.held.is_none()
            })
        };
        if !session_eligible {
            return false;
        }
        // Check epoch, `running`, and `queues` together so a manual shutdown or owner-typed
        // prompt/queued message during restart always wins and cancels auto-continue.
        {
            let running = self.running.lock().unwrap();
            let queues = self.queues.lock().unwrap();
            if self.restart_epoch_of(session.0.as_ref()) != expected_epoch
                || running.contains(session.0.as_ref())
                || queues.get(session.0.as_ref()).is_some_and(|q| !q.is_empty())
            {
                return false;
            }
        }
        self.send_system_prompt(
            session,
            ctx.prompt_text(),
            wire::system_notice_meta("auto_continue", "gateway"),
        )
        .await
    }

    /// Something happened in a session: its idle clock starts again. `session` is a chat's or one of
    /// its sub-agents'.
    pub fn idle_touch(&self, session: &str) {
        self.idle_clock.lock().unwrap().insert(session.to_owned(), std::time::Instant::now());
    }

    /// Keep running on or off for a chat: a ticked chat is never shut down for being idle.
    pub async fn keep_running(&self, session: &SessionId, on: bool) {
        self.update_entry(session, |e| e.keep_running = on).await;
        self.idle_touch(session.0.as_ref());
    }

    /// A chat running here, as the idle check reads it: its own id and its sub-agents' (every name
    /// of each), whether it is working on anything now, and whether it is to be left running. `None`: not
    /// running in this Gateway Service (shut down, running elsewhere, archived, or not a chat).
    async fn idle_view(&self, session: &SessionId) -> Option<IdleView> {
        if !self.connections.read().await.contains_key(session) {
            return None;
        }
        let (ids, entry_busy, keep) = {
            let list = self.sessions.read().await;
            let e = list.iter().find(|e| &e.session_id == session)?;
            if e.elsewhere.is_some() || e.archived_at.is_some() {
                return None;
            }
            let mut ids = vec![e.session_id.0.to_string()];
            for c in &e.subagents {
                ids.push(c.session_id.0.to_string());
                ids.extend(c.aliases.iter().map(|a| a.0.to_string()));
            }
            (ids, entry_busy(e), e.keep_running)
        };
        let of = |owner: &str| ids.iter().any(|i| i == owner || i == wire::subagent_base(owner));
        let id = session.0.as_ref();
        let busy = entry_busy
            || self.running.lock().unwrap().contains(id)
            || self.loading.lock().unwrap().contains(id)
            || self.replaying.lock().unwrap().contains(id)
            || self.queues.lock().unwrap().get(id).is_some_and(|q| !q.is_empty())
            || self.open_gates.lock().unwrap().iter().any(|(_, r)| of(r.session_id.0.as_ref()))
            || self.terminals.lock().unwrap().iter().any(|((owner, _), c)| !c.listed && live_card(c.status) && of(owner));
        Some(IdleView { ids, busy, keep })
    }

    /// The idle check, run every second: a chat running here that is truly idle (no turn running, no
    /// background command or sub-agent working, no permission question or plan waiting on the person, no
    /// command's terminal open, nothing queued, not loading) for the minutes Settings › Chat says is shut down
    /// with the Editor's own Shut down, unless it is marked Keep running or the setting is off. Anything it is
    /// working on keeps its clock at now; activity starts it again (`idle_touch`).
    pub async fn idle_sweep(&self) {
        let (on, minutes) = {
            let c = self.settings.lock().unwrap().get().chat;
            (c.idle_shutdown, c.idle_minutes)
        };
        let after = std::time::Duration::from_secs_f64((minutes.max(0.05)) * 60.0);
        let here: Vec<SessionId> = self.connections.read().await.keys().cloned().collect();
        let mut alive = std::collections::HashSet::new();
        let mut due = Vec::new();
        for sid in here {
            let Some(v) = self.idle_view(&sid).await else { continue };
            let now = std::time::Instant::now();
            let mut clock = self.idle_clock.lock().unwrap();
            if v.busy || !clock.contains_key(sid.0.as_ref()) {
                clock.insert(sid.0.to_string(), now);
            }
            let last = v.ids.iter().filter_map(|i| clock.get(i)).max().copied().unwrap_or(now);
            alive.extend(v.ids);
            if on && !v.keep && !v.busy && now.duration_since(last) >= after {
                due.push((sid, now.duration_since(last)));
            }
        }
        // Chats no longer running here have no clock: reopened, theirs starts then.
        self.idle_clock.lock().unwrap().retain(|k, _| alive.contains(k));
        // A command card left open by an agent that was shut down never gets its end: it is not a live terminal.
        let closed: Vec<String> = self.sessions.read().await.iter().filter(|e| e.state == SessionState::Closed).map(|e| e.session_id.0.to_string()).collect();
        if !closed.is_empty() {
            let subs: std::collections::HashSet<String> = self
                .sessions
                .read()
                .await
                .iter()
                .filter(|e| e.state == SessionState::Closed)
                .flat_map(|e| std::iter::once(e.session_id.0.to_string()).chain(e.subagents.iter().flat_map(|c| std::iter::once(c.session_id.0.to_string()).chain(c.aliases.iter().map(|a| a.0.to_string())))))
                .collect();
            self.terminals.lock().unwrap().retain(|(owner, _), _| !(subs.contains(owner) || subs.contains(wire::subagent_base(owner))));
        }
        for (sid, idle) in due {
            // Looked at again just before: a message may have come in since.
            match self.idle_view(&sid).await {
                Some(v) if !v.busy && !v.keep => {}
                _ => continue,
            }
            let last = {
                let clock = self.idle_clock.lock().unwrap();
                clock.get(sid.0.as_ref()).copied()
            };
            if last.is_some_and(|l| l.elapsed() < after) {
                continue;
            }
            eprintln!("sessions: {} idle for {:.1} min (the setting is {} min): shutting it down", sid.0, idle.as_secs_f64() / 60.0, minutes);
            self.idle_clock.lock().unwrap().remove(sid.0.as_ref());
            self.shutdown(&sid).await;
        }
    }

    /// Archive (shutting the agent down if it runs) or restore. Nothing is deleted: the transcript,
    /// the memory's copy and the agents' own records stay as they are.
    pub async fn archive(&self, session: &SessionId, archived: bool) {
        if archived && self.connections.read().await.contains_key(session) {
            self.shutdown(session).await;
        }
        if archived {
            self.restore_inflight_steers(session.0.as_ref());
            self.turn_epochs.lock().unwrap().remove(session.0.as_ref());
            self.send_now_promote.lock().unwrap().remove(session.0.as_ref());
        }
        let at = archived.then(crate::now_rfc3339);
        self.update_entry(session, |e| e.archived_at = at).await;
    }

    /// One change to the shared projects, applied once here; every page gets the projects as they now
    /// are. A folder taken off and a chat added ask where chats live: their folder, and their
    /// repository's main folder when the folder is a copy.
    pub async fn project_op(self: &Arc<Self>, op: wire::ProjectOp) {
        let wanted: Vec<String> = match &op {
            wire::ProjectOp::AddChat { session_id, .. } => vec![session_id.clone()],
            wire::ProjectOp::RemoveFolder { id, .. } => {
                self.workspace.lock().unwrap().store.projects.iter().find(|p| &p.id == id).map(|p| p.chats.clone()).unwrap_or_default()
            }
            _ => vec![],
        };
        let mut places: HashMap<String, Vec<String>> = HashMap::new();
        if !wanted.is_empty() {
            let folders: Vec<(String, String)> = self
                .sessions
                .read()
                .await
                .iter()
                .filter(|e| wanted.iter().any(|w| w == e.session_id.0.as_ref()))
                .map(|e| (e.session_id.0.to_string(), e.folder.path.clone()))
                .collect();
            places = tokio::task::spawn_blocking(move || {
                folders
                    .into_iter()
                    .map(|(id, f)| {
                        let mut at = vec![f.clone()];
                        if let Some(root) = crate::branches::root_of(std::path::Path::new(&f)).map(|r| r.display().to_string()) {
                            if root != f {
                                at.push(root);
                            }
                        }
                        (id, at)
                    })
                    .collect()
            })
            .await
            .unwrap_or_default();
        }
        // Deleted with "stop its services as well": they go first.
        if let wire::ProjectOp::Delete { id, stop_services: true } = &op {
            self.stop_project_services(id).await;
        }
        let project_first = self.flag_on(wire::devflags::PROJECT_FIRST_WORKSPACES);
        let msg = {
            let mut w = self.workspace.lock().unwrap();
            if !w.store.apply_for(&op, &|c| places.get(c).cloned().unwrap_or_default(), project_first) {
                return;
            }
            w.save();
            HostToPage::Projects(wire::Projects { projects: w.store.projects.clone() })
        };
        let _ = self.to_page.send(msg);
    }

    /// Fork a chat: a new chat with the same conversation, its agent started and waiting,
    /// nothing sent. Its agent forks it its own way (`session/fork`; its entry's `fork` slot); the
    /// history the page shows is the original's transcript, copied. It is named after the original,
    /// listed right under it until either has a new turn, and sent to the memory as any chat is
    /// (its copied history with it; the store knows a conversation it already holds). The original is not touched: not its agent, not its process, not its record.
    pub async fn fork(self: &Arc<Self>, from: &SessionId) -> Result<SessionEntry, String> {
        let entry = self.sessions.read().await.iter().find(|e| &e.session_id == from).cloned().ok_or("no such chat")?;
        if entry.archived_at.is_some() {
            return Err("an archived chat is restored before it is forked".into());
        }
        let busy = matches!(entry.state, SessionState::Working | SessionState::WaitingOnYou | SessionState::Starting)
            || self.running.lock().unwrap().contains(from.0.as_ref());
        if busy {
            return Err("it is mid-turn: fork it when its turn has ended".into());
        }
        // A fork starts where its original goes on; from one read-only here, in the folder in use now.
        let (spec, fork_in) = match self.spec_for_chat(&entry) {
            Ok(x) => x,
            Err(_) if entry.held.is_some() => (self.spec_of(&entry.agent)?, self.ran_in_now(&entry.agent)),
            Err(e) => return Err(e),
        };
        // Whether it forks, and whether the fork is opened afterwards (`agent::report::fork_decision`),
        // from its agent's latest report (the one the page shows).
        let g = &self.registry.guard;
        let then_load = crate::agent::report::fork_decision(spec.def(), g.report_of(spec.def()).as_ref())?;
        // What was said elsewhere since it last ran here goes into its transcript first.
        self.sync_mirror(from, false).await;
        // A rewound chat is forked from the session its agent goes on in.
        let open = crate::agents::Open::Fork { from: entry.agent_session_id().clone(), then_load, at: None, history: from.clone() };
        let alias = self
            .flag_on(wire::devflags::UNIFORM_MEMORY_CAPTURE)
            .then(|| crate::agents::Alias {
                chat: crate::memory_capture::mint_pio_session_id(),
                rewind: None,
                is_new: true,
            });
        let (conn, fresh) = AgentConnection::start(&spec, &entry.folder, self.clone(), open, alias)
            .await
            .map_err(|e| e.0)?;
        let shown = entry.shown_name();
        let fork = {
            let mut list = self.sessions.write().await;
            let earlier = list.iter().filter(|e| e.parent.as_ref().is_some_and(|p| &p.session_id == from)).count();
            let seq = fresh.parent.as_ref().map(|p| p.seq).unwrap_or(0);
            let now = crate::now_rfc3339();
            let fork = SessionEntry {
                session_id: fresh.session_id.clone(),
                name: Some(crate::fork::name(&shown, earlier)),
                state: SessionState::Idle,
                updated_at: now.clone(),
                modes: fresh.modes.clone().or(entry.modes.clone()),
                config_options: fresh.config_options.clone().or(entry.config_options.clone()),
                // Its own sub-agents only; the copied thread's cards still open the original's.
                subagents: vec![],
                // Its own background commands only: the original's run on in the original.
                tasks: vec![], agent_session: fresh.agent_session.clone(), branches: vec![],
                // Keep running is the original's: a fork starts without it.
                keep_running: false,
                archived_at: None,
                elsewhere: None,
                steering: fresh.steering,
                prompt_caps: fresh.prompt_caps.clone(),
                parent: Some(wire::ForkParent { session_id: from.clone(), name: shown.clone(), at: now, seq, under: true }),
                // Its own session, in the folder its agent runs on now (`None` with the flag off, as before).
                ran_in: fork_in,
                held: None,
                runtime_posture: None,
                ..entry.clone()
            };
            // Its icon is a copy of its original's: a picture copied into the fork's own place.
            let mut fork = fork;
            if let Some(wire::icon::Icon::Picture(f)) = &fork.icon {
                fork.icon = crate::attach::copy_kept_image(&self.state_dir.join("images"), f, fork.session_id.0.as_ref()).map(wire::icon::Icon::Picture);
            }
            let at = list.iter().position(|e| &e.session_id == from).map(|i| i + 1).unwrap_or(0);
            list.insert(at, fork.clone());
            crate::fork::place(&mut list);
            fork
        };
        self.record_live_posture(&fork.session_id, conn.sandbox_active, conn.effective_posture);
        self.connections.write().await.insert(fork.session_id.clone(), conn);
        self.idle_touch(fork.session_id.0.as_ref());
        self.mark_dirty();
        if crate::memory_capture::is_pio_session(fork.session_id.0.as_ref()) {
            self.save_sessions().await;
        }
        // A fork goes where the original is (P2): into every project the original is on the list of.
        let msg = {
            let mut w = self.workspace.lock().unwrap();
            w.store.fork_joins(from.0.as_ref(), fork.session_id.0.as_ref()).then(|| {
                w.save();
                HostToPage::Projects(wire::Projects { projects: w.store.projects.clone() })
            })
        };
        if let Some(msg) = msg {
            let _ = self.to_page.send(msg);
        }
        self.publish_sessions(&*self.sessions.read().await);
        let _ = self.to_page.send(self.settings_msg());
        eprintln!("sessions: {} forked from {} ({})", fork.session_id.0, from.0, fork.shown_name());
        Ok(fork)
    }

    /// Rewind a chat: it goes on, in place, from the person's message numbered `seq`. Its
    /// agent forks the conversation from just before that message (its entry's `rewind` slot names the
    /// point); the fork becomes the chat's continuation (`agent_session`), and the conversation it leaves
    /// is kept as an earlier branch (`branches`), its record copied whole. The chat keeps its id, row,
    /// name, place and panes. Nothing is sent to the agent's model: the page sends the message after.
    pub async fn rewind(self: &Arc<Self>, chat: &SessionId, seq: u64) -> Result<SessionEntry, String> {
        // The chat's agent is swapped: no other start of it meanwhile (a session exists once).
        let held = self.hold_opening(chat).ok_or("it is starting: rewind it when it has started")?;
        let r = self.rewind_held(chat, seq).await;
        self.release_opening(chat, held, r.as_ref().map(|_| ()).map_err(Clone::clone));
        r
    }

    async fn rewind_held(self: &Arc<Self>, chat: &SessionId, seq: u64) -> Result<SessionEntry, String> {
        let entry = self.sessions.read().await.iter().find(|e| &e.session_id == chat).cloned().ok_or("no such chat")?;
        if entry.archived_at.is_some() {
            return Err("an archived chat is restored before it is rewound".into());
        }
        let busy = matches!(entry.state, SessionState::Working | SessionState::WaitingOnYou | SessionState::Starting)
            || self.running.lock().unwrap().contains(chat.0.as_ref());
        if busy {
            return Err("it is mid-turn: rewind it when its turn has ended".into());
        }
        if let Some(app) = &entry.elsewhere {
            return Err(crate::machine::open_elsewhere_note(app));
        }
        let (spec, ran_in) = self.spec_for_chat(&entry)?;
        let def = spec.def();
        let (Some(fork), Some(rw)) = (def.fork.as_ref(), def.rewind.as_ref()) else { return Err(crate::agent::CANT_REWIND.into()) };
        // What was said elsewhere since it last ran here goes into its record first.
        self.sync_mirror(chat, false).await;
        // Its messages and turns only, never the whole record.
        let events = self.transcripts.read_messages(&chat.0);
        let at = crate::rewind::fork_point(&events, seq, rw.point)?;
        let to = crate::rewind::message_text(&events, seq);
        let record = crate::rewind::record_name(&chat.0, entry.branches.len());
        let left = entry.agent_session_id().clone();
        // The agent holding the conversation being left stops; that conversation is the earlier branch.
        if let Some(c) = self.connections.write().await.remove(chat) {
            drop(c);
            self.mirror_running_here(chat, false);
            self.restore_inflight_steers(chat.0.as_ref());
        }
        self.update_entry(chat, |e| e.state = SessionState::Starting).await;
        let open = match at.clone() {
            Some(point) => crate::agents::Open::Fork { from: left.clone(), then_load: Some(fork.then_load), at: Some(point), history: chat.clone() },
            None => crate::agents::Open::New,
        };
        let alias = crate::agents::Alias { chat: chat.clone(), rewind: Some((record.clone(), seq)), is_new: false };
        let (conn, fresh) = match AgentConnection::start(&spec, &entry.folder, self.clone(), open, Some(alias)).await {
            Ok(x) => x,
            Err(e) => {
                // Not rewound: its record whole again, shut down as the agent was stopped.
                self.transcripts.unrewind(&chat.0, &record);
                self.update_entry(chat, |e| e.state = SessionState::Closed).await;
                eprintln!("sessions: {} not rewound: {}", chat.0, e.0);
                return Err(e.0);
            }
        };
        let branch = wire::EarlierBranch { agent_session: left.clone(), record: record.clone(), seq, at: crate::now_rfc3339(), to };
        self.connections.write().await.insert(chat.clone(), conn);
        self.idle_touch(chat.0.as_ref());
        self.mirror_running_here(chat, true);
        let mut out = None;
        self.update_entry(chat, |e| {
            e.agent_session = Some(fresh.agent_session_id().clone());
            // The session it goes on in is in the folder its agent runs on now (nothing with the flag off).
            if ran_in.is_some() {
                e.ran_in = ran_in.clone();
            }
            e.branches.push(branch.clone());
            e.state = SessionState::Idle;
            e.modes = fresh.modes.clone().or(e.modes.clone());
            e.config_options = fresh.config_options.clone().or(e.config_options.clone());
            e.steering = fresh.steering;
            e.prompt_caps = fresh.prompt_caps.clone();
            // The new conversation's context is counted afresh.
            e.usage = None;
            out = Some(e.clone());
        })
        .await;
        if crate::memory_capture::is_pio_session(chat.0.as_ref()) {
            self.flush_sessions_now().await;
        }
        let _ = self.to_page.send(self.settings_msg());
        eprintln!("sessions: {} rewound to its message {seq}: goes on in {} (point {}); the earlier branch is {} ({})",
            chat.0, fresh.agent_session_id().0, at.map(|p| p.to_string()).unwrap_or_else(|| "none: a new session".into()), record, left.0);
        // The earlier branch goes to the memory now, like any conversation; the continuation at its turns' ends.
        let me = self.clone();
        let (chat2, b2) = (chat.clone(), branch);
        tokio::spawn(async move { me.capture_branch(&chat2, &b2).await });
        out.ok_or_else(|| "no such chat".into())
    }

    /// An earlier branch to the memory: a harness chat's as its own conversation (the store id of
    /// the agent session it was, its whole record then); a Claude or Codex chat's own file, as it is.
    async fn capture_branch(self: &Arc<Self>, chat: &SessionId, branch: &wire::EarlierBranch) {
        if !self.capturing_now() {
            return;
        }
        let Some(entry) = self.sessions.read().await.iter().find(|e| &e.session_id == chat).cloned() else { return };
        if crate::memory_capture::is_pio_session(&entry.session_id.0) {
            let branch_idx = entry
                .branches
                .iter()
                .position(|b| b.record == branch.record)
                .unwrap_or_else(|| entry.branches.len().saturating_sub(1));
            self.capture_pio_branch(&entry, branch_idx, branch).await;
            return;
        }
        let Some(def) = crate::agent::of_kind(entry.kind) else { return };
        let mem = self.memory_store.clone();
        let out = match crate::memory::capture_of(true, def) {
            Some(crate::agent::Capture::Record { .. }) => {
                let id = crate::memory::store_id(&entry.agent.0, &branch.agent_session.0);
                let _held = self.send_lock(&crate::memory::chat_lock_key(&id), "an earlier branch's send").await;
                crate::memory::send_branch(&mem, &self.state_dir, &entry, &id, &self.transcripts, &branch.record).await
            }
            Some(crate::agent::Capture::OwnFiles { label }) => {
                let mut was = entry.clone();
                was.agent_session = Some(branch.agent_session.clone());
                match self.own_file(&was).await {
                    Some(f) => {
                        let _held = self.send_lock(&crate::memory::lock_key_in(&self.registry.guard, label, &f), "an earlier branch's send").await;
                        crate::memory::send_file(&mem, label, &f).await
                    }
                    None => Err("its own file was not found".into()),
                }
            }
            None => return,
        };
        match out {
            Ok(a) => eprintln!("memory: {} (earlier branch {}) → {}: {}", chat.0, branch.record, crate::memory::store_name(mem.store.as_deref()), a.lines().next().unwrap_or("")),
            Err(e) => eprintln!("memory: {} (earlier branch {}) not captured: {}", chat.0, branch.record, e.lines().next().unwrap_or("")),
        }
    }

    /// The person's name for a chat; empty brings back the automatic one.
    /// A name given goes to the memory too, in the background.
    pub async fn rename(self: &Arc<Self>, session: &SessionId, name: Option<String>) {
        let name = name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty());
        let name = crate::features::unified_identity::sync_chat_rename_to_agent(
            self,
            session.0.as_ref(),
            name,
        )
        .await;
        let given = name.is_some();
        self.update_entry(session, |e| e.name = name).await;
        if given {
            let me = self.clone();
            let s = session.clone();
            tokio::spawn(async move { me.send_name(&s).await });
        }
    }

    /// Sync a Registered Agent's display name directly onto its bound active chat without re-entering
    /// the chat-to-agent hook (caller must NOT hold any sync locks).
    pub(crate) async fn sync_session_entry_name(&self, session: &SessionId, name: Option<String>) {
        self.update_entry(session, |e| e.name = name).await;
    }

    /// Sync a Registered Agent's icon directly onto its bound active chat without re-entering
    /// the chat-to-agent hook (caller must NOT hold any sync locks).
    pub(crate) async fn sync_session_entry_icon(
        &self,
        session: &SessionId,
        icon: Option<wire::icon::Icon>,
    ) {
        self.update_entry(session, |e| e.icon = icon).await;
    }

    /// The icon the person chose for a chat: one emoji of the bundled list, or a
    /// picture kept with the chat as pasted pictures are (`<state>/images/<chat>/<sha256>.<ext>`, served
    /// at `/images/<chat>/<file>`); `None` removes it. A value that is not one emoji, or bytes that are
    /// not a picture, are refused and the chat is left as it was. Every page hears of it, as of a rename;
    /// chat icons stay strictly local in Gateway (`sessions.json` and `state/images/`).
    pub async fn set_icon(self: &Arc<Self>, session: &SessionId, input: Option<wire::icon::IconInput>) -> Result<(), String> {
        use wire::icon::{Icon, IconInput};
        if !self.sessions.read().await.iter().any(|e| &e.session_id == session) {
            return Err("no such chat".into());
        }
        let icon = match input {
            None => None,
            Some(IconInput::Emoji(t)) => {
                let e = wire::icon::one_emoji(&t).ok_or_else(|| format!("“{}” is not one emoji", t.trim()))?;
                Some(Icon::Emoji(e.to_owned()))
            }
            Some(IconInput::Picture { mime, data }) => {
                use base64::Engine;
                let data = data.split_once(";base64,").map(|(_, d)| d).unwrap_or(&data);
                let bytes = base64::engine::general_purpose::STANDARD.decode(data.trim()).map_err(|_| "its bytes did not arrive whole".to_string())?;
                if bytes.len() as u64 > wire::MAX_IMAGE {
                    return Err(format!("over {} MB", wire::MAX_IMAGE / 1024 / 1024));
                }
                let real = crate::toolimages::mime_of_bytes(&bytes).ok_or_else(|| format!("that file is not a picture ({mime})"))?;
                let kept = crate::toolimages::keep_bytes(&self.state_dir.join("images"), session.0.as_ref(), &bytes, real).ok_or("the Gateway Service could not keep it")?;
                Some(Icon::Picture(kept.file))
            }
        };
        let icon = crate::features::unified_identity::sync_chat_icon_to_agent(
            self,
            session.0.as_ref(),
            icon.as_ref(),
        )
        .await;
        self.update_entry(session, |e| e.icon = icon).await;
        Ok(())
    }

    async fn update_entry(&self, session: &SessionId, f: impl FnOnce(&mut SessionEntry)) {
        self.mark_dirty();
        let mut list = self.sessions.write().await;
        if let Some(e) = list.iter_mut().find(|s| &s.session_id == session) {
            f(e);
        }
        self.publish_sessions(&list);
        drop(list);
    }

    pub async fn set_current_mode(&self, session: &SessionId, mode: &str) {
        let mode = mode.to_owned();
        self.update_entry(session, |e| {
            if let Some(m) = e.modes.as_mut() {
                m.current_mode_id = mode.into();
            }
        })
        .await;
    }

    /// A sub-agent was announced or changed state: keep it under its session for the rail. One that goes idle
    /// after its chat's turn ended leaves its commands still running as background commands.
    ///
    /// Returns whether the update is news: whether it changes what the Editor holds of the sub-agent (it is
    /// new, a new run, or its title, task or state changed). The protocol's `subagent_update` is an upsert
    /// of the child's current state, not an event: one that repeats the state already held changes nothing
    /// and is neither recorded nor drawn. That is how a load's current states come (the subagents RFD: after
    /// the `session/load` response, the agent sends each replayed child's current state; claude-agent-acp
    /// 0.106.0's `currentStates`): the same end the chat's record already holds, so not a new row.
    pub async fn subagent(&self, parent: &SessionId, update: &agent_client_protocol_schema::v1::SubagentUpdate) -> bool {
        use agent_client_protocol_schema::{MaybeUndefined, v1::StateUpdate};
        let news = self.list_subagent(parent, update).await;
        if news && matches!(update.state, MaybeUndefined::Value(StateUpdate::Idle(_))) && !self.running.lock().unwrap().contains(parent.0.as_ref()) {
            for n in self.left_running(parent).await {
                self.forward_note(n);
            }
        }
        news
    }

    async fn list_subagent(&self, parent: &SessionId, update: &agent_client_protocol_schema::v1::SubagentUpdate) -> bool {
        use agent_client_protocol_schema::{MaybeUndefined, v1::StateUpdate};
        let state = match &update.state {
            MaybeUndefined::Value(StateUpdate::Running(_)) => Some("running"),
            MaybeUndefined::Value(StateUpdate::Idle(_)) => Some("idle"),
            MaybeUndefined::Value(_) => Some("unknown"),
            _ => None,
        };
        let stop = match &update.state {
            MaybeUndefined::Value(StateUpdate::Idle(i)) => i
                .stop_reason
                .as_ref()
                .and_then(|r| serde_json::to_value(r).ok())
                .and_then(|v| v.get("stopReason").and_then(|x| x.as_str()).map(str::to_owned).or_else(|| v.as_str().map(str::to_owned))),
            _ => None,
        };
        let title = match &update.title {
            MaybeUndefined::Value(t) => Some(t.clone()),
            _ => None,
        };
        // A new task text is news to the page (it shows it on the card).
        let described = matches!(update.description, MaybeUndefined::Value(_));
        // Whether the agent lets the client cancel the child (the RFD: omitted means unchanged, `null` clears
        // the set, an object replaces it). Kept for Stop; not news to the page.
        let cancel = match &update.capabilities {
            MaybeUndefined::Value(c) => Some(c.cancel.is_some()),
            MaybeUndefined::Null => Some(false),
            MaybeUndefined::Undefined => None,
        };
        let child = update.session_id.clone();
        // An agent that finishes while no page shows its chat is counted until one does; one
        // that finishes in view, or in a load's replay, never is.
        let unnoticed = !self.starting(parent.0.as_ref()) && !self.is_showing(parent.0.as_ref()) && !self.loading.lock().unwrap().contains(parent.0.as_ref());
        // Sets the state the update gives; returns whether that changed the state held (a stop reason the
        // listing never had is learnt, not a change).
        let set_state = move |s: &mut SubagentEntry, st: &str, stop: &Option<String>| -> bool {
            let changed = s.state != st || (st == "idle" && stop.is_some() && s.stop.is_some() && s.stop != *stop);
            s.unseen = finished_unseen(&s.state, st, unnoticed, s.unseen);
            s.state = st.into();
            if st == "idle" {
                if stop.is_some() {
                    s.stop = stop.clone();
                }
            } else {
                s.stop = None;
            }
            changed
        };
        // The same agent picking up again (`<agent>:generation:<n>`): its row, working again.
        let base = wire::subagent_base(child.0.as_ref()).to_owned();
        if base != child.0.as_ref() {
            let mut known_run = false;
            let mut news = false;
            self.update_entry(parent, |e| {
                if let Some(s) = e.subagents.iter_mut().find(|s| s.is(&base)) {
                    known_run = true;
                    if !s.is(child.0.as_ref()) {
                        s.aliases.push(child.clone());
                        s.dismissed = false;
                        news = true;
                    }
                    if let Some(st) = state {
                        news |= set_state(s, st, &stop);
                    }
                    if let Some(c) = cancel {
                        s.cancel = c;
                    }
                }
            })
            .await;
            if known_run {
                return news || described || title.is_some();
            }
        }
        // The same sub-agent under another of its names (Claude's tool call or agent id) is
        // the entry already listed, with this name kept as an alias.
        let (kind, others, known, home) = {
            let list = self.sessions.read().await;
            let e = list.iter().find(|e| e.session_id == *parent);
            (
                e.map(|e| e.kind),
                e.map(|e| e.subagents.iter().map(|c| c.session_id.0.to_string()).collect::<Vec<_>>()).unwrap_or_default(),
                e.is_some_and(|e| e.subagents.iter().any(|c| c.is(child.0.as_ref()))),
                e.map(|e| self.home_for(e)).unwrap_or_else(crate::agent::home),
            )
        };
        let keyed = kind.and_then(crate::agent::of_kind).and_then(|d| d.subagents.as_ref()).is_some_and(|s| s.key.is_some());
        let same = if let (true, Some(kind)) = (keyed && !known && !others.is_empty(), kind) {
            let (pid, cid) = (parent.0.to_string(), child.0.to_string());
            let g = self.registry.guard.clone();
            tokio::task::spawn_blocking(move || {
                let key = crate::agent::subagent_key(&g, kind, &home, &pid, &cid)?;
                others.into_iter().find(|o| crate::agent::subagent_key(&g, kind, &home, &pid, o).as_deref() == Some(key.as_str()))
            })
            .await
            .ok()
            .flatten()
        } else {
            None
        };
        if let Some(main) = same {
            self.update_entry(parent, |e| {
                if let Some(s) = e.subagents.iter_mut().find(|s| s.session_id.0.as_ref() == main) {
                    s.aliases.push(child.clone());
                    if let Some(st) = state {
                        set_state(s, st, &stop);
                    }
                    if let Some(c) = cancel {
                        s.cancel = c;
                    }
                }
            })
            .await;
            return true;
        }
        let dismissed_before = self
            .dismissed
            .lock()
            .unwrap()
            .get(parent.0.as_ref())
            .is_some_and(|s| s.contains(child.0.as_ref()));
        let mut news = false;
        self.update_entry(parent, |e| match e.subagents.iter_mut().find(|s| s.is(child.0.as_ref())) {
            Some(s) => {
                if let Some(st) = state {
                    news |= set_state(s, st, &stop);
                }
                if let Some(t) = title {
                    news |= s.title != t;
                    s.title = t;
                }
                if let Some(c) = cancel {
                    s.cancel = c;
                }
                news |= described;
            }
            None => {
                news = true;
                e.subagents.push(SubagentEntry {
                    colour: Some((e.subagents.len() % 4) as u8),
                    dismissed: dismissed_before,
                    session_id: child,
                    title: title.unwrap_or_else(|| "sub-agent".into()),
                    state: state.unwrap_or("running").into(),
                    stop,
                    started_at: crate::now_rfc3339(),
                    aliases: vec![],
                    background: false,
                    unseen: false,
                    cancel: cancel.unwrap_or(false),
                })
            }
        })
        .await;
        // A parent this host does not list (none to update): pass it on as before.
        news || !self.sessions.read().await.iter().any(|e| e.session_id == *parent)
    }

    /// The sub-agents of `chat` not idle (working, or waiting on the person) whose agent lets the client cancel them (`capabilities.cancel`),
    /// each by the id of its newest run: what Stop cancels besides the chat's own turn.
    pub async fn cancellable_children(&self, chat: &SessionId) -> Vec<SessionId> {
        let list = self.sessions.read().await;
        list.iter()
            .find(|e| &e.session_id == chat)
            .map(|e| e.subagents.iter().filter(|c| c.cancel && c.state != "idle").map(SubagentEntry::latest).collect())
            .unwrap_or_default()
    }

    /// A card update the host made: recorded with its number and time, and sent to the pages.
    pub fn forward_note(&self, mut n: agent_client_protocol_schema::v1::SessionNotification) {
        self.idle_touch(n.session_id.0.as_ref());
        let at = crate::now_ms();
        let line_at = self.stamp_live_at(n.session_id.0.as_ref()).then(crate::now_rfc3339);
        let mut meta = n.meta.take().unwrap_or_default();
        meta.insert("agentChat".into(), serde_json::json!({ "at": at }));
        n.meta = Some(meta);
        let seq = self.transcripts.update_at(&n, line_at);
        if let Some(m) = n.meta.as_mut() {
            m.insert("agentChat".into(), serde_json::json!({ "seq": seq, "at": at }));
        }
        let _ = self.to_page.send(HostToPage::SessionUpdate(n));
    }

    /// A command card's news, from what the adapters send any client that asks for the
    /// terminal display: a card with a terminal on it (`_meta.terminal_info`, or terminal content) whose
    /// status says completed with no `terminal_exit` was handed off to the background (claude-agent-acp's
    /// background Bash); its `terminal_exit` is the command's end, whenever it comes. Returns the card's update
    /// carrying the background command's state (`compat::task_note`), when the command became one or one
    /// ended.
    pub async fn command_card(&self, n: &agent_client_protocol_schema::v1::SessionNotification) -> Option<agent_client_protocol_schema::v1::SessionNotification> {
        use agent_client_protocol_schema::v1::{SessionUpdate, ToolCallStatus};
        let (tc, title, status, meta, terminal) = match &n.update {
            SessionUpdate::ToolCall(t) => (t.tool_call_id.0.to_string(), Some(t.title.clone()), Some(t.status), t.meta.as_ref(), crate::compat::has_terminal(&t.content)),
            SessionUpdate::ToolCallUpdate(u) => (u.tool_call_id.0.to_string(), u.fields.title.clone(), u.fields.status, u.meta.as_ref(), u.fields.content.as_deref().is_some_and(crate::compat::has_terminal)),
            _ => return None,
        };
        let terminal = terminal
            || meta.is_some_and(|m| m.contains_key("terminal_info") || m.contains_key("terminal_exit"));
        let owner = n.session_id.0.to_string();
        // A load's replay (its chat's, or a sub-agent's within it) is history, not a command running now.
        if self.in_load(&owner).await {
            return None;
        }
        let key = (owner.clone(), tc.clone());
        let news = {
            let mut cards = self.terminals.lock().unwrap();
            if !cards.contains_key(&key) {
                if !terminal {
                    return None;
                }
                cards.insert(key.clone(), TermCard::default());
            }
            let card = cards.get_mut(&key)?;
            if let Some(t) = title.filter(|t| !t.trim().is_empty()) {
                card.title = t;
            }
            if status.is_some() {
                card.status = status;
            }
            if let Some(code) = crate::compat::terminal_exit(meta) {
                card.exited = true;
                let was_listed = card.listed;
                let already_terminal = matches!(card.status, Some(ToolCallStatus::Completed | ToolCallStatus::Failed))
                    || (was_listed && card.status.is_none());
                if already_terminal {
                    cards.remove(&key);
                } else if cards.len() > 256 {
                    cards.retain(|k, c| k == &key || !c.exited);
                }
                CardNews::Ended { code, failed: code.is_some_and(|c| c != 0) || status == Some(ToolCallStatus::Failed) }
            } else if status == Some(ToolCallStatus::Completed) {
                if card.exited {
                    cards.remove(&key);
                    return None;
                }
                if !card.listed {
                    card.listed = true;
                    CardNews::Background { title: card.title.clone() }
                } else {
                    return None;
                }
            } else if status == Some(ToolCallStatus::Failed) {
                let was_listed = card.listed;
                cards.remove(&key);
                if was_listed {
                    CardNews::Ended { code: None, failed: true }
                } else {
                    return None;
                }
            } else {
                return None;
            }
        };
        self.card_task(&owner, &tc, news).await
    }

    /// The commands a chat's turn left running: its own cards and those of its sub-agents that are
    /// done, still in progress with a terminal and no end, each listed as a background command. A sub-agent
    /// still working is running its own commands; they are listed if it ends with one still going. Their cards'
    /// updates.
    async fn left_running(&self, root: &SessionId) -> Vec<agent_client_protocol_schema::v1::SessionNotification> {
        use agent_client_protocol_schema::v1::ToolCallStatus;
        let subs: Vec<String> = self
            .sessions
            .read()
            .await
            .iter()
            .find(|e| &e.session_id == root)
            .map(|e| e.subagents.iter().filter(|c| c.state != "running").flat_map(|c| std::iter::once(c.session_id.0.to_string()).chain(c.aliases.iter().map(|a| a.0.to_string()))).collect())
            .unwrap_or_default();
        let open: Vec<(String, String, String)> = {
            let mut cards = self.terminals.lock().unwrap();
            let matches_root = |owner: &str| {
                owner == root.0.as_ref() || subs.iter().any(|s| s == owner || s == wire::subagent_base(owner))
            };
            // Prune exited cards for this turn's sessions so `self.terminals` never leaks if an
            // adapter emitted `terminal_exit` without a follow-up `Completed` notification.
            cards.retain(|(owner, _), c| !(c.exited && matches_root(owner)));
            cards
                .iter_mut()
                .filter(|((owner, _), c)| {
                    !c.listed
                        && !c.exited
                        && c.status == Some(ToolCallStatus::InProgress)
                        && matches_root(owner)
                })
                .map(|((owner, tc), c)| {
                    c.listed = true;
                    (owner.clone(), tc.clone(), c.title.clone())
                })
                .collect()
        };
        let mut notes = Vec::new();
        for (owner, tc, title) in open {
            if let Some(n) = self.card_task(&owner, &tc, CardNews::Background { title }).await {
                notes.push(n);
            }
        }
        notes
    }

    /// A background command's state kept in its chat's entry (the counts, the left list, a restart), under
    /// the chat whose agent or sub-agent runs it; its card's update when anything changed. The end of a
    /// command never listed (one that ran within its turn) is nothing here.
    async fn card_task(&self, owner: &str, tc: &str, news: CardNews) -> Option<agent_client_protocol_schema::v1::SessionNotification> {
        let base = wire::subagent_base(owner).to_owned();
        let mut list = self.sessions.write().await;
        let e = list.iter_mut().find(|e| e.session_id.0.as_ref() == owner || e.subagents.iter().any(|c| c.is(owner) || c.is(&base)))?;
        let root = e.session_id.0.to_string();
        let unnoticed = !self.starting(&root) && !self.is_showing(&root) && !self.loading.lock().unwrap().contains(&root);
        match news {
            CardNews::Background { title } => {
                if e.tasks.iter().any(|t| t.id == tc && t.running()) {
                    return None;
                }
                e.tasks.retain(|t| t.id != tc);
                e.tasks.push(wire::TaskEntry {
                    id: tc.to_owned(),
                    owner: owner.to_owned(),
                    tool_call_id: Some(tc.to_owned()),
                    name: if title.is_empty() { "background command".into() } else { title },
                    kind: String::new(),
                    state: "running".into(),
                    summary: None,
                    output_path: None,
                    exit_code: None,
                    started_at: crate::now_rfc3339(),
                    started_ms: crate::now_ms() as f64,
                    ended_ms: None,
                    unfollowed: false,
                    unseen: false,
                    dismissed: false,
                });
            }
            CardNews::Ended { code, failed } => {
                let t = e.tasks.iter_mut().find(|t| t.id == tc && t.running())?;
                t.state = if failed { "failed".into() } else { "completed".into() };
                t.exit_code = code;
                t.ended_ms = Some(crate::now_ms() as f64);
                t.unseen = unnoticed;
            }
        }
        let now = e.tasks.iter().find(|t| t.id == tc).cloned()?;
        self.publish_sessions(&list);
        drop(list);
        self.mark_dirty();
        task_notification(&now)
    }

    /// A permission request id for the page, unique across all agents.
    pub fn next_permission_id(&self) -> String {
        format!("perm-{}", self.permission_ids.fetch_add(1, Ordering::Relaxed))
    }

    /// Something happened in a session: bump it to the top, optionally change its state, and push
    /// the list if anything a page draws changed.
    pub async fn touch(&self, session: &SessionId, state: Option<SessionState>) {
        self.mark_dirty();
        let mut list = self.sessions.write().await;
        let Some(i) = list.iter().position(|s| &s.session_id == session) else { return };
        let mut entry = list.remove(i);
        let mut changed = i != 0 || state.is_some_and(|s| s != entry.state);
        if let Some(s) = state {
            entry.state = s;
        }
        entry.updated_at = crate::now_rfc3339();
        list.insert(0, entry);
        // A new turn: a fork and its original go by activity from now on.
        if state == Some(SessionState::Working) {
            changed |= crate::fork::release(&mut list, session.0.as_ref());
        }
        crate::fork::place(&mut list);
        // Only the moved chat's entry goes; the page places it at the top itself.
        if changed {
            self.publish_sessions(&list);
        }
        drop(list);
    }

    /// A chat's title is set once (`crate::title`): its placeholder (the first message) is replaced,
    /// by the agent's own placeholder or its first real title; a real title is never replaced by the agent,
    /// rewound or not. The host's own placeholder comes here too (`title_if_untitled`).
    pub async fn set_title(&self, session: &SessionId, title: String) {
        let Some(current) = self.sessions.read().await.iter().find(|s| &s.session_id == session).map(|e| e.title.clone()) else {
            return;
        };
        if current.as_deref() == Some(title.as_str()) {
            return;
        }
        if let Some(c) = current.clone() {
            let record = self.transcripts.path(session.0.as_ref());
            let placeholder = tokio::task::spawn_blocking(move || crate::title::is_placeholder(&c, &crate::title::read(&record).messages))
                .await
                .unwrap_or(false);
            if !placeholder {
                return;
            }
        }
        self.mark_dirty();
        let mut list = self.sessions.write().await;
        if let Some(e) = list.iter_mut().find(|s| &s.session_id == session && s.title == current) {
            // A rewound chat keeps its name: the fork its agent goes on in is titled after the
            // chat with " (fork)" by Claude's Agent SDK; that suffix isn't the chat's.
            let title = match (&e.agent_session, title.strip_suffix(" (fork)")) {
                (Some(_), Some(t)) => t.to_owned(),
                _ => title,
            };
            e.title = Some(title);
        }
        self.publish_sessions(&list);
        drop(list);
    }

    pub(crate) async fn add_session(&self, entry: SessionEntry, conn: AgentConnection) {
        self.mark_dirty();
        self.record_live_posture(&entry.session_id, conn.sandbox_active, conn.effective_posture);
        self.connections.write().await.insert(entry.session_id.clone(), conn);
        self.idle_touch(entry.session_id.0.as_ref());
        let mut list = self.sessions.write().await;
        list.insert(0, entry);
        crate::fork::place(&mut list);
        self.publish_sessions(&list);
        drop(list);
    }

    /// The folder a session (or a sub-agent of one) works in.
    pub async fn folder_of(&self, session: &str) -> Option<PathBuf> {
        self.sessions
            .read()
            .await
            .iter()
            .find(|s| s.session_id.0.as_ref() == session || s.subagents.iter().any(|c| c.is(session)))
            .map(|s| PathBuf::from(&s.folder.path))
    }

    pub(crate) async fn registry_msg(&self) -> HostToPage {
        let learned = self.agent_modes.lock().unwrap().clone();
        // Models and efforts: learned from chats here; a host with none yet reads its chats' last options.
        {
            let list = self.sessions.read().await.clone();
            for e in list.iter().rev() {
                if let Some(o) = &e.config_options {
                    if !self.agent_options.lock().unwrap().contains_key(&e.agent) && self.registry.get(&e.agent).is_some_and(|s| s.def().learns_options) {
                        self.learn_options(&e.agent, o);
                    }
                }
            }
        }
        let options = self.agent_options.lock().unwrap().clone();
        let reg = self.registry_now();
        let mut agents = reg.entries();
        // Each agent's folder, and its sign-in and what it can do as read in the folder it runs on now.
        let app = self.settings.lock().unwrap().get();
        for (a, spec) in agents.iter_mut().zip(reg.specs.iter()) {
            a.folder = self.agent_folders.shown(&self.registry.guard, spec.def(), &app);
        }
        // Signed in from ACP (step 7): each agent's sign-in and its "Signed in" line read again, now as it answered
        // over ACP (the guard's seam), with Pioneer's folder's command where it runs on it.
        for (a, spec) in agents.iter_mut().zip(reg.specs.iter()) {
            let login = a.folder.as_ref().filter(|f| f.pioneer).and_then(|f| f.login.clone());
            crate::registry::read_sign_in(&self.registry.guard, a, spec.def(), login.as_deref());
        }
        // Each agent's maker's links and note, from its agents.toml table.
        for a in &mut agents {
            a.guide = crate::guidance::guide(&a.id.0);
        }
        let caps_all = self.capabilities.lock().unwrap().all();
        let show_protocol_badge = self.flag_on(wire::devflags::SETTINGS_AGENTS_PROTOCOL_BADGE);
        for (a, spec) in agents.iter_mut().zip(reg.specs.iter()) {
            if a.modes.is_empty() {
                if let Some(m) = learned.get(&a.id) {
                    a.modes = m.clone();
                }
            }
            if let Some((m, e)) = options.get(&a.id) {
                a.models = m.clone();
                a.efforts = e.clone();
            }
            if let Some(c) = caps_all.get(&a.id.0) {
                a.observed_capabilities = Some(c.clone());
            }
            if show_protocol_badge {
                a.declared_protocol = Some(spec.def().acp_protocol.to_owned());
            }
        }
        //  (`agent-memory-label`): an agent whose chats go from this app's own record says the label its next post
        // goes under (`memory::spool_host_now`), wherever its entry's label is shown: its "Memory" line in Settings ›
        // Agents (the entry's words, "labelled <its label>" put right) and its memory label (Settings › Memory's
        // note). Off, or the same label: the entry's own, as before.
        for (a, spec) in agents.iter_mut().zip(reg.specs.iter()) {
            let def = spec.def();
            let Some(was) = def.memory.label().filter(|_| crate::memory::capture_of(true, def).is_some_and(|c| c.from_record())) else { continue };
            let now = crate::memory::spool_host_now(&self.memory_store, &a.id.0);
            if now == was {
                continue;
            }
            if let Some(line) = a.contract.iter_mut().find(|l| l.slot == crate::agent::Slot::Memory.key()) {
                line.says = line.says.replace(&format!("labelled {was}"), &format!("labelled {now}"));
            }
            if a.memory_label.is_some() {
                a.memory_label = Some(now);
            }
        }
        // A slot whose reader is faulty now, on its own line with the reason (`agent-slots-guarded`; nothing with it off).
        for (a, spec) in agents.iter_mut().zip(self.registry.specs.iter()) {
            // Past conversations from what it lists over ACP (`agent-acp-first`; as before with it off or unanswered).
            self.registry.guard.sessions_line(spec.def(), &mut a.contract);
            self.registry.guard.sessions_info(spec.def(), &mut a.sessions);
            // Fork from what it reported (`fork-from-report`; as before with it off or before it has reported).
            self.registry.guard.fork_line(spec.def(), &mut a.contract);
            self.registry.guard.mark_lines(spec.def(), &mut a.contract);
        }
        HostToPage::Registry(Registry {
            machine_folders: self.machine_folders.read().await.clone(),
            agents,
            recent_folders: self.recent_folders.read().await.clone(),
            homes: Self::homes(),
            dev_flags: self.dev_flags_snapshot(),
            prototype_catalog: wire::devflags::prototype_catalog(),
            agents_checked: self.agent_guidance.checks(),
            sources: crate::agent::source_looks(),
            read_only_sources: crate::agent::read_only_sources(),
        })
    }

    /// Whether a page `raw` the chat `session` named may be shown, and where it is (`vis`).
    pub async fn vis_check(&self, session: &str, raw: &str) -> Result<PathBuf, wire::shows::VisAnswer> {
        let folder = self.folder_of(session).await;
        let chat = self.settings.lock().unwrap().get().chat;
        let transcript = self.transcripts.path(session);
        let shows = self.vis_shows(session).await;
        let session = session.to_owned();
        let raw = raw.to_owned();
        let state = self.clone_vis_names(&session, transcript, &shows).await;
        tokio::task::spawn_blocking(move || crate::vis::check(&raw, &session, folder.as_deref(), &state, chat.pages_outside, &chat.pages_allowed, &shows))
            .await
            .unwrap_or_else(|_| Err(wire::shows::VisAnswer { state: "blocked".into(), why: "the host could not check it".into() }))
    }

    async fn clone_vis_names(&self, session: &str, transcript: PathBuf, shows: &crate::vis::Shows) -> std::collections::HashSet<String> {
        // The record is read once per chat, off the async threads.
        let vis = &self.vis;
        tokio::task::block_in_place(|| vis.names(session, &transcript, shows))
    }

    /// Whose pages a chat (or a sub-agent of one) names (B14): the chat's own agent's entry (by its agent's id, else
    /// its kind's).
    pub async fn vis_shows(&self, session: &str) -> crate::vis::Shows {
        let entry = self
            .sessions
            .read()
            .await
            .iter()
            .find(|s| s.session_id.0.as_ref() == session || s.subagents.iter().any(|c| c.is(session)))
            .map(|s| (s.agent.clone(), s.kind));
        let def = entry.and_then(|(agent, kind)| crate::agent::by_id(&agent.0).or_else(|| crate::agent::of_kind(kind)));
        crate::vis::Shows::of(def)
    }

    /// The folders this host knows: its chats', its recent ones, its projects'.
    pub async fn known_folders(&self) -> Vec<String> {
        let mut known: Vec<String> = self.sessions.read().await.iter().map(|e| e.folder.path.clone()).collect();
        known.extend(self.recent_folders.read().await.iter().map(|f| f.path.clone()));
        known.extend(self.workspace.lock().unwrap().store.projects.iter().flat_map(|p| p.folders.clone()));
        known
    }

    /// The agent working in a folder now, if any: a chat there mid-turn or waiting on you, or
    /// one of its agents still running. Its words for the page: `working:<agent>\x1f<chat>\x1f<session>`.
    pub async fn working_in(&self, folder: &std::path::Path) -> Option<String> {
        let here = folder.canonicalize().unwrap_or_else(|_| folder.to_path_buf());
        let list = self.sessions.read().await;
        let e = list.iter().find(|e| {
            let p = std::path::Path::new(&e.folder.path);
            p.canonicalize().unwrap_or_else(|_| p.to_path_buf()) == here
                && (matches!(e.state, wire::SessionState::Working | wire::SessionState::WaitingOnYou) || e.others_working())
        })?;
        let agent = e.agent.0.rsplit('/').next().unwrap_or("an agent").to_owned();
        Some(format!("working:{agent}\u{1f}{}\u{1f}{}", e.shown_name(), e.session_id.0))
    }

    /// The agent working in a folder or anywhere inside it that is still that folder's own (not a
    /// copy of the repository kept inside it, as Claude Code keeps its own), if any.
    pub async fn working_under(&self, folder: &std::path::Path) -> Option<String> {
        let here = folder.canonicalize().unwrap_or_else(|_| folder.to_path_buf());
        let list = self.sessions.read().await;
        let e = list.iter().find(|e| {
            if !(matches!(e.state, wire::SessionState::Working | wire::SessionState::WaitingOnYou) || e.agents_working() > 0) {
                return false;
            }
            let p = std::path::Path::new(&e.folder.path);
            let p = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
            p == here || (p.starts_with(&here) && crate::branches::top_of(&p).is_some_and(|t| t.canonicalize().unwrap_or(t) == here))
        })?;
        let agent = e.agent.0.rsplit('/').next().unwrap_or("an agent").to_owned();
        Some(format!("working:{agent}\u{1f}{}\u{1f}{}", e.shown_name(), e.session_id.0))
    }

    /// A folder's branch changed: every chat in it is told its new branch.
    pub async fn branch_changed(&self, folder: &std::path::Path) {
        let here = folder.canonicalize().unwrap_or_else(|_| folder.to_path_buf());
        let f = crate::folder(&here);
        self.mark_dirty();
        let mut list = self.sessions.write().await;
        for e in list.iter_mut() {
            let p = std::path::Path::new(&e.folder.path);
            if p.canonicalize().unwrap_or_else(|_| p.to_path_buf()) == here {
                e.folder.branch = f.branch.clone();
            }
        }
        self.publish_sessions(&list);
        drop(list);
    }

    async fn sessions_msg(&self) -> HostToPage {
        let list = self.sessions.read().await;
        let projected = self.project_for_page(&list);
        let mut p = self.published.lock().unwrap();
        let (before, full) = p.full(&projected);
        if let Some(m) = before {
            let _ = self.to_page.send(HostToPage::SessionsChanged(m));
        }
        HostToPage::Sessions(full)
    }

    /// The session list changed: every page is sent only what differs from what it holds (remote lag, item
    /// 65), never the whole list. Called with the list as it is now, its lock held, so changes go out in the
    /// order they were made.
    fn publish_sessions(&self, list: &[SessionEntry]) {
        let projected = self.project_for_page(list);
        let mut p = self.published.lock().unwrap();
        if let Some(m) = p.diff(&projected) {
            let _ = self.to_page.send(HostToPage::SessionsChanged(m));
        }
    }
}

/// Request extension populated by `guard_layer` recording whether the TCP peer is loopback.
#[derive(Clone, Copy)]
pub(crate) struct PeerLoopback(pub(crate) bool);

/// The routes: `/ws`, `/auth/*`, read-only asset routes, `/settings*`, `/lab/*`, and the static page.
pub fn router(state: Arc<HostState>, page_dir: PathBuf) -> Router {
    let pages = ServeDir::new(&page_dir).append_index_html_on_directories(true);
    let ticket_page_dir = page_dir.clone();
    Router::new()
        .route(WS_PATH, get(ws_upgrade))
        // Same-origin short-lived ticket endpoints (zero cookies).
        .route(
            "/auth/ws-ticket",
            axum::routing::post(move |s: State<Arc<HostState>>, ext: axum::Extension<PeerLoopback>, uri: axum::http::Uri, headers: axum::http::HeaderMap| {
                auth_ws_ticket(s, ext, uri, headers, ticket_page_dir.clone())
            }),
        )
        .route("/auth/asset-token", axum::routing::post(auth_asset_token))
        // Read-only subresource routes gated on short-lived HMAC-signed asset tokens (path prefix or `?at=`).
        .route("/files/t/{token}/{session}/{*path}", get(serve_file_token))
        .route("/files/{session}/{*path}", get(serve_file))
        .route("/folder-files/t/{token}/{folder}/{*path}", get(serve_folder_file_token))
        .route("/folder-files/{folder}/{*path}", get(serve_folder_file))
        .route("/images/agents/{agent_id}/{file}", get(serve_agent_image))
        .route("/images/{session}/{file}", get(serve_image))
        .route("/visualize/{session}", get(serve_vis))
        .route(crate::webmedia::PATH, get(serve_web_media))
        // The service tool every chat is given: MCP over HTTP, keyed per chat.
        .route("/mcp/{key}", axum::routing::post(services_serve::mcp_post).get(services_serve::mcp_get).delete(services_serve::mcp_delete))
        // Cooperative Rust build slot queue (narrow per-session token, loopback only, no Origin header, hard 256-byte cap).
        .route(
            "/build-slot/acquire",
            axum::routing::post(build_slot_acquire)
                .layer(axum::extract::DefaultBodyLimit::max(crate::build_queue::MAX_ACQUIRE_BODY_BYTES)),
        )
        // Owner-only build-queue status & slot release endpoints (never callable with build-slot token;
        // status accepts both GET for Bearer CLI/tests and POST for same-origin browser fetch with Origin header).
        .route("/api/build-queue/status", get(build_queue_status).post(build_queue_status))
        .route("/api/build-queue/release", axum::routing::post(build_queue_release))
        // Shared per-project kernel-confined Rust `sccache` status & clear endpoints (fail-closed 404 when OFF).
        .route("/api/sccache/status", get(sccache_status).post(sccache_status))
        .route("/api/sccache/clear", axum::routing::post(sccache_clear))
        // The settings calls: authenticated via Bearer `<settings-key>` (CLI) or exact same-origin browser request.
        .route("/settings", get(settings_all))
        .route("/settings/events", get(settings_events))
        .route("/settings/{key}", get(setting_get).put(setting_put).delete(setting_delete))
        // Isolated prototype feature RPC endpoints (fail-closed 404 when the prototype flag is OFF).
        .route(
            "/api/features/{flag}/{method}",
            get(crate::features::http_feature_get)
                .post(crate::features::http_feature_post)
                .put(crate::features::http_feature_put),
        )
        .merge(crate::features::feature_routes())
        .merge(crate::memory_backup::routes())
        // Non-production self-I/O diagnostic counter (`rchar` only, behind settings-key + scratch/test allow-list).
        .route("/_diag/io", get(diag_io))
        // Browser experiments (`/lab/<name>/`): dynamically resolved from `labs_dir`, gated on read-only asset tokens.
        .route("/lab", get(lab_index))
        .route("/lab/", get(lab_index))
        .route("/lab/t/{token}/{name}", get(lab_redirect_token))
        .route("/lab/t/{token}/{name}/", get(lab_entry_token))
        .route("/lab/t/{token}/{name}/{*path}", get(lab_asset_token))
        .route("/lab/{name}", get(lab_redirect))
        .route("/lab/{name}/", get(lab_entry))
        .route("/lab/{name}/{*path}", get(lab_asset))
        // The static Editor HTML/WASM shell (zero Set-Cookie, zero `<meta name="pioneer-render">`).
        .route("/", get({
            let dir = page_dir.clone();
            move || page_index(dir.clone())
        }))
        .route("/index.html", get({
            let dir = page_dir.clone();
            move || page_index(dir.clone())
        }))
        // Same-origin AudioWorklet module for dictation capture (loaded under strict `script-src 'self'`).
        .route("/assets/dictation-worklet.js", get({
            let dir = page_dir.clone();
            move || page_dictation_worklet(dir.clone())
        }))
        // The page's code and styles: precompressed (build.sh) when the browser takes it; a content-hashed asset
        // cached for good. index.html is never cached (page_index), so a new release's page names new asset files.
        .fallback_service(pages.precompressed_br().precompressed_gzip())
        .layer(axum::middleware::map_response(asset_cache))
        .layer(axum::middleware::from_fn_with_state(state.clone(), guard_layer))
        .with_state(state)
}

/// Whether a path is one of the page's content-hashed assets (`/assets/<name>-dxh<hash>.<ext>`, named by dx
/// from the file's content): the same name is always the same bytes, so it may be cached for good.
fn hashed_asset(path: &str) -> bool {
    path.strip_prefix("/assets/").is_some_and(|f| !f.contains('/') && f.rsplit_once('.').is_some_and(|(stem, _)| stem.rsplit_once("-dxh").is_some_and(|(_, h)| h.len() >= 8 && h.bytes().all(|b| b.is_ascii_hexdigit()))))
}

/// A content-hashed asset answered whole is cached for a year and never asked again (`immutable`);
/// any HTML response that did not already set a sandboxed preview CSP (including `ServeDir` fallthroughs
/// like `GET //` or `GET /%69ndex.html`) receives `SHELL_CSP`, `X-Frame-Options: DENY`, and
/// `Cache-Control: no-store`; all responses receive `X-Content-Type-Options: nosniff` and
/// `Referrer-Policy: no-referrer`.
async fn asset_cache(uri: axum::http::Uri, mut res: Response) -> Response {
    let is_html = res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.trim().to_ascii_lowercase().starts_with("text/html"));
    if is_html && !res.headers().contains_key(header::CONTENT_SECURITY_POLICY) {
        res.headers_mut().insert(header::CONTENT_SECURITY_POLICY, header::HeaderValue::from_static(SHELL_CSP));
        if !res.headers().contains_key(header::X_FRAME_OPTIONS) {
            res.headers_mut().insert(header::X_FRAME_OPTIONS, header::HeaderValue::from_static("DENY"));
        }
        res.headers_mut().insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
    }
    if hashed_asset(uri.path()) && res.status().is_success() && !res.headers().contains_key(header::CACHE_CONTROL) {
        res.headers_mut().insert(header::CACHE_CONTROL, header::HeaderValue::from_static("private, max-age=31536000, immutable"));
    }
    if !res.headers().contains_key(header::X_CONTENT_TYPE_OPTIONS) {
        res.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS, header::HeaderValue::from_static("nosniff"));
    }
    if !res.headers().contains_key(header::REFERRER_POLICY) {
        res.headers_mut().insert(header::REFERRER_POLICY, header::HeaderValue::from_static("no-referrer"));
    }
    res
}

fn no_store_json(status: StatusCode, v: serde_json::Value) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        v.to_string(),
    )
        .into_response()
}

/// Extract `<script type="module" src="...">` from `<page_dir>/index.html` so reconnect detects upgrades.
async fn page_module_script(page_dir: &std::path::Path) -> Option<String> {
    let html = tokio::fs::read_to_string(page_dir.join("index.html")).await.ok()?;
    let mut rest = html.as_str();
    while let Some(i) = rest.find("<script") {
        rest = &rest[i + 7..];
        let Some(end) = rest.find('>') else { break };
        let attrs = &rest[..end];
        if attrs.contains("type=\"module\"") || attrs.contains("type='module'") {
            for pat in ["src=\"", "src='"] {
                if let Some(si) = attrs.find(pat) {
                    let q = pat.as_bytes()[pat.len() - 1] as char;
                    let after = &attrs[si + pat.len()..];
                    if let Some(val) = after.split(q).next()
                        && !val.is_empty()
                    {
                        return Some(val.to_owned());
                    }
                }
            }
        }
        rest = &rest[end + 1..];
    }
    None
}

/// `POST /auth/ws-ticket`: verify strict same-origin `(host, port)` `Origin` + `Sec-Fetch-Site != cross-site`,
/// then mint a single-use 30 s `/ws` ticket, a short-lived read-only `asset_token`, a dedicated `media_token`,
/// a fresh `render_mark`, and the current page module `script` path. Zero `Set-Cookie`.
async fn auth_ws_ticket(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
    page_dir: PathBuf,
) -> Response {
    let (host, origin) = match state.guard.check_same_origin_post_for_peer(&uri, &headers, peer_loopback) {
        Ok(pair) => pair,
        Err(code) => return no_store_json(code, serde_json::json!({ "error": "forbidden" })),
    };
    let ticket = state.guard.mint_ws_ticket(&host, &origin);
    let (asset_token, asset_exp) = state.guard.mint_asset_token();
    let (media_token, media_exp) = state.guard.mint_media_token();
    let render_mark = state.confirms.lock().unwrap().render_mark();
    let script = page_module_script(&page_dir).await;
    no_store_json(
        StatusCode::OK,
        serde_json::json!({
            "ticket": ticket,
            "asset_token": asset_token,
            "asset_exp": asset_exp,
            "media_token": media_token,
            "media_exp": media_exp,
            "render_mark": render_mark,
            "script": script,
        }),
    )
}

/// `POST /auth/asset-token`: refresh a same-origin browser's short-lived read-only `asset_token` and dedicated `media_token`. Zero `Set-Cookie`.
async fn auth_asset_token(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
) -> Response {
    if let Err(code) = state.guard.check_same_origin_post_for_peer(&uri, &headers, peer_loopback) {
        return no_store_json(code, serde_json::json!({ "error": "forbidden" }));
    }
    let (asset_token, asset_exp) = state.guard.mint_asset_token();
    let (media_token, media_exp) = state.guard.mint_media_token();
    no_store_json(
        StatusCode::OK,
        serde_json::json!({
            "asset_token": asset_token,
            "asset_exp": asset_exp,
            "media_token": media_token,
            "media_exp": media_exp,
        }),
    )
}

/// Strict Content-Security-Policy for the Editor shell (`/` and `/index.html`):
/// zero `'unsafe-inline'` or `'unsafe-eval'` in `script-src` while allowing WASM compilation
/// (`'wasm-unsafe-eval'`), WebSockets, media/images, and Browser pane iframes.
pub const SHELL_CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; connect-src 'self' ws: wss: data: blob:; frame-src 'self' http: https:; frame-ancestors 'none'; object-src 'none'; base-uri 'self'";

/// Serve the Editor's static HTML/WASM shell uncached with strict CSP/framing headers,
/// zero `Set-Cookie`, and zero `<meta name="pioneer-render">`.
async fn page_index(dir: PathBuf) -> Response {
    let Ok(bytes) = tokio::fs::read(dir.join("index.html")).await else {
        return (StatusCode::NOT_FOUND, "no page").into_response();
    };
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_SECURITY_POLICY, SHELL_CSP),
            (header::X_FRAME_OPTIONS, "DENY"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        bytes,
    )
        .into_response()
}

/// Serve the Editor's same-origin `AudioWorklet` module with `application/javascript`,
/// `Cache-Control: no-store`, `X-Content-Type-Options: nosniff`, and `Referrer-Policy: no-referrer`.
async fn page_dictation_worklet(dir: PathBuf) -> Response {
    let Ok(bytes) = tokio::fs::read(dir.join("assets/dictation-worklet.js")).await else {
        return (StatusCode::NOT_FOUND, "no dictation worklet").into_response();
    };
    (
        [
            (header::CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        bytes,
    )
        .into_response()
}

/// Strict validation for `/lab/<name>/`: `[a-zA-Z0-9_-]{1,80}`.
fn valid_lab_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 80 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Reject any relative lab asset path containing `..`, `\0`, backslashes, or a leading `/`.
fn valid_lab_rel_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') || path.contains('\0') || path.contains('\\') {
        return false;
    }
    if path.split('/').any(|seg| seg == "..") {
        return false;
    }
    !std::path::Path::new(path)
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_)))
}

/// Resolve `<labs_dir>/<name>` dynamically (supporting symlinks to local project `dist/` directories).
async fn resolve_lab_root(labs_dir: &std::path::Path, name: &str) -> Result<PathBuf, StatusCode> {
    if !valid_lab_name(name) {
        return Err(StatusCode::FORBIDDEN);
    }
    let candidate = labs_dir.join(name);
    let lab_root = tokio::fs::canonicalize(&candidate).await.map_err(|_| StatusCode::NOT_FOUND)?;
    let meta = tokio::fs::metadata(&lab_root).await.map_err(|_| StatusCode::NOT_FOUND)?;
    if !meta.is_dir() {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(lab_root)
}

/// MIME types for static files served inside `/lab/<name>/`.
fn lab_content_type(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("txt") => "text/plain; charset=utf-8",
        Some("map") => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn lab_forbidden(state: &HostState, headers: &axum::http::HeaderMap) -> Response {
    (
        StatusCode::FORBIDDEN,
        [
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::CONTENT_SECURITY_POLICY, state.guard.files_csp_for_headers(headers)),
            (header::REFERRER_POLICY, "no-referrer".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
        "missing asset token",
    )
        .into_response()
}

/// `GET /lab` and `GET /lab/`: list valid subdirectories dynamically (gated on read-only `?at=` asset token).
async fn lab_index(State(state): State<Arc<HostState>>, headers: axum::http::HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let Some(labs_dir) = &state.labs_dir else {
        return (StatusCode::NOT_FOUND, "labs disabled").into_response();
    };
    let Some(token) = q.get("at").filter(|t| state.guard.verify_asset_token(t)) else {
        return lab_forbidden(&state, &headers);
    };
    let mut names: Vec<String> = Vec::new();
    if let Ok(mut rd) = tokio::fs::read_dir(labs_dir).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
            if !valid_lab_name(&name) {
                continue;
            }
            if tokio::fs::metadata(entry.path()).await.is_ok_and(|m| m.is_dir()) {
                names.push(name);
            }
        }
    }
    names.sort();
    let items = if names.is_empty() {
        "<p>No labs found.</p>".to_owned()
    } else {
        let mut s = String::from("<ul>\n");
        for name in &names {
            s.push_str(&format!("  <li><a href=\"/lab/t/{token}/{name}/\">{name}</a></li>\n"));
        }
        s.push_str("</ul>");
        s
    };
    let html = format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>Pioneer Labs</title>\n</head>\n<body>\n<h1>Pioneer Labs</h1>\n{items}\n</body>\n</html>\n"
    );
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8".to_owned()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::CONTENT_SECURITY_POLICY, state.guard.files_csp_for_headers(&headers)),
            (header::REFERRER_POLICY, "no-referrer".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
        html,
    )
        .into_response()
}

/// `GET /lab/t/{token}/{name}`: redirect to `/lab/t/{token}/{name}/` so relative asset URLs resolve cleanly.
async fn lab_redirect_token(State(state): State<Arc<HostState>>, headers: axum::http::HeaderMap, UrlPath((token, name)): UrlPath<(String, String)>) -> Response {
    if state.labs_dir.is_none() {
        return (StatusCode::NOT_FOUND, "labs disabled").into_response();
    }
    if !state.guard.verify_asset_token(&token) {
        return lab_forbidden(&state, &headers);
    }
    if !valid_lab_name(&name) {
        return (StatusCode::FORBIDDEN, "invalid lab name").into_response();
    }
    (
        StatusCode::TEMPORARY_REDIRECT,
        [
            (header::LOCATION, format!("/lab/t/{token}/{name}/")),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::CONTENT_SECURITY_POLICY, state.guard.files_csp_for_headers(&headers)),
            (header::REFERRER_POLICY, "no-referrer".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
    )
        .into_response()
}

/// `GET /lab/{name}?at=<token>`: redirect to `/lab/t/{token}/{name}/` so relative asset URLs resolve cleanly.
async fn lab_redirect(State(state): State<Arc<HostState>>, headers: axum::http::HeaderMap, UrlPath(name): UrlPath<String>, Query(q): Query<HashMap<String, String>>) -> Response {
    if state.labs_dir.is_none() {
        return (StatusCode::NOT_FOUND, "labs disabled").into_response();
    }
    let Some(token) = q.get("at").filter(|t| state.guard.verify_asset_token(t)) else {
        return lab_forbidden(&state, &headers);
    };
    if !valid_lab_name(&name) {
        return (StatusCode::FORBIDDEN, "invalid lab name").into_response();
    }
    (
        StatusCode::TEMPORARY_REDIRECT,
        [
            (header::LOCATION, format!("/lab/t/{token}/{name}/")),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::CONTENT_SECURITY_POLICY, state.guard.files_csp_for_headers(&headers)),
            (header::REFERRER_POLICY, "no-referrer".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
    )
        .into_response()
}

/// Serve a lab HTML file statically inside an opaque sandboxed CSP without injecting `pioneer-render`.
async fn serve_static_lab_html(state: &HostState, headers: &axum::http::HeaderMap, path: &std::path::Path) -> Response {
    let Ok(bytes) = tokio::fs::read(path).await else {
        return (StatusCode::NOT_FOUND, "no page").into_response();
    };
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8".to_owned()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::CONTENT_SECURITY_POLICY, state.guard.files_csp_for_headers(headers)),
            (header::REFERRER_POLICY, "no-referrer".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
        bytes,
    )
        .into_response()
}

async fn lab_entry_inner(state: &Arc<HostState>, headers: &axum::http::HeaderMap, name: &str) -> Response {
    let Some(labs_dir) = &state.labs_dir else {
        return (StatusCode::NOT_FOUND, "labs disabled").into_response();
    };
    let lab_root = match resolve_lab_root(labs_dir, name).await {
        Ok(r) => r,
        Err(code) => return (code, "lab not available").into_response(),
    };
    let Ok(index_file) = tokio::fs::canonicalize(lab_root.join("index.html")).await else {
        return (StatusCode::NOT_FOUND, "no page").into_response();
    };
    if !index_file.starts_with(&lab_root) {
        return (StatusCode::FORBIDDEN, "outside lab root").into_response();
    }
    if !tokio::fs::metadata(&index_file).await.is_ok_and(|m| m.is_file()) {
        return (StatusCode::NOT_FOUND, "no page").into_response();
    }
    serve_static_lab_html(state, headers, &index_file).await
}

/// `GET /lab/t/{token}/{name}/`: serve `<lab_root>/index.html` statically inside an opaque sandboxed CSP.
async fn lab_entry_token(State(state): State<Arc<HostState>>, headers: axum::http::HeaderMap, UrlPath((token, name)): UrlPath<(String, String)>) -> Response {
    if state.labs_dir.is_none() {
        return (StatusCode::NOT_FOUND, "labs disabled").into_response();
    }
    if !state.guard.verify_asset_token(&token) {
        return lab_forbidden(&state, &headers);
    }
    lab_entry_inner(&state, &headers, &name).await
}

/// `GET /lab/{name}/?at=<token>`: serve `<lab_root>/index.html` statically inside an opaque sandboxed CSP.
async fn lab_entry(State(state): State<Arc<HostState>>, headers: axum::http::HeaderMap, UrlPath(name): UrlPath<String>, Query(q): Query<HashMap<String, String>>) -> Response {
    if state.labs_dir.is_none() {
        return (StatusCode::NOT_FOUND, "labs disabled").into_response();
    }
    if !q.get("at").is_some_and(|t| state.guard.verify_asset_token(t)) {
        return lab_forbidden(&state, &headers);
    }
    lab_entry_inner(&state, &headers, &name).await
}

async fn lab_asset_inner(state: &Arc<HostState>, headers: &axum::http::HeaderMap, name: &str, path: &str) -> Response {
    let Some(labs_dir) = &state.labs_dir else {
        return (StatusCode::NOT_FOUND, "labs disabled").into_response();
    };
    let lab_root = match resolve_lab_root(labs_dir, name).await {
        Ok(r) => r,
        Err(code) => return (code, "lab not available").into_response(),
    };
    if !valid_lab_rel_path(path) {
        return (StatusCode::FORBIDDEN, "invalid path").into_response();
    }
    let Ok(canonical_file) = tokio::fs::canonicalize(lab_root.join(path)).await else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    if !canonical_file.starts_with(&lab_root) {
        return (StatusCode::FORBIDDEN, "outside lab root").into_response();
    }
    if !tokio::fs::metadata(&canonical_file).await.is_ok_and(|m| m.is_file()) {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    if path == "index.html" || path.ends_with("/index.html") {
        return serve_static_lab_html(state, headers, &canonical_file).await;
    }
    let Ok(bytes) = tokio::fs::read(&canonical_file).await else {
        return (StatusCode::NOT_FOUND, "not readable").into_response();
    };
    (
        [
            (header::CONTENT_TYPE, lab_content_type(&canonical_file).to_owned()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::CONTENT_SECURITY_POLICY, state.guard.files_csp_for_headers(headers)),
            (header::REFERRER_POLICY, "no-referrer".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
        bytes,
    )
        .into_response()
}

/// `GET /lab/t/{token}/{name}/{*path}`: serve static files inside `<lab_root>`, sandboxed and uncached.
async fn lab_asset_token(State(state): State<Arc<HostState>>, headers: axum::http::HeaderMap, UrlPath((token, name, path)): UrlPath<(String, String, String)>) -> Response {
    if state.labs_dir.is_none() {
        return (StatusCode::NOT_FOUND, "labs disabled").into_response();
    }
    if !state.guard.verify_asset_token(&token) {
        return lab_forbidden(&state, &headers);
    }
    lab_asset_inner(&state, &headers, &name, &path).await
}

/// `GET /lab/{name}/{*path}?at=<token>`: serve static files inside `<lab_root>`, sandboxed and uncached.
async fn lab_asset(State(state): State<Arc<HostState>>, headers: axum::http::HeaderMap, UrlPath((name, path)): UrlPath<(String, String)>, Query(q): Query<HashMap<String, String>>) -> Response {
    if state.labs_dir.is_none() {
        return (StatusCode::NOT_FOUND, "labs disabled").into_response();
    }
    if !q.get("at").is_some_and(|t| state.guard.verify_asset_token(t)) {
        return lab_forbidden(&state, &headers);
    }
    lab_asset_inner(&state, &headers, &name, &path).await
}

fn settings_json(status: u16, v: serde_json::Value) -> Response {
    (axum::http::StatusCode::from_u16(status).unwrap_or(axum::http::StatusCode::OK), axum::Json(v)).into_response()
}

fn settings_refused(r: crate::settings::Refusal) -> Response {
    let (status, v) = r.answer();
    settings_json(status, v)
}

/// Explicit non-production allow-list for `GET /_diag/io`: enabled ONLY on `scratch` and `test` instances,
/// fail-closed (`false`) on `production` and standalone release installs (`None`).
fn diag_io_allowed_for_instance(instance: Option<&str>) -> bool {
    matches!(instance, Some("scratch" | "test"))
}

/// Strict scratch-only check for test-harness timer floors (Test Plan v5 Drop 4, Lock-In #2):
/// matches ONLY `Some("scratch")`, failing closed (`false`) on `production`, `test`, and standalone `None`.
fn is_scratch_instance(instance: Option<&str>) -> bool {
    matches!(instance, Some("scratch"))
}

fn sessions_save_interval(instance: Option<&str>) -> std::time::Duration {
    if is_scratch_instance(instance) {
        std::time::Duration::from_millis(200)
    } else {
        std::time::Duration::from_secs(2)
    }
}

/// Probe an agent's sign-in status, always trying the unmodified environment first so desktop
/// keyrings are never disturbed. If try 1 returns `SignedOut` (-32000) and the manifest declares
/// `[auth].retry_env` whose keys are not already present in `base_env` or the process environment,
/// retries once with `retry_env` appended and returns `latched = true` only when that retry
/// succeeds (`SignedIn`). Otherwise performs the standard single startup retry.
fn probe_sign_in_with_retry<F, G>(
    def: &'static crate::agent::AgentDef,
    base_env: &[(String, String)],
    process_has_key: G,
    mut run_probe: F,
) -> (crate::agent::ask::Asked, bool)
where
    F: FnMut(&[(String, String)], bool) -> crate::agent::ask::Asked,
    G: Fn(&str) -> bool,
{
    let first = run_probe(base_env, false);
    if first.answer != crate::agent::ask::Answer::SignedOut {
        return (first, false);
    }
    let retry_env = def.signs_in.map(|s| s.retry_env).unwrap_or(&[]);
    let can_retry_env = !retry_env.is_empty()
        && retry_env
            .iter()
            .all(|(k, _)| !base_env.iter().any(|(ek, _)| ek == k) && !process_has_key(k));
    if can_retry_env {
        let mut alt_env = base_env.to_vec();
        for &(k, v) in retry_env {
            alt_env.push((k.to_owned(), v.to_owned()));
        }
        let second = run_probe(&alt_env, false);
        let latched = second.answer == crate::agent::ask::Answer::SignedIn;
        return (second, latched);
    }
    let second = run_probe(base_env, true);
    (second, false)
}

fn memory_sweep_min_secs(instance: Option<&str>) -> u64 {
    if is_scratch_instance(instance) { 2 } else { 10 }
}

/// Polling cadence for the background user-service watcher: 1 s while any service is still starting
/// or on `scratch`, otherwise 3 s (with full reconciliation across stopped/exited rows every 60 s).
fn services_poll_interval(instance: Option<&str>, has_starting: bool) -> std::time::Duration {
    if is_scratch_instance(instance) || has_starting {
        std::time::Duration::from_secs(1)
    } else {
        std::time::Duration::from_secs(3)
    }
}

const SERVICES_FULL_RECONCILE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// `GET /_diag/io`: non-production read-only diagnostic endpoint returning this Gateway process's
/// `rchar` byte counter (nullable if `/proc/self/io` is unavailable) alongside authoritative
/// `startup_probes_pending` and `background_probes_pending` counters. Requires both non-prod instance
/// (`scratch` or `test`) and `state.guard.check_secret(&headers)` (`settings-key` Bearer token).
/// Never emits `Set-Cookie`.
async fn diag_io(State(state): State<Arc<HostState>>, headers: axum::http::HeaderMap) -> Response {
    if !state.diag_io_allowed {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    if !state.guard.check_secret(&headers) {
        return (StatusCode::FORBIDDEN, "forbidden").into_response();
    }
    let rchar = crate::sandbox::self_io_rchar();
    let startup_probes_pending = state.startup_probes_pending.load(Ordering::Acquire);
    let background_probes_pending = state.background_probes_pending.load(Ordering::Acquire);
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        serde_json::json!({
            "rchar": rchar,
            "startup_probes_pending": startup_probes_pending,
            "background_probes_pending": background_probes_pending,
        })
        .to_string(),
    )
        .into_response()
}

fn settings_auth_error(err: (StatusCode, &'static str, String)) -> Response {
    let (code, kind, message) = err;
    no_store_json(code, serde_json::json!({ "error": kind, "message": message, "detail": null }))
}

/// `GET /settings`: every setting in the Gateway Service's list.
async fn settings_all(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
) -> Response {
    if let Err(e) = state.guard.check_settings_auth_for_peer(&uri, &headers, peer_loopback) {
        return settings_auth_error(e);
    }
    let v = state.settings.lock().unwrap().answer();
    no_store_json(StatusCode::OK, v)
}

/// `POST /build-slot/acquire`: cooperative Rust build-slot lease stream for `shims/cargo`.
///
/// Security invariants:
/// - Loopback peer only; refuses ANY request carrying an `Origin` header (`403`).
/// - Strict 256-byte body cap (`413`) and `deny_unknown_fields` (`token`, `subcommand`, `reclaim` only).
/// - Narrow per-session `PIONEER_BUILD_SLOT_TOKEN` verified in constant time (75 ms delay on mismatch).
/// - Per-token & global open-connection caps; instant `Drop` EOF slot release on client disconnect.
async fn build_slot_acquire(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if !peer_loopback || headers.contains_key(header::ORIGIN) {
        return (StatusCode::FORBIDDEN, "forbidden").into_response();
    }
    if body.len() > crate::build_queue::MAX_ACQUIRE_BODY_BYTES {
        return (StatusCode::PAYLOAD_TOO_LARGE, "body too large").into_response();
    }
    let req: crate::build_queue::AcquireRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(_) => return (StatusCode::BAD_REQUEST, "invalid request").into_response(),
    };
    let Some(subcommand) = crate::build_queue::sanitize_subcommand(&req.subcommand) else {
        return (StatusCode::BAD_REQUEST, "invalid subcommand").into_response();
    };
    let Some(info) = state.build_queue.verify_token(&req.token) else {
        tokio::time::sleep(std::time::Duration::from_millis(75)).await;
        return (StatusCode::UNAUTHORIZED, "invalid token").into_response();
    };
    let Some(conn_guard) = state.build_queue.track_connection(&req.token) else {
        return (StatusCode::TOO_MANY_REQUESTS, "too many open connections").into_response();
    };

    let pool = Arc::clone(&state.build_queue);
    let outcome = pool.try_acquire_or_enqueue(&info, subcommand, req.reclaim);
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(8);

    tokio::spawn(async move {
        let _conn = conn_guard;
        let lease_guard = match outcome {
            crate::build_queue::AcquireOutcome::Granted { guard, jobs } => {
                let line = format!("{{\"granted\":true,\"jobs\":{jobs}}}\n");
                if tx.send(Ok(axum::body::Bytes::from(line))).await.is_err() {
                    return;
                }
                guard
            }
            crate::build_queue::AcquireOutcome::Queued {
                mut waiter_guard,
                position,
                rx: mut wait_rx,
            } => {
                let qline = format!("{{\"queued\":true,\"position\":{position}}}\n");
                if tx.send(Ok(axum::body::Bytes::from(qline))).await.is_err() {
                    return;
                }
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(10));
                tick.tick().await;
                let (lease_id, jobs) = loop {
                    tokio::select! {
                        res = &mut wait_rx => match res {
                            Ok(pair) => {
                                waiter_guard.disarm();
                                break pair;
                            }
                            Err(_) => return,
                        },
                        _ = tick.tick() => {
                            pool.sweep_expired();
                            if tx.send(Ok(axum::body::Bytes::from_static(b"\n"))).await.is_err() {
                                return;
                            }
                        }
                        _ = tx.closed() => return,
                    }
                };
                let guard = pool.wrap_granted_lease(lease_id);
                let gline = format!("{{\"granted\":true,\"jobs\":{jobs}}}\n");
                if tx.send(Ok(axum::body::Bytes::from(gline))).await.is_err() {
                    return;
                }
                guard
            }
        };

        // Hold the slot until the client disconnects (EOF -> `tx.closed()`) or max-hold sweeps it.
        let _lease = lease_guard;
        let mut keepalive = tokio::time::interval(std::time::Duration::from_secs(15));
        keepalive.tick().await;
        loop {
            tokio::select! {
                _ = keepalive.tick() => {
                    pool.sweep_expired();
                    if tx.send(Ok(axum::body::Bytes::from_static(b"\n"))).await.is_err() {
                        break;
                    }
                }
                _ = tx.closed() => break,
            }
        }
    });

    let stream = futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .header(header::CACHE_CONTROL, "no-store")
        .body(axum::body::Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// `GET /api/build-queue/status`: owner-only build queue snapshot with server-side Privacy Mode masking.
async fn build_queue_status(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
) -> Response {
    use crate::build_queue::BuildScheduler;
    if let Err(e) = state.guard.check_settings_auth_for_peer(&uri, &headers, peer_loopback) {
        return settings_auth_error(e);
    }
    let any_safe_share = state
        .workspace
        .lock()
        .unwrap()
        .store
        .windows
        .values()
        .any(|w| w.safe_share);
    let private_sessions: std::collections::HashSet<String> = {
        let ws = state.workspace.lock().unwrap();
        ws.store
            .projects
            .iter()
            .filter(|p| p.private)
            .flat_map(|p| p.chats.iter().cloned())
            .collect()
    };
    let snap = state
        .build_queue
        .snapshot(&|sid| any_safe_share && private_sessions.contains(sid));
    no_store_json(StatusCode::OK, serde_json::to_value(snap).unwrap_or_default())
}

async fn sccache_status(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
) -> Response {
    if let Err(e) = state.guard.check_settings_auth_for_peer(&uri, &headers, peer_loopback) {
        return settings_auth_error(e);
    }
    if state.require_flag(wire::devflags::RUST_PROJECT_SCCACHE).is_err() {
        return no_store_json(StatusCode::NOT_FOUND, serde_json::json!({ "error": "not_found" }));
    }
    let gov_settings = state.settings.lock().unwrap().get().governance;
    let pool = Arc::clone(&state.sccache_pool);
    let snap = tokio::task::spawn_blocking(move || {
        pool.sweep_idle_and_enforce_caps(gov_settings.sccache_global_cap_gb);
        pool.status_snapshot(&gov_settings)
    })
    .await
    .unwrap_or_default();
    no_store_json(StatusCode::OK, serde_json::to_value(snap).unwrap_or_default())
}

async fn sccache_clear(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
) -> Response {
    if let Err(e) = state.guard.check_settings_auth_for_peer(&uri, &headers, peer_loopback) {
        return settings_auth_error(e);
    }
    if state.require_flag(wire::devflags::RUST_PROJECT_SCCACHE).is_err() {
        return no_store_json(StatusCode::NOT_FOUND, serde_json::json!({ "error": "not_found" }));
    }
    let gov_settings = state.settings.lock().unwrap().get().governance;
    let pool = Arc::clone(&state.sccache_pool);
    let snap = tokio::task::spawn_blocking(move || pool.clear_all_and_stop(&gov_settings))
        .await
        .unwrap_or_default();
    no_store_json(StatusCode::OK, serde_json::to_value(snap).unwrap_or_default())
}

#[derive(serde::Deserialize)]
struct ReleaseSlotReq {
    #[serde(default)]
    lease_id: Option<u64>,
}

/// `POST /api/build-queue/release`: owner-only slot release (never kills the running build).
async fn build_queue_release(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    use crate::build_queue::BuildScheduler;
    if let Err(e) = state.guard.check_settings_auth_for_peer(&uri, &headers, peer_loopback) {
        return settings_auth_error(e);
    }
    let req: ReleaseSlotReq = if body.is_empty() {
        ReleaseSlotReq { lease_id: None }
    } else {
        match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(_) => return (StatusCode::BAD_REQUEST, "invalid release payload").into_response(),
        }
    };
    let released = match req.lease_id {
        Some(id) => state.build_queue.release_slot(id),
        None => state.build_queue.release_oldest_slot(),
    };
    no_store_json(StatusCode::OK, serde_json::json!({ "released": released }))
}

/// `GET /settings/<key>`: one setting.
async fn setting_get(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
    UrlPath(key): UrlPath<String>,
) -> Response {
    if let Err(e) = state.guard.check_settings_auth_for_peer(&uri, &headers, peer_loopback) {
        return settings_auth_error(e);
    }
    let s = state.settings.lock().unwrap();
    match s.entry(&key) {
        Ok(e) => no_store_json(StatusCode::OK, serde_json::json!({ "key": key, "value": e.value, "default": e.default, "set": e.set, "rev": s.rev() })),
        Err(r) => settings_refused(r),
    }
}

async fn setting_put(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
    UrlPath(key): UrlPath<String>,
    body: axum::body::Bytes,
) -> Response {
    setting_write(state, peer_loopback, uri, headers, key, body, true).await
}

async fn setting_delete(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
    UrlPath(key): UrlPath<String>,
    body: axum::body::Bytes,
) -> Response {
    setting_write(state, peer_loopback, uri, headers, key, body, false).await
}

/// `PUT /settings/<key>` (`{ value, by, base_rev }`) and `DELETE` (`{ by, base_rev }`: back to its default).
async fn setting_write(
    state: Arc<HostState>,
    peer_loopback: bool,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
    key: String,
    body: axum::body::Bytes,
    put: bool,
) -> Response {
    use crate::settings::Refusal::BadRequest;
    if let Err(e) = state.guard.check_settings_auth_for_peer(&uri, &headers, peer_loopback) {
        return settings_auth_error(e);
    }
    // The allowed hosts live in ~/.pioneer/config and change only by a click in the Editor.
    if key == "gateway.allowed_hosts" {
        return settings_json(
            403,
            serde_json::json!({ "error": "editor_only", "message": "gateway.allowed_hosts is kept in ~/.pioneer/config and changes only by a click in the Editor's Settings › Gateway", "detail": { "key": key } }),
        );
    }
    let Ok(serde_json::Value::Object(b)) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return settings_refused(BadRequest(format!("the body must be JSON: {{ {}\"base_rev\" }}", if put { "\"value\", " } else { "" })));
    };
    // The writer is who holds the key (the menu), never what the body says; `by` in the body is ignored.
    let by = "menu";
    let Some(base) = b.get("base_rev").and_then(|v| v.as_u64()) else { return settings_refused(BadRequest("base_rev is missing: the rev the writer last read".into())) };
    let value = match (put, b.get("value")) {
        (true, Some(v)) => Some(v.clone()),
        (true, None) => return settings_refused(BadRequest("value is missing".into())),
        (false, _) => None,
    };
    let done = {
        let mut s = state.settings.lock().unwrap();
        if let Some(why) = crate::settings::editor_only(&s, &key, value.as_ref()) {
            return settings_json(403, serde_json::json!({ "error": "editor_only", "message": why, "detail": { "key": key } }));
        }
        s.write(&[(key.clone(), value)], by, Some(base), crate::settings::Writer::Call).map(|rev| (rev, s.entry(&key).map(|e| e.value).unwrap_or_default()))
    };
    match done {
        Ok((rev, value)) => {
            state.settings_changed(std::slice::from_ref(&key)).await;
            if key == format!("prototype.{}", wire::devflags::ROLL_AGENT_PREVIEW) && !state.flag_on(wire::devflags::ROLL_AGENT_PREVIEW) {
                let m = state.clone();
                tokio::spawn(async move { m.mail_scan().await; });
            }
            settings_json(200, serde_json::json!({ "key": key, "value": value, "rev": rev }))
        }
        Err(r) => settings_refused(r),
    }
}

/// `GET /settings/events`: one `all` event (the whole of `GET /settings`), then one `setting` event per
/// change; `lagged` when this reader fell behind (it reads `GET /settings` again); a keep-alive every 15 s.
async fn settings_events(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
) -> Response {
    if let Err(e) = state.guard.check_settings_auth_for_peer(&uri, &headers, peer_loopback) {
        return settings_auth_error(e);
    }
    use axum::response::sse::{Event, KeepAlive, Sse};
    let (first, rx) = {
        let s = state.settings.lock().unwrap();
        (s.answer(), s.subscribe())
    };
    let first = futures::stream::once(async move { Ok::<_, std::convert::Infallible>(Event::default().event("all").data(first.to_string())) });
    let rest = futures::stream::unfold(rx, |mut rx| async move {
        let e = match rx.recv().await {
            Ok(e) => Event::default().event("setting").data(serde_json::to_string(&e).unwrap_or_default()),
            Err(broadcast::error::RecvError::Lagged(n)) => Event::default().event("lagged").data(serde_json::json!({ "missed": n }).to_string()),
            Err(broadcast::error::RecvError::Closed) => return None,
        };
        Some((Ok(e), rx))
    });
    Sse::new(first.chain(rest)).keep_alive(KeepAlive::new().interval(std::time::Duration::from_secs(15))).into_response()
}

/// Every request: this host's own name only (plus any-port literal loopback for loopback TCP peers,
/// enabling local SSH port forwarding); the socket: its own page with a single-use ticket (or
/// opt-in native Bearer token). Gateway never emits `Set-Cookie`.
async fn guard_layer(
    State(state): State<Arc<HostState>>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let peer_loopback = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .is_some_and(|ci| ci.0.ip().is_loopback());
    req.extensions_mut().insert(PeerLoopback(peer_loopback));
    let path = req.uri().path().to_owned();
    let checked = if path == WS_PATH {
        state.guard.check_socket_at_for_peer(req.uri(), req.headers(), peer_loopback)
    } else {
        state.guard.check_request_for_peer(req.uri(), req.headers(), peer_loopback)
    };
    if let Err(code) = checked {
        let all = |h| req.headers().get_all(h).iter().collect::<Vec<_>>();
        eprintln!("guard: refused {path} (target {}, host {:?}, origin {:?})", req.uri(), all(header::HOST), all(header::ORIGIN));
        return (code, if code == StatusCode::BAD_REQUEST { "one Host and one Origin, agreeing with the target" } else { "not this host's page" }).into_response();
    }
    next.run(req).await
}

/// An agent-made file, as a browser tab gets it: sandboxed (opaque origin), port-locked CSP, never sniffed, never cached.
pub fn file_response(port: u16, content_type: &'static str, bytes: Vec<u8>) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type.to_owned()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            (header::REFERRER_POLICY, "no-referrer".to_owned()),
            (header::CONTENT_SECURITY_POLICY, crate::guard::files_csp(port)),
        ],
        bytes,
    )
        .into_response()
}

/// A sound or a video at a web address, for the Editor's player, gated on a dedicated purpose-scoped
/// `?at=` media token (never accepts a preview `asset_token`), rejecting `Origin: null`, and allowing
/// loopback only for registered active project service ports.
async fn serve_web_media(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    method: axum::http::Method,
    headers: axum::http::HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let origin_ok = match headers.get(header::ORIGIN) {
        None => true,
        Some(v) => v.to_str().ok().is_some_and(|o| !o.trim().eq_ignore_ascii_case("null") && state.guard.own_origin_for_peer(o, peer_loopback)),
    };
    let allowed = origin_ok && q.get("at").is_some_and(|t| state.guard.verify_media_token(t));
    let allowed_local_ports: Vec<u16> = state.services.rows().into_iter().filter_map(|r| r.port).collect();
    crate::webmedia::serve(state.state_dir.clone(), allowed, allowed_local_ports, method, headers, q.get("url").cloned()).await
}

/// Stream a file from disk with byte-range support and explicit CSP, `Referrer-Policy: no-referrer`, and `nosniff`.
pub async fn stream_file_with_csp(abs: &std::path::Path, content_type: &'static str, method: &axum::http::Method, headers: &axum::http::HeaderMap, csp: &str) -> Response {
    let mut req = axum::http::Request::builder().method(method.clone()).uri("/");
    for h in [header::RANGE, header::IF_RANGE] {
        if let Some(v) = headers.get(&h) {
            req = req.header(h, v.clone());
        }
    }
    let Ok(req) = req.body(axum::body::Body::empty()) else {
        return (StatusCode::BAD_REQUEST, "bad request").into_response();
    };
    match tower_http::services::ServeFile::new(abs).try_call(req).await {
        Ok(res) => {
            let (mut parts, body) = res.into_parts();
            if parts.status.is_success() {
                parts.headers.insert(header::CONTENT_TYPE, header::HeaderValue::from_static(content_type));
            }
            parts.headers.insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
            parts.headers.insert(header::X_CONTENT_TYPE_OPTIONS, header::HeaderValue::from_static("nosniff"));
            parts.headers.insert(header::REFERRER_POLICY, header::HeaderValue::from_static("no-referrer"));
            if let Ok(v) = header::HeaderValue::from_str(csp) {
                parts.headers.insert(header::CONTENT_SECURITY_POLICY, v);
            }
            // No validators: the answer is never cached, so a later fetch never meets a 304.
            parts.headers.remove(header::LAST_MODIFIED);
            parts.headers.remove(header::ETAG);
            Response::from_parts(parts, axum::body::Body::new(body))
        }
        Err(_) => (StatusCode::NOT_FOUND, "not readable").into_response(),
    }
}

/// Stream a file with the port-locked opaque-origin CSP, `Referrer-Policy: no-referrer`, and `nosniff`.
pub async fn stream_file(abs: &std::path::Path, content_type: &'static str, method: &axum::http::Method, headers: &axum::http::HeaderMap, port: u16) -> Response {
    let csp = crate::guard::files_csp(port);
    stream_file_with_csp(abs, content_type, method, headers, &csp).await
}

/// Bind and serve until the process is stopped.
pub async fn serve(cfg: HostConfig) -> std::io::Result<()> {
    let state = HostState::new(&cfg);
    // The copies `/web-media` kept last run go.
    crate::webmedia::clear(&cfg.state_dir);
    // The settings calls' key, for the menu (owner-only, in this host's state).
    state.guard.write_key(&cfg.state_dir);
    // The opt-in native `/ws` key (owner-only; removed when disabled so no stale key remains).
    state.guard.write_ws_key(&cfg.state_dir);
    // A slot that becomes faulty or answers again: every page is sent the registry again.
    {
        let mut told = state.registry.guard.watch();
        let st = state.clone();
        tokio::spawn(async move {
            while told.changed().await.is_ok() {
                let _ = st.to_page.send(st.registry_msg().await);
            }
        });
    }
    // The port opens before anything below starts: those read agents' records (the machine's past conversations, what
    // runs elsewhere) on their own tasks, and none of it is read before the port answers (the test start stall).
    let listener = tokio::net::TcpListener::bind(cfg.addr).await?;
    eprintln!("agent-chat-host: http://{} (page {})", cfg.addr, cfg.page_dir.display());
    // Pending changes nobody answered expire; every page hears it.
    let expirer = state.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            if expirer.confirms.lock().unwrap().expire_due() {
                expirer.pending_changed();
            }
        }
    });
    // Mail: the folder's watcher, on an instance that delivers.
    if state.mail_cfg.delivers {
        watch_mail(state.clone());
    } else {
        eprintln!("mail: not delivering ({}); the mail view reads {}", state.mail_cfg.why_not.clone().unwrap_or_default(), state.mail_cfg.folder.display());
    }
    // The idle check: every second, chats truly idle past Settings › Chat's minutes shut down.
    let idler = state.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            idler.idle_sweep().await;
        }
    });
    // Project services startup reconciliation & interrupted-chat auto-wake (
    // behind `gateway-restart-recovery`): runs asynchronously right after HTTP/WS bind.
    if state.flag_on(wire::devflags::GATEWAY_RESTART_RECOVERY) {
        let recon = state.clone();
        tokio::spawn(async move {
            recon.reconcile_services_on_startup().await;
        });
        if std::env::var("PIONEER_CHAT_NO_RESTART_WAKE").ok().as_deref() != Some("1") {
            // Consume-once BEFORE spawning any wake task (crash-loop-proof, BLOCK #2B).
            if let Some(wake_ids) = state.consume_restart_recovery_snapshot() {
                let waker = state.clone();
                tokio::spawn(async move {
                    let delay_ms = std::env::var("PIONEER_CHAT_WAKE_DELAY_MS")
                        .ok()
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(2000);
                    if delay_ms > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                    }
                    waker.wake_interrupted_sessions(wake_ids).await;
                });
            }
        }
    }
    // Project services: poll only running/starting services every 3 s (1 s while starting or on `scratch`,
    // zero systemctl forks when nothing is active), with a full reconcile across stopped/exited rows at
    // startup and every 60 s. Skipped while a start, stop or change holds the services' lock.
    let instance_name = std::env::var("PIONEER_CHAT_INSTANCE").ok();
    let watcher = state.clone();
    let watcher_inst = instance_name.clone();
    tokio::spawn(async move {
        let mut last_full: Option<std::time::Instant> = None;
        loop {
            let do_full = last_full.is_none_or(|t| t.elapsed() >= SERVICES_FULL_RECONCILE_INTERVAL);
            let st = watcher.clone();
            let changed = tokio::task::spawn_blocking(move || {
                if do_full {
                    st.services.try_refresh()
                } else {
                    st.services.try_refresh_active()
                }
            })
            .await
            .unwrap_or(false);
            if do_full {
                last_full = Some(std::time::Instant::now());
            }
            if changed {
                watcher.services_changed();
            }
            let wait = services_poll_interval(watcher_inst.as_deref(), watcher.services.has_starting());
            tokio::time::sleep(wait).await;
        }
    });
    // The session list is written at most every 2 s in Production/Test/standalone (200 ms on `scratch` only).
    let save_interval = sessions_save_interval(instance_name.as_deref());
    let saver = state.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(save_interval).await;
            saver.save_sessions().await;
        }
    });
    // Told to stop (systemd's SIGTERM on a stop or restart, Ctrl C): the session list is written first, so a
    // chat made in the last two seconds is still listed after a restart (a builder chat made 1 s
    // before a restart was gone after it).
    let closer = state.clone();
    tokio::spawn(async move {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut term), Ok(mut int)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) else { return };
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
        closer.mark_dirty();
        closer.save_sessions().await;
        if closer.flag_on(wire::devflags::GATEWAY_RESTART_RECOVERY) {
            closer.flush_restart_recovery_async().await;
            let svc = closer.clone();
            let _ = tokio::task::spawn_blocking(move || svc.services.record_running_before_shutdown()).await;
        }
        eprintln!("sessions: the list saved; stopping");
        std::process::exit(0);
    });
    // Unload a local dictation model after it sits unused (default 30 min; reloads on next dictation).
    crate::speech::let_go_when_idle(state.dictation_cfg.idle_secs);
    // Folders on this machine, and Codex's and Claude's own past sessions in the recent folders.
    let finder = state.clone();
    let finder_guard = StartupProbeGuard::acquire(&state);
    tokio::spawn(async move {
        let found = tokio::task::spawn_blocking(|| crate::discover::machine_folders(400)).await.unwrap_or_default();
        *finder.machine_folders.write().await = found.iter().map(|p| crate::folder(p)).collect();
        let _ = finder.to_page.send(finder.registry_msg().await);
        finder.import_outside_sessions().await;
        drop(finder_guard);
        // Then, every 2 s: which chats run outside this manager right now, and what those added.
        loop {
            finder.follow_elsewhere().await;
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    });
    // The memory sweep: a minute after start and every ten minutes, what this instance's
    // store lacks of every Claude and Codex conversation on the machine is sent (terminal and Zed
    // sessions included), then the after-switch check (`HostState::memory_sweep`). Nothing
    // on a host whose instance names no store.
    // `PIONEER_CHAT_MEMORY_SWEEP_SECS=0` turns the sweep off (a check that runs with the real home
    // and must not read the owner's conversations).
    let every = std::env::var("PIONEER_CHAT_MEMORY_SWEEP_SECS").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(600);
    if state.memory_store.store.is_some() && every > 0 {
        let st = state.clone();
        let every = every.max(memory_sweep_min_secs(instance_name.as_deref()));
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(every.min(60))).await;
            loop {
                if st.capturing_now() {
                    st.memory_sweep().await;
                }
                st.probe_memory_health().await;
                tokio::time::sleep(std::time::Duration::from_secs(every)).await;
            }
        });
    }
    // Lightweight Memory Service `/health` probe: runs at startup and every <= 30s so System Health
    // never stays falsely green when Memory passes, Hot Buffer, embedder, storage, or backups fail.
    if state.memory_store.store.is_some() {
        let st = state.clone();
        let interval_s = std::env::var("PIONEER_CHAT_MEMORY_HEALTH_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(30)
            .clamp(2, 30);
        tokio::spawn(async move {
            loop {
                st.probe_memory_health().await;
                tokio::time::sleep(std::time::Duration::from_secs(interval_s)).await;
            }
        });
        // Independent staleness watcher so a hung probe or stalled loop always pushes `Unreachable`
        // once the last snapshot crosses the 90s expiry window.
        let st_stale = state.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                if st_stale.memory_health.check_staleness_changed(true) {
                    let _ = st_stale.to_page.send(st_stale.settings_msg());
                }
            }
        });
    }
    // Probe memory client capabilities at startup so Settings › Memory reflects every-agent sweep,
    // public `dt id`/`dt name`, and open agent labels from the first look.
    if state.memory_store.store.is_some() {
        let st = state.clone();
        let g = StartupProbeGuard::acquire(&state);
        tokio::spawn(async move {
            let _g = g;
            let words = match crate::sweep::m1::takes(&st.memory_store).await {
                Ok(()) => crate::sweep::on_words(&[]),
                Err(why) => why,
            };
            *st.every_agent.lock().unwrap() = Some(words);
            let _ = st.to_page.send(st.settings_msg());
        });
    }
    if state.memory_store.store.is_some() {
        let st = state.clone();
        let g = StartupProbeGuard::acquire(&state);
        tokio::spawn(async move {
            let _g = g;
            let _ = crate::memory::m2::probe_if_configured(&st.memory_store).await;
            let _ = st.to_page.send(st.settings_msg());
        });
    }
    if state.memory_store.store.is_some() {
        let st = state.clone();
        let g = StartupProbeGuard::acquire(&state);
        tokio::spawn(async move {
            let _g = g;
            crate::memory::client_takes_open_labels(&st.memory_store).await;
            let _ = st.to_page.send(st.settings_msg());
            let _ = st.to_page.send(st.registry_msg().await);
        });
    }
    // Sends of our harness's chats that failed: tried again when due, with backoff, until in.
    if state.memory_store.store.is_some() {
        let st = state.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs((retry_base() / 4).clamp(1, 15))).await;
                if !st.capturing_now() {
                    continue;
                }
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
                let names = st.names_pending.lock().unwrap().due(now);
                for sid in names {
                    st.send_name(&SessionId::new(sid)).await;
                }
                let due = st.memory_pending.lock().unwrap().due(now);
                for sid in due {
                    let entry = st.sessions.read().await.iter().find(|e| e.session_id.0.as_ref() == sid).cloned();
                    let is_live_pending = st.memory_pending.lock().unwrap().items.iter().any(|p| p.session == sid && p.live_capture);
                    match entry {
                        Some(e) if crate::memory_capture::is_pio_session(&e.session_id.0) => {
                            let flush_eof = st.is_pio_quiescent(&e);
                            st.capture_pio_chat(&e, flush_eof).await;
                        }
                        Some(e) => st.send_harness_chat(&e).await,
                        None if crate::memory_capture::is_pio_session(&sid) || is_live_pending => st.retry_orphan_pio(&sid).await,
                        // Not in the session list (a restart came before it was saved): its spool
                        // document as written for the failed send goes again.
                        None => st.send_pending_file(&sid).await,
                    }
                }
            }
        });
    }
    // A steer has landed: what waited behind it goes as the next one.
    if let Some(mut rx) = state.steer_next_rx.lock().unwrap().take() {
        let st = state.clone();
        tokio::spawn(async move {
            while let Some((chat, only_mail)) = rx.recv().await {
                st.tell_now(&chat, only_mail).await;
            }
        });
    }
    // Turn ends: every page is told, then the chat's next queued message goes.
    if let Some(mut rx) = state.drain_rx.lock().unwrap().take() {
        let st = state.clone();
        tokio::spawn(async move {
            while let Some(sid) = rx.recv().await {
                if !st.takes_a_prompt(sid.0.as_ref()) {
                    continue;
                }
                let next = {
                    let mut q = st.queues.lock().unwrap();
                    q.get_mut(sid.0.as_ref()).filter(|v| !v.is_empty()).map(|v| v.remove(0))
                };
                if let Some(m) = next {
                    st.queue_changed(sid.0.as_ref());
                    if let Some(mm) = &m.mail {
                        st.mail_mark(mm, sid.0.as_ref(), "sent");
                        st.mail_changed();
                    }
                    st.send_queued(&sid, m.text, m.blocks, m.mail).await;
                }
            }
        });
    }
    if let Some(mut rx) = state.turn_done_rx.lock().unwrap().take() {
        let st = state.clone();
        tokio::spawn(async move {
            while let Some((sid, outcome)) = rx.recv().await {
                st.turn_finished(&sid, outcome).await;
            }
        });
    }
    // What each agent last reported, kept from before the restart.
    state.registry.guard.restore_reports(crate::agent::report::load(&state.state_dir.join(crate::agent::report::FILE)));
    // Recent from ACP (step 8, behind `agent-acp-first`; off, nothing): each outside agent's list asked once at start.
    {
        let st = state.clone();
        let g = StartupProbeGuard::acquire(&state);
        tokio::spawn(async move {
            let _g = g;
            st.ask_acp_lists(true).await;
        });
    }
    // Signed in from ACP (step 7): each outside agent asked once at start.
    {
        let st = state.clone();
        let g = StartupProbeGuard::acquire(&state);
        tokio::spawn(async move {
            let _g = g;
            st.ask_sign_ins().await;
        });
    }
    // Safe-Share: what this machine is called, asked once at start.
    {
        let st = state.clone();
        let g = StartupProbeGuard::acquire(&state);
        tokio::spawn(async move {
            let _g = g;
            st.safe_share_refresh().await;
        });
    }
    axum::serve(listener, router(state, cfg.page_dir).into_make_service_with_connect_info::<std::net::SocketAddr>()).await
}

async fn serve_file_inner(state: &Arc<HostState>, method: &axum::http::Method, headers: &axum::http::HeaderMap, session: &str, path: &str, ss: Option<&String>) -> Response {
    let Some(folder) = state.folder_of(session).await else {
        return (StatusCode::NOT_FOUND, "no such session").into_response();
    };
    match crate::files::resolve(&folder, path) {
        Some((_, abs)) if state.safe_share_on(ss) => masked_file(state, headers, &abs).await,
        Some((_, abs)) => {
            let csp = state.guard.files_csp_for_headers(headers);
            stream_file_with_csp(&abs, crate::files::content_type(&abs), method, headers, &csp).await
        }
        None => {
            eprintln!("files: refused {path:?} for session {session}: not a file inside {}", folder.display());
            (StatusCode::FORBIDDEN, "not a file inside this session's folder").into_response()
        }
    }
}

/// Path-prefixed session file route (`/files/t/{token}/{session}/{*path}`) so relative links inside HTML
/// previews resolve automatically with zero cookies.
async fn serve_file_token(State(state): State<Arc<HostState>>, method: axum::http::Method, headers: axum::http::HeaderMap, UrlPath((token, session, path)): UrlPath<(String, String, String)>, Query(q): Query<HashMap<String, String>>) -> Response {
    if !state.guard.verify_asset_token(&token) {
        return (StatusCode::FORBIDDEN, "missing asset token").into_response();
    }
    serve_file_inner(&state, &method, &headers, &session, &path, q.get("ss")).await
}

/// Direct session file route (`/files/{session}/{*path}?at=<asset_token>`).
async fn serve_file(State(state): State<Arc<HostState>>, method: axum::http::Method, headers: axum::http::HeaderMap, UrlPath((session, path)): UrlPath<(String, String)>, Query(q): Query<HashMap<String, String>>) -> Response {
    if !q.get("at").is_some_and(|t| state.guard.verify_asset_token(t)) {
        return (StatusCode::FORBIDDEN, "missing asset token").into_response();
    }
    serve_file_inner(&state, &method, &headers, &session, &path, q.get("ss")).await
}

async fn serve_folder_file_inner(state: &Arc<HostState>, method: &axum::http::Method, headers: &axum::http::HeaderMap, key: &str, path: &str, ss: Option<&String>) -> Response {
    let known = state.known_folders().await;
    match folder_file(key, path, &known) {
        Ok(abs) if state.safe_share_on(ss) => masked_file(state, headers, &abs).await,
        Ok(abs) => {
            let csp = state.guard.files_csp_for_headers(headers);
            stream_file_with_csp(&abs, crate::files::content_type(&abs), method, headers, &csp).await
        }
        Err(code) => {
            eprintln!("folder-files: refused {path:?} in {:?}", wire::folder_of_key(key));
            (code, "not a file inside one of this host's folders").into_response()
        }
    }
}

/// Path-prefixed folder file route (`/folder-files/t/{token}/{folder}/{*path}`) so relative links inside
/// folder-opened HTML previews resolve automatically with zero cookies.
async fn serve_folder_file_token(State(state): State<Arc<HostState>>, method: axum::http::Method, headers: axum::http::HeaderMap, UrlPath((token, key, path)): UrlPath<(String, String, String)>, Query(q): Query<HashMap<String, String>>) -> Response {
    if !state.guard.verify_asset_token(&token) {
        return (StatusCode::FORBIDDEN, "missing asset token").into_response();
    }
    serve_folder_file_inner(&state, &method, &headers, &key, &path, q.get("ss")).await
}

/// Direct folder file route (`/folder-files/{folder}/{*path}?at=<asset_token>`).
async fn serve_folder_file(State(state): State<Arc<HostState>>, method: axum::http::Method, headers: axum::http::HeaderMap, UrlPath((key, path)): UrlPath<(String, String)>, Query(q): Query<HashMap<String, String>>) -> Response {
    if !q.get("at").is_some_and(|t| state.guard.verify_asset_token(t)) {
        return (StatusCode::FORBIDDEN, "missing asset token").into_response();
    }
    serve_folder_file_inner(&state, &method, &headers, &key, &path, q.get("ss")).await
}

/// Safe-Share: an own file for the browser pane of a window that is on (its address carries `ss=<window>`):
/// a text file's text and an HTML page's text between its tags masked; anything else as it is.
async fn masked_file(state: &Arc<HostState>, headers: &axum::http::HeaderMap, abs: &std::path::Path) -> Response {
    let ct = crate::files::content_type(abs);
    let Ok(bytes) = tokio::fs::read(abs).await else {
        return (StatusCode::NOT_FOUND, "not readable").into_response();
    };
    let body: Vec<u8> = match crate::safeshare::mask_file(&state.safe_share_masker(), ct, &bytes) {
        Some(t) => t.into_bytes(),
        None => bytes,
    };
    (
        [
            (header::CONTENT_TYPE, ct.to_owned()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            (header::REFERRER_POLICY, "no-referrer".to_owned()),
            (header::CONTENT_SECURITY_POLICY, state.guard.files_csp_for_headers(headers)),
        ],
        body,
    )
        .into_response()
}

/// The file a `/folder-files/<key>/<path>` address names, if the folder is one this host knows and
/// the path a file inside it.
pub fn folder_file(key: &str, path: &str, known: &[String]) -> Result<PathBuf, StatusCode> {
    let folder = wire::folder_of_key(key).ok_or(StatusCode::NOT_FOUND)?;
    let folder = crate::git::folder_ok(&folder, known).map_err(|_| StatusCode::FORBIDDEN)?;
    crate::files::resolve(&folder, path).map(|(_, abs)| abs).ok_or(StatusCode::FORBIDDEN)
}

/// Durable Agent picture icon served at `/images/agents/{agent_id}/{file}` with `nosniff` + sandbox CSP.
async fn serve_agent_image(
    State(state): State<Arc<HostState>>,
    headers: axum::http::HeaderMap,
    UrlPath((agent_id, file)): UrlPath<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    crate::features::unified_identity::serve_agent_image(
        &state,
        &headers,
        &agent_id,
        &file,
        q.get("at").map(String::as_str),
    )
    .await
}

/// A pasted image kept with its chat, gated on a read-only `?at=` asset token and strict `sandbox` CSP.
async fn serve_image(State(state): State<Arc<HostState>>, headers: axum::http::HeaderMap, UrlPath((session, file)): UrlPath<(String, String)>, Query(q): Query<HashMap<String, String>>) -> Response {
    if !q.get("at").is_some_and(|t| state.guard.verify_asset_token(t)) {
        return (StatusCode::FORBIDDEN, "not paired").into_response();
    }
    let site = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()).unwrap_or("same-origin");
    if !matches!(site, "same-origin" | "none") {
        return (StatusCode::FORBIDDEN, "not this host's page").into_response();
    }
    let Some(path) = crate::attach::image_path(&state.state_dir.join("images"), &session, &file) else {
        return (StatusCode::NOT_FOUND, "no such image").into_response();
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let ct = match file.rsplit('.').next() {
                Some("png") => "image/png",
                Some("jpg") => "image/jpeg",
                Some("gif") => "image/gif",
                _ => "image/webp",
            };
            (
                [
                    (header::CONTENT_TYPE, ct),
                    (header::CACHE_CONTROL, "private, max-age=31536000, immutable"),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                    (header::REFERRER_POLICY, "no-referrer"),
                    (header::CONTENT_SECURITY_POLICY, crate::guard::STRICT_SANDBOX_CSP),
                ],
                bytes,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "no such image").into_response(),
    }
}

/// A visualized HTML page, checked again on every request, gated on `?at=<asset_token>` (`?t=` stays the title).
async fn serve_vis(State(state): State<Arc<HostState>>, headers: axum::http::HeaderMap, UrlPath(session): UrlPath<String>, Query(q): Query<HashMap<String, String>>) -> Response {
    if !q.get("at").is_some_and(|t| state.guard.verify_asset_token(t)) {
        return (StatusCode::FORBIDDEN, "missing asset token").into_response();
    }
    let raw = q.get("p").cloned().unwrap_or_default();
    let wide = q.get("wide").is_some_and(|w| w == "1");
    let title = q.get("t").cloned();
    let masker = state.safe_share_on(q.get("ss")).then(|| state.safe_share_masker());
    match state.vis_check(&session, &raw).await {
        Ok(real) => match tokio::task::spawn_blocking(move || crate::vis::page_for(&real, title.as_deref(), wide)).await {
            Ok(Ok(page)) => (
                [
                    (header::CONTENT_TYPE, "text/html; charset=utf-8".to_owned()),
                    (header::CACHE_CONTROL, "no-store".to_owned()),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
                    (header::REFERRER_POLICY, "no-referrer".to_owned()),
                    (header::CONTENT_SECURITY_POLICY, state.guard.files_csp_for_headers(&headers)),
                ],
                match &masker {
                    Some(m) => crate::safeshare::mask_html(m, &page),
                    None => page,
                },
            )
                .into_response(),
            _ => (StatusCode::NOT_FOUND, "not readable").into_response(),
        },
        Err(a) => {
            eprintln!("visualize: refused {raw:?} for session {session}: {}", a.why);
            let code = if a.state == "missing" { StatusCode::NOT_FOUND } else { StatusCode::FORBIDDEN };
            let said = format!("{} showed {raw}: {}", crate::vis::shower(&state.vis_shows(&session).await), a.why);
            let said = match &masker {
                Some(m) => m.mask(&said).into_owned(),
                None => said,
            };
            (code, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], said).into_response()
        }
    }
}

/// Whether a permission answer picks one of Pioneer's own options (B's card).
fn pioneer_answer(r: &agent_client_protocol_schema::v1::RequestPermissionResponse) -> bool {
    matches!(&r.outcome, agent_client_protocol_schema::v1::RequestPermissionOutcome::Selected(s) if wire::perms::is_pioneer_option(&s.option_id.0))
}

async fn ws_upgrade(ws: WebSocketUpgrade, State(state): State<Arc<HostState>>, Query(q): Query<HashMap<String, String>>) -> Response {
    // The page's browser window (its tabs and layouts are its own); an old page sends none.
    let window = q.get("window").filter(|w| !w.is_empty() && w.len() <= 80).cloned().unwrap_or_else(|| "default".into());
    // Opened by a page load (its render mark), or by something that only speaks the socket.
    let rendered = q.get("render").is_some_and(|m| state.confirms.lock().unwrap().take_render(m));
    ws.on_upgrade(move |socket| page_socket(socket, state, window, rendered))
}

/// One connected page: send it the registry and the session list, then stream.
async fn page_socket(socket: WebSocket, state: Arc<HostState>, window: String, rendered: bool) {
    let (mut tx, mut rx) = socket.split();
    let mut from_host = state.to_page.subscribe();
    let (reply_tx, mut reply_rx) = tokio::sync::mpsc::unbounded_channel::<HostToPage>();
    let mut dictation: Option<Dictation> = None;
    let inflight_transcriptions = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let page_id = state.next_page_id();

    let project_first = state.flag_on(wire::devflags::PROJECT_FIRST_WORKSPACES);
    let workspace = {
        let mut w = state.workspace.lock().unwrap();
        let ws = w.store.connect_for(&window, crate::workspace::now_ms(), project_first);
        w.save();
        ws
    };
    let queues: Vec<HostToPage> = {
        let q_guard = state.queues.lock().unwrap();
        let inf_guard = state.inflight_steers.lock().unwrap();
        let mut sids: std::collections::BTreeSet<String> = q_guard.keys().cloned().collect();
        sids.extend(inf_guard.keys().cloned());
        sids.into_iter()
            .filter_map(|s| {
                let items = q_guard.get(&s).map(|v| HostState::visible_queue_items(v)).unwrap_or_default();
                let inflight_steers: Vec<wire::InflightSteer> = inf_guard
                    .get(&s)
                    .map(|v| v.iter().map(InflightSteerRecord::to_wire).collect())
                    .unwrap_or_default();
                (!items.is_empty() || !inflight_steers.is_empty()).then(|| {
                    HostToPage::Queue(wire::QueueState {
                        session_id: s,
                        items,
                        inflight_steers,
                        note: None,
                    })
                })
            })
            .collect()
    };
    let running: Vec<String> = state.running.lock().unwrap().iter().cloned().collect();
    let running: Vec<HostToPage> = running
        .into_iter()
        .map(|s| HostToPage::Turn(wire::TurnNote { session_id: s, running: true, stop_reason: None, error: None, held: false }))
        .collect();
    let gates: Vec<HostToPage> = state
        .open_gates
        .lock()
        .unwrap()
        .iter()
        .map(|(id, r)| HostToPage::RequestPermission { id: RequestId::Str(id.clone()), request: r.clone() })
        .collect();
    let pending = HostToPage::Pending(state.confirms.lock().unwrap().view(page_id, rendered));
    let first = [state.safe_share_msg(), state.registry_msg().await, state.sessions_msg().await, state.folders_msg(), state.settings_msg(), HostToPage::Workspace(workspace), pending, HostToPage::MailState(state.mail_state()), HostToPage::Services(state.services.state())];
    let perms = std::iter::once(state.permissions_msg());
    for m in first.into_iter().chain(perms).chain(queues).chain(running).chain(gates) {
        if tx.send(Message::Text(m.to_frame().into())).await.is_err() {
            return;
        }
    }
    if rendered {
        *state.open_windows.lock().unwrap().entry(window.clone()).or_default() += 1;
        let _ = state.to_page.send(state.safe_share_msg());
    }

    loop {
        tokio::select! {
            m = from_host.recv() => match m {
                // The pending changes as this connection may see them (a token only to a rendered page).
                Ok(HostToPage::Pending(_)) => {
                    let v = HostToPage::Pending(state.confirms.lock().unwrap().view(page_id, rendered));
                    if tx.send(Message::Text(v.to_frame().into())).await.is_err() { break }
                }
                // Per-window workspace refresh (e.g. toggling `project-first-workspaces`).
                Ok(HostToPage::Workspace(_)) => {
                    let pf = state.flag_on(wire::devflags::PROJECT_FIRST_WORKSPACES);
                    let ws = {
                        let mut w = state.workspace.lock().unwrap();
                        let ws = w.store.connect_for(&window, crate::workspace::now_ms(), pf);
                        w.save();
                        ws
                    };
                    if tx.send(Message::Text(HostToPage::Workspace(ws).to_frame().into())).await.is_err() { break }
                }
                Ok(m) => if tx.send(Message::Text(m.to_frame().into())).await.is_err() { break },
                Err(broadcast::error::RecvError::Lagged(n)) => eprintln!("page lagged {n} messages"),
                Err(broadcast::error::RecvError::Closed) => break,
            },
            m = reply_rx.recv() => if let Some(m) = m {
                if tx.send(Message::Text(m.to_frame().into())).await.is_err() { break }
            },
            m = rx.next() => match m {
                Some(Ok(Message::Text(t))) => match PageToHost::from_frame(&t) {
                    Ok(PageToHost::ShowingChats { sessions }) => state.set_showing(page_id, sessions).await,
                    // Pioneer's permission overrides: from a rendered page only.
                    Ok(PageToHost::Permissions { id, op }) => {
                        let outcome = state.permissions_op_async(op, rendered, Some(page_id)).await;
                        let _ = reply_tx.send(match outcome {
                            Ok(v) => HostToPage::Response { id, outcome: Ok(v) },
                            Err(e) => error_reply(id, e),
                        });
                    }
                    // All permission answers (Gateway-native `pioneer/host_exec` and ACP cards) route mutably at WS
                    // ingress so any one-time host password is moved/zeroized once and NEVER broadcast to other sessions.
                    Ok(PageToHost::PermissionAnswer { id, response }) => {
                        state.route_permission_answer(id, response, rendered).await;
                    }
                    // Settings, per key with the page's base revision (Stage 1 of the settings format).
                    Ok(PageToHost::SetSettings { id, request }) => {
                        let mut changes: Vec<(String, Option<serde_json::Value>)> = request.changes.into_iter().map(|c| (c.key, c.value)).collect();
                        // The Editor-only settings are never written by a message: each is held for a person's Allow.
                        let editor_only: Vec<(String, Option<serde_json::Value>)> = {
                            let s = state.settings.lock().unwrap();
                            changes.iter().filter(|(k, v)| crate::settings::editor_only(&s, k, v.as_ref()).is_some()).cloned().collect()
                        };
                        changes.retain(|c| !editor_only.contains(c));
                        let origin = if rendered { crate::confirm::Origin::Settings } else { crate::confirm::Origin::Connection };
                        let held: Vec<String> = editor_only.into_iter().map(|(k, v)| state.hold_write(&k, v, origin, Some(page_id))).collect();
                        let keys: Vec<String> = changes.iter().map(|c| c.0.clone()).collect();
                        let done = if changes.is_empty() {
                            Ok(state.settings.lock().unwrap().rev())
                        } else {
                            state.settings.lock().unwrap().write(&changes, "editor", Some(request.base_rev), crate::settings::Writer::Page(page_id))
                        };
                        if !held.is_empty() {
                            // This page shows the value that holds until Allow.
                            let _ = reply_tx.send(state.settings_msg());
                        }
                        match done {
                            Ok(rev) => {
                                let _ = reply_tx.send(HostToPage::Response { id, outcome: Ok(serde_json::json!({ "rev": rev, "held": held })) });
                                if !keys.is_empty() {
                                    state.settings_changed(&keys).await;
                                    if keys.iter().any(|k| k == &format!("prototype.{}", wire::devflags::ROLL_AGENT_PREVIEW)) && !state.flag_on(wire::devflags::ROLL_AGENT_PREVIEW) {
                                        let m = state.clone();
                                        tokio::spawn(async move { m.mail_scan().await; });
                                    }
                                }
                            }
                            // Refused: said to this page plainly, which then shows the settings as they are.
                            Err(e) => {
                                eprintln!("settings: a page's change refused: {}", e.plain());
                                let _ = reply_tx.send(error_reply(id, e.plain()));
                                let _ = reply_tx.send(state.settings_msg());
                            }
                        }
                    }
                    // A revoke of a kept rule is held for a person's Allow.
                    Ok(PageToHost::Revoke { id, rule_id }) => {
                        let origin = if rendered { crate::confirm::Origin::Settings } else { crate::confirm::Origin::Connection };
                        let _ = reply_tx.send(match state.hold_revoke(&rule_id, origin, Some(page_id)) {
                            Ok(held) => HostToPage::Response { id, outcome: Ok(serde_json::json!({ "held": [held] })) },
                            Err(e) => error_reply(id, e),
                        });
                    }
                    // The allowed hosts (Settings › Gateway): held for a person's Allow, from any connection.
                    Ok(PageToHost::SetAllowedHosts { id, request }) => {
                        let origin = if rendered { crate::confirm::Origin::Settings } else { crate::confirm::Origin::Connection };
                        let _ = reply_tx.send(match state.hold_allowed_hosts(&request.hosts, origin, Some(page_id)) {
                            Ok(held) => HostToPage::Response { id, outcome: Ok(serde_json::json!({ "held": [held] })) },
                            Err(e) => error_reply(id, e),
                        });
                    }
                    // A person's Allow or Refuse: only from a page that was rendered, with the change's one-time token.
                    Ok(PageToHost::AnswerChange { id, request }) => {
                        let taken = if rendered {
                            state.confirms.lock().unwrap().take(&request.pending, &request.token)
                        } else {
                            Err("not answered: only a click in the Editor's page answers this".into())
                        };
                        let outcome = match taken {
                            Ok(p) => {
                                state.pending_changed();
                                eprintln!("confirm: {} {}", p.id, if request.allow { "allowed" } else { "refused" });
                                if request.allow { state.apply_held(p.held).await } else { Ok(()) }
                            }
                            Err(e) => {
                                eprintln!("confirm: an answer for {} refused: {e}", request.pending);
                                Err(e)
                            }
                        };
                        let _ = reply_tx.send(match outcome {
                            Ok(()) => HostToPage::Response { id, outcome: Ok(serde_json::json!({})) },
                            Err(e) => error_reply(id, e),
                        });
                    }
                    // Mail: the gate's answers only from a page the Editor rendered.
                    Ok(PageToHost::Mail { id, op }) => {
                        let (st, reply) = (state.clone(), reply_tx.clone());
                        tokio::spawn(async move {
                            let outcome = st.mail_op(op, rendered).await.map_err(|e| AcpError::internal_error().data(e));
                            let _ = reply.send(HostToPage::Response { id, outcome });
                        });
                    }
                    Ok(PageToHost::DismissChange { pending }) => {
                        if state.confirms.lock().unwrap().dismiss(&pending) {
                            state.pending_changed();
                        }
                    }
                    Ok(PageToHost::DictationStart { id }) => {
                        if let Some(prev) = dictation.take() {
                            prev.cancel_live();
                        }
                        let to = state.effective_dictation(&state.settings.lock().unwrap().get());
                        dictation = Some(Dictation::start(id, to, reply_tx.clone(), inflight_transcriptions.clone()));
                    }
                    Ok(PageToHost::DictationStop { id, discard }) => {
                        if let Some(d) = dictation.take().filter(|d| d.id == id) {
                            d.stop(discard);
                        }
                    }
                    Ok(msg) => handle(msg, &state, &reply_tx).await,
                    Err(e) => eprintln!("bad page frame: {e}"),
                },
                // Dictation audio: 16 kHz mono f32 little-endian.
                Some(Ok(Message::Binary(b))) => {
                    if let Some(d) = &dictation {
                        d.push(&b);
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
        }
    }
    // The page has gone: it shows nothing now.
    state.set_showing(page_id, Vec::new()).await;
    if rendered {
        let mut w = state.open_windows.lock().unwrap();
        if let Some(n) = w.get_mut(&window) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                w.remove(&window);
            }
        }
    }
}

/// The card a delivered message's words carry in the record.
fn mail_chunk_meta(m: &wire::mail::MailMeta) -> serde_json::Map<String, serde_json::Value> {
    let mut meta = serde_json::Map::new();
    meta.insert("agentChatMail".into(), serde_json::to_value(m).unwrap_or_default());
    meta
}

/// The mailbox folder's watcher: one for the whole folder, told by the system when a file
/// appears (inotify on Linux, FSEvents on a Mac). A path is handled once it has been quiet for 300 ms
/// (an agent's write may come in parts). Nothing on an instance that does not deliver.
fn watch_mail(state: Arc<HostState>) {
    use notify::Watcher;
    let folder = state.mail_cfg.folder.clone();
    if let Err(e) = std::fs::create_dir_all(&folder) {
        eprintln!("mail: the mailbox folder {} could not be made: {e}; nothing is delivered", folder.display());
        return;
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<PathBuf>();
    let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(ev) = res {
            use notify::EventKind as K;
            if matches!(ev.kind, K::Create(_) | K::Modify(_) | K::Access(notify::event::AccessKind::Close(_))) {
                for p in ev.paths {
                    let _ = tx.send(p);
                }
            }
        }
    });
    let mut watcher = match watcher {
        Ok(w) => w,
        Err(e) => {
            eprintln!("mail: the folder can't be watched: {e}; nothing is delivered");
            return;
        }
    };
    if let Err(e) = watcher.watch(&folder, notify::RecursiveMode::Recursive) {
        eprintln!("mail: {} can't be watched: {e}; nothing is delivered", folder.display());
        return;
    }
    eprintln!("mail: delivering from {} ({})", folder.display(), state.mail_cfg.folder_from);
    tokio::spawn(async move {
        let _watcher = watcher;
        state.mail_start().await;
        let mut due: HashMap<PathBuf, tokio::time::Instant> = HashMap::new();
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
        loop {
            let next = due.values().min().copied();
            tokio::select! {
                p = rx.recv() => match p {
                    Some(p) => { due.insert(p, tokio::time::Instant::now() + std::time::Duration::from_millis(300)); }
                    None => break,
                },
                _ = async { match next { Some(t) => tokio::time::sleep_until(t).await, None => std::future::pending().await } } => {
                    let now = tokio::time::Instant::now();
                    let ready: Vec<PathBuf> = due.iter().filter(|(_, t)| **t <= now).map(|(p, _)| p.clone()).collect();
                    for p in ready {
                        due.remove(&p);
                        state.mail_arrived(p).await;
                    }
                }
                // Mail waiting for its chat's project to open, or for the chat to be restored.
                _ = tick.tick() => state.mail_retry_waiting().await,
            }
        }
    });
}

fn error_reply(id: RequestId, message: String) -> HostToPage {
    HostToPage::Response { id, outcome: Err(AcpError::new(-32603, message)) }
}

async fn handle(
    msg: PageToHost,
    state: &Arc<HostState>,
    reply: &tokio::sync::mpsc::UnboundedSender<HostToPage>,
) {
    match msg {
        PageToHost::StartSession { id, request } => {
            let spec = match state.spec_of(&request.agent) {
                Ok(s) => s,
                // A new chat of an agent that is turned off (rule 8; never offered, so only a script asks).
                Err(crate::agent::TURNED_OFF) => {
                    let _ = reply.send(error_reply(id, crate::agent::TURNED_OFF.to_owned()));
                    return;
                }
                Err(_) => {
                    let _ = reply.send(error_reply(id, format!("no agent {:?}", request.agent.0)));
                    return;
                }
            };
            if spec.entry.availability != wire::Availability::Ready {
                let _ = reply.send(error_reply(id, format!("{} is not available yet", spec.entry.label)));
                return;
            }
            let path = PathBuf::from(&request.folder);
            let Ok(path) = path.canonicalize() else {
                let _ = reply.send(error_reply(id, format!("no folder {}", request.folder)));
                return;
            };
            if !path.is_dir() {
                let _ = reply.send(error_reply(id, format!("not a folder: {}", path.display())));
                return;
            }
            let folder = crate::folder(&path);
            state.folders.lock().unwrap().touch(&folder);
            let _ = state.to_page.send(state.folders_msg());
            // Starting takes seconds (the agent builds); answer when it is ready, without
            // holding up this page's other messages.
            let (state, reply) = (state.clone(), reply.clone());
            tokio::spawn(async move {
                let alias = state
                    .flag_on(wire::devflags::UNIFORM_MEMORY_CAPTURE)
                    .then(|| crate::agents::Alias {
                        chat: crate::memory_capture::mint_pio_session_id(),
                        rewind: None,
                        is_new: true,
                    });
                match AgentConnection::start(&spec, &folder, state.clone(), crate::agents::Open::New, alias).await {
                    Ok((conn, mut entry)) => {
                        // The folder its agent runs on: its records are read there from now on.
                        entry.ran_in = state.ran_in_now(&entry.agent);
                        state.remember_folder(&folder).await;
                        let value = serde_json::to_value(&entry).unwrap_or_default();
                        let sid = entry.session_id.0.to_string();
                        // The Gateway holds this chat's record from its start, even before anything is said
                        // in it: an agent that announces nothing on session/new leaves none otherwise, and a chat
                        // with no record reads as one brought in from elsewhere (never as one never spoken in).
                        state.transcripts.begin(&sid);
                        state.add_session(entry, conn).await;
                        if crate::memory_capture::is_pio_session(&sid) {
                            state.flush_sessions_now().await;
                        }
                        // Started in a project's tab: on that project's list, before the page hears.
                        if let Some(project) = request.project {
                            state.project_op(wire::ProjectOp::AddChat { id: project, session_id: sid, folder: folder.path.clone() }).await;
                        } else {
                            state.attach_discovered_session(&sid, &folder.path).await;
                        }
                        let _ = reply.send(HostToPage::Response { id, outcome: Ok(value) });
                    }
                    Err(e) => {
                        let _ = reply.send(error_reply(id, e.0));
                    }
                }
            });
        }
        PageToHost::Prompt { id, request } => {
            state.bump_restart_epoch(request.session_id.0.as_ref());
            state.start_asked(request.session_id.0.as_ref());
            state.send_prompt(id, request, Some(reply.clone())).await
        }
        PageToHost::History { id, request } => {
            let limit = request.limit.clamp(1, 2000) as usize;
            // A Codex or Claude chat that has not run here (brought in, or from before the
            // transcript of record) is read from its agent's own file: nothing starts.
            let sid = SessionId::new(request.session_id.clone());
            let first_open = request.before.is_none() && request.from.is_none();
            // Opening a chat is asking for it: mail waiting on a failed start tries again.
            if first_open {
                state.start_asked(&request.session_id);
            }
            if first_open && !state.connections.read().await.contains_key(&sid) {
                state.sync_mirror(&sid, false).await;
            }
            // A sub-agent: its record is this host's (under any of its names) or its agent's own,
            // read only.
            let (parent, parent_home) = {
                let list = state.sessions.read().await;
                let e = list.iter().find(|e| e.subagents.iter().any(|c| c.is(&request.session_id)));
                (e.and_then(|e| e.subagents.iter().find(|c| c.is(&request.session_id)).map(|c| (e.kind, e.session_id.0.to_string(), c.clone()))), e.map(|e| state.home_for(e)))
            };
            let recorded = |id: &str| state.transcripts.exists(id);
            let host_id = match &parent {
                _ if recorded(&request.session_id) => Some(request.session_id.clone()),
                Some((_, _, c)) => std::iter::once(&c.session_id).chain(c.aliases.iter()).map(|i| i.0.to_string()).find(|i| recorded(i)),
                None => None,
            };
            // Its title and task: from its agent's own records only for one this host never recorded (a
            // chat from elsewhere, or from before the transcript of record); one that ran here has them
            // from the protocol, on its card (its task as the parent's `session_message`).
            let about = match &parent {
                Some((kind, pid, _)) if first_open && host_id.is_none() => {
                    let (kind, pid, sid, home) = (*kind, pid.clone(), request.session_id.clone(), parent_home.clone().unwrap_or_else(crate::agent::home));
                    let g = state.registry.guard.clone();
                    tokio::task::spawn_blocking(move || crate::agent::subagent_about(&g, kind, &home, &pid, &sid)).await.unwrap_or_default()
                }
                _ => None,
            };
            // Else the title it is listed under.
            let about = about.or_else(|| {
                let (_, _, c) = parent.as_ref().filter(|_| first_open)?;
                (c.title != "sub-agent").then(|| wire::SubagentAbout { title: Some(c.title.clone()), task: None })
            });
            // The agent's own record is read when this host has none under any of its names.
            if let Some((kind, pid, _)) = parent.as_ref().filter(|_| first_open && host_id.is_none()) {
                let (kind, pid) = (*kind, pid.clone());
                let sub_id = request.session_id.clone();
                let home = parent_home.clone().unwrap_or_else(crate::agent::home);
                let (g, subs) = (state.registry.guard.clone(), state.subs.clone());
                let events: Vec<wire::HistoryEvent> = tokio::task::spawn_blocking(move || {
                    let mut seq = 0u64;
                    crate::agent::subagent_events_in(&g, kind, &home, &pid, &sub_id, &subs)
                        .into_iter()
                        .map(|ev| {
                            seq += 1;
                            match ev {
                                crate::mirror::Ev::Update(u, at) => {
                                    let mut n = agent_client_protocol_schema::v1::SessionNotification::new(SessionId::new(sub_id.clone()), u);
                                    let mut meta = serde_json::Map::new();
                                    meta.insert("agentChat".into(), serde_json::json!({ "seq": seq, "at": at }));
                                    n.meta = Some(meta);
                                    wire::HistoryEvent { seq, update: Some(n), turn_end: None }
                                }
                                crate::mirror::Ev::TurnEnd(r) => wire::HistoryEvent { seq, update: None, turn_end: Some(r) },
                            }
                        })
                        .collect()
                })
                .await
                .unwrap_or_default();
                let mut events = events;
                let images = state.state_dir.join("images");
                let folder = state.folder_of(&request.session_id).await;
                let events = tokio::task::spawn_blocking(move || {
                    crate::toolimages::lift_events(&mut events, &images, folder.as_deref());
                    events
                })
                .await
                .unwrap_or_default();
                let page = wire::HistoryPage { session_id: request.session_id, events, has_more: false, row: None, subagent: about };
                let _ = reply.send(HostToPage::Response { id, outcome: Ok(serde_json::to_value(page).unwrap_or_default()) });
                return;
            }
            // Read under the name the host recorded it by; answered under the name asked for.
            let from = host_id.unwrap_or_else(|| request.session_id.clone());
            let (events, has_more) = state.transcripts.page(&from, request.before, request.from, limit);
            // Pictures a tool returned in a record written before turn 78 are kept now; the page gets
            // where they are.
            let images = state.state_dir.join("images");
            let folder = state.folder_of(&request.session_id).await;
            let mut events = tokio::task::spawn_blocking(move || {
                let mut events = events;
                crate::toolimages::lift_events(&mut events, &images, folder.as_deref());
                events
            })
            .await
            .unwrap_or_default();
            if from != request.session_id {
                for ev in events.iter_mut() {
                    if let Some(n) = ev.update.as_mut() {
                        n.session_id = SessionId::new(request.session_id.clone());
                    }
                }
            }
            let page = wire::HistoryPage { session_id: request.session_id, events, has_more, row: None, subagent: about };
            let _ = reply.send(HostToPage::Response { id, outcome: Ok(serde_json::to_value(page).unwrap_or_default()) });
        }
        PageToHost::ListDirs { id, request } => {
            let listing = tokio::task::spawn_blocking(move || crate::discover::list_dirs_with(request.path.as_deref(), request.hidden, true))
                .await
                .unwrap_or_default();
            let _ = reply.send(HostToPage::Response { id, outcome: Ok(serde_json::to_value(listing).unwrap_or_default()) });
        }
        PageToHost::CreateDir { id, request } => {
            let outcome = match tokio::task::spawn_blocking(move || crate::discover::create_dir(&request.parent, &request.name, request.hidden)).await {
                Ok(Ok(listing)) => Ok(serde_json::to_value(listing).unwrap_or_default()),
                Ok(Err(e)) => Err(AcpError::internal_error().data(e)),
                Err(e) => Err(AcpError::internal_error().data(e.to_string())),
            };
            let _ = reply.send(HostToPage::Response { id, outcome });
        }
        PageToHost::DictationStart { .. } | PageToHost::DictationStop { .. } => {}
        PageToHost::Shutdown { id, session_id } => {
            state.shutdown(&SessionId::new(session_id)).await;
            let _ = reply.send(HostToPage::Response { id, outcome: Ok(serde_json::Value::Null) });
        }
        PageToHost::Archive { id, session_id, archived } => {
            state.archive(&SessionId::new(session_id), archived).await;
            let _ = reply.send(HostToPage::Response { id, outcome: Ok(serde_json::Value::Null) });
        }
        PageToHost::SetIcon { id, session_id, icon } => {
            let outcome = state.set_icon(&SessionId::new(session_id), icon).await.map(|_| serde_json::Value::Null).map_err(|e| AcpError::internal_error().data(e));
            let _ = reply.send(HostToPage::Response { id, outcome });
        }
        PageToHost::KeepRunning { id, session_id, on } => {
            state.keep_running(&SessionId::new(session_id), on).await;
            let _ = reply.send(HostToPage::Response { id, outcome: Ok(serde_json::Value::Null) });
        }
        PageToHost::Rename { id, session_id, name } => {
            state.rename(&SessionId::new(session_id), name).await;
            let _ = reply.send(HostToPage::Response { id, outcome: Ok(serde_json::Value::Null) });
        }
        PageToHost::FolderListed { path, listed } => {
            let p = std::path::Path::new(&path);
            if p.is_dir() {
                let f = crate::folder(&p.canonicalize().unwrap_or_else(|_| p.to_path_buf()));
                state.folders.lock().unwrap().set_listed(&f, listed);
                let _ = state.to_page.send(state.folders_msg());
            }
        }
        PageToHost::Project(op) => state.project_op(op).await,
        // Taken in the page's socket (the gate needs to know the page was rendered); never here.
        PageToHost::Mail { .. } => {}
        // Settings: a preference; nothing restarts and no chat stops.
        // Taken in the page's socket (it needs the page's id); never here.
        PageToHost::SetSettings { .. } => {}
        PageToHost::CheckAgents => state.check_agents().await,
        PageToHost::FeatureRpc { id, request } => {
            let outcome = crate::features::dispatch_rpc(state, &request).await;
            let _ = reply.send(HostToPage::Response { id, outcome });
        }
        PageToHost::SetFolderPrefs { folder, subagents, tools } => {
            let p = std::path::Path::new(&folder);
            let f = crate::folder(&p.canonicalize().unwrap_or_else(|_| p.to_path_buf()));
            state.folders.lock().unwrap().touch(&f);
            state.settings.lock().unwrap().set_folding(&f.path, subagents, tools, crate::settings::Writer::Editor);
            state.settings_changed(&[format!("folders.{}", f.path)]).await;
        }
        PageToHost::SaveLayout(l) => {
            let project_first = state.flag_on(wire::devflags::PROJECT_FIRST_WORKSPACES);
            let mut w = state.workspace.lock().unwrap();
            w.store.save_layout_for(&l.window, l.tabs, l.active, crate::workspace::now_ms(), project_first);
            w.save();
        }
        // Safe-Share: one window's switch, kept with its layout; every page hears whether any is on.
        PageToHost::SetSafeShare(x) => {
            {
                let mut w = state.workspace.lock().unwrap();
                w.store.set_safe_share(&x.window, x.on, crate::workspace::now_ms());
                w.save();
            }
            if x.on {
                state.safe_share_refresh().await;
            } else {
                let _ = state.to_page.send(state.safe_share_msg());
            }
        }
        PageToHost::QueueOp { session_id, op } => state.queue_op(&session_id, op).await,
        // On its own too: it reads the machine's conversations (seconds on a busy machine).
        PageToHost::Recent { id, request } => {
            let (state, reply) = (state.clone(), reply.clone());
            tokio::spawn(async move {
                let page = state.recent(request.offset as usize, request.limit.clamp(1, 500) as usize, &request).await;
                let _ = reply.send(HostToPage::Response { id, outcome: Ok(serde_json::to_value(page).unwrap_or_default()) });
            });
        }
        PageToHost::Import { id, source, session_id } => {
            let (state, reply) = (state.clone(), reply.clone());
            tokio::spawn(async move {
                let outcome = state
                    .import(&source, &session_id)
                    .await
                    .map(|e| serde_json::to_value(e).unwrap_or_default())
                    .map_err(|e| AcpError::internal_error().data(e));
                let _ = reply.send(HostToPage::Response { id, outcome });
            });
        }
        // The host's own command to an agent; a page asks with `QueueOp::TellNow`.
        PageToHost::Steer { .. } => {}
        PageToHost::BringIn { id, source, session_id } => {
            let (state, reply) = (state.clone(), reply.clone());
            tokio::spawn(async move {
                let outcome = state
                    .bring_in(&source, &session_id)
                    .await
                    .map(|e| serde_json::to_value(e).unwrap_or_default())
                    .map_err(|e| AcpError::internal_error().data(e));
                let _ = reply.send(HostToPage::Response { id, outcome });
            });
        }
        // Each question answered on its own: a page's messages are read one at a time, so a slow
        // one (a big repository's heat or status, a git hook) held up every later question of that page,
        // and New chat's here / new worktree choice never came. The page matches answers by id.
        PageToHost::Git { id, request } => {
            let (state, reply) = (state.clone(), reply.clone());
            tokio::spawn(async move {
                let outcome = git_request(&state, request).await.map_err(|e| AcpError::internal_error().data(e));
                let _ = reply.send(HostToPage::Response { id, outcome });
            });
        }
        // The Session viewer: read only, from the memory this instance captures to.
        PageToHost::Memory { id, request } => {
            let (state, reply) = (state.clone(), reply.clone());
            tokio::spawn(async move {
                let outcome = crate::dtview::request(&state, request).await.map_err(|e| AcpError::internal_error().data(e));
                let _ = reply.send(HostToPage::Response { id, outcome });
            });
        }
        // Settings › Memory on-demand actions (Run memory now, Run cleanup now, live pass status).
        PageToHost::MemoryAction { id, action } => {
            let (state, reply) = (state.clone(), reply.clone());
            tokio::spawn(async move {
                let outcome = state
                    .handle_memory_action(action)
                    .await
                    .and_then(|r| serde_json::to_value(r).map_err(|e| e.to_string()))
                    .map_err(|e| AcpError::internal_error().data(e));
                let _ = reply.send(HostToPage::Response { id, outcome });
            });
        }
        // A chat's earlier branch: its record as it was when the chat was rewound, to read.
        PageToHost::ReadOnly { id, source, session_id } if source == "branch" => {
            let found = state.sessions.read().await.iter().find_map(|e| e.branches.iter().find(|b| b.record == session_id).map(|b| (e.clone(), b.clone())));
            let outcome = match found {
                Some((e, b)) => {
                    let events = state.transcripts.read(&b.record);
                    let name = e.shown_name();
                    let row = wire::RecentRow {
                        id: b.record.clone(),
                        kind: e.kind,
                        source: "branch".into(),
                        title: format!("{name} · earlier branch"),
                        folder: e.folder.clone(),
                        updated_at: b.at.clone(),
                        // Its chat, so the pane names the chat's agent.
                        entry: Some(e.clone()),
                        resumable: false,
                        note: Some(format!("an earlier branch of {name}, as it was when you rewound it to \u{201c}{}\u{201d}", b.to)),
                        open_elsewhere: false,
                        terminal_run: None,
                    };
                    Ok(serde_json::to_value(wire::HistoryPage { session_id: b.record.clone(), events, has_more: false, row: Some(row), subagent: None }).unwrap_or_default())
                }
                None => Err(AcpError::internal_error().data("that earlier branch is not on this host")),
            };
            let _ = reply.send(HostToPage::Response { id, outcome });
        }
        PageToHost::ReadOnly { id, source, session_id } => {
            let idx = state.machine.clone();
            let images = state.state_dir.join("images");
            let (g, talks) = (state.registry.guard.clone(), state.talks.clone());
            let page = tokio::task::spawn_blocking(move || {
                let mut m = idx.lock().unwrap();
                m.refresh(false);
                let found = m.get(&source, &session_id)?;
                let scratch = m.scratch().to_path_buf();
                drop(m);
                let mut events = crate::machine::read_only(&g, &found, &scratch, &talks);
                crate::toolimages::lift_events(&mut events, &images, None);
                Some(wire::HistoryPage { session_id: session_id.clone(), events, has_more: false, row: Some(crate::machine::row(&found)), subagent: None })
            })
            .await
            .ok()
            .flatten();
            let outcome = page.map(|p| serde_json::to_value(p).unwrap_or_default()).ok_or_else(|| AcpError::internal_error().data("not found"));
            let _ = reply.send(HostToPage::Response { id, outcome });
        }
        PageToHost::Fork { id, session_id } => {
            // Starting the fork's agent takes seconds: answered when it is ready, without holding up
            // this page's other messages.
            let (state, reply) = (state.clone(), reply.clone());
            tokio::spawn(async move {
                let outcome = state
                    .fork(&SessionId::new(session_id))
                    .await
                    .map(|e| serde_json::to_value(&e).unwrap_or_default())
                    .map_err(|e| AcpError::internal_error().data(e));
                let _ = reply.send(HostToPage::Response { id, outcome });
            });
        }
        PageToHost::Rewind { id, session_id, seq } => {
            // The fork's agent takes seconds to open: answered when it is ready, without holding up this
            // page's other messages.
            let (state, reply) = (state.clone(), reply.clone());
            tokio::spawn(async move {
                let outcome = state
                    .rewind(&SessionId::new(session_id), seq)
                    .await
                    .map(|e| serde_json::to_value(&e).unwrap_or_default())
                    .map_err(|e| AcpError::internal_error().data(e));
                let _ = reply.send(HostToPage::Response { id, outcome });
            });
        }
        PageToHost::Resume { id, session_id } => {
            state.start_asked(&session_id);
            let sid = SessionId::new(session_id);
            let def = state.chat_def(&sid).await;
            let outcome = state.ensure_running(&sid).await.map(|_| serde_json::Value::Null).map_err(|e| AcpError::internal_error().data(in_use_elsewhere(def, e)));
            let _ = reply.send(HostToPage::Response { id, outcome });
        }
        PageToHost::KeyLog { line } => {
            // Only sent by a page opened with `?debug=keys`; one line per event, nothing else.
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(state.state_dir.join("key-events.log")) {
                let _ = writeln!(f, "{}", line.replace('\n', " "));
            }
        }
        // Stop (the button, Esc Esc): the chat's turn, and each of its sub-agents still working that its agent
        // lets the client cancel. The subagents RFD has a parent's cancel spare them (claude-agent-acp
        // 0.106.0 does), and gives each child its own `session/cancel` instead.
        PageToHost::Cancel(n) => {
            state.note_user_cancel(n.session_id.0.as_ref());
            let children = state.cancellable_children(&n.session_id).await;
            if let Some(c) = state.connections.read().await.get(&n.session_id) {
                c.send(PageToHost::Cancel(n));
                for child in children {
                    c.send(PageToHost::Cancel(agent_client_protocol_schema::v1::CancelNotification::new(child)));
                }
            }
        }
        PageToHost::SetConfigOption { id, request } => {
            let sent = {
                let conns = state.connections.read().await;
                if let Some(c) = conns.get(&request.session_id) {
                    c.send(PageToHost::SetConfigOption { id: id.clone(), request: request.clone() });
                    true
                } else {
                    false
                }
            };
            if !sent {
                match state.set_config_option_offline(request).await {
                    Ok(v) => {
                        let _ = reply.send(HostToPage::Response { id, outcome: Ok(v) });
                    }
                    Err(e) => {
                        let _ = reply.send(error_reply(id, e));
                    }
                }
            }
        }
        PageToHost::SetMode { id, request } => {
            match state.connections.read().await.get(&request.session_id) {
                Some(c) => c.send(PageToHost::SetMode { id, request }),
                None => {
                    let _ = reply.send(error_reply(id, format!("no session {}", request.session_id.0)));
                }
            }
        }
        // Held for a person's Allow, in the page's socket (it needs the page's id); never here.
        PageToHost::Revoke { .. } | PageToHost::AnswerChange { .. } | PageToHost::DismissChange { .. } | PageToHost::SetAllowedHosts { .. } => {}
        PageToHost::SetStartMode { id, request } => {
            let folder = crate::folder(&PathBuf::from(&request.folder));
            state.folders.lock().unwrap().touch(&folder);
            state.settings.lock().unwrap().set_start_mode(&folder.path, &request.agent, request.mode, crate::settings::Writer::Editor);
            state.settings_changed(&[format!("folders.{}", folder.path)]).await;
            let _ = reply.send(HostToPage::Response { id, outcome: Ok(serde_json::json!({})) });
        }
        PageToHost::Review { id, session_id } => {
            let folder = state.folder_of(&session_id).await;
            let r = review::load(&state.review_dir, &session_id, folder.as_deref(), &state.review_decisions.lock().unwrap());
            let _ = reply.send(HostToPage::Response { id, outcome: Ok(serde_json::to_value(r).unwrap_or_default()) });
        }
        PageToHost::ReviewDecide { id, request } => {
            let folder = state.folder_of(&request.session_id).await;
            let result = if request.accept {
                Ok(())
            } else {
                match folder.as_deref() {
                    Some(f) => review::restore(&state.review_dir, &request.session_id, f, &request.path),
                    None => Err("no such session".into()),
                }
            };
            match result {
                Ok(()) => {
                    let d = if request.accept { FileDecision::Accepted } else { FileDecision::Rejected };
                    state.review_decisions.lock().unwrap().insert((request.session_id.clone(), request.path.clone()), d);
                    let r = review::load(&state.review_dir, &request.session_id, folder.as_deref(), &state.review_decisions.lock().unwrap());
                    let _ = reply.send(HostToPage::Response { id, outcome: Ok(serde_json::to_value(r).unwrap_or_default()) });
                }
                Err(e) => {
                    let _ = reply.send(error_reply(id, e));
                }
            }
        }
        PageToHost::DismissSubagents { session_id, children } => state.dismiss_subagents(&session_id, &children).await,
        // Per page: handled in `page_socket`, which knows the connection.
        PageToHost::ShowingChats { .. } => {}
        PageToHost::Permissions { .. } => {}
        PageToHost::OpenInEditor { path, line } => open_in_editor(state, &path, line).await,
        PageToHost::ResolvePaths { id, session_id, paths } => {
            let folder = state.folder_of(&session_id).await;
            let results = paths
                .into_iter()
                .map(|raw| {
                    let hit = folder.as_ref().and_then(|f| crate::files::resolve(f, &raw));
                    wire::ResolvedPath {
                        raw,
                        rel: hit.as_ref().map(|h| h.0.clone()),
                        abs: hit.map(|h| h.1.display().to_string()),
                    }
                })
                .collect();
            let value = serde_json::to_value(wire::ResolvedPaths { results }).unwrap_or_default();
            let _ = reply.send(HostToPage::Response { id, outcome: Ok(value) });
        }
        PageToHost::PermissionAnswer { id, response } => {
            // Handled mutably at WS ingress via `route_permission_answer`; if ever called directly here,
            // route through the same single-owner / password-stripping path (default rendered=false).
            state.route_permission_answer(id, response, false).await;
        }
    }
}

impl HostState {
    /// Send a prompt into a chat: the person's words go into the transcript of record as the user's
    /// chunks and to every page, then to the agent (a chat from an earlier run is resumed first,
    /// without holding up other messages). `reply` is the asking page, told if resuming fails.
    pub async fn send_prompt(
        self: &Arc<Self>,
        id: RequestId,
        request: agent_client_protocol_schema::v1::PromptRequest,
        reply: Option<tokio::sync::mpsc::UnboundedSender<HostToPage>>,
    ) {
        self.send_prompt_mail(id, request, reply, None).await
    }

    /// The same; a delivered message is recorded with its card (`_meta.agentChatMail` on its
    /// words), so every page draws it as mail, never as the owner's message.
    async fn send_prompt_mail(
        self: &Arc<Self>,
        id: RequestId,
        request: agent_client_protocol_schema::v1::PromptRequest,
        reply: Option<tokio::sync::mpsc::UnboundedSender<HostToPage>>,
        mail: Option<wire::mail::MailMeta>,
    ) {
        self.send_prompt_mails(id, request, reply, vec![mail]).await
    }

    /// The same, with each of its text blocks' mail (waiting mail goes in as one message): the
    /// k-th text block carries `mails[k]`'s card, the last one's when there are fewer.
    async fn send_prompt_mails(
        self: &Arc<Self>,
        id: RequestId,
        request: agent_client_protocol_schema::v1::PromptRequest,
        reply: Option<tokio::sync::mpsc::UnboundedSender<HostToPage>>,
        mails: Vec<Option<wire::mail::MailMeta>>,
    ) {
        let mail = mails.iter().flatten().next().cloned();
        let mut text_no = 0usize;
        let sid = request.session_id.clone();
        self.bump_restart_epoch(sid.0.as_ref());
        self.reset_sandbox_autodeny_chain(sid.0.as_ref());
        // An image the page sent as a reference to what the host keeps goes to the agent
        // with its bytes; one that can't be read stops the message, so no `[imageN]` goes without it.
        let mut request = request;
        match crate::attach::fill_images(&self.state_dir.join("images"), &request.prompt) {
            Ok(filled) => request.prompt = filled,
            Err(e) => {
                let message = format!("not sent: {e}");
                match reply {
                    Some(r) => {
                        let _ = r.send(error_reply(id, message));
                    }
                    None => {
                        let _ = self.to_page.send(HostToPage::Turn(wire::TurnNote { session_id: sid.0.to_string(), running: false, stop_reason: None, error: Some(message), held: false }));
                    }
                }
                return;
            }
        }
        // The record keeps pasted images as files in the host's state, not their bytes.
        let recorded = crate::attach::record_blocks(&self.state_dir.join("images"), &sid.0, &request.prompt);
        for b in &recorded {
            let mut chunk = agent_client_protocol_schema::v1::ContentChunk::new(b.clone());
            if let agent_client_protocol_schema::v1::ContentBlock::Text(_) = b {
                if let Some(Some(m)) = mails.get(text_no).or(mails.last()) {
                    chunk.meta = Some(mail_chunk_meta(m));
                }
                text_no += 1;
            }
            let mut n = agent_client_protocol_schema::v1::SessionNotification::new(
                sid.clone(),
                agent_client_protocol_schema::v1::SessionUpdate::UserMessageChunk(chunk),
            );
            let at = crate::now_ms();
            let line_at = self.stamp_live_at(sid.0.as_ref()).then(crate::now_rfc3339);
            let mut meta = serde_json::Map::new();
            meta.insert("agentChat".into(), serde_json::json!({ "at": at }));
            n.meta = Some(meta);
            let seq = self.transcripts.update_at(&n, line_at);
            if let Some(m) = n.meta.as_mut() {
                m.insert("agentChat".into(), serde_json::json!({ "seq": seq, "at": at }));
            }
            // Other pages draw the person's message from this; the page that sent it already has.
            let _ = self.to_page.send(HostToPage::SessionUpdate(n));
        }
        if let Some(text) = request.prompt.iter().find_map(|b| match b {
            agent_client_protocol_schema::v1::ContentBlock::Text(t) => Some(t.text.clone()),
            _ => None,
        }) {
            if mail.is_none() {
                self.title_if_untitled(&sid, &text).await;
            }
        }
        let state = self.clone();
        tokio::spawn(async move {
            if let Err(e) = state.ensure_running(&sid).await {
                state.running.lock().unwrap().remove(sid.0.as_ref());
                let message = format!("could not resume the session: {e}");
                match reply {
                    Some(r) => {
                        let _ = r.send(error_reply(id, message));
                    }
                    None => {
                        let _ = state.to_page.send(HostToPage::Turn(wire::TurnNote { session_id: sid.0.to_string(), running: false, stop_reason: None, error: Some(message), held: false }));
                    }
                }
                return;
            }
            if let Some(c) = state.connections.read().await.get(&sid) {
                c.send(PageToHost::Prompt { id, request });
            }
        });
    }

    /// Default maximum age (15 min) for waking interrupted chats after Gateway restart.
    const MAX_WAKE_AGE_SECS: u64 = 900;
    const RESTART_RECOVERY_FILE: &'static str = "restart-recovery.json";
    const RESTART_WAKE_PROMPT: &'static str = "[Pioneer] The Pioneer Gateway restarted while you were mid-turn. Please check the current state of your work (files, git status, or running services) and carry on where you left off.";

    fn restart_recovery_path(&self) -> PathBuf {
        self.state_dir.join(Self::RESTART_RECOVERY_FILE)
    }

    fn write_restart_recovery_ids(&self, mut ids: Vec<String>) {
        let path = self.restart_recovery_path();
        if ids.is_empty() {
            let _ = std::fs::remove_file(&path);
            return;
        }
        ids.sort();
        ids.dedup();
        let snap = serde_json::json!({
            "recorded_at_ms": crate::now_ms(),
            "sessions": ids,
        });
        if let Ok(bytes) = serde_json::to_vec_pretty(&snap) {
            let _ = crate::services::write_whole(&path, &bytes);
        }
    }

    /// Derive eligible active-turn session IDs from `self.running` excluding any session currently
    /// waiting on an open permission gate (`WaitingOnYou`) or archived/elsewhere/held (BLOCK #2A).
    fn eligible_recovery_ids_with(&self, sessions: Option<&[SessionEntry]>) -> Vec<String> {
        let running: Vec<String> = self.running.lock().unwrap().iter().cloned().collect();
        if running.is_empty() {
            return Vec::new();
        }
        let gated: std::collections::HashSet<String> = self
            .open_gates
            .lock()
            .unwrap()
            .iter()
            .map(|(_, r)| r.session_id.0.to_string())
            .collect();
        running
            .into_iter()
            .filter(|sid| !gated.contains(sid))
            .filter(|sid| match sessions {
                Some(list) => list
                    .iter()
                    .find(|e| e.session_id.0.as_ref() == sid)
                    .is_none_or(|e| e.archived_at.is_none() && e.elsewhere.is_none() && e.held.is_none()),
                None => true,
            })
            .collect()
    }

    /// Sync flush called immediately from `turn_started()` and `open_gates` transitions (BLOCK #2A:
    /// never gated on `sessions_dirty`).
    pub fn flush_restart_recovery_sync(&self) {
        if !self.flag_on(wire::devflags::GATEWAY_RESTART_RECOVERY) {
            return;
        }
        let guard = self.sessions.try_read().ok();
        let ids = self.eligible_recovery_ids_with(guard.as_deref().map(Vec::as_slice));
        self.write_restart_recovery_ids(ids);
    }

    /// Authoritative async flush called from `turn_finished()`, `shutdown_inner()`, and `SIGTERM`.
    pub async fn flush_restart_recovery_async(&self) {
        if !self.flag_on(wire::devflags::GATEWAY_RESTART_RECOVERY) {
            return;
        }
        let guard = self.sessions.read().await;
        let ids = self.eligible_recovery_ids_with(Some(&guard));
        drop(guard);
        self.write_restart_recovery_ids(ids);
    }

    /// Consume-once read & atomic delete of `<state_dir>/restart-recovery.json` on startup (BLOCK #2B).
    /// Returns `None` if absent, invalid, empty, or older than `MAX_WAKE_AGE_SECS`.
    pub fn consume_restart_recovery_snapshot(&self) -> Option<Vec<String>> {
        let path = self.restart_recovery_path();
        let raw = std::fs::read_to_string(&path).ok()?;
        // Delete immediately BEFORE spawning any wake task to guarantee crash-loop safety!
        let _ = std::fs::remove_file(&path);
        let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
        let recorded_at_ms = v.get("recorded_at_ms")?.as_u64()?;
        let max_age_secs = std::env::var("PIONEER_CHAT_MAX_WAKE_AGE_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(Self::MAX_WAKE_AGE_SECS);
        let age_ms = crate::now_ms().saturating_sub(recorded_at_ms);
        if age_ms > max_age_secs.saturating_mul(1000) {
            eprintln!("recovery: ignoring stale restart-recovery.json ({}s old > {max_age_secs}s)", age_ms / 1000);
            return None;
        }
        let ids: Vec<String> = v
            .get("sessions")?
            .as_array()?
            .iter()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .filter(|s| !s.is_empty())
            .collect();
        if ids.is_empty() { None } else { Some(ids) }
    }

    /// Wake each eligible interrupted session with concurrency bounded to 3, reusing `send_system_prompt`
    /// so `_meta.agentChatSystem` (`kind: "restart-wake"`) is persisted cleanly and untitled chats keep their title.
    pub async fn wake_interrupted_sessions(self: &Arc<Self>, session_ids: Vec<String>) {
        if !self.flag_on(wire::devflags::GATEWAY_RESTART_RECOVERY) || session_ids.is_empty() {
            return;
        }
        let sem = Arc::new(tokio::sync::Semaphore::new(3));
        let mut handles = Vec::with_capacity(session_ids.len());
        for raw_sid in session_ids {
            let me = self.clone();
            let permit = sem.clone().acquire_owned().await;
            let Ok(permit) = permit else { break };
            handles.push(tokio::spawn(async move {
                let _permit = permit;
                let sid = SessionId::new(raw_sid.clone());
                let eligible = {
                    let list = me.sessions.read().await;
                    list.iter()
                        .find(|e| e.session_id == sid)
                        .is_some_and(|e| e.archived_at.is_none() && e.held.is_none() && e.elsewhere.is_none())
                };
                if !eligible {
                    return;
                }
                if me.running.lock().unwrap().contains(&raw_sid)
                    || me.queues.lock().unwrap().get(&raw_sid).is_some_and(|q| !q.is_empty())
                {
                    return;
                }
                if let Err(e) = me.start_existing(&sid).await {
                    eprintln!("recovery: failed to reopen interrupted chat {raw_sid}: {e:?}");
                    return;
                }
                if me.running.lock().unwrap().contains(&raw_sid)
                    || me.queues.lock().unwrap().get(&raw_sid).is_some_and(|q| !q.is_empty())
                {
                    return;
                }
                let meta = wire::system_notice_meta_at("restart-wake", "gateway", crate::now_ms());
                if me.send_system_prompt(&sid, Self::RESTART_WAKE_PROMPT.to_owned(), meta).await {
                    eprintln!("recovery: woke interrupted chat {raw_sid}");
                }
            }));
        }
        for h in handles {
            let _ = h.await;
        }
    }

    /// Send a Gateway-originated system prompt into an already-live session (Lock-In #2, shared by
    ///  and):
    /// - Stamps `system_meta` (e.g. `_meta.agentChatSystem`) onto `ContentChunk.meta`,
    /// - Records into `transcript.jsonl` with real UTC `Line.at` (when `stamp_live_at` is enabled)
    ///   and broadcasts via `HostToPage::SessionUpdate`,
    /// - Explicitly SKIPS `title_if_untitled` so untitled chats are never renamed to system text,
    /// - Dispatches `PageToHost::Prompt` onto the live `AgentConnection`.
    pub async fn send_system_prompt(
        self: &Arc<Self>,
        sid: &SessionId,
        text: String,
        system_meta: serde_json::Map<String, serde_json::Value>,
    ) -> bool {
        if !self.connections.read().await.contains_key(sid) {
            return false;
        }
        let block = agent_client_protocol_schema::v1::ContentBlock::from(text);
        let mut chunk = agent_client_protocol_schema::v1::ContentChunk::new(block.clone());
        chunk.meta = Some(system_meta);
        let mut n = agent_client_protocol_schema::v1::SessionNotification::new(
            sid.clone(),
            agent_client_protocol_schema::v1::SessionUpdate::UserMessageChunk(chunk),
        );
        let at = crate::now_ms();
        let line_at = self.stamp_live_at(sid.0.as_ref()).then(crate::now_rfc3339);
        let mut meta = serde_json::Map::new();
        meta.insert("agentChat".into(), serde_json::json!({ "at": at }));
        n.meta = Some(meta);
        let seq = self.transcripts.update_at(&n, line_at);
        if let Some(m) = n.meta.as_mut() {
            m.insert("agentChat".into(), serde_json::json!({ "seq": seq, "at": at }));
        }
        let _ = self.to_page.send(HostToPage::SessionUpdate(n));
        let req_no = self.queue_ids.fetch_add(1, Ordering::Relaxed);
        let id = RequestId::Str(format!("host-sys-{req_no}"));
        let request = agent_client_protocol_schema::v1::PromptRequest::new(sid.clone(), vec![block]);
        if let Some(conn) = self.connections.read().await.get(sid) {
            conn.send(PageToHost::Prompt { id, request });
            true
        } else {
            false
        }
    }

    /// Append a **display-only** Gateway system notice to a session's transcript and push a
    /// `HostToPage::SessionUpdate` to connected pages — with **ZERO `PromptRequest`** so the
    /// agent is never woken or given a turn (used for transparent draft audit rows).
    pub fn record_display_notice(
        &self,
        sid: &SessionId,
        text: String,
        system_meta: serde_json::Map<String, serde_json::Value>,
    ) -> u64 {
        let block = agent_client_protocol_schema::v1::ContentBlock::from(text);
        let mut chunk = agent_client_protocol_schema::v1::ContentChunk::new(block);
        chunk.meta = Some(system_meta);
        let mut n = agent_client_protocol_schema::v1::SessionNotification::new(
            sid.clone(),
            agent_client_protocol_schema::v1::SessionUpdate::UserMessageChunk(chunk),
        );
        let at = crate::now_ms();
        let line_at = self.stamp_live_at(sid.0.as_ref()).then(crate::now_rfc3339);
        let mut meta = serde_json::Map::new();
        meta.insert("agentChat".into(), serde_json::json!({ "at": at }));
        n.meta = Some(meta);
        let seq = self.transcripts.update_at(&n, line_at);
        if let Some(m) = n.meta.as_mut() {
            m.insert("agentChat".into(), serde_json::json!({ "seq": seq, "at": at }));
        }
        let _ = self.to_page.send(HostToPage::SessionUpdate(n));
        seq
    }

    /// Record that OS file protection auto-denied a secret root during the active turn.
    /// Resets `post_deny_reply_chars` so only assistant text emitted *after* this refusal counts
    /// as recovery.
    pub fn note_sandbox_auto_deny(&self, session: &str, root: &str) {
        let root = root.trim();
        let root = if root.is_empty() { "protected secret directory" } else { root };
        let mut map = self.sandbox_autodeny.lock().unwrap();
        let st = map.entry(session.to_owned()).or_default();
        if !st.blocked_this_turn.iter().any(|r| r == root) {
            st.blocked_this_turn.push(root.to_owned());
        }
        st.post_deny_reply_chars = 0;
    }

    /// Count live non-whitespace assistant reply text emitted after a sandbox auto-deny in the
    /// current turn so recovered agents do not receive redundant wake-up prompts.
    pub fn note_agent_reply_chunk(&self, session: &str, text: &str) {
        let non_ws = text.chars().filter(|c| !c.is_whitespace()).count();
        if non_ws == 0 {
            return;
        }
        let mut map = self.sandbox_autodeny.lock().unwrap();
        if let Some(st) = map.get_mut(session) {
            if !st.blocked_this_turn.is_empty() {
                st.post_deny_reply_chars = st.post_deny_reply_chars.saturating_add(non_ws);
            }
        }
    }

    /// Mark that the owner explicitly cancelled/stopped the active turn so turn-end never
    /// auto-wakes or flashes cancel errors after a manual stop.
    pub fn note_user_cancel(&self, session: &str) {
        self.cancel_requested.lock().unwrap().insert(session.to_owned());
        let mut map = self.sandbox_autodeny.lock().unwrap();
        map.entry(session.to_owned()).or_default().user_cancelled = true;
    }

    /// Whether the owner explicitly cancelled/stopped the active turn for `session`.
    pub fn is_cancel_requested(&self, session: &str) -> bool {
        self.cancel_requested.lock().unwrap().contains(session)
    }

    /// Whether an adapter error string indicates request/turn cancellation.
    pub(crate) fn is_cancel_error_message(msg: &str) -> bool {
        let lower = msg.to_ascii_lowercase();
        lower.contains("cancel") || lower.contains("aborted") || lower.contains("interrupted")
    }

    /// Reset the sandbox-auto-deny wake chain when a new real user/queued/mail message is sent.
    pub fn reset_sandbox_autodeny_chain(&self, session: &str) {
        self.sandbox_autodeny.lock().unwrap().remove(session);
    }

    /// Clear per-turn auto-deny tracking at the start of a turn while preserving the chain-level
    /// loop-breaker (`wake_count` and `woken_roots`) across auto-woken turns.
    fn begin_sandbox_autodeny_turn(&self, session: &str) {
        let mut map = self.sandbox_autodeny.lock().unwrap();
        if let Some(st) = map.get_mut(session) {
            st.blocked_this_turn.clear();
            st.post_deny_reply_chars = 0;
            st.user_cancelled = false;
        }
    }

    /// Inspect turn-end state after `OsProtectionBlocked` and dispatch a single loop-safe system
    /// continuation prompt if the agent stopped without a substantive post-denial reply and the
    /// user did not cancel the turn.
    pub async fn maybe_dispatch_sandbox_autodeny_wake(self: &Arc<Self>, session: &SessionId) -> bool {
        if !self.flag_on(wire::devflags::PERM_AUTO_DENY_SECRET_ROOTS) {
            return false;
        }
        let sid_str = session.0.as_ref();
        // Always consume per-turn tracking even when a guard prevents dispatching so stale state
        // never leaks into a later turn.
        let decision: Option<(Vec<String>, u8)> = {
            let running = self.running.lock().unwrap();
            let queues = self.queues.lock().unwrap();
            let mut map = self.sandbox_autodeny.lock().unwrap();
            let Some(st) = map.get_mut(sid_str) else {
                return false;
            };
            let blocked = std::mem::take(&mut st.blocked_this_turn);
            let post_chars = std::mem::take(&mut st.post_deny_reply_chars);
            let user_cancelled = std::mem::take(&mut st.user_cancelled);

            if blocked.is_empty()
                || user_cancelled
                || post_chars >= MIN_SUBSTANTIVE_POST_DENY_CHARS
                || running.contains(sid_str)
                || queues.get(sid_str).is_some_and(|q| !q.is_empty())
            {
                None
            } else if st.wake_count >= MAX_SANDBOX_AUTODENY_WAKES {
                eprintln!(
                    "permissions: sandbox auto-deny loop-breaker stopped wake for {} (reached {}/{MAX_SANDBOX_AUTODENY_WAKES})",
                    session.0, st.wake_count
                );
                None
            } else {
                let new_roots: Vec<String> = blocked
                    .into_iter()
                    .filter(|r| !st.woken_roots.iter().any(|w| w == r))
                    .collect();
                if new_roots.is_empty() {
                    eprintln!(
                        "permissions: sandbox auto-deny loop-breaker skipped repeat wake for {} (path already woken in this chain)",
                        session.0
                    );
                    None
                } else {
                    st.wake_count += 1;
                    st.woken_roots.extend(new_roots.iter().cloned());
                    Some((new_roots, st.wake_count))
                }
            }
        };
        let Some((new_roots, wake_no)) = decision else {
            return false;
        };
        if !self.connections.read().await.contains_key(session) {
            return false;
        }
        let session_eligible = {
            let list = self.sessions.read().await;
            list.iter().find(|e| &e.session_id == session).is_some_and(|e| {
                e.archived_at.is_none() && e.elsewhere.is_none() && e.held.is_none()
            })
        };
        if !session_eligible {
            return false;
        }
        let paths = new_roots.join(", ");
        let prompt = format!(
            "[Pioneer] Access to {paths} was automatically blocked by OS file protection (cannot be granted). Please continue your task without accessing that path, or explain what hands-on step the owner can run in their own terminal."
        );
        let sent = self
            .send_system_prompt(
                session,
                prompt,
                wire::system_notice_meta("sandbox_autodeny_wake", "gateway"),
            )
            .await;
        if sent {
            eprintln!(
                "permissions: auto-woke {} after OS protection blocked {paths} (wake {wake_no}/{MAX_SANDBOX_AUTODENY_WAKES})",
                session.0
            );
        }
        sent
    }

    /// Load `queues.json` on startup, clearing any stale `mid_turn` flag because no steer RPC is
    /// still in flight across a Gateway restart.
    fn load_queues_file(path: &std::path::Path) -> HashMap<String, Vec<wire::Queued>> {
        let mut map: HashMap<String, Vec<wire::Queued>> = std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        for items in map.values_mut() {
            for item in items.iter_mut() {
                item.mid_turn = false;
                item.steer_id = None;
            }
        }
        map
    }

    fn current_turn_epoch(&self, session: &str) -> u64 {
        self.turn_epochs.lock().unwrap().get(session).copied().unwrap_or(0)
    }

    fn bump_turn_epoch(&self, session: &str) -> u64 {
        let mut epochs = self.turn_epochs.lock().unwrap();
        let e = epochs.entry(session.to_owned()).or_insert(0);
        *e += 1;
        *e
    }

    fn visible_inflight_steers(&self, session: &str) -> Vec<wire::InflightSteer> {
        self.inflight_steers
            .lock()
            .unwrap()
            .get(session)
            .map(|v| v.iter().map(InflightSteerRecord::to_wire).collect())
            .unwrap_or_default()
    }

    /// Clear any in-flight mid-turn steers for `session`, unmark their `queues` entries back to
    /// ordinary untold items, mark their mail back to `"queued"`, and broadcast the updated queue.
    /// Returns `true` if any in-flight steer or `mid_turn` queue item was restored.
    fn restore_inflight_steers(&self, session: &str) -> bool {
        let cleared_inflight = self
            .inflight_steers
            .lock()
            .unwrap()
            .remove(session)
            .is_some_and(|v| !v.is_empty());
        self.steer_again.lock().unwrap().remove(session);
        self.steer_mail.lock().unwrap().remove(session);
        let (restored_items, restored_mails) = {
            let mut q = self.queues.lock().unwrap();
            let mut restored = false;
            let mut mails = Vec::new();
            if let Some(v) = q.get_mut(session) {
                for m in v.iter_mut() {
                    if m.mid_turn {
                        m.mid_turn = false;
                        m.steer_id = None;
                        restored = true;
                        if let Some(mm) = &m.mail {
                            mails.push(mm.clone());
                        }
                    }
                }
            }
            (restored, mails)
        };
        if !restored_mails.is_empty() {
            for mm in &restored_mails {
                self.mail_mark(mm, session, "queued");
            }
            self.mail_changed();
        }
        if cleared_inflight || restored_items {
            self.bump_turn_epoch(session);
            self.queue_changed(session);
            true
        } else {
            false
        }
    }

    /// A chat's turn started: every page shows it running.
    pub fn turn_started(&self, session: &SessionId) {
        self.bump_turn_epoch(session.0.as_ref());
        self.cancel_requested.lock().unwrap().remove(session.0.as_ref());
        self.send_now_pending.lock().unwrap().remove(session.0.as_ref());
        self.send_now_promote.lock().unwrap().remove(session.0.as_ref());
        self.begin_sandbox_autodeny_turn(session.0.as_ref());
        self.running.lock().unwrap().insert(session.0.to_string());
        self.flush_restart_recovery_sync();
        let _ = self.to_page.send(HostToPage::Turn(wire::TurnNote { session_id: session.0.to_string(), running: true, stop_reason: None, error: None, held: false }));
    }

    /// A prompt goes to the chat's agent: it is the latest, so the answer of any earlier one
    /// ends nothing. Returns its number.
    pub fn prompt_sent(&self, session: &SessionId) -> u64 {
        let mut t = self.turns.lock().unwrap();
        let h = t.entry(session.0.to_string()).or_default();
        h.latest += 1;
        h.latest
    }

    /// The answer to prompt `prompt` came after a later prompt was sent: a turn the adapter held open and
    /// handed off. The later prompt's turn is the one running.
    pub fn superseded(&self, session: &SessionId, prompt: u64) -> bool {
        self.turns.lock().unwrap().get(session.0.as_ref()).is_some_and(|t| t.latest != prompt)
    }

    /// No turn of its own is working: a message goes in now, as a prompt.
    fn takes_a_prompt(&self, session: &str) -> bool {
        !self.running.lock().unwrap().contains(session)
    }

    /// Note a turn's end (from an agent's callback); `serve`'s loop carries it out.
    pub fn turn_ended(&self, session: &SessionId, outcome: Result<agent_client_protocol_schema::v1::StopReason, String>) {
        let _ = self.turn_done.send((session.clone(), outcome));
    }

    /// A chat's turn ended: every page is told (once, from here), then the next queued message goes.
    pub async fn turn_finished(self: &Arc<Self>, session: &SessionId, outcome: Result<agent_client_protocol_schema::v1::StopReason, String>) {
        self.running.lock().unwrap().remove(session.0.as_ref());
        self.bump_turn_epoch(session.0.as_ref());
        self.cancel_host_exec_gates(session);
        self.clear_open_gates_for_session(session);
        self.flush_restart_recovery_async().await;
        // Commands the turn left running are background commands now.
        for n in self.left_running(session).await {
            self.forward_note(n);
        }
        let user_cancelled = self.cancel_requested.lock().unwrap().remove(session.0.as_ref());
        let drain_after_cancel = self.send_now_pending.lock().unwrap().remove(session.0.as_ref());
        let promote_id = self.send_now_promote.lock().unwrap().remove(session.0.as_ref());
        let is_err = outcome.is_err();
        let (stop_reason, error) = match outcome {
            Ok(r) => (Some(r), None),
            Err(e) if user_cancelled && Self::is_cancel_error_message(&e) => {
                (Some(agent_client_protocol_schema::v1::StopReason::Cancelled), None)
            }
            Err(e) => (None, Some(e)),
        };
        let _ = self.to_page.send(HostToPage::Turn(wire::TurnNote { session_id: session.0.to_string(), running: false, stop_reason, error, held: false }));
        // On user cancel or error, any pending in-flight steers will never run autonomously in the
        // adapter, so clear them immediately (late `-32800` callbacks will be ignored by epoch).
        // On normal `EndTurn`, if an in-flight steer RPC is still pending inside a v2 adapter
        // (autonomous follow-up turn), let that RPC settle instead of double-sending it here.
        let (cleared_inflight, pending_auto_followup) = if user_cancelled || is_err {
            let cleared = self
                .inflight_steers
                .lock()
                .unwrap()
                .remove(session.0.as_ref())
                .is_some_and(|v| !v.is_empty());
            (cleared, false)
        } else {
            let has_inflight = self
                .inflight_steers
                .lock()
                .unwrap()
                .get(session.0.as_ref())
                .is_some_and(|v| !v.is_empty());
            (false, has_inflight)
        };
        let should_drain = (!user_cancelled || drain_after_cancel) && !pending_auto_followup;
        let (next, restored_mid_turn) = {
            let mut q = self.queues.lock().unwrap();
            let mut restored = false;
            if !pending_auto_followup {
                if let Some(v) = q.get_mut(session.0.as_ref()) {
                    for m in v.iter_mut() {
                        if m.mid_turn {
                            m.mid_turn = false;
                            m.steer_id = None;
                            restored = true;
                            if let Some(mm) = &m.mail {
                                self.mail_mark(mm, session.0.as_ref(), "queued");
                            }
                        }
                    }
                    if should_drain {
                        if let Some(pid) = promote_id.as_deref() {
                            if let Some(pos) = v.iter().position(|m| m.id == pid) {
                                let item = v.remove(pos);
                                v.insert(0, item);
                            }
                        }
                    }
                }
            }
            let next = if should_drain {
                q.get_mut(session.0.as_ref()).filter(|v| !v.is_empty()).map(|v| v.remove(0))
            } else {
                None
            };
            (next, restored)
        };
        if (restored_mid_turn || cleared_inflight) && next.is_none() {
            self.queue_changed(session.0.as_ref());
        }
        // Bounded fallback for `pending_auto_followup`: if a normal turn ended with an in-flight
        // steer still awaiting an autonomous follow-up turn, recover it back to queued + drain
        // after 12 seconds if no new turn started and the adapter never answered.
        if pending_auto_followup {
            let epoch_at_end = self.current_turn_epoch(session.0.as_ref());
            let host_fb = Arc::clone(self);
            let sid_fb = session.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(12)).await;
                if host_fb.current_turn_epoch(sid_fb.0.as_ref()) != epoch_at_end
                    || !host_fb.takes_a_prompt(sid_fb.0.as_ref())
                {
                    return;
                }
                if host_fb.restore_inflight_steers(sid_fb.0.as_ref()) {
                    let _ = host_fb.drain.send(sid_fb);
                }
            });
        }
        // The mail this turn had is filed.
        self.mail_turn_ended(session.0.as_ref());
        if let Some(m) = next {
            self.queue_changed(session.0.as_ref());
            if let Some(mm) = &m.mail {
                self.mail_mark(mm, session.0.as_ref(), "sent");
                self.mail_changed();
            }
            self.send_queued(session, m.text, m.blocks, m.mail).await;
        } else {
            self.maybe_dispatch_sandbox_autodeny_wake(session).await;
        }
    }

    async fn send_queued(self: &Arc<Self>, session: &SessionId, text: String, blocks: Vec<agent_client_protocol_schema::v1::ContentBlock>, mail: Option<wire::mail::MailMeta>) {
        let n = self.queue_ids.fetch_add(1, Ordering::Relaxed);
        let id = RequestId::Str(format!("host-queue-{n}"));
        let mut prompt = vec![agent_client_protocol_schema::v1::ContentBlock::from(text)];
        prompt.extend(blocks);
        let request = agent_client_protocol_schema::v1::PromptRequest::new(session.clone(), prompt);
        self.send_prompt_mail(id, request, None, mail).await;
    }

    /// Everything waiting in a chat's queue, as one message (waiting mail for one session goes in as
    /// one message after one start): each item's words and what it carries, in order, each mail with its card.
    /// Nothing when a turn runs (it goes at the turn's end).
    pub(super) async fn send_all_queued(self: &Arc<Self>, session: &SessionId) {
        let items: Vec<wire::Queued> = {
            if !self.takes_a_prompt(session.0.as_ref()) {
                return;
            }
            let mut q = self.queues.lock().unwrap();
            let Some(v) = q.get_mut(session.0.as_ref()) else { return };
            let (go, keep): (Vec<wire::Queued>, Vec<wire::Queued>) = std::mem::take(v).into_iter().partition(|m| !m.mid_turn);
            *v = keep;
            go
        };
        if items.is_empty() {
            return;
        }
        // Its turn starts now: anything arriving meanwhile waits for its end.
        self.running.lock().unwrap().insert(session.0.to_string());
        self.queue_changed(session.0.as_ref());
        let mut prompt = Vec::new();
        let mut mails = Vec::new();
        for m in items {
            if let Some(mm) = &m.mail {
                self.mail_mark(mm, session.0.as_ref(), "sent");
            }
            prompt.push(agent_client_protocol_schema::v1::ContentBlock::from(m.text));
            prompt.extend(m.blocks);
            mails.push(m.mail);
        }
        self.mail_changed();
        eprintln!("sessions: {} gets {} waiting message(s) as one", session.0, mails.len());
        let n = self.queue_ids.fetch_add(1, Ordering::Relaxed);
        let id = RequestId::Str(format!("host-queue-{n}"));
        let request = agent_client_protocol_schema::v1::PromptRequest::new(session.clone(), prompt);
        self.send_prompt_mails(id, request, None, mails).await;
    }

    /// Only untold (pending) queued messages are surfaced to pages as chips above the composer.
    /// In-flight mid-turn injections (`mid_turn == true`) stay tracked internally on the host for
    /// single-flight ordering and failure recovery without rendering a holding chip.
    fn visible_queue_items(items: &[wire::Queued]) -> Vec<wire::Queued> {
        items.iter().filter(|m| !m.mid_turn).cloned().collect()
    }

    fn queue_changed(&self, session: &str) {
        self.queue_changed_note(session, None);
    }

    fn queue_changed_note(&self, session: &str, note: Option<String>) {
        let (items, all) = {
            let q = self.queues.lock().unwrap();
            let visible = q.get(session).map(|v| Self::visible_queue_items(v)).unwrap_or_default();
            // Persist all queued entries (including in-flight mid-turn items) on disk so a Gateway
            // restart mid-steer never loses user words or mail; only the page view hides them.
            let persist: HashMap<&String, &Vec<wire::Queued>> = q
                .iter()
                .filter(|(_, v)| !v.is_empty())
                .collect();
            (visible, serde_json::to_string_pretty(&persist).unwrap_or_default())
        };
        let inflight_steers = self.visible_inflight_steers(session);
        let tmp = self.state_dir.join("queues.json.tmp");
        if std::fs::write(&tmp, all).is_ok() {
            let _ = std::fs::rename(&tmp, self.state_dir.join("queues.json"));
        }
        let _ = self.to_page.send(HostToPage::Queue(wire::QueueState {
            session_id: session.to_owned(),
            items,
            inflight_steers,
            note,
        }));
    }

    /// Tell the running turn now: what is queued and not yet told goes to the supervisor as new
    /// information; running sub-agents go on. `only_mail`: mail that arrived while the agent works goes in by
    /// itself, as a steer; the owner's own queued messages stay for his Enter.
    pub async fn tell_now(self: &Arc<Self>, session: &str, only_mail: bool) {
        let sid = SessionId::new(session.to_owned());
        let running = !self.takes_a_prompt(session);
        if only_mail && !running {
            // The turn ended while the mail gathered: the turn's end already sends waiting mail, as
            // at any turn's end; nothing of the owner's goes without his Enter.
            return;
        }
        let entry = self.sessions.read().await.iter().find(|e| e.session_id == sid).cloned();
        let label = entry.as_ref().map(|e| e.agent.0.rsplit('/').next().unwrap_or("this agent").to_owned()).unwrap_or_else(|| "this agent".into());
        if entry.as_ref().and_then(|e| e.steering) != Some(true) {
            if only_mail {
                // An agent that takes nothing mid-turn: its mail waits for the turn's end, as before.
                return;
            }
            self.queue_changed_note(session, Some(format!("{label} can't take new information during a turn: Stop & send now stops it, then sends.")));
            return;
        }
        // Claude's and Codex's adapters take a message's images and files mid-turn with its
        // words; for any other agent a message with attachments waits for the turn's
        // end and only words are told.
        let with_atts = !running || entry.as_ref().is_some_and(|e| steer_takes_attachments(e.kind));
        let steer_id = format!("st-{}", self.steer_ids.fetch_add(1, Ordering::Relaxed));
        let turn_epoch = self.current_turn_epoch(session);
        let (told, queue_ids, held, told_mail) = {
            let mut q = self.queues.lock().unwrap();
            let v = q.entry(session.to_owned()).or_default();
            if running && only_mail && v.iter().any(|m| m.mid_turn) {
                // Automatic background mail coalesces behind an active steer so bursts arrive as
                // one follow-up steer once the in-flight steer lands; explicit owner TellNow
                // (`only_mail == false`) always dispatches immediately without blocking.
                drop(q);
                self.steer_again.lock().unwrap().entry(session.to_owned()).or_insert(true);
                return;
            }
            let goes = |m: &wire::Queued| !m.mid_turn && (with_atts || m.blocks.is_empty()) && (!only_mail || m.mail.is_some());
            let told: Vec<(String, Vec<agent_client_protocol_schema::v1::ContentBlock>)> = v.iter().filter(|m| goes(m)).map(|m| (m.text.clone(), m.blocks.clone())).collect();
            let queue_ids: Vec<String> = v.iter().filter(|m| goes(m)).map(|m| m.id.clone()).collect();
            let told_mail: Vec<(String, wire::mail::MailMeta)> = v.iter().filter(|m| goes(m)).filter_map(|m| m.mail.clone().map(|x| (m.text.clone(), x))).collect();
            let held = v.iter().any(|m| !m.mid_turn && (!only_mail || m.mail.is_some()) && !goes(m));
            if running {
                for m in v.iter_mut().filter(|m| goes(m)) {
                    m.mid_turn = true;
                    m.steer_id = Some(steer_id.clone());
                }
            }
            (told, queue_ids, held, told_mail)
        };
        if told.is_empty() {
            if held && running {
                self.queue_changed_note(session, Some("A message with attachments goes when the turn ends (Stop & send now sends it immediately).".into()));
            }
            return;
        }
        let text = told.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>().join("\n\n");
        if !running && !told_mail.is_empty() {
            // Mail is never joined to the design rule: the first goes now as its own
            // message, the rest at its turn's end.
            let first = {
                let mut q = self.queues.lock().unwrap();
                q.get_mut(session).and_then(|v| v.iter().position(|m| !m.mid_turn).map(|i| v.remove(i)))
            };
            self.queue_changed(session);
            if let Some(m) = first {
                if let Some(mm) = &m.mail {
                    self.mail_mark(mm, session, "sent");
                    self.mail_changed();
                }
                self.send_queued(&sid, m.text, m.blocks, m.mail).await;
            }
            return;
        }
        if !running {
            // The turn is over: they go as the next message, as at a turn's end.
            self.queues.lock().unwrap().get_mut(session).map(|v| v.retain(|m| m.mid_turn));
            self.queue_changed(session);
            self.send_queued(&sid, text, told.into_iter().flat_map(|(_, b)| b).collect(), None).await;
            return;
        }
        // Mail told mid-turn: its card goes with its words into the record.
        let mail_from = told_mail.first().map(|(_, m)| m.header.from.clone());
        if !told_mail.is_empty() {
            for (_, m) in &told_mail {
                self.mail_mark(m, session, "sent");
            }
            self.mail_changed();
        }
        let raw_blocks: Vec<agent_client_protocol_schema::v1::ContentBlock> =
            told.iter().flat_map(|(_, b)| b.clone()).collect();
        // Record the in-flight steer BEFORE dispatching so the page shows it immediately (0ms gap).
        self.inflight_steers
            .lock()
            .unwrap()
            .entry(session.to_owned())
            .or_default()
            .push(InflightSteerRecord {
                steer_id: steer_id.clone(),
                queue_ids,
                text: text.clone(),
                blocks: raw_blocks,
                mail: told_mail,
                mail_from,
            });
        // Each message's words, then what it carries, as a prompt's blocks are; kept images
        // go with their bytes, or the message is not told.
        let blocks: Vec<agent_client_protocol_schema::v1::ContentBlock> =
            told.into_iter().flat_map(|(t, b)| std::iter::once(agent_client_protocol_schema::v1::ContentBlock::from(t)).chain(b)).collect();
        let prompt = match crate::attach::fill_images(&self.state_dir.join("images"), &blocks) {
            Ok(p) => p,
            Err(e) => {
                self.steered(&sid, &steer_id, turn_epoch, vec![], Err(format!("not told: {e}"))).await;
                return;
            }
        };
        self.queue_changed(session);
        match self.connections.read().await.get(&sid) {
            Some(c) => {
                c.send(PageToHost::Steer {
                    session_id: session.to_owned(),
                    steer_id: steer_id.clone(),
                    turn_epoch,
                    text,
                    prompt,
                });
                let host_wait = Arc::clone(self);
                let session_wait = session.to_owned();
                let steer_id_wait = steer_id;
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    if host_wait.takes_a_prompt(&session_wait)
                        || host_wait.current_turn_epoch(&session_wait) != turn_epoch
                    {
                        return;
                    }
                    let still_inflight = host_wait
                        .inflight_steers
                        .lock()
                        .unwrap()
                        .get(&session_wait)
                        .is_some_and(|v| v.iter().any(|r| r.steer_id == steer_id_wait));
                    if still_inflight {
                        host_wait.queue_changed_note(
                            &session_wait,
                            Some("Waiting for the current step to finish. Click Stop & send now to interrupt immediately.".into()),
                        );
                    }
                });
            }
            None => self.steered(&sid, &steer_id, turn_epoch, prompt, Err("its agent is not running".into())).await,
        }
    }

    /// One change to a chat's queue, from any page. A message added after the turn ended goes at once.
    pub async fn queue_op(self: &Arc<Self>, session: &str, op: wire::QueueOp) {
        let sid = SessionId::new(session.to_owned());
        let running = !self.takes_a_prompt(session);
        match op {
            wire::QueueOp::Add { text, blocks } if !running => {
                self.bump_restart_epoch(session);
                self.send_queued(&sid, text, blocks, None).await
            }
            wire::QueueOp::Add { text, blocks } => {
                self.bump_restart_epoch(session);
                let n = self.queue_ids.fetch_add(1, Ordering::Relaxed);
                let id = format!("q{}-{n}", crate::workspace::now_ms());
                self.queues.lock().unwrap().entry(session.to_owned()).or_default().push(wire::Queued {
                    id,
                    text,
                    blocks,
                    mid_turn: false,
                    steer_id: None,
                    mail: None,
                });
                self.queue_changed(session);
            }
            wire::QueueOp::Drop { id } => {
                let dropped: Vec<wire::mail::MailMeta> = match self.queues.lock().unwrap().get_mut(session) {
                    Some(v) => {
                        let gone = v.iter().filter(|m| m.id == id).filter_map(|m| m.mail.clone()).collect();
                        v.retain(|m| m.id != id);
                        gone
                    }
                    None => vec![],
                };
                for m in dropped {
                    self.mail_dropped(&m, session);
                }
                self.queue_changed(session);
            }
            // Tell the running turn now: what is queued and not yet told goes to the
            // supervisor as new information; running sub-agents go on.
            wire::QueueOp::TellNow => self.tell_now(session, false).await,
            wire::QueueOp::InterruptAndSend => {
                let target_id = {
                    let from_inflight = self
                        .inflight_steers
                        .lock()
                        .unwrap()
                        .get(session)
                        .and_then(|v| v.first())
                        .and_then(|r| r.queue_ids.first())
                        .cloned();
                    from_inflight.or_else(|| {
                        let q = self.queues.lock().unwrap();
                        q.get(session)
                            .and_then(|v| v.iter().find(|m| !m.mid_turn).or_else(|| v.first()))
                            .map(|m| m.id.clone())
                    })
                };
                if running {
                    self.send_now_pending.lock().unwrap().insert(session.to_owned());
                    if let Some(pid) = target_id {
                        self.send_now_promote.lock().unwrap().insert(session.to_owned(), pid);
                    }
                    self.note_user_cancel(session);
                    if let Some(c) = self.connections.read().await.get(&sid) {
                        c.send(PageToHost::Cancel(agent_client_protocol_schema::v1::CancelNotification::new(sid.clone())));
                    }
                } else {
                    self.inflight_steers.lock().unwrap().remove(session);
                    let next = {
                        let mut q = self.queues.lock().unwrap();
                        if let Some(v) = q.get_mut(session) {
                            for m in v.iter_mut() {
                                m.mid_turn = false;
                                m.steer_id = None;
                            }
                            if let Some(pid) = target_id.as_deref() {
                                if let Some(i) = v.iter().position(|m| m.id == pid) {
                                    let m = v.remove(i);
                                    v.insert(0, m);
                                }
                            }
                            (!v.is_empty()).then(|| v.remove(0))
                        } else {
                            None
                        }
                    };
                    self.queue_changed(session);
                    if let Some(m) = next {
                        if let Some(mm) = &m.mail {
                            self.mail_mark(mm, session, "sent");
                            self.mail_changed();
                        }
                        self.send_queued(&sid, m.text, m.blocks, m.mail).await;
                    }
                }
            }
            wire::QueueOp::SendNow { id } => {
                {
                    let mut q = self.queues.lock().unwrap();
                    let v = q.entry(session.to_owned()).or_default();
                    if let Some(i) = v.iter().position(|m| m.id == id) {
                        let m = v.remove(i);
                        v.insert(0, m);
                    }
                }
                self.queue_changed(session);
                if running {
                    // It goes when the stopped turn has ended.
                    self.send_now_pending.lock().unwrap().insert(session.to_owned());
                    self.send_now_promote.lock().unwrap().insert(session.to_owned(), id);
                    self.note_user_cancel(session);
                    if let Some(c) = self.connections.read().await.get(&sid) {
                        c.send(PageToHost::Cancel(agent_client_protocol_schema::v1::CancelNotification::new(sid.clone())));
                    }
                } else {
                    let next = {
                        let mut q = self.queues.lock().unwrap();
                        q.get_mut(session).filter(|v| !v.is_empty()).map(|v| v.remove(0))
                    };
                    if let Some(m) = next {
                        self.queue_changed(session);
                        if let Some(mm) = &m.mail {
                            self.mail_mark(mm, session, "sent");
                            self.mail_changed();
                        }
                        self.send_queued(&sid, m.text, m.blocks, m.mail).await;
                    }
                }
            }
        }
    }

    /// The agent's answer to a mid-turn message. Injected: it is recorded in the
    /// transcript where it landed, marked `midTurn`, and every page draws it. No turn running any
    /// more: it goes as the next message. Refused: the chips are untold again, with why.
    pub async fn steered(
        self: &Arc<Self>,
        sid: &SessionId,
        steer_id: &str,
        turn_epoch: u64,
        prompt: Vec<agent_client_protocol_schema::v1::ContentBlock>,
        outcome: Result<String, String>,
    ) {
        let record = if !steer_id.is_empty() {
            let mut inf = self.inflight_steers.lock().unwrap();
            let popped = inf.get_mut(sid.0.as_ref()).and_then(|v| {
                v.iter().position(|r| r.steer_id == steer_id).map(|i| v.remove(i))
            });
            if inf.get(sid.0.as_ref()).is_some_and(Vec::is_empty) {
                inf.remove(sid.0.as_ref());
            }
            popped
        } else {
            None
        };

        // Epoch & cancel-race guard: if this steer was already cleared (e.g., `turn_finished`
        // already handled the cancel and moved on to a new turn), ignore late error/non-injected
        // callbacks silently so they never flash a bogus error or corrupt the next turn.
        if !steer_id.is_empty() && record.is_none() {
            let stale_epoch = turn_epoch != self.current_turn_epoch(sid.0.as_ref());
            if outcome.is_err() || stale_epoch {
                return;
            }
        }

        let matches_steer = |m: &wire::Queued| -> bool {
            if !steer_id.is_empty() {
                m.steer_id.as_deref() == Some(steer_id)
            } else {
                m.mid_turn
            }
        };

        match outcome.as_deref() {
            Ok("injected") | Ok("startedNewTurn") => {
                let mail = record
                    .as_ref()
                    .map(|r| r.mail.clone())
                    .filter(|m| !m.is_empty())
                    .unwrap_or_else(|| self.steer_mail.lock().unwrap().remove(sid.0.as_ref()).unwrap_or_default());
                // Its words and what they carry, as a prompt is recorded (images as kept files).
                for b in crate::attach::record_blocks(&self.state_dir.join("images"), &sid.0, &prompt) {
                    let mut chunk = agent_client_protocol_schema::v1::ContentChunk::new(b.clone());
                    if !steer_id.is_empty() {
                        chunk.message_id = Some(agent_client_protocol_schema::v1::MessageId::new(steer_id.to_owned()));
                    }
                    if let agent_client_protocol_schema::v1::ContentBlock::Text(t) = &b {
                        if let Some((_, m)) = mail.iter().find(|(w, _)| *w == t.text) {
                            chunk.meta = Some(mail_chunk_meta(m));
                        }
                    }
                    let mut n = agent_client_protocol_schema::v1::SessionNotification::new(
                        sid.clone(),
                        agent_client_protocol_schema::v1::SessionUpdate::UserMessageChunk(chunk),
                    );
                    let at = crate::now_ms();
                    let line_at = self.stamp_live_at(sid.0.as_ref()).then(crate::now_rfc3339);
                    let mut meta = serde_json::Map::new();
                    meta.insert("agentChat".into(), serde_json::json!({ "at": at, "midTurn": true }));
                    n.meta = Some(meta);
                    let seq = self.transcripts.update_at(&n, line_at);
                    if let Some(m) = n.meta.as_mut() {
                        m.insert("agentChat".into(), serde_json::json!({ "seq": seq, "at": at, "midTurn": true }));
                    }
                    let _ = self.to_page.send(HostToPage::SessionUpdate(n));
                }
                // Delivered: remove its persisted queue items and broadcast the updated queue/inflight list.
                let removed = self.queues.lock().unwrap().get_mut(sid.0.as_ref()).is_some_and(|v| {
                    let n = v.len();
                    v.retain(|m| !matches_steer(m));
                    n != v.len()
                });
                if removed || record.is_some() {
                    self.queue_changed(sid.0.as_ref());
                }
                if let Some(only_mail) = self.steer_again.lock().unwrap().remove(sid.0.as_ref()) {
                    let _ = self.steer_next.send((sid.0.to_string(), only_mail));
                }
            }
            Ok(_) => {
                // The turn ended before it arrived: restore this steer's entries (both mail and
                // user text) to ordinary queued state so nothing is ever lost.
                let _ = prompt;
                self.steer_again.lock().unwrap().remove(sid.0.as_ref());
                self.steer_mail.lock().unwrap().remove(sid.0.as_ref());
                {
                    let mut q = self.queues.lock().unwrap();
                    if let Some(v) = q.get_mut(sid.0.as_ref()) {
                        for m in v.iter_mut() {
                            if matches_steer(m) {
                                m.mid_turn = false;
                                m.steer_id = None;
                                if let Some(mm) = &m.mail {
                                    self.mail_mark(mm, sid.0.as_ref(), "queued");
                                }
                            }
                        }
                    }
                }
                self.queue_changed(sid.0.as_ref());
                let cancelling = self.is_cancel_requested(sid.0.as_ref())
                    || self.send_now_pending.lock().unwrap().contains(sid.0.as_ref());
                if !cancelling {
                    let _ = self.drain.send(sid.clone());
                }
            }
            Err(e) => {
                // Not taken: restore this steer's entries back to ordinary queued state so user
                // words are never lost. Suppress error banners during user cancel / Stop & send now.
                self.steer_again.lock().unwrap().remove(sid.0.as_ref());
                self.steer_mail.lock().unwrap().remove(sid.0.as_ref());
                {
                    let mut q = self.queues.lock().unwrap();
                    if let Some(v) = q.get_mut(sid.0.as_ref()) {
                        for m in v.iter_mut() {
                            if matches_steer(m) {
                                m.mid_turn = false;
                                m.steer_id = None;
                                if let Some(mm) = &m.mail {
                                    self.mail_mark(mm, sid.0.as_ref(), "queued");
                                }
                            }
                        }
                    }
                }
                let cancelling = self.is_cancel_requested(sid.0.as_ref())
                    || self.send_now_pending.lock().unwrap().contains(sid.0.as_ref());
                if cancelling {
                    self.queue_changed(sid.0.as_ref());
                } else {
                    self.queue_changed_note(
                        sid.0.as_ref(),
                        Some(format!("It couldn't take it mid-turn ({e}). Stop & send now stops the turn, then sends.")),
                    );
                }
            }
        }
    }

    /// The session's title, until the agent sends one: its first prompt, shortened.
    async fn title_if_untitled(&self, session: &SessionId, prompt: &str) {
        let untitled = self.sessions.read().await.iter().any(|s| &s.session_id == session && s.title.is_none());
        if untitled {
            let line = prompt.lines().next().unwrap_or("").trim();
            let title: String = line.chars().take(60).collect();
            let title = if line.chars().count() > 60 { format!("{title}…") } else { title };
            self.set_title(session, title).await;
        }
    }

    /// Recent across the machine: this manager's chats (not archived) and what the machine's own
    /// records hold that is not already here (nor archived here), newest first.
    /// Every filter is applied here, before paging and counting, so the counts and `has_more` are
    /// the view's own: the folders (a project tab's), the agent and the search. Terminal runs are never
    /// sent ("they just confuse things"); they are still captured into the memory.
    pub async fn recent(self: &Arc<Self>, offset: usize, limit: usize, req: &wire::RecentRequest) -> wire::RecentPage {
        let query = req.query.as_str();
        // What the agents list over ACP, asked again in the background where due (step 8).
        {
            let st = self.clone();
            let g = BackgroundProbeGuard::acquire(self);
            tokio::spawn(async move {
                let _g = g;
                st.ask_acp_lists(false).await;
            });
        }
        let idx = self.machine.clone();
        let found: Vec<crate::machine::Found> = tokio::task::spawn_blocking(move || {
            let mut m = idx.lock().unwrap();
            m.refresh(false);
            m.all().to_vec()
        })
        .await
        .unwrap_or_default();
        let list = self.sessions.read().await.clone();
        // A chat's own conversations: its id, the session it goes on in, its earlier branches'.
        let here: std::collections::HashSet<&str> = list
            .iter()
            .flat_map(|e| std::iter::once(e.session_id.0.as_ref()).chain(e.agent_session.iter().map(|s| s.0.as_ref())).chain(e.branches.iter().map(|b| b.agent_session.0.as_ref())))
            .collect();
        let mut rows: Vec<wire::RecentRow> = list
            .iter()
            .filter(|e| e.archived_at.is_none())
            .map(|e| {
                // No entry has its agent any more (audit, 8): listed read-only, "agent removed".
                let removed = crate::agent::by_id(&e.agent.0).is_none();
                wire::RecentRow {
                    id: e.session_id.0.to_string(),
                    kind: e.kind,
                    source: "chat".into(),
                    title: e.shown_name(),
                    folder: e.folder.clone(),
                    updated_at: e.updated_at.clone(),
                    entry: Some(e.clone()),
                    resumable: e.elsewhere.is_none() && !removed,
                    note: if removed { Some(crate::agent::REMOVED.to_owned()) } else { e.elsewhere.as_ref().map(|a| crate::machine::open_elsewhere_note(a)) },
                    open_elsewhere: e.elsewhere.is_some(),
                    terminal_run: None,
                }
            })
            .collect();
        rows.extend(found.iter().filter(|f| !here.contains(f.id.as_str())).map(crate::machine::row));
        rows.retain(|r| {
            r.terminal_run.is_none()
                // A project's Recent looks in its folders and the folders inside them (decided).
                && req.folders.as_ref().is_none_or(|f| f.iter().any(|x| wire::folder_within(&r.folder.path, x)))
                && req.kind.is_none_or(|k| r.kind == k)
                && recent_matches(r, query)
        });
        rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        let total = rows.len();
        let page: Vec<wire::RecentRow> = rows.into_iter().skip(offset).take(limit).collect();
        wire::RecentPage { has_more: offset + page.len() < total, total: total as u32, rows: page }
    }

    /// Mark the chats running outside this manager (Claude Code, Zed, Codex, another chat host), from
    /// a fresh look at the running processes (light, so it runs every 2 s). Returns the chats
    /// to follow: those live elsewhere now, and those just let go (one last read).
    pub async fn mark_elsewhere(self: &Arc<Self>) -> Vec<SessionId> {
        let g = self.registry.guard.clone();
        let live = tokio::task::spawn_blocking(move || crate::machine::live(&g)).await.unwrap_or_default();
        let running_here: std::collections::HashSet<SessionId> = self.connections.read().await.keys().cloned().collect();
        let mut changed = false;
        let mut follow = Vec::new();
        {
            let mut list = self.sessions.write().await;
            for e in list.iter_mut() {
                let now = if running_here.contains(&e.session_id) {
                    None
                } else {
                    live.get(e.kind, e.agent_session_id().0.as_ref())
                };
                // Held only because its agent's probe couldn't tell (fails closed, `agent-slots-guarded`): marked, but
                // not followed, since no app is known to be writing it (never with the flag off).
                if (now.is_some() || e.elsewhere.is_some()) && !live.held(e.kind) {
                    follow.push(e.session_id.clone());
                }
                if e.elsewhere != now {
                    e.elsewhere = now;
                    changed = true;
                }
            }
        }
        if changed {
            self.publish_sessions(&*self.sessions.read().await);
        }
        follow
    }

    /// Follow the chats live in another program: what they add to their own file is read
    /// into the transcript and streamed to the pages, read only. Nothing is started.
    pub async fn follow_elsewhere(self: &Arc<Self>) {
        for sid in self.mark_elsewhere().await {
            self.sync_mirror(&sid, true).await;
        }
    }

    /// Bring a Claude Code or Codex conversation into this manager: its folder joins the folders
    /// (with its branch), it is listed as a chat, and its agent loads it in that folder.
    pub async fn import(self: &Arc<Self>, source: &str, id: &str) -> Result<SessionEntry, String> {
        // One of a rewound chat's own conversations is that chat.
        if let Some(e) = self.sessions.read().await.iter().find(|e| e.owns(id) && e.session_id.0.as_ref() != id).cloned() {
            return Ok(e);
        }
        let found = {
            let idx = self.machine.clone();
            let (s, i) = (source.to_owned(), id.to_owned());
            tokio::task::spawn_blocking(move || {
                let mut m = idx.lock().unwrap();
                m.refresh(true);
                m.get(&s, &i)
            })
            .await
            .ok()
            .flatten()
            .ok_or("that conversation is no longer on this machine")?
        };
        if let Some(app) = &found.elsewhere {
            return Err(crate::machine::open_elsewhere_note(&app));
        }
        if !found.resumable {
            return Err(found.note.clone().unwrap_or_else(|| "it can't be started here".into()));
        }
        let agent = match crate::agent::of_kind(found.kind).filter(|d| crate::agent::brings_in(&self.registry.guard, d)) {
            Some(d) => wire::AgentId(d.id.into()),
            None => return Err(format!("only {} conversations can be started here", bring_in_names())),
        };
        let path = found.cwd.canonicalize().map_err(|_| "its folder is gone".to_owned())?;
        let folder = crate::folder(&path);
        self.folders.lock().unwrap().touch(&folder);
        let _ = self.to_page.send(self.folders_msg());
        self.remember_folder(&folder).await;
        let sid = SessionId::new(id.to_owned());
        {
            let mut list = self.sessions.write().await;
            if !list.iter().any(|e| e.session_id == sid) {
                list.push(SessionEntry {
                    session_id: sid.clone(),
                    agent,
                    kind: found.kind,
                    folder,
                    title: Some(found.title.clone()),
                    state: SessionState::Closed,
                    updated_at: crate::rfc3339(found.updated),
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
                    parent: None, tasks: vec![], agent_session: None, branches: vec![], icon: None, keep_running: false, chosen: Default::default(), commands_ref: None, options_ref: None, held: None, runtime_posture: None,
                    // The folder Recent found it in.
                    ran_in: found.ran_in.clone(),
                });
                list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                crate::fork::place(&mut list);
            }
        }
        self.mark_dirty();
        self.attach_discovered_session(sid.0.as_ref(), &path.display().to_string()).await;
        let def = self.chat_def(&sid).await;
        self.ensure_running(&sid).await.map_err(|e| in_use_elsewhere(def, e))?;
        self.sessions.read().await.iter().find(|e| e.session_id == sid).cloned().ok_or_else(|| "not listed".into())
    }

    /// Bring a Claude Code or Codex conversation in as a shut-down chat: it is listed,
    /// its folder joins the folders, and its history is read from the agent's own file. Nothing is
    /// started, and the agent's records are not written. A conversation already here is returned as
    /// it is.
    pub async fn bring_in(self: &Arc<Self>, source: &str, id: &str) -> Result<SessionEntry, String> {
        let sid = SessionId::new(id.to_owned());
        // One of a chat's own conversations (a rewound chat's) is that chat.
        if let Some(e) = self.sessions.read().await.iter().find(|e| e.owns(id)).cloned() {
            return Ok(e);
        }
        let found = {
            let idx = self.machine.clone();
            let (s, i) = (source.to_owned(), id.to_owned());
            tokio::task::spawn_blocking(move || {
                let mut m = idx.lock().unwrap();
                m.refresh(false);
                m.get(&s, &i)
            })
            .await
            .ok()
            .flatten()
            .ok_or("that conversation is no longer on this machine")?
        };
        let agent = match crate::agent::of_kind(found.kind).filter(|d| crate::agent::brings_in(&self.registry.guard, d)) {
            Some(d) => wire::AgentId(d.id.into()),
            None => return Err(format!("only {} conversations can be brought in; this one opens read-only", bring_in_names())),
        };
        let path = found.cwd.canonicalize().map_err(|_| "its folder is gone".to_owned())?;
        let folder = crate::folder(&path);
        self.folders.lock().unwrap().touch(&folder);
        let _ = self.to_page.send(self.folders_msg());
        self.remember_folder(&folder).await;
        if let Some(p) = found.path.clone() {
            self.mirrors.lock().unwrap().set(id, crate::mirror::Place { path: p, offset: 0, here: false, open_turn: false });
        }
        {
            let mut list = self.sessions.write().await;
            if !list.iter().any(|e| e.session_id == sid) {
                list.push(SessionEntry {
                    session_id: sid.clone(),
                    agent,
                    kind: found.kind,
                    folder,
                    title: Some(found.title.clone()),
                    state: SessionState::Closed,
                    updated_at: crate::rfc3339(found.updated),
                    modes: None,
                    subagents: vec![],
                    config_options: None,
                    usage: None,
                    commands: vec![],
                    name: None,
                    archived_at: None,
                    elsewhere: found.elsewhere.clone(),
                    steering: None,
                    prompt_caps: None,
                    parent: None, tasks: vec![], agent_session: None, branches: vec![], icon: None, keep_running: false, chosen: Default::default(), commands_ref: None, options_ref: None, held: None, runtime_posture: None,
                    // The folder Recent found it in.
                    ran_in: found.ran_in.clone(),
                });
                list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                crate::fork::place(&mut list);
            }
            self.publish_sessions(&list);
            drop(list);
        }
        self.mark_dirty();
        self.attach_discovered_session(sid.0.as_ref(), &path.display().to_string()).await;
        self.sync_mirror(&sid, false).await;
        self.sessions.read().await.iter().find(|e| e.session_id == sid).cloned().ok_or_else(|| "not listed".into())
    }

    /// Read what is new in a Claude Code or Codex chat's own file into its transcript, if
    /// it is not running here. The first time, a chat with no transcript is read from the start; one
    /// that already has a transcript (it ran here) starts at the file's end. With `forward`, each new
    /// event also goes to the pages, numbered, as if it had streamed. Returns how many were added.
    pub async fn sync_mirror(self: &Arc<Self>, sid: &SessionId, forward: bool) -> usize {
        let Some(entry) = self.sessions.read().await.iter().find(|e| &e.session_id == sid).cloned() else { return 0 };
        // Only an agent whose entry reads its history without starting it.
        if crate::agent::of_kind(entry.kind).is_none_or(|d| d.history.is_none()) || self.connections.read().await.contains_key(sid) {
            return 0;
        }
        let state = self.clone();
        let sid2 = sid.clone();
        let events = tokio::task::spawn_blocking(move || state.sync_mirror_blocking(&entry, &sid2)).await.unwrap_or_default();
        if forward {
            for n in events.iter().filter_map(|e| e.update.clone()) {
                let _ = self.to_page.send(HostToPage::SessionUpdate(n));
            }
        }
        // Followed live, it moves up the list; read for the first time, it keeps its age.
        if forward && !events.is_empty() {
            self.touch_quietly(sid).await;
        }
        events.len()
    }

    fn sync_mirror_blocking(&self, entry: &SessionEntry, sid: &SessionId) -> Vec<wire::HistoryEvent> {
        let id = sid.0.to_string();
        let known = self.mirrors.lock().unwrap().get(&id);
        let mut place = match known {
            Some(p) => p,
            None => {
                // Its own record, by its entry, in the folder it ran in (the record is the chat's).
                let Some((home, agent_id, found)) = self.own_record(entry) else { return vec![] };
                // A chat that ran here already holds its history: what came after its last recorded
                // event is read (what was said elsewhere since); a chat with none, from the start.
                let from = match self.transcripts.exists(&id) {
                    false => crate::agent::history::From::Start,
                    true => match self.transcripts.last_at(&id) {
                        Some(at) => crate::agent::history::From::After(at + 2000.0),
                        None => crate::agent::history::From::End,
                    },
                };
                let Some(place) = crate::agent::history_place(&self.registry.guard, entry.kind, &home, &agent_id, found.as_ref(), from) else { return vec![] };
                place
            }
        };
        if place.here {
            return vec![];
        }
        let evs = crate::mirror::read_new(&self.registry.guard, entry.kind, &mut place);
        // Whose pages its replies name (B14): this chat's agent's.
        let shows = crate::vis::Shows::of(crate::agent::by_id(&entry.agent.0).or_else(|| crate::agent::of_kind(entry.kind)));
        let mut out = Vec::new();
        for ev in evs {
            match ev {
                crate::mirror::Ev::Update(u, raw_at) => {
                    let stamp = self.stamp_live_at(&id);
                    let valid_at = raw_at.filter(|&ms| ms > 0.0);
                    let mut n = agent_client_protocol_schema::v1::SessionNotification::new(sid.clone(), u);
                    crate::toolimages::lift_in(&mut n, &self.state_dir.join("images"), Some(std::path::Path::new(&entry.folder.path)));
                    self.vis.note(&n, &shows);
                    let seq = if stamp && valid_at.is_none() {
                        // Honest timestamps: never fabricate `now_ms()` into `agentChat.at` on undated mirrored events.
                        let seq = self.transcripts.update_at(&n, None);
                        let mut meta = serde_json::Map::new();
                        meta.insert("agentChat".into(), serde_json::json!({ "seq": seq }));
                        n.meta = Some(meta);
                        seq
                    } else {
                        let at = valid_at.unwrap_or_else(|| crate::now_ms() as f64);
                        let line_at = stamp.then(|| valid_at.map(|ms| crate::rfc3339((ms / 1000.0) as i64))).flatten();
                        let mut meta = serde_json::Map::new();
                        meta.insert("agentChat".into(), serde_json::json!({ "at": at }));
                        n.meta = Some(meta);
                        let seq = self.transcripts.update_at(&n, line_at);
                        if let Some(m) = n.meta.as_mut() {
                            m.insert("agentChat".into(), serde_json::json!({ "seq": seq, "at": at }));
                        }
                        seq
                    };
                    out.push(wire::HistoryEvent { seq, update: Some(n), turn_end: None });
                }
                crate::mirror::Ev::TurnEnd(r) => {
                    let seq = self.transcripts.turn_end(&id, r);
                    out.push(wire::HistoryEvent { seq, update: None, turn_end: Some(r) });
                }
            }
        }
        self.mirrors.lock().unwrap().set(&id, place);
        out
    }

    /// A chat's place in its agent's file while it runs here (`true`) or once it stops.
    pub fn mirror_running_here(&self, sid: &SessionId, here: bool) {
        self.mirrors.lock().unwrap().running_here(sid.0.as_ref(), here);
    }

    /// Something new arrived in a chat from outside: it moves up the list, its state unchanged. At
    /// most twice a minute, so a busy chat elsewhere doesn't resend the whole list every 2 s.
    async fn touch_quietly(&self, sid: &SessionId) {
        let now = crate::now_rfc3339();
        let half_minute_ago = crate::rfc3339(crate::now_ms() as i64 / 1000 - 30);
        let changed = {
            let mut list = self.sessions.write().await;
            match list.iter_mut().find(|e| &e.session_id == sid) {
                Some(e) if e.updated_at < half_minute_ago => {
                    e.updated_at = now;
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.mark_dirty();
            self.publish_sessions(&*self.sessions.read().await);
        }
    }

    /// Put a folder first among the recent folders, and tell the pages.
    pub(crate) async fn remember_folder(&self, folder: &Folder) {
        let mut recent = self.recent_folders.write().await;
        recent.retain(|f| f.path != folder.path);
        recent.insert(0, folder.clone());
        recent.truncate(12);
        if let Some(file) = &self.recent_file {
            let paths: Vec<&str> = recent.iter().map(|f| f.path.as_str()).collect();
            if let Some(dir) = file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(file, serde_json::to_string_pretty(&paths).unwrap_or_default());
        }
        drop(recent);
        let _ = self.to_page.send(self.registry_msg().await);
    }
}

/// Open a file in the person's editor, at a line if given: `$VISUAL`, else `zed`, else `xdg-open`.
/// Only files inside a folder a session works in. The command is logged.
async fn open_in_editor(state: &Arc<HostState>, path: &str, line: Option<u32>) {
    // A chat's folder, or (for a Code view with no chat) any folder this host knows.
    let folders: Vec<PathBuf> = state.known_folders().await.iter().map(PathBuf::from).collect();
    let Some((_, abs)) = folders.iter().find_map(|f| crate::files::resolve(f, path)) else {
        eprintln!("open_in_editor: refused {path}: not a file inside one of this host's folders");
        return;
    };
    let file = abs.display().to_string();
    let editor = std::env::var("VISUAL").ok().filter(|v| !v.is_empty());
    let candidates: Vec<String> = editor.into_iter().chain(["zed".to_owned(), "xdg-open".to_owned()]).collect();
    for c in candidates {
        let mut parts = c.split_whitespace();
        let Some(prog) = parts.next() else { continue };
        let mut args: Vec<String> = parts.map(str::to_owned).collect();
        let name = std::path::Path::new(prog).file_name().and_then(|n| n.to_str()).unwrap_or(prog);
        // How each editor takes a line: `path:line` (zed, helix, sublime), `--goto path:line` (VS Code),
        // `+line path` (vi, vim, nvim, nano, emacs, kak, micro); xdg-open takes none.
        match (name, line) {
            (_, None) => args.push(file.clone()),
            ("code" | "codium" | "cursor", Some(l)) => args.extend(["--goto".to_owned(), format!("{file}:{l}")]),
            ("vi" | "vim" | "nvim" | "nano" | "emacs" | "emacsclient" | "kak" | "micro", Some(l)) => {
                args.extend([format!("+{l}"), file.clone()])
            }
            ("xdg-open", Some(_)) => args.push(file.clone()),
            (_, Some(l)) => args.push(format!("{file}:{l}")),
        }
        eprintln!("open_in_editor: {prog} {}", args.join(" "));
        if std::process::Command::new(prog).args(&args).stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().is_ok()
        {
            return;
        }
    }
}

/// Maximum audio buffered per dictation clip: 10 minutes @ 16 kHz mono f32 (~38.4 MB).
const MAX_DICTATION_SAMPLES: usize = 16_000 * 600;
/// Maximum concurrent final dictation transcriptions per WebSocket connection.
const MAX_INFLIGHT_TRANSCRIPTIONS: usize = 8;

/// RAII slot guard ensuring `inflight_transcriptions` always decrements on completion, early return,
/// panic, or task abort.
struct InflightGuard(Arc<std::sync::atomic::AtomicUsize>);

impl InflightGuard {
    fn try_acquire(counter: &Arc<std::sync::atomic::AtomicUsize>, max: usize) -> Option<Self> {
        use std::sync::atomic::Ordering;
        let mut cur = counter.load(Ordering::Acquire);
        loop {
            if cur >= max {
                return None;
            }
            match counter.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(Self(counter.clone())),
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// One dictation on one page's socket, to the place chosen when it started: a model on this
/// machine reads the audio so far again every ~0.7 s while it lasts and sends the words each time; a
/// model service is sent the recording once. The last reading when it stops (none if discarded).
struct Dictation {
    id: u32,
    to: Arc<wire::SpeechTo>,
    audio: Arc<std::sync::Mutex<Vec<f32>>>,
    stopped: Arc<std::sync::atomic::AtomicBool>,
    reply: tokio::sync::mpsc::UnboundedSender<HostToPage>,
    inflight: Arc<std::sync::atomic::AtomicUsize>,
}

impl Dictation {
    fn start(
        id: u32,
        to: wire::SpeechTo,
        reply: tokio::sync::mpsc::UnboundedSender<HostToPage>,
        inflight: Arc<std::sync::atomic::AtomicUsize>,
    ) -> Self {
        let d = Self { id, to: Arc::new(to), audio: Arc::default(), stopped: Arc::default(), reply, inflight };
        if !d.to.chosen() {
            // The page asks for a model before it starts one; this is only the host's own guard.
            let _ = d.reply.send(HostToPage::Dictation(wire::DictationText {
                id,
                text: String::new(),
                done: true,
                error: Some("no dictation model chosen: choose one in Settings › Dictation".into()),
            }));
            return d;
        }
        if !crate::speech::live(&d.to) {
            return d;
        }
        let (to, audio, stopped, reply) = (d.to.clone(), d.audio.clone(), d.stopped.clone(), d.reply.clone());
        tokio::spawn(async move {
            let mut read_len = 0usize;
            while !stopped.load(std::sync::atomic::Ordering::Relaxed) {
                tokio::time::sleep(std::time::Duration::from_millis(700)).await;
                if stopped.load(std::sync::atomic::Ordering::Relaxed) || crate::speech::is_busy() {
                    continue;
                }
                let samples = audio.lock().unwrap().clone();
                if samples.len() == read_len || stopped.load(std::sync::atomic::Ordering::Relaxed) {
                    continue;
                }
                let next_len = samples.len();
                match crate::speech::transcribe_live(&to, samples).await {
                    Ok(Some(text)) => {
                        read_len = next_len;
                        if !stopped.load(std::sync::atomic::Ordering::Relaxed) {
                            let _ = reply.send(HostToPage::Dictation(wire::DictationText { id, text, done: false, error: None }));
                        }
                    }
                    Ok(None) => {
                        // Local speech engine is busy; skip this tick without advancing `read_len`.
                    }
                    Err(e) => {
                        let _ = reply.send(HostToPage::Dictation(wire::DictationText { id, text: String::new(), done: true, error: Some(e) }));
                        return;
                    }
                }
            }
        });
        d
    }

    fn cancel_live(self) {
        self.stopped.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn push(&self, bytes: &[u8]) {
        let mut a = self.audio.lock().unwrap();
        let room = MAX_DICTATION_SAMPLES.saturating_sub(a.len());
        if room == 0 {
            return;
        }
        a.extend(
            bytes
                .chunks_exact(4)
                .take(room)
                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])),
        );
    }

    fn stop(self, discard: bool) {
        self.stopped.store(true, std::sync::atomic::Ordering::Relaxed);
        if discard || !self.to.chosen() {
            return;
        }
        let Some(guard) = InflightGuard::try_acquire(&self.inflight, MAX_INFLIGHT_TRANSCRIPTIONS) else {
            let _ = self.reply.send(HostToPage::Dictation(wire::DictationText {
                id: self.id,
                text: String::new(),
                done: true,
                error: Some("too many dictations transcribing at once; wait a moment".into()),
            }));
            return;
        };
        let (id, to, reply) = (self.id, self.to.clone(), self.reply.clone());
        let samples = self.audio.lock().unwrap().clone();
        tokio::spawn(async move {
            let _guard = guard;
            let msg = match crate::speech::transcribe(&to, samples).await {
                Ok(text) => wire::DictationText { id, text, done: true, error: None },
                Err(e) => wire::DictationText { id, text: String::new(), done: true, error: Some(e) },
            };
            let _ = reply.send(HostToPage::Dictation(msg));
        });
    }
}

#[cfg(test)]
mod dictation_guard_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn inflight_guard_caps_concurrency_and_decrements_on_drop_and_panic() {
        let ctr = Arc::new(AtomicUsize::new(0));
        let mut held = Vec::new();
        for _ in 0..MAX_INFLIGHT_TRANSCRIPTIONS {
            held.push(InflightGuard::try_acquire(&ctr, MAX_INFLIGHT_TRANSCRIPTIONS).expect("slot"));
        }
        assert!(InflightGuard::try_acquire(&ctr, MAX_INFLIGHT_TRANSCRIPTIONS).is_none(), "must reject past cap");
        assert_eq!(ctr.load(Ordering::Acquire), MAX_INFLIGHT_TRANSCRIPTIONS);

        // Drop one -> slot reopens.
        held.pop();
        assert_eq!(ctr.load(Ordering::Acquire), MAX_INFLIGHT_TRANSCRIPTIONS - 1);

        // Panic unwind still releases slot via RAII Drop.
        let ctr_p = ctr.clone();
        let _ = std::panic::catch_unwind(move || {
            let _g = InflightGuard::try_acquire(&ctr_p, MAX_INFLIGHT_TRANSCRIPTIONS).expect("slot");
            panic!("simulated transcription panic");
        });
        assert_eq!(ctr.load(Ordering::Acquire), MAX_INFLIGHT_TRANSCRIPTIONS - 1);
        drop(held);
        assert_eq!(ctr.load(Ordering::Acquire), 0);
    }

    #[tokio::test]
    async fn dictation_worklet_asset_served_under_strict_shell_csp() {
        assert!(SHELL_CSP.contains("script-src 'self' 'wasm-unsafe-eval';"));
        assert!(!SHELL_CSP.contains("script-src 'self' 'wasm-unsafe-eval' blob:"));

        let base = std::env::temp_dir().join(format!(
            "agent-chat-worklet-csp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let state_dir = base.join("state");
        let page_dir = base.join("page");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(page_dir.join("assets")).unwrap();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../chat/assets/dictation-worklet.js");
        let js = std::fs::read_to_string(&src).expect("chat/assets/dictation-worklet.js exists");
        std::fs::write(page_dir.join("index.html"), "<!doctype html><html><body>ok</body></html>").unwrap();
        std::fs::write(page_dir.join("assets/dictation-worklet.js"), &js).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cfg = HostConfig {
            addr,
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir: page_dir.clone(),
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir,
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: Some("test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::default(),
        };
        let state = HostState::new(&cfg);
        let app = router(state, page_dir.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
        });

        let client = reqwest::Client::new();
        let root = client.get(format!("http://{addr}/")).send().await.unwrap();
        assert_eq!(root.status().as_u16(), 200);
        assert_eq!(root.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(), SHELL_CSP);

        let asset = client.get(format!("http://{addr}/assets/dictation-worklet.js")).send().await.unwrap();
        assert_eq!(asset.status().as_u16(), 200);
        let ct = asset.headers().get(header::CONTENT_TYPE).unwrap().to_str().unwrap();
        assert!(ct.starts_with("application/javascript"), "unexpected content-type: {ct}");
        assert_eq!(asset.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
        assert_eq!(asset.headers().get(header::REFERRER_POLICY).unwrap(), "no-referrer");
        assert_eq!(asset.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
        let body = asset.text().await.unwrap();
        assert!(body.contains("PioneerDictationProcessor"));
        assert!(body.contains("registerProcessor('pioneer-dictation-processor'"));

        // Removing the bundled asset returns 404 (never silently falls back to HTML).
        std::fs::remove_file(page_dir.join("assets/dictation-worklet.js")).unwrap();
        let missing = client.get(format!("http://{addr}/assets/dictation-worklet.js")).send().await.unwrap();
        assert_eq!(missing.status().as_u16(), 404);

        server.abort();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn dictation_push_caps_samples_and_cancel_live_stops_previous() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctr = Arc::new(AtomicUsize::new(0));
        let d = Dictation {
            id: 1,
            to: Arc::new(wire::SpeechTo::default()),
            audio: Arc::new(std::sync::Mutex::new(vec![0.0; MAX_DICTATION_SAMPLES - 2])),
            stopped: Arc::default(),
            reply: tx,
            inflight: ctr,
        };
        let bytes = [0u8; 40]; // 10 f32 samples
        d.push(&bytes);
        assert_eq!(d.audio.lock().unwrap().len(), MAX_DICTATION_SAMPLES);
        let stopped_flag = d.stopped.clone();
        d.cancel_live();
        assert!(stopped_flag.load(Ordering::Relaxed));
    }
}

/// The Git and Code widgets' requests, off the async runtime.
async fn git_request(state: &Arc<HostState>, request: wire::GitRequest) -> Result<serde_json::Value, String> {
    use wire::GitRequest as G;
    // The Services view: no folder of its own.
    if matches!(request, G::Services | G::ServiceAct { .. } | G::ServiceLog { .. } | G::ServicePorts { .. }) {
        return state.services_request(request).await;
    }
    // The Browser pane's question about a site: no folder.
    if let G::Frame { url } = &request {
        let allowed_local_ports: Vec<u16> = state.services.rows().into_iter().filter_map(|r| r.port).collect();
        return state
            .frames
            .check_with_ports(url, allowed_local_ports)
            .await
            .and_then(|a| serde_json::to_value(a).map_err(|e| e.to_string()));
    }
    // A page Codex named: no folder of the page's; the host checks it against the chat's record.
    if let G::Visualization { session, path } = &request {
        let a = match state.vis_check(session, path).await {
            Ok(_) => wire::shows::VisAnswer { state: "ok".into(), why: String::new() },
            Err(a) => a,
        };
        return serde_json::to_value(a).map_err(|e| e.to_string());
    }
    let folder_of = |r: &G| match r {
        G::Log { folder, .. } | G::Show { folder, .. } | G::Status { folder } | G::Diff { folder, .. } | G::Level { folder, .. } | G::Find { folder, .. } | G::CreateDir { folder, .. }
        | G::Read { folder, .. } | G::Stat { folder, .. } | G::Write { folder, .. } | G::SetCheckin { folder, .. }
        | G::List { folder, .. } | G::Attach { folder, .. } | G::Upload { folder, .. } | G::KeepImage { folder, .. } | G::CopyIn { folder, .. } | G::Heat { folder }
        | G::Branches { folder } | G::Copies { folder } | G::Switch { folder, .. } | G::NewBranch { folder, .. } | G::BringBack { folder, .. } | G::NewCopy { folder, .. }
        | G::Finish { folder, .. } | G::Review { folder, .. } | G::Merge { folder, .. } | G::RemoveCopy { folder, .. } => folder.clone(),
        G::Frame { .. } | G::Visualization { .. } | G::Services | G::ServiceAct { .. } | G::ServiceLog { .. } | G::ServicePorts { .. } => String::new(),
    };
    let path = folder_of(&request);
    let known = state.known_folders().await;
    // A copy of a repository the host knows is known too: only what that repository's own
    // `git worktree list` reports.
    let folder = match crate::git::folder_ok(&path, &known) {
        Ok(f) => f,
        Err(e) => {
            let p = std::path::PathBuf::from(&path);
            let k = known.clone();
            tokio::task::spawn_blocking(move || crate::branches::known_copy(&p, &k)).await.map_err(|e| e.to_string())?.ok_or(e)?
        }
    };
    // The branch menu's writes: never while an agent works in that folder.
    if matches!(request, G::Switch { .. }) {
        if let Some(w) = state.working_in(&folder).await {
            return Err(w);
        }
    }
    // Finishing a copy (part 3): what stops a merge or a removal, read here with the agents the host
    // knows of; a merge never into a folder an agent works in, a removal never under one.
    if let G::Finish { into, sizes, .. } = &request {
        let (f, into, sizes) = (folder.clone(), into.clone(), *sizes);
        let mut info = tokio::task::spawn_blocking(move || crate::branches::finish_info(&f, into.as_deref(), sizes)).await.map_err(|e| e.to_string())??;
        info.working = state.working_under(std::path::Path::new(&info.copy)).await;
        if let Some(at) = &info.into_folder {
            info.into_working = state.working_under(std::path::Path::new(at)).await;
        }
        return serde_json::to_value(info).map_err(|e| e.to_string());
    }
    if let G::Merge { into, .. } = &request {
        let (f, i) = (folder.clone(), into.clone());
        let info = tokio::task::spawn_blocking(move || crate::branches::finish_info(&f, Some(&i), false)).await.map_err(|e| e.to_string())??;
        if let Some(at) = &info.into_folder {
            if let Some(w) = state.working_under(std::path::Path::new(at)).await {
                return Err(w);
            }
        }
    }
    if let G::RemoveCopy { .. } = &request {
        if let Some(w) = state.working_under(&folder).await {
            return Err(w);
        }
    }
    let wrote = matches!(request, G::Switch { .. } | G::NewBranch { .. } | G::BringBack { .. });
    if let G::SetCheckin { amber_min, red_min, .. } = &request {
        let f = crate::folder(&folder);
        state.folders.lock().unwrap().touch(&f);
        state.settings.lock().unwrap().set_checkin(&f.path, *amber_min, *red_min, crate::settings::Writer::Editor);
        state.settings_changed(&[format!("folders.{}", f.path)]).await;
        return Ok(serde_json::Value::Null);
    }
    // A search goes on across requests, a slice at a time; one left alone for a minute goes.
    if let G::Find { query, search, show_hidden, .. } = &request {
        let sh = Some(*show_hidden);
        let (id, mut s) = {
            let mut searches = state.searches.lock().unwrap();
            searches.retain(|_, s| s.touched.elapsed() < std::time::Duration::from_secs(60));
            match search.and_then(|i| searches.remove(&i).filter(|s| s.show_hidden == sh).map(|s| (i, s))) {
                Some(found) => found,
                None => {
                    let i = state.search_ids.fetch_add(1, Ordering::Relaxed);
                    (i, crate::tree::Search::new_with(&folder, query, crate::links::Roots::current(), sh))
                }
            }
        };
        let (s, matches) = tokio::task::spawn_blocking(move || {
            let m = s.step(std::time::Duration::from_millis(300));
            (s, m)
        })
        .await
        .map_err(|e| e.to_string())?;
        let ignored = matches.iter().filter(|m| s.dim.contains(*m)).cloned().collect();
        let page = wire::FindPage { search: id, matches, ignored, scanned: s.scanned, done: s.done };
        if !s.done {
            state.searches.lock().unwrap().insert(id, s);
        }
        return serde_json::to_value(page).map_err(|e| e.to_string());
    }
    let (amber, red) = state.settings.lock().unwrap().checkin(&folder.display().to_string());
    let uploads = state.state_dir.join("uploads");
    let images = state.state_dir.join("images");
    let heat = state.heat.clone();
    let removed_file = state.state_dir.join("removed-copies.json");
    let at = folder.clone();
    let out = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let v = |x: Result<serde_json::Value, serde_json::Error>| x.map_err(|e| e.to_string());
        match request {
            G::Log { limit, range, .. } => v(serde_json::to_value(crate::git::log(&folder, limit, range.as_deref())?)),
            G::Branches { .. } => v(serde_json::to_value(crate::branches::branch_menu(&folder)?)),
            G::Copies { .. } => {
                let mut c = crate::branches::copies(&folder)?;
                // Copies removed from the chat, while chats that worked there remain (the page decides).
                let gone: Vec<wire::CopyRow> = removed_copies(&removed_file).into_iter().filter(|(root, row)| *root == c.root && !c.copies.iter().any(|x| x.path == row.path)).map(|(_, row)| row).collect();
                c.copies.extend(gone);
                v(serde_json::to_value(c))
            }
            G::Finish { .. } => Ok(serde_json::Value::Null),
            G::Review { into, .. } => v(serde_json::to_value(crate::git::review(&folder, &into)?)),
            G::Merge { into, .. } => v(serde_json::to_value(crate::branches::merge(&folder, &into)?)),
            G::RemoveCopy { delete_branch, into, .. } => {
                let before = crate::branches::finish_info(&folder, None, false).ok();
                let done = crate::branches::remove_copy(&folder, delete_branch, into.as_deref())?;
                if let Some(i) = before {
                    let name = std::path::Path::new(&i.copy).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let row = wire::CopyRow { path: i.copy.clone(), name, branch: i.branch.clone(), merged: i.merged, removed: true, ..Default::default() };
                    let mut all = removed_copies(&removed_file);
                    all.retain(|(_, r)| r.path != row.path);
                    all.push((i.root.clone(), row));
                    if let Ok(t) = serde_json::to_string_pretty(&all) {
                        let _ = std::fs::write(&removed_file, t);
                    }
                }
                v(serde_json::to_value(done))
            }
            G::Switch { branch, carry, .. } => {
                let carry = match carry.as_str() {
                    "bring" => crate::branches::Carry::Bring,
                    "stash" => crate::branches::Carry::Stash,
                    _ => crate::branches::Carry::Ask,
                };
                v(serde_json::to_value(crate::branches::switch(&folder, &branch, carry)?))
            }
            G::NewBranch { name, .. } => v(serde_json::to_value(crate::branches::new_branch(&folder, &name)?)),
            G::BringBack { stash, .. } => Ok(serde_json::json!(crate::branches::bring_back(&folder, &stash)?)),
            G::NewCopy { branch, from, existing, .. } => v(serde_json::to_value(crate::branches::new_copy(&folder, &branch, from.as_deref(), existing)?)),
            G::Show { sha, .. } => v(serde_json::to_value(crate::git::show(&folder, &sha)?)),
            G::Status { .. } => v(serde_json::to_value(crate::git::status(&folder, amber, red))),
            G::Heat { .. } => v(serde_json::to_value(heat.scan(&folder))),
            G::Diff { path, staged, .. } => Ok(serde_json::Value::String(crate::git::diff(&folder, &path, staged)?)),
            G::Level { dir, show_hidden, .. } => {
                v(serde_json::to_value(crate::tree::level_with(&folder, &dir, &crate::links::Roots::current(), Some(show_hidden))?))
            }
            G::CreateDir { parent, name, .. } => {
                v(serde_json::to_value(crate::tree::create_dir(&folder, &parent, &name, &crate::links::Roots::current())?))
            }
            G::Find { .. } | G::Frame { .. } | G::Visualization { .. } | G::Services | G::ServiceAct { .. } | G::ServiceLog { .. } | G::ServicePorts { .. } => Ok(serde_json::Value::Null),
            G::Read { path, .. } => v(serde_json::to_value(crate::git::read(&folder, &path)?)),
            G::Stat { path, .. } => Ok(serde_json::json!(crate::git::stat(&folder, &path)?)),
            G::Write { path, text, .. } => v(serde_json::to_value(crate::git::write(&folder, &path, &text)?)),
            G::SetCheckin { .. } => Ok(serde_json::Value::Null),
            // `@/…` and `@~/…` list the machine, under the file links' rules.
            G::List { dir, .. } if dir.starts_with('/') || dir.starts_with('~') => v(serde_json::to_value(crate::attach::list_abs(&dir, &crate::links::Roots::current())?)),
            G::List { dir, .. } => v(serde_json::to_value(crate::attach::list(&folder, &dir, &crate::links::Roots::current())?)),
            G::Upload { session, name, data, .. } => v(serde_json::to_value(crate::attach::upload(&uploads, &session, &name, &data)?)),
            G::KeepImage { session, mime, data, .. } => v(serde_json::to_value(crate::attach::keep_image(&images, &session, &mime, &data)?)),
            G::CopyIn { upload, path, to, .. } => v(serde_json::to_value(crate::attach::copy_in(&folder, &uploads, upload.as_deref(), path.as_deref(), &to, &crate::links::Roots::current())?)),
            G::Attach { paths, .. } => v(serde_json::to_value(crate::attach::attach(&folder, &paths, &crate::links::Roots::current()))),
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    // The folder's branch changed: its chats' rows and pills say so at once.
    if wrote && out.is_ok() {
        state.branch_changed(&at).await;
    }
    out
}

/// The copies removed from the chat, each with its repository's main folder: kept
/// in the host's state so the chats that worked there stay under their repository, marked.
fn removed_copies(file: &std::path::Path) -> Vec<(String, wire::CopyRow)> {
    std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// A Recent row matches when every word of the query (any case) is in its title, its folder's full
/// path, or its agent (the kind, the agent's id, where it came from).
pub fn recent_matches(r: &wire::RecentRow, query: &str) -> bool {
    let words: Vec<String> = query.split_whitespace().map(|w| w.to_lowercase()).collect();
    if words.is_empty() {
        return true;
    }
    let agent = r.entry.as_ref().map(|e| e.agent.0.to_string()).unwrap_or_default();
    let kind = r.kind.key();
    let hay = format!("{} {} {} {} {} {}", r.title, r.folder.path, r.folder.display, agent, kind, r.source).to_lowercase();
    words.iter().all(|w| hay.contains(w.as_str()))
}

/// An agent's own "in use by another client" in the words the page shows (its entry's words, step 6: Codex's), read
/// only for the chat's own agent (`def`): another agent's error holding the same words is shown as it is (audit E29,
/// Every entry's words used to be read on every agent's error). No entry (a chat no longer listed): as it is.
fn in_use_elsewhere(def: Option<&crate::agent::AgentDef>, e: String) -> String {
    match def.and_then(|d| d.in_use).filter(|u| u.says.iter().any(|w| e.contains(w))) {
        Some(u) => crate::machine::open_elsewhere_note(u.app),
        None => e,
    }
}

#[cfg(test)]
mod file_tests {
    use super::*;

    /// The page's assets (remote lag, item 65): a content-hashed file is served precompressed when the browser
    /// takes it, and cached for good; any other file keeps no cache header of ours.
    #[tokio::test]
    async fn hashed_assets_are_served_compressed_and_cached_for_good() {
        assert!(hashed_asset("/assets/chat_bg-dxh2b4be4ceaf2db592.wasm"));
        assert!(hashed_asset("/assets/ayu-dark-dxha953a12356de353b.css"));
        assert!(!hashed_asset("/index.html"));
        assert!(!hashed_asset("/assets/plain.js"));
        assert!(!hashed_asset("/assets/x-dxhnothex!.js"));
        assert!(!hashed_asset("/files/abc/assets/a-dxh0123456789.js"));
        let dir = std::env::temp_dir().join(format!("agent-chat-assets-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("assets/chat-dxh0123456789abcd.js"), "plain").unwrap();
        std::fs::write(dir.join("assets/chat-dxh0123456789abcd.js.gz"), "gzipped").unwrap();
        std::fs::write(dir.join("assets/chat-dxh0123456789abcd.js.br"), "brotli").unwrap();
        let serve = |enc: &'static str| {
            let dir = dir.clone();
            async move {
                let req = axum::http::Request::builder().uri("/assets/chat-dxh0123456789abcd.js").header(header::ACCEPT_ENCODING, enc).body(axum::body::Body::empty()).unwrap();
                let res = ServeDir::new(&dir).precompressed_br().precompressed_gzip().try_call(req).await.unwrap();
                let res = asset_cache("/assets/chat-dxh0123456789abcd.js".parse().unwrap(), res.map(axum::body::Body::new)).await;
                let h = |n| res.headers().get(n).map(|v: &header::HeaderValue| v.to_str().unwrap().to_owned());
                (h(header::CONTENT_ENCODING), h(header::CACHE_CONTROL))
            }
        };
        let immutable = Some("private, max-age=31536000, immutable".to_owned());
        assert_eq!(serve("gzip").await, (Some("gzip".into()), immutable.clone()));
        assert_eq!(serve("gzip, deflate, br").await, (Some("br".into()), immutable.clone()));
        assert_eq!(serve("identity").await, (None, immutable));
        let plain = asset_cache("/index.html".parse().unwrap(), Response::new(axum::body::Body::empty())).await;
        assert!(plain.headers().get(header::CACHE_CONTROL).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_folder_file_is_served_only_inside_a_known_folder() {
        let dir = std::env::temp_dir().join(format!("agent-chat-folder-files-{}", std::process::id()));
        let inside = dir.join("folder");
        std::fs::create_dir_all(inside.join("docs")).unwrap();
        std::fs::write(inside.join("docs/shot.png"), b"png").unwrap();
        std::fs::write(dir.join("secret.txt"), "no").unwrap();
        std::fs::create_dir_all(dir.join("other")).unwrap();
        let known = vec![inside.display().to_string()];
        let key = wire::folder_key(&inside.display().to_string());
        assert_eq!(wire::folder_of_key(&key).as_deref(), Some(inside.to_str().unwrap()));
        assert_eq!(folder_file(&key, "docs/shot.png", &known).unwrap(), inside.join("docs/shot.png").canonicalize().unwrap());
        // Traversal, an absolute path elsewhere, a folder the host doesn't know, a key that isn't one.
        assert_eq!(folder_file(&key, "../secret.txt", &known), Err(StatusCode::FORBIDDEN));
        assert_eq!(folder_file(&key, "docs/../../secret.txt", &known), Err(StatusCode::FORBIDDEN));
        assert_eq!(folder_file(&key, dir.join("secret.txt").to_str().unwrap(), &known), Err(StatusCode::FORBIDDEN));
        assert_eq!(folder_file(&wire::folder_key(&dir.join("other").display().to_string()), "x", &known), Err(StatusCode::FORBIDDEN));
        assert_eq!(folder_file(&wire::folder_key(&dir.display().to_string()), "secret.txt", &known), Err(StatusCode::FORBIDDEN));
        assert_eq!(folder_file("zz", "docs/shot.png", &known), Err(StatusCode::NOT_FOUND));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn agent_files_are_sandboxed_and_never_sniffed() {
        let r = file_response(8700, "text/html; charset=utf-8", b"<script>1</script>".to_vec());
        let h = r.headers();
        assert_eq!(h.get(header::CONTENT_SECURITY_POLICY).unwrap(), &crate::guard::files_csp(8700));
        assert!(!h.get(header::CONTENT_SECURITY_POLICY).unwrap().to_str().unwrap().contains("allow-same-origin"));
        assert_eq!(h.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
        assert!(h.get(header::SET_COOKIE).is_none());
    }

    /// Partial fetches: 206 with the bytes asked for, 416 past the end, the whole file with
    /// Accept-Ranges otherwise; the served-file headers on every answer.
    #[tokio::test]
    async fn a_served_file_answers_ranges_streamed() {
        let dir = std::env::temp_dir().join(format!("agent-chat-range-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("clip.mp4");
        let data: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&f, &data).unwrap();
        let get = axum::http::Method::GET;
        let ask = |range: Option<&str>| {
            let mut h = axum::http::HeaderMap::new();
            if let Some(r) = range {
                h.insert(header::RANGE, r.parse().unwrap());
            }
            h
        };
        let body = |r: Response| async move { axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap().to_vec() };
        let r = stream_file(&f, crate::files::content_type(&f), &get, &ask(None), 8700).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers().get(header::ACCEPT_RANGES).unwrap(), "bytes");
        assert_eq!(r.headers().get(header::CONTENT_TYPE).unwrap(), "video/mp4");
        assert_eq!(r.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
        assert_eq!(r.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(), &crate::guard::files_csp(8700));
        assert_eq!(body(r).await, data);
        let r = stream_file(&f, "video/mp4", &get, &ask(Some("bytes=100-199")), 8700).await;
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(r.headers().get(header::CONTENT_RANGE).unwrap(), "bytes 100-199/5000");
        assert_eq!(r.headers().get(header::CONTENT_TYPE).unwrap(), "video/mp4");
        assert_eq!(body(r).await, data[100..200].to_vec());
        let r = stream_file(&f, "video/mp4", &get, &ask(Some("bytes=-10")), 8700).await;
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(body(r).await, data[4990..].to_vec());
        let r = stream_file(&f, "video/mp4", &get, &ask(Some("bytes=6000-")), 8700).await;
        assert_eq!(r.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(r.headers().get(header::CONTENT_RANGE).unwrap(), "bytes */5000");
        let r = stream_file(&f, "video/mp4", &axum::http::Method::HEAD, &ask(None), 8700).await;
        assert_eq!(r.headers().get(header::CONTENT_LENGTH).unwrap(), "5000");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod lab_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn spawn_lab_server(labs_dir: Option<PathBuf>) -> (SocketAddr, PathBuf, tokio::task::JoinHandle<()>) {
        let base = std::env::temp_dir().join(format!(
            "agent-chat-lab-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let state_dir = base.join("state");
        let page_dir = base.join("page");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&page_dir).unwrap();
        std::fs::write(page_dir.join("index.html"), "<html><head></head><body>main</body></html>").unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cfg = HostConfig {
            addr,
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir: page_dir.clone(),
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir: state_dir.clone(),
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: Some("test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::default(),
        };
        let state = HostState::new(&cfg);
        let app = router(state, page_dir);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
        });
        (addr, base, handle)
    }

    async fn raw_http_status(addr: SocketAddr, target: &str) -> u16 {
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req = format!("GET {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        s.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).await.unwrap();
        let line = String::from_utf8_lossy(&buf).lines().next().unwrap_or("").to_owned();
        line.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0)
    }

    fn has_no_set_cookie(res: &reqwest::Response) -> bool {
        res.headers().get_all(header::SET_COOKIE).iter().next().is_none()
    }

    #[tokio::test]
    async fn diag_io_route_enforces_instance_allowlist_and_secret_without_cookies() {
        // Explicit instance allow-list: ONLY scratch and test are allowed; production and unset fail closed.
        assert!(diag_io_allowed_for_instance(Some("scratch")));
        assert!(diag_io_allowed_for_instance(Some("test")));
        assert!(!diag_io_allowed_for_instance(Some("production")));
        assert!(!diag_io_allowed_for_instance(None));
        assert!(!diag_io_allowed_for_instance(Some("prod")));

        async fn spawn_diag_server(diag_allowed: bool) -> (SocketAddr, PathBuf, String, tokio::task::JoinHandle<()>) {
            let base = std::env::temp_dir().join(format!(
                "agent-chat-diag-io-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
            ));
            let state_dir = base.join("state");
            let page_dir = base.join("page");
            std::fs::create_dir_all(&state_dir).unwrap();
            std::fs::create_dir_all(&page_dir).unwrap();
            std::fs::write(page_dir.join("index.html"), "<html><head></head><body>main</body></html>").unwrap();

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let cfg = HostConfig {
                addr,
                allowed_hosts: Vec::new(),
                config_home: base.clone(),
                allowed_hosts_override: false,
                page_dir: page_dir.clone(),
                registry: AgentRegistry::default(),
                recent_folders: Vec::new(),
                recent_file: None,
                state_dir: state_dir.clone(),
                checkout: PathBuf::new(),
                memory: false,
                memory_store: crate::memory::Memory::starting(None),
                root: base.clone(),
                mail: crate::mail::MailConfig {
                    folder: base.join("mail"),
                    folder_from: "test".into(),
                    delivers: false,
                    why_not: Some("test".into()),
                },
                service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
                service_shared: base.join("services"),
                labs_dir: None,
                native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
                dev: false,
                dev_flags: wire::DevFlags::default(),
            };
            let mut state = Arc::try_unwrap(HostState::new(&cfg)).unwrap_or_else(|_| panic!("unique state"));
            state.diag_io_allowed = diag_allowed;
            let key = state.guard.secret.clone();
            let app = router(Arc::new(state), page_dir);
            let handle = tokio::spawn(async move {
                let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
            });
            (addr, base, key, handle)
        }

        let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();

        // 1. Disallowed (production / unset standalone): 404 both without and with valid secret, zero Set-Cookie.
        let (addr_off, base_off, key_off, h_off) = spawn_diag_server(false).await;
        for auth in [None, Some(format!("Bearer {key_off}"))] {
            let mut req = client.get(format!("http://{addr_off}/_diag/io"));
            if let Some(a) = auth {
                req = req.header(header::AUTHORIZATION, a);
            }
            let res = req.send().await.unwrap();
            assert_eq!(res.status().as_u16(), 404);
            assert!(res.headers().get_all(header::SET_COOKIE).iter().next().is_none(), "must not emit Set-Cookie");
        }
        h_off.abort();
        let _ = std::fs::remove_dir_all(&base_off);

        // 2. Allowed (scratch / test): 403 without/wrong secret, 200 {"rchar": u64} with Bearer or Cookie, zero Set-Cookie.
        let (addr_on, base_on, key_on, h_on) = spawn_diag_server(true).await;
        let unauth = client.get(format!("http://{addr_on}/_diag/io")).send().await.unwrap();
        assert_eq!(unauth.status().as_u16(), 403);
        assert!(unauth.headers().get_all(header::SET_COOKIE).iter().next().is_none());

        let wrong = client
            .get(format!("http://{addr_on}/_diag/io"))
            .header(header::AUTHORIZATION, "Bearer wrong-key")
            .send()
            .await
            .unwrap();
        assert_eq!(wrong.status().as_u16(), 403);
        assert!(wrong.headers().get_all(header::SET_COOKIE).iter().next().is_none());

        let ok_bearer = client
            .get(format!("http://{addr_on}/_diag/io"))
            .header(header::AUTHORIZATION, format!("Bearer {key_on}"))
            .send()
            .await
            .unwrap();
        assert_eq!(ok_bearer.status().as_u16(), 200);
        assert_eq!(ok_bearer.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()), Some("no-store"));
        assert!(ok_bearer.headers().get_all(header::SET_COOKIE).iter().next().is_none());
        let body: serde_json::Value = serde_json::from_str(&ok_bearer.text().await.unwrap()).unwrap();
        assert!(body.get("rchar").and_then(|v| v.as_u64()).is_some(), "expected numeric rchar: {body}");
        assert_eq!(body.get("startup_probes_pending").and_then(|v| v.as_u64()), Some(0), "expected startup_probes_pending=0: {body}");
        assert_eq!(body.get("background_probes_pending").and_then(|v| v.as_u64()), Some(0), "expected background_probes_pending=0: {body}");

        // Cookies are never accepted as auth fallback on /_diag/io.
        let rejected_cookie = client
            .get(format!("http://{addr_on}/_diag/io"))
            .header(header::COOKIE, format!("pioneer_chat_{}={key_on}", addr_on.port()))
            .send()
            .await
            .unwrap();
        assert_eq!(rejected_cookie.status().as_u16(), 403);
        assert!(rejected_cookie.headers().get_all(header::SET_COOKIE).iter().next().is_none());

        h_on.abort();
        let _ = std::fs::remove_dir_all(&base_on);
    }

    #[test]
    fn probe_guards_decrement_on_drop_and_panic_unwind() {
        let base = std::env::temp_dir().join(format!("pioneer-probe-guard-{}", std::process::id()));
        let state_dir = base.join("state");
        let page_dir = base.join("page");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&page_dir).unwrap();
        let cfg = HostConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir,
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir,
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: Some("test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::default(),
        };
        let state = HostState::new(&cfg);
        assert_eq!(state.startup_probes_pending.load(Ordering::Acquire), 0);
        assert_eq!(state.background_probes_pending.load(Ordering::Acquire), 0);

        {
            let g1 = StartupProbeGuard::acquire(&state);
            let g2 = BackgroundProbeGuard::acquire(&state);
            assert_eq!(state.startup_probes_pending.load(Ordering::Acquire), 1);
            assert_eq!(state.background_probes_pending.load(Ordering::Acquire), 2);
            drop(g2);
            assert_eq!(state.startup_probes_pending.load(Ordering::Acquire), 1);
            assert_eq!(state.background_probes_pending.load(Ordering::Acquire), 1);
            drop(g1);
        }
        assert_eq!(state.startup_probes_pending.load(Ordering::Acquire), 0);
        assert_eq!(state.background_probes_pending.load(Ordering::Acquire), 0);

        // Panic unwind must still decrement both guards cleanly.
        let s1 = Arc::clone(&state);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _sg = StartupProbeGuard::acquire(&s1);
            let _bg = BackgroundProbeGuard::acquire(&s1);
            assert_eq!(s1.startup_probes_pending.load(Ordering::Acquire), 1);
            assert_eq!(s1.background_probes_pending.load(Ordering::Acquire), 2);
            panic!("simulated probe panic");
        }));
        assert!(res.is_err());
        assert_eq!(state.startup_probes_pending.load(Ordering::Acquire), 0);
        assert_eq!(state.background_probes_pending.load(Ordering::Acquire), 0);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn lab_routes_return_404_when_labs_dir_is_unset() {
        let (addr, base, handle) = spawn_lab_server(None).await;
        let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        for p in ["/lab", "/lab/", "/lab/hello", "/lab/hello/", "/lab/hello/index.html", "/lab/hello/app.js"] {
            let res = client.get(format!("http://{addr}{p}")).send().await.unwrap();
            assert_eq!(res.status().as_u16(), 404, "{p}");
        }
        handle.abort();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn lab_routes_serve_index_redirect_assets_symlinks_and_block_escapes() {
        let tmp = std::env::temp_dir().join(format!(
            "agent-chat-labs-root-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let labs_dir = tmp.join("labs");
        let ext_dist = tmp.join("external-project/dist");
        std::fs::create_dir_all(labs_dir.join("alpha/sub")).unwrap();
        std::fs::create_dir_all(labs_dir.join(".hidden")).unwrap();
        std::fs::create_dir_all(labs_dir.join("evil_index")).unwrap();
        std::fs::create_dir_all(&ext_dist).unwrap();

        std::fs::write(labs_dir.join("alpha/index.html"), "<!doctype html><html><head><title>Alpha</title></head><body>alpha</body></html>").unwrap();
        std::fs::write(labs_dir.join("alpha/sub/index.html"), "<html><head></head><body>sub</body></html>").unwrap();
        std::fs::write(labs_dir.join("alpha/app.js"), "console.log('alpha');").unwrap();
        std::fs::write(labs_dir.join("alpha/blob.bin"), [0u8, 1, 2, 3]).unwrap();
        std::fs::write(labs_dir.join(".hidden/index.html"), "<html>secret</html>").unwrap();
        std::fs::write(labs_dir.join("not-a-dir.txt"), "file").unwrap();
        std::fs::write(ext_dist.join("index.html"), "<html><head><title>Beta</title></head><body>beta</body></html>").unwrap();
        std::fs::write(ext_dist.join("style.css"), "body { color: red; }").unwrap();
        let secret_file = tmp.join("outside-secret.txt");
        std::fs::write(&secret_file, "TOP_SECRET").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&ext_dist, labs_dir.join("beta_link")).unwrap();
            std::os::unix::fs::symlink(&secret_file, labs_dir.join("alpha/escape.txt")).unwrap();
            std::os::unix::fs::symlink(&secret_file, labs_dir.join("evil_index/index.html")).unwrap();
        }

        let (addr, base, handle) = spawn_lab_server(Some(labs_dir.clone())).await;
        let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();

        let expected_csp = crate::guard::files_csp(addr.port());
        // Unauthenticated requests to /lab/ must be rejected with zero Set-Cookie, opaque CSP, and zero pioneer-render.
        let unauth = client.get(format!("http://{addr}/lab/alpha/")).send().await.unwrap();
        assert_eq!(unauth.status().as_u16(), 403);
        assert!(has_no_set_cookie(&unauth));
        assert_eq!(unauth.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(), &expected_csp);
        assert_eq!(unauth.headers().get(header::REFERRER_POLICY).unwrap(), "no-referrer");
        assert_eq!(unauth.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
        assert!(!unauth.text().await.unwrap().contains("pioneer-render"));

        // Mint a read-only asset_token via same-origin POST /auth/asset-token (zero pairing, zero cookies).
        let origin = format!("http://{addr}");
        let at_res = client
            .post(format!("http://{addr}/auth/asset-token"))
            .header(header::ORIGIN, &origin)
            .send()
            .await
            .unwrap();
        assert_eq!(at_res.status().as_u16(), 200);
        assert!(has_no_set_cookie(&at_res));
        let at_json: serde_json::Value = serde_json::from_str(&at_res.text().await.unwrap()).unwrap();
        let asset_tok = at_json["asset_token"].as_str().unwrap().to_owned();

        // /lab and /lab/ list valid labs (including symlinked dir) alphabetically via /lab/t/<token>/<name>/, ignoring hidden/files.
        for p in ["/lab", "/lab/"] {
            let res = client.get(format!("http://{addr}{p}?at={asset_tok}")).send().await.unwrap();
            assert_eq!(res.status().as_u16(), 200, "{p}");
            assert_eq!(res.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
            assert_eq!(res.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(), &expected_csp);
            assert_eq!(res.headers().get(header::REFERRER_POLICY).unwrap(), "no-referrer");
            assert_eq!(res.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
            assert!(has_no_set_cookie(&res), "zero Set-Cookie on {p}");
            let body = res.text().await.unwrap();
            let a_pos = body.find(&format!("/lab/t/{asset_tok}/alpha/")).expect("alpha listed");
            let b_pos = body.find(&format!("/lab/t/{asset_tok}/beta_link/")).expect("beta_link listed");
            assert!(a_pos < b_pos, "sorted alphabetically");
            assert!(!body.contains(".hidden"));
            assert!(!body.contains("not-a-dir.txt"));
        }

        // /lab/<name>?at=<token> redirects to /lab/t/<token>/<name>/ with zero Set-Cookie and sandboxed headers.
        let res = client.get(format!("http://{addr}/lab/alpha?at={asset_tok}")).send().await.unwrap();
        assert_eq!(res.status().as_u16(), 307);
        assert_eq!(res.headers().get(header::LOCATION).unwrap(), &format!("/lab/t/{asset_tok}/alpha/"));
        assert_eq!(res.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
        assert!(has_no_set_cookie(&res));

        // Both /lab/t/<token>/<name>/ and /lab/<name>/?at=<token> serve static sandboxed HTML with zero pioneer-render.
        for p in [
            format!("/lab/t/{asset_tok}/alpha/"),
            format!("/lab/alpha/?at={asset_tok}"),
            format!("/lab/t/{asset_tok}/alpha/index.html"),
            format!("/lab/t/{asset_tok}/alpha/sub/index.html"),
        ] {
            let res = client.get(format!("http://{addr}{p}")).send().await.unwrap();
            assert_eq!(res.status().as_u16(), 200, "{p}");
            assert_eq!(res.headers().get(header::CONTENT_TYPE).unwrap(), "text/html; charset=utf-8");
            assert_eq!(res.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
            assert_eq!(res.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(), &expected_csp);
            assert_eq!(res.headers().get(header::REFERRER_POLICY).unwrap(), "no-referrer");
            assert_eq!(res.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
            assert!(has_no_set_cookie(&res));
            let body = res.text().await.unwrap();
            assert!(!body.contains("pioneer-render"), "{p} must never contain pioneer-render: {body}");
        }

        // Static assets: MIME types, sandbox CSP, Referrer-Policy: no-referrer, nosniff, and no-store.
        let js = client.get(format!("http://{addr}/lab/t/{asset_tok}/alpha/app.js")).send().await.unwrap();
        assert_eq!(js.status().as_u16(), 200);
        assert_eq!(js.headers().get(header::CONTENT_TYPE).unwrap(), "text/javascript; charset=utf-8");
        assert_eq!(js.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
        assert_eq!(js.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(), &expected_csp);
        assert_eq!(js.headers().get(header::REFERRER_POLICY).unwrap(), "no-referrer");
        assert_eq!(js.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
        assert!(has_no_set_cookie(&js));
        let bin = client.get(format!("http://{addr}/lab/t/{asset_tok}/alpha/blob.bin")).send().await.unwrap();
        assert_eq!(bin.status().as_u16(), 200);
        assert_eq!(bin.headers().get(header::CONTENT_TYPE).unwrap(), "application/octet-stream");
        assert_eq!(bin.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");

        // Symlinked lab folder works seamlessly (static sandboxed HTML, zero pioneer-render).
        let sym = client.get(format!("http://{addr}/lab/t/{asset_tok}/beta_link/")).send().await.unwrap();
        assert_eq!(sym.status().as_u16(), 200);
        assert_eq!(sym.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(), &expected_csp);
        assert!(!sym.text().await.unwrap().contains("pioneer-render"));
        let css = client.get(format!("http://{addr}/lab/t/{asset_tok}/beta_link/style.css")).send().await.unwrap();
        assert_eq!(css.status().as_u16(), 200);
        assert_eq!(css.headers().get(header::CONTENT_TYPE).unwrap(), "text/css; charset=utf-8");

        // Dynamic resolution with zero restart: adding a new lab folder works immediately.
        std::fs::create_dir_all(labs_dir.join("gamma")).unwrap();
        std::fs::write(labs_dir.join("gamma/index.html"), "<html><head></head><body>gamma</body></html>").unwrap();
        let gamma = client.get(format!("http://{addr}/lab/t/{asset_tok}/gamma/")).send().await.unwrap();
        assert_eq!(gamma.status().as_u16(), 200);
        assert!(gamma.text().await.unwrap().contains("gamma"));

        // Path traversal, hidden names, and symlink escapes are rejected even with a valid asset token.
        for p in [
            format!("/lab/t/{asset_tok}/.hidden/"),
            format!("/lab/t/{asset_tok}/alpha/escape.txt"),
            format!("/lab/t/{asset_tok}/evil_index/"),
        ] {
            let r = client.get(format!("http://{addr}{p}")).send().await.unwrap();
            assert_eq!(r.status().as_u16(), 403, "{p}");
        }
        assert_eq!(raw_http_status(addr, &format!("/lab/t/{asset_tok}/../outside-secret.txt")).await, 403);
        assert_eq!(raw_http_status(addr, &format!("/lab/t/{asset_tok}/alpha/../outside-secret.txt")).await, 403);
        assert_eq!(raw_http_status(addr, &format!("/lab/t/{asset_tok}/alpha/sub/../../outside-secret.txt")).await, 403);
        assert_eq!(raw_http_status(addr, "/lab/.hidden/").await, 403);
        assert_eq!(raw_http_status(addr, "/lab/alpha/escape.txt").await, 403);
        assert_eq!(raw_http_status(addr, "/lab/evil_index/").await, 403);

        handle.abort();
        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn port_isolated_auth_pair_ws_ticket_asset_token_restart_and_zero_cookies() {
        let base = std::env::temp_dir().join(format!(
            "agent-chat-auth-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let page_dir = base.join("page");
        let state_dir = base.join("state");
        std::fs::create_dir_all(&page_dir).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::write(
            page_dir.join("index.html"),
            "<!doctype html><html><head><title>Editor</title></head><body><script type=\"module\" src=\"/./assets/chat-dxh01234567.js\"></script></body></html>",
        )
        .unwrap();

        let spawn_on_state = |bind_port: u16, base_dir: PathBuf, page_dir: PathBuf, state_dir: PathBuf, recent_folders: Vec<PathBuf>| async move {
            let listener = {
                let mut attempts = 0;
                loop {
                    match tokio::net::TcpListener::bind(("127.0.0.1", bind_port)).await {
                        Ok(l) => break l,
                        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && attempts < 20 => {
                            attempts += 1;
                            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                        }
                        Err(e) => panic!("bind 127.0.0.1:{bind_port}: {e}"),
                    }
                }
            };
            let addr = listener.local_addr().unwrap();
            let cfg = HostConfig {
                addr,
                allowed_hosts: Vec::new(),
                config_home: base_dir.clone(),
                allowed_hosts_override: false,
                page_dir: page_dir.clone(),
                registry: AgentRegistry::default(),
                recent_folders: recent_folders.iter().map(|p| crate::folder(p)).collect(),
                recent_file: None,
                state_dir,
                checkout: PathBuf::new(),
                memory: false,
                memory_store: crate::memory::Memory::starting(None),
                root: base_dir.clone(),
                mail: crate::mail::MailConfig {
                    folder: base_dir.join("mail"),
                    folder_from: "test".into(),
                    delivers: false,
                    why_not: Some("test".into()),
                },
                service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
                service_shared: base_dir.join("services"),
                labs_dir: None,
                native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
                dev: false,
                dev_flags: wire::DevFlags::default(),
            };
            let state = HostState::new(&cfg);
            let app = router(Arc::clone(&state), page_dir);
            let handle = tokio::spawn(async move {
                let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
            });
            (addr, state, handle)
        };

        let other_proj = base.join("other-project");
        std::fs::create_dir_all(&other_proj).unwrap();
        std::fs::write(other_proj.join("index.html"), "<!doctype html><html><body><img src=\"pic.png\"></body></html>").unwrap();
        std::fs::write(other_proj.join("pic.png"), b"PNG_BYTES").unwrap();
        std::fs::write(other_proj.join("secret.txt"), "OTHER_PROJECT_DATA").unwrap();
        let img_dir = state_dir.join("images/s-img");
        std::fs::create_dir_all(&img_dir).unwrap();
        let img_name = format!("{}.png", "a".repeat(64));
        std::fs::write(img_dir.join(&img_name), b"PNGDATA").unwrap();

        let (addr1, state1, h1) = spawn_on_state(0, base.clone(), page_dir.clone(), state_dir.clone(), vec![other_proj.clone()]).await;
        let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        let origin1 = format!("http://{addr1}");

        // 1. Static GET / emits ZERO Set-Cookie and ZERO pioneer-render (whether or not ?open= is present).
        let r0 = client.get(format!("http://{addr1}/")).send().await.unwrap();
        assert_eq!(r0.status().as_u16(), 200);
        assert!(has_no_set_cookie(&r0), "GET / must emit zero Set-Cookie");
        assert_eq!(r0.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
        let b0 = r0.text().await.unwrap();
        assert!(!b0.contains("pioneer-render"), "GET / must never inject pioneer-render: {b0}");
        assert!(b0.contains("chat-dxh01234567.js"));

        // 2. Unauthenticated subresources and /settings* are rejected with ZERO Set-Cookie.
        let other_key: String = other_proj.to_string_lossy().as_bytes().iter().map(|b| format!("{b:02x}")).collect();
        for p in [
            format!("/folder-files/{other_key}/secret.txt"),
            format!("/folder-files/t/bad/{other_key}/secret.txt"),
            format!("/images/s-img/{img_name}"),
            "/visualize/s-img?p=a.html".to_owned(),
            "/files/s-img/secret.txt".to_owned(),
            "/files/t/bad/s-img/secret.txt".to_owned(),
            "/web-media?url=http://127.0.0.1:1/a.mp3".to_owned(),
        ] {
            let r = client.get(format!("http://{addr1}{p}")).send().await.unwrap();
            assert_eq!(r.status().as_u16(), 403, "unauth {p} must be 403");
            assert!(has_no_set_cookie(&r));
        }
        for p in ["/settings", "/settings/appearance.chat_px", "/settings/events"] {
            let rs = client.get(format!("http://{addr1}{p}")).send().await.unwrap();
            assert_eq!(rs.status().as_u16(), 401, "unauth {p} must be 401");
            assert!(has_no_set_cookie(&rs));
        }

        // 3. open-token and device-key are retired (not created); POST /auth/pair is retired (404/405).
        assert!(!state_dir.join("open-token").exists(), "open-token must not be created");
        assert!(!state_dir.join("device-key").exists(), "device-key must not be created");
        let pair_gone = client
            .post(format!("http://{addr1}/auth/pair"))
            .header(header::ORIGIN, &origin1)
            .send()
            .await
            .unwrap();
        assert!(matches!(pair_gone.status().as_u16(), 404 | 405), "POST /auth/pair must be retired");

        // 4. POST /auth/ws-ticket rejects missing Origin, cross-origin Origin, and Sec-Fetch-Site: cross-site.
        let no_orig = client
            .post(format!("http://{addr1}/auth/ws-ticket"))
            .send()
            .await
            .unwrap();
        assert_eq!(no_orig.status().as_u16(), 403);
        let cross_orig = client
            .post(format!("http://{addr1}/auth/ws-ticket"))
            .header(header::ORIGIN, "https://evil.example")
            .send()
            .await
            .unwrap();
        assert_eq!(cross_orig.status().as_u16(), 403);
        let cross_site = client
            .post(format!("http://{addr1}/auth/ws-ticket"))
            .header(header::ORIGIN, &origin1)
            .header("sec-fetch-site", "cross-site")
            .send()
            .await
            .unwrap();
        assert_eq!(cross_site.status().as_u16(), 403);

        // 5. Straight-in same-origin POST /auth/ws-ticket mints single-use ticket + asset_token + media_token + render_mark + script (zero Set-Cookie).
        let tick_res = client
            .post(format!("http://{addr1}/auth/ws-ticket"))
            .header(header::ORIGIN, &origin1)
            .send()
            .await
            .unwrap();
        assert_eq!(tick_res.status().as_u16(), 200);
        assert_eq!(tick_res.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
        assert!(has_no_set_cookie(&tick_res));
        let tj: serde_json::Value = serde_json::from_str(&tick_res.text().await.unwrap()).unwrap();
        let ws_ticket = tj["ticket"].as_str().unwrap().to_owned();
        let asset_tok = tj["asset_token"].as_str().unwrap().to_owned();
        let media_tok = tj["media_token"].as_str().unwrap().to_owned();
        assert_eq!(ws_ticket.len(), 64);
        assert!(asset_tok.starts_with("v1."));
        assert!(media_tok.starts_with("v1."));
        assert_ne!(asset_tok, media_tok, "media_token must be distinct from asset_token");
        assert!(!tj["render_mark"].as_str().unwrap().is_empty());
        assert_eq!(tj["script"].as_str(), Some("/./assets/chat-dxh01234567.js"));

        // Verify strict Editor shell CSP and security headers on `GET /`, plus raw `GET //` and `GET /%69ndex.html` fallthroughs.
        let root_resp = client.get(format!("http://{addr1}/")).send().await.unwrap();
        assert_eq!(root_resp.status().as_u16(), 200);
        assert_eq!(root_resp.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(), SHELL_CSP);
        assert!(SHELL_CSP.contains("connect-src 'self' ws: wss: data: blob:"));
        assert!(SHELL_CSP.contains("script-src 'self' 'wasm-unsafe-eval';"));
        assert_eq!(root_resp.headers().get(header::X_FRAME_OPTIONS).unwrap(), "DENY");
        assert_eq!(root_resp.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
        assert_eq!(root_resp.headers().get(header::REFERRER_POLICY).unwrap(), "no-referrer");

        for raw_target in ["//", "/%69ndex.html"] {
            let mut stream = tokio::net::TcpStream::connect(addr1).await.unwrap();
            let raw_req = format!("GET {raw_target} HTTP/1.1\r\nHost: {addr1}\r\nConnection: close\r\n\r\n");
            stream.write_all(raw_req.as_bytes()).await.unwrap();
            let mut raw_buf = Vec::new();
            stream.read_to_end(&mut raw_buf).await.unwrap();
            let resp_text = String::from_utf8_lossy(&raw_buf);
            let head = resp_text.split("\r\n\r\n").next().unwrap_or("");
            let status: u16 = head
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|c| c.parse().ok())
                .unwrap_or(0);
            assert_eq!(status, 200, "unexpected status for {raw_target}: {head}");
            let mut hdrs = HashMap::new();
            for line in head.lines().skip(1) {
                if let Some((k, v)) = line.split_once(':') {
                    hdrs.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                }
            }
            assert_eq!(hdrs.get("content-security-policy").map(String::as_str), Some(SHELL_CSP), "{raw_target}");
            assert_eq!(hdrs.get("x-frame-options").map(String::as_str), Some("DENY"), "{raw_target}");
            assert_eq!(hdrs.get("x-content-type-options").map(String::as_str), Some("nosniff"), "{raw_target}");
            assert_eq!(hdrs.get("referrer-policy").map(String::as_str), Some("no-referrer"), "{raw_target}");
            assert_eq!(hdrs.get("cache-control").map(String::as_str), Some("no-store"), "{raw_target}");
        }

        // `/web-media` rejects preview `asset_token` (403) AND rejects `Origin: null` even with `media_token` (403).
        let wm_with_asset = client
            .get(format!("http://{addr1}/web-media?url=http://127.0.0.1:1/a.mp3&at={asset_tok}"))
            .send()
            .await
            .unwrap();
        assert_eq!(wm_with_asset.status().as_u16(), 403, "asset_token must be rejected on /web-media");
        let wm_null_origin = client
            .get(format!("http://{addr1}/web-media?url=http://127.0.0.1:1/a.mp3&at={media_tok}"))
            .header(header::ORIGIN, "null")
            .send()
            .await
            .unwrap();
        assert_eq!(wm_null_origin.status().as_u16(), 403, "Origin: null must be rejected on /web-media");
        // And `media_token` is rejected on `/folder-files/*` (403).
        let ff_with_media = client
            .get(format!("http://{addr1}/folder-files/t/{media_tok}/{other_key}/secret.txt"))
            .send()
            .await
            .unwrap();
        assert_eq!(ff_with_media.status().as_u16(), 403, "media_token must be rejected on /folder-files/*");

        let expected_csp1 = crate::guard::files_csp(addr1.port());
        // 6. Path-prefixed /folder-files/t/<at>/<key>/... and ?at= routes succeed with required security headers and zero cookies.
        let ff_pref = client.get(format!("http://{addr1}/folder-files/t/{asset_tok}/{other_key}/index.html")).send().await.unwrap();
        assert_eq!(ff_pref.status().as_u16(), 200);
        assert!(has_no_set_cookie(&ff_pref));
        assert_eq!(ff_pref.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(), &expected_csp1);
        assert_eq!(ff_pref.headers().get(header::REFERRER_POLICY).unwrap(), "no-referrer");
        assert_eq!(ff_pref.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
        let ff_rel = client.get(format!("http://{addr1}/folder-files/t/{asset_tok}/{other_key}/pic.png")).send().await.unwrap();
        assert_eq!(ff_rel.status().as_u16(), 200);
        assert_eq!(ff_rel.bytes().await.unwrap().as_ref(), b"PNG_BYTES");
        let ff_q = client.get(format!("http://{addr1}/folder-files/{other_key}/secret.txt?at={asset_tok}")).send().await.unwrap();
        assert_eq!(ff_q.status().as_u16(), 200);
        assert_eq!(ff_q.text().await.unwrap(), "OTHER_PROJECT_DATA");

        let img = client.get(format!("http://{addr1}/images/s-img/{img_name}?at={asset_tok}")).send().await.unwrap();
        assert_eq!(img.status().as_u16(), 200);
        assert!(has_no_set_cookie(&img));
        assert_eq!(img.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(), "sandbox");
        assert_eq!(img.headers().get(header::REFERRER_POLICY).unwrap(), "no-referrer");
        assert_eq!(img.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");

        // asset_token is strictly read-only: rejected on /ws; CLI /settings without Origin rejects asset_token (401).
        let ws_with_at = client
            .get(format!("http://{addr1}/ws?ticket={asset_tok}"))
            .header(header::ORIGIN, &origin1)
            .send()
            .await
            .unwrap();
        assert_eq!(ws_with_at.status().as_u16(), 403);
        let set_cli_with_at = client
            .get(format!("http://{addr1}/settings"))
            .header(header::AUTHORIZATION, format!("Bearer {asset_tok}"))
            .send()
            .await
            .unwrap();
        assert_eq!(set_cli_with_at.status().as_u16(), 401);

        // Same-origin browser GET /settings succeeds (zero cookies); foreign Origin and cross-site are 403.
        let set_browser = client
            .get(format!("http://{addr1}/settings"))
            .header(header::ORIGIN, &origin1)
            .send()
            .await
            .unwrap();
        assert_eq!(set_browser.status().as_u16(), 200);
        assert!(has_no_set_cookie(&set_browser));
        let set_foreign = client
            .get(format!("http://{addr1}/settings"))
            .header(header::ORIGIN, "https://evil.example")
            .send()
            .await
            .unwrap();
        assert_eq!(set_foreign.status().as_u16(), 403);
        let set_xsite = client
            .get(format!("http://{addr1}/settings"))
            .header(header::ORIGIN, &origin1)
            .header("sec-fetch-site", "cross-site")
            .send()
            .await
            .unwrap();
        assert_eq!(set_xsite.status().as_u16(), 403);

        // CLI GET /settings without Origin succeeds with Bearer <settings-key>.
        let set_cli_ok = client
            .get(format!("http://{addr1}/settings"))
            .header(header::AUTHORIZATION, format!("Bearer {}", state1.guard.secret))
            .send()
            .await
            .unwrap();
        assert_eq!(set_cli_ok.status().as_u16(), 200);
        assert!(has_no_set_cookie(&set_cli_ok));

        // 7. Any-port loopback SSH forwarding (`Host: localhost:8799`, `Origin: http://localhost:8799`):
        // GET /, POST /auth/ws-ticket, GET /settings, and /folder-files/t/<at>/... all work and bind files_csp to localhost:8799.
        let ssh_host = "localhost:8799";
        let ssh_origin = "http://localhost:8799";
        let ssh_root = client
            .get(format!("http://{addr1}/"))
            .header(header::HOST, ssh_host)
            .send()
            .await
            .unwrap();
        assert_eq!(ssh_root.status().as_u16(), 200);
        let ssh_tick = client
            .post(format!("http://{addr1}/auth/ws-ticket"))
            .header(header::HOST, ssh_host)
            .header(header::ORIGIN, ssh_origin)
            .send()
            .await
            .unwrap();
        assert_eq!(ssh_tick.status().as_u16(), 200);
        let ssh_tj: serde_json::Value = serde_json::from_str(&ssh_tick.text().await.unwrap()).unwrap();
        let ssh_at = ssh_tj["asset_token"].as_str().unwrap().to_owned();
        let ssh_ff = client
            .get(format!("http://{addr1}/folder-files/t/{ssh_at}/{other_key}/index.html"))
            .header(header::HOST, ssh_host)
            .send()
            .await
            .unwrap();
        assert_eq!(ssh_ff.status().as_u16(), 200);
        assert_eq!(
            ssh_ff.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(),
            &crate::guard::files_csp_for_authority(ssh_host)
        );
        // Mismatched port Origin (http://localhost:3000 -> Host: localhost:8799) and DNS rebinding (Host: evil.com:8799) are 403.
        let ssh_mismatch = client
            .post(format!("http://{addr1}/auth/ws-ticket"))
            .header(header::HOST, ssh_host)
            .header(header::ORIGIN, "http://localhost:3000")
            .send()
            .await
            .unwrap();
        assert_eq!(ssh_mismatch.status().as_u16(), 403);
        let ssh_rebind = client
            .get(format!("http://{addr1}/"))
            .header(header::HOST, "evil.com:8799")
            .send()
            .await
            .unwrap();
        assert_eq!(ssh_rebind.status().as_u16(), 403);

        // Unauthenticated /ws upgrade is refused (403) and unrendered callers cannot call permissions_op.
        let ws_unauth = client
            .get(format!("http://{addr1}/ws"))
            .header(header::ORIGIN, &origin1)
            .send()
            .await
            .unwrap();
        assert_eq!(ws_unauth.status().as_u16(), 403);
        assert!(state1.permissions_op(wire::perms::PermissionsOp::AcceptAll { session_id: "s".into(), on: true }, false, None).is_err());

        h1.abort();
        let _ = h1.await;

        // 8. Restarting Gateway on the same port lets straight-in same-origin POST /auth/ws-ticket mint fresh tickets immediately.
        let (addr2, _state2, h2) = spawn_on_state(addr1.port(), base.clone(), page_dir.clone(), state_dir.clone(), vec![other_proj.clone()]).await;
        let after_restart = client
            .post(format!("http://{addr2}/auth/ws-ticket"))
            .header(header::ORIGIN, format!("http://{addr2}"))
            .send()
            .await
            .unwrap();
        assert_eq!(after_restart.status().as_u16(), 200);
        assert!(has_no_set_cookie(&after_restart));
        let tj2: serde_json::Value = serde_json::from_str(&after_restart.text().await.unwrap()).unwrap();
        assert_eq!(tj2["ticket"].as_str().unwrap().len(), 64);
        h2.abort();

        let _ = std::fs::remove_dir_all(&base);
    }

}

#[cfg(test)]
mod generation_tests {
    use super::*;

    fn sub(id: &str, state: &str) -> SubagentEntry {
        SubagentEntry { session_id: SessionId::new(id), title: "Build fork".into(), state: state.into(), stop: None, started_at: String::new(),
            dismissed: false, colour: None, aliases: vec![], background: false, unseen: false, cancel: false }
    }

    #[test]
    fn an_agent_counts_as_finished_unseen_only_when_it_ends_out_of_view() {
        // Ends with no page showing its chat: counted; in view, or in a load's replay: never.
        assert!(finished_unseen("running", "idle", true, false));
        assert!(!finished_unseen("running", "idle", false, false));
        // Working again clears it; an idle agent said idle again keeps what it had.
        assert!(!finished_unseen("idle", "running", true, true));
        assert!(finished_unseen("idle", "idle", false, true));
        assert!(!finished_unseen("idle", "idle", true, false));
    }

    #[test]
    fn an_agents_runs_from_before_are_listed_once_with_the_newest_runs_state() {
        // As production's record kept them: the agent, then each pick-up as an entry of its own.
        let mut e: SessionEntry = serde_json::from_value(serde_json::json!({
            "session_id": "p", "agent": "claude", "kind": "claude",
            "folder": {"path": "/f", "name": "f", "display": "/f", "branch": null},
            "title": null, "state": "idle", "updated_at": ""})).unwrap();
        let mut first = sub("a41c", "idle");
        first.background = true;
        e.subagents = vec![first, sub("a9bc", "running"), sub("a41c:generation:2", "idle"), sub("a41c:generation:3", "running")];
        merge_generations(&mut e);
        let ids: Vec<&str> = e.subagents.iter().map(|c| c.session_id.0.as_ref()).collect();
        assert_eq!(ids, ["a41c", "a9bc"]);
        let a = &e.subagents[0];
        assert_eq!((a.runs(), a.state.as_str(), a.background), (3, "running", true));
        assert_eq!(a.latest().0.as_ref(), "a41c:generation:3");
        assert!(a.is("a41c:generation:2"));
        assert_eq!(e.agents_working(), 2);
    }

    /// A command still running when the host stops following it is shown stopped, and its card
    /// says so; one already ended is left as it was.
    #[test]
    fn background_commands_no_one_follows_are_shown_stopped() {
        let mut e: SessionEntry = serde_json::from_value(serde_json::json!({"session_id": "c", "agent": "codex", "kind": "codex",
            "folder": {"path": "/f", "name": "f", "display": "/f", "branch": null}, "title": null, "state": "idle", "updated_at": "",
            "tasks": [{"id": "call_1", "owner": "c", "tool_call_id": "call_1", "name": "npm run dev", "state": "running", "started_at": ""},
                      {"id": "c-sub:call_2", "owner": "c-sub", "name": "tail", "state": "running", "started_at": ""},
                      {"id": "call_3", "owner": "c", "tool_call_id": "call_3", "name": "ls", "state": "completed", "started_at": ""}]})).unwrap();
        assert_eq!(e.commands_working(), 2);
        let notes = unfollow(&mut e);
        assert_eq!(e.commands_working(), 0);
        assert!(e.tasks[..2].iter().all(|t| t.state == "stopped" && t.unfollowed && t.ended_ms.is_some()));
        assert_eq!((e.tasks[2].state.as_str(), e.tasks[2].unfollowed), ("completed", false));
        // Only the one with a card gets a card update (the other has none to carry it).
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].session_id.0.as_ref(), "c");
    }

    #[tokio::test]
    async fn command_card_handles_v2_exit_before_completed_background_handoff_and_standalone_exit() {
        use agent_client_protocol_schema::v1::{
            SessionNotification, SessionUpdate, Terminal, TerminalId, ToolCallContent, ToolCallId,
            ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
        };

        let tmp = std::env::temp_dir().join(format!("pioneer-cmdcard-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let state_dir = tmp.join("state");
        let page_dir = tmp.join("page");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&page_dir).unwrap();
        let cfg = HostConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: tmp.clone(),
            allowed_hosts_override: false,
            page_dir,
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir,
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: tmp.clone(),
            mail: crate::mail::MailConfig {
                folder: tmp.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: Some("test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: tmp.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::default(),
        };
        let host = HostState::new(&cfg);
        let sid = SessionId::new("c1");
        {
            let entry: SessionEntry = serde_json::from_value(serde_json::json!({
                "session_id": "c1",
                "agent": "test-agent",
                "kind": crate::agent::AGENTS[0].kind,
                "folder": { "path": "/f", "name": "f", "display": "/f", "branch": null },
                "title": null,
                "state": "idle",
                "updated_at": ""
            }))
            .unwrap();
            host.sessions.write().await.push(entry);
        }

        let make_upd = |tc: &str, title: Option<&str>, status: Option<ToolCallStatus>, has_term: bool, meta: Option<serde_json::Value>| {
            let mut f = ToolCallUpdateFields::new();
            f.title = title.map(str::to_owned);
            f.status = status;
            if has_term {
                f.content = Some(vec![ToolCallContent::Terminal(Terminal::new(TerminalId::new(tc)))]);
            }
            let mut u = ToolCallUpdate::new(ToolCallId::new(tc), f);
            u.meta = meta.and_then(|v| v.as_object().cloned());
            SessionNotification::new(sid.clone(), SessionUpdate::ToolCallUpdate(u))
        };

        // 1. ACP v2 foreground command: InProgress -> terminal_exit(0) -> Completed (with content:[Terminal])
        // MUST NOT create any background task!
        assert!(host.command_card(&make_upd("tc_fg", Some("ls"), Some(ToolCallStatus::InProgress), true, None)).await.is_none());
        assert!(host.command_card(&make_upd("tc_fg", None, None, false, Some(serde_json::json!({ "terminal_exit": { "terminal_id": "tc_fg", "exit_code": 0 } })))).await.is_none());
        assert!(host.command_card(&make_upd("tc_fg", None, Some(ToolCallStatus::Completed), true, None)).await.is_none());
        assert_eq!(host.sessions.read().await[0].tasks.len(), 0);
        assert!(host.terminals.lock().unwrap().is_empty());

        // 2. Genuine background handoff: Completed WITHOUT prior terminal_exit -> Background -> delayed terminal_exit -> Ended.
        assert!(host.command_card(&make_upd("tc_bg", Some("npm run dev"), Some(ToolCallStatus::InProgress), true, None)).await.is_none());
        let bg_note = host.command_card(&make_upd("tc_bg", None, Some(ToolCallStatus::Completed), true, None)).await;
        assert!(bg_note.is_some(), "Completed without terminal_exit must mark background");
        assert_eq!(host.sessions.read().await[0].commands_working(), 1);
        let end_note = host.command_card(&make_upd("tc_bg", None, None, false, Some(serde_json::json!({ "terminal_exit": { "terminal_id": "tc_bg", "exit_code": null } })))).await;
        assert!(end_note.is_some(), "Delayed terminal_exit must end background task");
        assert_eq!(host.sessions.read().await[0].commands_working(), 0);
        assert_eq!(host.sessions.read().await[0].tasks[0].state, "completed");

        // 3. Lock-in #1: Standalone `_meta.terminal_exit` with an EMPTY `self.terminals` map (post-reconnect)
        // MUST still transition an existing running TaskEntry to ended!
        host.terminals.lock().unwrap().clear();
        host.sessions.write().await[0].tasks.push(wire::TaskEntry {
            id: "tc_reconn".into(),
            owner: "c1".into(),
            tool_call_id: Some("tc_reconn".into()),
            name: "sleep 60".into(),
            kind: String::new(),
            state: "running".into(),
            summary: None,
            output_path: None,
            exit_code: None,
            started_at: String::new(),
            started_ms: 0.0,
            ended_ms: None,
            unfollowed: false,
            unseen: false,
            dismissed: false,
        });
        assert_eq!(host.sessions.read().await[0].commands_working(), 1);
        let reconn_end = host.command_card(&make_upd("tc_reconn", None, None, false, Some(serde_json::json!({ "terminal_exit": { "terminal_id": "tc_reconn", "exit_code": 0 } })))).await;
        assert!(reconn_end.is_some(), "Standalone terminal_exit with empty terminals map must end running TaskEntry");
        assert_eq!(host.sessions.read().await[0].commands_working(), 0);
        let ended = host.sessions.read().await[0].tasks.iter().find(|t| t.id == "tc_reconn").unwrap().clone();
        assert_eq!(ended.state, "completed");
        assert_eq!(ended.exit_code, Some(0));

        // 4. Failed status on a listed background card transitions it to failed (never stuck spinning).
        assert!(host.command_card(&make_upd("tc_fail", Some("serve"), Some(ToolCallStatus::InProgress), true, None)).await.is_none());
        let notes = host.left_running(&sid).await;
        assert_eq!(notes.len(), 1);
        assert_eq!(host.sessions.read().await[0].commands_working(), 1);
        let fail_note = host.command_card(&make_upd("tc_fail", None, Some(ToolCallStatus::Failed), true, None)).await;
        assert!(fail_note.is_some());
        assert_eq!(host.sessions.read().await[0].commands_working(), 0);
        assert_eq!(host.sessions.read().await[0].tasks.iter().find(|t| t.id == "tc_fail").unwrap().state, "failed");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn claudes_and_codexs_steering_take_attachments_our_harness_tells_words() {
        assert!(steer_takes_attachments(wire::AgentKind::of("claude")));
        assert!(steer_takes_attachments(wire::AgentKind::of("codex")));
        assert!(!steer_takes_attachments(wire::AgentKind::of("harness")));
    }

    /// Codex's own "in use by another client" in the page's words (step 6: its entry's), any other error as it is.
    #[test]
    fn codexs_in_use_error_says_live_in_another_codex_app() {
        let codex = crate::agent::by_id("codex");
        assert!(codex.is_some_and(|d| d.in_use.is_some()));
        let live = crate::machine::open_elsewhere_note("another Codex app");
        assert_eq!(in_use_elsewhere(codex, "thread_active_writer: held".into()), live);
        assert_eq!(in_use_elsewhere(codex, "thread in use by another Codex client".into()), live);
        assert_eq!(in_use_elsewhere(codex, "no such thread".into()), "no such thread");
    }

    /// Audit E29: Codex's words are read only on a Codex chat's error. Another agent's error holding them (every
    /// agent whose entry declares no words of its own, and a chat with no entry) is shown as it is.
    #[test]
    fn another_agents_error_with_codexs_words_is_shown_as_it_is() {
        let others: Vec<_> = crate::agent::AGENTS.iter().copied().filter(|d| d.in_use.is_none()).collect();
        assert!(!others.is_empty());
        for e in ["thread_active_writer: held", "thread in use by another Codex client"] {
            for d in &others {
                assert_eq!(in_use_elsewhere(Some(*d), e.into()), e, "{}", d.id);
            }
            assert_eq!(in_use_elsewhere(None, e.into()), e);
        }
    }
}

#[cfg(test)]
mod idle_tests {
    use super::*;

    fn chat(state: &str) -> SessionEntry {
        serde_json::from_value(serde_json::json!({"session_id": "c1", "agent": "claude", "kind": "claude",
            "folder": {"path": "/f", "name": "f", "display": "/f", "branch": null}, "title": null, "state": state, "updated_at": ""})).unwrap()
    }

    /// A chat is idle only with no turn, no question waiting on the person, no sub-agent and no background
    /// command still working.
    #[test]
    fn a_chat_is_busy_with_a_turn_a_question_an_agent_or_a_command() {
        assert!(!entry_busy(&chat("idle")));
        assert!(!entry_busy(&chat("done")));
        for st in ["working", "waiting_on_you", "starting"] {
            assert!(entry_busy(&chat(st)), "{st}");
        }
        let mut e = chat("idle");
        e.subagents.push(serde_json::from_value(serde_json::json!({"session_id": "c1-a", "title": "a", "state": "running", "started_at": ""})).unwrap());
        assert!(entry_busy(&e));
        e.subagents[0].state = "idle".into();
        assert!(!entry_busy(&e));
        e.tasks.push(serde_json::from_value(serde_json::json!({"id": "t", "owner": "c1", "name": "npm run dev", "state": "running", "started_at": ""})).unwrap());
        assert!(entry_busy(&e));
        e.tasks[0].state = "completed".into();
        assert!(!entry_busy(&e));
        // Keep running is kept with the chat and read back.
        e.keep_running = true;
        let back: SessionEntry = serde_json::from_value(serde_json::to_value(&e).unwrap()).unwrap();
        assert!(back.keep_running);
        assert!(serde_json::to_value(chat("idle")).unwrap().get("keep_running").is_none());
    }

    #[test]
    fn a_command_card_is_live_until_it_ends() {
        use agent_client_protocol_schema::v1::ToolCallStatus;
        assert!(live_card(Some(ToolCallStatus::InProgress)));
        assert!(live_card(None));
        assert!(!live_card(Some(ToolCallStatus::Completed)));
        assert!(!live_card(Some(ToolCallStatus::Failed)));
    }
}

#[cfg(test)]
mod recent_tests {
    use super::recent_matches;

    #[test]
    fn recent_search_matches_title_folder_and_agent() {
        let r = wire::RecentRow {
            id: "x".into(), kind: wire::AgentKind::of("codex"), source: "codex".into(), title: "Fix the flaky retry test".into(),
            folder: wire::Folder { path: "/home/alice/work/apps/workspace".into(), name: "workspace".into(), display: "~/work/apps/workspace".into(), branch: None },
            updated_at: String::new(), entry: None, resumable: true, note: None, open_elsewhere: false, terminal_run: None,
        };
        assert!(recent_matches(&r, ""));
        assert!(recent_matches(&r, "flaky"));
        assert!(recent_matches(&r, "RETRY apps"));
        assert!(recent_matches(&r, "home/alice"));
        assert!(recent_matches(&r, "codex"));
        assert!(!recent_matches(&r, "flaky claude"));
        assert!(!recent_matches(&r, "pioneer-chat"));
    }
}

/// The first wait before a failed memory send is tried again, doubled each time.
fn retry_base() -> u64 {
    std::env::var("PIONEER_CHAT_MEMORY_RETRY_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(30)
}

#[cfg(test)]
mod start_backoff_tests {
    /// A start that failed is tried again by nothing of its own sooner than 2 s, then 4, 8 … at most
    /// 5 minutes; the reason it gives is the adapter's own words.
    #[test]
    fn a_failed_start_waits_longer_each_time_and_says_why() {
        let s: Vec<u64> = (1..=10).map(|n| super::start_backoff(n).as_secs()).collect();
        assert_eq!(s, vec![2, 4, 8, 16, 32, 64, 128, 256, 300, 300]);
        let codex = "Internal error: {\n  \"details\": \"no rollout found for thread id 01a1e763\"\n}";
        assert_eq!(super::error_words(codex), "no rollout found for thread id 01a1e763");
        assert_eq!(super::error_words("Live in Codex — Start here once it lets go"), "Live in Codex — Start here once it lets go");
    }

    /// A chat whose agent says its session does not exist is not retried by the Gateway on its own: at once
    /// when the agent answers ACP's resource-not-found, else once it refused the reopen with the same words
    /// three times in a row. A failure that is not the agent's answer to the reopen never counts.
    #[test]
    fn a_session_the_agent_says_does_not_exist_is_not_retried_on_its_own() {
        use super::{RESOURCE_NOT_FOUND, SAME_REFUSALS_GONE, session_gone, start_failed_next};
        assert!(session_gone(Some(RESOURCE_NOT_FOUND), 1));
        assert!(!session_gone(Some(-32603), SAME_REFUSALS_GONE - 1));
        assert!(session_gone(Some(-32603), SAME_REFUSALS_GONE));
        assert!(!session_gone(None, 99));

        // Not found, the first time.
        let f = start_failed_next(None, "Session not found", Some(RESOURCE_NOT_FOUND));
        assert!(f.gone && f.why.starts_with("Session not found") && f.why.contains("does not exist"));

        // The same words refused three times in a row (an internal error, as codex-acp sends).
        let mut last = None;
        for n in 1..=SAME_REFUSALS_GONE {
            let f = start_failed_next(last.as_ref(), "thread not loaded: 01a1", Some(-32603));
            assert_eq!(f.same, n);
            assert_eq!(f.gone, n == SAME_REFUSALS_GONE, "refusal {n}");
            last = Some(f);
        }
        // Other words start the count again.
        let f = start_failed_next(None, "a", Some(-32603));
        let f = start_failed_next(Some(&f), "a", Some(-32603));
        let f = start_failed_next(Some(&f), "b", Some(-32603));
        assert!(f.same == 1 && !f.gone);
        // An agent that could not be started (not its answer to the reopen) is never "does not exist".
        let mut last = None;
        for _ in 0..10 {
            last = Some(start_failed_next(last.as_ref(), "Codex can't start: not installed", None));
        }
        let f = last.unwrap();
        assert!(!f.gone && f.same == 0 && f.tries == 10);
    }
}

#[cfg(test)]
mod host_exec_tests {
    use super::*;

    fn test_host_state(tag: &str) -> (Arc<HostState>, PathBuf) {
        let base = std::env::temp_dir().join(format!(
            "pioneer-host-exec-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let state_dir = base.join("state");
        let page_dir = base.join("page");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&page_dir).unwrap();
        let cfg = HostConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir,
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir,
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: Some("test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::none(),
        };
        (HostState::new(&cfg), base)
    }

    /// `route_permission_answer` moves the answer strictly to the single owning
    /// session and NEVER broadcasts `_meta[BREAK_GLASS_SECRET_META]` to unrelated sessions (and strips +
    /// zeroizes it if an answer arrives for an unowned/stale gate).
    #[tokio::test]
    async fn permission_answer_routing_never_leaks_host_auth_to_non_owning_sessions() {
        use agent_client_protocol_schema::v1::{
            PermissionOption, PermissionOptionKind, RequestPermissionOutcome, RequestPermissionRequest,
            RequestPermissionResponse, SelectedPermissionOutcome, ToolCallId, ToolCallUpdate, ToolCallUpdateFields,
        };
        let (state, base) = test_host_state("route-secret");
        let owner_sid = SessionId::new("sess-owner");
        let other_sid = SessionId::new("sess-other");
        let (owner_conn, mut owner_rx) = crate::agents::AgentConnection::test_channel(owner_sid.clone());
        let (other_conn, mut other_rx) = crate::agents::AgentConnection::test_channel(other_sid.clone());
        {
            let mut conns = state.connections.write().await;
            conns.insert(owner_sid.clone(), owner_conn);
            conns.insert(other_sid.clone(), other_conn);
        }

        // Register an open gate owned strictly by `sess-owner`.
        let tc = ToolCallUpdate::new(ToolCallId::new("tc-1"), ToolCallUpdateFields::new());
        let gate_req = RequestPermissionRequest::new(
            owner_sid.clone(),
            tc,
            vec![PermissionOption::new(wire::perms::BREAK_GLASS_ID, "Approve", PermissionOptionKind::AllowOnce)],
        );
        state.open_gates.lock().unwrap().push(("gate-42".into(), gate_req));

        let mut meta = serde_json::Map::new();
        meta.insert(wire::perms::BREAK_GLASS_SECRET_META.into(), serde_json::Value::String("super-secret-pw".into()));
        let resp = RequestPermissionResponse::new(RequestPermissionOutcome::Selected(
            SelectedPermissionOutcome::new(wire::perms::BREAK_GLASS_ID),
        ))
        .meta(meta);

        state.route_permission_answer(RequestId::Str("gate-42".into()), resp, true).await;

        // Owner receives the exact answer; unrelated session receives ZERO messages!
        let got = owner_rx.try_recv().expect("owning session must receive PermissionAnswer");
        assert!(matches!(got, PageToHost::PermissionAnswer { id: RequestId::Str(ref s), .. } if s == "gate-42"));
        assert!(other_rx.try_recv().is_err(), "non-owning session must NEVER receive another session's PermissionAnswer");

        // Stale / unowned gate with secret: secret MUST be stripped before any fallback broadcast!
        let mut stale_meta = serde_json::Map::new();
        stale_meta.insert(wire::perms::BREAK_GLASS_SECRET_META.into(), serde_json::Value::String("stale-secret".into()));
        let stale_resp = RequestPermissionResponse::new(RequestPermissionOutcome::Selected(
            SelectedPermissionOutcome::new("allow_once"),
        ))
        .meta(stale_meta);
        state.route_permission_answer(RequestId::Str("gate-unknown".into()), stale_resp, true).await;

        for (lbl, rx) in [("owner", &mut owner_rx), ("other", &mut other_rx)] {
            if let Ok(PageToHost::PermissionAnswer { response, .. }) = rx.try_recv() {
                assert!(
                    response.meta.as_ref().and_then(|m| m.get(wire::perms::BREAK_GLASS_SECRET_META)).is_none(),
                    "{lbl} must NEVER receive BREAK_GLASS_SECRET_META on fallback broadcast"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// `cancel_host_exec_gates` immediately wakes pending `request_host_exec_approval`,
    /// clears `open_gates`, leaves other sessions untouched, and `finish_host_exec` emits `ToolCallUpdate`.
    #[tokio::test]
    async fn cancel_host_exec_gates_immediately_wakes_pending_approval_and_settles_card() {
        let (state, base) = test_host_state("cancel-host-exec");
        let mut page_rx = state.to_page.subscribe();
        let sid_a = SessionId::new("chat-a");
        let sid_b = SessionId::new("chat-b");

        let state_a = state.clone();
        let sid_a_c = sid_a.clone();
        let h_a = tokio::spawn(async move {
            state_a.request_host_exec_approval(&sid_a_c, "sudo --version", Some("/tmp/proj"), "test cancel").await
        });
        let state_b = state.clone();
        let sid_b_c = sid_b.clone();
        let h_b = tokio::spawn(async move {
            state_b.request_host_exec_approval(&sid_b_c, "sudo id", Some("/tmp/other"), "other session").await
        });

        // Wait briefly for both gates to register.
        for _ in 0..50 {
            if state.host_exec_gates.lock().unwrap().len() == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(state.host_exec_gates.lock().unwrap().len(), 2);

        // Cancel only chat-a (`Esc Esc`).
        state.cancel_host_exec_gates(&sid_a);

        // chat-a wakes immediately (< 1s) with approved=false, cancelled=true!
        let dec_a = tokio::time::timeout(std::time::Duration::from_secs(1), h_a)
            .await
            .expect("cancel must wake request_host_exec_approval immediately")
            .unwrap();
        assert!(!dec_a.approved && dec_a.cancelled && dec_a.password.is_none());

        // chat-b's pending gate is still active and unaffected.
        assert_eq!(state.host_exec_gates.lock().unwrap().len(), 1);
        assert_eq!(state.open_gates.lock().unwrap().len(), 1);

        // Clean up chat-b via finish_host_exec + cancel and confirm ToolCallUpdate was emitted.
        state.finish_host_exec(&sid_a, &dec_a.tool_call_id, true, "Host command exited 0\nSudo version 1.9");
        state.cancel_host_exec_gates(&sid_b);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), h_b).await;

        let mut saw_completed_update = false;
        while let Ok(msg) = page_rx.try_recv() {
            if let HostToPage::SessionUpdate(n) = msg {
                if let agent_client_protocol_schema::v1::SessionUpdate::ToolCallUpdate(u) = n.update {
                    if u.tool_call_id.0.as_ref() == dec_a.tool_call_id
                        && u.fields.status == Some(agent_client_protocol_schema::v1::ToolCallStatus::Completed)
                    {
                        saw_completed_update = true;
                    }
                }
            }
        }
        assert!(saw_completed_update, "finish_host_exec must emit Completed ToolCallUpdate for the UI card");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Lock-in #2: `request_host_exec_approval` stamps `agentChatRequestedAtMs`, and when it times out
    /// it clears `host_exec_gates` + `open_gates` and emits `HostToPage::Answered` so no dead `0:00 left`
    /// card can ever linger in the inline thread or Global Approval Tray.
    #[tokio::test]
    async fn host_exec_timeout_stamps_requested_at_and_broadcasts_answered() {
        let (state, base) = test_host_state("timeout-host-exec");
        let mut page_rx = state.to_page.subscribe();
        let sid = SessionId::new("chat-timeout");

        let dec = state
            .request_host_exec_approval_with_timeout(
                &sid,
                "systemctl status pioneer-hub",
                Some("/tmp/proj"),
                "timeout cleanup proof",
                std::time::Duration::from_millis(25),
            )
            .await;

        assert!(!dec.approved && dec.cancelled && dec.password.is_none());
        assert!(state.host_exec_gates.lock().unwrap().is_empty());
        assert!(state.open_gates.lock().unwrap().is_empty());

        let mut saw_requested_at = false;
        let mut saw_answered = false;
        while let Ok(msg) = page_rx.try_recv() {
            match msg {
                HostToPage::RequestPermission { request, .. } => {
                    if wire::perms::requested_at_ms(request.meta.as_ref()).is_some_and(|ms| ms > 1_700_000_000_000) {
                        saw_requested_at = true;
                    }
                }
                HostToPage::Answered(a) if a.session_id == "chat-timeout" && a.tool_call_id == dec.tool_call_id => {
                    saw_answered = true;
                }
                _ => {}
            }
        }
        assert!(saw_requested_at, "RequestPermission must carry Gateway-stamped agentChatRequestedAtMs");
        assert!(saw_answered, "host_exec timeout must broadcast HostToPage::Answered so tray never leaves a ghost card");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn dropped_host_exec_approval_future_cleans_gates_broadcasts_answered_and_restores_working() {
        let (state, base) = test_host_state("drop-host-exec");
        let mut page_rx = state.to_page.subscribe();
        let sid = SessionId::new("chat-drop");
        let entry: SessionEntry = serde_json::from_value(serde_json::json!({
            "session_id": "chat-drop",
            "agent": "codex",
            "kind": "standin",
            "folder": { "path": "/tmp/proj", "name": "proj", "display": "/tmp/proj", "branch": null },
            "title": "Drop test",
            "state": "working",
            "updated_at": ""
        }))
        .unwrap();
        state.sessions.write().await.push(entry);
        state.running.lock().unwrap().insert("chat-drop".into());

        let st = state.clone();
        let sid_c = sid.clone();
        let task = tokio::spawn(async move {
            st.request_host_exec_approval_with_timeout(
                &sid_c,
                "sudo systemctl status sshd",
                Some("/tmp/proj"),
                "disconnect test",
                std::time::Duration::from_secs(60),
            )
            .await
        });

        for _ in 0..80 {
            if state.host_exec_gates.lock().unwrap().len() == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(state.host_exec_gates.lock().unwrap().len(), 1);
        assert_eq!(state.open_gates.lock().unwrap().len(), 1);

        // Wait briefly for WaitingOnYou transition before aborting.
        for _ in 0..50 {
            let cur = state.sessions.read().await.iter().find(|s| s.session_id == sid).map(|s| s.state);
            if cur == Some(SessionState::WaitingOnYou) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            state.sessions.read().await.iter().find(|s| s.session_id == sid).map(|s| s.state),
            Some(SessionState::WaitingOnYou),
            "opening a host_exec gate must transition session state to WaitingOnYou"
        );

        // Drop the awaiting future mid-approval (simulating Axum/Hyper dropping mcp_post on disconnect).
        task.abort();
        let _ = task.await;

        assert!(state.host_exec_gates.lock().unwrap().is_empty(), "Drop guard must clear host_exec_gates");
        assert!(state.open_gates.lock().unwrap().is_empty(), "Drop guard must clear open_gates");
        assert_eq!(
            state.sessions.read().await.iter().find(|s| s.session_id == sid).map(|s| s.state),
            Some(SessionState::Working),
            "Drop guard must restore SessionState::Working when turn is still running and no other gates remain"
        );

        let mut saw_answered = false;
        let mut saw_failed_disconnect = false;
        while let Ok(msg) = page_rx.try_recv() {
            match msg {
                HostToPage::Answered(a) if a.session_id == "chat-drop" && a.option_id == "reject_once" => {
                    saw_answered = true;
                }
                HostToPage::SessionUpdate(n) if n.session_id == sid => {
                    if let agent_client_protocol_schema::v1::SessionUpdate::ToolCallUpdate(u) = n.update {
                        if u.fields.status == Some(agent_client_protocol_schema::v1::ToolCallStatus::Failed)
                            && u.fields
                                .raw_output
                                .as_ref()
                                .and_then(|v| v.get("hostOutput"))
                                .and_then(|v| v.as_str())
                                .is_some_and(|s| s.contains("caller disconnected"))
                        {
                            saw_failed_disconnect = true;
                        }
                    }
                }
                _ => {}
            }
        }
        assert!(saw_answered, "Drop guard must broadcast HostToPage::Answered(reject_once)");
        assert!(saw_failed_disconnect, "Drop guard must settle card with disconnect reason");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn answer_host_exec_gate_refuses_late_allow_after_deadline_and_handles_dropped_receiver() {
        let (state, base) = test_host_state("hard-expiry");
        let mut page_rx = state.to_page.subscribe();
        let sid = SessionId::new("chat-expiry");

        // 1. Insert a gate whose deadline is already in the past; attempt late BREAK_GLASS_ID Allow with password.
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let gate_id = "host-exec-late-1".to_owned();
        let tc = agent_client_protocol_schema::v1::ToolCallUpdate::new(
            agent_client_protocol_schema::v1::ToolCallId::new(gate_id.clone()),
            agent_client_protocol_schema::v1::ToolCallUpdateFields::new(),
        );
        let dummy_req = agent_client_protocol_schema::v1::RequestPermissionRequest::new(sid.clone(), tc, vec![]);
        state.host_exec_gates.lock().unwrap().insert(
            gate_id.clone(),
            HostExecGate {
                session_id: sid.clone(),
                tool_call_id: gate_id.clone(),
                deadline: std::time::Instant::now() - std::time::Duration::from_millis(5),
                tx,
            },
        );
        state.open_gates.lock().unwrap().push((gate_id.clone(), dummy_req.clone()));

        let mut resp = agent_client_protocol_schema::v1::RequestPermissionResponse::new(
            agent_client_protocol_schema::v1::RequestPermissionOutcome::Selected(
                agent_client_protocol_schema::v1::SelectedPermissionOutcome::new(wire::perms::BREAK_GLASS_ID),
            ),
        );
        let mut meta = serde_json::Map::new();
        meta.insert(wire::perms::BREAK_GLASS_SECRET_META.into(), serde_json::Value::from("LateSecret1234"));
        resp.meta = Some(meta);

        assert!(state.answer_host_exec_gate(&RequestId::Str(gate_id.clone()), &mut resp, true));
        assert!(
            resp.meta.as_ref().and_then(|m| m.get(wire::perms::BREAK_GLASS_SECRET_META)).is_none(),
            "late approval must strip host auth secret from response._meta"
        );
        assert!(state.host_exec_gates.lock().unwrap().is_empty());
        assert!(state.open_gates.lock().unwrap().is_empty());

        let dec = rx.try_recv().expect("gate sender must deliver TimedOut decision");
        assert!(!dec.approved && dec.cancelled && dec.timed_out && dec.outcome == HostExecOutcome::TimedOut);
        assert!(dec.password.is_none(), "expired gate must NEVER forward password");

        let mut saw_pioneer_bg = false;
        let mut saw_timeout_finish = false;
        while let Ok(msg) = page_rx.try_recv() {
            match msg {
                HostToPage::PioneerAnswered(p) if p.tool_call_id == gate_id => saw_pioneer_bg = true,
                HostToPage::SessionUpdate(n) => {
                    if let agent_client_protocol_schema::v1::SessionUpdate::ToolCallUpdate(u) = n.update {
                        if u.tool_call_id.0.as_ref() == gate_id
                            && u.fields.status == Some(agent_client_protocol_schema::v1::ToolCallStatus::Failed)
                            && u.fields.raw_output.as_ref().and_then(|v| v.get("hostOutput")).and_then(|v| v.as_str())
                                == Some("Approval timed out")
                        {
                            saw_timeout_finish = true;
                        }
                    }
                }
                _ => {}
            }
        }
        assert!(!saw_pioneer_bg, "expired gate must NEVER broadcast optimistic PioneerAnswered(BreakGlass)");
        assert!(saw_timeout_finish, "expired gate must settle card with Approval timed out");

        // 2. When receiver was already dropped before answer arrives, answer_host_exec_gate must NOT
        //    broadcast optimistic PioneerAnswered(BreakGlass) and must settle card cleanly as Failed.
        let (tx2, rx2) = tokio::sync::oneshot::channel();
        drop(rx2);
        let gate_id2 = "host-exec-dropped-rx".to_owned();
        state.host_exec_gates.lock().unwrap().insert(
            gate_id2.clone(),
            HostExecGate {
                session_id: sid.clone(),
                tool_call_id: gate_id2.clone(),
                deadline: std::time::Instant::now() + std::time::Duration::from_secs(60),
                tx: tx2,
            },
        );
        state.open_gates.lock().unwrap().push((gate_id2.clone(), dummy_req));

        let mut resp2 = agent_client_protocol_schema::v1::RequestPermissionResponse::new(
            agent_client_protocol_schema::v1::RequestPermissionOutcome::Selected(
                agent_client_protocol_schema::v1::SelectedPermissionOutcome::new(wire::perms::BREAK_GLASS_ID),
            ),
        );
        let mut meta2 = serde_json::Map::new();
        meta2.insert(wire::perms::BREAK_GLASS_SECRET_META.into(), serde_json::Value::from("DroppedRxSecret"));
        resp2.meta = Some(meta2);

        assert!(state.answer_host_exec_gate(&RequestId::Str(gate_id2.clone()), &mut resp2, true));
        let mut saw_bg2 = false;
        let mut saw_failed2 = false;
        while let Ok(msg) = page_rx.try_recv() {
            match msg {
                HostToPage::PioneerAnswered(p) if p.tool_call_id == gate_id2 => saw_bg2 = true,
                HostToPage::SessionUpdate(n) => {
                    if let agent_client_protocol_schema::v1::SessionUpdate::ToolCallUpdate(u) = n.update {
                        if u.tool_call_id.0.as_ref() == gate_id2
                            && u.fields.status == Some(agent_client_protocol_schema::v1::ToolCallStatus::Failed)
                        {
                            saw_failed2 = true;
                        }
                    }
                }
                _ => {}
            }
        }
        assert!(!saw_bg2, "dropped receiver must NEVER emit optimistic PioneerAnswered(BreakGlass)");
        assert!(saw_failed2, "dropped receiver must settle card as Failed");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn host_exec_decision_drop_and_zeroize_in_place_scrub_password_bytes() {
        assert!(std::mem::needs_drop::<HostExecDecision>());
        let mut s = String::from("SuperSecretPassword42!");
        let orig_len = s.len();
        crate::policy::break_glass::zeroize_string_in_place(&mut s);
        assert!(s.is_empty());
        // Verify backing spare capacity bytes were actually overwritten with 0s.
        let bytes = s.into_bytes();
        assert!(bytes.capacity() >= orig_len);
        let ptr = bytes.as_ptr();
        for i in 0..orig_len {
            // SAFETY: `zeroize_string_in_place` wrote 0 into every byte `0..orig_len` of `bytes`'s live buffer.
            assert_eq!(unsafe { *ptr.add(i) }, 0u8);
        }

        // Constructing and dropping `HostExecDecision` with a password exercises `Drop` cleanly.
        let dec = HostExecDecision {
            approved: true,
            cancelled: false,
            timed_out: false,
            outcome: HostExecOutcome::Approved,
            password: Some("AnotherSecret99".into()),
            tool_call_id: "tc-zero".into(),
        };
        drop(dec);
    }

    #[tokio::test]
    async fn zombie_gate_cleanup_clears_open_and_host_exec_gates_on_turn_finished_shutdown_and_agent_ended() {
        let (state, base) = test_host_state("zombie-gates");
        let mut page_rx = state.to_page.subscribe();

        let mk_acp_req = |sid: &SessionId, tcid: &str| {
            let tc = agent_client_protocol_schema::v1::ToolCallUpdate::new(
                agent_client_protocol_schema::v1::ToolCallId::new(tcid.to_owned()),
                agent_client_protocol_schema::v1::ToolCallUpdateFields::new(),
            );
            agent_client_protocol_schema::v1::RequestPermissionRequest::new(sid.clone(), tc, vec![])
        };

        // Case 1: `turn_finished` clears both host_exec_gates and ACP open_gates for the session, leaving other sessions intact.
        let sid1 = SessionId::new("sess-tf");
        let sid_keep = SessionId::new("sess-keep");
        let (tx1, mut rx1) = tokio::sync::oneshot::channel();
        state.host_exec_gates.lock().unwrap().insert(
            "he-tf".into(),
            HostExecGate {
                session_id: sid1.clone(),
                tool_call_id: "he-tf".into(),
                deadline: std::time::Instant::now() + std::time::Duration::from_secs(60),
                tx: tx1,
            },
        );
        state.open_gates.lock().unwrap().push(("he-tf".into(), mk_acp_req(&sid1, "he-tf")));
        state.open_gates.lock().unwrap().push(("acp-tf".into(), mk_acp_req(&sid1, "acp-tf")));
        state.open_gates.lock().unwrap().push(("acp-keep".into(), mk_acp_req(&sid_keep, "acp-keep")));

        state.turn_finished(&sid1, Ok(agent_client_protocol_schema::v1::StopReason::EndTurn)).await;
        assert!(rx1.try_recv().is_ok_and(|d| d.outcome == HostExecOutcome::Cancelled));
        assert!(state.host_exec_gates.lock().unwrap().is_empty());
        assert_eq!(state.open_gates.lock().unwrap().len(), 1);
        assert_eq!(state.open_gates.lock().unwrap()[0].0, "acp-keep");

        let mut answered_tf = Vec::new();
        while let Ok(msg) = page_rx.try_recv() {
            if let HostToPage::Answered(a) = msg {
                if a.session_id == "sess-tf" {
                    answered_tf.push(a.tool_call_id);
                }
            }
        }
        assert!(answered_tf.contains(&"he-tf".to_owned()) && answered_tf.contains(&"acp-tf".to_owned()));

        // Case 2: `shutdown_inner` clears both host_exec_gates and ACP open_gates and emits Answered.
        let sid2 = SessionId::new("sess-sd");
        let (tx2, mut rx2) = tokio::sync::oneshot::channel();
        state.host_exec_gates.lock().unwrap().insert(
            "he-sd".into(),
            HostExecGate {
                session_id: sid2.clone(),
                tool_call_id: "he-sd".into(),
                deadline: std::time::Instant::now() + std::time::Duration::from_secs(60),
                tx: tx2,
            },
        );
        state.open_gates.lock().unwrap().push(("he-sd".into(), mk_acp_req(&sid2, "he-sd")));
        state.open_gates.lock().unwrap().push(("acp-sd".into(), mk_acp_req(&sid2, "acp-sd")));

        state.shutdown_inner(&sid2).await;
        assert!(rx2.try_recv().is_ok_and(|d| d.outcome == HostExecOutcome::Cancelled));
        assert!(state.host_exec_gates.lock().unwrap().is_empty());
        assert_eq!(state.open_gates.lock().unwrap().len(), 1);

        let mut answered_sd = Vec::new();
        while let Ok(msg) = page_rx.try_recv() {
            if let HostToPage::Answered(a) = msg {
                if a.session_id == "sess-sd" {
                    answered_sd.push(a.tool_call_id);
                }
            }
        }
        assert!(answered_sd.contains(&"he-sd".to_owned()) && answered_sd.contains(&"acp-sd".to_owned()));

        // Case 3: `agent_ended` clears open_gates and emits Answered for removed ACP gates.
        let sid3 = SessionId::new("sess-ae");
        let (conn3, _rx3) = crate::agents::AgentConnection::test_channel(sid3.clone());
        let opening3 = conn3.opening;
        state.connections.write().await.insert(sid3.clone(), conn3);
        state.open_gates.lock().unwrap().push(("acp-ae".into(), mk_acp_req(&sid3, "acp-ae")));

        state.agent_ended(&sid3, opening3).await;
        assert_eq!(state.open_gates.lock().unwrap().len(), 1);
        let mut saw_ae = false;
        while let Ok(msg) = page_rx.try_recv() {
            if let HostToPage::Answered(a) = msg {
                if a.session_id == "sess-ae" && a.tool_call_id == "acp-ae" {
                    saw_ae = true;
                }
            }
        }
        assert!(saw_ae, "agent_ended must broadcast HostToPage::Answered for cleared open_gates");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn host_exec_approval_stamps_deadline_and_transitions_waiting_on_you_to_working() {
        let (state, base) = test_host_state("waiting-on-you");
        let mut page_rx = state.to_page.subscribe();
        let sid = SessionId::new("chat-state");
        let entry: SessionEntry = serde_json::from_value(serde_json::json!({
            "session_id": "chat-state",
            "agent": "codex",
            "kind": "standin",
            "folder": { "path": "/tmp/proj", "name": "proj", "display": "/tmp/proj", "branch": null },
            "title": "State test",
            "state": "working",
            "updated_at": ""
        }))
        .unwrap();
        state.sessions.write().await.push(entry);
        state.running.lock().unwrap().insert("chat-state".into());

        let st = state.clone();
        let sid_c = sid.clone();
        let task = tokio::spawn(async move {
            st.request_host_exec_approval_with_timeout(
                &sid_c,
                "sudo -n true",
                Some("/tmp/proj"),
                "state check",
                std::time::Duration::from_secs(180),
            )
            .await
        });

        let mut gate_key = None;
        for _ in 0..80 {
            gate_key = state.host_exec_gates.lock().unwrap().keys().next().cloned();
            if gate_key.is_some()
                && state.sessions.read().await.iter().find(|s| s.session_id == sid).map(|s| s.state)
                    == Some(SessionState::WaitingOnYou)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let gate_key = gate_key.expect("gate registered");
        assert_eq!(
            state.sessions.read().await.iter().find(|s| s.session_id == sid).map(|s| s.state),
            Some(SessionState::WaitingOnYou)
        );

        // Verify RequestPermission carried authoritative requestedAtMs, timeoutSecs=180, and deadlineMs.
        let mut saw_full_meta = false;
        while let Ok(msg) = page_rx.try_recv() {
            if let HostToPage::RequestPermission { request, .. } = msg {
                let req_ms = wire::perms::requested_at_ms(request.meta.as_ref());
                let to_s = wire::perms::timeout_secs(request.meta.as_ref());
                let dl_ms = wire::perms::deadline_ms(request.meta.as_ref());
                if let (Some(r), Some(180), Some(d)) = (req_ms, to_s, dl_ms) {
                    if d == r + 180_000 {
                        saw_full_meta = true;
                    }
                }
            }
        }
        assert!(saw_full_meta, "RequestPermission must stamp agentChatRequestedAtMs, agentChatTimeoutSecs=180, and agentChatDeadlineMs");

        // Deny the gate -> session restores back to Working because turn is still running and no other gates remain.
        let mut deny_resp = agent_client_protocol_schema::v1::RequestPermissionResponse::new(
            agent_client_protocol_schema::v1::RequestPermissionOutcome::Selected(
                agent_client_protocol_schema::v1::SelectedPermissionOutcome::new("reject_once"),
            ),
        );
        assert!(state.answer_host_exec_gate(&RequestId::Str(gate_key), &mut deny_resp, true));
        let dec = task.await.unwrap();
        assert_eq!(dec.outcome, HostExecOutcome::Denied);
        assert_eq!(
            state.sessions.read().await.iter().find(|s| s.session_id == sid).map(|s| s.state),
            Some(SessionState::Working)
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn allowed_hosts_router_accepts_listed_host_and_rejects_unlisted_403() {
        // Tier 0 replacement for Playwright `allowedhosts` group (UI editing stays E2E in `allowedhostsedit`).
        let base = std::env::temp_dir().join(format!(
            "agent-chat-allowed-hosts-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let state_dir = base.join("state");
        let page_dir = base.join("page");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&page_dir).unwrap();
        std::fs::write(page_dir.join("index.html"), "<html><body>ok</body></html>").unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let allowed_entry = format!("chat.allowed.test:{}", addr.port());
        let cfg = HostConfig {
            addr,
            allowed_hosts: vec![allowed_entry.clone()],
            config_home: base.clone(),
            allowed_hosts_override: true,
            page_dir: page_dir.clone(),
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir: state_dir.clone(),
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: Some("test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::default(),
        };
        let state = HostState::new(&cfg);
        let app = router(state, page_dir);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
        });

        let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        // Straight-in GET / on a listed Host returns 200 with zero Set-Cookie.
        let unauth = client
            .get(format!("http://{addr}/"))
            .header(header::HOST, &allowed_entry)
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status().as_u16(), 200);
        assert!(unauth.headers().get_all(header::SET_COOKIE).iter().next().is_none());

        // Same-origin POST /auth/ws-ticket on the listed Host mints a WS ticket with zero Set-Cookie.
        let allowed_origin = format!("https://{allowed_entry}");
        let ok = client
            .post(format!("http://{addr}/auth/ws-ticket"))
            .header(header::HOST, &allowed_entry)
            .header(header::ORIGIN, &allowed_origin)
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status().as_u16(), 200);
        assert!(ok.headers().get_all(header::SET_COOKIE).iter().next().is_none());
        let tj: serde_json::Value = serde_json::from_str(&ok.text().await.unwrap()).unwrap();
        assert_eq!(tj["ticket"].as_str().unwrap().len(), 64);

        let refused = client
            .get(format!("http://{addr}/"))
            .header(header::HOST, format!("evil.example.test:{}", addr.port()))
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status().as_u16(), 403, "unlisted Host must be rejected 403");

        handle.abort();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn settings_http_api_enforces_base_rev_stale_409_and_editor_only_403() {
        // Tier 0 replacement for Playwright `settingscalls` HTTP/SSE contract
        // (the 2 browser UI `div.settings-refused` checks are folded into `confirm_checks`).
        let base = std::env::temp_dir().join(format!(
            "agent-chat-settings-http-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let state_dir = base.join("state");
        let page_dir = base.join("page");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&page_dir).unwrap();
        std::fs::write(page_dir.join("index.html"), "<html><body>ok</body></html>").unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cfg = HostConfig {
            addr,
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir: page_dir.clone(),
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir: state_dir.clone(),
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: Some("test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::default(),
        };
        let state = HostState::new(&cfg);
        let key = state.guard.secret.clone();
        let app = router(state, page_dir);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
        });

        let client = reqwest::Client::new();
        let auth = format!("Bearer {key}");

        // 1. Unauthenticated GET /settings is 401; authenticated CLI GET /settings returns rev + settings map;
        // unauthenticated write is 401; foreign Origin write is 403.
        let unauth_get = client.get(format!("http://{addr}/settings")).send().await.unwrap();
        assert_eq!(unauth_get.status().as_u16(), 401, "unauthenticated GET /settings must be 401");
        let all_txt = client
            .get(format!("http://{addr}/settings"))
            .header(header::AUTHORIZATION, &auth)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let all: serde_json::Value = serde_json::from_str(&all_txt).unwrap();
        let rev0 = all["rev"].as_u64().expect("rev u64");
        assert!(all["settings"]["appearance.chat_px"].is_object());

        let unauth_put = client
            .put(format!("http://{addr}/settings/appearance.chat_px"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(serde_json::json!({ "value": 17.5, "base_rev": rev0 }).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(unauth_put.status().as_u16(), 401, "unauthenticated write must be 401");

        let foreign_put = client
            .put(format!("http://{addr}/settings/appearance.chat_px"))
            .header(header::AUTHORIZATION, &auth)
            .header(header::ORIGIN, "https://evil.example")
            .header(header::CONTENT_TYPE, "application/json")
            .body(serde_json::json!({ "value": 17.5, "base_rev": rev0 }).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(foreign_put.status().as_u16(), 403, "foreign Origin write must be 403");

        // 2. PUT with valid base_rev succeeds and bumps rev; stale base_rev returns 409 Conflict.
        let put1 = client
            .put(format!("http://{addr}/settings/appearance.chat_px"))
            .header(header::AUTHORIZATION, &auth)
            .header(header::CONTENT_TYPE, "application/json")
            .body(serde_json::json!({ "value": 17.5, "by": "menu", "base_rev": rev0 }).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(put1.status().as_u16(), 200);
        let body1: serde_json::Value = serde_json::from_str(&put1.text().await.unwrap()).unwrap();
        let rev1 = body1["rev"].as_u64().unwrap();
        assert_eq!(rev1, rev0 + 1);

        let stale = client
            .put(format!("http://{addr}/settings/appearance.chat_px"))
            .header(header::AUTHORIZATION, &auth)
            .header(header::CONTENT_TYPE, "application/json")
            .body(serde_json::json!({ "value": 19.0, "by": "menu", "base_rev": rev0 }).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(stale.status().as_u16(), 409, "stale base_rev must be refused 409");

        // 3. Protected editor-only settings refused 403 editor_only over HTTP.
        let gw_only = client
            .put(format!("http://{addr}/settings/gateway.allowed_hosts"))
            .header(header::AUTHORIZATION, &auth)
            .header(header::CONTENT_TYPE, "application/json")
            .body(serde_json::json!({ "value": ["evil.example"], "base_rev": rev1 }).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(gw_only.status().as_u16(), 403);
        let gw_body: serde_json::Value = serde_json::from_str(&gw_only.text().await.unwrap()).unwrap();
        assert_eq!(gw_body["error"], "editor_only");

        let ed_only = client
            .put(format!("http://{addr}/settings/models.dictation"))
            .header(header::AUTHORIZATION, &auth)
            .header(header::CONTENT_TYPE, "application/json")
            .body(serde_json::json!({ "value": { "kind": "nothing" }, "base_rev": rev1 }).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(ed_only.status().as_u16(), 403);
        let ed_body: serde_json::Value = serde_json::from_str(&ed_only.text().await.unwrap()).unwrap();
        assert_eq!(ed_body["error"], "editor_only");

        // 4. DELETE resets key to default and bumps rev.
        let del = client
            .delete(format!("http://{addr}/settings/appearance.chat_px"))
            .header(header::AUTHORIZATION, &auth)
            .header(header::CONTENT_TYPE, "application/json")
            .body(serde_json::json!({ "by": "menu", "base_rev": rev1 }).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(del.status().as_u16(), 200);

        handle.abort();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn devflags_parsing_and_empty_read_only_sources_wire_contract() {
        // Tier 0 replacement for Playwright `devflags` & `sourcesfromentries` wire invariants.
        let (none, unknown_only) = wire::DevFlags::parse_list("made-up-flag-xyz");
        assert!(none.is_empty(), "unknown flag must not turn anything on");
        assert_eq!(unknown_only, vec!["made-up-flag-xyz".to_owned()]);

        let (both, unk) = wire::DevFlags::parse_list_with(
            "mail-signed-by-its-mailbox,attach-while-steering,no-such-flag",
            &["attach-while-steering"],
        );
        assert!(both.on(wire::devflags::MAIL_SIGNED_BY_ITS_MAILBOX));
        assert!(both.on("attach-while-steering"));
        assert!(!both.on(wire::devflags::MIC_OPENED_TOO_LATE));
        assert_eq!(unk, vec!["no-such-flag".to_owned()]);

        // Empty read_only_sources (sources) and empty dev_flags are omitted from serialized host/registry.
        let reg = wire::Registry {
            agents: Vec::new(),
            recent_folders: Vec::new(),
            machine_folders: Vec::new(),
            homes: Vec::new(),
            dev_flags: wire::DevFlags::default(),
            prototype_catalog: Vec::new(),
            agents_checked: 0,
            sources: Vec::new(),
            read_only_sources: Vec::new(),
        };
        let v = serde_json::to_value(&reg).unwrap();
        assert!(v.get("read_only_sources").is_none(), "read_only_sources must be omitted: {v}");
        assert!(v.get("dev_flags").is_none(), "empty dev_flags must be omitted: {v}");
    }

    #[test]
    fn start_failed_clock_injected_backoff_bounds_30s_retries_and_marks_gone() {
        // Pure clock-injected test (Test Plan v5 Wave C): simulates a 30s rate-limit window and
        // 3-identical-refusal gone transition deterministically in <1ms with zero real sleep.
        let t0 = std::time::Instant::now();
        let mut now = t0;
        let mut cur: Option<StartFailed> = None;
        let mut attempts = 0u32;
        while now.duration_since(t0) < std::time::Duration::from_secs(30) {
            let allow = cur.as_ref().is_none_or(|f| !f.gone && now >= f.next);
            if allow {
                attempts += 1;
                cur = Some(start_failed_next_at(cur.as_ref(), "transient error", None, now));
            }
            now += std::time::Duration::from_secs(1);
        }
        // Tries at t=0 (+2s), t=2 (+4s), t=6 (+8s), t=14 (+16s -> t=30s): exactly 4 bounded tries in 30s.
        assert_eq!(attempts, 4, "30s window must bound retries to 4, got {attempts}");
        assert_eq!(start_backoff(10), std::time::Duration::from_secs(300), "backoff capped at 5 min");

        // Same agent refusal 3 times marks session gone (never auto-retried again).
        let f1 = start_failed_next_at(None, "no rollout found", Some(-32603), t0);
        assert!(!f1.gone);
        let f2 = start_failed_next_at(Some(&f1), "no rollout found", Some(-32603), t0 + std::time::Duration::from_secs(2));
        assert!(!f2.gone);
        let f3 = start_failed_next_at(Some(&f2), "no rollout found", Some(-32603), t0 + std::time::Duration::from_secs(6));
        assert!(f3.gone && f3.why.contains("does not exist"));

        // Resource-not-found (-32002) marks gone on the very first failure.
        let fnf = start_failed_next_at(None, "resource not found", Some(-32002), t0);
        assert!(fnf.gone);
    }

    #[test]
    fn scratch_timer_floors_fail_closed_for_prod_test_and_standalone() {
        // Lock-In #2 (Test Plan v5 Drop 4): strictly `Some("scratch")` gets 200ms / 2s test floors;
        // production, test, standalone (`None`), and arbitrary values fail closed to 2s / 10s.
        for inst in [Some("production"), Some("test"), None, Some("dev"), Some("")] {
            assert!(!is_scratch_instance(inst), "must not treat {inst:?} as scratch");
            assert_eq!(sessions_save_interval(inst), std::time::Duration::from_secs(2));
            assert_eq!(memory_sweep_min_secs(inst), 10);
        }
        assert!(is_scratch_instance(Some("scratch")));
        assert_eq!(sessions_save_interval(Some("scratch")), std::time::Duration::from_millis(200));
        assert_eq!(memory_sweep_min_secs(Some("scratch")), 2);
        for inst in [Some("production"), Some("test"), None] {
            assert_eq!(services_poll_interval(inst, false), std::time::Duration::from_secs(3));
            assert_eq!(services_poll_interval(inst, true), std::time::Duration::from_secs(1));
        }
        assert_eq!(services_poll_interval(Some("scratch"), false), std::time::Duration::from_secs(1));
        assert_eq!(services_poll_interval(Some("scratch"), true), std::time::Duration::from_secs(1));
    }
}

/// Context captured when the owner clicks `Save exception & restart chat` so the Gateway can send
/// a single loop-safe system continuation prompt once the sandboxed agent cleanly restarts
///
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestartContinueContext {
    pub path: String,
    pub access: wire::perms::DiskAccess,
    pub scope: wire::perms::GrantScope,
}

impl RestartContinueContext {
    pub fn prompt_text(&self) -> String {
        let access = match (self.access.read, self.access.write, self.access.exec) {
            (true, true, true) => "read, write & exec",
            (true, true, false) => "read & write",
            (true, false, true) => "read & exec",
            (true, false, false) => "read-only",
            (false, true, true) => "write & exec",
            (false, true, false) => "write",
            (false, false, true) => "exec",
            (false, false, false) => "none",
        };
        format!(
            "[Pioneer] Folder exception saved ({}, {}) and this chat has restarted under the updated OS sandbox. Please continue from your previous step.",
            self.path, access
        )
    }
}

#[cfg(test)]
mod restart_auto_continue_tests {
    use super::*;

    fn mk_host(tag: &str, flags: &[&str]) -> (Arc<HostState>, PathBuf) {
        let base = std::env::temp_dir().join(format!(
            "pioneer-restart-continue-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let state_dir = base.join("state");
        let page_dir = base.join("page");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&page_dir).unwrap();
        let cfg = HostConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir,
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir,
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: Some("test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::parse(flags.iter().copied()).0,
        };
        (HostState::new(&cfg), base)
    }

    fn mk_entry(sid: &str, folder: &str) -> SessionEntry {
        SessionEntry {
            session_id: SessionId::new(sid.to_owned()),
            agent: wire::AgentId("claude".into()),
            kind: wire::AgentKind::of("claude"),
            folder: wire::Folder { path: folder.into(), name: "proj".into(), display: "proj".into(), branch: None },
            title: None,
            state: wire::SessionState::Idle,
            updated_at: crate::now_rfc3339(),
            modes: None,
            subagents: Vec::new(),
            config_options: None,
            usage: None,
            commands: Vec::new(),
            commands_ref: None,
            options_ref: None,
            name: None,
            archived_at: None,
            elsewhere: None,
            steering: None,
            prompt_caps: None,
            parent: None,
            tasks: Vec::new(),
            agent_session: None,
            branches: Vec::new(),
            icon: None,
            keep_running: false,
            chosen: Default::default(),
            ran_in: None,
            held: None,
            runtime_posture: None,
        }
    }

    fn sample_ctx() -> RestartContinueContext {
        RestartContinueContext {
            path: "/tmp/shared-docs".into(),
            access: wire::perms::DiskAccess::READ_WRITE,
            scope: wire::perms::GrantScope::Project { folder: "/tmp/proj".into() },
        }
    }

    #[tokio::test]
    async fn flag_on_dispatches_single_system_prompt_for_standard_and_pio_ids_and_preserves_untitled() {
        let (state, base) = mk_host("flag-on", &[wire::devflags::PERM_SAVE_RESTART_AUTO_CONTINUE, wire::devflags::UNIFORM_MEMORY_CAPTURE]);
        let mut page_rx = state.to_page.subscribe();
        let ctx = sample_ctx();

        for raw_sid in ["sess-standard-1", "pio_11112222-3333-4444-5555-666677778888"] {
            let sid = SessionId::new(raw_sid.to_owned());
            state.sessions.write().await.push(mk_entry(raw_sid, "/tmp/proj"));
            let (conn, mut rx) = crate::agents::AgentConnection::test_channel(sid.clone());
            state.connections.write().await.insert(sid.clone(), conn);

            let epoch = state.bump_restart_epoch(raw_sid);
            let sent = state.maybe_dispatch_restart_continue(&sid, epoch, &ctx).await;
            assert!(sent, "flag ON must dispatch continuation prompt for {raw_sid}");

            // Agent receives exactly one prompt with the expected text.
            let msg = rx.try_recv().expect("agent must receive continuation Prompt");
            match msg {
                PageToHost::Prompt { id: RequestId::Str(id), request } => {
                    assert!(id.starts_with("host-sys-"), "internal system prompt id: {id}");
                    assert_eq!(request.session_id, sid);
                    let got = match request.prompt.first() {
                        Some(agent_client_protocol_schema::v1::ContentBlock::Text(t)) => t.text.as_str(),
                        other => panic!("expected text prompt block, got {other:?}"),
                    };
                    assert!(got.contains("[Pioneer] Folder exception saved (/tmp/shared-docs, read & write)"), "{got}");
                }
                other => panic!("expected PageToHost::Prompt, got {other:?}"),
            }
            assert!(rx.try_recv().is_err(), "must send AT MOST one continuation prompt");

            // Transcript persists `_meta.agentChatSystem` + real UTC timestamp (`Line.at`), and page receives SessionUpdate.
            let (lines, _, _) = state.transcripts.read_from_offset(raw_sid, 0).unwrap();
            assert_eq!(lines.len(), 1, "exactly 1 transcript line for {raw_sid}");
            assert!(lines[0].at.is_some(), "real UTC Line.at must be stamped for {raw_sid}");
            match lines[0].update.as_ref().map(|n| &n.update) {
                Some(agent_client_protocol_schema::v1::SessionUpdate::UserMessageChunk(chunk)) => {
                    let sys = chunk.meta.as_ref().and_then(|m| m.get("agentChatSystem"));
                    assert_eq!(sys.and_then(|v| v.get("kind")).and_then(|v| v.as_str()), Some("auto_continue"));
                    assert_eq!(sys.and_then(|v| v.get("origin")).and_then(|v| v.as_str()), Some("gateway"));
                }
                other => panic!("expected UserMessageChunk, got {other:?}"),
            }
            let broadcast = page_rx.try_recv().expect("page must receive SessionUpdate");
            assert!(matches!(broadcast, HostToPage::SessionUpdate(n) if n.session_id == sid));

            // Lock-In #2: untitled chat MUST remain untitled (never renamed to `[Pioneer] Folder exception saved...`).
            let entry = state.sessions.read().await.iter().find(|e| e.session_id == sid).cloned().unwrap();
            assert_eq!(entry.title, None, "untitled chat must not be titled from system continuation prompt");
            assert_eq!(entry.name, None);
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn flag_off_sends_zero_continuation_prompts() {
        let (state, base) = mk_host("flag-off", &[]);
        let sid = SessionId::new("sess-flag-off");
        state.sessions.write().await.push(mk_entry("sess-flag-off", "/tmp/proj"));
        let (conn, mut rx) = crate::agents::AgentConnection::test_channel(sid.clone());
        state.connections.write().await.insert(sid.clone(), conn);

        let epoch = state.bump_restart_epoch("sess-flag-off");
        assert!(!state.maybe_dispatch_restart_continue(&sid, epoch, &sample_ctx()).await);
        assert!(rx.try_recv().is_err(), "flag OFF must send zero prompts");
        assert!(!state.transcripts.exists("sess-flag-off"));
        let _ = std::fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn external_shutdown_user_queue_running_and_ineligible_states_abort_cleanly() {
        let (state, base) = mk_host("guards", &[wire::devflags::PERM_SAVE_RESTART_AUTO_CONTINUE]);
        let sid = SessionId::new("sess-guards");
        state.sessions.write().await.push(mk_entry("sess-guards", "/tmp/proj"));
        let (conn, mut rx) = crate::agents::AgentConnection::test_channel(sid.clone());
        state.connections.write().await.insert(sid.clone(), conn);
        let ctx = sample_ctx();

        // 1. External manual shutdown bumps restart_epoch and cancels continuation.
        let epoch1 = state.bump_restart_epoch("sess-guards");
        state.shutdown(&sid).await;
        // Even if reconnected afterward, stale epoch1 is rejected.
        let (conn2, mut rx2) = crate::agents::AgentConnection::test_channel(sid.clone());
        state.connections.write().await.insert(sid.clone(), conn2);
        assert!(!state.maybe_dispatch_restart_continue(&sid, epoch1, &ctx).await);
        assert!(rx.try_recv().is_err() || matches!(rx.try_recv(), Err(_)));
        assert!(rx2.try_recv().is_err());

        // 2. Non-empty user queue cancels continuation (Lock-In #1).
        let epoch2 = state.bump_restart_epoch("sess-guards");
        state.queues.lock().unwrap().insert(
            "sess-guards".into(),
            vec![wire::Queued { id: "q1".into(), text: "owner message".into(), blocks: vec![], mid_turn: false, steer_id: None, mail: None }],
        );
        assert!(!state.maybe_dispatch_restart_continue(&sid, epoch2, &ctx).await);
        assert!(rx2.try_recv().is_err());
        state.queues.lock().unwrap().remove("sess-guards");

        // 3. Running turn cancels continuation (Lock-In #1).
        let epoch3 = state.bump_restart_epoch("sess-guards");
        state.running.lock().unwrap().insert("sess-guards".into());
        assert!(!state.maybe_dispatch_restart_continue(&sid, epoch3, &ctx).await);
        assert!(rx2.try_recv().is_err());
        state.running.lock().unwrap().remove("sess-guards");

        // 4. Archived / held / elsewhere session cancels continuation.
        let epoch4 = state.bump_restart_epoch("sess-guards");
        state.sessions.write().await[0].archived_at = Some(crate::now_rfc3339());
        assert!(!state.maybe_dispatch_restart_continue(&sid, epoch4, &ctx).await);
        state.sessions.write().await[0].archived_at = None;
        state.sessions.write().await[0].held = Some("read-only".into());
        assert!(!state.maybe_dispatch_restart_continue(&sid, epoch4, &ctx).await);
        state.sessions.write().await[0].held = None;
        state.sessions.write().await[0].elsewhere = Some("Claude Code".into());
        assert!(!state.maybe_dispatch_restart_continue(&sid, epoch4, &ctx).await);
        assert!(rx2.try_recv().is_err());

        // 5. Failed `start_existing` inside `restart_session_with_continue` sends zero continuation prompts.
        let missing = SessionId::new("sess-missing");
        state.restart_session_with_continue(missing.clone(), Some(ctx)).await;
        assert!(!state.transcripts.exists("sess-missing"));

        let _ = std::fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn registry_msg_protocol_badge_flag_gating_and_capabilities() {
        let mk_with_reg = |tag: &str, flags: &[&str]| {
            let base = std::env::temp_dir().join(format!(
                "pioneer-proto-badge-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
            ));
            let state_dir = base.join("state");
            let page_dir = base.join("page");
            std::fs::create_dir_all(&state_dir).unwrap();
            std::fs::create_dir_all(&page_dir).unwrap();
            let dev_flags = crate::agent::dev_flags(flags.iter().copied());
            let registry = AgentRegistry::starting(&base, &state_dir, true, &dev_flags);
            let cfg = HostConfig {
                addr: "127.0.0.1:0".parse().unwrap(),
                allowed_hosts: Vec::new(),
                config_home: base.clone(),
                allowed_hosts_override: false,
                page_dir,
                registry,
                recent_folders: Vec::new(),
                recent_file: None,
                state_dir,
                checkout: PathBuf::new(),
                memory: false,
                memory_store: crate::memory::Memory::starting(None),
                root: base.clone(),
                mail: crate::mail::MailConfig {
                    folder: base.join("mail"),
                    folder_from: "test".into(),
                    delivers: false,
                    why_not: Some("test".into()),
                },
                service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
                service_shared: base.join("services"),
                labs_dir: None,
                native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
                dev: true,
                dev_flags,
            };
            (HostState::new(&cfg), base)
        };

        // Flag OFF: declared_protocol is None for every agent (100% Flag-OFF parity).
        let (off_host, off_base) = mk_with_reg("off", &[]);
        let HostToPage::Registry(off_reg) = off_host.registry_msg().await else { panic!("expected Registry") };
        assert!(off_reg.agents.len() >= 3, "expected real agents, got {}", off_reg.agents.len());
        assert!(off_reg.agents.iter().all(|a| a.declared_protocol.is_none()));
        assert!(off_reg.agents.iter().all(|a| a.observed_capabilities.is_none()));
        let _ = std::fs::remove_dir_all(off_base);

        // Flag ON: declared_protocol populated declaratively from each agent's manifest `acp_protocol`,
        // and recorded `observed_capabilities` are included for live negotiated badges.
        let (on_host, on_base) = mk_with_reg("on", &[wire::devflags::SETTINGS_AGENTS_PROTOCOL_BADGE]);
        let claude_id = "claude";
        assert!(on_host.record_capabilities(
            claude_id,
            wire::ObservedCapabilities {
                protocol_version: 2,
                server_name: "claude-agent-acp".into(),
                server_version: "0.117.1".into(),
                ..Default::default()
            }
        ));
        let HostToPage::Registry(on_reg) = on_host.registry_msg().await else { panic!("expected Registry") };
        for (entry, spec) in on_reg.agents.iter().zip(on_host.registry.specs.iter()) {
            assert_eq!(entry.declared_protocol.as_deref(), Some(spec.def().acp_protocol));
        }
        let claude = on_reg.agents.iter().find(|a| a.id.0 == claude_id).expect("claude agent");
        assert_eq!(claude.declared_protocol.as_deref(), Some("v2"));
        assert_eq!(claude.observed_capabilities.as_ref().map(|c| c.protocol_version), Some(2));
        let agy = on_reg.agents.iter().find(|a| a.id.0 == "antigravity").expect("antigravity agent");
        assert_eq!(agy.declared_protocol.as_deref(), Some("v1"));
        assert_eq!(agy.observed_capabilities, None);
        let _ = std::fs::remove_dir_all(on_base);
    }

    #[tokio::test]
    async fn restart_recovery_snapshot_lifecycle_consume_once_stale_cap_and_untitled_wake() {
        // 1. Flag OFF writes zero recovery files.
        let (off_host, off_base) = mk_host("rec-off", &[]);
        off_host.turn_started(&SessionId::new("sess-off"));
        assert!(!off_host.restart_recovery_path().exists(), "flag OFF must not write restart-recovery.json");
        let _ = std::fs::remove_dir_all(off_base);

        // 2. Flag ON: turn_started() immediately flushes restart-recovery.json even when sessions_dirty == false (BLOCK #2A).
        let (host, base) = mk_host("rec-on", &[wire::devflags::GATEWAY_RESTART_RECOVERY]);
        let sid_active = SessionId::new("sess-active");
        let sid_gated = SessionId::new("sess-gated");
        let sid_arch = SessionId::new("sess-arch");
        let mut arch_entry = mk_entry("sess-arch", "/tmp/proj");
        arch_entry.archived_at = Some(crate::now_rfc3339());
        host.sessions.write().await.extend([
            mk_entry("sess-active", "/tmp/proj"),
            mk_entry("sess-gated", "/tmp/proj"),
            arch_entry,
        ]);

        host.turn_started(&sid_active);
        host.turn_started(&sid_gated);
        host.turn_started(&sid_arch);
        // Put sid_gated in open_gates (WaitingOnYou) -> must be excluded from recovery snapshot!
        let gate_req = agent_client_protocol_schema::v1::RequestPermissionRequest::new(
            sid_gated.clone(),
            agent_client_protocol_schema::v1::ToolCallUpdate::new(
                agent_client_protocol_schema::v1::ToolCallId::new("tc-g"),
                agent_client_protocol_schema::v1::ToolCallUpdateFields::new(),
            ),
            vec![],
        );
        host.open_gates.lock().unwrap().push(("g-1".into(), gate_req));
        host.flush_restart_recovery_sync();

        let raw: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(host.restart_recovery_path()).unwrap()).unwrap();
        let saved: Vec<String> = raw["sessions"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().into()).collect();
        assert_eq!(saved, vec!["sess-active".to_owned()], "only non-gated non-archived active session must be recorded");

        // 3. Consume-once deletes file immediately before returning.
        let consumed = host.consume_restart_recovery_snapshot().expect("fresh snapshot");
        assert_eq!(consumed, vec!["sess-active".to_owned()]);
        assert!(!host.restart_recovery_path().exists(), "consume-once must delete restart-recovery.json immediately");
        assert_eq!(host.consume_restart_recovery_snapshot(), None, "second consume must return None");

        // 4. Stale snapshot (> 15 min) is deleted and ignored.
        let stale_ms = crate::now_ms().saturating_sub(20 * 60 * 1000);
        std::fs::write(
            host.restart_recovery_path(),
            serde_json::json!({ "recorded_at_ms": stale_ms, "sessions": ["sess-active"] }).to_string(),
        )
        .unwrap();
        assert_eq!(host.consume_restart_recovery_snapshot(), None, "stale >15m snapshot must be ignored");
        assert!(!host.restart_recovery_path().exists(), "stale snapshot must still be cleaned up");

        // 5. turn_finished removes active session cleanly.
        host.turn_finished(&sid_active, Ok(agent_client_protocol_schema::v1::StopReason::EndTurn)).await;
        assert!(!host.restart_recovery_path().exists());

        // 6. Dispatching restart-wake via shared send_system_prompt stamps `_meta.agentChatSystem` (kind="restart-wake")
        //    and preserves untitled chat title (BLOCK #2B).
        let (conn, mut rx) = crate::agents::AgentConnection::test_channel(sid_active.clone());
        host.connections.write().await.insert(sid_active.clone(), conn);
        let meta = wire::system_notice_meta_at("restart-wake", "gateway", crate::now_ms());
        assert!(host.send_system_prompt(&sid_active, HostState::RESTART_WAKE_PROMPT.to_owned(), meta).await);
        assert!(matches!(rx.try_recv(), Ok(PageToHost::Prompt { .. })));
        let tr = std::fs::read_to_string(host.transcripts.path("sess-active")).unwrap();
        assert!(tr.contains(r#""kind":"restart-wake""#) && tr.contains(r#""at_ms":"#), "{tr}");
        let entry = host.sessions.read().await.iter().find(|e| e.session_id == sid_active).cloned().unwrap();
        assert_eq!(entry.title, None, "untitled chat must NOT be renamed on restart-wake");

        let _ = std::fs::remove_dir_all(base);
    }

    /// Lock-In #4: when `dt` is missing or exits 2,
    /// `HostState::memory_sweep` records honest `every_agent` / `last_sweep` / `caught_up` errors
    /// AND still runs `catchup_pio_sessions` so `pio_*` chats keep syncing over HTTP.
    #[tokio::test]
    async fn memory_sweep_missing_or_exit2_dt_records_errors_and_still_catches_up_pio_sessions() {
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        for case in ["missing", "exit2"] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let seen_paths = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let seen_srv = seen_paths.clone();
            let srv = tokio::spawn(async move {
                while let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = vec![0u8; 8192];
                    if let Ok(n) = sock.read(&mut buf).await {
                        let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                        seen_srv.lock().unwrap().push(req);
                    }
                    let body = r#"{"ok":true}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });

            let base = std::env::temp_dir().join(format!(
                "pioneer-sweep-no-py-{case}-{}-{}",
                std::process::id(),
                crate::now_ms()
            ));
            let _ = std::fs::remove_dir_all(&base);
            let state_dir = base.join("state");
            let page_dir = base.join("page");
            std::fs::create_dir_all(&state_dir).unwrap();
            std::fs::create_dir_all(&page_dir).unwrap();
            let dt_path = if case == "missing" {
                base.join("no-such-dt")
            } else {
                let p = base.join("dt-exit2");
                std::fs::write(&p, "#!/bin/sh\necho 'usage: dt' >&2\nexit 2\n").unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
                p
            };

            let mem = crate::memory::Memory {
                store: Some(format!("http://127.0.0.1:{port}")),
                dt: dt_path,
                ..Default::default()
            };
            let cfg = HostConfig {
                addr: "127.0.0.1:0".parse().unwrap(),
                allowed_hosts: Vec::new(),
                config_home: base.clone(),
                allowed_hosts_override: false,
                page_dir,
                registry: AgentRegistry::default(),
                recent_folders: Vec::new(),
                recent_file: None,
                state_dir: state_dir.clone(),
                checkout: PathBuf::new(),
                memory: true,
                memory_store: mem,
                root: base.clone(),
                mail: crate::mail::MailConfig {
                    folder: base.join("mail"),
                    folder_from: "test".into(),
                    delivers: false,
                    why_not: Some("test".into()),
                },
                service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
                service_shared: base.join("services"),
                labs_dir: None,
                native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
                dev: false,
                dev_flags: wire::DevFlags::none(),
            };
            let host = HostState::new(&cfg);
            let pio_id = "pio_lockin4-catchup-test";
            let entry = mk_entry(pio_id, "/tmp/proj");
            host.sessions.write().await.push(entry);
            // Write one user + assistant turn to the pio_* transcript so `needs_catchup` is true.
            host.transcripts.record(&agent_client_protocol_schema::v1::SessionNotification::new(
                SessionId::new(pio_id),
                agent_client_protocol_schema::v1::SessionUpdate::UserMessageChunk(
                    agent_client_protocol_schema::v1::ContentChunk::new(
                        agent_client_protocol_schema::v1::ContentBlock::Text(
                            agent_client_protocol_schema::v1::TextContent::new("hello from lockin4"),
                        ),
                    ),
                ),
            ));
            host.transcripts.record(&agent_client_protocol_schema::v1::SessionNotification::new(
                SessionId::new(pio_id),
                agent_client_protocol_schema::v1::SessionUpdate::AgentMessageChunk(
                    agent_client_protocol_schema::v1::ContentChunk::new(
                        agent_client_protocol_schema::v1::ContentBlock::Text(
                            agent_client_protocol_schema::v1::TextContent::new("hi back"),
                        ),
                    ),
                ),
            ));

            host.memory_sweep().await;

            assert!(
                host.every_agent.lock().unwrap().is_some(),
                "{case}: every_agent must record error"
            );
            let sw = host.last_sweep.lock().unwrap().clone().expect("last_sweep recorded");
            assert!(!sw.ok && !sw.warning.is_empty(), "{case}: last_sweep={sw:?}");
            let cu = host.caught_up.lock().unwrap().clone().expect("caught_up recorded");
            assert!(cu.error.as_deref().is_some_and(|e| !e.is_empty()), "{case}: caught_up={cu:?}");

            // Proof that catchup_pio_sessions STILL ran despite missing/exit-2 dt:
            let reqs = seen_paths.lock().unwrap().clone();
            assert!(
                reqs.iter().any(|r| r.contains(pio_id)),
                "{case}: catchup_pio_sessions must still capture pio_* chat over HTTP; saw {reqs:?}"
            );

            srv.abort();
            let _ = std::fs::remove_dir_all(base);
        }
    }

    #[test]
    fn mirrored_home_root_matches_data_partition_symlinks_only() {
        use std::ffi::OsStr;
        use std::path::Path;
        assert_eq!(
            HostState::mirrored_home_root("/home/alice", OsStr::new("Projects"), Path::new("/srv/vol/home/alice/Projects")),
            Some("/srv/vol/home/alice".into())
        );
        assert_eq!(
            HostState::mirrored_home_root("/home/alice", OsStr::new("work"), Path::new("/opt/work")),
            None
        );
        assert_eq!(
            HostState::mirrored_home_root("/home/alice", OsStr::new("Projects"), Path::new("/srv/vol/home/bob/Projects")),
            None
        );
        assert_eq!(
            HostState::mirrored_home_root("/home/alice", OsStr::new("link"), Path::new("/srv/vol/home/alice/Projects")),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn homes_for_discovers_mirrored_symlink_root_and_ignores_unrelated_symlinks() {
        let base = std::env::temp_dir().join(format!("pioneer-homes-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home").join("alice");
        std::fs::create_dir_all(&home).unwrap();
        let home_real = std::fs::canonicalize(&home).unwrap();
        let home_s = home_real.display().to_string();
        let mirror_root = base.join("mnt-data").join(home_s.trim_start_matches('/'));
        let mirror_projects = mirror_root.join("Projects");
        let unrelated = base.join("opt").join("work");
        std::fs::create_dir_all(&mirror_projects).unwrap();
        std::fs::create_dir_all(&unrelated).unwrap();
        std::os::unix::fs::symlink(&mirror_projects, home_real.join("Projects")).unwrap();
        std::os::unix::fs::symlink(&unrelated, home_real.join("work")).unwrap();

        let homes = HostState::homes_for(&home_s);
        let mirror_root_real = std::fs::canonicalize(&mirror_root).unwrap().display().to_string();
        assert!(homes.contains(&home_s), "expected {home_s} in {homes:?}");
        assert!(homes.contains(&mirror_root_real), "expected {mirror_root_real} in {homes:?}");
        let opt_real = std::fs::canonicalize(base.join("opt")).unwrap().display().to_string();
        assert!(!homes.contains(&opt_real), "unrelated symlink parent must not be added: {homes:?}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn offline_set_config_option_updates_saved_and_seeded_closed_sessions_and_rejects_invalid() {
        use agent_client_protocol_schema::v1::{
            SessionConfigOption, SessionConfigOptionCategory as C, SessionConfigOptionValue as V,
            SessionConfigSelectOption, SessionConfigSelectOptions, SetSessionConfigOptionRequest,
        };

        let base = std::env::temp_dir().join(format!("pioneer-offline-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let state_dir = base.join("state");
        let page_dir = base.join("page");
        let work = base.join("work");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&page_dir).unwrap();
        std::fs::create_dir_all(&work).unwrap();

        let cfg = HostConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir,
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir: state_dir.clone(),
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::default(),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: Some("test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: true,
            dev_flags: wire::DevFlags::none(),
        };
        let host = HostState::new(&cfg);

        let cached_models = vec![
            wire::ModeInfo { id: "default".into(), name: "Default (recommended)".into(), description: None },
            wire::ModeInfo { id: "sonnet".into(), name: "Sonnet".into(), description: None },
        ];
        let cached_efforts = vec![
            wire::ModeInfo { id: "medium".into(), name: "Medium".into(), description: None },
            wire::ModeInfo { id: "high".into(), name: "High".into(), description: None },
        ];
        host.agent_options
            .lock()
            .unwrap()
            .insert(AgentId("claude".into()), (cached_models, cached_efforts));

        let sid_seeded = SessionId::new("closed-seeded");
        let sid_saved = SessionId::new("closed-saved");
        let saved_opts = vec![
            SessionConfigOption::select(
                "model",
                "Model",
                "default",
                SessionConfigSelectOptions::Ungrouped(vec![
                    SessionConfigSelectOption::new("default", "Default (recommended)"),
                    SessionConfigSelectOption::new("opus", "Opus"),
                ]),
            )
            .category(C::Model),
        ];
        let mut entry_seeded = mk_entry("closed-seeded", &work.display().to_string());
        entry_seeded.state = SessionState::Closed;
        entry_seeded.config_options = None;
        let mut entry_saved = mk_entry("closed-saved", &work.display().to_string());
        entry_saved.state = SessionState::Closed;
        entry_saved.config_options = Some(saved_opts);
        {
            let mut list = host.sessions.write().await;
            list.push(entry_seeded);
            list.push(entry_saved);
        }

        // 1. Untouched never-started Closed session exposes cached options on the wire while
        //    settings_record_for() stays None so rollout fallback is preserved.
        assert!(host.settings_record_for(&sid_seeded).await.is_none());
        let HostToPage::Sessions(full) = host.sessions_msg().await else { panic!("expected Sessions") };
        let projected_seeded = full.sessions.iter().find(|e| e.session_id == sid_seeded).unwrap();
        let seeded_opts = projected_seeded
            .config_options
            .as_deref()
            .or_else(|| projected_seeded.options_ref.as_deref().and_then(|k| full.lists.options.get(k).map(Vec::as_slice)))
            .expect("closed session seeded on wire");
        assert!(seeded_opts.iter().any(|o| o.id.0.as_ref() == "model"));
        assert!(seeded_opts.iter().any(|o| o.id.0.as_ref() == "thought_level"));

        // 2. Picking model + effort offline on a Closed session updates config_options, records
        //    chosen, broadcasts SessionsChanged, and persists to sessions.json.
        let mut rx = host.to_page.subscribe();
        let ok_model = host
            .set_config_option_offline(SetSessionConfigOptionRequest::new(
                sid_seeded.clone(),
                "model",
                V::value_id("opus"),
            ))
            .await;
        assert!(ok_model.is_ok(), "offline model pick should succeed: {ok_model:?}");
        let ok_effort = host
            .set_config_option_offline(SetSessionConfigOptionRequest::new(
                sid_seeded.clone(),
                "thought_level",
                V::value_id("high"),
            ))
            .await;
        assert!(ok_effort.is_ok(), "offline effort pick should succeed: {ok_effort:?}");

        let chosen = host.chosen_of(&sid_seeded).await;
        assert_eq!(chosen.get("model"), Some(&V::value_id("opus")));
        assert_eq!(chosen.get("thought_level"), Some(&V::value_id("high")));
        let opts_now = host.config_options_of(&sid_seeded).await.unwrap();
        assert_eq!(crate::agents::current_value(opts_now.iter().find(|o| o.id.0.as_ref() == "model").unwrap()).as_deref(), Some("opus"));
        assert_eq!(crate::agents::current_value(opts_now.iter().find(|o| o.id.0.as_ref() == "thought_level").unwrap()).as_deref(), Some("high"));

        let mut saw_change = false;
        while let Ok(msg) = rx.try_recv() {
            if matches!(msg, HostToPage::SessionsChanged(_)) {
                saw_change = true;
            }
        }
        assert!(saw_change, "offline SetConfigOption must broadcast SessionsChanged");
        let saved_json = std::fs::read_to_string(state_dir.join("sessions.json")).unwrap();
        assert!(saved_json.contains("\"opus\"") && saved_json.contains("\"high\""));

        // 3. Invalid value, unknown config_id, and missing session all return explicit errors.
        let bad_val = host
            .set_config_option_offline(SetSessionConfigOptionRequest::new(
                sid_saved.clone(),
                "model",
                V::value_id("nonexistent-model"),
            ))
            .await;
        assert!(bad_val.is_err());
        let bad_opt = host
            .set_config_option_offline(SetSessionConfigOptionRequest::new(
                sid_saved.clone(),
                "bogus_option",
                V::value_id("opus"),
            ))
            .await;
        assert!(bad_opt.is_err());
        let missing = host
            .set_config_option_offline(SetSessionConfigOptionRequest::new(
                SessionId::new("does-not-exist"),
                "model",
                V::value_id("opus"),
            ))
            .await;
        assert!(missing.unwrap_err().contains("no session"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn bootstrap_dictation_fallback_keeps_models_dictation_unset_and_editor_override_wins() {
        let base = std::env::temp_dir().join(format!(
            "pioneer-bootstrap-dictation-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let state_dir = base.join("state");
        let model_dir = base.join("parakeet-v3");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&model_dir).unwrap();
        for f in ["encoder-model.int8.onnx", "decoder_joint-model.int8.onnx", "vocab.txt"] {
            std::fs::write(model_dir.join(f), b"stub").unwrap();
        }
        let boot_target = wire::SpeechTo::Local { folder: model_dir.to_string_lossy().into_owned() };
        let cfg = HostConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir: base.clone(),
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir: state_dir.clone(),
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: None,
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("svc"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig {
                target: Some(boot_target.clone()),
                idle_secs: Some(600),
            },
            dev: false,
            dev_flags: wire::DevFlags::none(),
        };
        let host = HostState::new(&cfg);

        // 1. Fresh state with `[dictation]` configured: `models.dictation.set` MUST stay `false`,
        //    while `effective_dictation` and `settings_msg()` expose the ready local model cleanly.
        {
            let s = host.settings.lock().unwrap();
            let entry = s.entry("models.dictation").unwrap();
            assert!(!entry.set, "config-backed fallback must not mark models.dictation as set in Editor");
            assert_eq!(host.effective_dictation(&s.get()), boot_target);
            assert!(
                crate::settings::editor_only(&s, "models.dictation", Some(&serde_json::json!({"kind": "nothing"}))).is_some(),
                "PUT /settings/models.dictation must remain strictly editor_only (403)"
            );
        }
        match host.settings_msg() {
            HostToPage::Settings(st) => {
                assert_eq!(st.settings.dictation, Some(boot_target.clone()));
                assert!(st.about.dictation.ready, "config-backed INT8 model folder must report Ready");
            }
            other => panic!("expected HostToPage::Settings, got {other:?}"),
        }
        // Calling `settings_msg()` must never mutate `state/settings.json` or flip `set` to true.
        assert!(!host.settings.lock().unwrap().entry("models.dictation").unwrap().set);

        // 2. Explicit Editor choice `Off` (`Some(SpeechTo::Nothing)`) wins over `[dictation]`
        //    and flips `models.dictation.set` to `true`.
        {
            let mut s = host.settings.lock().unwrap();
            s.write(
                &[("models.dictation".into(), Some(serde_json::json!({ "kind": "nothing" })))],
                "editor",
                None,
                crate::settings::Writer::Page(1),
            )
            .unwrap();
            assert!(s.entry("models.dictation").unwrap().set);
            assert_eq!(host.effective_dictation(&s.get()), wire::SpeechTo::Nothing);
        }
        match host.settings_msg() {
            HostToPage::Settings(st) => {
                assert_eq!(st.settings.dictation, Some(wire::SpeechTo::Nothing));
                assert!(!st.about.dictation.ready);
            }
            other => panic!("expected HostToPage::Settings, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn fresh_empty_state_dir_seeds_default_project_on_startup() {
        let base = std::env::temp_dir().join(format!(
            "pioneer-fresh-default-seed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let state_dir = base.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        assert!(!state_dir.join("sessions.json").exists(), "fresh install has no sessions.json");

        let make_cfg = |dev_flags: wire::DevFlags| HostConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir: base.clone(),
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir: state_dir.clone(),
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: None,
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("svc"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags,
        };

        // 1. Flag OFF on empty state_dir: must NOT seed Default.
        {
            let host = HostState::new(&make_cfg(wire::DevFlags::none()));
            let w = host.workspace.lock().unwrap();
            assert!(!w.store.default_seeded);
            assert!(w.store.projects.is_empty());
        }

        // 1b. Corrupt/unparseable sessions.json present: must NOT prematurely seed Default or flip
        //     default_seeded = true so a later repair/restore can still adopt those chats.
        {
            std::fs::write(state_dir.join("sessions.json"), "{not valid json").unwrap();
            let host = HostState::new(&make_cfg(wire::DevFlags::default_on_with(&[])));
            let w = host.workspace.lock().unwrap();
            assert!(!w.store.default_seeded, "unparseable sessions.json must skip seeding");
            assert!(w.store.projects.is_empty());
            std::fs::remove_file(state_dir.join("sessions.json")).unwrap();
        }

        // 2. Graduated 0.1.1 defaults (project-first-workspaces ON) on empty state_dir (no sessions.json):
        //    must seed Default project, persist workspace.json, and open Default for a new window.
        {
            let host = HostState::new(&make_cfg(wire::DevFlags::default_on_with(&[])));
            let mut w = host.workspace.lock().unwrap();
            assert!(w.store.default_seeded, "fresh install must mark default_seeded = true");
            assert!(
                w.store.projects.iter().any(|p| p.id == crate::workspace::DEFAULT_PROJECT_ID && p.name == "Default"),
                "fresh install must create the Default project"
            );
            assert!(state_dir.join("workspace.json").exists(), "seeded workspace must be saved to disk");
            assert!(
                state_dir.join("workspace.before-project-first.json").exists(),
                "pre-seeding backup must be created"
            );
            let ws = w.store.connect_for("win-fresh", 1000, true);
            assert!(
                ws.tabs.iter().any(|t| t.project.as_deref() == Some(crate::workspace::DEFAULT_PROJECT_ID)),
                "new window on fresh install must open the Default project tab"
            );
            assert!(!ws.active.is_empty(), "active project tab must be selected so New chat is enabled");

            // 3. Delete Default and persist: a subsequent restart (still with no sessions.json)
            //    must NOT resurrect Default.
            assert!(w.store.apply_for(
                &wire::ProjectOp::Delete {
                    id: crate::workspace::DEFAULT_PROJECT_ID.into(),
                    stop_services: false,
                },
                &|_| vec![],
                true,
            ));
            w.save();
        }
        {
            let host = HostState::new(&make_cfg(wire::DevFlags::default_on_with(&[])));
            let w = host.workspace.lock().unwrap();
            assert!(w.store.default_seeded);
            assert!(
                !w.store.projects.iter().any(|p| p.id == crate::workspace::DEFAULT_PROJECT_ID),
                "deleted Default project must never resurrect on restart"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn build_slot_acquire_enforces_origin_body_token_isolation_and_instant_eof_release() {
        use crate::build_queue::BuildScheduler;
        let base = std::env::temp_dir().join(format!(
            "pioneer-build-slot-route-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let state_dir = base.join("state");
        let page_dir = base.join("page");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&page_dir).unwrap();
        std::fs::write(page_dir.join("index.html"), "<html></html>").unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cfg = HostConfig {
            addr,
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir: page_dir.clone(),
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir: state_dir.clone(),
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: None,
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("svc"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::default(),
        };
        let state = HostState::new(&cfg);
        state.build_queue.set_limits(1, 2);
        let tok_a = state.build_queue.mint_token("sess-a", "Chat A");
        let tok_b = state.build_queue.mint_token("sess-b", "Chat B");
        let owner_secret = state.guard.secret.clone();

        let app = router(Arc::clone(&state), page_dir);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
        });

        let client = reqwest::Client::new();
        let url = format!("http://{addr}/build-slot/acquire");

        // 1. Origin header MUST be rejected (403 Forbidden).
        let r_orig = client
            .post(&url)
            .header(header::ORIGIN, format!("http://{addr}"))
            .body(format!(r#"{{"token":"{tok_a}","subcommand":"test"}}"#))
            .send()
            .await
            .unwrap();
        assert_eq!(r_orig.status(), StatusCode::FORBIDDEN);

        // 2. Oversized body (>256 bytes) MUST be rejected (413).
        let r_big = client
            .post(&url)
            .body("x".repeat(300))
            .send()
            .await
            .unwrap();
        assert_eq!(r_big.status(), StatusCode::PAYLOAD_TOO_LARGE);

        // 3. Unknown fields (`cwd` / `args`) MUST be rejected (400).
        let r_extra = client
            .post(&url)
            .body(format!(r#"{{"token":"{tok_a}","subcommand":"test","args":["--token=secret"]}}"#))
            .send()
            .await
            .unwrap();
        assert_eq!(r_extra.status(), StatusCode::BAD_REQUEST);

        // 4. Invalid token MUST be rejected (401).
        let r_bad = client
            .post(&url)
            .body(r#"{"token":"00000000000000000000000000000000","subcommand":"test"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(r_bad.status(), StatusCode::UNAUTHORIZED);

        // 5. Narrow PIONEER_BUILD_SLOT_TOKEN MUST be rejected on /settings, /mcp/{tok}, and /api/build-queue/release!
        let r_set = client
            .get(format!("http://{addr}/settings"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .send()
            .await
            .unwrap();
        assert!(matches!(r_set.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN));
        let r_rel = client
            .post(format!("http://{addr}/api/build-queue/release"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .send()
            .await
            .unwrap();
        assert!(matches!(r_rel.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN));
        let r_mcp = client
            .post(format!("http://{addr}/mcp/{tok_a}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
            .send()
            .await
            .unwrap();
        assert_ne!(r_mcp.status(), StatusCode::OK, "build-slot token must never authenticate /mcp");

        // 6. Live streaming acquire -> second waiter queues -> drop first stream releases instantly -> second granted!
        let mut resp_a = client
            .post(&url)
            .body(format!(r#"{{"token":"{tok_a}","subcommand":"build"}}"#))
            .send()
            .await
            .unwrap();
        assert_eq!(resp_a.status(), StatusCode::OK);
        let chunk_a = resp_a.chunk().await.unwrap().unwrap();
        let text_a = String::from_utf8_lossy(&chunk_a);
        assert!(text_a.contains("\"granted\":true"), "first slot must grant immediately: {text_a}");
        assert!(!text_a.contains("Chat A"), "acquire response must never echo session labels");

        let mut resp_b = client
            .post(&url)
            .body(format!(r#"{{"token":"{tok_b}","subcommand":"test"}}"#))
            .send()
            .await
            .unwrap();
        assert_eq!(resp_b.status(), StatusCode::OK);
        let chunk_b1 = resp_b.chunk().await.unwrap().unwrap();
        let text_b1 = String::from_utf8_lossy(&chunk_b1);
        assert!(text_b1.contains("\"queued\":true") && text_b1.contains("\"position\":1"), "second must queue: {text_b1}");

        // Owner-authenticated status shows 1/1 active, 1 waiting (both Bearer GET and same-origin browser POST).
        let r_stat_post = client
            .post(format!("http://{addr}/api/build-queue/status"))
            .header(header::ORIGIN, format!("http://{addr}"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            r_stat_post.status(),
            StatusCode::OK,
            "same-origin browser POST /api/build-queue/status must succeed without Bearer token"
        );
        let r_stat = client
            .get(format!("http://{addr}/api/build-queue/status"))
            .header(header::AUTHORIZATION, format!("Bearer {owner_secret}"))
            .send()
            .await
            .unwrap();
        assert_eq!(r_stat.status(), StatusCode::OK);
        let snap: crate::build_queue::BuildQueueSnapshot =
            serde_json::from_slice(&r_stat.bytes().await.unwrap()).unwrap();
        assert_eq!(snap.active_slots, 1);
        assert_eq!(snap.waiting_count, 1);

        // Drop A's stream -> EOF releases slot instantaneously -> B receives granted!
        drop(resp_a);
        let chunk_b2 = tokio::time::timeout(std::time::Duration::from_secs(3), resp_b.chunk())
            .await
            .expect("B must wake quickly on A EOF")
            .unwrap()
            .unwrap();
        let text_b2 = String::from_utf8_lossy(&chunk_b2);
        assert!(text_b2.contains("\"granted\":true"), "B must receive grant on A EOF: {text_b2}");

        drop(resp_b);
        handle.abort();
        let _ = std::fs::remove_dir_all(&base);
    }

}

#[cfg(test)]
mod sandbox_autodeny_wake_tests {
    use super::*;
    use agent_client_protocol_schema::v1::{ContentBlock, StopReason};

    fn mk_host(tag: &str, flags: &[&str]) -> (Arc<HostState>, PathBuf) {
        let base = std::env::temp_dir().join(format!(
            "pioneer-autodeny-wake-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let state_dir = base.join("state");
        let page_dir = base.join("page");
        let proj = base.join("proj");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&page_dir).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        let cfg = HostConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir,
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir,
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: proj,
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: Some("test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::parse(flags.iter().copied()).0,
        };
        (HostState::new(&cfg), base)
    }

    fn mk_entry(sid: &str, folder: &str) -> SessionEntry {
        SessionEntry {
            session_id: SessionId::new(sid.to_owned()),
            agent: wire::AgentId("claude".into()),
            kind: wire::AgentKind::of("claude"),
            folder: wire::Folder { path: folder.into(), name: "proj".into(), display: "proj".into(), branch: None },
            title: None,
            state: wire::SessionState::Idle,
            updated_at: crate::now_rfc3339(),
            modes: None,
            subagents: Vec::new(),
            config_options: None,
            usage: None,
            commands: Vec::new(),
            commands_ref: None,
            options_ref: None,
            name: None,
            archived_at: None,
            elsewhere: None,
            steering: None,
            prompt_caps: None,
            parent: None,
            tasks: Vec::new(),
            agent_session: None,
            branches: Vec::new(),
            icon: None,
            keep_running: false,
            chosen: Default::default(),
            ran_in: None,
            held: None,
            runtime_posture: None,
        }
    }

    fn extract_prompt_text(msg: PageToHost) -> String {
        match msg {
            PageToHost::Prompt { id: RequestId::Str(id), request } => {
                assert!(id.starts_with("host-sys-"), "expected internal system prompt id, got {id}");
                match request.prompt.first() {
                    Some(ContentBlock::Text(t)) => t.text.clone(),
                    other => panic!("expected text ContentBlock, got {other:?}"),
                }
            }
            other => panic!("expected PageToHost::Prompt, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn silent_stop_after_os_protection_blocked_dispatches_autowake_prompt_and_flag_off_stays_silent() {
        let (state, base) = mk_host("silent-wake", &[wire::devflags::PERM_AUTO_DENY_SECRET_ROOTS]);
        let sid = SessionId::new("sess-wake-1");
        state.sessions.write().await.push(mk_entry("sess-wake-1", &base.join("proj").display().to_string()));
        let (conn, mut rx) = crate::agents::AgentConnection::test_channel(sid.clone());
        state.connections.write().await.insert(sid.clone(), conn);

        // Pre-denial text followed by OsProtectionBlocked and silent Cancelled turn-end MUST wake.
        state.turn_started(&sid);
        state.note_agent_reply_chunk("sess-wake-1", "Let me check your SSH keys first.");
        state.note_sandbox_auto_deny("sess-wake-1", "~/.ssh");
        state.note_agent_reply_chunk("sess-wake-1", "   \n  "); // whitespace-only is not substantive
        state.turn_finished(&sid, Ok(StopReason::Cancelled)).await;

        let text = extract_prompt_text(rx.try_recv().expect("agent must receive auto-wake prompt"));
        assert!(text.contains("[Pioneer] Access to ~/.ssh was automatically blocked by OS file protection"), "{text}");
        assert!(text.contains("continue your task without accessing that path"), "{text}");
        assert!(rx.try_recv().is_err(), "must send at most one wake prompt");

        // Transcript stamps `_meta.agentChatSystem` (`kind = "sandbox_autodeny_wake"`) and preserves untitled chat.
        let (lines, _, _) = state.transcripts.read_from_offset("sess-wake-1", 0).unwrap();
        assert_eq!(lines.len(), 1);
        match lines[0].update.as_ref().map(|n| &n.update) {
            Some(agent_client_protocol_schema::v1::SessionUpdate::UserMessageChunk(chunk)) => {
                let sys = wire::system_notice_of(chunk).expect("system_notice_of must parse");
                assert_eq!(sys.kind, "sandbox_autodeny_wake");
                assert_eq!(sys.origin, "gateway");
            }
            other => panic!("expected UserMessageChunk in transcript, got {other:?}"),
        }
        assert_eq!(state.sessions.read().await[0].title, None, "untitled chat must not be renamed by auto-wake");

        // Flag OFF never dispatches auto-wake.
        let (off_state, off_base) = mk_host("flag-off", &[]);
        let off_sid = SessionId::new("sess-off");
        off_state.sessions.write().await.push(mk_entry("sess-off", &off_base.join("proj").display().to_string()));
        let (off_conn, mut off_rx) = crate::agents::AgentConnection::test_channel(off_sid.clone());
        off_state.connections.write().await.insert(off_sid.clone(), off_conn);
        off_state.turn_started(&off_sid);
        off_state.note_sandbox_auto_deny("sess-off", "~/.ssh");
        off_state.turn_finished(&off_sid, Ok(StopReason::Cancelled)).await;
        assert!(off_rx.try_recv().is_err(), "flag OFF must not dispatch auto-wake");

        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&off_base);
    }

    #[tokio::test]
    async fn substantive_post_denial_reply_suppresses_redundant_autowake() {
        let (state, base) = mk_host("recovered", &[wire::devflags::PERM_AUTO_DENY_SECRET_ROOTS]);
        let sid = SessionId::new("sess-rec");
        state.sessions.write().await.push(mk_entry("sess-rec", &base.join("proj").display().to_string()));
        let (conn, mut rx) = crate::agents::AgentConnection::test_channel(sid.clone());
        state.connections.write().await.insert(sid.clone(), conn);

        state.turn_started(&sid);
        state.note_sandbox_auto_deny("sess-rec", "~/.ssh");
        state.note_agent_reply_chunk(
            "sess-rec",
            "I cannot access ~/.ssh because OS file protection blocks it. Please run ssh-add -l in your terminal.",
        );
        state.turn_finished(&sid, Ok(StopReason::EndTurn)).await;

        assert!(rx.try_recv().is_err(), "substantive post-denial reply must NOT trigger a redundant wake");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn explicit_user_cancel_suppresses_spurious_autowake() {
        let (state, base) = mk_host("user-cancel", &[wire::devflags::PERM_AUTO_DENY_SECRET_ROOTS]);
        let sid = SessionId::new("sess-cancel");
        state.sessions.write().await.push(mk_entry("sess-cancel", &base.join("proj").display().to_string()));
        let (conn, mut rx) = crate::agents::AgentConnection::test_channel(sid.clone());
        state.connections.write().await.insert(sid.clone(), conn);

        state.turn_started(&sid);
        state.note_sandbox_auto_deny("sess-cancel", "~/.aws");
        state.note_user_cancel("sess-cancel");
        state.turn_finished(&sid, Ok(StopReason::Cancelled)).await;

        assert!(rx.try_recv().is_err(), "explicit user cancel must suppress auto-wake");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn loop_breaker_blocks_same_path_retry_caps_at_two_and_resets_on_new_user_prompt() {
        let (state, base) = mk_host("loop-breaker", &[wire::devflags::PERM_AUTO_DENY_SECRET_ROOTS]);
        let sid = SessionId::new("sess-loop");
        state.sessions.write().await.push(mk_entry("sess-loop", &base.join("proj").display().to_string()));
        let (conn, mut rx) = crate::agents::AgentConnection::test_channel(sid.clone());
        state.connections.write().await.insert(sid.clone(), conn);

        // Chain 1: stubborn agent retries `~/.ssh` -> wakes once, second attempt on `~/.ssh` is blocked.
        state.turn_started(&sid);
        state.note_sandbox_auto_deny("sess-loop", "~/.ssh");
        state.turn_finished(&sid, Ok(StopReason::Cancelled)).await;
        let w1 = extract_prompt_text(rx.try_recv().expect("first ~/.ssh refusal wakes"));
        assert!(w1.contains("~/.ssh"), "{w1}");

        state.turn_started(&sid);
        state.note_sandbox_auto_deny("sess-loop", "~/.ssh");
        state.turn_finished(&sid, Ok(StopReason::Cancelled)).await;
        assert!(rx.try_recv().is_err(), "must NEVER auto-wake twice for the same blocked path in one chain");

        // Next real user message resets counter and seen paths.
        state.reset_sandbox_autodeny_chain("sess-loop");

        // Chain 2: 3 distinct secret dirs -> wakes for #1 (~/.ssh) and #2 (~/.aws), stops at #3 (~/.gnupg).
        state.turn_started(&sid);
        state.note_sandbox_auto_deny("sess-loop", "~/.ssh");
        state.turn_finished(&sid, Ok(StopReason::EndTurn)).await;
        let c2_w1 = extract_prompt_text(rx.try_recv().expect("chain 2 wake #1 (~/.ssh)"));
        assert!(c2_w1.contains("~/.ssh"), "{c2_w1}");

        state.turn_started(&sid);
        state.note_sandbox_auto_deny("sess-loop", "~/.aws");
        state.turn_finished(&sid, Ok(StopReason::Cancelled)).await;
        let c2_w2 = extract_prompt_text(rx.try_recv().expect("chain 2 wake #2 (~/.aws)"));
        assert!(c2_w2.contains("~/.aws"), "{c2_w2}");

        state.turn_started(&sid);
        state.note_sandbox_auto_deny("sess-loop", "~/.gnupg");
        state.turn_finished(&sid, Ok(StopReason::Cancelled)).await;
        assert!(rx.try_recv().is_err(), "must cap consecutive auto-wakes at MAX_SANDBOX_AUTODENY_WAKES (2)");

        // Another real user prompt resets the chain cleanly so ~/.gnupg can wake again.
        state.reset_sandbox_autodeny_chain("sess-loop");
        state.turn_started(&sid);
        state.note_sandbox_auto_deny("sess-loop", "~/.gnupg");
        state.turn_finished(&sid, Ok(StopReason::Cancelled)).await;
        let c3_w1 = extract_prompt_text(rx.try_recv().expect("chain 3 wake #1 (~/.gnupg) after reset"));
        assert!(c3_w1.contains("~/.gnupg"), "{c3_w1}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn protected_services_and_classifier_reflect_custom_bootstrap_ports() {
        let base = std::env::temp_dir().join(format!(
            "pioneer-prot-svc-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let state_dir = base.join("state");
        let page_dir = base.join("page");
        let proj = base.join("proj");
        std::fs::create_dir_all(base.join(".pioneer")).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&page_dir).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            base.join(".pioneer/config"),
            r#"
[gateway]
port = 9700

[datalake]
here = true
port = 9701

[memory_builder]
here = true
port = 9702

[seaweedfs]
s3_port = 9703
catalog_port = 9704
admin_port = 9705

[models]
port = 9706
"#,
        )
        .unwrap();

        let cfg = HostConfig {
            addr: "127.0.0.1:9700".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir,
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir,
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(Some("http://127.0.0.1:9701")),
            root: proj.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: Some("test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::default(),
        };
        let state = HostState::new(&cfg);

        let listed: Vec<u16> = state.protected_services().iter().map(|s| s.port).collect();
        for port in [9700, 9701, 9702, 9703, 9704, 9705, 9706] {
            assert!(listed.contains(&port), "expected port {port} in protected_services(), got {listed:?}");
        }

        let sp = state.service_ports_for(&proj.display().to_string());
        for port in [9700, 9701, 9702, 9703, 9704, 9705, 9706, 8700, 8701] {
            assert!(sp.is_prod_protected(port), "expected port {port} to be protected in ServicePorts");
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn auth_retry_env_probe_and_latch_desktop_headless_and_signed_out_cases() {
        use crate::agent::ask::{Answer, Asked};
        static RETRY_DEF: crate::agent::AgentDef = crate::agent::AgentDef {
            id: "retry-probe-test",
            kind: wire::AgentKind::of("retry-probe-test"),
            label: "Retry Probe Test",
            signs_in: Some(agent_slots::SignsIn {
                what: "Test login",
                how: "test --login",
                retry_env: &[("SSH_CONNECTION", "127.0.0.1 0 127.0.0.1 22")],
            }),
            ..crate::agent::AgentDef::BASE
        };
        let mk = |answer: Answer| Asked {
            answer,
            methods: Vec::new(),
            by: "test",
            detail: None,
            capabilities: None,
        };

        // Case (a): Try 1 returns SignedIn -> never injects retry_env, never latches.
        let mut seen_a = Vec::new();
        let (res_a, latched_a) = super::probe_sign_in_with_retry(
            &RETRY_DEF,
            &[],
            |_| false,
            |env, _| {
                seen_a.push(env.to_vec());
                mk(Answer::SignedIn)
            },
        );
        assert_eq!(res_a.answer, Answer::SignedIn);
        assert!(!latched_a);
        assert_eq!(seen_a.len(), 1);
        assert!(seen_a[0].is_empty(), "desktop keyring probe must not receive retry_env");

        // Case (b): Try 1 returns SignedOut -> retry with retry_env returns SignedIn -> latches.
        let mut seen_b = Vec::new();
        let (res_b, latched_b) = super::probe_sign_in_with_retry(
            &RETRY_DEF,
            &[],
            |_| false,
            |env, _| {
                seen_b.push(env.to_vec());
                if env.iter().any(|(k, v)| k == "SSH_CONNECTION" && v == "127.0.0.1 0 127.0.0.1 22") {
                    mk(Answer::SignedIn)
                } else {
                    mk(Answer::SignedOut)
                }
            },
        );
        assert_eq!(res_b.answer, Answer::SignedIn);
        assert!(latched_b);
        assert_eq!(seen_b.len(), 2);
        assert!(seen_b[0].is_empty());
        assert_eq!(seen_b[1], vec![("SSH_CONNECTION".to_owned(), "127.0.0.1 0 127.0.0.1 22".to_owned())]);

        // Verify HostState::on_its_folder injects retry_env when latched and omits it when unlatched.
        let base = std::env::temp_dir().join(format!(
            "pioneer-auth-retry-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let state_dir = base.join("state");
        let page_dir = base.join("page");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&page_dir).unwrap();
        let cfg = HostConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir,
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir,
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: Some("test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::default(),
        };
        let state = HostState::new(&cfg);
        let ag_def = crate::agent::by_id("antigravity").expect("antigravity registered from TOML manifest");
        let spec = crate::registry::AgentSpec {
            entry: wire::AgentEntry {
                id: wire::AgentId(ag_def.id.to_owned()),
                kind: ag_def.kind,
                label: ag_def.label.to_owned(),
                availability: wire::Availability::Ready,
                modes: Vec::new(),
                sign_in: None,
                source: None,
                models: Vec::new(),
                efforts: Vec::new(),
                look: None,
                contract: Vec::new(),
                media: None,
                preset_modes: false,
                learns_options: false,
                reviews: false,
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
            },
            argv: vec!["agy".into(), "acp".into()],
            env: Vec::new(),
        };
        assert!(!state.on_its_folder(&spec).env.iter().any(|(k, _)| k == "SSH_CONNECTION"));
        state.auth_retry_active.lock().unwrap().insert(ag_def.id);
        let launched = state.on_its_folder(&spec);
        assert!(
            launched.env.iter().any(|(k, v)| k == "SSH_CONNECTION" && v == "127.0.0.1 0 127.0.0.1 22"),
            "latched agent must receive retry_env in on_its_folder"
        );
        // Probe helper must still omit retry_env on try 1 even when latched.
        assert!(
            !state.on_its_folder_with_auth_retry(&spec, false).env.iter().any(|(k, _)| k == "SSH_CONNECTION"),
            "ask_sign_ins try 1 must bypass latched retry_env"
        );

        // Case (c): Both try 1 and retry return SignedOut -> does NOT latch and reports SignedOut.
        let mut seen_c = Vec::new();
        let (res_c, latched_c) = super::probe_sign_in_with_retry(
            &RETRY_DEF,
            &[],
            |_| false,
            |env, _| {
                seen_c.push(env.to_vec());
                mk(Answer::SignedOut)
            },
        );
        assert_eq!(res_c.answer, Answer::SignedOut);
        assert!(!latched_c);
        assert_eq!(seen_c.len(), 2);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn spec_for_chat_applies_latched_auth_retry_on_own_and_pioneer_and_omits_when_unlatched() {
        let base = std::env::temp_dir().join(format!(
            "pioneer-spec-for-chat-retry-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let state_dir = base.join("state");
        let page_dir = base.join("page");
        let pioneer_dir = state_dir.join("agents/antigravity");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&page_dir).unwrap();
        std::fs::create_dir_all(&pioneer_dir).unwrap();

        let ag_def = crate::agent::by_id("antigravity").expect("antigravity registered from TOML manifest");
        let spec = crate::registry::AgentSpec {
            entry: wire::AgentEntry {
                id: wire::AgentId(ag_def.id.to_owned()),
                kind: ag_def.kind,
                label: ag_def.label.to_owned(),
                availability: wire::Availability::Ready,
                modes: Vec::new(),
                sign_in: None,
                source: None,
                models: Vec::new(),
                efforts: Vec::new(),
                look: None,
                contract: Vec::new(),
                media: None,
                preset_modes: false,
                learns_options: false,
                reviews: false,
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
            },
            argv: vec!["agy".into(), "acp".into()],
            env: Vec::new(),
        };
        let mut reg = AgentRegistry::default();
        reg.specs.push(spec);
        // Also register an agent with `def.folder.is_none()` (`harness/builder`) to cover the `None` folder path.
        let builder_def = crate::agent::by_id("harness/builder").expect("harness/builder registered");
        assert!(builder_def.folder.is_none());
        reg.specs.push(crate::registry::AgentSpec {
            entry: wire::AgentEntry {
                id: wire::AgentId(builder_def.id.to_owned()),
                kind: builder_def.kind,
                label: builder_def.label.to_owned(),
                availability: wire::Availability::Ready,
                modes: Vec::new(),
                sign_in: None,
                source: None,
                models: Vec::new(),
                efforts: Vec::new(),
                look: None,
                contract: Vec::new(),
                media: None,
                preset_modes: false,
                learns_options: false,
                reviews: false,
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
            },
            argv: vec!["harness-acp".into()],
            env: Vec::new(),
        });
        let cfg = HostConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir,
            registry: reg,
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir,
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: Some("test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::default(),
        };
        let state = HostState::new(&cfg);

        let mk_entry = |sid: &str, ran_in: Option<wire::RanIn>| {
            let mut e: SessionEntry = serde_json::from_value(serde_json::json!({
                "session_id": sid,
                "agent": ag_def.id,
                "kind": ag_def.kind,
                "folder": { "path": base.display().to_string(), "name": "proj", "display": "proj" },
                "state": "closed",
                "updated_at": ""
            }))
            .expect("build test SessionEntry");
            e.ran_in = ran_in;
            e
        };

        let own_entry = mk_entry("s-own", Some(wire::RanIn::Own));
        let pioneer_entry = mk_entry("s-pio", Some(wire::RanIn::Pioneer(pioneer_dir.display().to_string())));

        // Unlatched (desktop keyring safety): spec_for_chat omits retry_env on both RanIn::Own and RanIn::Pioneer.
        let (own_unlatched, own_ran) = state.spec_for_chat(&own_entry).expect("spec_for_chat own unlatched");
        assert_eq!(own_ran, Some(wire::RanIn::Own));
        assert!(!own_unlatched.env.iter().any(|(k, _)| k == "SSH_CONNECTION"));

        let (pio_unlatched, pio_ran) = state.spec_for_chat(&pioneer_entry).expect("spec_for_chat pioneer unlatched");
        assert!(matches!(pio_ran, Some(wire::RanIn::Pioneer(_))));
        assert!(!pio_unlatched.env.iter().any(|(k, _)| k == "SSH_CONNECTION"));

        // Latched (headless/SSH fallback): spec_for_chat injects retry_env on BOTH RanIn::Own and RanIn::Pioneer.
        state.auth_retry_active.lock().unwrap().insert(ag_def.id);

        let (own_latched, own_ran2) = state.spec_for_chat(&own_entry).expect("spec_for_chat own latched");
        assert_eq!(own_ran2, Some(wire::RanIn::Own));
        assert!(
            own_latched.env.iter().any(|(k, v)| k == "SSH_CONNECTION" && v == "127.0.0.1 0 127.0.0.1 22"),
            "spec_for_chat must inject latched retry_env on RanIn::Own"
        );

        let (pio_latched, pio_ran2) = state.spec_for_chat(&pioneer_entry).expect("spec_for_chat pioneer latched");
        assert!(matches!(pio_ran2, Some(wire::RanIn::Pioneer(_))));
        assert!(
            pio_latched.env.iter().any(|(k, v)| k == "SSH_CONNECTION" && v == "127.0.0.1 0 127.0.0.1 22"),
            "spec_for_chat must inject latched retry_env on RanIn::Pioneer"
        );

        // `def.folder.is_none()` path flows cleanly through `build_spec` with `ran_in == None`.
        let builder_entry: SessionEntry = serde_json::from_value(serde_json::json!({
            "session_id": "s-builder",
            "agent": builder_def.id,
            "kind": builder_def.kind,
            "folder": { "path": base.display().to_string(), "name": "proj", "display": "proj" },
            "state": "closed",
            "updated_at": ""
        }))
        .unwrap();
        let (builder_spec, builder_ran) = state.spec_for_chat(&builder_entry).expect("spec_for_chat def.folder=None");
        assert_eq!(builder_spec.entry.id.0, builder_def.id);
        assert_eq!(builder_ran, state.ran_in_now(&wire::AgentId(builder_def.id.to_owned())));

        // Error preservation: removed/unknown agent and unregistered known agent return exact `raw_spec_of` errors.
        let removed_entry: SessionEntry = serde_json::from_value(serde_json::json!({
            "session_id": "s-removed",
            "agent": "no-such-agent",
            "kind": "no-such-agent",
            "folder": { "path": base.display().to_string(), "name": "proj", "display": "proj" },
            "state": "closed",
            "updated_at": ""
        }))
        .unwrap();
        assert_eq!(state.spec_for_chat(&removed_entry).unwrap_err(), crate::agent::REMOVED);

        let missing_known: SessionEntry = serde_json::from_value(serde_json::json!({
            "session_id": "s-missing",
            "agent": "codex",
            "kind": "codex",
            "folder": { "path": base.display().to_string(), "name": "proj", "display": "proj" },
            "state": "closed",
            "updated_at": ""
        }))
        .unwrap();
        assert_eq!(state.spec_for_chat(&missing_known).unwrap_err(), "its agent is not in the registry");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn memory_action_strictly_targets_capture_store_never_viewer_store() {
        use axum::{Router, http::StatusCode, routing::post};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let capture_hits = Arc::new(AtomicUsize::new(0));
        let viewer_hits = Arc::new(AtomicUsize::new(0));

        let c_hits = capture_hits.clone();
        let capture_app = Router::new().route(
            "/cleanup/run",
            post(move || {
                let c_hits = c_hits.clone();
                async move {
                    c_hits.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::ACCEPTED,
                        r#"{"ok":true,"kind":"cleanup","status":"running","started":"2025-01-01T00:00:00Z"}"#,
                    )
                }
            }),
        );
        let v_hits = viewer_hits.clone();
        let viewer_app = Router::new().route(
            "/cleanup/run",
            post(move || {
                let v_hits = v_hits.clone();
                async move {
                    v_hits.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::ACCEPTED, r#"{"ok":true}"#)
                }
            }),
        );

        let c_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let c_addr = c_listener.local_addr().unwrap();
        let v_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let v_addr = v_listener.local_addr().unwrap();
        let c_srv = tokio::spawn(async move { let _ = axum::serve(c_listener, capture_app).await; });
        let v_srv = tokio::spawn(async move { let _ = axum::serve(v_listener, viewer_app).await; });

        // Point PIONEER_CHAT_VIEWER_STORE at viewer_app to prove handle_memory_action ignores it completely.
        let prev_viewer = std::env::var_os("PIONEER_CHAT_VIEWER_STORE");
        // SAFETY: isolated test verifying viewer store env var is never called; restored immediately below.
        unsafe { std::env::set_var("PIONEER_CHAT_VIEWER_STORE", format!("http://{v_addr}")) };

        let base = std::env::temp_dir().join(format!(
            "pioneer-mem-action-guard-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let state_dir = base.join("state");
        let page_dir = base.join("page");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&page_dir).unwrap();
        let mk_state = |memory_on: bool, store: Option<String>| {
            let mut mem = crate::memory::Memory::default();
            mem.store = store;
            HostState::new(&HostConfig {
                addr: "127.0.0.1:0".parse().unwrap(),
                allowed_hosts: Vec::new(),
                config_home: base.clone(),
                allowed_hosts_override: false,
                page_dir: page_dir.clone(),
                registry: AgentRegistry::default(),
                recent_folders: Vec::new(),
                recent_file: None,
                state_dir: state_dir.clone(),
                checkout: PathBuf::new(),
                memory: memory_on,
                memory_store: mem,
                root: base.clone(),
                mail: crate::mail::MailConfig {
                    folder: base.join("mail"),
                    folder_from: "test".into(),
                    delivers: false,
                    why_not: Some("test".into()),
                },
                service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
                service_shared: base.join("services"),
                labs_dir: None,
                native_ws_token: false,
                stack: crate::bootstrap::StackConfig::default(),
                dictation: crate::bootstrap::DictationConfig::default(),
                dev: false,
                dev_flags: wire::DevFlags::default(),
            })
        };

        // 1. Capture store missing -> error without hitting viewer store.
        let st_none = mk_state(true, None);
        assert!(st_none.handle_memory_action(wire::MemoryAction::RunCleanup).await.is_err());
        assert_eq!(viewer_hits.load(Ordering::SeqCst), 0);

        // 2. Capture disabled -> error without hitting capture or viewer store.
        let st_off = mk_state(false, Some(format!("http://{c_addr}")));
        assert!(st_off.handle_memory_action(wire::MemoryAction::RunCleanup).await.is_err());
        assert_eq!(capture_hits.load(Ordering::SeqCst), 0);
        assert_eq!(viewer_hits.load(Ordering::SeqCst), 0);

        // 3. Capture enabled -> hits ONLY capture_store, NEVER PIONEER_CHAT_VIEWER_STORE.
        let st_on = mk_state(true, Some(format!("http://{c_addr}")));
        let res = st_on.handle_memory_action(wire::MemoryAction::RunCleanup).await.unwrap();
        assert!(res.ok && res.message == "Cleanup started");
        assert_eq!(capture_hits.load(Ordering::SeqCst), 1);
        assert_eq!(viewer_hits.load(Ordering::SeqCst), 0);

        match prev_viewer {
            Some(v) => unsafe { std::env::set_var("PIONEER_CHAT_VIEWER_STORE", v) },
            None => unsafe { std::env::remove_var("PIONEER_CHAT_VIEWER_STORE") },
        }
        c_srv.abort();
        v_srv.abort();
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod steering_and_cancel_tests {
    use super::*;
    use agent_client_protocol_schema::v1::{ContentBlock, SessionUpdate, StopReason};

    fn mk_host(tag: &str) -> (Arc<HostState>, PathBuf) {
        mk_host_with_mail(tag, false)
    }

    fn mk_host_with_mail(tag: &str, delivers: bool) -> (Arc<HostState>, PathBuf) {
        let base = std::env::temp_dir().join(format!(
            "pioneer-steer-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let state_dir = base.join("state");
        let page_dir = base.join("page");
        let proj = base.join("proj");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&page_dir).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        let cfg = HostConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir,
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir,
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers,
                why_not: (!delivers).then(|| "test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::none(),
        };
        (HostState::new(&cfg), base)
    }

    fn mk_entry(sid: &str, folder: &str, steering: bool) -> SessionEntry {
        SessionEntry {
            session_id: SessionId::new(sid),
            agent: wire::AgentId("claude".into()),
            kind: wire::AgentKind::of("claude"),
            folder: wire::Folder {
                path: folder.to_owned(),
                name: "proj".into(),
                display: folder.to_owned(),
                branch: None,
            },
            title: None,
            state: wire::SessionState::Working,
            updated_at: "2026-12-25T00:00:00Z".into(),
            modes: None,
            subagents: vec![],
            config_options: None,
            usage: None,
            commands: vec![],
            name: None,
            archived_at: None,
            elsewhere: None,
            steering: Some(steering),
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
        }
    }

    fn drain_broadcast(rx: &mut broadcast::Receiver<HostToPage>) -> Vec<HostToPage> {
        let mut out = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            out.push(msg);
        }
        out
    }

    #[tokio::test]
    async fn mid_turn_steer_inserts_directly_without_holding_chip_and_recovers_on_refusal() {
        let (state, base) = mk_host("direct-insert");
        let sid = SessionId::new("sess-steer-direct");
        state.sessions.write().await.push(mk_entry(
            "sess-steer-direct",
            &base.join("proj").display().to_string(),
            true,
        ));
        let (conn, mut agent_rx) = crate::agents::AgentConnection::test_channel(sid.clone());
        state.connections.write().await.insert(sid.clone(), conn);
        let mut page_rx = state.to_page.subscribe();

        state.turn_started(&sid);
        let _ = drain_broadcast(&mut page_rx);

        // 1. Queuing while running emits one untold queued chip (`mid_turn: false`).
        state
            .queue_op(
                "sess-steer-direct",
                wire::QueueOp::Add { text: "also check foo".into(), blocks: vec![] },
            )
            .await;
        let msgs = drain_broadcast(&mut page_rx);
        assert!(
            msgs.iter().any(|m| matches!(
                m,
                HostToPage::Queue(q)
                    if q.session_id == "sess-steer-direct"
                        && q.items.len() == 1
                        && !q.items[0].mid_turn
                        && q.items[0].text == "also check foo"
            )),
            "expected untold queued chip before TellNow: {msgs:?}"
        );

        // 2. TellNow dispatches `PageToHost::Steer`, surfaces the message immediately in
        //    `inflight_steers` (zero vanishing gap), and NEVER emits a `mid_turn: true` holding chip.
        state.queue_op("sess-steer-direct", wire::QueueOp::TellNow).await;
        let (steer_id, turn_epoch, steer_prompt) = match agent_rx.try_recv().expect("expected PageToHost::Steer") {
            PageToHost::Steer { steer_id, turn_epoch, text, prompt, .. } => {
                assert_eq!(text, "also check foo");
                (steer_id, turn_epoch, prompt)
            }
            other => panic!("expected PageToHost::Steer, got {other:?}"),
        };
        let msgs = drain_broadcast(&mut page_rx);
        assert!(
            msgs.iter().any(|m| matches!(
                m,
                HostToPage::Queue(q)
                    if q.items.is_empty()
                        && q.inflight_steers.len() == 1
                        && q.inflight_steers[0].steer_id == steer_id
                        && q.inflight_steers[0].text == "also check foo"
            )),
            "TellNow must surface inflight_steers immediately with zero holding chips: {msgs:?}"
        );

        // 3. Adapter accepts -> message is inserted directly into the thread (`midTurn: true`),
        //    persisted once in `.jsonl`, and cleared from `inflight_steers` with zero lingering chips.
        state.steered(&sid, &steer_id, turn_epoch, steer_prompt, Ok("injected".into())).await;
        let msgs = drain_broadcast(&mut page_rx);
        let user_updates: Vec<_> = msgs
            .iter()
            .filter_map(|m| match m {
                HostToPage::SessionUpdate(n) => match &n.update {
                    SessionUpdate::UserMessageChunk(c) => Some((n, c)),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(user_updates.len(), 1, "expected exactly one mid-turn UserMessageChunk broadcast");
        assert!(wire::mid_turn_of(user_updates[0].0), "expected midTurn meta on injected bubble");
        assert!(
            matches!(&user_updates[0].1.content, ContentBlock::Text(t) if t.text == "also check foo"),
            "unexpected text in injected bubble"
        );
        assert!(
            msgs.iter().any(|m| matches!(m, HostToPage::Queue(q) if q.inflight_steers.is_empty() && q.items.is_empty())),
            "accepted steer must clear inflight_steers: {msgs:?}"
        );
        let (events, _) = state.transcripts.page("sess-steer-direct", None, None, 50);
        let recorded_user = events
            .iter()
            .filter(|e| matches!(e.update.as_ref().map(|u| &u.update), Some(SessionUpdate::UserMessageChunk(_))))
            .count();
        assert_eq!(recorded_user, 1, "expected exactly one UserMessageChunk recorded in transcript");

        // 4. Adapter refuses a later steer -> recovers cleanly as normal queued chip so user's words are never lost.
        state
            .queue_op(
                "sess-steer-direct",
                wire::QueueOp::Add { text: "keep my words".into(), blocks: vec![] },
            )
            .await;
        let _ = drain_broadcast(&mut page_rx);
        state.queue_op("sess-steer-direct", wire::QueueOp::TellNow).await;
        let (second_id, second_epoch, second_prompt) = match agent_rx.try_recv().expect("expected second Steer") {
            PageToHost::Steer { steer_id, turn_epoch, prompt, .. } => (steer_id, turn_epoch, prompt),
            other => panic!("expected PageToHost::Steer, got {other:?}"),
        };
        let _ = drain_broadcast(&mut page_rx);
        state.steered(&sid, &second_id, second_epoch, second_prompt, Err("busy compacting".into())).await;
        let msgs = drain_broadcast(&mut page_rx);
        assert!(
            msgs.iter().any(|m| matches!(
                m,
                HostToPage::Queue(q)
                    if q.session_id == "sess-steer-direct"
                        && q.items.len() == 1
                        && q.inflight_steers.is_empty()
                        && !q.items[0].mid_turn
                        && q.items[0].text == "keep my words"
                        && q.note.as_deref().is_some_and(|n| n.contains("busy compacting"))
            )),
            "refused steer must recover as a normal queued chip with reason: {msgs:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn non_steering_harness_keeps_normal_turn_end_queueing() {
        let (state, base) = mk_host("no-steer");
        let sid = SessionId::new("sess-no-steer");
        state.sessions.write().await.push(mk_entry(
            "sess-no-steer",
            &base.join("proj").display().to_string(),
            false,
        ));
        let (conn, mut agent_rx) = crate::agents::AgentConnection::test_channel(sid.clone());
        state.connections.write().await.insert(sid.clone(), conn);
        let mut page_rx = state.to_page.subscribe();

        state.turn_started(&sid);
        let _ = drain_broadcast(&mut page_rx);

        state
            .queue_op("sess-no-steer", wire::QueueOp::Add { text: "after turn".into(), blocks: vec![] })
            .await;
        state.queue_op("sess-no-steer", wire::QueueOp::TellNow).await;

        assert!(
            agent_rx.try_recv().is_err(),
            "non-steering harness must NOT dispatch PageToHost::Steer"
        );
        let msgs = drain_broadcast(&mut page_rx);
        assert!(
            msgs.iter().any(|m| matches!(
                m,
                HostToPage::Queue(q)
                    if q.items.len() == 1
                        && !q.items[0].mid_turn
                        && q.items[0].text == "after turn"
                        && q.note.as_deref().is_some_and(|n| n.contains("can't take new information"))
            )),
            "non-steering harness must keep item queued with explanation: {msgs:?}"
        );

        // Turn ends -> queued message drains normally as a `PageToHost::Prompt`.
        state.turn_finished(&sid, Ok(StopReason::EndTurn)).await;
        let prompt = tokio::time::timeout(std::time::Duration::from_secs(2), agent_rx.recv())
            .await
            .expect("queued prompt should dispatch after turn end")
            .expect("channel open");
        match prompt {
            PageToHost::Prompt { request, .. } => {
                assert!(matches!(
                    request.prompt.first(),
                    Some(ContentBlock::Text(t)) if t.text == "after turn"
                ));
            }
            other => panic!("expected PageToHost::Prompt, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn escape_cancel_mid_turn_and_in_flight_steer_emits_zero_error_flash() {
        let (state, base) = mk_host("escape-clean");
        let sid = SessionId::new("sess-esc-clean");
        state.sessions.write().await.push(mk_entry(
            "sess-esc-clean",
            &base.join("proj").display().to_string(),
            true,
        ));
        let (conn, mut agent_rx) = crate::agents::AgentConnection::test_channel(sid.clone());
        state.connections.write().await.insert(sid.clone(), conn);
        let mut page_rx = state.to_page.subscribe();

        state.turn_started(&sid);
        state
            .queue_op("sess-esc-clean", wire::QueueOp::Add { text: "steer in flight".into(), blocks: vec![] })
            .await;
        state.queue_op("sess-esc-clean", wire::QueueOp::TellNow).await;
        let (steer_id, turn_epoch, steer_prompt) = match agent_rx.try_recv().expect("expected Steer") {
            PageToHost::Steer { steer_id, turn_epoch, prompt, .. } => (steer_id, turn_epoch, prompt),
            other => panic!("expected PageToHost::Steer, got {other:?}"),
        };
        let _ = drain_broadcast(&mut page_rx);

        // User presses Escape (`PageToHost::Cancel`).
        state.note_user_cancel("sess-esc-clean");

        // 1. Adapter aborts the in-flight steer with a cancel error -> ZERO "It couldn't take it mid-turn" flash,
        //    and user words are preserved safely as an ordinary queued chip rather than deleted.
        state
            .steered(&sid, &steer_id, turn_epoch, steer_prompt.clone(), Err("Request cancelled".into()))
            .await;
        let msgs = drain_broadcast(&mut page_rx);
        assert!(
            msgs.iter().any(|m| matches!(
                m,
                HostToPage::Queue(q)
                    if q.note.is_none()
                        && q.inflight_steers.is_empty()
                        && q.items.len() == 1
                        && !q.items[0].mid_turn
                        && q.items[0].text == "steer in flight"
            )),
            "cancelled steer must stay queued silently with zero error flash: {msgs:?}"
        );

        // 2. Mail in flight during Escape cancel must also be restored to queued (never dropped or filed to done/).
        {
            let mail_meta = wire::mail::MailMeta {
                mailbox: "supervisor".into(),
                file: "peer-ping.md".into(),
                path: base.join("mail/to-supervisor/peer-ping.md").display().to_string(),
                header: wire::mail::MailHeader::default(),
                words: "Mail body".into(),
                project: None,
                sender_chat: None,
            };
            let mut q = state.queues.lock().unwrap();
            let v = q.entry("sess-esc-clean".into()).or_default();
            v.clear();
            v.push(wire::Queued {
                id: "q-mail-1".into(),
                text: "Mail body".into(),
                blocks: vec![],
                mid_turn: true,
                steer_id: None,
                mail: Some(mail_meta),
            });
        }
        // Verify queues.json keeps in-flight items on disk while the page hides them,
        // and reloading queues.json clears stale `mid_turn` so restarts never hide or strand items.
        state.queue_changed("sess-esc-clean");
        let saved_queues_path = state.state_dir.join("queues.json");
        let saved_queues = std::fs::read_to_string(&saved_queues_path).unwrap();
        assert!(saved_queues.contains("q-mail-1"), "queues.json must retain in-flight steer for crash safety");
        let reloaded = HostState::load_queues_file(&saved_queues_path);
        assert!(
            reloaded.get("sess-esc-clean").is_some_and(|v| v.len() == 1 && !v[0].mid_turn),
            "reloading queues.json must clear stale mid_turn flags: {reloaded:?}"
        );
        let _ = drain_broadcast(&mut page_rx);

        state.steered(&sid, "", turn_epoch, steer_prompt.clone(), Ok("promptRequired".into())).await;
        let msgs = drain_broadcast(&mut page_rx);
        assert!(
            msgs.iter().any(|m| matches!(
                m,
                HostToPage::Queue(q)
                    if q.note.is_none()
                        && q.items.len() == 1
                        && !q.items[0].mid_turn
                        && q.items[0].mail.as_ref().is_some_and(|mm| mm.file == "peer-ping.md")
            )),
            "in-flight mail during Escape must return to queued without error flash: {msgs:?}"
        );

        // 3. Running turn settles with a cancel error string -> normalized to clean `StopReason::Cancelled` with `error: None`,
        //    cancel_requested clears, and plain Escape does NOT auto-drain the restored queued item into a new turn.
        state.turn_finished(&sid, Err("Request cancelled by client".into())).await;
        assert!(!state.is_cancel_requested("sess-esc-clean"), "cancel_requested must clear after turn_finished");
        assert!(agent_rx.try_recv().is_err(), "plain Escape cancel must NOT auto-start a new turn");
        assert_eq!(
            state.queues.lock().unwrap().get("sess-esc-clean").map(Vec::len),
            Some(1),
            "restored queued item must stay safely in queue after plain Escape"
        );
        let msgs = drain_broadcast(&mut page_rx);
        let turn_note = msgs.iter().find_map(|m| match m {
            HostToPage::Turn(t) if t.session_id == "sess-esc-clean" => Some(t),
            _ => None,
        });
        let turn_note = turn_note.expect("expected HostToPage::Turn on turn_finished");
        assert!(!turn_note.running);
        assert_eq!(turn_note.stop_reason, Some(StopReason::Cancelled));
        assert!(turn_note.error.is_none(), "Escape cancel must NOT emit TurnNote.error: {turn_note:?}");

        // 3b. Opposite callback order: turn_finished arrives BEFORE steered() refusal while an
        //     unconfirmed mid_turn item is still in flight -> turn_finished restores it to queued
        //     instead of deleting it.
        state.turn_started(&sid);
        {
            let mut q = state.queues.lock().unwrap();
            let v = q.entry("sess-esc-clean".into()).or_default();
            v.clear();
            v.push(wire::Queued {
                id: "q-race-1".into(),
                text: "in-flight when turn ends first".into(),
                blocks: vec![],
                mid_turn: true,
                steer_id: None,
                mail: None,
            });
        }
        state.note_user_cancel("sess-esc-clean");
        let _ = drain_broadcast(&mut page_rx);
        state.turn_finished(&sid, Ok(StopReason::Cancelled)).await;
        assert!(agent_rx.try_recv().is_err(), "plain Escape must not auto-send on turn_finished");
        let msgs = drain_broadcast(&mut page_rx);
        assert!(
            msgs.iter().any(|m| matches!(
                m,
                HostToPage::Queue(q)
                    if q.note.is_none()
                        && q.items.len() == 1
                        && !q.items[0].mid_turn
                        && q.items[0].text == "in-flight when turn ends first"
            )),
            "turn_finished arriving before steered() must restore unconfirmed mid_turn item: {msgs:?}"
        );
        state.queues.lock().unwrap().remove("sess-esc-clean");

        // 4. Unrequested failure containing "aborted" or "interrupted" is NOT swallowed when nobody cancelled.
        state.turn_started(&sid);
        let _ = drain_broadcast(&mut page_rx);
        state.turn_finished(&sid, Err("connection aborted by peer".into())).await;
        let msgs = drain_broadcast(&mut page_rx);
        let err_note = msgs.iter().find_map(|m| match m {
            HostToPage::Turn(t) if t.session_id == "sess-esc-clean" => Some(t),
            _ => None,
        }).expect("expected TurnNote");
        assert_eq!(err_note.error.as_deref(), Some("connection aborted by peer"));

        // 5. Auth / sign-in error is NOT swallowed even when user_cancelled is set.
        state.turn_started(&sid);
        state.note_user_cancel("sess-esc-clean");
        let _ = drain_broadcast(&mut page_rx);
        state.turn_finished(&sid, Err("Authentication required".into())).await;
        let msgs = drain_broadcast(&mut page_rx);
        let auth_note = msgs.iter().find_map(|m| match m {
            HostToPage::Turn(t) if t.session_id == "sess-esc-clean" => Some(t),
            _ => None,
        }).expect("expected TurnNote");
        assert_eq!(auth_note.error.as_deref(), Some("Authentication required"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn back_to_back_steers_flow_concurrently_without_single_flight_blocking() {
        let (state, base) = mk_host("tell-concurrent");
        let sid = SessionId::new("sess-steer-concurrent");
        state.sessions.write().await.push(mk_entry(
            "sess-steer-concurrent",
            &base.join("proj").display().to_string(),
            true,
        ));
        let (conn, mut agent_rx) = crate::agents::AgentConnection::test_channel(sid.clone());
        state.connections.write().await.insert(sid.clone(), conn);
        state.turn_started(&sid);
        let mut page_rx = state.to_page.subscribe();

        // First steer goes immediately into inflight_steers and dispatches PageToHost::Steer.
        state
            .queue_op("sess-steer-concurrent", wire::QueueOp::Add { text: "first steer".into(), blocks: vec![] })
            .await;
        state.tell_now("sess-steer-concurrent", false).await;
        let (id1, epoch1, prompt1) = match agent_rx.try_recv().expect("expected first Steer") {
            PageToHost::Steer { steer_id, turn_epoch, text, prompt, .. } => {
                assert_eq!(text, "first steer");
                (steer_id, turn_epoch, prompt)
            }
            other => panic!("expected first Steer, got {other:?}"),
        };

        // Second steer while first is still awaiting adapter RPC reply dispatches immediately too.
        state
            .queue_op("sess-steer-concurrent", wire::QueueOp::Add { text: "second steer".into(), blocks: vec![] })
            .await;
        let _ = drain_broadcast(&mut page_rx);
        state.tell_now("sess-steer-concurrent", false).await;
        let (id2, epoch2, prompt2) = match agent_rx.try_recv().expect("expected second Steer immediately") {
            PageToHost::Steer { steer_id, turn_epoch, text, prompt, .. } => {
                assert_eq!(text, "second steer");
                (steer_id, turn_epoch, prompt)
            }
            other => panic!("expected second Steer, got {other:?}"),
        };
        assert_ne!(id1, id2);
        let msgs = drain_broadcast(&mut page_rx);
        assert!(
            msgs.iter().any(|m| matches!(
                m,
                HostToPage::Queue(q)
                    if q.items.is_empty()
                        && q.inflight_steers.len() == 2
                        && q.inflight_steers[0].text == "first steer"
                        && q.inflight_steers[1].text == "second steer"
            )),
            "both back-to-back steers must be visible in inflight_steers simultaneously: {msgs:?}"
        );

        // Background mail arriving while an owner steer is in flight must coalesce via `steer_again`
        // rather than firing a competing mail steer immediately.
        let mail_meta = wire::mail::MailMeta {
            mailbox: "supervisor".into(),
            file: "peer-coalesce.md".into(),
            path: base.join("mail/to-supervisor/peer-coalesce.md").display().to_string(),
            header: wire::mail::MailHeader::default(),
            words: "background mail".into(),
            project: None,
            sender_chat: None,
        };
        {
            let mut q = state.queues.lock().unwrap();
            q.entry("sess-steer-concurrent".into()).or_default().push(wire::Queued {
                id: "m-coalesce-1".into(),
                text: "background mail".into(),
                blocks: vec![],
                mid_turn: false,
                steer_id: None,
                mail: Some(mail_meta),
            });
        }
        state.tell_now("sess-steer-concurrent", true).await;
        assert!(
            agent_rx.try_recv().is_err(),
            "background mail (only_mail=true) must wait in steer_again while a steer is in flight"
        );
        assert_eq!(
            state.steer_again.lock().unwrap().get("sess-steer-concurrent").copied(),
            Some(true),
        );
        // Remove the test mail item before verifying final resolution of owner steers 1 & 2.
        state.queues.lock().unwrap().get_mut("sess-steer-concurrent").unwrap().retain(|m| m.id != "m-coalesce-1");
        state.steer_again.lock().unwrap().remove("sess-steer-concurrent");

        // Resolving steer 1 leaves steer 2 visible in inflight_steers until steer 2 resolves.
        state.steered(&sid, &id1, epoch1, prompt1, Ok("injected".into())).await;
        let msgs = drain_broadcast(&mut page_rx);
        assert!(
            msgs.iter().any(|m| matches!(
                m,
                HostToPage::Queue(q)
                    if q.inflight_steers.len() == 1 && q.inflight_steers[0].steer_id == id2
            )),
            "resolving steer 1 must keep steer 2 in inflight_steers: {msgs:?}"
        );
        state.steered(&sid, &id2, epoch2, prompt2, Ok("injected".into())).await;
        let msgs = drain_broadcast(&mut page_rx);
        assert!(
            msgs.iter().any(|m| matches!(m, HostToPage::Queue(q) if q.inflight_steers.is_empty())),
            "resolving steer 2 must clear inflight_steers: {msgs:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn interrupt_and_send_promotes_inflight_steer_and_ignores_stale_cancel_rejection() {
        let (state, base) = mk_host("interrupt-and-send");
        let sid = SessionId::new("sess-interrupt-send");
        state.sessions.write().await.push(mk_entry(
            "sess-interrupt-send",
            &base.join("proj").display().to_string(),
            true,
        ));
        let (conn, mut agent_rx) = crate::agents::AgentConnection::test_channel(sid.clone());
        state.connections.write().await.insert(sid.clone(), conn);
        state.turn_started(&sid);

        // Dispatch an in-flight steer while the turn is running (chips == 0, inflight_steers == 1).
        state
            .queue_op("sess-interrupt-send", wire::QueueOp::Add { text: "urgent pivot".into(), blocks: vec![] })
            .await;
        state.queue_op("sess-interrupt-send", wire::QueueOp::TellNow).await;
        let (steer_id, turn_epoch, steer_prompt) = match agent_rx.try_recv().expect("expected Steer") {
            PageToHost::Steer { steer_id, turn_epoch, prompt, .. } => (steer_id, turn_epoch, prompt),
            other => panic!("expected Steer, got {other:?}"),
        };
        let mut page_rx = state.to_page.subscribe();

        // User clicks "Stop & send now" while the steer is still in flight.
        state.queue_op("sess-interrupt-send", wire::QueueOp::InterruptAndSend).await;
        assert!(
            matches!(agent_rx.try_recv().expect("expected Cancel"), PageToHost::Cancel(_)),
            "InterruptAndSend must dispatch PageToHost::Cancel"
        );

        // Race order: turn_finished(Cancelled) arrives BEFORE the late -32800 rejection on the old steer.
        // turn_finished must immediately promote & send "urgent pivot" as the fresh turn's Prompt.
        state.turn_finished(&sid, Ok(StopReason::Cancelled)).await;
        let next_prompt = tokio::time::timeout(std::time::Duration::from_secs(2), agent_rx.recv())
            .await
            .expect("promoted prompt should dispatch immediately after cancel")
            .expect("channel open");
        match next_prompt {
            PageToHost::Prompt { request, .. } => {
                assert!(matches!(
                    request.prompt.first(),
                    Some(ContentBlock::Text(t)) if t.text == "urgent pivot"
                ));
            }
            other => panic!("expected promoted PageToHost::Prompt, got {other:?}"),
        }
        state.turn_started(&sid);
        let _ = drain_broadcast(&mut page_rx);

        // Now the late -32800 rejection from turn 1's steer arrives during turn 2:
        // it MUST be ignored silently (zero Queue update, zero error flash, zero state clobber).
        state
            .steered(&sid, &steer_id, turn_epoch, steer_prompt, Err("Request cancelled".into()))
            .await;
        let msgs = drain_broadcast(&mut page_rx);
        assert!(
            msgs.is_empty(),
            "stale -32800 from an earlier turn epoch must emit ZERO events or error flashes: {msgs:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn normal_end_turn_preserves_pending_v2_later_followup_steer_without_double_send() {
        let (state, base) = mk_host("later-followup");
        let sid = SessionId::new("sess-later-followup");
        state.sessions.write().await.push(mk_entry(
            "sess-later-followup",
            &base.join("proj").display().to_string(),
            true,
        ));
        let (conn, mut agent_rx) = crate::agents::AgentConnection::test_channel(sid.clone());
        state.connections.write().await.insert(sid.clone(), conn);
        state.turn_started(&sid);

        state
            .queue_op("sess-later-followup", wire::QueueOp::Add { text: "later priority steer".into(), blocks: vec![] })
            .await;
        state.queue_op("sess-later-followup", wire::QueueOp::TellNow).await;
        let (steer_id, turn_epoch, steer_prompt) = match agent_rx.try_recv().expect("expected Steer") {
            PageToHost::Steer { steer_id, turn_epoch, prompt, .. } => (steer_id, turn_epoch, prompt),
            other => panic!("expected Steer, got {other:?}"),
        };
        let mut page_rx = state.to_page.subscribe();

        // Turn 1 ends normally (`EndTurn`) while the v2 adapter still holds the steer RPC for an
        // autonomous follow-up turn: turn_finished must NOT double-send it as a second Prompt.
        state.turn_finished(&sid, Ok(StopReason::EndTurn)).await;
        assert!(
            agent_rx.try_recv().is_err(),
            "turn_finished must NOT double-send a steer still owned by an autonomous v2 follow-up turn"
        );
        // Autonomous follow-up turn starts (`StateUpdate::Running` -> `turn_started`) and resolves `{ messageId }`.
        state.turn_started(&sid);
        let _ = drain_broadcast(&mut page_rx);
        state
            .steered(&sid, &steer_id, turn_epoch, steer_prompt, Ok("injected".into()))
            .await;
        let msgs = drain_broadcast(&mut page_rx);
        assert!(
            msgs.iter().any(|m| matches!(
                m,
                HostToPage::SessionUpdate(n) if matches!(n.update, SessionUpdate::UserMessageChunk(_))
            )),
            "autonomous follow-up steer resolution must record UserMessageChunk: {msgs:?}"
        );
        assert!(
            msgs.iter().any(|m| matches!(m, HostToPage::Queue(q) if q.inflight_steers.is_empty() && q.items.is_empty())),
            "autonomous follow-up steer resolution must clear inflight_steers and queue: {msgs:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn dropped_connection_after_normal_turn_end_restores_inflight_steer_and_mail_to_queued() {
        let (state, base) = mk_host_with_mail("dropped-conn-steer", true);
        let sid = SessionId::new("sess-drop-steer");
        state.sessions.write().await.push(mk_entry(
            "sess-drop-steer",
            &base.join("proj").display().to_string(),
            true,
        ));
        let (conn, mut agent_rx) = crate::agents::AgentConnection::test_channel(sid.clone());
        state.connections.write().await.insert(sid.clone(), conn);
        state.turn_started(&sid);

        // Queue a mail item and steer it mid-turn so the ledger is marked "sent" and an
        // InflightSteerRecord is active.
        let mail_meta = wire::mail::MailMeta {
            mailbox: "supervisor".into(),
            file: "peer-task.md".into(),
            path: base.join("mail/to-supervisor/peer-task.md").display().to_string(),
            header: wire::mail::MailHeader::default(),
            words: "Follow up on task".into(),
            project: None,
            sender_chat: None,
        };
        let mail_key = HostState::mail_key(&mail_meta);
        state.mail.lock().unwrap().set(&mail_key, "queued", "sess-drop-steer", "");
        {
            let mut q = state.queues.lock().unwrap();
            q.entry("sess-drop-steer".into()).or_default().push(wire::Queued {
                id: "m-drop-1".into(),
                text: "Follow up on task".into(),
                blocks: vec![],
                mid_turn: false,
                steer_id: None,
                mail: Some(mail_meta),
            });
        }
        state.tell_now("sess-drop-steer", true).await;
        let _ = agent_rx.try_recv().expect("expected PageToHost::Steer");
        assert_eq!(
            state.mail.lock().unwrap().ledger.get(&mail_key).map(|e| e.state.as_str()),
            Some("sent"),
            "mail ledger should be 'sent' while steer is in flight"
        );

        // Normal turn end leaves the pending steer waiting for an autonomous follow-up turn.
        state.turn_finished(&sid, Ok(StopReason::EndTurn)).await;
        assert_eq!(state.visible_inflight_steers("sess-drop-steer").len(), 1);
        let mut page_rx = state.to_page.subscribe();

        // Now the agent connection drops (`shutdown_inner` -> `closed`): the steer MUST be
        // restored to a normal untold queued chip and its mail ledger MUST return to "queued".
        state.shutdown_inner(&sid).await;
        assert!(
            state.visible_inflight_steers("sess-drop-steer").is_empty(),
            "dropped connection must clear inflight_steers"
        );
        assert_eq!(
            state.mail.lock().unwrap().ledger.get(&mail_key).map(|e| e.state.as_str()),
            Some("queued"),
            "dropped connection must restore mail ledger back to 'queued'"
        );
        let msgs = drain_broadcast(&mut page_rx);
        assert!(
            msgs.iter().any(|m| matches!(
                m,
                HostToPage::Queue(q)
                    if q.session_id == "sess-drop-steer"
                        && q.inflight_steers.is_empty()
                        && q.items.len() == 1
                        && !q.items[0].mid_turn
                        && q.items[0].id == "m-drop-1"
            )),
            "dropped connection must broadcast restored normal queued chip: {msgs:?}"
        );

        // Also test unexpected agent crash (`agent_ended` -> `closed`) while a steer is in flight.
        let (conn2, mut agent_rx2) = crate::agents::AgentConnection::test_channel(sid.clone());
        let opening = conn2.opening;
        state.connections.write().await.insert(sid.clone(), conn2);
        state.turn_started(&sid);
        state.tell_now("sess-drop-steer", true).await;
        let _ = agent_rx2.try_recv().expect("expected second PageToHost::Steer");
        assert_eq!(state.visible_inflight_steers("sess-drop-steer").len(), 1);
        assert_eq!(
            state.mail.lock().unwrap().ledger.get(&mail_key).map(|e| e.state.as_str()),
            Some("sent"),
        );
        let _ = drain_broadcast(&mut page_rx);
        state.agent_ended(&sid, opening).await;
        assert!(
            state.visible_inflight_steers("sess-drop-steer").is_empty(),
            "agent_ended crash must clear inflight_steers"
        );
        assert_eq!(
            state.mail.lock().unwrap().ledger.get(&mail_key).map(|e| e.state.as_str()),
            Some("queued"),
            "agent_ended crash must restore mail ledger back to 'queued'"
        );
        let msgs = drain_broadcast(&mut page_rx);
        assert!(
            msgs.iter().any(|m| matches!(
                m,
                HostToPage::Queue(q)
                    if q.session_id == "sess-drop-steer"
                        && q.inflight_steers.is_empty()
                        && q.items.len() == 1
                        && !q.items[0].mid_turn
                        && q.items[0].id == "m-drop-1"
            )),
            "agent_ended crash must broadcast restored normal queued chip: {msgs:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn private_project_containment_exclusive_worktree_overlap_and_lock_contention_fail_closed() {
        let (state, base) = mk_host("posture-guards");
        let priv_parent = base.join("vault-parent");
        let priv_repo = priv_parent.join("secret-app");
        let priv_sub = priv_repo.join("sub");
        let pub_repo = base.join("public-app");
        for d in [&priv_sub, &pub_repo] {
            std::fs::create_dir_all(d).unwrap();
        }
        {
            let mut w = state.workspace.lock().unwrap();
            w.store.projects.push(wire::Project {
                id: "proj-in-vault".into(),
                name: "Secret App".into(),
                folders: vec![priv_repo.display().to_string()],
                private: true,
                ..Default::default()
            });
        }

        // 1. SetFolderPosture(HarnessNative) refused on private project folder, subfolder, AND parent directory!
        for blocked in [&priv_repo, &priv_sub, &priv_parent] {
            assert!(
                state
                    .permissions_op(
                        wire::perms::PermissionsOp::SetFolderPosture {
                            folder: blocked.display().to_string(),
                            posture: wire::perms::SandboxPosture::HarnessNative,
                        },
                        true,
                        None,
                    )
                    .is_err(),
                "HarnessNative must be refused on private path or ancestor {}",
                blocked.display()
            );
        }
        assert!(
            state
                .permissions_op(
                    wire::perms::PermissionsOp::SetFolderPosture {
                        folder: pub_repo.display().to_string(),
                        posture: wire::perms::SandboxPosture::HarnessNative,
                    },
                    true,
                    None,
                )
                .is_ok()
        );

        // 2. Lock contention on `sessions` during `permissions_op(SetChatPosture)` MUST fail closed!
        {
            let _write_guard = state.sessions.write().await;
            assert!(
                state
                    .permissions_op(
                        wire::perms::PermissionsOp::SetChatPosture {
                            session_id: "chat-busy".into(),
                            posture: Some(wire::perms::SandboxPosture::HarnessNative),
                        },
                        true,
                        None,
                    )
                    .is_err(),
                "SetChatPosture must fail closed when sessions lock cannot be acquired"
            );
        }

        // 3. `is_exclusive_secondary_worktree` MUST return false when another live unarchived chat
        //    is inside a subfolder OR in a parent directory above the worktree!
        let wt_parent = base.join("wt-parent");
        let primary = base.join("primary-git");
        let wt = wt_parent.join("feat-wt");
        let wt_sub = wt.join("crates");
        std::fs::create_dir_all(&primary).unwrap();
        std::fs::create_dir_all(&wt_parent).unwrap();
        let git_ok = |dir: &std::path::Path, args: &[&str]| {
            let st = std::process::Command::new("git")
                .current_dir(dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .expect("spawn git");
            assert!(st.success(), "git {args:?} failed");
        };
        git_ok(&primary, &["init", "-b", "main"]);
        std::fs::write(primary.join("f.txt"), "hi\n").unwrap();
        git_ok(&primary, &["add", "."]);
        git_ok(&primary, &["commit", "-m", "init"]);
        git_ok(&primary, &["worktree", "add", "-b", "feat-branch", wt.to_str().unwrap()]);
        std::fs::create_dir_all(&wt_sub).unwrap();

        let mk_entry = |sid: &str, path: &std::path::Path| SessionEntry {
            session_id: SessionId::new(sid.to_owned()),
            agent: wire::AgentId("claude".into()),
            kind: wire::AgentKind::of("claude"),
            folder: wire::Folder {
                path: path.display().to_string(),
                name: "f".into(),
                display: "f".into(),
                branch: None,
            },
            title: None,
            state: SessionState::Idle,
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
            ran_in: None,
            held: None,
            commands_ref: None,
            options_ref: None,
            runtime_posture: None,
        };

        // Exclusive when only this chat uses `wt`.
        *state.sessions.write().await = vec![mk_entry("chat-owner", &wt)];
        assert!(state.is_exclusive_secondary_worktree("chat-owner", &wt, &base));

        // Another live unarchived chat in a SUBFOLDER of `wt` blocks exclusivity!
        *state.sessions.write().await = vec![
            mk_entry("chat-owner", &wt),
            mk_entry("chat-sub", &wt_sub),
        ];
        assert!(!state.is_exclusive_secondary_worktree("chat-owner", &wt, &base));

        // Another live unarchived chat in a PARENT FOLDER above `wt` blocks exclusivity!
        *state.sessions.write().await = vec![
            mk_entry("chat-owner", &wt),
            mk_entry("chat-parent", &wt_parent),
        ];
        assert!(!state.is_exclusive_secondary_worktree("chat-owner", &wt, &base));

        let _ = std::fs::remove_dir_all(&base);
    }
}
