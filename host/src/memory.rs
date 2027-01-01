//! Every agent's conversations in the memory (turns 55 and 56), sent
//! by the installed `dt` client, the the memory service's own client. this app is the only
//! sender for every agent: the Claude Code and Codex memory hooks are removed.
//!
//! - **Where the store is** is the client's own setting, read as it reads it: `DT_SERVICE` in the
//!   environment (the client's override "for a test or a one-off command"), else `service` in its
//!   config (`$DT_CONFIG`, else `~/.config/dt/config.toml`). The chat never sets it. Production has no
//!   override, so it sends where the client's config says; test's instance file sets
//!   `DT_SERVICE=http://127.0.0.1:8711`, an alternate store.
//! - **Whether an instance captures** is its instance file's `PIONEER_CHAT_MEMORY=on` (production's
//!   and test's; anything else set there: off). Not set at all, as in an archive install (no instance
//!  file, the memory session's specified): on when `~/.pioneer/config` names a
//!   Datalake Service (`datalake.address`, or `datalake.here`), off when it names none: there is
//!   nowhere to send. Dev, check and scratch hosts have neither, so nothing is sent.
//!   `--no-memory` and Settings' Memory switch still win.
//! - **The client** is `PIONEER_CHAT_DT`, else `dt` on the PATH (an install's service file puts
//!   `~/.pioneer/bin`, where the memory's release puts `dt`, first). Not found: Settings › Memory says
//!   it is not installed and the sends wait, tried again until it is.
//! - **Our harness's chats** (memory route "this app"): after each turn the chat is written as `dt`'s
//!   pioneer spool document and sent with `dt post --host pioneer`: source `pioneer` (where
//!   `harness run`'s talks are), id `<agent>__chat-<session>`. A send that fails is kept pending in
//!   the host's state and tried again with backoff until it is in, across restarts. Antigravity's chats go the
//!  same way (`antigravity__chat-<session>`). With `agent-memory-label` on ([`spool_host`]) such a post is
//!   labelled with the chat's agent id instead (`--host antigravity`) when the client takes it; our harness's ids
//!   (`harness/<name>`) aren't such a name and stay `pioneer`.
//! - **Codex's and Claude's** (route "this app", labelled `codex` and `claude-code`): after a turn
//!   here, `dt post --host codex|claude-code --from-event` with the agent's own session file (a Stop
//!   event, the form the client reads); and a ten-minute sweep: `dt check --no-sync`, the client's
//!   check (every Claude and Codex piece on the machine against the store, in one call), whose list of
//!   what the store lacks the chat then sends itself,
//!   one session at a time, with `dt sync`. That covers terminal and Zed sessions. Its whole
//!   answer, warnings included, is kept for Settings.
//! - **One sender at a time per session**: within the chat, the end-of-turn send, the retry
//!   of a waiting one and the sweep each hold the session's lock ([`lock_key`]) while they send it.
//! - **The client's own records** (`~/.local/state/dt/<store>/`, or its `state` setting): the chat
//!   uses them.
//! - **The after-switch check** ([`caught_up`], read only): every Claude and Codex piece on disk and
//!   every harness chat against the store; anything not in it up to its end is listed, with how far
//!   behind it is. After each sweep (Settings, Memory) and `--memory-check` (`deploy/memory-check`).
//!
//! The store keeps a cursor and hash chain per session: whatever was sent first, a second send finds
//! the store's cursor at its end and sends nothing; ids and source labels are the ones the store
//! already holds conversations under (the hooks used the same client), so nothing is stored twice.

use std::{path::{Path, PathBuf}, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use wire::{HistoryEvent, SessionEntry};

/// The instance env file's switch: `PIONEER_CHAT_MEMORY=on` captures; anything else set does not;
/// not set, `~/.pioneer/config` decides (it names a Datalake Service or not).
pub const ENV: &str = "PIONEER_CHAT_MEMORY";
/// Where the `dt` client is (default: `dt` on the PATH).
pub const DT_ENV: &str = "PIONEER_CHAT_DT";

/// This instance's capture: on or off (its env file), and the store, as the client finds it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Memory {
    /// The store's address, as the client finds it; `None`: this instance captures nothing.
    pub store: Option<String>,
    pub dt: PathBuf,
    /// The address came from `~/.pioneer/config` (`datalake.*`): the client is told it (`DT_SERVICE`
    /// in its environment), since its own config does not name it.
    pub from_bootstrap: bool,
    /// Why it captures nothing (`store` is `None`), in words for Settings and the log.
    pub off_because: Option<String>,
    /// Whether the client takes an agent's own name, as last found ([`client_takes_open_labels`]); shared by every
    /// clone of this instance's `Memory`.
    pub label_probe: LabelProbe,
    /// Whether the client takes the sweep's one list ([`crate::sweep::m1::takes`]), as last found; shared by every clone.
    pub every_probe: crate::sweep::m1::Probe,
    /// Whether the client has memory's public `dt id` / `dt name` commands, as last found ([`m2::takes`]); shared by every clone.
    pub public_probe: m2::Probe,
    /// `memory-structured-roles` is on: non-human inputs emit
    /// `("mail", "mail")`, `("system", "task_notification")`, and `("system", "system_notice")`
    /// with two-sided `merge = false`. Off: exact legacy `("user", "message")` behavior.
    pub structured_roles: bool,
    /// Optional explicit path to Datalake's `settings-key` file (primarily for isolated tests).
    pub datalake_settings_key_file: Option<PathBuf>,
}

/// Environment variable overriding the path to Datalake's `settings-key` file.
pub const DATALAKE_SETTINGS_KEY_ENV: &str = "PIONEER_DATALAKE_SETTINGS_KEY_FILE";

/// Bearer secret read directly from Datalake's `settings-key` file at call time.
/// Never logged or formatted in plain text.
#[derive(Clone, PartialEq, Eq)]
pub struct DatalakeSecret(String);

impl std::fmt::Debug for DatalakeSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DatalakeSecret(<redacted>)")
    }
}

impl DatalakeSecret {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Return true strictly when `url` targets an HTTP loopback host (`127.0.0.1`, `localhost`, or `[::1]`).
pub fn is_loopback_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    let Some(rest) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some((h, tail)) = after_bracket.split_once(']') else {
            return false;
        };
        if !tail.is_empty() && !tail.starts_with(':') {
            return false;
        }
        h
    } else {
        authority.split(':').next().unwrap_or("")
    };
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

/// Read Datalake's `settings-key` directly from disk at call time (never cached on disk, never logged).
pub fn read_datalake_settings_key(
    explicit: Option<&Path>,
    data_dir: Option<&Path>,
    config_home: Option<&Path>,
) -> Option<DatalakeSecret> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = explicit.filter(|p| !p.as_os_str().is_empty()) {
        candidates.push(p.to_path_buf());
    }
    if let Some(env_path) = std::env::var_os(DATALAKE_SETTINGS_KEY_ENV).filter(|v| !v.is_empty()) {
        candidates.push(PathBuf::from(env_path));
    }
    if let Some(data) = data_dir.filter(|p| !p.as_os_str().is_empty()) {
        candidates.push(data.join("datalake").join("settings-key"));
        candidates.push(data.join("datalake").join("state").join("settings-key"));
    }
    if let Some(home) = config_home.filter(|p| !p.as_os_str().is_empty()) {
        let pdata = home.join(".pioneer").join("data");
        candidates.push(pdata.join("datalake").join("settings-key"));
        candidates.push(pdata.join("datalake").join("state").join("settings-key"));
    }
    for path in candidates {
        if let Ok(raw) = std::fs::read_to_string(&path) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(DatalakeSecret(trimmed.to_owned()));
            }
        }
    }
    None
}

/// What the client's `dt post --help` said about `--host`, for one client file (its path and modified time), and
/// the held labels already logged.
#[derive(Clone, Default)]
pub struct LabelProbe(std::sync::Arc<std::sync::Mutex<ProbeState>>);

#[derive(Default)]
struct ProbeState {
    /// The client file it was found for, and whether it takes an agent's own name.
    found: Option<((PathBuf, Option<std::time::SystemTime>), bool)>,
    /// The reasons already logged (one line each).
    told: std::collections::BTreeSet<String>,
}

impl PartialEq for LabelProbe {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for LabelProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LabelProbe")
    }
}

impl LabelProbe {
    /// One plain line in the log for why a label is held at `pioneer`, once per reason.
    fn tell(&self, why: String) {
        if self.0.lock().unwrap().told.insert(why.clone()) {
            eprintln!("memory: {why}");
        }
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// One setting of the `dt` client's config (`$DT_CONFIG`, else `~/.config/dt/config.toml`).
fn client_setting(key: &str) -> Option<String> {
    let config = std::env::var_os("DT_CONFIG").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(".config/dt/config.toml"));
    let text = std::fs::read_to_string(config).ok()?;
    text.lines().find_map(|l| {
        let l = l.split('#').next()?.trim();
        let (k, v) = l.split_once('=')?;
        (k.trim() == key).then(|| v.trim().trim_matches('"').trim_matches('\'').trim_end_matches('/').to_owned()).filter(|v| !v.is_empty())
    })
}

/// The store's address as the `dt` client finds it: `DT_SERVICE`, else `service` in its config.
pub fn client_address() -> Option<String> {
    if let Some(v) = std::env::var("DT_SERVICE").ok().map(|v| v.trim().trim_end_matches('/').to_owned()).filter(|v| !v.is_empty()) {
        return Some(v);
    }
    client_setting("service")
}

/// The client's records folder for a store, as it finds it: `DT_STATE_DIR`, else `state` in its
/// config, else `~/.local/state/dt`; then the store's key (`http://127.0.0.1:8701` → `127.0.0.1_8701`).
pub fn client_records(store: &str) -> PathBuf {
    let root = std::env::var_os("DT_STATE_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| client_setting("state").map(|s| match s.strip_prefix("~/") { Some(r) => home().join(r), None => PathBuf::from(s) }))
        .unwrap_or_else(|| home().join(".local/state/dt"));
    let bare = store.trim_start_matches("http://").trim_start_matches("https://");
    let key: String = bare.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
    // `dt` folds runs of other characters into one `_`.
    let mut folded = String::new();
    for c in key.chars() {
        if !(c == '_' && folded.ends_with('_')) {
            folded.push(c);
        }
    }
    root.join(folded.trim_matches('_'))
}

/// Where the address came from, in words, for Settings.
pub fn address_source(from_bootstrap: bool) -> &'static str {
    if from_bootstrap {
        "from ~/.pioneer/config (where the Datalake Service is)"
    } else if std::env::var("DT_SERVICE").is_ok_and(|v| !v.trim().is_empty()) {
        "from DT_SERVICE in this instance's file, the memory client's override for tests"
    } else {
        "from the memory client's own config"
    }
}

impl Memory {
    pub fn from_env() -> Self {
        Self::starting(None)
    }

    /// This instance's capture, given where `~/.pioneer/config` says the Datalake Service is. Whether it
    /// captures: `PIONEER_CHAT_MEMORY` when set (`on`, else off); not set, whether the bootstrap file
    /// names a Datalake Service. Where to: `DT_SERVICE` (the client's override), else the bootstrap
    /// file's Datalake Service, else the client's own config.
    pub fn starting(datalake: Option<&str>) -> Self {
        Self::deciding(std::env::var(ENV).ok().as_deref(), datalake)
    }

    fn deciding(switch: Option<&str>, datalake: Option<&str>) -> Self {
        let switch = switch.map(str::trim).filter(|v| !v.is_empty());
        let dt = std::env::var_os(DT_ENV).filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("dt"));
        let (on, off_because) = match switch {
            Some("on") => (true, None),
            Some(_) => (false, Some("this instance's env file doesn't turn capture on")),
            None if datalake.is_some() => (true, None),
            None => (false, Some("~/.pioneer/config names no Datalake Service")),
        };
        let override_ = std::env::var("DT_SERVICE").ok().filter(|v| !v.trim().is_empty());
        let (store, from_bootstrap) = match (on, override_, datalake) {
            (false, _, _) => (None, false),
            (true, Some(_), _) | (true, None, None) => (client_address(), false),
            (true, None, Some(d)) => (Some(d.trim_end_matches('/').to_owned()), true),
        };
        let off_because = match (&store, off_because) {
            (None, None) => Some("the memory client's config names no store".to_owned()),
            (_, w) => w.map(str::to_owned),
        };
        Self { store, dt, from_bootstrap, off_because, ..Default::default() }
    }

    /// The memory client as it would be started now: `PIONEER_CHAT_DT` as given, else `dt` on the
    /// PATH. `None`: not installed.
    pub fn client(&self) -> Option<PathBuf> {
        if self.dt.components().count() > 1 {
            return self.dt.is_file().then(|| self.dt.clone());
        }
        std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(&self.dt)).find(|p| p.is_file())
    }

    /// Why nothing is captured right now, if so: no store (`off_because`), or the client is not
    /// installed, in the words Settings › Agents uses for a missing agent ("not installed (looked for dt)").
    pub fn why_not(&self) -> Option<String> {
        if self.store.is_none() {
            return Some(self.off_because.clone().unwrap_or_else(|| "this instance's env file doesn't turn capture on".into()));
        }
        self.client().is_none().then(|| format!("the memory client is not installed (looked for {})", self.dt.display()))
    }

    /// A client process told the store when it came from the bootstrap file.
    fn tell(&self, cmd: &mut tokio::process::Command) {
        if let (true, Some(s)) = (self.from_bootstrap, &self.store) {
            cmd.env("DT_SERVICE", s);
        }
    }
}

/// The one key a session is sent under, whichever sender sends it: the end-of-turn send,
/// the retry of a waiting send and the sweep each hold its lock while they send it. The agent whose files the memory
/// client sends under `host` keys them itself (AH-H21, step 6: its entry's `memory_keys.lock`; a sub-agent's or a side
/// file's key is its session's); a file no agent keys is its own path.
pub fn lock_key(host: &str, path: &Path) -> String {
    let keyed = crate::agent::families().find_map(|d| d.memory_keys.lock.filter(|_| d.memory_keys.hosts.contains(&host)));
    match keyed {
        Some(lock) => lock(path),
        None => format!("{host}:{}", path.display()),
    }
}

/// [`lock_key`] via the file index (C7): uses the agent's `memory_keys.lock_in` handed its home with
/// the file index, falling back to [`lock_key`].
pub fn lock_key_in(g: &crate::agent::SlotGuard, host: &str, path: &Path) -> String {
    let keyed = crate::agent::families().find(|d| d.memory_keys.lock.is_some() && d.memory_keys.hosts.contains(&host));
    if let Some((d, lock_in)) = keyed.and_then(|d| Some((d, d.memory_keys.lock_in?))) {
        let (h, p) = (g.home(d, &crate::agent::home()), path.to_path_buf());
        if let Ok(k) = g.call(d, crate::agent::Slot::Memory, move || lock_in(&h, &p)) {
            return k;
        }
    }
    lock_key(host, path)
}

/// A harness chat's lock key: its store id (its explorers are sent with it).
pub fn chat_lock_key(id: &str) -> String {
    format!("pioneer:{id}")
}

/// Whether this host captures: its launch allows it (no `--no-memory`, which always wins) and the
/// Memory switch in Settings is on. (And its instance names a store.)
pub fn capturing(launch: bool, setting: bool) -> bool {
    launch && setting
}

/// The store, as Settings and the log name it.
pub fn store_name(store: Option<&str>) -> String {
    match store {
        None => "none: capture is off".into(),
        Some(s) => s.trim_start_matches("http://").to_owned(),
    }
}

/// The store's session id for a chat this app sends from its own record, from its agent's id and the agent's session
/// id: what the agent's entry says (`MemoryKeys::store_id`), else today's rule, [`default_store_id`] ("Bespoke agent
/// code, reviewed", row B4: the entry asked everywhere a store id is built). Every entry that declares one declares
/// today's rule, so each id is as before.
pub fn store_id(agent: &str, session: &str) -> String {
    match crate::agent::by_id(agent).and_then(|d| d.memory_keys.store_id) {
        Some(rule) => rule(agent, session),
        None => default_store_id(agent, session),
    }
}

/// Today's store id for a chat this app sends from its own record: `<agent>__chat-<session>`, the agent's id without
/// what comes before a `/`.
pub fn default_store_id(agent: &str, session: &str) -> String {
    format!("{}__chat-{session}", agent.rsplit('/').next().unwrap_or(agent))
}

/// The id a chat's held icon waits under in the memory: for `pio_*` sessions, their primary `pio_*` ID;
/// for any chat sent from this app's record ([`capture_of`]), its store id ([`store_id`]); for any other chat,
/// its own session id.
pub fn icon_id(entry: &SessionEntry) -> String {
    // Pioneer-owned sessions (`pio_<uuid>`) are always stored under their primary `pio_*` ID,
    // regardless of whether `uniform-memory-capture` is currently toggled on or off (rollback-safe).
    if crate::memory_capture::is_pio_session(&entry.session_id.0) {
        return entry.session_id.0.to_string();
    }
    let def = crate::agent::by_id(&entry.agent.0);
    match def.and_then(|d| capture_of(true, d)) {
        Some(crate::agent::Capture::Record { .. }) => store_id(&entry.agent.0, &entry.agent_session_id().0),
        _ => entry.session_id.0.to_string(),
    }
}

/// One message as the store reads it: who said it (`user`, `assistant`, `tool`: the same roles and
/// kinds the client's Claude and Codex readers give), what it is (`message`, `response`, `thinking`,
/// `tool_call`, `result`), and its parts: text, or bytes (an image, a file) the client keeps as assets.
#[derive(Debug, Clone, PartialEq)]
pub struct Msg {
    pub role: String,
    pub kind: String,
    pub parts: Vec<Value>,
    pub ts: String,
}

impl Msg {
    /// The row's `text` in the spool: plain text when it is only text (as it always was), else its
    /// parts, which the client's Pioneer reader turns into text and asset markers.
    pub fn text(&self) -> Value {
        if self.parts.iter().all(|p| p.get("type").and_then(|t| t.as_str()) == Some("text")) {
            Value::String(self.parts.iter().filter_map(|p| p.get("text").and_then(|t| t.as_str())).collect())
        } else {
            Value::Array(self.parts.clone())
        }
    }

    pub fn plain(&self) -> String {
        self.parts.iter().filter_map(|p| p.get("text").and_then(|t| t.as_str())).collect()
    }
}

/// Where a chat's recorded attachments are: pasted images (`<state>/images`) and attached files'
/// bytes (`<state>/uploads`).
#[derive(Debug, Clone, Default)]
pub struct Kept {
    pub images: PathBuf,
    pub uploads: PathBuf,
}

