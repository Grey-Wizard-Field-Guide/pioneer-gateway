//! The types the agents' entries (`agent-slots` and each agent crate) share with the page's messages (`wire`):
//! plain serde types, nothing else. `wire` re-exports every one at its old path, so the Gateway and the page read
//! them where they did; the agent crates use them without depending on `wire`.

use agent_client_protocol_schema::v1::SessionNotification;
use serde::{Deserialize, Serialize};

/// Which agent family a registry entry is: an open id each agent's entry declares (`"claude"`), never a fixed list
/// (step 3 of "Agent readers: the existing slots made general", Plugin principles 1), so a new agent edits neither
/// this crate, `wire` nor the page. It travels as the same text the closed list of before was sent as (`"claude"`),
/// so saved chats, Recent and the page's messages read unchanged; a kind no entry declares any more (a removed agent)
/// still reads, and its chats show read-only as "agent removed".
///
/// The text is kept once per kind for the life of the program (read ones are interned: a handful of kinds), so a kind
/// stays `Copy` and an entry declares it as a constant.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct AgentKind(&'static str);

/// As the closed list of before printed its variants (`Harness`, `Codex`, `Claude`): the page writes a kind this way
/// into its own markup (the rail's filters' `data-kind`), so it stays byte for byte as it was.
impl std::fmt::Debug for AgentKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut c = self.0.chars();
        match c.next() {
            Some(first) => write!(f, "{}{}", first.to_uppercase(), c.as_str()),
            None => Ok(()),
        }
    }
}

impl AgentKind {
    /// A kind as its entry declares it, as a constant: `pub const KIND: AgentKind = AgentKind::of("claude");`.
    pub const fn of(key: &'static str) -> Self {
        AgentKind(key)
    }

    /// A kind read from text (a saved chat, a message): the same kind as the entry's that declares it.
    pub fn read(key: &str) -> Self {
        static KEPT: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
        let mut kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
        match kept.iter().find(|k| **k == key) {
            Some(k) => AgentKind(k),
            None => {
                let k: &'static str = Box::leak(key.to_owned().into_boxed_str());
                kept.push(k);
                AgentKind(k)
            }
        }
    }

    /// Its key in searches and saved data (`"claude"`).
    pub fn key(self) -> &'static str {
        self.0
    }
}

impl<'de> Deserialize<'de> for AgentKind {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = std::borrow::Cow::<'de, str>::deserialize(d)?;
        Ok(AgentKind::read(&s))
    }
}

impl std::fmt::Display for AgentKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

/// Whether the host can start this agent now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Availability {
    /// The host can start it.
    Ready,
    /// Reserved for a later group of the plan (Codex and Claude: group 3).
    Reserved { group: u8 },
    /// Defined but cannot start on this machine; the reason is the host's words.
    Unavailable { reason: String },
    /// The person's own agent (Codex, Claude Code) is not on this machine; `needs` is the oldest
    /// version the adapter in use supports (turn 100).
    NotInstalled { needs: String },
    /// The person's own agent is older than the adapter in use supports; `has` is empty when its
    /// `--version` printed no version.
    TooOld { has: String, needs: String },
}

impl Availability {
    /// In a few words, for a list (the rail): "not installed", "older than supported", "not signed in".
    pub fn short(&self) -> &'static str {
        match self {
            Availability::Ready => "ready",
            Availability::Reserved { .. } => "not yet",
            Availability::Unavailable { .. } => "not signed in",
            Availability::NotInstalled { .. } => "not installed",
            Availability::TooOld { .. } => "older than supported",
        }
    }

    /// The person's own agent missing or too old, in full: "not installed", "older than supported
    /// (has 0.150.0, needs 0.166.0 or newer)". `None` for every other state.
    pub fn install_words(&self) -> Option<String> {
        match self {
            Availability::NotInstalled { .. } => Some("not installed".into()),
            Availability::TooOld { has, needs } if has.is_empty() => Some(format!("older than supported (its version could not be read, needs {needs} or newer)")),
            Availability::TooOld { has, needs } => Some(format!("older than supported (has {has}, needs {needs} or newer)")),
            _ => None,
        }
    }
}

/// The agent folder a chat ran in (behind `agent-folders`; the Gateway's own record, set when the chat's
/// agent session starts or when it is found): its records are read there, whatever folder is in use now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "on", content = "dir", rename_all = "lowercase")]
pub enum RanIn {
    /// Its agent's own install's folder (`~/.claude`, `~/.codex`, …).
    Own,
    /// Pioneer's own folder for its agent (`<the instance's data folder>/agents/<agent id>`).
    Pioneer(String),
}

/// How an agent is shown: its name, its short name in lists, its icon's art in the page,
/// its colour token and value.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AgentLook {
    pub name: String,
    pub short: String,
    pub icon: String,
    pub colour: String,
    pub hex: String,
    /// Its icon's drawing, the `d` of one path in a 16×16 box (step 3; the page checks it before drawing it). Empty:
    /// not sent.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
}

/// One slot of an agent's entry, as Settings shows it: offered, or not, in words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotLine {
    /// Its key: `start`, `state`, `sessions`, `history`, `subagents`, `elsewhere`, `steering`,
    /// `media`, `rules`, `memory`, `quirks`, `look`.
    pub slot: String,
    pub name: String,
    pub offered: bool,
    pub says: String,
    /// Its reader failed (it panicked, took too long, or an earlier read has not answered): why, in words. Only with
    /// `agent-slots-guarded` on (step 4); not sent when empty, so the message is as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault: Option<String>,
}

/// An outside agent's login, as the host finds it on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignIn {
    pub signed_in: bool,
    /// What the login is (`ChatGPT login`, `Claude login`).
    pub what: String,
    /// The agent's own command to sign in, run by the person in a terminal.
    pub how: String,
}

/// One of an agent's modes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeInfo {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

/// One recorded event of a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryEvent {
    pub seq: u64,
    /// A `session/update` as it was forwarded (the person's prompts are recorded as user chunks).
    pub update: Option<SessionNotification>,
    /// The end of a turn.
    pub turn_end: Option<agent_client_protocol_schema::v1::StopReason>,
}

/// A sub-agent's title and task, as its parent started it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SubagentAbout {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

/// Who answered: allow or reject.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Allow,
    Reject,
}

/// An "always" answer an outside agent keeps itself (Claude in the folder's settings, Codex in its
/// own rules file), read by the host so the folder view shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRule {
    /// `claude:<settings file>:<allow|deny>:<entry>` or `codex:<rules file>:<line>`; for `host/revoke`.
    pub id: String,
    pub kind: AgentKind,
    pub decision: Decision,
    /// The rule as the agent writes it (`Bash(uv run pytest:*)`), or what it covers (`commands starting curl`).
    pub text: String,
    /// Codex's rules hold in every folder.
    pub every_folder: bool,
    /// The file it lives in.
    pub source: String,
}
