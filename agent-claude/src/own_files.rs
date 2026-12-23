//! Claude Code's file path helpers: its projects folder and per-chat file lookup.

use std::path::PathBuf;

use agent_slots::{Home, plain};

/// Its folder of saved chats: `projects` under its own folder (`None`: the home it is given holds none of it).
pub fn root(h: &Home) -> Option<PathBuf> {
    super::under(h, "projects")
}

/// A chat's own file: `projects/*/<id>.jsonl`, the first project folder that has it (the id is checked to be a plain
/// name, so it can't reach outside that folder).
pub fn chat(h: &Home, id: &str) -> Option<PathBuf> {
    if !plain(id) {
        return None;
    }
    std::fs::read_dir(root(h)?).ok()?.flatten().map(|d| d.path().join(format!("{id}.jsonl"))).find(|p| p.is_file())
}