impl Kept {
    pub fn under(state_dir: &Path) -> Self {
        Self { images: state_dir.join("images"), uploads: state_dir.join("uploads") }
    }
}

fn b64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// One of the person's blocks as a part: text; an image's or a file's bytes (as the client's
/// readers find them in Claude's and Codex's files); a linked file named.
fn user_part(content: &Value, session: &str, kept: &Kept) -> Option<Value> {
    match content.get("type").and_then(|t| t.as_str()) {
        Some("text") => Some(json!({ "type": "text", "text": content.get("text").and_then(|t| t.as_str()).unwrap_or("") })),
        Some("image") => {
            let mime = content.get("mimeType").and_then(|m| m.as_str()).unwrap_or("image/png");
            let data = content.get("data").and_then(|d| d.as_str()).filter(|d| !d.is_empty()).map(str::to_owned).or_else(|| {
                let file = content.pointer("/_meta/agentChat/image").and_then(|f| f.as_str())?;
                std::fs::read(kept.images.join(file)).ok().map(|b| b64(&b))
            })?;
            Some(json!({ "type": "image", "source": { "data": data, "media_type": mime } }))
        }
        Some("resource") => {
            let r = content.get("resource")?;
            let uri = r.get("uri").and_then(|u| u.as_str()).unwrap_or("");
            let name = uri.rsplit('/').next().unwrap_or(uri).replace("%20", " ");
            let mime = r.get("mimeType").and_then(|m| m.as_str()).unwrap_or("application/octet-stream");
            if let Some(t) = r.get("text").and_then(|t| t.as_str()) {
                return Some(json!({ "type": "text", "text": format!("\n[file {name}]\n{t}") }));
            }
            let blob = r.get("blob").and_then(|b| b.as_str()).filter(|b| !b.is_empty()).map(str::to_owned).or_else(|| {
                // The record keeps no bytes; the upload does (`uploads/<session>/<sha>/<name>`).
                let dir = kept.uploads.join(crate::attach::session_dir(session));
                std::fs::read_dir(dir).ok()?.flatten().map(|d| d.path().join(&name)).find(|p| p.is_file()).and_then(|p| std::fs::read(p).ok()).map(|b| b64(&b))
            });
            Some(match blob {
                Some(data) => json!({ "type": "document", "source": { "data": data, "media_type": mime } }),
                None => json!({ "type": "text", "text": format!("\n[file {name}]") }),
            })
        }
        Some("resource_link") => {
            let uri = content.get("uri").and_then(|u| u.as_str()).unwrap_or("");
            Some(json!({ "type": "text", "text": format!("\n[file {uri}]") }))
        }
        _ => None,
    }
}

/// The messages of a session's recorded events, in the store's roles and kinds.
pub fn messages_with(events: &[HistoryEvent], session: &str, kept: &Kept) -> Vec<Msg> {
    messages_with_roles(events, session, kept, false)
}

pub fn messages_with_roles(events: &[HistoryEvent], session: &str, kept: &Kept, structured_roles: bool) -> Vec<Msg> {
    let mut b = Msgs::new_with_roles(session, kept, false, structured_roles);
    for e in events {
        b.feed(e);
    }
    b.finish()
}

/// How many messages [`messages_with`] makes of a session's record, read from the file one event at a time:
/// never the whole record in memory.
pub fn count_messages(transcripts: &crate::transcript::Transcripts, record: &str, session: &str, kept: &Kept) -> usize {
    count_messages_with_roles(transcripts, record, session, kept, false)
}

pub fn count_messages_with_roles(
    transcripts: &crate::transcript::Transcripts,
    record: &str,
    session: &str,
    kept: &Kept,
    structured_roles: bool,
) -> usize {
    let mut b = Msgs::new_with_roles(session, kept, true, structured_roles);
    transcripts.for_each(record, |e| b.feed(&e));
    b.count()
}

/// [`messages_with`], one event at a time. Counting only, it keeps the last message (what the next one may
/// run on into) and counts the rest.
pub struct Msgs<'a> {
    session: &'a str,
    kept: &'a Kept,
    out: Vec<Msg>,
    last_mergeable: bool,
    structured_roles: bool,
    counting: bool,
    counted: usize,
}

impl<'a> Msgs<'a> {
    pub fn new(session: &'a str, kept: &'a Kept, counting: bool) -> Self {
        Self::new_with_roles(session, kept, counting, false)
    }

    pub fn new_with_roles(session: &'a str, kept: &'a Kept, counting: bool, structured_roles: bool) -> Self {
        Self { session, kept, out: Vec::new(), last_mergeable: false, structured_roles, counting, counted: 0 }
    }

    fn push(&mut self, role: &str, kind: &str, part: Value, ts: &str, merge: bool) {
        let out = &mut self.out;
        // Two-sided merge guard (Lock-In #4): never merge into a non-mergeable prior row,
        // and never merge a non-mergeable incoming row into a prior row.
        if merge && self.last_mergeable {
            if let Some(last) = out.last_mut() {
                if last.role == role && last.kind == kind {
                    // Text runs on into the text before it; bytes are a part of their own.
                    match (last.parts.last_mut(), part.get("type").and_then(|t| t.as_str())) {
                        (Some(prev), Some("text")) if prev.get("type").and_then(|t| t.as_str()) == Some("text") => {
                            let joined = format!("{}{}", prev["text"].as_str().unwrap_or(""), part["text"].as_str().unwrap_or(""));
                            prev["text"] = Value::String(joined);
                        }
                        _ => last.parts.push(part),
                    }
                    return;
                }
            }
        }
        out.push(Msg { role: role.into(), kind: kind.into(), parts: vec![part], ts: ts.into() });
        self.last_mergeable = merge;
        if self.counting && out.len() > 1 {
            let done = out.len() - 1;
            self.counted += out.drain(..done).filter(|m| !(m.role == "meta" && m.kind == "turn_end")).count();
        }
    }

    pub fn feed(&mut self, e: &HistoryEvent) {
        let (session, kept) = (self.session, self.kept);
        let text = |t: &str| json!({ "type": "text", "text": t });
        if e.turn_end.is_some() {
            self.push("meta", "turn_end", Value::Null, "", false);
            if let Some(m) = self.out.last_mut() {
                m.parts.clear();
            }
            return;
        }
        let Some(n) = &e.update else { return };
        let ts = wire::at_of(n).map(|ms| crate::rfc3339((ms / 1000.0) as i64)).unwrap_or_default();
        let v = serde_json::to_value(&n.update).unwrap_or(Value::Null);
        if let agent_client_protocol_schema::v1::SessionUpdate::UserMessageChunk(chunk) = &n.update {
            let (role, msg_kind, merge) = crate::memory_capture::normalize::classify_user_chunk(chunk, self.structured_roles);
            if let Some(part) = v.get("content").and_then(|c| user_part(c, session, kept)) {
                self.push(role, msg_kind, part, &ts, merge);
            }
            return;
        }
        let kind = v.get("sessionUpdate").and_then(|k| k.as_str()).unwrap_or("");
        let t = v.pointer("/content/text").and_then(|t| t.as_str()).unwrap_or("");
        match kind {
            "agent_message_chunk" => self.push("assistant", "response", text(t), &ts, true),
            "agent_thought_chunk" => self.push("assistant", "thinking", text(t), &ts, true),
            "tool_call" => {
                let title = v.get("title").and_then(|t| t.as_str()).unwrap_or("");
                let input = v.get("rawInput").map(|i| i.to_string()).unwrap_or_default();
                self.push("assistant", "tool_call", text(&format!("{title}: {input}")), &ts, false)
            }
            "tool_call_update" => {
                let status = v.get("status").and_then(|s| s.as_str()).unwrap_or("");
                if status == "completed" || status == "failed" {
                    // A picture the host kept goes as it came: its bytes put back.
                    let output = match v.get("rawOutput") {
                        Some(Value::String(s)) => s.clone(),
                        Some(o) => {
                            let mut o = o.clone();
                            if !kept.images.as_os_str().is_empty() && !self.counting {
                                crate::toolimages::restore(&mut o, &kept.images);
                            }
                            o.to_string()
                        }
                        None => String::new(),
                    };
                    self.push("tool", "result", text(&output), &ts, false)
                }
            }
            _ => {}
        }
    }

    /// The messages; the turn-end markers only separate merges, they are not messages.
    pub fn finish(mut self) -> Vec<Msg> {
        self.out.retain(|m| !(m.role == "meta" && m.kind == "turn_end"));
        self.out
    }

    pub fn count(self) -> usize {
        self.counted + self.out.iter().filter(|m| !(m.role == "meta" && m.kind == "turn_end")).count()
    }
}

/// (role, kind, text, ts) messages from a session's recorded events (their text only).
pub fn messages(events: &[HistoryEvent]) -> Vec<(String, String, String, String)> {
    messages_with(events, "", &Kept::default()).into_iter().map(|m| (m.role.clone(), m.kind.clone(), m.plain(), m.ts)).collect()
}

/// What a spool says about its session, as the client's readers say it for Claude's and Codex's
/// (the store's four questions: a child? a side file? who is talking? bytes?).
#[derive(Debug, Clone, PartialEq)]
pub struct Answers {
    /// `conversation` (a person talking in Pioneer chat) or `sub-agent` (an explorer it sent).
    pub kind: &'static str,
    /// The store id of the session it was started in; empty for a chat.
    pub parent: String,
    pub is_subagent: bool,
}

/// One of our harness's chats as `dt`'s pioneer spool document: its id, title and project, what it
/// is (kind, parent, `is_subagent`), and its messages with their bytes.
pub fn spool(entry: &SessionEntry, events: &[HistoryEvent], kept: &Kept) -> Value {
    // A rewound chat is sent as the conversation its agent goes on in.
    spool_of(&store_id(&entry.agent.0, &entry.agent_session_id().0), &entry.shown_name(), &entry.folder.path, &entry.session_id.0,
        &Answers { kind: "conversation", parent: String::new(), is_subagent: false }, events, kept)
}

/// The store's id for a chat's sub-agent: `<chat id>__subagents__<its session>`, as Claude's are
/// named under their session.
pub fn child_id(parent_id: &str, child: &str) -> String {
    let c: String = child.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    format!("{parent_id}__subagents__{c}")
}

pub fn spool_of(id: &str, title: &str, project: &str, session: &str, answers: &Answers, events: &[HistoryEvent], kept: &Kept) -> Value {
    spool_of_msgs(id, title, project, answers, messages_with(events, session, kept))
}

/// A record's messages, read from its file one event at a time (never the whole record in memory).
pub fn messages_of(transcripts: &crate::transcript::Transcripts, record: &str, session: &str, kept: &Kept) -> Vec<Msg> {
    messages_of_with_roles(transcripts, record, session, kept, false)
}

pub fn messages_of_with_roles(
    transcripts: &crate::transcript::Transcripts,
    record: &str,
    session: &str,
    kept: &Kept,
    structured_roles: bool,
) -> Vec<Msg> {
    let mut b = Msgs::new_with_roles(session, kept, false, structured_roles);
    transcripts.for_each(record, |e| b.feed(&e));
    b.finish()
}

pub fn spool_of_msgs(id: &str, title: &str, project: &str, answers: &Answers, msgs: Vec<Msg>) -> Value {
    let msgs: Vec<Value> = msgs
        .into_iter()
        .map(|m| json!({ "role": m.role, "kind": m.kind, "text": m.text(), "ts": m.ts }))
        .collect();
    json!({
        "id": id,
        "title": title,
        "project": project,
        "kind": answers.kind,
        "parent": answers.parent,
        "is_subagent": answers.is_subagent,
        "messages": msgs,
    })
}

/// Run `dt` against this instance's store; its answer, or why not.
async fn dt(mem: &Memory, args: &[&str], stdin: Option<String>) -> Result<String, String> {
    dt_status(mem, args, stdin).await.map_err(|(_, e)| e)
}

/// [`dt`], with its exit code when it ran and failed.
async fn dt_status(mem: &Memory, args: &[&str], stdin: Option<String>) -> Result<String, (Option<i32>, String)> {
    dt_status_env(mem, args, stdin, &[]).await
}

/// [`dt_status`], with `env` set on the client's command (the memory service's own flags for a call that needs one).
async fn dt_status_env(mem: &Memory, args: &[&str], stdin: Option<String>, env: &[(&str, &str)]) -> Result<String, (Option<i32>, String)> {
    mem.store.as_deref().ok_or_else(|| (None, "this instance doesn't capture".to_owned()))?;
    dt_run(mem, args, stdin, env, Duration::from_secs(300), "dt took over 5 minutes").await
}

/// The client's command for `args`, whether or not this instance captures: its answer (stdout then stderr), or its exit
/// code and the same text; `late` when it takes longer than `limit`.
async fn dt_run(mem: &Memory, args: &[&str], stdin: Option<String>, env: &[(&str, &str)], limit: Duration, late: &str) -> Result<String, (Option<i32>, String)> {
    let no = |e: String| (None, e);
    let mut cmd = tokio::process::Command::new(&mem.dt);
    // The store and the records are the client's own settings (its environment and config); set here
    // only when the address came from ~/.pioneer/config.
    mem.tell(&mut cmd);
    cmd.envs(env.iter().copied());
    cmd.args(args).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    cmd.kill_on_drop(true);
    let mut child = {
        let mut attempt = 0u8;
        loop {
            match cmd.spawn() {
                Ok(c) => break c,
                Err(e) if e.raw_os_error() == Some(26) && attempt < 8 => {
                    // Transient Linux ETXTBSY when a concurrent thread forks while a script is written.
                    attempt += 1;
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
                Err(e) => return Err(no(format!("{} could not start: {e}", mem.dt.display()))),
            }
        }
    };
    if let Some(mut input) = child.stdin.take() {
        if let Some(s) = stdin {
            let _ = input.write_all(s.as_bytes()).await;
        }
    }
    let out = tokio::time::timeout(limit, child.wait_with_output()).await.map_err(|_| no(late.to_owned()))?.map_err(|e| no(e.to_string()))?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)).trim().to_owned();
    if out.status.success() { Ok(text) } else { Err((out.status.code(), text)) }
}

/// [`dt_status`], for the sweep's call of memory's client (`crate:sweep:m1`), with the memory service's flag for it.
pub async fn dt_status_pub(mem: &Memory, args: &[&str], stdin: Option<String>, env: &[(&str, &str)]) -> Result<String, (Option<i32>, String)> {
    dt_status_env(mem, args, stdin, env).await
}

/// Where one of our harness's chats' spool document is written.
pub fn spool_path(state_dir: &Path, id: &str) -> PathBuf {
    state_dir.join("memory").join("pioneer").join(format!("{id}.json"))
}

/// One of our harness's chats: its spool document written under the host's state, then sent; then
/// each of its finished or running sub-agents (the explorer) as a child of it.
pub async fn send_chat(mem: &Memory, state_dir: &Path, entry: &SessionEntry, transcripts: &crate::transcript::Transcripts, children: &[(String, String)]) -> Result<String, String> {
    let kept = Kept::under(state_dir);
    // A rewound chat is sent as the conversation its agent goes on in.
    let id = store_id(&entry.agent.0, &entry.agent_session_id().0);
    let msgs = messages_of_with_roles(transcripts, &entry.session_id.0, &entry.session_id.0, &kept, mem.structured_roles);
    let doc = spool_of_msgs(&id, &entry.shown_name(), &entry.folder.path, &Answers { kind: "conversation", parent: String::new(), is_subagent: false }, msgs);
    let file = write_spool(state_dir, &id, &doc)?;
    drop(doc);
    let mut out = send_spool(mem, &file, &entry.agent.0).await.map(|a| format!("{id}: {a}"))?;
    for (child, title) in children {
        let cid = child_id(&id, child);
        let msgs = messages_of_with_roles(transcripts, child, child, &kept, mem.structured_roles);
        let cdoc = spool_of_msgs(&cid, title, &entry.folder.path, &Answers { kind: "sub-agent", parent: id.clone(), is_subagent: true }, msgs);
        let cfile = write_spool(state_dir, &cid, &cdoc)?;
        drop(cdoc);
        let a = send_spool(mem, &cfile, &entry.agent.0).await?;
        out.push_str(&format!("\n{cid}: {a}"));
    }
    Ok(out)
}

/// An earlier branch of one of our harness's chats, as its own conversation: `id` (the store id
/// of the agent session it was), the chat's name, its whole record when it was rewound (`record`), read one
/// event at a time.
pub async fn send_branch(mem: &Memory, state_dir: &Path, entry: &SessionEntry, id: &str, transcripts: &crate::transcript::Transcripts, record: &str) -> Result<String, String> {
    let kept = Kept::under(state_dir);
    let msgs = messages_of_with_roles(transcripts, record, &entry.session_id.0, &kept, mem.structured_roles);
    let doc = spool_of_msgs(id, &entry.shown_name(), &entry.folder.path, &Answers { kind: "conversation", parent: String::new(), is_subagent: false }, msgs);
    let file = write_spool(state_dir, id, &doc)?;
    drop(doc);
    send_spool(mem, &file, &entry.agent.0).await.map(|a| format!("{id}: {a}"))
}

fn write_spool(state_dir: &Path, id: &str, doc: &Value) -> Result<PathBuf, String> {
    let file = spool_path(state_dir, id);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&file, serde_json::to_string(doc).unwrap_or_default()).map_err(|e| e.to_string())?;
    Ok(file)
}

/// A spool document already written, sent, labelled as [`spool_host`] picks for the chat's agent (`agent`: its
/// entry's agent id; empty when not known). A post refused for its label (argparse's exit 2 on `--host`: a client that
/// said it takes an agent's own name but doesn't) is sent again at once as `pioneer`, and that client is then held to
/// `pioneer`, so capture never stops.
pub async fn send_spool(mem: &Memory, file: &Path, agent: &str) -> Result<String, String> {
    let path = file.display().to_string();
    let host = spool_host(mem, agent).await;
    if host == PIONEER_LABEL {
        return dt(mem, &["post", "--host", PIONEER_LABEL, &path], None).await;
    }
    match dt_status(mem, &["post", "--host", &host, &path], None).await {
        Err((code, e)) if refused_label(code, &e) => {
            if let Some(found) = mem.label_probe.0.lock().unwrap().found.as_mut() {
                found.1 = false;
            }
            mem.label_probe.tell(format!("a chat's label held at pioneer: the memory client {} refused --host {host} ({}); sent again as pioneer, and pioneer from now on for this client",
                mem.dt.display(), e.lines().find(|l| l.contains("argument --host")).unwrap_or("exit 2").trim()));
            dt(mem, &["post", "--host", PIONEER_LABEL, &path], None).await
        }
        r => r.map_err(|(_, e)| e),
    }
}

