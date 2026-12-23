//! How an agent is moved onto Pioneer's own folder (behind the `agent-folders` development flag), as its entry
//! declares it, and which folders are in use now (what [`super::Home::env`] reads). Moved from the Gateway's
//! `agent/folder.rs`, which keeps the rest of the folder moving.

use std::{path::PathBuf, sync::RwLock};

use agent_types::RanIn;

use super::AgentDef;

/// How an agent is started on another folder: its entry's data. `{dir}` in a value is Pioneer's folder for it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Move {
    /// Variables set for it (`CLAUDE_CONFIG_DIR` = `{dir}`).
    pub env: &'static [(&'static str, &'static str)],
    /// Arguments added after its own (`--gemini-dir {dir}/gemini`).
    pub args: &'static [&'static str],
    /// The folders it needs made before it starts (Codex: "If you set it, the directory must already exist").
    pub make: &'static [&'static str],
}

/// What is published (the Gateway, with the flag on): the moved variables [`super::Home`] reads before the process's
/// own, and each moved agent's Pioneer folder (by agent id). `None` unless the flag is on, so with the flag off every
/// reader is as before.
#[derive(Default)]
struct InUse {
    vars: Vec<(String, PathBuf)>,
    dirs: Vec<(String, PathBuf)>,
}

static IN_USE: RwLock<Option<InUse>> = RwLock::new(None);

/// Say which folders are in use now (the Gateway, at its start and whenever an agent's folder setting changes; only
/// with the flag on).
pub fn publish(vars: Vec<(String, PathBuf)>, dirs: Vec<(String, PathBuf)>) {
    *IN_USE.write().unwrap_or_else(|e| e.into_inner()) = Some(InUse { vars, dirs });
}

/// A moved variable in use, if any.
pub fn in_use_var(k: &str) -> Option<PathBuf> {
    IN_USE.read().unwrap_or_else(|e| e.into_inner()).as_ref()?.vars.iter().find(|(x, _)| x == k).map(|(_, p)| p.clone())
}

/// The folder an agent's records are read from now ([`super::Home::env`]), as a chat's record of it: what a chat found
/// in Recent comes with. `None` with the flag off (nothing published): no record, as before.
pub fn found_in(def: &AgentDef) -> Option<RanIn> {
    let g = IN_USE.read().unwrap_or_else(|e| e.into_inner());
    let p = g.as_ref()?;
    Some(match p.dirs.iter().find(|(id, _)| id == def.id) {
        Some((_, dir)) => RanIn::Pioneer(dir.display().to_string()),
        None => RanIn::Own,
    })
}
