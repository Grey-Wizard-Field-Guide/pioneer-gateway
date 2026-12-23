//! Priority 1 uniform live memory capture (`uniform-memory-capture`).
//!
//! Separates Pioneer-owned session identity (`pio_<uuid>`) cleanly from harness ACP session IDs
//! (`SessionEntry.agent_session`), stamps honest UTC timestamps on live turns only (never fabricating
//! today's clock onto undated ACP `session/load` replays), and captures incrementally (`O(delta)`)
//! directly through Datalake's `/intake/asset` + `/intake/session` HTTP contract (`<= 1 MiB` chunked
//! deltas with `external_id` and bounded single-retry `409 Conflict` reconciliation).
//!
//! No agent is named anywhere in this module; all source labels are derived declaratively from
//! each registered agent manifest.

pub mod live;
pub mod normalize;

use std::collections::HashSet;
use std::path::Path;

use agent_client_protocol_schema::v1::SessionId;
use wire::SessionEntry;

/// Prefix for every Pioneer-owned primary session ID minted under `uniform-memory-capture`.
pub const PIO_PREFIX: &str = "pio_";

/// Whether `id` is a Pioneer-owned session ID (`pio_<uuid>`).
pub fn is_pio_session(id: &str) -> bool {
    id.starts_with(PIO_PREFIX)
}

/// Mint a brand-new Pioneer-owned primary session ID (`pio_<uuid-v4>`).
pub fn mint_pio_session_id() -> SessionId {
    let mut b = [0u8; 16];
    let ok = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b))
        .is_ok();
    if !ok {
        use sha2::{Digest, Sha256};
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mut h = Sha256::new();
        h.update(std::process::id().to_le_bytes());
        h.update(ns.to_le_bytes());
        h.update(n.to_le_bytes());
        b.copy_from_slice(&h.finalize()[..16]);
    }
    // RFC 4122 version 4, variant 1.
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    SessionId::new(format!(
        "{PIO_PREFIX}{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    ))
}

/// Unified per-session send lock key shared across turn-end capture, retry queue, rewind branches,
/// and sweep catch-up so concurrent senders never race on the same cursor file.
pub fn lock_key(store_id: &str) -> String {
    format!("pio:{store_id}")
}

/// Store ID for an archived earlier branch of a rewound `pio_<uuid>` session.
pub fn branch_store_id(pio_id: &str, branch_idx: usize) -> String {
    format!("{pio_id}_branch_{branch_idx}")
}

/// Canonical `Delta.source` label derived declaratively from an agent's manifest/definition
/// (never hardcoding agent names in shared Gateway code).
pub fn live_source_label(def: &crate::agent::AgentDef) -> &'static str {
    if let Some(cap) = def.memory_keys.capture {
        return match cap {
            crate::agent::Capture::OwnFiles { label } => label,
            crate::agent::Capture::Record { label, .. } => label,
        };
    }
    match def.memory {
        crate::agent::MemoryRoute::Host { label, .. } => label,
        crate::agent::MemoryRoute::NotYet(_) => crate::memory::PIONEER_LABEL,
    }
}

/// Collect every harness external session ID (`agent_session` + earlier rewind `branches[].agent_session`)
/// owned by a Pioneer-owned (`pio_*`) chat in `sessions.json`.
///
/// Computed unconditionally whenever any `pio_*` session exists — even if `uniform-memory-capture`
/// is later toggled OFF — so rolling back the flag NEVER causes legacy disk sweeps to double-ingest
/// existing `pio_*` sessions under native harness IDs.
pub fn pio_owned_external_ids(entries: &[SessionEntry]) -> HashSet<String> {
    let mut out = HashSet::new();
    for e in entries {
        if !is_pio_session(e.session_id.0.as_ref()) {
            continue;
        }
        if let Some(ext) = e.agent_session.as_ref() {
            if !ext.0.is_empty() {
                out.insert(ext.0.to_string());
            }
        }
        for b in &e.branches {
            if !b.agent_session.0.is_empty() {
                out.insert(b.agent_session.0.to_string());
            }
        }
    }
    out
}

/// Whether `stem` matches a harness external session ID directly or as a `-<id>` suffix
/// (e.g. `<id>.jsonl` or `rollout-2026-12-14T12-00-00-<id>.jsonl`).
fn stem_matches_id(stem: &str, id: &str) -> bool {
    stem == id || (stem.len() > id.len() && stem.ends_with(id) && stem.as_bytes()[stem.len() - id.len() - 1] == b'-')
}