/// The label every spool post had before, and still has with `agent-memory-label` off.
pub const PIONEER_LABEL: &str = "pioneer";
/// What `dt post --help` shows while `--host` is a fixed list of choices (today's three, `{claude-code,codex,pioneer}`):
/// argparse writes choices in braces.
pub const FIXED_CHOICES: &str = "--host {";

/// Whether `label` is one the memory client keeps for its own readers: `side` (its side files), and every label an
/// agent's entry has the client read from that agent's own files (its `memory_keys.hosts`, and its route's label when
/// it keeps a file of its own).
fn kept_by_the_client(declared: bool, label: &str) -> bool {
    label == "side"
        || crate::agent::families().any(|d| {
            d.memory_keys.hosts.contains(&label) || matches!(capture_of(declared, d), Some(crate::agent::Capture::OwnFiles { label: own }) if own == label)
        })
}

/// Whether `name` has the shape of a label the memory client takes for a spool (its `AGENT_LABEL`,
/// `^[a-z0-9][a-z0-9_-]{0,63}$`).
fn label_shaped(name: &str) -> bool {
    let mut chars = name.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let rest_ok = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    first_ok && rest_ok && name.len() <= 64
}

/// An agent id as a label the memory client takes for a spool (its `AGENT_LABEL`, `^[a-z0-9][a-z0-9_-]{0,63}$`), not
/// one it keeps for its own readers ([`kept_by_the_client`]); else `None`.
pub fn agent_label(agent: &str) -> Option<&str> {
    (label_shaped(agent) && !kept_by_the_client(false, agent)).then_some(agent)
}

/// The one seam of `agents-declare-route-and-label` (rule 8; "Bespoke agent code, reviewed", kind 1, B3): how a chat of
/// `def` reaches the memory and the label it declares. On (`declared`): what its entry declares
/// ([`agent_slots::MemoryKeys::capture`]; none: not captured). Off: worked out from the entry's shape, as before: no
/// history slot means this app's record, else its own files under its route's label; a route "not yet", none.
pub fn capture_of(declared: bool, def: &crate::agent::AgentDef) -> Option<crate::agent::Capture> {
    if declared {
        return def.memory_keys.capture;
    }
    match def.memory {
        crate::agent::MemoryRoute::Host { label, .. } if def.history.is_none() => Some(crate::agent::Capture::Record { label, called: def.memory_keys.called }),
        crate::agent::MemoryRoute::Host { label, .. } => Some(crate::agent::Capture::OwnFiles { label }),
        crate::agent::MemoryRoute::NotYet(_) => None,
    }
}

/// [`capture_of`] for the agent of a chat, by its kind; `None` when no entry has it (a removed agent's).
pub fn capture_of_kind(declared: bool, kind: wire::AgentKind) -> Option<crate::agent::Capture> {
    crate::agent::of_kind(kind).and_then(|d| capture_of(declared, d))
}

/// The name a spool post for a chat of `agent` (its entry's id) goes under where and the memory client take an
/// agent's own name, before the client is asked (B19): off, the agent's id when it is such a name ([`agent_label`]: our
/// harness's `harness/<name>` is not, by its `/`); on, the label its entry declares for chats sent from this app's
/// record, when it is such a name and not `pioneer` (our harness declares `pioneer`); no entry, none. `None`: `pioneer`.
pub fn open_name(declared: bool, agent: &str) -> Option<&str> {
    if !declared {
        return agent_label(agent);
    }
    match crate::agent::by_id(agent).and_then(|d| capture_of(true, d)) {
        Some(crate::agent::Capture::Record { label, .. }) if label != PIONEER_LABEL && label_shaped(label) && !kept_by_the_client(true, label) => Some(label),
        _ => None,
    }
}

/// The label a spool post goes under: `pioneer` with the flag off; on, the agent's own id when it is a label the
/// client takes ([`agent_label`]) and the client takes such names (`client_takes`), else `pioneer`.
pub fn label_for<'a>(open: bool, agent: &'a str, client_takes: bool) -> &'a str {
    label_for_in(open, false, agent, client_takes)
}

/// [`label_for`], the name from [`open_name`] (`declared`: `agents-declare-route-and-label` is on).
pub fn label_for_in(open: bool, declared: bool, agent: &str, client_takes: bool) -> &str {
    match (open, open_name(declared, agent)) {
        (true, Some(name)) if client_takes => name,
        _ => PIONEER_LABEL,
    }
}

/// Whether `dt post --help` (its exit status and answer) says the client takes an agent's own name for `--host`: it
/// ran, it has `--host`, and `--host` is not a fixed list of choices (today's three, before the client's open label).
pub fn help_takes_open_labels(ran: bool, help: &str) -> bool {
    ran && help.contains("--host") && !help.contains(FIXED_CHOICES)
}

/// A post refused for its `--host` (argparse: exit 2, "argument --host: invalid choice" or the client's own "not an
/// agent name").
pub fn refused_label(code: Option<i32>, answer: &str) -> bool {
    code == Some(2) && answer.contains("argument --host")
}

/// The `--host` label of one spool post for a chat of `agent`: the agent's declared label when the memory client
/// accepts open agent labels, otherwise `pioneer` (each reason logged once).
pub async fn spool_host(mem: &Memory, agent: &str) -> String {
    if open_name(true, agent).is_none() {
        match crate::agent::by_id(agent).and_then(|d| d.memory_keys.capture) {
            Some(crate::agent::Capture::OwnFiles { .. }) => {}
            Some(c) if c.label() == PIONEER_LABEL => {}
            Some(c) => mem.label_probe.tell(format!("a chat's label held at pioneer: its agent {agent:?} declares the label {:?}, which is not one the memory takes for chats sent from this app's record (lowercase letters, digits, '-' or '_'; not one the memory client reads from an agent's own files, nor side)", c.label())),
            None => mem.label_probe.tell(format!("a chat's label held at pioneer: its agent {agent:?} declares no route to the memory")),
        }
        return PIONEER_LABEL.to_owned();
    }
    let takes = client_takes_open_labels(mem).await;
    label_for_in(true, true, agent, takes).to_owned()
}

/// The label the next spool post for a chat of `agent` would go under, from what is known now, without asking the client
/// (what Settings › Memory shows).
pub fn spool_host_now(mem: &Memory, agent: &str) -> String {
    let takes = mem.client().is_some_and(|client| {
        let key = (client.clone(), std::fs::metadata(&client).and_then(|m| m.modified()).ok());
        matches!(&mem.label_probe.0.lock().unwrap().found, Some((k, true)) if *k == key)
    });
    label_for_in(true, true, agent, takes).to_owned()
}

/// Whether this instance's memory client takes an agent's own name for `dt post --host`: asked once per client file
/// (its path and modified time; again when either changes) with `dt post --help`, in the Gateway's environment (where
/// the client reads `DT_FLAG_OPEN_AGENT_LABEL`).
pub async fn client_takes_open_labels(mem: &Memory) -> bool {
    let Some(client) = mem.client() else { return false };
    let key = (client.clone(), std::fs::metadata(&client).and_then(|m| m.modified()).ok());
    if let Some((k, takes)) = &mem.label_probe.0.lock().unwrap().found {
        if *k == key {
            return *takes;
        }
    }
    let (ran, help) = match dt_status(mem, &["post", "--help"], None).await {
        Ok(t) => (true, t),
        Err((_, e)) => (false, e),
    };
    let takes = help_takes_open_labels(ran, &help);
    mem.label_probe.0.lock().unwrap().found = Some((key, takes));
    if takes {
        eprintln!("memory: the memory client {} takes an agent's own name: chats it sends from their record are labelled with their agent", client.display());
    } else {
        let why = if !ran { "its post --help did not answer".to_owned() } else if help.contains(FIXED_CHOICES) { "its --host is a fixed list of choices".to_owned() } else { "its post --help names no --host".to_owned() };
        mem.label_probe.tell(format!("chats' labels held at pioneer: the memory client {} doesn't take an agent's own name ({why})", client.display()));
    }
    takes
}

/// An agent's own file after a turn here, given to the client as a Stop event: the whole session it
/// belongs to.
pub async fn send_file(mem: &Memory, dt_host: &str, file: &Path) -> Result<String, String> {
    let event = json!({ "transcript_path": file.display().to_string(), "hook_event_name": "Stop" }).to_string();
    dt(mem, &["post", "--host", dt_host, "--from-event"], Some(event)).await
}

/// One piece the sweep found the store lacks or is behind on, as `dt check` lists it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SweepPiece {
    pub id: String,
    pub host: String,
    pub path: String,
    pub store_count: u64,
}

impl SweepPiece {
    pub fn key(&self) -> String {
        lock_key(&self.host, Path::new(&self.path))
    }

    /// [`Self::key`] at the seam of `agent-file-index` ([`lock_key_in`]).
    pub fn key_in(&self, g: &crate::agent::SlotGuard) -> String {
        lock_key_in(g, &self.host, Path::new(&self.path))
    }
}

/// Whose session a name is for: a harness chat's store id, or an agent's own file (its id as the
/// memory client reads it: `<project>__<session>` for Claude, the rollout's path for Codex).
#[derive(Debug, Clone, PartialEq)]
pub enum NameFor {
    Session(String),
    File { host: String, path: PathBuf },
}

/// A name the person gave a chat, sent exclusively via memory's public `dt name` command (`m2`; embedded Python
/// fallback retired by). Returns the session's store id, or `(known_id, why)`.
pub async fn give_name(mem: &Memory, target: &NameFor, name: &str) -> Result<String, (String, String)> {
    let known = match target {
        NameFor::Session(id) => id.clone(),
        NameFor::File { .. } => String::new(),
    };
    if let Err(why) = m2::takes(mem).await {
        return Err((known, why));
    }
    m2::give_name(mem, target, name)
        .await
        .map_err(|(id, e)| (if id.is_empty() { known } else { id }, e))
}

/// One of the host's harness chats (or its explorer), as the after-switch check reads it: its store
/// id, what it is, and the rows its spool holds.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatRows {
    pub id: String,
    pub what: String,
    pub rows: usize,
}

/// The rows each harness chat (and each explorer it sent) would send now, as [`send_chat`] writes them (`declared`:
/// `agents-declare-route-and-label`, for what the chat is called).
pub fn chat_rows(state_dir: &Path, entry: &SessionEntry, events: &[HistoryEvent], children: &[(String, String, Vec<HistoryEvent>)], declared: bool) -> Vec<ChatRows> {
    let kept = Kept::under(state_dir);
    let id = store_id(&entry.agent.0, &entry.agent_session_id().0);
    let mut out = vec![ChatRows { id: id.clone(), what: called(declared, entry).into(), rows: messages_with(events, &entry.session_id.0, &kept).len() }];
    for (child, _, ev) in children {
        out.push(ChatRows { id: child_id(&id, child), what: "its explorer".into(), rows: messages_with(ev, child, &kept).len() });
    }
    out
}

/// What memory's reports call a chat this app sends from its own record: its agent's words (step 6), the first
/// agent's that has them for a chat whose agent has none (a removed agent's). With `agents-declare-route-and-label` on
/// (`declared`, B18): the words its own agent declares ([`capture_of`]), else "chat"; never another agent's.
fn called(declared: bool, e: &SessionEntry) -> &'static str {
    if declared {
        return match capture_of_kind(true, e.kind) {
            Some(crate::agent::Capture::Record { called, .. }) if !called.is_empty() => called,
            _ => "chat",
        };
    }
    let words = |d: &crate::agent::AgentDef| Some(d.memory_keys.called).filter(|w| !w.is_empty());
    crate::agent::of_kind(e.kind).and_then(words).or_else(|| crate::agent::AGENTS.iter().find_map(|d| words(d))).unwrap_or("chat")
}

/// Every chat in a session list this app sends from its own record ([`capture_of`]; `declared`:
/// `agents-declare-route-and-label` is on), with its explorers, as [`chat_rows`].
pub fn harness_chat_rows(state_dir: &Path, transcripts: &crate::transcript::Transcripts, entries: &[SessionEntry], declared: bool) -> Vec<ChatRows> {
    harness_chat_rows_with_roles(state_dir, transcripts, entries, declared, false)
}

pub fn harness_chat_rows_with_roles(
    state_dir: &Path,
    transcripts: &crate::transcript::Transcripts,
    entries: &[SessionEntry],
    declared: bool,
    structured_roles: bool,
) -> Vec<ChatRows> {
    let mut out = Vec::new();
    // Each record counted as it is read, one event at a time (never a whole record in memory).
    let kept = Kept::under(state_dir);
    for e in entries.iter().filter(|e| {
        crate::memory_capture::is_pio_session(&e.session_id.0)
            || capture_of_kind(declared, e.kind).is_some_and(|c| c.from_record())
    }) {
        let is_pio = crate::memory_capture::is_pio_session(&e.session_id.0);
        let id = if is_pio {
            e.session_id.0.to_string()
        } else {
            store_id(&e.agent.0, &e.agent_session_id().0)
        };
        out.push(ChatRows { id: id.clone(), what: called(declared, e).into(), rows: count_messages_with_roles(transcripts, e.session_id.0.as_ref(), &e.session_id.0, &kept, structured_roles) });
        for c in &e.subagents {
            let child = c.session_id.0.to_string();
            if !transcripts.exists(&child) || transcripts.page(&child, None, None, 1).0.is_empty() {
                continue;
            }
            out.push(ChatRows { id: child_id(&id, &child), what: "its explorer".into(), rows: count_messages_with_roles(transcripts, &child, &child, &kept, structured_roles) });
        }
        // Its earlier branches, each its own conversation in the memory.
        for (idx, b) in e.branches.iter().enumerate() {
            let rows = count_messages_with_roles(transcripts, &b.record, &e.session_id.0, &kept, structured_roles);
            let bid = if is_pio {
                crate::memory_capture::branch_store_id(&e.session_id.0, idx)
            } else {
                store_id(&e.agent.0, &b.agent_session.0)
            };
            out.push(ChatRows { id: bid, what: format!("{} (an earlier branch)", called(declared, e)), rows });
        }
    }
    out
}

/// The same, from a host's state on disk (its `sessions.json` and transcripts), read only.
pub fn harness_chat_rows_in(state_dir: &Path, declared: bool) -> Vec<ChatRows> {
    harness_chat_rows_in_with_roles(state_dir, declared, false)
}

pub fn harness_chat_rows_in_with_roles(state_dir: &Path, declared: bool, structured_roles: bool) -> Vec<ChatRows> {
    let entries: Vec<SessionEntry> = entries_in(state_dir);
    harness_chat_rows_with_roles(state_dir, &crate::transcript::Transcripts::new(state_dir.join("transcripts")), &entries, declared, structured_roles)
}

