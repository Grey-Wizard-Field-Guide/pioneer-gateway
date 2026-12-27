//! Agent guidance, behind the development flag `agent-guidance`: the Editor tells a
//! person, per agent, whether it is on this machine and signed in, and what to do if not, with its maker's links from
//! its agents.toml table; and "Check agent harness" finds the agents and their sign-in again without a restart.
//!
//! Pioneer does not install or update agents itself; it links directly to each maker's download
//! page so users control their own installations and versions. Everything here is the same for
//! every agent: the links are each entry's agents.toml keys (`download`, `licence`, `note`), the sign-in its entry's own
//! `state`; there is no agent's name in this file.
//!
//! One seam: `HostState::agent_guidance` is `None` with the flag off, so the registry the Gateway starts with is the
//! one it uses and the page gets, as before.

use std::{
    path::PathBuf,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU32, Ordering},
    },
};

use crate::registry::AgentRegistry;

/// An agent's maker's links and note, from its agents.toml table; `None` for an entry with none (our harness's).
pub fn guide(id: &str) -> Option<wire::AgentGuide> {
    // Its own crate's agent.toml (step 3): the pin its entry carries.
    let p = crate::agent::AGENTS.iter().find(|d| d.id == id)?.pin().ok()?;
    let g = wire::AgentGuide { download: p.download.clone(), licence: p.licence.clone(), note: p.note.clone() };
    (g != wire::AgentGuide::default()).then_some(g)
}

/// Finding the agents again on asking ("Check agent harness").
pub struct Recheck {
    /// The app's own folder, where an entry's program folder is (B15).
    app: PathBuf,
    state_dir: PathBuf,
    native_harness: bool,
    flags: Arc<RwLock<wire::DevFlags>>,
    /// The registry as last found by a check (`None`: the one found at start is still current).
    found: RwLock<Option<AgentRegistry>>,
    checks: AtomicU32,
    /// The instance's index (`agent-file-index`; `None` off), shared with the registry found at start.
    store: Option<std::sync::Arc<crate::agent::index::Store>>,
}

impl Recheck {
    /// `store`: the instance's index, which every registry found again shares.
    pub fn new(flags: Arc<RwLock<wire::DevFlags>>, app: PathBuf, state_dir: PathBuf, native_harness: bool, store: std::sync::Arc<crate::agent::index::Store>) -> Self {
        Self {
            store: Some(store),
            app,
            state_dir,
            native_harness,
            flags,
            found: RwLock::new(None),
            checks: AtomicU32::new(0),
        }
    }

    /// Find the agents and their sign-in again, as at start (each a login shell and a `--version`; blocking).
    pub fn run(&self) {
        let flags = self.flags.read().unwrap().clone();
        let r = AgentRegistry::starting_with(&self.app, &self.state_dir, self.native_harness, &flags, self.store.clone());
        *self.found.write().unwrap() = Some(r);
        self.checks.fetch_add(1, Ordering::SeqCst);
    }

    /// The registry the last check found, if any.
    pub fn current(&self) -> Option<AgentRegistry> {
        self.found.read().unwrap().clone()
    }

    /// How many checks have run.
    pub fn checks(&self) -> u32 {
        self.checks.load(Ordering::SeqCst)
    }
}
