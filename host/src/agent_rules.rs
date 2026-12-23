//! Every agent's own "always" answers, read where each agent keeps them (its entry's rules slot,
//! so a folder's view shows everything any agent may do there without asking; each one
//! revocable where its agent allows it. Claude keeps them in each folder's own Claude settings;
//! Codex in its rules file, holding in every folder. Our harness's are this host's own (`folders.rs`).

use std::path::Path;

use wire::AgentRule;



/// The rules that hold in `folder`: Claude's, then Codex's, as before.
pub fn read(g: &crate::agent::SlotGuard, folder: &Path) -> Vec<AgentRule> {
    crate::agent::rules(g, &crate::agent::home(), folder)
}

/// The rules that hold in every folder, whatever the folder.
pub fn machine(g: &crate::agent::SlotGuard) -> Vec<AgentRule> {
    read(g, Path::new("/nonexistent-folder")).into_iter().filter(|r| r.every_folder).collect()
}

/// Take one rule out of the file the agent keeps it in. Returns whether it was found.
pub fn revoke(id: &str) -> Result<bool, String> {
    crate::agent::revoke(id)
}