/// A host's session list on disk (its `sessions.json`), read only.
pub fn entries_in(state_dir: &Path) -> Vec<SessionEntry> {
    std::fs::read_to_string(state_dir.join("sessions.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// What the after-switch check's pieces are, in words, from the agents' entries (step 6): the agents whose own files
/// memory keys (in the order of their "always" answers, as before), then the chats this app sends from its record.
/// With `agents-declare-route-and-label` on (`declared`, B18): the agents memory's client reads the own files of
/// ([`capture_of`]), then each kind of chat this app sends from its record, in its own agent's words.
fn pieces_words(declared: bool) -> String {
    if declared {
        let families: Vec<&crate::agent::AgentDef> = crate::agent::families().collect();
        let files: Vec<&str> = families.iter().rev().filter(|d| matches!(capture_of(true, d), Some(crate::agent::Capture::OwnFiles { .. }))).map(|d| d.look.name).collect();
        let mut chats: Vec<String> = Vec::new();
        for d in &families {
            if let Some(crate::agent::Capture::Record { called, .. }) = capture_of(true, d) {
                let w = format!("{}s", if called.is_empty() { "chat" } else { called });
                if !chats.contains(&w) {
                    chats.push(w);
                }
            }
        }
        return format!("{} conversations on disk, their sub-agents and side files, {}", files.join(" and "), chats.join(" and "));
    }
    let files: Vec<&str> = crate::agent::families().collect::<Vec<_>>().into_iter().rev().filter(|d| d.memory_keys.lock.is_some()).map(|d| d.look.name).collect();
    let chats = crate::agent::AGENTS.iter().map(|d| d.memory_keys.called).find(|w| !w.is_empty()).unwrap_or("chat");
    format!("{} conversations on disk, their sub-agents and side files, {chats}s", files.join(" and "))
}

/// The after-switch check in plain lines (the `--memory-check` command); `declared`: `agents-declare-route-and-label`.
pub fn caught_up_lines(c: &wire::MemoryCaughtUp, store: &str, declared: bool) -> String {
    caught_up_lines_of(c, store, &pieces_words(declared))
}

/// [`caught_up_lines`], its pieces said as `what`.
pub fn caught_up_lines_of(c: &wire::MemoryCaughtUp, store: &str, what: &str) -> String {
    let mut s = format!("in the store up to its end, {store} (read {}):\n", c.at);
    if let Some(e) = &c.error {
        s.push_str(&format!("  could not run: {e}\n"));
        return s;
    }
    s.push_str(&format!("  {} pieces ({what}): {} in, {} not\n", c.pieces, c.caught_up, c.behind.len()));
    for b in &c.behind {
        s.push_str(&format!("  behind  {} ({}): {}\n", b.id, b.what, b.how_far()));
    }
    if let Some(k) = &c.kinds {
        s.push_str(&format!("  of those not in: {}\n", k.words()));
    }
    for u in &c.unreadable {
        s.push_str(&format!("  unreadable  {u}\n"));
    }
    for r in &c.refused {
        s.push_str(&format!("  refused  {r}\n"));
    }
    if c.behind.is_empty() {
        s.push_str("  clean: every one is in the store up to its end\n");
    }
    s
}

/// A send of one of our harness's chats that has not got in yet, kept in the host's state
/// (`memory-pending.json`) and tried again with backoff, across restarts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub session: String,
    /// The store's id for it.
    pub id: String,
    pub since: String,
    pub attempts: u32,
    /// When it is tried next (unix seconds).
    pub next_at: i64,
    pub error: String,
    /// Its spool document, as written for the send (sent again as it is if the chat isn't listed).
    #[serde(default)]
    pub file: String,
    /// A name waiting to go (in the names' own file): the latest one given.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// The chat's agent id, for its label when the spool is sent again as it was written; empty in a file
    /// from before, which is then sent as `pioneer`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent: String,
    /// Uniform live capture (`pio_*`): retries read `<state>/transcripts/<session>.jsonl` directly
    /// instead of a legacy spool `.json` file (`file` is empty).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub live_capture: bool,
    /// Project folder path captured for orphan `pio_*` retries if `sessions.json` lost the entry.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project: String,
    /// Session title captured for orphan `pio_*` retries.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Harness external session ID captured for orphan `pio_*` retries.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub external_id: String,
    /// Canonical `Delta.source` label captured for orphan `pio_*` retries.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
}

/// The backoff after `attempts` failed tries: `base` doubled each time, at most fifteen minutes.
pub fn backoff(attempts: u32, base: u64) -> u64 {
    base.saturating_mul(1u64 << attempts.saturating_sub(1).min(16)).min(900).max(1)
}

/// The pending sends, kept in a file of the host's state.
pub struct PendingFile {
    path: PathBuf,
    pub items: Vec<Pending>,
}

impl PendingFile {
    pub fn load(path: PathBuf) -> Self {
        let items = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Self { path, items }
    }

    fn save(&self) {
        let _ = std::fs::write(&self.path, serde_json::to_string_pretty(&self.items).unwrap_or_default());
    }

    /// A send failed: kept (or kept again), tried after the backoff.
    pub fn failed(&mut self, session: &str, id: &str, file: &str, error: &str, now: i64, base: u64) {
        match self.items.iter_mut().find(|p| p.session == session) {
            Some(p) => {
                p.attempts += 1;
                p.next_at = now + backoff(p.attempts, base) as i64;
                p.error = error.to_owned();
                p.file = file.to_owned();
            }
            None => self.items.push(Pending {
                session: session.into(),
                id: id.into(),
                since: crate::rfc3339(now),
                attempts: 1,
                next_at: now + backoff(1, base) as i64,
                error: error.into(),
                file: file.into(),
                name: String::new(),
                agent: String::new(),
                live_capture: false,
                project: String::new(),
                title: String::new(),
                external_id: String::new(),
                source: String::new(),
            }),
        }
        self.save();
    }

    /// A chat's send failed ([`Self:failed`]), kept with its agent id (the label it is sent again under).
    pub fn failed_for(&mut self, session: &str, id: &str, file: &str, agent: &str, error: &str, now: i64, base: u64) {
        self.failed(session, id, file, error, now, base);
        let changed = match self.items.iter_mut().find(|p| p.session == session) {
            Some(p) if p.agent != agent => {
                p.agent = agent.to_owned();
                true
            }
            _ => false,
        };
        if changed {
            self.save();
        }
    }

    /// A `pio_*` uniform live capture send failed: kept with additive metadata so retries never drop
    /// on missing legacy spool files even if `sessions.json` loses the entry across a crash/restart.
    #[allow(clippy::too_many_arguments)]
    pub fn failed_live(
        &mut self,
        session: &str,
        id: &str,
        agent: &str,
        source: &str,
        project: &str,
        title: &str,
        external_id: &str,
        error: &str,
        now: i64,
        base: u64,
    ) {
        self.failed(session, id, "", error, now, base);
        if let Some(p) = self.items.iter_mut().find(|p| p.session == session) {
            p.agent = agent.to_owned();
            p.live_capture = true;
            p.source = source.to_owned();
            p.project = project.to_owned();
            p.title = title.to_owned();
            p.external_id = external_id.to_owned();
        }
        self.save();
    }

    /// A name's send failed, or has to wait: kept with the latest name, tried after the backoff.
    pub fn name_failed(&mut self, session: &str, id: &str, name: &str, error: &str, now: i64, base: u64) {
        self.failed(session, id, "", error, now, base);
        if let Some(p) = self.items.iter_mut().find(|p| p.session == session) {
            p.name = name.to_owned();
        }
        self.save();
    }

    /// It got in: no longer pending. Returns whether it was.
    pub fn done(&mut self, session: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|p| p.session != session);
        let was = before != self.items.len();
        if was {
            self.save();
        }
        was
    }

    /// The sessions due to be tried again.
    pub fn due(&self, now: i64) -> Vec<String> {
        self.items.iter().filter(|p| p.next_at <= now).map(|p| p.session.clone()).collect()
    }

    pub fn shown(&self) -> Vec<wire::MemoryPending> {
        self.items
            .iter()
            .map(|p| wire::MemoryPending {
                id: if p.name.is_empty() {
                    p.id.clone()
                } else {
                    format!("{} (its name)", p.id)
                },
                since: p.since.clone(),
                attempts: p.attempts,
                error: if p.name.is_empty() {
                    p.error.clone()
                } else {
                    format!("the name \"{}\": {}", p.name, p.error)
                },
                next: crate::rfc3339(p.next_at),
            })
            .collect()
    }
}

/// Memory's public commands for a file's id in the memory and a chat's name (memory's M2, released as
/// memory-r20261205-213359-7f324f6eb behind its own flag): behind `memory-public-id-name` (rule 8; row B7 of "Bespoke
/// agent code, reviewed"), they replace the Python this app ran inside memory's client to call its private parts.
///
/// ```text
/// dt id --host=<label> <path>                    {"id", "host", "path"}; exit 1 and "no id: …" on stderr
/// dt name --name=<name> --session=<store id>     {"ok", "id", "count", "error"}; exit 0 ok, 1 not ok
/// dt name --name=<name> --host=<label> <path>
/// ```
///
/// Each value goes joined to its option (`--name=…`): a store id may start with `-`, as a name may, and memory's
/// argument reader would take it for an option. The label is the entry's, as before.
pub mod m2 {
    use std::{path::{Path, PathBuf}, time::Duration};

    use serde_json::Value;

    use super::{Memory, NameFor};

    /// The memory service's own flag for M2, set on the client's command for every call here (and only here): the one place.
    pub const CLIENT_FLAG: Option<(&str, &str)> = Some(("DT_FLAG_PUBLIC_ID_NAME", "1"));
    /// The subcommand for a file's id; asked `--help` to find whether the client has it.
    pub const ID: &str = "id";
    /// The subcommand for a name.
    pub const NAME: &str = "name";

    type Key = (PathBuf, Option<std::time::SystemTime>);

    /// What the probe found for one client file (its path and modified time), and the latest words for Settings.
    #[derive(Clone, Default)]
    pub struct Probe(std::sync::Arc<std::sync::Mutex<(Option<(Key, Result<(), String>)>, Option<String>)>>);

    impl PartialEq for Probe {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    impl std::fmt::Debug for Probe {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("m2::Probe")
        }
    }

    /// What Settings › Memory says while the client is on its way to being asked.
    pub const NOT_ASKED: &str = "not asked yet: memory's client is asked at start whether it has its id and name commands";
    /// What Settings › Memory says when they are in use.
    pub const ON: &str = "on: the Session viewer's id of a chat file and a chat's name go through memory's own commands (dt id, dt name)";

    /// The client's command for `args`, with the memory service's flag.
    async fn run(mem: &Memory, args: &[&str], limit: Duration, late: &str) -> Result<String, (Option<i32>, String)> {
        let env: Vec<(&str, &str)> = CLIENT_FLAG.into_iter().collect();
        super::dt_run(mem, args, None, &env, limit, late).await
    }

    /// The words Settings › Memory shows (the flag on): in use, or why not yet.
    pub fn words(mem: &Memory) -> String {
        mem.public_probe.0.lock().unwrap().1.clone().unwrap_or_else(|| NOT_ASKED.to_owned())
    }

    /// Run the startup capability probe only when a memory store is configured.
    /// Installs without a Datalake must never spawn `dt` at startup.
    pub async fn probe_if_configured(mem: &Memory) -> Option<Result<(), String>> {
        if mem.store.is_none() {
            return None;
        }
        Some(takes(mem).await)
    }

    /// Whether this instance's client has `dt id` and `dt name`: `Ok`, or why not in words. Asked once per client file
    /// (again when its path or modified time changes); a probe that could not run is asked again next time.
    pub async fn takes(mem: &Memory) -> Result<(), String> {
        let r = probe(mem).await;
        let mut p = mem.public_probe.0.lock().unwrap();
        let words = match &r {
            Ok(()) => ON.to_owned(),
            Err(why) => why.clone(),
        };
        if p.1.as_deref() != Some(words.as_str()) {
            match &r {
                Ok(()) => eprintln!("memory: the memory client has its id and name commands: the viewer's id and a chat's name use them"),
                Err(why) => eprintln!("memory: memory's id and name commands: {why}"),
            }
            p.1 = Some(words);
        }
        r
    }

    async fn probe(mem: &Memory) -> Result<(), String> {
        let Some(client) = mem.client() else { return Err(format!("not yet: the memory client is not installed (looked for {}); install dt for viewer id and chat naming", mem.dt.display())) };
        let key = (client.clone(), std::fs::metadata(&client).and_then(|m| m.modified()).ok());
        if let Some((k, r)) = mem.public_probe.0.lock().unwrap().0.as_ref() {
            if *k == key {
                return r.clone();
            }
        }
        let r = match run(mem, &[ID, "--help"], Duration::from_secs(30), "the memory client took too long").await {
            Ok(_) => Ok(()),
            Err((Some(2), e)) => Err(format!(
                "not yet: memory's client has no id and name commands ({} {ID}: {}); update dt for viewer id and chat naming",
                client.display(),
                e.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("exit 2").trim()
            )),
            Err((_, e)) => return Err(format!("not yet: memory's client could not be asked whether it has its id and name commands ({}); update dt for viewer id and chat naming", e.lines().next().unwrap_or("").trim())),
        };
        mem.public_probe.0.lock().unwrap().0 = Some((key, r.clone()));
        r
    }

    /// `dt id`'s arguments for a file under `host`.
    pub fn id_args(host: &str, path: &Path) -> Vec<String> {
        vec![ID.into(), format!("--host={host}"), path.display().to_string()]
    }

    /// `dt name`'s arguments for `target`.
    pub fn name_args(target: &NameFor, name: &str) -> Vec<String> {
        match target {
            NameFor::Session(id) => vec![NAME.into(), format!("--name={name}"), format!("--session={id}")],
            NameFor::File { host, path } => vec![NAME.into(), format!("--name={name}"), format!("--host={host}"), path.display().to_string()],
        }
    }

    /// The last line of `text` that is a JSON object.
    fn object(text: &str) -> Option<Value> {
        text.lines().rev().find_map(|l| serde_json::from_str::<Value>(l.trim()).ok().filter(|v| v.is_object()))
    }

    /// `dt id`'s answer, read: the id, or why none.
    pub fn read_id(answer: Result<String, (Option<i32>, String)>) -> Result<String, String> {
        match answer {
            Ok(text) => object(&text).and_then(|v| v["id"].as_str().map(str::to_owned)).ok_or_else(|| format!("no id: {}", text.lines().last().unwrap_or("").trim())),
            Err((_, text)) => Err(text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no id").trim().to_owned()),
        }
    }

    /// `dt name`'s answer, read as `give_name` returns it: the id, or the id (when given) and why.
    pub fn read_name(answer: Result<String, (Option<i32>, String)>) -> Result<String, (String, String)> {
        let text = match &answer {
            Ok(t) | Err((_, t)) => t.clone(),
        };
        let Some(v) = object(&text) else {
            return Err((String::new(), format!("no answer: {}", text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim())));
        };
        let id = v["id"].as_str().unwrap_or("").to_owned();
        if v["ok"].as_bool() == Some(true) && answer.is_ok() { Ok(id) } else { Err((id, v["error"].as_str().filter(|e| !e.is_empty()).unwrap_or("not sent").to_owned())) }
    }

    /// A file's id in the memory, as memory's client gives it (`dt id`: no network, nothing written).
    pub async fn file_id(mem: &Memory, host: &str, path: &Path) -> Result<String, String> {
        let args = id_args(host, path);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        read_id(run(mem, &args, Duration::from_secs(30), "the memory client took too long").await)
    }

    /// A name sent with `dt name` (one post with the name and no messages, as memory's client sends it).
    pub async fn give_name(mem: &Memory, target: &NameFor, name: &str) -> Result<String, (String, String)> {
        mem.store.as_deref().ok_or_else(|| (String::new(), "this instance doesn't capture".to_owned()))?;
        let args = name_args(target, name);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        read_name(run(mem, &args, Duration::from_secs(60), "the name's send took over a minute").await)
    }
}

fn datalake_action_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("could not initialize HTTP client: {e}"))
}

async fn post_datalake_action(
    store_url: &str,
    path: &str,
    ok_started_msg: &str,
    ok_finished_msg: &str,
    bearer: Option<&DatalakeSecret>,
) -> Result<wire::MemoryActionResult, String> {
    let client = datalake_action_client()?;
    let url = format!("{}{path}", store_url.trim_end_matches('/'));
    let mut req = client
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json");
    if let Some(secret) = bearer.filter(|_| is_loopback_http_url(store_url)) {
        req = req.header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", secret.as_str()),
        );
    }
    let resp = match req.body("{}").send().await {
        Ok(r) => r,
        Err(e) => {
            return Ok(wire::MemoryActionResult {
                ok: false,
                message: format!("Could not reach memory service: {e}"),
                code: Some("unreachable".into()),
                retry_after_s: None,
                pass: None,
            });
        }
    };
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    let parsed: Option<Value> = serde_json::from_str(&body).ok();

    if status.is_success() {
        let j_status = parsed.as_ref().and_then(|v| v.get("status")).and_then(|v| v.as_str());
        let running = status == reqwest::StatusCode::ACCEPTED || j_status == Some("running");
        let kind = parsed
            .as_ref()
            .and_then(|v| v.get("kind"))
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let started = parsed
            .as_ref()
            .and_then(|v| v.get("started"))
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let message = if running { ok_started_msg } else { ok_finished_msg }.to_owned();
        return Ok(wire::MemoryActionResult {
            ok: true,
            message,
            code: None,
            retry_after_s: None,
            pass: Some(wire::MemoryPassStatus {
                running,
                kind,
                started,
                last: None,
            }),
        });
    }

    let err_code = parsed
        .as_ref()
        .and_then(|v| v.get("error"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let err_msg = parsed
        .as_ref()
        .and_then(|v| v.get("message"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let retry_after_s = parsed
        .as_ref()
        .and_then(|v| v.get("detail"))
        .and_then(|d| d.get("retry_after_s"))
        .and_then(|n| n.as_u64());

    let (code, message) = match status.as_u16() {
        404 => (
            Some("not_supported".to_owned()),
            "Memory service needs an update to run this action on demand.".to_owned(),
        ),
        401 | 403 => (
            err_code.or_else(|| Some("unauthorized".to_owned())),
            err_msg.unwrap_or_else(|| "Memory service rejected the request (unauthorized).".to_owned()),
        ),
        409 => {
            let code_s = err_code.unwrap_or_else(|| "conflict".to_owned());
            let msg = match err_msg {
                Some(m) => m,
                None if code_s == "already_running" => "Already running".to_owned(),
                None => "Action cannot run right now.".to_owned(),
            };
            (Some(code_s), msg)
        }
        429 => {
            let code_s = err_code.unwrap_or_else(|| "cooldown".to_owned());
            let msg = match (err_msg, retry_after_s) {
                (Some(m), Some(s)) if !m.contains(&format!("{s}s")) && !m.contains(&format!("{s} s")) => {
                    format!("{m} (try again in {s}s)")
                }
                (Some(m), _) => m,
                (None, Some(s)) => format!("Please wait {s}s before running again."),
                (None, None) => "Cooling down; please try again shortly.".to_owned(),
            };
            (Some(code_s), msg)
        }
        503 => (
            err_code.or_else(|| Some("unavailable".to_owned())),
            err_msg.unwrap_or_else(|| "Memory service is not ready yet.".to_owned()),
        ),
        other => (
            err_code.or_else(|| Some(format!("http_{other}"))),
            err_msg.unwrap_or_else(|| format!("Memory service returned HTTP {other}.")),
        ),
    };

    Ok(wire::MemoryActionResult {
        ok: false,
        message,
        code,
        retry_after_s,
        pass: None,
    })
}

/// Trigger an on-demand memory pass on this instance's capture Datalake Service (`POST {store}/pass/run`).
pub async fn trigger_pass(store_url: &str) -> Result<wire::MemoryActionResult, String> {
    post_datalake_action(
        store_url,
        "/pass/run",
        "Synced and started pass",
        "Synced and finished pass",
        None,
    )
    .await
}

/// Trigger an on-demand memory cleanup on this instance's capture Datalake Service (`POST {store}/cleanup/run`).
pub async fn trigger_cleanup(store_url: &str) -> Result<wire::MemoryActionResult, String> {
    trigger_cleanup_with_auth(store_url, None).await
}

/// Trigger `POST {store}/cleanup/run` attaching `Authorization: Bearer <settings-key>` on loopback when available.
pub async fn trigger_cleanup_with_auth(
    store_url: &str,
    bearer: Option<&DatalakeSecret>,
) -> Result<wire::MemoryActionResult, String> {
    post_datalake_action(
        store_url,
        "/cleanup/run",
        "Cleanup started",
        "Cleanup finished",
        bearer,
    )
    .await
}

/// Maximum bytes accepted from Memory `GET /health` (enforced while streaming).
const MAX_HEALTH_BODY_BYTES: usize = 256 * 1024;
/// Maximum issues forwarded in `wire::MemoryServiceHealth`.
const MAX_HEALTH_ISSUES: usize = 8;
/// Maximum characters kept in a single issue summary.
const MAX_HEALTH_SUMMARY_CHARS: usize = 160;
/// Treat a Memory health snapshot older than this as stale / unreachable.
pub const MEMORY_HEALTH_STALE_AFTER: Duration = Duration::from_secs(90);

fn datalake_health_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| format!("could not initialize health HTTP client: {e}"))
}

async fn read_bounded_body(mut resp: reqwest::Response, max_bytes: usize) -> Result<String, String> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("read error: {e}"))? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err("response exceeded maximum allowed size".to_owned());
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf).map_err(|_| "response was not valid UTF-8".to_owned())
}

/// Strip ASCII control characters, zero-width / Unicode tag characters, and BiDi/format controls,
/// collapse whitespace to a single line, and cap length at `MAX_HEALTH_SUMMARY_CHARS`.
pub fn sanitize_health_summary(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            let bidi_or_fmt = matches!(
                c,
                '\u{061C}'
                    | '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{FEFF}'
                    | '\u{E0000}'..='\u{E007F}'
            );
            if bidi_or_fmt {
                ' '
            } else if c.is_control() {
                if c == '\n' || c == '\r' || c == '\t' {
                    ' '
                } else {
                    '\0'
                }
            } else {
                c
            }
        })
        .filter(|&c| c != '\0')
        .collect();
    let single = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = single.chars().count();
    if count <= MAX_HEALTH_SUMMARY_CHARS {
        single
    } else {
        let mut s: String = single.chars().take(MAX_HEALTH_SUMMARY_CHARS.saturating_sub(1)).collect();
        while s.ends_with(' ') {
            s.pop();
        }
        s.push('…');
        s
    }
}