/// Whether a file path on disk belongs to an external session owned by a `pio_*` chat.
///
/// Inspects every normalized path component (catching `<project>/<uuid>.jsonl`,
/// `<project>/<uuid>/subagents/agent-*.jsonl`, `<project>/<uuid>/tool-results/*`, and
/// `rollout-...-<uuid>.jsonl`). Always returns `false` for directory paths themselves so
/// top-level scan roots (such as a projects directory holding side memory files) remain intact.
pub fn path_owned_by_pio(path: &Path, owned: &HashSet<String>) -> bool {
    if owned.is_empty() {
        return false;
    }
    // Check filename stem first.
    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
        for id in owned {
            if stem_matches_id(stem, id) {
                return true;
            }
        }
    }
    // Check every ancestor path component (catches `<uuid>/subagents/...` and `<uuid>/tool-results/...`).
    for comp in path.components() {
        if let Some(seg) = comp.as_os_str().to_str() {
            if owned.contains(seg) {
                return true;
            }
        }
    }
    false
}

/// Whether a store piece ID or lock key references an external session owned by a `pio_*` chat.
pub fn id_matches_owned(candidate: &str, owned: &HashSet<String>) -> bool {
    if owned.is_empty() || candidate.is_empty() {
        return false;
    }
    for id in owned {
        if candidate == id
            || candidate.ends_with(&format!("__{id}"))
            || candidate.ends_with(&format!("-{id}"))
            || candidate.ends_with(&format!(":{id}"))
            || candidate.contains(&format!("__{id}__"))
            || candidate.contains(&format!("/{id}/"))
            || candidate.contains(&format!("/{id}."))
        {
            return true;
        }
    }
    false
}

/// Layer B post-expansion sweep filter: returns `true` if `piece` (returned by `dt behind` or
/// `dt check --no-sync`) corresponds to an external session owned by an existing `pio_*` chat
/// and must therefore be skipped to prevent double-ingestion.
pub fn piece_owned_by_pio(piece: &crate::memory::SweepPiece, lock_key: &str, owned: &HashSet<String>) -> bool {
    if owned.is_empty() {
        return false;
    }
    // Never suppress a piece that is already keyed directly as a `pio_*` session.
    if is_pio_session(&piece.id) {
        return false;
    }
    if !piece.path.is_empty() && path_owned_by_pio(Path::new(&piece.path), owned) {
        return true;
    }
    if id_matches_owned(&piece.id, owned) {
        return true;
    }
    if id_matches_owned(lock_key, owned) {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn dedup_catches_direct_rollout_subagent_and_side_paths_but_preserves_legacy_and_projects_root() {
        let mut owned = HashSet::new();
        owned.insert("11111111-2222-3333-4444-555555555555".to_owned());
        owned.insert("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_owned());

        // Direct transcript file
        assert!(path_owned_by_pio(Path::new("/home/u/.agent/projects/p/11111111-2222-3333-4444-555555555555.jsonl"), &owned));
        // Sub-agent nested under session UUID dir
        assert!(path_owned_by_pio(Path::new("/home/u/.agent/projects/p/11111111-2222-3333-4444-555555555555/subagents/agent-a1.jsonl"), &owned));
        // Tool results nested under session UUID dir
        assert!(path_owned_by_pio(Path::new("/home/u/.agent/projects/p/11111111-2222-3333-4444-555555555555/tool-results/call_1.txt"), &owned));
        // Rollout file with -<uuid> suffix
        assert!(path_owned_by_pio(Path::new("/home/u/.agent/sessions/2026/12/14/rollout-2026-12-14T11-00-00-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee.jsonl"), &owned));

        // Projects root & unrelated memory side-file & legacy session MUST NOT be filtered
        assert!(!path_owned_by_pio(Path::new("/home/u/.agent/projects"), &owned));
        assert!(!path_owned_by_pio(Path::new("/home/u/.agent/projects/p/memory/MEMORY.md"), &owned));
        assert!(!path_owned_by_pio(Path::new("/home/u/.agent/projects/p/00000000-0000-4000-8000-000000000099.jsonl"), &owned));

        // Post-expansion SweepPiece checks (including piece.id and lock_key)
        let piece_sub = crate::memory::SweepPiece {
            id: "-mnt-data-p__11111111-2222-3333-4444-555555555555__subagents__agent-a1".into(),
            host: "external".into(),
            path: PathBuf::from("/home/u/.agent/projects/p/11111111-2222-3333-4444-555555555555/subagents/agent-a1.jsonl").display().to_string(),
            store_count: 0,
        };
        assert!(piece_owned_by_pio(&piece_sub, "external:11111111-2222-3333-4444-555555555555", &owned));

        let piece_legacy = crate::memory::SweepPiece {
            id: "-mnt-data-p__00000000-0000-4000-8000-000000000099".into(),
            host: "external".into(),
            path: "/home/u/.agent/projects/p/00000000-0000-4000-8000-000000000099.jsonl".into(),
            store_count: 0,
        };
        assert!(!piece_owned_by_pio(&piece_legacy, "external:00000000-0000-4000-8000-000000000099", &owned));
    }
}
