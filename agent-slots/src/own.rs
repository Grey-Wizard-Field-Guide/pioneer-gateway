//! The pin's shape and the person's own agent, as an entry declares it (moved from the Gateway's `agent/own.rs`; how
//! the Gateway finds the program stays there). Each agent's pin is its own crate's `agent.toml` (step 3 of "Agent
//! readers: the existing slots made general", audit 5), carried in its entry ([`crate::AgentDef::pin`]); the generated
//! `agents` crate writes the release's `agents.toml` from them. A pin that is missing or does not read is never a
//! panic: the entry is not offered and Settings › Agents says why.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

use serde::Deserialize;

/// One agent's adapter, if it has one, and the oldest agent version supported.
#[derive(Debug, Clone, Deserialize)]
pub struct Pin {
    /// The npm package, with its one version (`@agentclientprotocol/codex-acp@2.6.0`); `None`: the agent
    /// speaks ACP itself (Antigravity's `agy acp`).
    pub adapter: Option<String>,
    pub minimum: String,
    /// The development flag the entry is behind (rule 8): off, the agent is not offered (`agent::offered`).
    #[serde(default)]
    pub flag: Option<String>,
    /// The development flags of its changes the owner sees ([`crate:Change`]; the route): one per change,
    /// named for what he sees, each off by default.
    #[serde(default)]
    pub changes: Vec<String>,
    /// The maker's own install page, its terms, and a note for the person (read by the Editor's agent guidance
    /// and, behind `agent-guidance`; the smallest accessor for those keys, added there).
    #[serde(default)]
    pub download: Option<String>,
    #[serde(default)]
    pub licence: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// Every pin read so far, by its text's address (each crate's `agent.toml` is one constant): read once.
static READ: LazyLock<Mutex<HashMap<usize, Result<(String, &'static Pin), String>>>> = LazyLock::new(Default::default);

/// An agent's `agent.toml` (one `[<id>]` table): its id and its pin, read once; `Err` in words when it does not read.
pub fn read(text: &'static str) -> Result<(String, &'static Pin), String> {
    READ.lock()
        .unwrap_or_else(|p| p.into_inner())
        .entry(text.as_ptr() as usize)
        .or_insert_with(|| {
            let tables: HashMap<String, Pin> = toml::from_str(text).map_err(|e| format!("its agent.toml does not read: {}", e.message()))?;
            let mut it = tables.into_iter();
            match (it.next(), it.next()) {
                (Some((id, pin)), None) => Ok((id, &*Box::leak(Box::new(pin)))),
                _ => Err("its agent.toml does not hold exactly one table".into()),
            }
        })
        .clone()
}

/// The adapter its `agent.toml` pins, for an entry whose program is its adapter (empty when it pins none: the entry is
/// then not offered, [`crate::AgentDef::pin`]).
pub fn adapter_in(text: &'static str) -> &'static str {
    read(text).ok().and_then(|(_, p)| p.adapter.as_deref()).unwrap_or("")
}

/// How an agent's entry finds the person's own agent and hands it to what the host starts.
#[derive(Clone, Copy)]
pub struct OwnAgent {
    /// The program's name on PATH (`codex`, `claude`, `agy`).
    pub program: &'static str,
    /// The setting naming its executable.
    pub setting: &'static str,
    /// How the path found is given.
    pub hand: Hand,
    /// More of the environment (the predicted-prompt calls turned off).
    pub extra_env: &'static [(&'static str, &'static str)],
}

/// How the person's own agent, once found, is given to what the host starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hand {
    /// In the adapter's variable naming the agent to start (`CODEX_PATH`, `CLAUDE_CODE_EXECUTABLE`).
    Env(&'static str),
    /// The agent speaks ACP itself: the path found is the program started (its entry's `argv[0]`).
    Program,
}