/// Strict issue code rule: `[a-z0-9_]{1,48}`.
pub fn valid_issue_code(raw: &str) -> Option<String> {
    if !raw.is_empty()
        && raw.len() <= 48
        && raw.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        Some(raw.to_owned())
    } else {
        None
    }
}

/// Strict RFC 3339 timestamp validator (`YYYY-MM-DD[T ]HH:MM:SS(.frac)?(Z|[+-]HH:MM)`).
pub fn valid_rfc3339_since(raw: &str) -> Option<String> {
    let s = raw.trim();
    let b = s.as_bytes();
    if b.len() < 20 || b.len() > 40 {
        return None;
    }
    let parse_u32 = |slice: &[u8]| -> Option<u32> {
        if !slice.iter().all(|c| c.is_ascii_digit()) {
            return None;
        }
        std::str::from_utf8(slice).ok()?.parse().ok()
    };
    if b[4] != b'-' || b[7] != b'-' || !(b[10] == b'T' || b[10] == b't' || b[10] == b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let year = parse_u32(&b[0..4])?;
    let month = parse_u32(&b[5..7])?;
    let day = parse_u32(&b[8..10])?;
    let hour = parse_u32(&b[11..13])?;
    let minute = parse_u32(&b[14..16])?;
    let second = parse_u32(&b[17..19])?;
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if leap { 29 } else { 28 },
        _ => return None,
    };
    if day < 1 || day > max_day {
        return None;
    }
    let mut idx = 19;
    if idx < b.len() && b[idx] == b'.' {
        idx += 1;
        let start = idx;
        while idx < b.len() && b[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx == start || idx - start > 9 {
            return None;
        }
    }
    let tz = &b[idx..];
    if tz == b"Z" || tz == b"z" {
        Some(s.to_owned())
    } else if tz.len() == 6 && (tz[0] == b'+' || tz[0] == b'-') && tz[3] == b':' {
        let oh = parse_u32(&tz[1..3])?;
        let om = parse_u32(&tz[4..6])?;
        if oh <= 23 && om <= 59 {
            Some(s.to_owned())
        } else {
            None
        }
    } else {
        None
    }
}

fn status_rank(s: wire::MemoryHealthStatus) -> u8 {
    match s {
        wire::MemoryHealthStatus::Ok => 0,
        wire::MemoryHealthStatus::Checking => 1,
        wire::MemoryHealthStatus::Warning => 2,
        wire::MemoryHealthStatus::Error => 3,
        wire::MemoryHealthStatus::Unreachable => 4,
    }
}

fn worst_status(a: wire::MemoryHealthStatus, b: wire::MemoryHealthStatus) -> wire::MemoryHealthStatus {
    if status_rank(a) >= status_rank(b) { a } else { b }
}

/// Parse and sanitize Memory `GET /health` JSON into a closed-enum `wire::MemoryServiceHealth`.
/// Fail-closed: any unrecognized status, severity, contradictory `ok: false`, or malformed payload
/// becomes an error and can never resolve to `Ok`.
/// For older `0.1.0`/`0.1.1` servers omitting `status` and `issues`, derives issues strictly using
/// fixed plain-English Gateway templates (never forwarding raw error strings from legacy bodies).
pub fn parse_memory_service_health(body: &str, checked_at: String) -> wire::MemoryServiceHealth {
    let parsed: Value = match serde_json::from_str::<Value>(body) {
        Ok(v) if v.is_object() => v,
        _ => {
            return wire::MemoryServiceHealth {
                status: wire::MemoryHealthStatus::Error,
                ok: false,
                issues: vec![wire::MemoryHealthIssue {
                    code: "invalid_health_payload".into(),
                    severity: wire::MemoryIssueSeverity::Error,
                    summary: "Memory service returned an unreadable health report".into(),
                    since: None,
                }],
                checked_at,
            };
        }
    };

    let obj = parsed.as_object().unwrap();
    let has_new_contract = obj.contains_key("status") || obj.contains_key("issues");

    let mut status = wire::MemoryHealthStatus::Ok;
    let mut issues: Vec<wire::MemoryHealthIssue> = Vec::new();

    if has_new_contract {
        // Closed-enum status parsing: unrecognized values fail closed to Error.
        if let Some(raw_status) = obj.get("status") {
            match raw_status.as_str() {
                Some("ok") => {}
                Some("warning") => status = worst_status(status, wire::MemoryHealthStatus::Warning),
                Some("error") => status = worst_status(status, wire::MemoryHealthStatus::Error),
                _ => {
                    status = worst_status(status, wire::MemoryHealthStatus::Error);
                    issues.push(wire::MemoryHealthIssue {
                        code: "unknown_health_status".into(),
                        severity: wire::MemoryIssueSeverity::Error,
                        summary: "Memory service reported an unrecognized health status".into(),
                        since: None,
                    });
                }
            }
        }

        // Parse and re-sanitize issues[]; compute worst-of across ALL items before sorting & capping to 8.
        if let Some(raw_issues) = obj.get("issues") {
            match raw_issues.as_array() {
                Some(arr) => {
                    for item in arr.iter() {
                        let code = item
                            .get("code")
                            .and_then(Value::as_str)
                            .and_then(valid_issue_code)
                            .unwrap_or_else(|| "unknown_issue".to_owned());
                        // Closed-enum severity: unknown or wrong-case severity fails closed to Error.
                        let severity = match item.get("severity").and_then(Value::as_str) {
                            Some("warning") => wire::MemoryIssueSeverity::Warning,
                            Some("error") => wire::MemoryIssueSeverity::Error,
                            _ => wire::MemoryIssueSeverity::Error,
                        };
                        let summary = item
                            .get("summary")
                            .and_then(Value::as_str)
                            .map(sanitize_health_summary)
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "Memory service reported an unspecified issue".to_owned());
                        let since = item
                            .get("since")
                            .and_then(Value::as_str)
                            .and_then(valid_rfc3339_since);
                        status = worst_status(
                            status,
                            match severity {
                                wire::MemoryIssueSeverity::Error => wire::MemoryHealthStatus::Error,
                                wire::MemoryIssueSeverity::Warning => wire::MemoryHealthStatus::Warning,
                            },
                        );
                        issues.push(wire::MemoryHealthIssue {
                            code,
                            severity,
                            summary,
                            since,
                        });
                    }
                }
                None => {
                    status = worst_status(status, wire::MemoryHealthStatus::Error);
                    issues.push(wire::MemoryHealthIssue {
                        code: "invalid_health_payload".into(),
                        severity: wire::MemoryIssueSeverity::Error,
                        summary: "Memory service returned an invalid issues list".into(),
                        since: None,
                    });
                }
            }
        }

        // Contradictory `ok: false` beside `status: "ok"` (or non-boolean `ok`) never resolves green.
        if let Some(ok_val) = obj.get("ok") {
            match ok_val.as_bool() {
                Some(true) => {}
                Some(false) => {
                    if status == wire::MemoryHealthStatus::Ok {
                        status = wire::MemoryHealthStatus::Error;
                        issues.push(wire::MemoryHealthIssue {
                            code: "health_status_mismatch".into(),
                            severity: wire::MemoryIssueSeverity::Error,
                            summary: "Memory service reported unhealthy status".into(),
                            since: None,
                        });
                    }
                }
                None => {
                    status = worst_status(status, wire::MemoryHealthStatus::Error);
                }
            }
        }
    } else {
        // Legacy 0.1.0 / 0.1.1 fallback: fixed Gateway templates ONLY (zero raw strings from body).
        // Require explicit `"ok": true` so empty `{}` or unrelated HTTP 200 JSON can never resolve green.
        match obj.get("ok").and_then(Value::as_bool) {
            Some(true) => {}
            Some(false) => {
                status = worst_status(status, wire::MemoryHealthStatus::Error);
                issues.push(wire::MemoryHealthIssue {
                    code: "memory_health_error".into(),
                    severity: wire::MemoryIssueSeverity::Error,
                    summary: "Memory service reported unhealthy status".into(),
                    since: None,
                });
            }
            None => {
                status = worst_status(status, wire::MemoryHealthStatus::Error);
                issues.push(wire::MemoryHealthIssue {
                    code: "unrecognized_health_report".into(),
                    severity: wire::MemoryIssueSeverity::Error,
                    summary: "Memory service returned an unrecognized health report".into(),
                    since: None,
                });
            }
        }

        if let Some(pass_val) = obj.get("pass").filter(|v| !v.is_null()) {
            if let Some(pass_obj) = pass_val.as_object() {
                if let Some(last_val) = pass_obj.get("last").filter(|v| !v.is_null()) {
                    if let Some(last) = last_val.as_object() {
                        let failed_ok = last.get("ok").and_then(Value::as_bool) == Some(false);
                        let has_err = last
                            .get("error")
                            .and_then(Value::as_str)
                            .is_some_and(|e| !e.trim().is_empty());
                        if failed_ok || has_err {
                            let since = last
                                .get("finished")
                                .or_else(|| last.get("started"))
                                .and_then(Value::as_str)
                                .and_then(valid_rfc3339_since);
                            issues.push(wire::MemoryHealthIssue {
                                code: "pass_failed".into(),
                                severity: wire::MemoryIssueSeverity::Error,
                                summary: "Last hourly memory pass failed while saving new memories".into(),
                                since,
                            });
                            status = worst_status(status, wire::MemoryHealthStatus::Error);
                        }
                    } else {
                        issues.push(wire::MemoryHealthIssue {
                            code: "invalid_health_payload".into(),
                            severity: wire::MemoryIssueSeverity::Error,
                            summary: "Memory service returned an invalid pass health block".into(),
                            since: None,
                        });
                        status = worst_status(status, wire::MemoryHealthStatus::Error);
                    }
                }
            } else {
                issues.push(wire::MemoryHealthIssue {
                    code: "invalid_health_payload".into(),
                    severity: wire::MemoryIssueSeverity::Error,
                    summary: "Memory service returned an invalid pass health block".into(),
                    since: None,
                });
                status = worst_status(status, wire::MemoryHealthStatus::Error);
            }
        }

        if let Some(emb) = obj.get("embedder").and_then(Value::as_object) {
            let has_url = emb
                .get("url")
                .and_then(Value::as_str)
                .is_some_and(|u| !u.trim().is_empty());
            if has_url && emb.get("ok").and_then(Value::as_bool) == Some(false) {
                issues.push(wire::MemoryHealthIssue {
                    code: "embedder_down".into(),
                    severity: wire::MemoryIssueSeverity::Error,
                    summary: "Memory embedder service is unreachable".into(),
                    since: None,
                });
                status = worst_status(status, wire::MemoryHealthStatus::Error);
            }
        }

        if let Some(ab) = obj.get("assets_bucket").and_then(Value::as_object) {
            if ab.get("enabled").and_then(Value::as_bool) == Some(true)
                && ab.get("ok").and_then(Value::as_bool) == Some(false)
            {
                issues.push(wire::MemoryHealthIssue {
                    code: "assets_bucket_down".into(),
                    severity: wire::MemoryIssueSeverity::Error,
                    summary: "Memory assets storage bucket is unreachable".into(),
                    since: None,
                });
                status = worst_status(status, wire::MemoryHealthStatus::Error);
            }
        }

        // Missing or null storage_health is unknown (neither ok nor degraded); "pending" ignored on startup;
        // present-but-wrong-type storage_health fails closed to Error.
        if let Some(sh_val) = obj.get("storage_health").filter(|v| !v.is_null()) {
            if let Some(sh) = sh_val.as_object() {
                let sh_status = sh.get("status").and_then(Value::as_str);
                let sh_has_err = sh
                    .get("error")
                    .and_then(Value::as_str)
                    .is_some_and(|e| !e.trim().is_empty());
                match sh_status {
                    None | Some("ok") | Some("pending") => {}
                    Some("critical") | Some("error") => {
                        issues.push(wire::MemoryHealthIssue {
                            code: "storage_degraded".into(),
                            severity: wire::MemoryIssueSeverity::Error,
                            summary: "Memory storage reported a critical health issue".into(),
                            since: None,
                        });
                        status = worst_status(status, wire::MemoryHealthStatus::Error);
                    }
                    Some("warning") => {
                        issues.push(wire::MemoryHealthIssue {
                            code: "storage_degraded".into(),
                            severity: wire::MemoryIssueSeverity::Warning,
                            summary: "Memory storage reported a health warning".into(),
                            since: None,
                        });
                        status = worst_status(status, wire::MemoryHealthStatus::Warning);
                    }
                    Some("unknown") if sh_has_err => {
                        issues.push(wire::MemoryHealthIssue {
                            code: "storage_degraded".into(),
                            severity: wire::MemoryIssueSeverity::Warning,
                            summary: "Memory storage health check could not complete".into(),
                            since: None,
                        });
                        status = worst_status(status, wire::MemoryHealthStatus::Warning);
                    }
                    Some("unknown") => {}
                    Some(_) => {
                        issues.push(wire::MemoryHealthIssue {
                            code: "storage_degraded".into(),
                            severity: wire::MemoryIssueSeverity::Error,
                            summary: "Memory storage reported an unrecognized health state".into(),
                            since: None,
                        });
                        status = worst_status(status, wire::MemoryHealthStatus::Error);
                    }
                }
            } else {
                issues.push(wire::MemoryHealthIssue {
                    code: "storage_degraded".into(),
                    severity: wire::MemoryIssueSeverity::Error,
                    summary: "Memory storage returned an invalid health block".into(),
                    since: None,
                });
                status = worst_status(status, wire::MemoryHealthStatus::Error);
            }
        }

        // Legacy queue.failed counter is capped at Warning max; wrong-type queue/failed fails closed to Warning.
        if let Some(q_val) = obj.get("queue").filter(|v| !v.is_null()) {
            if let Some(q_obj) = q_val.as_object() {
                if let Some(f_val) = q_obj.get("failed").filter(|v| !v.is_null()) {
                    match f_val.as_u64() {
                        Some(0) => {}
                        Some(failed) => {
                            let summary = if failed == 1 {
                                "1 memory narration job failed".to_owned()
                            } else {
                                format!("{failed} memory narration jobs failed")
                            };
                            issues.push(wire::MemoryHealthIssue {
                                code: "queue_failed".into(),
                                severity: wire::MemoryIssueSeverity::Warning,
                                summary,
                                since: None,
                            });
                            status = worst_status(status, wire::MemoryHealthStatus::Warning);
                        }
                        None => {
                            issues.push(wire::MemoryHealthIssue {
                                code: "queue_failed".into(),
                                severity: wire::MemoryIssueSeverity::Warning,
                                summary: "Memory queue reported an invalid failure count".into(),
                                since: None,
                            });
                            status = worst_status(status, wire::MemoryHealthStatus::Warning);
                        }
                    }
                }
            } else {
                issues.push(wire::MemoryHealthIssue {
                    code: "queue_failed".into(),
                    severity: wire::MemoryIssueSeverity::Warning,
                    summary: "Memory queue returned an invalid health block".into(),
                    since: None,
                });
                status = worst_status(status, wire::MemoryHealthStatus::Warning);
            }
        }
    }

    // Sort errors ahead of warnings (preserving order within each tier) and cap to MAX_HEALTH_ISSUES.
    issues.sort_by_key(|i| match i.severity {
        wire::MemoryIssueSeverity::Error => 0u8,
        wire::MemoryIssueSeverity::Warning => 1u8,
    });
    issues.truncate(MAX_HEALTH_ISSUES);

    if status == wire::MemoryHealthStatus::Error && issues.is_empty() {
        issues.push(wire::MemoryHealthIssue {
            code: "memory_health_error".into(),
            severity: wire::MemoryIssueSeverity::Error,
            summary: "Memory service reported an error".into(),
            since: None,
        });
    }

    let ok = status == wire::MemoryHealthStatus::Ok && issues.is_empty();
    wire::MemoryServiceHealth {
        status,
        ok,
        issues,
        checked_at,
    }
}

/// Probe `GET {store_url}/health` once with strict 5s timeout, zero redirects, and streaming 256 KiB cap.
pub async fn fetch_service_health(store_url: &str) -> Result<wire::MemoryServiceHealth, String> {
    let client = datalake_health_client()?;
    let url = format!("{}/health", store_url.trim_end_matches('/'));
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("unreachable: {e}"))?;
    let http_status = resp.status();
    let checked_at = crate::now_rfc3339();
    if http_status.is_redirection() {
        return Ok(wire::MemoryServiceHealth {
            status: wire::MemoryHealthStatus::Error,
            ok: false,
            issues: vec![wire::MemoryHealthIssue {
                code: "unexpected_redirect".into(),
                severity: wire::MemoryIssueSeverity::Error,
                summary: "Memory health endpoint attempted a redirect".into(),
                since: None,
            }],
            checked_at,
        });
    }
    if !http_status.is_success() {
        return Ok(wire::MemoryServiceHealth {
            status: wire::MemoryHealthStatus::Error,
            ok: false,
            issues: vec![wire::MemoryHealthIssue {
                code: "health_http_error".into(),
                severity: wire::MemoryIssueSeverity::Error,
                summary: format!("Memory service health endpoint returned HTTP {}", http_status.as_u16()),
                since: None,
            }],
            checked_at,
        });
    }
    match read_bounded_body(resp, MAX_HEALTH_BODY_BYTES).await {
        Ok(body) => Ok(parse_memory_service_health(&body, checked_at)),
        Err(_) => Ok(wire::MemoryServiceHealth {
            status: wire::MemoryHealthStatus::Error,
            ok: false,
            issues: vec![wire::MemoryHealthIssue {
                code: "invalid_health_payload".into(),
                severity: wire::MemoryIssueSeverity::Error,
                summary: "Memory service health response was unreadable or too large".into(),
                since: None,
            }],
            checked_at,
        }),
    }
}

#[derive(Default)]
struct MemoryHealthInner {
    snapshot: Option<wire::MemoryServiceHealth>,
    last_updated: Option<std::time::Instant>,
    consecutive_misses: u32,
    last_broadcast_sig: Option<(wire::MemoryHealthStatus, bool, Vec<wire::MemoryHealthIssue>)>,
}

/// Single-flight Gateway tracker for Memory Service health with startup `Checking` state,
/// 2-miss unreachable debounce, and `> 90s` staleness expiry so stale `Ok` snapshots never stay green.
pub struct MemoryHealthTracker {
    inner: std::sync::Mutex<MemoryHealthInner>,
    in_flight: std::sync::Arc<tokio::sync::Semaphore>,
}

