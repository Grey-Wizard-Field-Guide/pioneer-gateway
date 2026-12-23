//! Codex's file path helpers: its sessions folder, thread index, and rollout lookup.

use std::path::PathBuf;

use agent_slots::{Home, plain};

/// Its folder of saved chats: `sessions` under its own folder (`None`: the home it is given holds none of it).
pub fn root(h: &Home) -> Option<PathBuf> {
    super::under(h, "sessions")
}

/// Its own thread index (`state_5.sqlite`), read only from a copy.
pub fn index(h: &Home) -> Option<PathBuf> {
    super::under(h, "state_5.sqlite")
}

/// Every rollout, from one listing of its sessions folder (four folders down), in order. None is opened.
pub fn rollouts(h: &Home) -> Vec<PathBuf> {
    root(h).map(|s| agent_slots::memory::files_under(&s, 4, |n| n.starts_with("rollout-") && n.ends_with(".jsonl"))).unwrap_or_default()
}

/// A thread's rollout (`sessions/**/…<id>.jsonl`), the first found. The id must be a plain name.
pub fn rollout(h: &Home, id: &str) -> Option<PathBuf> {
    if !plain(id) {
        return None;
    }
    let want = |n: &str| n.ends_with(&format!("{id}.jsonl"));
    let mut stack = vec![(root(h)?, 0usize)];
    while let Some((dir, d)) = stack.pop() {
        for e in std::fs::read_dir(&dir).ok()?.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            match e.file_type() {
                Ok(t) if t.is_dir() && d < 4 => stack.push((p, d + 1)),
                Ok(t) if t.is_file() && want(&name) => return Some(p),
                _ => {}
            }
        }
    }
    None
}