impl Default for MemoryHealthTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryHealthTracker {
    pub fn new() -> Self {
        Self {
            inner: std::sync::Mutex::new(MemoryHealthInner::default()),
            in_flight: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        }
    }

    /// Try to claim the single-flight probe permit; returns `None` if a probe is already running.
    pub fn try_begin_probe(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.in_flight.clone().try_acquire_owned().ok()
    }

    /// Record a completed probe result (Ok snapshot or transport miss).
    /// Returns `true` when the observable `(status, ok, issues)` changed and should be broadcast.
    pub fn record_probe(&self, outcome: Result<wire::MemoryServiceHealth, String>) -> bool {
        self.record_probe_at(outcome, std::time::Instant::now(), crate::now_rfc3339())
    }

    pub fn record_probe_at(
        &self,
        outcome: Result<wire::MemoryServiceHealth, String>,
        now: std::time::Instant,
        now_rfc3339: String,
    ) -> bool {
        let mut g = self.inner.lock().unwrap();
        let next = match outcome {
            Ok(snap) => {
                g.consecutive_misses = 0;
                snap
            }
            Err(_) => {
                g.consecutive_misses = g.consecutive_misses.saturating_add(1);
                if g.consecutive_misses == 1 {
                    // First transient miss: preserve the worse of the previous status and Warning,
                    // keeping prior active issues alongside the missed-check alert so an active
                    // Error state is never downgraded to amber for one interval.
                    let prev_status = g
                        .snapshot
                        .as_ref()
                        .map(|s| s.status)
                        .unwrap_or(wire::MemoryHealthStatus::Ok);
                    let next_status = worst_status(prev_status, wire::MemoryHealthStatus::Warning);
                    let mut issues = g
                        .snapshot
                        .as_ref()
                        .map(|s| {
                            s.issues
                                .iter()
                                .filter(|i| i.code != "health_probe_missed")
                                .cloned()
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    issues.push(wire::MemoryHealthIssue {
                        code: "health_probe_missed".into(),
                        severity: wire::MemoryIssueSeverity::Warning,
                        summary: "Memory service did not respond to its latest health check".into(),
                        since: Some(now_rfc3339.clone()),
                    });
                    issues.sort_by_key(|i| match i.severity {
                        wire::MemoryIssueSeverity::Error => 0u8,
                        wire::MemoryIssueSeverity::Warning => 1u8,
                    });
                    issues.truncate(MAX_HEALTH_ISSUES);
                    wire::MemoryServiceHealth {
                        status: next_status,
                        ok: false,
                        issues,
                        checked_at: now_rfc3339,
                    }
                } else {
                    wire::MemoryServiceHealth {
                        status: wire::MemoryHealthStatus::Unreachable,
                        ok: false,
                        issues: vec![wire::MemoryHealthIssue {
                            code: "memory_unreachable".into(),
                            severity: wire::MemoryIssueSeverity::Error,
                            summary: "Memory service is unreachable".into(),
                            since: Some(now_rfc3339.clone()),
                        }],
                        checked_at: now_rfc3339,
                    }
                }
            }
        };
        g.last_updated = Some(now);
        let sig = (next.status, next.ok, next.issues.clone());
        let changed = g.last_broadcast_sig.as_ref() != Some(&sig);
        g.last_broadcast_sig = Some(sig);
        g.snapshot = Some(next);
        changed
    }

    /// Current effective snapshot for `wire::MemoryInfo.service_health`, enforcing startup `Checking`
    /// and `> 90s` staleness expiry.
    pub fn effective_snapshot(&self, configured: bool) -> Option<wire::MemoryServiceHealth> {
        self.effective_snapshot_at(configured, std::time::Instant::now(), &crate::now_rfc3339())
    }

    pub fn effective_snapshot_at(
        &self,
        configured: bool,
        now: std::time::Instant,
        now_rfc3339: &str,
    ) -> Option<wire::MemoryServiceHealth> {
        if !configured {
            return None;
        }
        let g = self.inner.lock().unwrap();
        match (&g.snapshot, g.last_updated) {
            (None, _) | (_, None) => Some(wire::MemoryServiceHealth {
                status: wire::MemoryHealthStatus::Checking,
                ok: false,
                issues: Vec::new(),
                checked_at: now_rfc3339.to_owned(),
            }),
            (Some(snap), Some(at)) => {
                if now.saturating_duration_since(at) > MEMORY_HEALTH_STALE_AFTER {
                    Some(wire::MemoryServiceHealth {
                        status: wire::MemoryHealthStatus::Unreachable,
                        ok: false,
                        issues: vec![wire::MemoryHealthIssue {
                            code: "health_probe_stale".into(),
                            severity: wire::MemoryIssueSeverity::Error,
                            summary: "Memory health check is stale (no recent response)".into(),
                            since: Some(snap.checked_at.clone()),
                        }],
                        checked_at: snap.checked_at.clone(),
                    })
                } else {
                    Some(snap.clone())
                }
            }
        }
    }

    /// Check whether a previously fresh snapshot has now crossed the staleness threshold and needs broadcast.
    pub fn check_staleness_changed(&self, configured: bool) -> bool {
        if !configured {
            return false;
        }
        let now = std::time::Instant::now();
        let now_rfc = crate::now_rfc3339();
        let mut g = self.inner.lock().unwrap();
        let is_stale = g
            .last_updated
            .is_some_and(|at| now.saturating_duration_since(at) > MEMORY_HEALTH_STALE_AFTER);
        if !is_stale {
            return false;
        }
        let since = g.snapshot.as_ref().map(|s| s.checked_at.clone()).unwrap_or(now_rfc);
        let stale_issues = vec![wire::MemoryHealthIssue {
            code: "health_probe_stale".into(),
            severity: wire::MemoryIssueSeverity::Error,
            summary: "Memory health check is stale (no recent response)".into(),
            since: Some(since),
        }];
        let sig = (wire::MemoryHealthStatus::Unreachable, false, stale_issues);
        let changed = g.last_broadcast_sig.as_ref() != Some(&sig);
        if changed {
            g.last_broadcast_sig = Some(sig);
        }
        changed
    }
}

/// Query `GET {store}/health` and extract the optional `"pass"` status object.
pub async fn fetch_pass_status(store_url: &str) -> Result<wire::MemoryActionResult, String> {
    let client = datalake_action_client()?;
    let url = format!("{}/health", store_url.trim_end_matches('/'));
    let resp = match client.get(&url).send().await {
        Ok(r) => r,
        Err(e) => {
            return Ok(wire::MemoryActionResult {
                ok: false,
                message: format!("Could not reach memory service: {e}"),
                code: Some("unreachable".into()),
                retry_after_s: None,
                pass: None,
            });
        }
    };
    if !resp.status().is_success() {
        return Ok(wire::MemoryActionResult {
            ok: false,
            message: format!("Memory health returned HTTP {}.", resp.status().as_u16()),
            code: Some(format!("http_{}", resp.status().as_u16())),
            retry_after_s: None,
            pass: None,
        });
    }
    let body = resp.text().await.unwrap_or_default();
    let pass = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| v.get("pass").cloned())
        .and_then(|p| serde_json::from_value::<wire::MemoryPassStatus>(p).ok());
    Ok(wire::MemoryActionResult {
        ok: true,
        message: String::new(),
        code: None,
        retry_after_s: None,
        pass,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_launch_option_always_wins_over_the_switch() {
        assert!(super::capturing(true, true));
        assert!(!super::capturing(true, false));
        assert!(!super::capturing(false, true));
        assert!(!super::capturing(false, false));
    }

    #[test]
    fn an_install_captures_when_its_config_names_a_datalake_and_the_env_file_still_wins() {
        use super::Memory;
        let lake = Some("http://datalake-box:8701/");
        let told = std::env::var("DT_SERVICE").map_or(true, |v| v.trim().is_empty());
        // No switch set (an archive install): the bootstrap file decides.
        let m = Memory::deciding(None, lake);
        assert!(m.store.is_some() && m.off_because.is_none());
        if told {
            assert_eq!(m.store.as_deref(), Some("http://datalake-box:8701"));
            assert!(m.from_bootstrap);
        }
        let m = Memory::deciding(None, None);
        assert_eq!((m.store, m.off_because.as_deref()), (None, Some("~/.pioneer/config names no Datalake Service")));
        let m = Memory::deciding(Some(""), None);
        assert_eq!(m.store, None);
        // Set in the environment (our instances' files): it wins, a Datalake named or not.
        let m = Memory::deciding(Some("off"), lake);
        assert_eq!((m.store, m.off_because.as_deref()), (None, Some("this instance's env file doesn't turn capture on")));
        assert!(Memory::deciding(Some("on"), lake).store.is_some());
    }

    #[test]
    fn a_missing_client_is_said_as_not_installed() {
        let dir = std::env::temp_dir().join(format!("pioneer-dt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut m = super::Memory { store: Some("http://127.0.0.1:8701".into()), dt: dir.join("dt"), ..Default::default() };
        assert_eq!(m.why_not().as_deref(), Some(format!("the memory client is not installed (looked for {})", dir.join("dt").display()).as_str()));
        std::fs::write(dir.join("dt"), "#!/bin/sh\n").unwrap();
        assert_eq!(m.client(), Some(dir.join("dt")));
        assert_eq!(m.why_not(), None);
        m.store = None;
        m.off_because = Some("~/.pioneer/config names no Datalake Service".into());
        assert_eq!(m.why_not().as_deref(), Some("~/.pioneer/config names no Datalake Service"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stale_memory_icons_pending_file_is_ignored_and_never_surfaces_in_about_pending() {
        let dir = std::env::temp_dir().join(format!(
            "icons-stale-ignored-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let state_dir = dir.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let stale_path = state_dir.join("memory-icons-pending.json");
        std::fs::write(
            &stale_path,
            serde_json::json!([{
                "session": "s1",
                "id": "builder__chat-s1",
                "since": "2026-12-01T00:00:00Z",
                "attempts": 0,
                "next_at": 0,
                "error": "the memory doesn't take a chat's icon yet",
                "file": "",
                "icon": "🤖"
            }])
            .to_string(),
        )
        .unwrap();

        let state = crate::features::tests::test_state(&state_dir, wire::DevFlags::default_on_with(&[]));
        let entry: wire::SessionEntry = serde_json::from_value(serde_json::json!({
            "session_id": "s1",
            "agent": "harness/builder",
            "kind": "harness",
            "folder": crate::folder(&dir),
            "title": "Test",
            "state": wire::SessionState::Idle,
            "updated_at": crate::now_rfc3339(),
        }))
        .unwrap();
        state.sessions.write().await.push(entry);

        // Pre-existing on-disk memory-icons-pending.json is cleaned up on startup and never surfaces in about.memory.pending.
        assert!(!stale_path.exists(), "startup must remove stale memory-icons-pending.json");
        let pending_before = match state.settings_msg() {
            wire::HostToPage::Settings(st) => st.about.memory.pending,
            other => panic!("expected HostToPage::Settings, got {other:?}"),
        };
        assert!(pending_before.is_empty(), "expected 0 pending items, got {pending_before:?}");

        // Setting a chat icon keeps icons strictly local and creates no pending retry.
        state
            .set_icon(
                &agent_client_protocol_schema::v1::SessionId::new("s1"),
                Some(wire::icon::IconInput::Emoji("🤖".into())),
            )
            .await
            .unwrap();
        assert!(!stale_path.exists(), "set_icon must not create memory-icons-pending.json");
        let pending_after = match state.settings_msg() {
            wire::HostToPage::Settings(st) => st.about.memory.pending,
            other => panic!("expected HostToPage::Settings, got {other:?}"),
        };
        assert!(pending_after.is_empty(), "expected 0 pending items after set_icon, got {pending_after:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_harness_chat_is_labelled_by_its_agent() {
        assert_eq!(super::store_id("harness/builder", "3f2a"), "builder__chat-3f2a");
        assert_eq!(super::store_id("harness/agent1", "9"), "agent1__chat-9");
    }

    /// B4: a store id is asked of the agent's entry, today's rule the default; every entry's id is as before (each that
    /// declares a rule declares today's), so every send's id is unchanged.
    #[test]
    fn a_store_id_is_asked_of_the_entry_and_is_as_before() {
        for d in crate::agent::AGENTS {
            for s in ["3f2a", "D3A1", "-x"] {
                assert_eq!(super::store_id(d.id, s), super::default_store_id(d.id, s), "{}", d.id);
                if let Some(rule) = d.memory_keys.store_id {
                    assert_eq!(rule(d.id, s), super::store_id(d.id, s), "{}", d.id);
                }
            }
        }
        assert_eq!(super::store_id("antigravity", "A1"), "antigravity__chat-A1");
        assert_eq!(super::store_id("no-such-agent", "A1"), "no-such-agent__chat-A1");
    }

    /// `icon-held-under-its-store-id` (B4): off, a held icon's id as before (an entry's own rule, else the chat's id
    /// here); on, a chat sent from this app's record by its store id, every other chat by its own id. Our harness's and
    /// Claude's, Codex's are the same either way; only a record-sent chat whose entry declares no rule moves.
    #[test]
    fn a_held_icon_waits_under_the_chats_store_id_with_the_flag_on() {
        let e = |sid: &str, agent: &str, kind: &str, agent_session: Option<&str>| -> wire::SessionEntry {
            let mut v = serde_json::json!({ "session_id": sid, "agent": agent, "kind": kind, "folder": { "path": "/tmp", "name": "tmp" },
                "title": null, "state": "idle", "updated_at": "2026-12-05T00:00:00Z" });
            if let Some(a) = agent_session {
                v["agent_session"] = serde_json::json!(a);
            }
            serde_json::from_value(v).unwrap()
        };
        let ag = e("G1", "antigravity", "antigravity", Some("A1"));
        let hb = e("H1", "harness/builder", "harness", None);
        let cl = e("c1aude00-0000-4000-8000-0000000d3c01", "claude", "claude", None);
        let cx = e("019a0c0d-0000-7000-8000-0000000d3c02", "codex", "codex", None);
        assert_eq!(super::icon_id(&ag), "antigravity__chat-A1");
        assert_eq!(super::icon_id(&hb), "builder__chat-H1");
        assert_eq!(super::icon_id(&cl), cl.session_id.0.to_string());
        assert_eq!(super::icon_id(&cx), cx.session_id.0.to_string());
    }

    #[test]
    fn a_session_is_one_key_whichever_file_of_it_is_sent() {
        use std::path::Path;
        let k = |h: &str, p: &str| super::lock_key(h, Path::new(p));
        let main = k("claude-code", "/h/.claude/projects/-p/0a1b.jsonl");
        assert_eq!(main, "claude:0a1b");
        assert_eq!(k("claude-code", "/h/.claude/projects/-p/0a1b/subagents/agent-x.jsonl"), main);
        assert_eq!(k("claude-code", "/h/.claude/projects/-p/0a1b/subagents/workflows/w/agent-y.jsonl"), main);
        assert_eq!(k("side", "/h/.claude/projects/-p/0a1b/tool-results/t.txt"), main);
        assert_eq!(k("side", "/h/.claude/projects/-p/memory/notes.md"), "claude-memory:-p");
        let dir = std::env::temp_dir().join(format!("lockkey-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let parent = dir.join("rollout-a.jsonl");
        std::fs::write(&parent, "{\"type\":\"session_meta\",\"payload\":{\"id\":\"T1\"}}\n").unwrap();
        let spawned = dir.join("rollout-b.jsonl");
        std::fs::write(&spawned, "{\"type\":\"session_meta\",\"payload\":{\"id\":\"T2\",\"source\":{\"subagent\":{\"thread_spawn\":{\"parent_thread_id\":\"T1\"}}}}}\n").unwrap();
        assert_eq!(super::lock_key("codex", &parent), "codex:T1");
        assert_eq!(super::lock_key("codex", &spawned), "codex:T1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_records_are_the_clients_own_per_store() {
        let r = super::client_records("http://127.0.0.1:8701");
        assert!(r.ends_with("127.0.0.1_8701"), "{}", r.display());
    }

    #[test]
    fn how_far_behind_in_words() {
        let b = |disk, store| wire::MemoryBehind { id: "x".into(), what: "conversation".into(), disk, store }.how_far();
        assert_eq!(b(4, 0), "not in the store (0 of 4 rows)");
        assert_eq!(b(4, 2), "2 rows behind (the store holds 2 of 4)");
        assert_eq!(b(4, 3), "1 row behind (the store holds 3 of 4)");
    }

    #[test]
    fn a_failed_send_waits_longer_each_time_and_survives_a_restart() {
        assert_eq!((super::backoff(1, 30), super::backoff(2, 30), super::backoff(3, 30), super::backoff(9, 30)), (30, 60, 120, 900));
        let dir = std::env::temp_dir().join(format!("pending-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("memory-pending.json");
        let mut p = super::PendingFile::load(f.clone());
        p.failed("s1", "builder__chat-s1", "/f.json", "unreachable", 1000, 30);
        p.failed("s1", "builder__chat-s1", "/f.json", "unreachable", 1030, 30);
        assert_eq!(p.due(1060), Vec::<String>::new());
        let q = super::PendingFile::load(f);
        assert_eq!((q.items.len(), q.items[0].attempts, q.items[0].next_at, q.items[0].file.as_str()), (1, 2, 1090, "/f.json"));
        assert_eq!(q.due(1090), vec!["s1".to_string()]);
        let mut q = q;
        assert!(q.done("s1") && q.items.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The spool answers the store's questions as the client's Claude and Codex readers do: the same
    /// roles and kinds, an image's bytes with its message, a child named under its chat.
    #[test]
    fn a_spool_says_who_talks_carries_bytes_and_names_its_children() {
        use agent_client_protocol_schema::v1::{ContentBlock, ContentChunk, ImageContent, SessionId, SessionNotification, SessionUpdate};
        let dir = std::env::temp_dir().join(format!("spool-{}", std::process::id()));
        let kept = super::Kept::under(&dir);
        std::fs::create_dir_all(kept.images.join("s1")).unwrap();
        std::fs::write(kept.images.join("s1/abc.png"), b"\x89PNG fake").unwrap();
        let ev = |u: SessionUpdate| wire::HistoryEvent { seq: 0, update: Some(SessionNotification::new(SessionId::new("s1"), u)), turn_end: None };
        let mut img = ImageContent::new("", "image/png");
        let mut meta = serde_json::Map::new();
        meta.insert("agentChat".into(), serde_json::json!({ "image": "s1/abc.png" }));
        img.meta = Some(meta);
        let events = vec![
            ev(SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::from("look at "))),),
            ev(SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::from("this")))),
            ev(SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::Image(img)))),
            ev(SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from("a picture")))),
        ];
        let doc = super::spool_of("builder__chat-s1", "t", "/p", "s1", &super::Answers { kind: "conversation", parent: String::new(), is_subagent: false }, &events, &kept);
        assert_eq!((doc["kind"].as_str(), doc["is_subagent"].as_bool()), (Some("conversation"), Some(false)));
        let m = doc["messages"].as_array().unwrap();
        assert_eq!((m[0]["role"].as_str(), m[0]["kind"].as_str()), (Some("user"), Some("message")));
        let parts = m[0]["text"].as_array().expect("text and an image are parts");
        assert_eq!(parts[0]["text"].as_str(), Some("look at this"));
        assert_eq!((parts[1]["type"].as_str(), parts[1]["source"]["media_type"].as_str()), (Some("image"), Some("image/png")));
        assert!(!parts[1]["source"]["data"].as_str().unwrap().is_empty());
        // Text alone stays plain text, as before.
        assert_eq!((m[1]["role"].as_str(), m[1]["kind"].as_str(), m[1]["text"].as_str()), (Some("assistant"), Some("response"), Some("a picture")));
        assert_eq!(super::child_id("builder__chat-s1", "s1:explorer:1"), "builder__chat-s1__subagents__s1_explorer_1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_store_is_named_by_its_port() {
        assert_eq!(super::store_name(Some("http://127.0.0.1:8701")), "127.0.0.1:8701");
        assert_eq!(super::store_name(Some("http://127.0.0.1:9001")), "127.0.0.1:9001");
        assert!(super::store_name(None).starts_with("none"));
    }

    #[test]
    fn the_spool_label_is_pioneer_unless_the_flag_and_the_client_both_take_the_agent() {
        use super::{agent_label, help_takes_open_labels, label_for, refused_label};
        // Off: always pioneer, whatever the agent or the client.
        for agent in ["antigravity", "opencode", "harness/builder", "", "codex"] {
            assert_eq!(label_for(false, agent, true), "pioneer");
            assert_eq!(label_for(false, agent, false), "pioneer");
        }
        // On, a client that takes it: the agent's own id.
        assert_eq!(label_for(true, "antigravity", true), "antigravity");
        assert_eq!(label_for(true, "opencode", true), "opencode");
        // On, a client that doesn't: pioneer, never a new name.
        assert_eq!(label_for(true, "antigravity", false), "pioneer");
        // On, an id that isn't a name the client takes: pioneer.
        for agent in ["harness/builder", "", "Antigravity", "-x", "side", "claude-code", "codex", "a b", &"a".repeat(65)] {
            assert_eq!(agent_label(agent), None, "{agent}");
            assert_eq!(label_for(true, agent, true), "pioneer", "{agent}");
        }
        assert_eq!(agent_label(&"a".repeat(64)), Some("a".repeat(64).as_str()));
        assert_eq!(agent_label("0pen_code-2"), Some("0pen_code-2"));
        // The probe: the client's own --help answers, off and on (memory-open-agent-label).
        let fixed = "usage: dt post [-h] --host {claude-code,codex,pioneer} [--from-event]\n  --host {claude-code,codex,pioneer}";
        let open = "usage: dt post [-h] --host AGENT [--from-event] [--session SESSION]\n  --host AGENT       claude-code, codex, or any agent whose chat is a Gateway";
        assert!(!help_takes_open_labels(true, fixed));
        assert!(help_takes_open_labels(true, open));
        assert!(!help_takes_open_labels(false, open), "a --help that failed takes nothing");
        assert!(!help_takes_open_labels(true, "sent"), "an answer naming no --host takes nothing");
        // A refusal for the name: argparse's exit 2 on --host; anything else is an ordinary failure, kept pending.
        assert!(refused_label(Some(2), "dt post: error: argument --host: invalid choice: 'antigravity' (choose from 'claude-code', 'codex', 'pioneer')"));
        assert!(!refused_label(Some(1), "argument --host: invalid choice"));
        assert!(!refused_label(Some(2), "dt post: error: the store did not answer"));
        assert!(!refused_label(None, "could not start"));
    }

    #[test]
    fn a_pending_send_keeps_its_agent() {
        let dir = std::env::temp_dir().join(format!("pioneer-pending-agent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("memory-pending.json");
        let mut p = super::PendingFile::load(path.clone());
        p.failed_for("s1", "antigravity__chat-s1", "/f.json", "antigravity", "unreachable", 1000, 30);
        p.failed("s1", "antigravity__chat-s1", "/f.json", "unreachable", 1030, 30);
        let again = super::PendingFile::load(path);
        assert_eq!(again.items[0].agent, "antigravity");
        assert_eq!(again.items[0].attempts, 2);
        // A file from before has no agent: it is sent as pioneer.
        let old: super::Pending = serde_json::from_str(r#"{"session":"s","id":"i","since":"","attempts":1,"next_at":0,"error":""}"#).unwrap();
        assert_eq!(old.agent, "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_chats_label_is_the_same_declared_or_worked_out() {
        // `agents-declare-route-and-label`: whatever and the client say, every agent's next spool label is the same
        // with its label declared as worked out from its id before (B19).
        let dir = std::env::temp_dir().join(format!("pioneer-label-declared-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dt = dir.join("dt");
        std::fs::write(&dt, "#!/bin/sh\n").unwrap();
        let key = (dt.clone(), std::fs::metadata(&dt).and_then(|x| x.modified()).ok());
        for takes in [false, true] {
            let label = |agent: &str| {
                let m = super::Memory { store: Some("http://127.0.0.1:9".into()), dt: dt.clone(), ..Default::default() };
                m.label_probe.0.lock().unwrap().found = Some((key.clone(), takes));
                super::spool_host_now(&m, agent)
            };
            assert_eq!(label("antigravity"), if takes { "antigravity" } else { "pioneer" });
            assert_eq!(label("harness/builder"), "pioneer");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An agent whose own files memory's client reads (Claude, Codex) declares its label and is never sent a spool
    /// post, so no line says it declares none, and the sweep asks no spool label of it.
    #[tokio::test]
    async fn no_held_label_line_for_an_agent_that_reads_its_own_files() {
        let m = super::Memory { store: Some("http://127.0.0.1:9".into()), ..Default::default() };
        let own: Vec<_> = crate::agent::AGENTS.iter().filter(|d| matches!(d.memory_keys.capture, Some(crate::agent::Capture::OwnFiles { .. }))).collect();
        assert!(own.iter().any(|d| d.id == "codex") && own.iter().any(|d| d.id == "claude"));
        for d in &own {
            assert_eq!(super::spool_host(&m, d.id).await, super::PIONEER_LABEL);
        }
        let told = m.label_probe.0.lock().unwrap().told.clone();
        assert!(told.iter().all(|t| !t.contains("declares no label")), "{told:?}");
        assert!(own.iter().all(|d| told.iter().all(|t| !t.contains(&format!("{:?}", d.id)))), "{told:?}");
        // The sweep's spool labels leave them out.
        let flags = crate::agent::all_flags();
        let entries: Vec<wire::SessionEntry> = own
            .iter()
            .copied()
            .chain(crate::agent::AGENTS.iter().filter(|d| d.id == "antigravity"))
            .map(|d| {
                serde_json::from_value(serde_json::json!({ "session_id": format!("s-{}", d.id), "agent": d.id, "kind": d.kind, "folder": { "path": "/tmp", "name": "tmp" },
                    "title": null, "state": "idle", "updated_at": "2026-12-05T00:00:00Z" }))
                .unwrap()
            })
            .collect();
        let labels = crate::sweep::spool_labels(&m, &flags, &entries).await;
        assert!(own.iter().all(|d| !labels.contains_key(d.id)), "{labels:?}");
        assert!(labels.contains_key("antigravity"), "an agent sent from this app's record is still asked: {labels:?}");
    }

    #[test]
    fn settings_shows_the_label_the_next_post_would_use() {
        let dir = std::env::temp_dir().join(format!("pioneer-label-now-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dt = dir.join("dt");
        std::fs::write(&dt, "#!/bin/sh\n").unwrap();
        let m = super::Memory { store: Some("http://127.0.0.1:9".into()), dt: dt.clone(), ..Default::default() };
        // Client not asked yet: pioneer (the next post asks first).
        assert_eq!(super::spool_host_now(&m, "antigravity"), "pioneer");
        let key = (dt.clone(), std::fs::metadata(&dt).and_then(|x| x.modified()).ok());
        m.label_probe.0.lock().unwrap().found = Some((key.clone(), true));
        assert_eq!(super::spool_host_now(&m, "antigravity"), "antigravity");
        assert_eq!(super::spool_host_now(&m, "harness/builder"), "pioneer");
        m.label_probe.0.lock().unwrap().found = Some((key, false));
        assert_eq!(super::spool_host_now(&m, "antigravity"), "pioneer");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Lock-In #4: `give_name` uses `dt name` exclusively (zero embedded
    /// Python fallback) and returns `Err((known, why))` when `dt` is missing or exits with status 2; zero embedded
    /// Python invocations remain anywhere in `host/src/`.
    #[tokio::test]
    async fn give_name_returns_err_when_dt_missing_or_exit_2_and_zero_embedded_python_remains() {
        use std::os::unix::fs::PermissionsExt;
        // Guard: no embedded Python memory fallback remains in host/src/.
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        assert!(!src_dir.join("give_name.py").exists(), "give_name.py must be deleted");
        assert!(!src_dir.join("caught_up.py").exists(), "caught_up.py must be deleted");
        for file in ["memory.rs", "dtview.rs", "server.rs", "sweep.rs", "main.rs"] {
            let content = std::fs::read_to_string(src_dir.join(file)).unwrap();
            assert!(!content.contains(concat!("include_str!(\"", "give_name.py\")")), "{file} still embeds give_name.py");
            assert!(!content.contains(concat!("include_str!(\"", "caught_up.py\")")), "{file} still embeds caught_up.py");
            assert!(!content.contains(concat!("from dt.hosts ", "import _session_id")), "{file} still embeds inline _session_id python");
            assert!(!content.contains(concat!("python", " -I -c")), "{file} still invokes embedded py fallback");
        }

        let base = std::env::temp_dir().join(format!("pioneer-give-name-no-py-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let target = super::NameFor::Session("pio_test-123".into());
        // Missing dt binary.
        let mem_missing = super::Memory {
            store: Some("http://127.0.0.1:9".into()),
            dt: base.join("missing-dt"),
            ..Default::default()
        };
        let (known, why) = super::give_name(&mem_missing, &target, "My Chat").await.expect_err("missing dt must err");
        assert_eq!(known, "pio_test-123");
        assert!(!why.is_empty());

        // Stub dt exiting 2 (old client without `dt name`).
        let stub = base.join("dt-exit2");
        std::fs::write(&stub, "#!/bin/sh\necho 'usage: dt' >&2\nexit 2\n").unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mem_exit2 = super::Memory {
            store: Some("http://127.0.0.1:9".into()),
            dt: stub,
            ..Default::default()
        };
        let (known2, why2) = super::give_name(&mem_exit2, &target, "My Chat").await.expect_err("exit-2 dt must err");
        assert_eq!(known2, "pio_test-123");
        assert!(!why2.is_empty());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn m2_arguments_join_each_value_to_its_option() {
        use super::{NameFor, m2};
        let p = std::path::PathBuf::from("/h/.agent/projects/-tmp-x/abc.jsonl");
        assert_eq!(m2::id_args("label-a", &p), ["id", "--host=label-a", "/h/.agent/projects/-tmp-x/abc.jsonl"]);
        assert_eq!(m2::name_args(&NameFor::Session("-tmp-x__abc".into()), "-a name"), ["name", "--name=-a name", "--session=-tmp-x__abc"]);
        assert_eq!(m2::name_args(&NameFor::File { host: "label-b".into(), path: p.clone() }, "N"), ["name", "--name=N", "--host=label-b", "/h/.agent/projects/-tmp-x/abc.jsonl"]);
    }

    #[test]
    fn m2_answers_are_read_as_today() {
        use super::m2;
        assert_eq!(m2::read_id(Ok(r#"{"id": "-tmp-x__abc", "host": "h", "path": "/p"}"#.into())), Ok("-tmp-x__abc".into()));
        assert_eq!(m2::read_id(Err((Some(1), "no id: ValueError: gone".into()))), Err("no id: ValueError: gone".into()));
        assert_eq!(m2::read_name(Ok(r#"{"ok": true, "id": "s1", "count": 9, "error": ""}"#.into())), Ok("s1".into()));
        assert_eq!(
            m2::read_name(Err((Some(1), r#"{"ok": false, "id": "s1", "count": null, "error": "cursor_mismatch: moved"}"#.into()))),
            Err(("s1".into(), "cursor_mismatch: moved".into()))
        );
        // Its record log not written: a line on stderr after the answer.
        assert_eq!(m2::read_name(Ok(concat!(r#"{"ok": true, "id": "s1", "count": 2, "error": ""}"#, "\ncannot write state log: denied").into())), Ok("s1".into()));
        assert_eq!(m2::read_name(Err((Some(2), "usage: dt name ...\ndt name: error: name takes --session <id>".into()))).unwrap_err().0, "");
    }

    #[tokio::test]
    async fn m2_startup_probe_skips_dt_when_no_store_configured_and_probes_when_configured() {
        use std::os::unix::fs::PermissionsExt;
        use super::{Memory, m2};

        let base = std::env::temp_dir().join(format!(
            "pioneer-m2-probe-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let log = base.join("dt-calls.log");
        let stub = base.join("dt");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&stub).unwrap();
            f.write_all(format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n", log.display()).as_bytes()).unwrap();
            f.sync_all().unwrap();
        }
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Capture / Datalake disabled (`store: None`): `dt` must never be spawned.
        let mem_off = Memory { store: None, dt: stub.clone(), ..Default::default() };
        assert!(m2::probe_if_configured(&mem_off).await.is_none());
        assert!(!log.exists(), "dt must not be called when memory capture is disabled");

        // Capture / Datalake enabled (`store: Some(...)`): startup probe invokes `dt id --help`.
        let mem_on = Memory { store: Some("http://127.0.0.1:8701".into()), dt: stub, ..Default::default() };
        assert_eq!(m2::probe_if_configured(&mem_on).await, Some(Ok(())));
        let recorded = std::fs::read_to_string(&log).expect("dt should be invoked when store is configured");
        assert_eq!(recorded.lines().collect::<Vec<_>>(), vec!["id --help"]);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn pio_icon_id_and_pending_live_metadata_roundtrip_rollback_safe() {
        let mut entry = wire::SessionEntry {
            session_id: agent_client_protocol_schema::v1::SessionId::new("pio_12345678-1234-4123-8123-1234567890ab"),
            agent: wire::AgentId("test-agent".into()),
            kind: crate::agent::AGENTS[0].kind,
            folder: wire::Folder { path: "/tmp/proj".into(), name: "proj".into(), display: "proj".into(), branch: None },
            title: None,
            state: wire::SessionState::Idle,
            updated_at: String::new(),
            modes: None,
            subagents: vec![],
            config_options: None,
            usage: None,
            commands: vec![],
            name: Some("Named".into()),
            archived_at: None,
            elsewhere: None,
            steering: None,
            prompt_caps: None,
            parent: None,
            tasks: vec![],
            agent_session: Some(agent_client_protocol_schema::v1::SessionId::new("ext-999")),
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
        assert_eq!(super::icon_id(&entry), "pio_12345678-1234-4123-8123-1234567890ab");
        entry.name = None;

        let path = std::env::temp_dir().join(format!("pioneer-pending-live-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut pf = super::PendingFile::load(path.clone());
        pf.failed_live(
            "pio_12345678-1234-4123-8123-1234567890ab",
            "pio_12345678-1234-4123-8123-1234567890ab",
            "test-agent",
            "pioneer",
            "/tmp/proj",
            "My Chat",
            "ext-999",
            "connection refused",
            1000,
            60,
        );
        let reloaded = super::PendingFile::load(path.clone());
        assert_eq!(reloaded.items.len(), 1);
        let item = &reloaded.items[0];
        assert!(item.live_capture);
        assert_eq!(item.source, "pioneer");
        assert_eq!(item.project, "/tmp/proj");
        assert_eq!(item.title, "My Chat");
        assert_eq!(item.external_id, "ext-999");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn legacy_spool_structured_roles_two_sided_no_merge_and_count_parity() {
        use agent_client_protocol_schema::v1::{
            ContentBlock, ContentChunk, SessionId, SessionNotification, SessionUpdate, TextContent,
        };
        let sid = "legacy-roles-1";
        let make_ev = |seq: u64, chunk: ContentChunk| wire::HistoryEvent {
            seq,
            update: Some(SessionNotification::new(SessionId::new(sid), SessionUpdate::UserMessageChunk(chunk))),
            turn_end: None,
        };
        let mut mail1 = ContentChunk::new(ContentBlock::Text(TextContent::new("Mail A")));
        let m_meta = wire::mail::MailMeta {
            mailbox: "worker-alpha".into(),
            file: "a.md".into(),
            path: "/tmp/a.md".into(),
            project: None,
            header: wire::mail::MailHeader {
                from: "lead-alpha".into(),
                to: "worker-alpha".into(),
                kind: "request".into(),
                re: "-".into(),
                needs_reply: "no".into(),
                touches: "".into(),
            },
            words: "Mail A".into(),
            sender_chat: None,
        };
        let mut m1_map = serde_json::Map::new();
        m1_map.insert("agentChatMail".into(), serde_json::to_value(&m_meta).unwrap());
        mail1.meta = Some(m1_map.clone());
        let mut mail2 = ContentChunk::new(ContentBlock::Text(TextContent::new("Mail B")));
        mail2.meta = Some(m1_map);
        let mut sys = ContentChunk::new(ContentBlock::Text(TextContent::new("Wake up")));
        sys.meta = Some(wire::system_notice_meta("wake", "gateway"));
        let notif = ContentChunk::new(ContentBlock::Text(TextContent::new("<task-notification>done</task-notification>")));
        let human1 = ContentChunk::new(ContentBlock::Text(TextContent::new("hi ")));
        let human2 = ContentChunk::new(ContentBlock::Text(TextContent::new("there")));

        let events = vec![
            make_ev(1, mail1),
            make_ev(2, mail2),
            make_ev(3, sys),
            make_ev(4, notif),
            make_ev(5, human1),
            make_ev(6, human2),
        ];

        // Flag ON: 5 distinct rows (batched mails, system notice, task notification never merge; human chunks merge).
        let on = super::messages_with_roles(&events, sid, &super::Kept::default(), true);
        let pairs: Vec<(&str, &str)> = on.iter().map(|m| (m.role.as_str(), m.kind.as_str())).collect();
        assert_eq!(
            pairs,
            vec![
                ("mail", "mail"),
                ("mail", "mail"),
                ("system", "system_notice"),
                ("system", "task_notification"),
                ("user", "message"),
            ]
        );
        assert_eq!(on[4].plain(), "hi there");

        // Counting path matches messages_with_roles().len() identically.
        let kept = super::Kept::default();
        let mut counter_on = super::Msgs::new_with_roles(sid, &kept, true, true);
        for e in &events {
            counter_on.feed(e);
        }
        assert_eq!(counter_on.count(), on.len());

        // Flag OFF: exact legacy parity — all 6 chunks merge into 1 ("user", "message").
        let off = super::messages_with_roles(&events, sid, &super::Kept::default(), false);
        assert_eq!(off.len(), 1);
        assert_eq!((off[0].role.as_str(), off[0].kind.as_str()), ("user", "message"));
    }

    #[tokio::test]
    async fn datalake_on_demand_actions_handle_all_status_codes_and_send_no_browser_or_bearer_headers() {
        use axum::{
            Router,
            body::Bytes,
            http::{HeaderMap, StatusCode},
            routing::{get, post},
        };
        use std::sync::{Arc, Mutex};

        #[derive(Clone)]
        struct MockState {
            mode: Arc<Mutex<String>>,
            seen_headers: Arc<Mutex<Vec<(String, String, String)>>>,
        }

        let st = MockState {
            mode: Arc::new(Mutex::new("202".into())),
            seen_headers: Arc::new(Mutex::new(Vec::new())),
        };
        let st_pass = st.clone();
        let st_clean = st.clone();
        let st_health = st.clone();

        let app = Router::new()
            .route(
                "/pass/run",
                post(move |headers: HeaderMap, body: Bytes| {
                    let st = st_pass.clone();
                    async move {
                        assert_eq!(
                            headers.get("content-type").and_then(|v| v.to_str().ok()),
                            Some("application/json")
                        );
                        assert!(headers.get("origin").is_none(), "must not send Origin header");
                        assert!(headers.get("sec-fetch-site").is_none(), "must not send Sec-Fetch-Site header");
                        assert!(headers.get("authorization").is_none(), "must not send Authorization header");
                        assert_eq!(body.as_ref(), b"{}");
                        st.seen_headers.lock().unwrap().push((
                            "/pass/run".into(),
                            String::from_utf8_lossy(&body).into_owned(),
                            st.mode.lock().unwrap().clone(),
                        ));
                        match st.mode.lock().unwrap().as_str() {
                            "202" => (
                                StatusCode::ACCEPTED,
                                r#"{"ok":true,"kind":"pass","status":"running","started":"2025-01-01T00:00:00Z","distil":true}"#,
                            ),
                            "200" => (
                                StatusCode::OK,
                                r#"{"ok":true,"kind":"pass","status":"done"}"#,
                            ),
                            "409" => (
                                StatusCode::CONFLICT,
                                r#"{"error":"already_running","message":"A memory pass is already running."}"#,
                            ),
                            "429" => (
                                StatusCode::TOO_MANY_REQUESTS,
                                r#"{"error":"cooldown","message":"Pass ran recently","detail":{"retry_after_s":42}}"#,
                            ),
                            "503" => (
                                StatusCode::SERVICE_UNAVAILABLE,
                                r#"{"error":"distiller_not_connected","message":"Memory builder is not connected."}"#,
                            ),
                            "401" => (
                                StatusCode::UNAUTHORIZED,
                                r#"{"error":"unauthorized","message":"Token required."}"#,
                            ),
                            _ => (StatusCode::NOT_FOUND, r#"{"error":"not_found"}"#),
                        }
                    }
                }),
            )
            .route(
                "/cleanup/run",
                post(move |headers: HeaderMap, body: Bytes| {
                    let st = st_clean.clone();
                    async move {
                        assert_eq!(
                            headers.get("content-type").and_then(|v| v.to_str().ok()),
                            Some("application/json")
                        );
                        assert!(headers.get("origin").is_none());
                        assert!(headers.get("sec-fetch-site").is_none());
                        assert!(headers.get("authorization").is_none());
                        assert_eq!(body.as_ref(), b"{}");
                        match st.mode.lock().unwrap().as_str() {
                            "202" => (
                                StatusCode::ACCEPTED,
                                r#"{"ok":true,"kind":"cleanup","status":"running","started":"2025-01-01T00:00:00Z"}"#,
                            ),
                            "200" => (
                                StatusCode::OK,
                                r#"{"ok":true,"kind":"cleanup","status":"done"}"#,
                            ),
                            "409" => (
                                StatusCode::CONFLICT,
                                r#"{"error":"not_a_table_bucket","message":"Cleanup is only supported on table buckets."}"#,
                            ),
                            _ => (StatusCode::NOT_FOUND, ""),
                        }
                    }
                }),
            )
            .route(
                "/health",
                get(move || {
                    let _ = &st_health;
                    async move {
                        (
                            StatusCode::OK,
                            r#"{"ok":true,"pass":{"running":false,"kind":null,"started":null,"last":{"kind":"pass","started":"2025-01-01T00:00:00Z","finished":"2025-01-01T00:00:18Z","seconds":18,"ok":true,"error":null}}}"#,
                        )
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let base = format!("http://{addr}");

        // 202 Accepted
        let r202 = super::trigger_pass(&base).await.unwrap();
        assert!(r202.ok && r202.message == "Synced and started pass");
        assert!(r202.pass.as_ref().is_some_and(|p| p.running && p.kind.as_deref() == Some("pass")));

        // 200 OK
        *st.mode.lock().unwrap() = "200".into();
        let r200 = super::trigger_cleanup(&base).await.unwrap();
        assert!(r200.ok && r200.message == "Cleanup finished");

        // 409 Conflict
        *st.mode.lock().unwrap() = "409".into();
        let r409 = super::trigger_pass(&base).await.unwrap();
        assert!(!r409.ok && r409.code.as_deref() == Some("already_running"));
        assert!(r409.message.contains("already running"));

        let c409 = super::trigger_cleanup(&base).await.unwrap();
        assert!(!c409.ok && c409.code.as_deref() == Some("not_a_table_bucket"));

        // 429 Cooldown with retry_after_s
        *st.mode.lock().unwrap() = "429".into();
        let r429 = super::trigger_pass(&base).await.unwrap();
        assert!(!r429.ok && r429.code.as_deref() == Some("cooldown") && r429.retry_after_s == Some(42));
        assert!(r429.message.contains("42s"), "{}", r429.message);

        // 503 Unavailable
        *st.mode.lock().unwrap() = "503".into();
        let r503 = super::trigger_pass(&base).await.unwrap();
        assert!(!r503.ok && r503.code.as_deref() == Some("distiller_not_connected"));

        // 401 Unauthorized
        *st.mode.lock().unwrap() = "401".into();
        let r401 = super::trigger_pass(&base).await.unwrap();
        assert!(!r401.ok && r401.code.as_deref() == Some("unauthorized"));

        // 404 Older Datalake
        *st.mode.lock().unwrap() = "404".into();
        let r404 = super::trigger_pass(&base).await.unwrap();
        assert!(!r404.ok && r404.code.as_deref() == Some("not_supported"));

        // GET /health additive pass status
        let health = super::fetch_pass_status(&base).await.unwrap();
        assert!(health.ok);
        let pass = health.pass.expect("pass object parsed");
        assert!(!pass.running);
        assert_eq!(pass.last.as_ref().and_then(|l| l.seconds), Some(18));

        srv.abort();

        // Unreachable endpoint
        let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_addr = dead.local_addr().unwrap();
        drop(dead);
        let runreach = super::trigger_pass(&format!("http://{dead_addr}")).await.unwrap();
        assert!(!runreach.ok && runreach.code.as_deref() == Some("unreachable"));
    }

    #[test]
    fn parse_service_health_enforces_closed_enums_sanitization_and_legacy_fallback() {
        let now = "2026-12-27T17:00:00Z".to_owned();

        // 1. Clean new-contract healthy response.
        let ok = super::parse_memory_service_health(
            r#"{"ok":true,"status":"ok","issues":[]}"#,
            now.clone(),
        );
        assert_eq!(ok.status, wire::MemoryHealthStatus::Ok);
        assert!(ok.ok);
        assert!(ok.issues.is_empty());
        assert_eq!(ok.checked_at, now);

        // 2. Fail-closed checks: unknown status, unknown/wrong-case severity, ok:false beside status:ok,
        // and status:error with empty issues must NEVER resolve to Ok.
        let degraded = super::parse_memory_service_health(
            r#"{"ok":true,"status":"degraded","issues":[]}"#,
            now.clone(),
        );
        assert_eq!(degraded.status, wire::MemoryHealthStatus::Error);
        assert!(!degraded.ok);

        let bad_sev = super::parse_memory_service_health(
            r#"{"ok":true,"status":"ok","issues":[{"code":"pass_failed","severity":"critical","summary":"x"}]}"#,
            now.clone(),
        );
        assert_eq!(bad_sev.status, wire::MemoryHealthStatus::Error);
        assert_eq!(bad_sev.issues[0].severity, wire::MemoryIssueSeverity::Error);

        let wrong_case_sev = super::parse_memory_service_health(
            r#"{"ok":true,"status":"ok","issues":[{"code":"pass_failed","severity":"Error","summary":"x"}]}"#,
            now.clone(),
        );
        assert_eq!(wrong_case_sev.status, wire::MemoryHealthStatus::Error);
        assert_eq!(wrong_case_sev.issues[0].severity, wire::MemoryIssueSeverity::Error);

        let mismatch = super::parse_memory_service_health(
            r#"{"ok":false,"status":"ok","issues":[]}"#,
            now.clone(),
        );
        assert_eq!(mismatch.status, wire::MemoryHealthStatus::Error);
        assert!(!mismatch.ok);
        assert!(!mismatch.issues.is_empty());

        let err_no_issues = super::parse_memory_service_health(
            r#"{"ok":false,"status":"error","issues":[]}"#,
            now.clone(),
        );
        assert_eq!(err_no_issues.status, wire::MemoryHealthStatus::Error);
        assert!(!err_no_issues.issues.is_empty());

        // Empty or unrelated JSON objects on legacy path must NEVER resolve green.
        for bogus in ["{}", r#"{"x":1}"#, r#"{"error":"not found"}"#] {
            let b = super::parse_memory_service_health(bogus, now.clone());
            assert_eq!(b.status, wire::MemoryHealthStatus::Error, "bogus={bogus}");
            assert!(!b.ok, "bogus={bogus}");
        }

        // Wrong-type legacy fields must fail closed rather than silently skipping.
        let bad_types = super::parse_memory_service_health(
            r#"{"ok":true,"storage_health":"bad","pass":123,"queue":{"failed":-1}}"#,
            now.clone(),
        );
        assert_eq!(bad_types.status, wire::MemoryHealthStatus::Error);
        assert!(!bad_types.ok);

        // 3. Strict field rules: code [a-z0-9_]{1,48}, RFC3339 since, BiDi/zero-width/control strip,
        // worst-of evaluated across all issues before capping to 8.
        let hostile = serde_json::json!({
            "ok": false,
            "status": "warning",
            "checked_at": "1999-01-01T00:00:00Z",
            "issues": (0..12).map(|i| serde_json::json!({
                "code": if i == 0 { "BAD CODE\n!" } else { "queue_failed" },
                "severity": if i == 10 { "error" } else { "warning" },
                "summary": format!("line1\n\u{202E}\u{200B}line2\t{}", "a".repeat(200)),
                "since": if i == 0 { "not-a-timestamp" } else { "2026-12-27T16:27:38Z" },
            })).collect::<Vec<_>>()
        })
        .to_string();
        let parsed = super::parse_memory_service_health(&hostile, now.clone());
        assert_eq!(parsed.checked_at, now);
        assert_eq!(parsed.status, wire::MemoryHealthStatus::Error);
        assert_eq!(parsed.issues.len(), 8);
        assert_eq!(parsed.issues[0].severity, wire::MemoryIssueSeverity::Error);
        let bad_item = parsed.issues.iter().find(|i| i.code == "unknown_issue").expect("invalid code normalized");
        assert!(bad_item.since.is_none());
        assert!(!bad_item.summary.contains('\n') && !bad_item.summary.contains('\u{202E}') && !bad_item.summary.contains('\u{200B}'));
        assert!(bad_item.summary.chars().count() <= 160);

        // 4. Legacy 0.1.1 fallback: fixed Gateway templates ONLY (zero raw error leak),
        // storage_health critical -> Error, pending -> ignored, missing -> ignored, queue.failed -> Warning max.
        let legacy_fail = serde_json::json!({
            "ok": true,
            "pass": {
                "last": {
                    "ok": false,
                    "error": "/home/person/path/uuid-12345 vectorize_pre failed",
                    "finished": "2026-12-27T16:27:38Z"
                }
            },
            "storage_health": { "status": "critical", "error": "disk /dev/nvme0n1 full" },
            "queue": { "failed": 9, "pending": 67 }
        })
        .to_string();
        let lf = super::parse_memory_service_health(&legacy_fail, now.clone());
        assert_eq!(lf.status, wire::MemoryHealthStatus::Error);
        assert!(!lf.ok);
        for issue in &lf.issues {
            assert!(!issue.summary.contains("/home/person"), "raw error leaked: {}", issue.summary);
            assert!(!issue.summary.contains("/dev/nvme0n1"), "raw path leaked: {}", issue.summary);
        }
        let q = lf.issues.iter().find(|i| i.code == "queue_failed").expect("queue_failed present");
        assert_eq!(q.severity, wire::MemoryIssueSeverity::Warning);

        let legacy_pending = serde_json::json!({
            "ok": true,
            "pass": { "last": { "ok": true } },
            "storage_health": { "status": "pending" },
            "queue": { "failed": 0 }
        })
        .to_string();
        let lp = super::parse_memory_service_health(&legacy_pending, now.clone());
        assert_eq!(lp.status, wire::MemoryHealthStatus::Ok);
        assert!(lp.ok && lp.issues.is_empty());

        let legacy_missing_sh = serde_json::json!({
            "ok": true,
            "pass": { "last": { "ok": true } }
        })
        .to_string();
        let lm = super::parse_memory_service_health(&legacy_missing_sh, now);
        assert_eq!(lm.status, wire::MemoryHealthStatus::Ok);
        assert!(lm.ok && lm.issues.is_empty());
    }

    #[test]
    fn memory_health_tracker_enforces_checking_debounce_and_staleness() {
        let tracker = super::MemoryHealthTracker::new();
        let t0 = std::time::Instant::now();
        let ts0 = "2026-12-27T17:00:00Z".to_owned();

        assert!(tracker.effective_snapshot_at(false, t0, &ts0).is_none());

        let init = tracker.effective_snapshot_at(true, t0, &ts0).expect("checking snapshot");
        assert_eq!(init.status, wire::MemoryHealthStatus::Checking);
        assert!(!init.ok);

        let ok_snap = wire::MemoryServiceHealth {
            status: wire::MemoryHealthStatus::Ok,
            ok: true,
            issues: vec![],
            checked_at: ts0.clone(),
        };
        assert!(tracker.record_probe_at(Ok(ok_snap.clone()), t0, ts0.clone()));
        assert!(!tracker.record_probe_at(Ok(ok_snap), t0, ts0.clone()));
        let fresh = tracker.effective_snapshot_at(true, t0 + std::time::Duration::from_secs(30), &ts0).unwrap();
        assert_eq!(fresh.status, wire::MemoryHealthStatus::Ok);

        let stale = tracker
            .effective_snapshot_at(true, t0 + std::time::Duration::from_secs(95), "2026-12-27T17:01:35Z")
            .unwrap();
        assert_eq!(stale.status, wire::MemoryHealthStatus::Unreachable);
        assert!(!stale.ok);
        assert_eq!(stale.issues[0].code, "health_probe_stale");

        assert!(tracker.record_probe_at(Err("timeout".into()), t0, ts0.clone()));
        let miss1 = tracker.effective_snapshot_at(true, t0, &ts0).unwrap();
        assert_eq!(miss1.status, wire::MemoryHealthStatus::Warning);
        assert!(tracker.record_probe_at(Err("timeout".into()), t0, ts0.clone()));
        let miss2 = tracker.effective_snapshot_at(true, t0, &ts0).unwrap();
        assert_eq!(miss2.status, wire::MemoryHealthStatus::Unreachable);

        // First miss after an active Error must preserve Error and its prior issue (never downgrade to Warning).
        let err_snap = wire::MemoryServiceHealth {
            status: wire::MemoryHealthStatus::Error,
            ok: false,
            issues: vec![wire::MemoryHealthIssue {
                code: "pass_failed".into(),
                severity: wire::MemoryIssueSeverity::Error,
                summary: "Last hourly memory pass failed while saving new memories".into(),
                since: None,
            }],
            checked_at: ts0.clone(),
        };
        assert!(tracker.record_probe_at(Ok(err_snap), t0, ts0.clone()));
        assert!(tracker.record_probe_at(Err("timeout".into()), t0, ts0.clone()));
        let miss_after_err = tracker.effective_snapshot_at(true, t0, &ts0).unwrap();
        assert_eq!(miss_after_err.status, wire::MemoryHealthStatus::Error);
        assert!(miss_after_err.issues.iter().any(|i| i.code == "pass_failed"));
        assert!(miss_after_err.issues.iter().any(|i| i.code == "health_probe_missed"));
    }

    #[tokio::test]
    async fn fetch_service_health_rejects_oversized_body_and_redirects() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            for i in 0..2 {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                if i == 0 {
                    let big = format!(r#"{{"ok":true,"status":"ok","pad":"{}"}}"#, "x".repeat(300 * 1024));
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}", big.len(), big);
                    let _ = s.write_all(resp.as_bytes()).await;
                } else {
                    let resp = "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\n\r\n";
                    let _ = s.write_all(resp.as_bytes()).await;
                }
            }
        });

        let base = format!("http://{addr}");
        let big_res = super::fetch_service_health(&base).await.unwrap();
        assert_eq!(big_res.status, wire::MemoryHealthStatus::Error);
        assert!(!big_res.ok);

        let redir_res = super::fetch_service_health(&base).await.unwrap();
        assert_eq!(redir_res.status, wire::MemoryHealthStatus::Error);
        assert_eq!(redir_res.issues[0].code, "unexpected_redirect");
        srv.await.unwrap();
    }
}
