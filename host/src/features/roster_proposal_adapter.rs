//! Unified Agent Roster Proposal MCP handler, Two-Phase Atomic Apply engine, and
//! Crash-Safe Disk-Move Journal.
//!
//! Gated under `agent-teams-preview`.
//! Lock-order invariant: `mail_lock -> HostState.mail -> FEATURE_STORE_LOCK`.
//! ZERO `.await` while holding `HostState.mail` or `FEATURE_STORE_LOCK`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use feat_roll::hierarchy::{
    MAX_PROPOSAL_SUMMARY_CHARS, ReportsTo, is_strict_subordinate, validate_hierarchy_acyclic,
};
use feat_roll::roster_proposal::{
    GateMailboxState, MailboxSnapshotPin, RosterApprovalCardView, RosterCardOpRow,
    RosterCardRiskSummary, RosterFieldDiff, RosterIconSpec, RosterProposal, RosterProposalOp,
    UNIFORM_REFUSAL_MSG, compute_review_gate_diff, compute_roster_proposal_digest,
    format_reports_to_label, is_strict_new_roster_slug, is_strict_roster_slug,
    mint_roster_proposal_id, sanitize_roster_ops, team_revision_hash,
    validate_roster_proposal_bounds,
};
use feat_roll::teams::{
    ConsultantLink, ProposalStatus, TeamRecord, mint_link_id, mint_team_id, normalize_chip_code,
    sanitize_single_line_data,
};
use feat_roll::{
    AgentIcon, AgentRecord, AgentSessionRef, AgentStatus, RetiredHandleEntry, RollStore,
    create_agent_record, validate_agent_display_name, validate_agent_fields,
};
use feature_slots::FeatureError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::features::hierarchy_adapter::{
    canonical_folder_str, compute_folder_wider_than_parent, folder_within_parent,
    session_model_id_public, verify_harness_enabled, verify_safe_working_folder,
    verify_stored_folder_unchanged,
};
use crate::features::roll_adapter::{load_roll_store, update_roll_store};
use crate::mail;
use crate::server::HostState;

static JOURNAL_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// One planned non-destructive mailbox directory move into `archive/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RosterDiskMove {
    /// Strictly `"to-<strict_slug>"` (single component, no slashes/traversal).
    pub from_rel: String,
    /// Strictly `"archive/to-<strict_slug>-<suffix>"`.
    pub to_rel: String,
    #[serde(default)]
    pub done: bool,
}

/// One planned `README.md` roster entry update recorded in `RosterApplyJournal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ReadmeOp {
    Add { slug: String, display: String },
    Rename { old: String, new: String, display: String },
    Remove { slug: String },
}

/// Crash-safe move journal persisted atomically (`write + fsync + rename`) at
/// `<state_dir>/features/roster-apply-journal.json` BEFORE touching any mailbox directory or
/// committing multi-file store/mailbox changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RosterApplyJournal {
    pub version: u32,
    pub proposal_id: String,
    pub moves: Vec<RosterDiskMove>,
    pub all_moves_done: bool,
    pub target_roll_store: RollStore,
    pub target_mailboxes: Vec<mail::Mailbox>,
    #[serde(default)]
    pub removed_mailbox_names: Vec<String>,
    #[serde(default)]
    pub dirs_to_ensure: Vec<String>,
    #[serde(default)]
    pub readme_ops: Vec<ReadmeOp>,
}

pub(crate) fn roster_journal_path(state_dir: &Path) -> PathBuf {
    state_dir
        .join("features")
        .join("roster-apply-journal.json")
}

/// Atomically persist `journal` via temp file + `sync_all` (`fsync`) + `rename`.
pub(crate) fn write_journal_atomic(
    path: &Path,
    journal: &RosterApplyJournal,
) -> Result<(), FeatureError> {
    use std::io::Write as _;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let encoded = serde_json::to_string_pretty(journal).map_err(|e| FeatureError::Internal {
        message: format!("serialize roster apply journal: {e}"),
    })?;
    let seq = JOURNAL_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp.{}.{seq}", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(encoded.as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(FeatureError::Internal {
            message: format!("write roster apply journal tmp: {e}"),
        });
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        FeatureError::Internal {
            message: format!("rename roster apply journal tmp: {e}"),
        }
    })
}

/// Validate an untrusted journal move entry strictly:
/// - `from_rel` MUST be `"to-<slug>"` where `<slug>` passes `is_strict_roster_slug`.
/// - `to_rel` MUST be `"archive/to-<slug>-<suffix>"` where `<slug>` matches `from_rel`
/// and `<suffix>` is strictly `1..=48` ASCII alphanumeric/`-`/`_` chars (no `/`, no `..`).
fn parse_and_validate_journal_move(mv: &RosterDiskMove) -> Result<(String, String, String), String> {
    if mv.from_rel.contains('/') || mv.from_rel.contains("..") {
        return Err(format!("invalid journal from_rel '{}'", mv.from_rel));
    }
    let Some(slug) = mv.from_rel.strip_prefix("to-") else {
        return Err(format!("journal from_rel '{}' must start with to-", mv.from_rel));
    };
    if !is_strict_roster_slug(slug) {
        return Err(format!("journal slug '{slug}' fails strict slug grammar"));
    }
    let Some(dest_name) = mv.to_rel.strip_prefix("archive/") else {
        return Err(format!("journal to_rel '{}' must start with archive/", mv.to_rel));
    };
    if dest_name.is_empty()
        || dest_name.contains('/')
        || dest_name.contains("..")
        || dest_name == "."
    {
        return Err(format!("invalid journal dest_name '{dest_name}'"));
    }
    let expected_prefix = format!("to-{slug}-");
    let Some(suffix) = dest_name.strip_prefix(&expected_prefix) else {
        return Err(format!(
            "journal to_rel '{}' does not match source slug '{slug}'",
            mv.to_rel
        ));
    };
    if suffix.is_empty()
        || suffix.len() > 48
        || !suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!("invalid journal archive suffix '{suffix}'"));
    }
    Ok((slug.to_owned(), mv.from_rel.clone(), dest_name.to_owned()))
}

fn validate_untrusted_journal(journal: &RosterApplyJournal) -> Result<Vec<(String, String, String)>, String> {
    if journal.version != 1 {
        return Err(format!("unsupported journal version {}", journal.version));
    }
    if journal.proposal_id.is_empty()
        || journal.proposal_id.len() > 80
        || !journal
            .proposal_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("invalid journal proposal_id".into());
    }
    let mut parsed = Vec::with_capacity(journal.moves.len());
    let mut seen_from = BTreeSet::new();
    let mut seen_to = BTreeSet::new();
    for mv in &journal.moves {
        let (slug, from_dir, dest_name) = parse_and_validate_journal_move(mv)?;
        if !seen_from.insert(from_dir.clone()) || !seen_to.insert(dest_name.clone()) {
            return Err("duplicate move path in journal".into());
        }
        parsed.push((slug, from_dir, dest_name));
    }
    for name in &journal.removed_mailbox_names {
        if !is_strict_roster_slug(name) {
            return Err(format!("invalid removed mailbox slug '{name}' in journal"));
        }
    }
    for mb in &journal.target_mailboxes {
        if !is_strict_roster_slug(&mb.name) {
            return Err(format!("invalid target mailbox slug '{}' in journal", mb.name));
        }
    }
    for dir in &journal.dirs_to_ensure {
        if dir.contains('/') || dir.contains("..") {
            return Err(format!("invalid journal dirs_to_ensure entry '{dir}'"));
        }
        let Some(slug) = dir.strip_prefix("to-") else {
            return Err(format!("journal dirs_to_ensure '{dir}' must start with to-"));
        };
        if !is_strict_roster_slug(slug) {
            return Err(format!("invalid dirs_to_ensure slug '{slug}' in journal"));
        }
    }
    for rop in &journal.readme_ops {
        match rop {
            ReadmeOp::Add { slug, .. } | ReadmeOp::Remove { slug } => {
                if !is_strict_roster_slug(slug) {
                    return Err(format!("invalid readme_op slug '{slug}' in journal"));
                }
            }
            ReadmeOp::Rename { old, new, .. } => {
                if !is_strict_roster_slug(old) || !is_strict_roster_slug(new) {
                    return Err(format!("invalid readme_op rename '{old}' -> '{new}' in journal"));
                }
            }
        }
    }
    Ok(parsed)
}

/// Write `RollStore` atomically to `state/features/roll-agent-preview.json` (caller MUST hold
/// `feature_store_lock()` or be in single-threaded startup reconciliation).
fn persist_roll_store_unlocked(state_dir: &Path, store: &RollStore) -> Result<(), FeatureError> {
    let path = crate::features::feature_store_path(state_dir, feat_roll::FLAG);
    let mut map = crate::features::load_feature_map_unlocked(&path)?;
    let encoded = serde_json::to_value(store).map_err(|e| FeatureError::Internal {
        message: format!("serialize roll store: {e}"),
    })?;
    map.insert(feat_roll::STORE_KEY.to_owned(), encoded);
    crate::features::write_feature_map_atomic_unlocked(&path, &map)
}

/// Startup reconciliation for `state/features/roster-apply-journal.json`.
///
/// Called on Gateway startup (`HostState::new`) BEFORE `mail::Records::load`:
/// - Validates the journal strictly as untrusted input (strict slug grammar, no `..`,
/// no symlinks). Corrupt/tampered journals are preserved aside and refused without executing moves.
/// - If `all_moves_done == true`: idempotently rolls forward (ensuring moves landed, writing
/// `target_roll_store`, writing/removing mailbox records, updating `README.md`, then removing journal).
/// - If `all_moves_done == false`: undoes any completed moves in reverse order without committing
/// any store changes, then removes the journal.
pub(crate) fn reconcile_roster_apply_journal(
    state_dir: &Path,
    mail_root: &Path,
) -> Result<bool, String> {
    let jpath = roster_journal_path(state_dir);
    if !jpath.exists() {
        return Ok(false);
    }
    let raw = std::fs::read_to_string(&jpath)
        .map_err(|e| format!("failed to read roster apply journal: {e}"))?;
    let journal: RosterApplyJournal = match serde_json::from_str(&raw) {
        Ok(j) => j,
        Err(e) => {
            let bad = jpath.with_extension("json.bad");
            let _ = std::fs::write(&bad, &raw);
            let _ = std::fs::remove_file(&jpath);
            return Err(format!("corrupt roster apply journal preserved aside: {e}"));
        }
    };
    let parsed_moves = match validate_untrusted_journal(&journal) {
        Ok(m) => m,
        Err(e) => {
            let bad = jpath.with_extension("json.bad");
            let _ = std::fs::write(&bad, &raw);
            let _ = std::fs::remove_file(&jpath);
            return Err(format!("rejected untrusted roster apply journal: {e}"));
        }
    };

    if journal.all_moves_done {
        // Check on-disk RollStore BEFORE overwriting anything!
        // - If proposal is still Pending -> crash occurred before RollStore commit: roll forward
        // both RollStore and mailbox/dir/README writes.
        // - If proposal is already Approved -> RollStore already committed (and may have newer
        // edits since): NEVER overwrite RollStore; finish only mailbox/dir/README writes.
        // - Otherwise (missing or Rejected) -> stale/superseded journal: preserve aside without
        // mutating RollStore or mailboxes.
        let on_disk_status = {
            let _guard = crate::features::feature_store_lock()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let store_path = crate::features::feature_store_path(state_dir, feat_roll::FLAG);
            let map = crate::features::load_feature_map_unlocked(&store_path)
                .map_err(|e| format!("journal roll-forward load RollStore: {e}"))?;
            let cur_store: RollStore = match map.get(feat_roll::STORE_KEY) {
                None => RollStore::default(),
                Some(v) => serde_json::from_value(v.clone())
                    .map_err(|e| format!("journal roll-forward decode RollStore: {e}"))?,
            };
            cur_store
                .roster_proposals
                .iter()
                .find(|p| p.proposal_id == journal.proposal_id)
                .map(|p| p.status)
        };

        match on_disk_status {
            Some(ProposalStatus::Pending) | Some(ProposalStatus::Approved) => {}
            _ => {
                let stale = jpath.with_extension("json.stale");
                let _ = std::fs::write(&stale, &raw);
                std::fs::remove_file(&jpath)
                    .map_err(|e| format!("remove stale roster apply journal: {e}"))?;
                return Ok(false);
            }
        }

        // Idempotent roll-forward of any uncompleted disk moves.
        for (_slug, from_dir, dest_name) in &parsed_moves {
            let dest_rel = format!("archive/{dest_name}");
            let from_exists = mail::check_dir_real_beneath(mail_root, from_dir)
                .map_err(|e| format!("journal roll-forward symlink/dir check on {from_dir}: {e}"))?;
            let to_exists = mail::check_dir_real_beneath(mail_root, &dest_rel)
                .map_err(|e| format!("journal roll-forward symlink/dir check on {dest_rel}: {e}"))?;
            if from_exists && !to_exists {
                mail::move_dir_to_archive_beneath(mail_root, from_dir, dest_name)
                    .map_err(|e| format!("journal roll-forward move {from_dir} -> {dest_rel}: {e}"))?;
            }
        }

        // Commit RollStore ONLY if on-disk proposal is still Pending (C3a).
        if on_disk_status == Some(ProposalStatus::Pending) {
            let _guard = crate::features::feature_store_lock()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            persist_roll_store_unlocked(state_dir, &journal.target_roll_store)
                .map_err(|e| format!("journal roll-forward persist RollStore: {e}"))?;
        }

        let recs = mail::Records::load(state_dir);
        for name in &journal.removed_mailbox_names {
            if !journal.target_mailboxes.iter().any(|m| m.name == *name) {
                recs.remove_mailbox_file(name);
            }
        }
        // When RollStore already recorded this proposal as Approved, never overwrite an
        // existing mailbox record that the Owner may have edited afterwards — write missing ones only.
        for mb in &journal.target_mailboxes {
            if on_disk_status == Some(ProposalStatus::Approved)
                && recs.mailboxes.iter().any(|existing| existing.name == mb.name)
            {
                continue;
            }
            recs.save_mailbox(mb);
        }
        // Replay dirs_to_ensure and README.md Add/Rename/Remove idempotently.
        if mail_root.exists() {
            for dir in &journal.dirs_to_ensure {
                let _ = mail::ensure_dir_beneath_root(mail_root, dir);
            }
            if journal.readme_ops.is_empty() {
                for name in &journal.removed_mailbox_names {
                    if !journal.target_mailboxes.iter().any(|m| m.name == *name) {
                        mail::readme_remove(mail_root, name);
                    }
                }
            } else {
                for rop in &journal.readme_ops {
                    match rop {
                        ReadmeOp::Add { slug, display } => {
                            mail::readme_add(mail_root, slug, display);
                        }
                        ReadmeOp::Rename { old, new, display } => {
                            mail::readme_rename(mail_root, old, new, display);
                        }
                        ReadmeOp::Remove { slug } => {
                            mail::readme_remove(mail_root, slug);
                        }
                    }
                }
            }
        }
        std::fs::remove_file(&jpath)
            .map_err(|e| format!("remove completed roster apply journal: {e}"))?;
        Ok(true)
    } else {
        // Reverse rollback of any moves that landed before crash; leave stores untouched.
        // Keep the journal on disk if any restore fails so nothing is stranded silently.
        for (_slug, from_dir, dest_name) in parsed_moves.iter().rev() {
            let dest_rel = format!("archive/{dest_name}");
            let to_exists = mail::check_dir_real_beneath(mail_root, &dest_rel)
                .map_err(|e| format!("journal rollback symlink/dir check on {dest_rel}: {e}"))?;
            let from_exists = mail::check_dir_real_beneath(mail_root, from_dir)
                .map_err(|e| format!("journal rollback symlink/dir check on {from_dir}: {e}"))?;
            if to_exists && !from_exists {
                mail::restore_dir_from_archive_beneath(mail_root, dest_name, from_dir)
                    .map_err(|e| format!("journal rollback restore {dest_rel} -> {from_dir}: {e}"))?;
            } else if to_exists && from_exists {
                return Err(format!(
                    "journal rollback blocked: both {dest_rel}/ and {from_dir}/ exist on disk; journal preserved for manual resolution"
                ));
            }
        }
        std::fs::remove_file(&jpath)
            .map_err(|e| format!("remove rolled-back roster apply journal: {e}"))?;
        Ok(true)
    }
}

// ---------------------------------------------------------------------------
// Unconditional Privacy, Project Containment, and Snapshot Model
// ---------------------------------------------------------------------------

/// Verify that `raw_folder` resolves strictly inside an existing recorded **non-private**
/// Project folder with zero symlinks anywhere along the path.
pub(crate) fn verify_folder_in_non_private_project(
    projects: &[wire::Project],
    raw_folder: &str,
) -> Result<String, ()> {
    let trimmed = raw_folder.trim();
    if trimmed.is_empty() || !trimmed.starts_with('/') || trimmed.contains("..") {
        return Err(());
    }
    if verify_safe_working_folder(trimmed).is_err() {
        return Err(());
    }
    let path = Path::new(trimmed);
    let meta = std::fs::symlink_metadata(path).map_err(|_| ())?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(());
    }
    let canon = std::fs::canonicalize(path).map_err(|_| ())?;
    if !canon.is_dir() {
        return Err(());
    }
    // Reject if any ancestor component of `trimmed` was a symlink pointing elsewhere.
    if canon != path {
        return Err(());
    }
    let canon_str = canon.to_string_lossy().into_owned();

    // Unconditional private check: must NOT reside inside any private project.
    for p in projects.iter().filter(|p| p.private) {
        for pf in &p.folders {
            let pf_canon = crate::sandbox::resolve_path_strict(Path::new(pf));
            if canon.starts_with(&pf_canon) {
                return Err(());
            }
        }
    }
    if wire::safeshare::private_of(projects, None, &[trimmed, &canon_str]) {
        return Err(());
    }

    // Must reside strictly inside at least one recorded non-private Project folder.
    let in_public_project = projects.iter().filter(|p| !p.private).any(|p| {
        p.folders.iter().any(|pf| {
            let pf_path = Path::new(pf.trim());
            let pf_canon = std::fs::canonicalize(pf_path)
                .unwrap_or_else(|_| crate::sandbox::resolve_path_strict(pf_path));
            canon.starts_with(&pf_canon)
        })
    });
    if !in_public_project {
        return Err(());
    }

    Ok(canon_str)
}

#[derive(Clone)]
struct RosterEnv {
    sessions: Vec<wire::SessionEntry>,
    projects: Vec<wire::Project>,
    mailboxes: Vec<mail::Mailbox>,
    ledger: std::collections::HashMap<String, mail::Entry>,
    held: Vec<mail::Held>,
    store: RollStore,
    mail_root: PathBuf,
    mail_writable: bool,
}

impl RosterEnv {
    fn private_project_ids(&self) -> BTreeSet<String> {
        self.projects
            .iter()
            .filter(|p| p.private)
            .map(|p| p.id.clone())
            .collect()
    }

    fn public_project_ids(&self) -> BTreeSet<String> {
        self.projects
            .iter()
            .filter(|p| !p.private)
            .map(|p| p.id.clone())
            .collect()
    }

    fn private_project_folders(&self) -> Vec<PathBuf> {
        self.projects
            .iter()
            .filter(|p| p.private)
            .flat_map(|p| p.folders.iter())
            .map(|f| crate::sandbox::resolve_path_strict(Path::new(f)))
            .collect()
    }

    fn folder_is_private(&self, priv_folders: &[PathBuf], raw: &str) -> bool {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        let resolved = crate::sandbox::resolve_path_strict(Path::new(trimmed));
        let resolved_str = resolved.to_string_lossy();
        if priv_folders.iter().any(|pf| resolved.starts_with(pf)) {
            return true;
        }
        if let Some(root) = wire::safeshare::copy_root(trimmed)
            .or_else(|| wire::safeshare::copy_root(&resolved_str))
        {
            let root_resolved = crate::sandbox::resolve_path_strict(Path::new(root));
            if priv_folders.iter().any(|pf| root_resolved.starts_with(pf)) {
                return true;
            }
        }
        wire::safeshare::private_of(&self.projects, None, &[trimmed, &resolved_str])
    }

    fn chat_is_private(&self, priv_folders: &[PathBuf], chat_id: &str) -> bool {
        if chat_id.trim().is_empty() {
            return false;
        }
        if self.projects.iter().any(|p| p.private && p.has(chat_id)) {
            return true;
        }
        if let Some(sess) = self
            .sessions
            .iter()
            .find(|s| s.session_id.0.as_ref() == chat_id)
        {
            if self.folder_is_private(priv_folders, &sess.folder.path) {
                return true;
            }
        }
        false
    }

    fn private_agent_ids(
        &self,
        priv_proj_ids: &BTreeSet<String>,
        priv_folders: &[PathBuf],
    ) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for a in &self.store.agents {
            let mut is_priv = false;
            if let Some(ref f) = a.folder {
                if self.folder_is_private(priv_folders, f) {
                    is_priv = true;
                }
            }
            if !is_priv {
                if let Some(tid) = a.team_id.as_deref() {
                    if self
                        .store
                        .teams
                        .iter()
                        .find(|t| t.team_id == tid)
                        .is_some_and(|t| priv_proj_ids.contains(&t.project_id))
                    {
                        is_priv = true;
                    }
                }
            }
            if !is_priv {
                for sid in a
                    .active_session_id
                    .iter()
                    .chain(a.team_mgmt_session_id.iter())
                {
                    if self.chat_is_private(priv_folders, sid) {
                        is_priv = true;
                        break;
                    }
                }
            }
            if !is_priv {
                for sref in &a.sessions {
                    if self.chat_is_private(priv_folders, &sref.session_id)
                        || self.folder_is_private(priv_folders, &sref.folder)
                    {
                        is_priv = true;
                        break;
                    }
                }
            }
            if !is_priv {
                for m in &self.mailboxes {
                    let belongs = m.owner_agent_id.as_deref() == Some(a.agent_id.as_str())
                        || (!m.chat.is_empty()
                            && (a.active_session_id.as_deref() == Some(m.chat.as_str())
                                || a.team_mgmt_session_id.as_deref() == Some(m.chat.as_str())
                                || a.sessions.iter().any(|s| s.session_id == m.chat)));
                    if belongs
                        && (self.chat_is_private(priv_folders, &m.chat)
                            || m.alias_origin_folder
                                .values()
                                .any(|f| self.folder_is_private(priv_folders, f)))
                    {
                        is_priv = true;
                        break;
                    }
                }
            }
            if is_priv {
                out.insert(a.agent_id.clone());
            }
        }
        out
    }

    /// Return `true` iff recorded `Mailbox` `m` is verified non-private and resolvable.
    fn mailbox_is_verified_non_private(
        &self,
        m: &mail::Mailbox,
        priv_agent_ids: &BTreeSet<String>,
        priv_folders: &[PathBuf],
    ) -> bool {
        if !is_strict_roster_slug(&m.name) {
            return false;
        }
        let owner_agent = m
            .owner_agent_id
            .as_deref()
            .and_then(|aid| self.store.agents.iter().find(|a| a.agent_id == aid))
            .or_else(|| {
                (!m.chat.is_empty()).then(|| {
                    self.store.agents.iter().find(|a| {
                        a.active_session_id.as_deref() == Some(m.chat.as_str())
                            || a.team_mgmt_session_id.as_deref() == Some(m.chat.as_str())
                    })
                })?
            });
        let owner_sess = (!m.chat.is_empty())
            .then(|| {
                self.sessions
                    .iter()
                    .find(|s| s.session_id.0.as_ref() == m.chat.as_str())
            })
            .flatten();

        if owner_agent.is_some_and(|a| priv_agent_ids.contains(&a.agent_id)) {
            return false;
        }
        if !m.chat.is_empty() && self.chat_is_private(priv_folders, &m.chat) {
            return false;
        }
        if owner_sess.is_some_and(|s| self.folder_is_private(priv_folders, &s.folder.path)) {
            return false;
        }
        if m.alias_origin_folder
            .values()
            .any(|f| self.folder_is_private(priv_folders, f))
        {
            return false;
        }
        let primary_origin_verified_non_private = m
            .alias_origin_folder
            .get(&m.name)
            .map(|f| f.trim())
            .filter(|f| !f.is_empty())
            .is_some_and(|f| !self.folder_is_private(priv_folders, f));
        owner_agent.is_some() || owner_sess.is_some() || primary_origin_verified_non_private
    }

    fn public_project_ids_for(&self, chat_id: Option<&str>, folder: Option<&str>) -> BTreeSet<String> {
        let canon = folder
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(canonical_folder_str);
        self.projects
            .iter()
            .filter(|p| !p.private)
            .filter(|p| {
                let by_chat = chat_id.is_some_and(|c| !c.is_empty() && p.has(c));
                let by_folder = folder.is_some_and(|f| {
                    let t = f.trim();
                    !t.is_empty()
                        && (p.holds(t)
                            || wire::safeshare::copy_root(t).is_some_and(|r| p.holds(r)))
                }) || canon.as_deref().is_some_and(|c| {
                    p.holds(c) || wire::safeshare::copy_root(c).is_some_and(|r| p.holds(r))
                });
                by_chat || by_folder
            })
            .map(|p| p.id.clone())
            .collect()
    }

    fn resolve_active_team_mgmt_caller(
        &self,
        sender_chat_id: &str,
        priv_agent_ids: &BTreeSet<String>,
    ) -> Result<&AgentRecord, String> {
        let Some(caller) = self
            .store
            .agents
            .iter()
            .find(|a| a.team_mgmt_session_id.as_deref() == Some(sender_chat_id))
        else {
            return Err(
                "propose_roster_edit requires an active Team Management session owned by a Registered Agent"
                    .into(),
            );
        };
        if caller.status != AgentStatus::Active {
            return Err("only Active Registered Agents may call propose_roster_edit".into());
        }
        if priv_agent_ids.contains(&caller.agent_id) {
            return Err(UNIFORM_REFUSAL_MSG.into());
        }
        let Some(tm_sess) = self
            .sessions
            .iter()
            .find(|s| s.session_id.0.as_ref() == sender_chat_id)
        else {
            return Err("propose_roster_edit requires a live Team Management session".into());
        };
        if tm_sess.archived_at.is_some() {
            return Err("archived sessions cannot call propose_roster_edit".into());
        }
        if let Some(active_sid) = caller.active_session_id.as_deref() {
            if self
                .sessions
                .iter()
                .find(|s| s.session_id.0.as_ref() == active_sid)
                .is_some_and(|s| s.archived_at.is_some())
            {
                return Err("archived agents cannot call propose_roster_edit".into());
            }
        }
        Ok(caller)
    }

    fn mailbox_has_pending_activity(&self, slug: &str) -> bool {
        let dir = format!("to-{slug}");
        if mail::count_unread_md_beneath(&self.mail_root, &dir) > 0 {
            return true;
        }
        let prefix = format!("{dir}/");
        if self.ledger.iter().any(|(k, e)| {
            k.starts_with(&prefix)
                && matches!(e.state.as_str(), "queued" | "waiting" | "sent" | "held")
        }) {
            return true;
        }
        self.held
            .iter()
            .any(|h| h.decision.is_empty() && h.mailbox == slug)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SimMode {
    Propose,
    Apply,
}

struct SimOutcome {
    resolved_ops: Vec<RosterProposalOp>,
    next_store: RollStore,
    next_mailboxes: Vec<mail::Mailbox>,
    base_revisions: BTreeMap<String, u64>,
    base_edges: BTreeMap<String, ReportsTo>,
    base_team_revisions: BTreeMap<String, String>,
    base_mailbox_snapshot: BTreeMap<String, MailboxSnapshotPin>,
    alters_review_gates: bool,
    review_gate_warnings: Vec<String>,
    card_view: RosterApprovalCardView,
    planned_moves: Vec<RosterDiskMove>,
    dirs_to_ensure: Vec<String>,
    removed_mailbox_names: Vec<String>,
    readme_ops: Vec<ReadmeOp>,
    icon_syncs: Vec<(String, Option<AgentIcon>)>,
    created_agent_ids: Vec<String>,
    created_team_ids: Vec<String>,
}

fn build_gate_mailbox_map(
    agents: &[AgentRecord],
    mailboxes: &[mail::Mailbox],
) -> BTreeMap<String, GateMailboxState> {
    let mut map: BTreeMap<String, GateMailboxState> = BTreeMap::new();
    for a in agents {
        if let Some(ref mb) = a.mailbox {
            map.entry(a.agent_id.clone())
                .or_default()
                .primary
                .get_or_insert_with(|| mb.clone());
        }
    }
    for m in mailboxes {
        if let Some(ref aid) = m.owner_agent_id {
            let entry = map.entry(aid.clone()).or_default();
            entry.primary = Some(m.name.clone());
            for al in &m.aliases {
                entry.aliases.insert(al.clone());
            }
        }
    }
    map
}

fn snapshot_pin_for(m: &mail::Mailbox) -> MailboxSnapshotPin {
    let mut aliases = m.aliases.clone();
    aliases.sort();
    aliases.dedup();
    MailboxSnapshotPin {
        primary: m.name.clone(),
        owner_agent_id: m.owner_agent_id.clone(),
        owner_chat_id: (!m.chat.is_empty()).then(|| m.chat.clone()),
        aliases,
    }
}

fn validate_icon_spec(spec: &RosterIconSpec) -> Result<Option<AgentIcon>, FeatureError> {
    match spec {
        RosterIconSpec::Agent => Ok(None),
        RosterIconSpec::Emoji { value } => {
            let canonical = wire::icon::one_emoji(value).ok_or_else(|| FeatureError::InvalidInput {
                message: "icon emoji must be exactly one valid Unicode emoji grapheme".into(),
            })?;
            Ok(Some(AgentIcon::Emoji(canonical.to_owned())))
        }
    }
}

fn stamp_utc_compact() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as libc::time_t)
        .unwrap_or(0);
    #[cfg(unix)]
    {
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        if unsafe { !libc::gmtime_r(&secs, &mut tm).is_null() } {
            return format!(
                "{:04}{:02}{:02}_{:02}{:02}{:02}",
                tm.tm_year + 1900,
                tm.tm_mon + 1,
                tm.tm_mday,
                tm.tm_hour,
                tm.tm_min,
                tm.tm_sec
            );
        }
    }
    format!("{}", crate::workspace::now_ms())
}

/// Core Phase 1 pure in-memory simulator shared by both `propose_roster_edit` and
/// `roster_proposal_decide`. Writes ZERO bytes to disk.
fn simulate_roster_batch(
    state: &HostState,
    env: &RosterEnv,
    requester_agent_id: &str,
    summary: &str,
    ops: &[RosterProposalOp],
    mode: SimMode,
) -> Result<SimOutcome, FeatureError> {
    let uniform = || FeatureError::Denied {
        message: UNIFORM_REFUSAL_MSG.into(),
    };
    let priv_proj_ids = env.private_project_ids();
    let public_proj_ids = env.public_project_ids();
    let priv_folders = env.private_project_folders();
    let priv_agent_ids = env.private_agent_ids(&priv_proj_ids, &priv_folders);
    let priv_team_ids: BTreeSet<String> = env
        .store
        .teams
        .iter()
        .filter(|t| !public_proj_ids.contains(&t.project_id) || priv_proj_ids.contains(&t.project_id))
        .map(|t| t.team_id.clone())
        .collect();

    if priv_agent_ids.contains(requester_agent_id) {
        return Err(uniform());
    }
    let Some(requester) = env
        .store
        .agents
        .iter()
        .find(|a| a.agent_id == requester_agent_id)
    else {
        return Err(uniform());
    };
    if requester.status != AgentStatus::Active {
        return Err(uniform());
    }

    let is_primary = env.store.primary_agent_id.as_deref() == Some(requester.agent_id.as_str());
    let stored_non_private_agents: Vec<AgentRecord> = env
        .store
        .agents
        .iter()
        .filter(|a| !priv_agent_ids.contains(&a.agent_id))
        .cloned()
        .collect();
    let stored_agent_ids: BTreeSet<String> = stored_non_private_agents
        .iter()
        .map(|a| a.agent_id.clone())
        .collect();
    let stored_sub_team_ids: BTreeSet<String> = env
        .store
        .teams
        .iter()
        .filter(|t| !priv_team_ids.contains(&t.team_id))
        .filter(|t| {
            t.supervisor_agent_id.as_deref() == Some(requester_agent_id)
                || t.parent_agent_id.as_deref() == Some(requester_agent_id)
        })
        .map(|t| t.team_id.clone())
        .collect();

    // Verified non-private recorded mailboxes from the pre-batch snapshot.
    let verified_recorded_slugs: BTreeSet<String> = env
        .mailboxes
        .iter()
        .filter(|m| env.mailbox_is_verified_non_private(m, &priv_agent_ids, &priv_folders))
        .map(|m| m.name.clone())
        .collect();
    // Pre-batch mailboxes owned by agents strictly in subordinate caller's stored subtree.
    let stored_subtree_mailbox_slugs: BTreeSet<String> = env
        .mailboxes
        .iter()
        .filter(|m| verified_recorded_slugs.contains(&m.name))
        .filter(|m| {
            m.owner_agent_id.as_deref().is_some_and(|aid| {
                is_strict_subordinate(&stored_non_private_agents, requester_agent_id, aid)
            })
        })
        .map(|m| m.name.clone())
        .collect();

    let req_folder = requester
        .folder
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(canonical_folder_str);
    let req_harness = requester
        .default_provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut next_store = env.store.clone();
    let mut next_mailboxes = env.mailboxes.clone();
    let mut resolved_ops: Vec<RosterProposalOp> = Vec::with_capacity(ops.len());

    // Map temp_id -> real agent_id/team_id allocated during simulation (or temp_id itself for tracking).
    let mut temp_to_real_agent: BTreeMap<String, String> = BTreeMap::new();
    let mut temp_to_real_team: BTreeMap<String, String> = BTreeMap::new();
    let mut created_agent_ids: Vec<String> = Vec::new();
    let mut created_team_ids: Vec<String> = Vec::new();

    // Pinned pre-batch entities for digest computation.
    let mut touched_existing_agents: BTreeSet<String> = BTreeSet::new();
    touched_existing_agents.insert(requester_agent_id.to_owned());
    let mut touched_existing_teams: BTreeSet<String> = BTreeSet::new();
    let mut base_mailbox_snapshot: BTreeMap<String, MailboxSnapshotPin> = BTreeMap::new();

    // Planned Phase 2 side effects.
    let mut planned_moves: Vec<RosterDiskMove> = Vec::new();
    let mut dirs_to_ensure: Vec<String> = Vec::new();
    let mut removed_mailbox_names: Vec<String> = Vec::new();
    let mut readme_ops: Vec<ReadmeOp> = Vec::new();
    let mut icon_syncs: Vec<(String, Option<AgentIcon>)> = Vec::new();

    // Gateway-computed approval card state.
    let mut risk = RosterCardRiskSummary {
        total_ops: ops.len(),
        chats_started: 0,
        private_projects_touched: 0,
        ..Default::default()
    };
    let mut card_rows: Vec<RosterCardOpRow> = Vec::with_capacity(ops.len());
    let mut row_touched_agents: Vec<BTreeSet<String>> = Vec::with_capacity(ops.len());
    let mut row_touched_teams: Vec<BTreeSet<String>> = Vec::with_capacity(ops.len());
    let mut warnings: Vec<String> = Vec::new();

    let now_rfc = crate::now_rfc3339();
    let now_ms = crate::workspace::now_ms();
    let archive_stamp = stamp_utc_compact();
    let mut archive_seq = 0usize;

    // Helper: resolve an agent_id reference (existing or temp_id from earlier in batch)
    // and check stored-graph scope for modifying/targeting it.
    let resolve_agent_in_scope = |raw_id: &str,
                                  temp_map: &BTreeMap<String, String>,
                                  allow_self: bool|
     -> Result<String, FeatureError> {
        if let Some(real) = temp_map.get(raw_id) {
            return Ok(real.clone());
        }
        if priv_agent_ids.contains(raw_id) || !stored_agent_ids.contains(raw_id) {
            return Err(uniform());
        }
        if is_primary {
            return Ok(raw_id.to_owned());
        }
        if allow_self && raw_id == requester_agent_id {
            return Ok(raw_id.to_owned());
        }
        if is_strict_subordinate(&stored_non_private_agents, requester_agent_id, raw_id) {
            return Ok(raw_id.to_owned());
        }
        Err(uniform())
    };

    // Helper: resolve parent `ReportsTo` with scope checks and projected non-private graph check.
    let resolve_parent_in_scope = |parent: &ReportsTo,
                                   temp_map: &BTreeMap<String, String>,
                                   proj_agents: &[AgentRecord]|
     -> Result<ReportsTo, FeatureError> {
        match parent {
            ReportsTo::Owner | ReportsTo::Unplaced => {
                if !is_primary {
                    return Err(uniform());
                }
                Ok(parent.clone())
            }
            ReportsTo::Agent { agent_id } => {
                let real_pid = if let Some(real) = temp_map.get(agent_id) {
                    real.clone()
                } else {
                    if priv_agent_ids.contains(agent_id) || !stored_agent_ids.contains(agent_id) {
                        return Err(uniform());
                    }
                    if !is_primary
                        && agent_id != requester_agent_id
                        && !is_strict_subordinate(
                            &stored_non_private_agents,
                            requester_agent_id,
                            agent_id,
                        )
                    {
                        return Err(uniform());
                    }
                    agent_id.clone()
                };
                let Some(p_rec) = proj_agents.iter().find(|a| a.agent_id == real_pid) else {
                    return Err(uniform());
                };
                if p_rec.status == AgentStatus::Retired {
                    return Err(FeatureError::Conflict {
                        code: Some("PARENT_AGENT_RETIRED".into()),
                        message: "retired agents cannot supervise subordinates".into(),
                    });
                }
                Ok(ReportsTo::Agent { agent_id: real_pid })
            }
        }
    };

    let resolve_team_in_scope = |raw_tid: &str,
                                 temp_teams: &BTreeMap<String, String>,
                                 proj_teams: &[TeamRecord]|
     -> Result<String, FeatureError> {
        if let Some(real) = temp_teams.get(raw_tid) {
            return Ok(real.clone());
        }
        if priv_team_ids.contains(raw_tid)
            || !env.store.teams.iter().any(|t| t.team_id == raw_tid)
            || !proj_teams.iter().any(|t| t.team_id == raw_tid)
        {
            return Err(uniform());
        }
        if is_primary || stored_sub_team_ids.contains(raw_tid) {
            return Ok(raw_tid.to_owned());
        }
        Err(uniform())
    };

    let pin_mailbox = |slug: &str,
                       env_mbs: &[mail::Mailbox],
                       pins: &mut BTreeMap<String, MailboxSnapshotPin>| {
        if let Some(m) = env_mbs.iter().find(|m| m.name == slug || m.answers(slug)) {
            pins.entry(m.name.clone())
                .or_insert_with(|| snapshot_pin_for(m));
        }
    };

    let disk_boxes_existing: BTreeSet<String> =
        mail::boxes(&env.mail_root).into_iter().collect();

    let slug_is_taken_in_projected = |slug: &str,
                                      proj_agents: &[AgentRecord],
                                      proj_mbs: &[mail::Mailbox],
                                      exclude_agent: Option<&str>,
                                      exclude_mb_names: &BTreeSet<String>|
     -> bool {
        if proj_mbs.iter().any(|m| {
            !exclude_mb_names.contains(&m.name) && (m.name == slug || m.answers(slug))
        }) {
            return true;
        }
        if proj_agents.iter().any(|a| {
            exclude_agent != Some(a.agent_id.as_str())
                && (a.mailbox.as_deref() == Some(slug)
                    || a.merged_history_handles.iter().any(|h| h == slug))
        }) {
            return true;
        }
        if disk_boxes_existing.contains(slug)
            && !exclude_mb_names.contains(slug)
            && !proj_mbs.iter().any(|m| {
                exclude_mb_names.contains(&m.name) && (m.name == slug || m.answers(slug))
            })
        {
            return true;
        }
        false
    };

    for (idx, op) in ops.iter().enumerate() {
        let mut r_agents = BTreeSet::new();
        let mut r_teams = BTreeSet::new();

        match op {
            RosterProposalOp::PlaceAgent {
                agent_id,
                new_parent,
            } => {
                let real_id = resolve_agent_in_scope(agent_id, &temp_to_real_agent, false)?;
                let resolved_parent =
                    resolve_parent_in_scope(new_parent, &temp_to_real_agent, &next_store.agents)?;
                if next_store.primary_agent_id.as_deref() == Some(real_id.as_str())
                    && !resolved_parent.is_owner()
                {
                    return Err(FeatureError::Conflict {
                        code: Some("PRIMARY_MUST_REPORT_TO_OWNER".into()),
                        message: "your Primary Agent always reports directly to Owner (You)".into(),
                    });
                }
                if let ReportsTo::Agent { agent_id: pid } = &resolved_parent {
                    if pid == &real_id {
                        return Err(FeatureError::InvalidInput {
                            message: "an agent cannot report to itself".into(),
                        });
                    }
                    if stored_agent_ids.contains(pid) {
                        touched_existing_agents.insert(pid.clone());
                    }
                    r_agents.insert(pid.clone());
                }
                if stored_agent_ids.contains(&real_id) {
                    touched_existing_agents.insert(real_id.clone());
                }
                r_agents.insert(real_id.clone());

                let a_idx = next_store
                    .agents
                    .iter()
                    .position(|a| a.agent_id == real_id)
                    .ok_or_else(uniform)?;
                if next_store.agents[a_idx].status == AgentStatus::Retired {
                    return Err(FeatureError::Conflict {
                        code: Some("AGENT_RETIRED".into()),
                        message: "cannot place or reparent a retired agent".into(),
                    });
                }
                let prev_parent = next_store.agents[a_idx].reports_to.clone();
                let target_name =
                    sanitize_single_line_data(&next_store.agents[a_idx].name, 64);
                let agent_folder = next_store.agents[a_idx].folder.clone();

                let lookup = |id: &str| {
                    next_store
                        .agents
                        .iter()
                        .find(|a| a.agent_id == id)
                        .map(|a| sanitize_single_line_data(&a.name, 48))
                        .unwrap_or_else(|| id.to_owned())
                };
                let prev_label = format_reports_to_label(&prev_parent, &lookup);
                let next_label = format_reports_to_label(&resolved_parent, &lookup);

                if prev_parent.is_unplaced() && !resolved_parent.is_unplaced() {
                    risk.adopts_unplaced_count += 1;
                }

                let mut badges = Vec::new();
                if let Some(reason) = compute_folder_wider_than_parent(
                    &next_store.agents,
                    agent_folder.as_deref(),
                    &resolved_parent,
                ) {
                    badges.push("WIDER FOLDER".to_owned());
                    risk.wider_folder_count += 1;
                    let w = format!("{target_name}: {reason}");
                    if !warnings.contains(&w) {
                        warnings.push(w);
                    }
                }

                next_store.agents[a_idx].reports_to = resolved_parent.clone();
                next_store.agents[a_idx].updated_at = now_rfc.clone();

                let is_pure_place = badges.is_empty();
                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: target_name,
                    detail: format!("{prev_label} → {next_label}"),
                    group: if is_pure_place {
                        "place".to_owned()
                    } else {
                        "high_risk".to_owned()
                    },
                    collapsible: is_pure_place,
                    badges,
                    diffs: vec![RosterFieldDiff {
                        field: "Reports To".into(),
                        before: prev_label,
                        after: next_label,
                    }],
                });
                resolved_ops.push(op.clone());
            }

            RosterProposalOp::ConvertChatToAgent {
                temp_id,
                chat_id,
                name,
                role,
                core_mission,
                standing_rules,
                owns_summary,
                parent,
                harness,
                model,
                mailbox,
                icon,
            } => {
                if !is_primary {
                    return Err(uniform());
                }
                let tid = temp_id.trim();
                if tid.is_empty()
                    || tid.len() > 64
                    || temp_to_real_agent.contains_key(tid)
                    || env.store.agents.iter().any(|a| a.agent_id == tid)
                {
                    return Err(FeatureError::InvalidInput {
                        message: "convert_chat_to_agent requires a unique non-empty temp_id".into(),
                    });
                }
                let clean_name = validate_agent_display_name(name)?;
                validate_agent_fields(
                    &clean_name,
                    role.as_deref(),
                    core_mission,
                    standing_rules,
                )?;
                let validated_icon = match icon {
                    Some(ic) => validate_icon_spec(ic)?,
                    None => None,
                };

                // verify chat exists, is non-private, non-external, and unowned.
                if env.chat_is_private(&priv_folders, chat_id) {
                    return Err(uniform());
                }
                let Some(sess) = env
                    .sessions
                    .iter()
                    .find(|s| s.session_id.0.as_ref() == chat_id.as_str())
                else {
                    return Err(uniform());
                };
                if sess.elsewhere.is_some() {
                    return Err(uniform());
                }
                let already_owned = next_store.agents.iter().any(|a| {
                    a.active_session_id.as_deref() == Some(chat_id.as_str())
                        || a.team_mgmt_session_id.as_deref() == Some(chat_id.as_str())
                        || a.sessions.iter().any(|s| s.session_id == *chat_id)
                });
                if already_owned {
                    return Err(FeatureError::Conflict {
                        code: Some("SESSION_ALREADY_ATTACHED".into()),
                        message: "chat is already attached to a Registered Agent".into(),
                    });
                }

                // chat folder MUST reside inside a recorded non-private Project folder.
                let canon_folder = verify_folder_in_non_private_project(
                    &env.projects,
                    &sess.folder.path,
                )
                .map_err(|()| {
                    if mode == SimMode::Propose {
                        uniform()
                    } else {
                        FeatureError::Denied {
                            message: "chat working folder is outside recorded non-private projects"
                                .into(),
                        }
                    }
                })?;
                if mode == SimMode::Apply {
                    verify_stored_folder_unchanged(&canon_folder)?;
                }

                // harness & model MUST match the chat's actual harness/model when specified.
                let actual_harness = sess.agent.0.clone();
                if let Some(req_h) = harness.as_deref() {
                    if req_h != actual_harness {
                        return Err(FeatureError::InvalidInput {
                            message: format!(
                                "convert_chat_to_agent harness '{req_h}' must match chat's actual harness '{actual_harness}'"
                            ),
                        });
                    }
                }
                let actual_model = session_model_id_public(sess);
                if let Some(req_m) = model.as_deref() {
                    if actual_model.as_deref() != Some(req_m) {
                        return Err(FeatureError::InvalidInput {
                            message: "convert_chat_to_agent model must match the chat's actual model"
                                .into(),
                        });
                    }
                }

                let resolved_parent =
                    resolve_parent_in_scope(parent, &temp_to_real_agent, &next_store.agents)?;
                if let Some(pid) = resolved_parent.parent_agent_id() {
                    if stored_agent_ids.contains(pid) {
                        touched_existing_agents.insert(pid.to_owned());
                    }
                    r_agents.insert(pid.to_owned());
                }

                // Check existing recorded mailbox held by this chat (zero duplicates!).
                let existing_chat_mb_idx = next_mailboxes
                    .iter()
                    .position(|m| m.chat == *chat_id);
                let mut bound_mailbox_slug: Option<String> = None;
                if let Some(mb_idx) = existing_chat_mb_idx {
                    let mb = &next_mailboxes[mb_idx];
                    if !verified_recorded_slugs.contains(&mb.name) {
                        return Err(uniform());
                    }
                    if mb.owner_agent_id.is_some() {
                        return Err(FeatureError::Conflict {
                            code: Some("MAILBOX_ALREADY_OWNED".into()),
                            message: "mailbox is already owned by another Registered Agent".into(),
                        });
                    }
                    if let Some(req_mb) = mailbox.as_deref() {
                        if req_mb != mb.name {
                            return Err(FeatureError::InvalidInput {
                                message: format!(
                                    "chat already holds mailbox '{}'; omit mailbox or pass '{}' to preserve it without duplicates",
                                    mb.name, mb.name
                                ),
                            });
                        }
                    }
                    pin_mailbox(&mb.name, &env.mailboxes, &mut base_mailbox_snapshot);
                    bound_mailbox_slug = Some(mb.name.clone());
                } else if let Some(req_mb) = mailbox.as_deref() {
                    if !is_strict_new_roster_slug(req_mb) {
                        return Err(FeatureError::InvalidInput {
                            message: format!("invalid mailbox slug '{req_mb}'"),
                        });
                    }
                    if slug_is_taken_in_projected(
                        req_mb,
                        &next_store.agents,
                        &next_mailboxes,
                        None,
                        &BTreeSet::new(),
                    ) {
                        return Err(FeatureError::Conflict {
                            code: Some("MAILBOX_TAKEN".into()),
                            message: format!("mailbox slug '{req_mb}' is already in use"),
                        });
                    }
                    bound_mailbox_slug = Some(req_mb.to_owned());
                }

                let mut rec = create_agent_record(
                    clean_name.clone(),
                    role.clone(),
                    core_mission.clone(),
                    standing_rules.clone(),
                    Some(canon_folder.clone()),
                    bound_mailbox_slug.clone(),
                    Some(actual_harness.clone()),
                    now_rfc.clone(),
                )?;
                rec.icon = validated_icon.clone();
                rec.owns_summary = owns_summary.clone().unwrap_or_default();
                rec.reports_to = resolved_parent.clone();
                rec.team_mgmt_session_id = None; // NEVER set team_mgmt_session_id!

                let is_archived_chat = sess.archived_at.is_some();
                if is_archived_chat {
                    // Archived plain chat -> unstarted agent carrying archived history + mailbox without unarchiving/starting!
                    rec.active_session_id = None;
                } else {
                    rec.active_session_id = Some(chat_id.clone());
                    risk.converts_live_chats_count += 1;
                }
                rec.sessions.push(AgentSessionRef {
                    session_id: chat_id.clone(),
                    folder: canon_folder.clone(),
                    memory_id: None,
                    provider: actual_harness.clone(),
                    title: clean_name.clone(),
                    attached_at: now_rfc.clone(),
                    rolled_from_session_id: None,
                    session_role: Some("operations".into()),
                });

                let new_aid = rec.agent_id.clone();
                if let Some(mb_idx) = existing_chat_mb_idx {
                    next_mailboxes[mb_idx].owner_agent_id = Some(new_aid.clone());
                    readme_ops.push(ReadmeOp::Add {
                        slug: next_mailboxes[mb_idx].name.clone(),
                        display: clean_name.clone(),
                    });
                }
                if rec.active_session_id.is_some() && validated_icon.is_some() {
                    icon_syncs.push((chat_id.clone(), validated_icon));
                }

                let mut badges = Vec::new();
                if let Some(reason) = compute_folder_wider_than_parent(
                    &next_store.agents,
                    Some(&canon_folder),
                    &resolved_parent,
                ) {
                    badges.push("WIDER FOLDER".to_owned());
                    risk.wider_folder_count += 1;
                    let w = format!("{clean_name}: {reason}");
                    if !warnings.contains(&w) {
                        warnings.push(w);
                    }
                }

                let lookup = |id: &str| {
                    next_store
                        .agents
                        .iter()
                        .find(|a| a.agent_id == id)
                        .map(|a| sanitize_single_line_data(&a.name, 48))
                        .unwrap_or_else(|| id.to_owned())
                };
                let parent_label = format_reports_to_label(&resolved_parent, &lookup);
                let mb_note = bound_mailbox_slug
                    .as_deref()
                    .map(|s| format!(" · preserves @{s}"))
                    .unwrap_or_default();
                let state_note = if is_archived_chat {
                    "archived chat (stays unstarted)"
                } else {
                    "live chat (no restart)"
                };

                temp_to_real_agent.insert(tid.to_owned(), new_aid.clone());
                created_agent_ids.push(new_aid.clone());
                r_agents.insert(new_aid);
                next_store.agents.push(rec);

                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: clean_name,
                    detail: format!(
                        "Convert {state_note} under {parent_label}{mb_note}"
                    ),
                    group: if badges.is_empty() {
                        "convert".to_owned()
                    } else {
                        "high_risk".to_owned()
                    },
                    collapsible: false,
                    badges,
                    diffs: vec![
                        RosterFieldDiff {
                            field: "Working Folder".into(),
                            before: String::new(),
                            after: canon_folder,
                        },
                        RosterFieldDiff {
                            field: "Reports To".into(),
                            before: "Plain chat".into(),
                            after: parent_label,
                        },
                    ],
                });
                resolved_ops.push(RosterProposalOp::ConvertChatToAgent {
                    temp_id: tid.to_owned(),
                    chat_id: chat_id.clone(),
                    name: name.clone(),
                    role: role.clone(),
                    core_mission: core_mission.clone(),
                    standing_rules: standing_rules.clone(),
                    owns_summary: owns_summary.clone(),
                    parent: parent.clone(),
                    harness: Some(actual_harness),
                    model: model.clone(),
                    mailbox: bound_mailbox_slug,
                    icon: icon.clone(),
                });
            }

            RosterProposalOp::CreateAgent {
                temp_id,
                name,
                role,
                core_mission,
                standing_rules,
                owns_summary,
                parent,
                working_folder,
                harness,
                model,
                mailbox,
                icon,
            } => {
                let tid = temp_id.trim();
                if tid.is_empty()
                    || tid.len() > 64
                    || temp_to_real_agent.contains_key(tid)
                    || env.store.agents.iter().any(|a| a.agent_id == tid)
                {
                    return Err(FeatureError::InvalidInput {
                        message: "create_agent requires a unique non-empty temp_id".into(),
                    });
                }
                let clean_name = validate_agent_display_name(name)?;
                validate_agent_fields(
                    &clean_name,
                    role.as_deref(),
                    core_mission,
                    standing_rules,
                )?;
                let validated_icon = match icon {
                    Some(ic) => validate_icon_spec(ic)?,
                    None => None,
                };
                let resolved_parent =
                    resolve_parent_in_scope(parent, &temp_to_real_agent, &next_store.agents)?;
                if let Some(pid) = resolved_parent.parent_agent_id() {
                    if stored_agent_ids.contains(pid) {
                        touched_existing_agents.insert(pid.to_owned());
                    }
                    r_agents.insert(pid.to_owned());
                }

                // Resolve working_folder (explicit OR defaulted from parent OR requester)
                // and enforce project containment unconditionally!
                let parent_folder = resolved_parent
                    .parent_agent_id()
                    .and_then(|pid| next_store.agents.iter().find(|a| a.agent_id == pid))
                    .and_then(|a| a.folder.clone());
                let raw_folder = working_folder
                    .clone()
                    .or(parent_folder)
                    .or_else(|| req_folder.clone())
                    .ok_or_else(|| {
                        if mode == SimMode::Propose {
                            uniform()
                        } else {
                            FeatureError::Denied {
                                message: "working_folder must resolve inside a recorded non-private project".into(),
                            }
                        }
                    })?;
                let canon_folder =
                    verify_folder_in_non_private_project(&env.projects, &raw_folder).map_err(
                        |()| {
                            if mode == SimMode::Propose {
                                uniform()
                            } else {
                                FeatureError::Denied {
                                    message: "working_folder must resolve inside a recorded non-private project".into(),
                                }
                            }
                        },
                    )?;
                if mode == SimMode::Apply {
                    verify_stored_folder_unchanged(&canon_folder)?;
                }

                // Subordinate non-widening folder ceiling.
                if !is_primary {
                    let Some(ref rf) = req_folder else {
                        return Err(uniform());
                    };
                    if !folder_within_parent(Some(rf), Some(&canon_folder)) {
                        return Err(FeatureError::Denied {
                            message: "subordinate proposals cannot widen working_folder outside requester's folder".into(),
                        });
                    }
                }

                // Resolve & validate harness.
                let parent_harness = resolved_parent
                    .parent_agent_id()
                    .and_then(|pid| next_store.agents.iter().find(|a| a.agent_id == pid))
                    .and_then(|a| a.default_provider.clone());
                let resolved_harness = match harness.as_deref() {
                    Some(h) => Some(verify_harness_enabled(state, h)?),
                    None => parent_harness.or_else(|| req_harness.clone()),
                };
                if !is_primary {
                    if let (Some(rh), Some(ch)) = (&req_harness, &resolved_harness) {
                        if rh != ch {
                            return Err(FeatureError::Denied {
                                message: "subordinate proposals cannot change harness tier".into(),
                            });
                        }
                    }
                }

                // Optional reserved mailbox slug.
                if let Some(slug) = mailbox.as_deref() {
                    if !is_strict_new_roster_slug(slug) {
                        return Err(FeatureError::InvalidInput {
                            message: format!("invalid mailbox slug '{slug}'"),
                        });
                    }
                    if slug_is_taken_in_projected(
                        slug,
                        &next_store.agents,
                        &next_mailboxes,
                        None,
                        &BTreeSet::new(),
                    ) {
                        return Err(FeatureError::Conflict {
                            code: Some("MAILBOX_TAKEN".into()),
                            message: format!("mailbox slug '{slug}' is already in use"),
                        });
                    }
                }

                let mut rec = create_agent_record(
                    clean_name.clone(),
                    role.clone(),
                    core_mission.clone(),
                    standing_rules.clone(),
                    Some(canon_folder.clone()),
                    mailbox.clone(),
                    resolved_harness.clone(),
                    now_rfc.clone(),
                )?;
                rec.icon = validated_icon;
                rec.owns_summary = owns_summary.clone().unwrap_or_default();
                rec.reports_to = resolved_parent.clone();
                rec.active_session_id = None;
                rec.team_mgmt_session_id = None;

                let mut badges = Vec::new();
                if let Some(reason) = compute_folder_wider_than_parent(
                    &next_store.agents,
                    Some(&canon_folder),
                    &resolved_parent,
                ) {
                    badges.push("WIDER FOLDER".to_owned());
                    risk.wider_folder_count += 1;
                    let w = format!("{clean_name}: {reason}");
                    if !warnings.contains(&w) {
                        warnings.push(w);
                    }
                }

                let lookup = |id: &str| {
                    next_store
                        .agents
                        .iter()
                        .find(|a| a.agent_id == id)
                        .map(|a| sanitize_single_line_data(&a.name, 48))
                        .unwrap_or_else(|| id.to_owned())
                };
                let parent_label = format_reports_to_label(&resolved_parent, &lookup);

                let new_aid = rec.agent_id.clone();
                temp_to_real_agent.insert(tid.to_owned(), new_aid.clone());
                created_agent_ids.push(new_aid.clone());
                r_agents.insert(new_aid);
                next_store.agents.push(rec);

                let mut diffs = vec![RosterFieldDiff {
                    field: "Working Folder".into(),
                    before: String::new(),
                    after: canon_folder.clone(),
                }];
                if !core_mission.is_empty() {
                    diffs.push(RosterFieldDiff {
                        field: "Core Mission".into(),
                        before: String::new(),
                        after: core_mission.clone(),
                    });
                }
                if !standing_rules.is_empty() {
                    diffs.push(RosterFieldDiff {
                        field: "Standing Rules".into(),
                        before: String::new(),
                        after: standing_rules.clone(),
                    });
                }

                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: clean_name,
                    detail: format!("Create unstarted agent under {parent_label}"),
                    group: if badges.is_empty() {
                        "other".to_owned()
                    } else {
                        "high_risk".to_owned()
                    },
                    collapsible: false,
                    badges,
                    diffs,
                });
                resolved_ops.push(RosterProposalOp::CreateAgent {
                    temp_id: tid.to_owned(),
                    name: name.clone(),
                    role: role.clone(),
                    core_mission: core_mission.clone(),
                    standing_rules: standing_rules.clone(),
                    owns_summary: owns_summary.clone(),
                    parent: parent.clone(),
                    working_folder: Some(canon_folder),
                    harness: resolved_harness,
                    model: model.clone(),
                    mailbox: mailbox.clone(),
                    icon: icon.clone(),
                });
            }

            RosterProposalOp::UpdateAgent {
                agent_id,
                name,
                role,
                core_mission,
                standing_rules,
                owns_summary,
                working_folder,
                harness,
                model,
                reports_to,
            } => {
                let real_id = resolve_agent_in_scope(agent_id, &temp_to_real_agent, false)?;
                if stored_agent_ids.contains(&real_id) {
                    touched_existing_agents.insert(real_id.clone());
                }
                r_agents.insert(real_id.clone());

                let a_idx = next_store
                    .agents
                    .iter()
                    .position(|a| a.agent_id == real_id)
                    .ok_or_else(uniform)?;
                if next_store.agents[a_idx].status == AgentStatus::Retired {
                    return Err(FeatureError::Conflict {
                        code: Some("AGENT_RETIRED".into()),
                        message: "cannot edit a retired agent".into(),
                    });
                }

                // Resolve optional working_folder with project containment.
                let next_folder = match working_folder.as_deref() {
                    Some(wf) => {
                        let canon =
                            verify_folder_in_non_private_project(&env.projects, wf).map_err(
                                |()| {
                                    if mode == SimMode::Propose {
                                        uniform()
                                    } else {
                                        FeatureError::Denied {
                                            message: "working_folder must resolve inside a recorded non-private project".into(),
                                        }
                                    }
                                },
                            )?;
                        if mode == SimMode::Apply {
                            verify_stored_folder_unchanged(&canon)?;
                        }
                        if !is_primary {
                            let Some(ref rf) = req_folder else {
                                return Err(uniform());
                            };
                            if !folder_within_parent(Some(rf), Some(&canon)) {
                                return Err(FeatureError::Denied {
                                    message: "subordinate proposals cannot widen working_folder outside requester's folder".into(),
                                });
                            }
                        }
                        Some(canon)
                    }
                    None => None,
                };

                let next_harness = match harness.as_deref() {
                    Some(h) => {
                        let vh = verify_harness_enabled(state, h)?;
                        if !is_primary {
                            let Some(ref rh) = req_harness else {
                                return Err(uniform());
                            };
                            if rh != &vh {
                                return Err(FeatureError::Denied {
                                    message: "subordinate proposals cannot change harness tier"
                                        .into(),
                                });
                            }
                        }
                        Some(vh)
                    }
                    None => None,
                };

                let resolved_rt = match reports_to {
                    Some(rt) => {
                        let r =
                            resolve_parent_in_scope(rt, &temp_to_real_agent, &next_store.agents)?;
                        if next_store.primary_agent_id.as_deref() == Some(real_id.as_str())
                            && !r.is_owner()
                        {
                            return Err(FeatureError::Conflict {
                                code: Some("PRIMARY_MUST_REPORT_TO_OWNER".into()),
                                message: "your Primary Agent always reports directly to Owner (You)"
                                    .into(),
                            });
                        }
                        if let Some(pid) = r.parent_agent_id() {
                            if pid == real_id {
                                return Err(FeatureError::InvalidInput {
                                    message: "an agent cannot report to itself".into(),
                                });
                            }
                            if stored_agent_ids.contains(pid) {
                                touched_existing_agents.insert(pid.to_owned());
                            }
                            r_agents.insert(pid.to_owned());
                        }
                        Some(r)
                    }
                    None => None,
                };

                let before = next_store.agents[a_idx].clone();
                let next_name = match name.as_deref() {
                    Some(n) => validate_agent_display_name(n)?,
                    None => before.name.clone(),
                };
                let next_role = match role.as_deref() {
                    Some(r) => (!r.trim().is_empty()).then(|| r.trim().to_owned()),
                    None => before.role.clone(),
                };
                let next_mission = core_mission
                    .clone()
                    .unwrap_or_else(|| before.core_mission.clone());
                let next_rules = standing_rules
                    .clone()
                    .unwrap_or_else(|| before.additional_instructions.clone());
                validate_agent_fields(
                    &next_name,
                    next_role.as_deref(),
                    &next_mission,
                    &next_rules,
                )?;

                let mut diffs = Vec::new();
                let mut sensitive_edit = false;
                if next_name != before.name {
                    diffs.push(RosterFieldDiff {
                        field: "Name".into(),
                        before: before.name.clone(),
                        after: next_name.clone(),
                    });
                }
                if next_role != before.role {
                    sensitive_edit = true;
                    diffs.push(RosterFieldDiff {
                        field: "Role".into(),
                        before: before.role.clone().unwrap_or_default(),
                        after: next_role.clone().unwrap_or_default(),
                    });
                }
                if next_mission != before.core_mission {
                    sensitive_edit = true;
                    diffs.push(RosterFieldDiff {
                        field: "Core Mission".into(),
                        before: before.core_mission.clone(),
                        after: next_mission.clone(),
                    });
                }
                if next_rules != before.additional_instructions {
                    sensitive_edit = true;
                    diffs.push(RosterFieldDiff {
                        field: "Standing Rules".into(),
                        before: before.additional_instructions.clone(),
                        after: next_rules.clone(),
                    });
                }
                if let Some(os) = owns_summary {
                    if *os != before.owns_summary {
                        diffs.push(RosterFieldDiff {
                            field: "Owns Summary".into(),
                            before: before.owns_summary.clone(),
                            after: os.clone(),
                        });
                    }
                }
                if let Some(ref nf) = next_folder {
                    if before.folder.as_deref() != Some(nf.as_str()) {
                        sensitive_edit = true;
                        diffs.push(RosterFieldDiff {
                            field: "Working Folder".into(),
                            before: before.folder.clone().unwrap_or_default(),
                            after: nf.clone(),
                        });
                    }
                }
                if let Some(ref nh) = next_harness {
                    if before.default_provider.as_deref() != Some(nh.as_str()) {
                        sensitive_edit = true;
                        diffs.push(RosterFieldDiff {
                            field: "Harness".into(),
                            before: before.default_provider.clone().unwrap_or_default(),
                            after: nh.clone(),
                        });
                    }
                }
                if model.is_some() {
                    // AgentRecord does not persist a per-agent model; refuse instead of
                    // displaying a phantom diff on the Owner approval card.
                    return Err(FeatureError::InvalidInput {
                        message: "update_agent does not support changing model; select the model inside the agent's session".into(),
                    });
                }
                if let Some(ref nrt) = resolved_rt {
                    if *nrt != before.reports_to {
                        let lookup = |id: &str| {
                            next_store
                                .agents
                                .iter()
                                .find(|a| a.agent_id == id)
                                .map(|a| sanitize_single_line_data(&a.name, 48))
                                .unwrap_or_else(|| id.to_owned())
                        };
                        diffs.push(RosterFieldDiff {
                            field: "Reports To".into(),
                            before: format_reports_to_label(&before.reports_to, &lookup),
                            after: format_reports_to_label(nrt, &lookup),
                        });
                    }
                }

                let eff_folder = next_folder.clone().or_else(|| before.folder.clone());
                let eff_harness = next_harness
                    .clone()
                    .or_else(|| before.default_provider.clone());
                let eff_rt = resolved_rt.clone().unwrap_or_else(|| before.reports_to.clone());

                let mut badges = Vec::new();
                if let Some(reason) = compute_folder_wider_than_parent(
                    &next_store.agents,
                    eff_folder.as_deref(),
                    &eff_rt,
                ) {
                    badges.push("WIDER FOLDER".to_owned());
                    risk.wider_folder_count += 1;
                    let w = format!("{next_name}: {reason}");
                    if !warnings.contains(&w) {
                        warnings.push(w);
                    }
                }

                let rec = &mut next_store.agents[a_idx];
                rec.name = next_name.clone();
                rec.role = next_role;
                rec.core_mission = next_mission;
                rec.additional_instructions = next_rules;
                if let Some(os) = owns_summary {
                    rec.owns_summary = os.clone();
                }
                rec.folder = eff_folder;
                rec.default_provider = eff_harness;
                rec.reports_to = eff_rt;
                rec.instructions_revision = rec.instructions_revision.saturating_add(1);
                rec.updated_at = now_rfc.clone();

                let field_names: Vec<&str> = diffs.iter().map(|d| d.field.as_str()).collect();
                let detail = if field_names.is_empty() {
                    "Update agent profile".to_owned()
                } else {
                    format!("Update {}", field_names.join(", "))
                };

                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: sanitize_single_line_data(&next_name, 64),
                    detail,
                    group: if sensitive_edit || !badges.is_empty() {
                        "high_risk".to_owned()
                    } else {
                        "other".to_owned()
                    },
                    collapsible: false,
                    badges,
                    diffs,
                });
                resolved_ops.push(RosterProposalOp::UpdateAgent {
                    agent_id: agent_id.clone(),
                    name: name.clone(),
                    role: role.clone(),
                    core_mission: core_mission.clone(),
                    standing_rules: standing_rules.clone(),
                    owns_summary: owns_summary.clone(),
                    working_folder: next_folder,
                    harness: next_harness,
                    model: model.clone(),
                    reports_to: reports_to.clone(),
                });
            }

            RosterProposalOp::SetAgentIcon { agent_id, icon } => {
                let real_id = resolve_agent_in_scope(agent_id, &temp_to_real_agent, false)?;
                let validated_icon = validate_icon_spec(icon)?;
                if stored_agent_ids.contains(&real_id) {
                    touched_existing_agents.insert(real_id.clone());
                }
                r_agents.insert(real_id.clone());
                let a_idx = next_store
                    .agents
                    .iter()
                    .position(|a| a.agent_id == real_id)
                    .ok_or_else(uniform)?;
                if next_store.agents[a_idx].status == AgentStatus::Retired {
                    return Err(FeatureError::Conflict {
                        code: Some("AGENT_RETIRED".into()),
                        message: "cannot edit icon on a retired agent".into(),
                    });
                }
                let target_name =
                    sanitize_single_line_data(&next_store.agents[a_idx].name, 64);
                next_store.agents[a_idx].icon = validated_icon.clone();
                next_store.agents[a_idx].updated_at = now_rfc.clone();
                if let Some(ref sid) = next_store.agents[a_idx].active_session_id {
                    icon_syncs.push((sid.clone(), validated_icon.clone()));
                }
                let detail = match &validated_icon {
                    None => "Reset icon to default agent icon".to_owned(),
                    Some(AgentIcon::Emoji(e)) => format!("Set icon to {e}"),
                    Some(AgentIcon::Picture(_)) => "Set icon".to_owned(),
                };
                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: target_name,
                    detail,
                    group: "other".to_owned(),
                    collapsible: false,
                    badges: Vec::new(),
                    diffs: Vec::new(),
                });
                resolved_ops.push(op.clone());
            }

            RosterProposalOp::AttachExistingSession { agent_id, chat_id } => {
                if !is_primary {
                    return Err(uniform());
                }
                let real_id = resolve_agent_in_scope(agent_id, &temp_to_real_agent, false)?;
                if stored_agent_ids.contains(&real_id) {
                    touched_existing_agents.insert(real_id.clone());
                }
                r_agents.insert(real_id.clone());
                let a_idx = next_store
                    .agents
                    .iter()
                    .position(|a| a.agent_id == real_id)
                    .ok_or_else(uniform)?;
                if next_store.agents[a_idx].status == AgentStatus::Retired {
                    return Err(FeatureError::Conflict {
                        code: Some("AGENT_RETIRED".into()),
                        message: "cannot attach a chat to a retired agent".into(),
                    });
                }
                // Strictly require active_session_id == None (never replace a live chat!).
                if next_store.agents[a_idx].active_session_id.is_some() {
                    return Err(FeatureError::Conflict {
                        code: Some("AGENT_ALREADY_HAS_ACTIVE_SESSION".into()),
                        message: "agent already has a live active session; replacing a live session is Owner UI only".into(),
                    });
                }

                // Verify chat exists, non-private, active (non-archived), non-external, unowned.
                if env.chat_is_private(&priv_folders, chat_id) {
                    return Err(uniform());
                }
                let Some(sess) = env
                    .sessions
                    .iter()
                    .find(|s| s.session_id.0.as_ref() == chat_id.as_str())
                else {
                    return Err(uniform());
                };
                if sess.archived_at.is_some() || sess.elsewhere.is_some() {
                    return Err(uniform());
                }
                let already_owned = next_store.agents.iter().any(|a| {
                    a.active_session_id.as_deref() == Some(chat_id.as_str())
                        || a.team_mgmt_session_id.as_deref() == Some(chat_id.as_str())
                        || a.sessions.iter().any(|s| s.session_id == *chat_id)
                });
                if already_owned {
                    return Err(FeatureError::Conflict {
                        code: Some("SESSION_ALREADY_ATTACHED".into()),
                        message: "chat is already attached to a Registered Agent".into(),
                    });
                }

                // Chat folder inside non-private project.
                let canon_folder = verify_folder_in_non_private_project(
                    &env.projects,
                    &sess.folder.path,
                )
                .map_err(|()| {
                    if mode == SimMode::Propose {
                        uniform()
                    } else {
                        FeatureError::Denied {
                            message: "chat working folder is outside recorded non-private projects"
                                .into(),
                        }
                    }
                })?;

                // Harness must match when agent already has a default_provider.
                if let Some(ref agent_h) = next_store.agents[a_idx].default_provider {
                    if !agent_h.is_empty() && agent_h != &sess.agent.0 {
                        return Err(FeatureError::InvalidInput {
                            message: format!(
                                "chat harness '{}' does not match agent harness '{agent_h}'",
                                sess.agent.0
                            ),
                        });
                    }
                } else {
                    next_store.agents[a_idx].default_provider = Some(sess.agent.0.clone());
                }

                // Transfer chat's unowned mailbox if agent doesn't already own a different one.
                if let Some(mb_idx) = next_mailboxes.iter().position(|m| m.chat == *chat_id) {
                    if !verified_recorded_slugs.contains(&next_mailboxes[mb_idx].name) {
                        return Err(uniform());
                    }
                    if next_mailboxes[mb_idx].owner_agent_id.is_some() {
                        return Err(FeatureError::Conflict {
                            code: Some("MAILBOX_ALREADY_OWNED".into()),
                            message: "chat mailbox is already owned by another agent".into(),
                        });
                    }
                    if let Some(ref existing_mb) = next_store.agents[a_idx].mailbox {
                        if existing_mb != &next_mailboxes[mb_idx].name {
                            return Err(FeatureError::Conflict {
                                code: Some("AGENT_ALREADY_HAS_MAILBOX".into()),
                                message: "agent already holds a different mailbox".into(),
                            });
                        }
                    }
                    pin_mailbox(
                        &next_mailboxes[mb_idx].name,
                        &env.mailboxes,
                        &mut base_mailbox_snapshot,
                    );
                    next_mailboxes[mb_idx].owner_agent_id = Some(real_id.clone());
                    next_store.agents[a_idx].mailbox = Some(next_mailboxes[mb_idx].name.clone());
                }

                let target_name =
                    sanitize_single_line_data(&next_store.agents[a_idx].name, 64);
                let chat_label = sanitize_single_line_data(&sess.shown_name(), 64);
                next_store.agents[a_idx].active_session_id = Some(chat_id.clone());
                if next_store.agents[a_idx].folder.is_none() {
                    next_store.agents[a_idx].folder = Some(canon_folder.clone());
                }
                next_store.agents[a_idx].sessions.push(AgentSessionRef {
                    session_id: chat_id.clone(),
                    folder: canon_folder,
                    memory_id: None,
                    provider: sess.agent.0.clone(),
                    title: chat_label.clone(),
                    attached_at: now_rfc.clone(),
                    rolled_from_session_id: None,
                    session_role: Some("operations".into()),
                });
                next_store.agents[a_idx].updated_at = now_rfc.clone();

                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: target_name,
                    detail: format!("Attach active chat \"{chat_label}\" as Operations session"),
                    group: "other".to_owned(),
                    collapsible: false,
                    badges: Vec::new(),
                    diffs: Vec::new(),
                });
                resolved_ops.push(op.clone());
            }

            RosterProposalOp::RetireAgent { agent_id, reason } => {
                let real_id = resolve_agent_in_scope(agent_id, &temp_to_real_agent, false)?;
                if real_id == requester_agent_id
                    || next_store.primary_agent_id.as_deref() == Some(real_id.as_str())
                {
                    return Err(FeatureError::Denied {
                        message: "cannot retire self or Primary Agent via proposal".into(),
                    });
                }
                if stored_agent_ids.contains(&real_id) {
                    touched_existing_agents.insert(real_id.clone());
                }
                r_agents.insert(real_id.clone());
                let a_idx = next_store
                    .agents
                    .iter()
                    .position(|a| a.agent_id == real_id)
                    .ok_or_else(uniform)?;
                if next_store.agents[a_idx].status == AgentStatus::Retired {
                    return Err(FeatureError::Conflict {
                        code: Some("AGENT_ALREADY_RETIRED".into()),
                        message: "agent is already retired".into(),
                    });
                }
                let target_name =
                    sanitize_single_line_data(&next_store.agents[a_idx].name, 64);
                next_store.agents[a_idx].status = AgentStatus::Retired;
                next_store.agents[a_idx].updated_at = now_rfc.clone();

                let detail = match reason.as_deref().filter(|s| !s.is_empty()) {
                    Some(r) => format!("Mark Retired ({r}) — live chat is not stopped"),
                    None => "Mark Retired — live chat is not stopped".to_owned(),
                };
                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: target_name,
                    detail,
                    group: "high_risk".to_owned(),
                    collapsible: false,
                    badges: Vec::new(),
                    diffs: vec![RosterFieldDiff {
                        field: "Status".into(),
                        before: "Active".into(),
                        after: "Retired".into(),
                    }],
                });
                resolved_ops.push(op.clone());
            }

            RosterProposalOp::RestoreAgent {
                agent_id,
                new_parent,
            } => {
                // non-private existing retired agent.
                if priv_agent_ids.contains(agent_id) || !stored_agent_ids.contains(agent_id) {
                    return Err(uniform());
                }
                let a_idx = next_store
                    .agents
                    .iter()
                    .position(|a| a.agent_id == *agent_id)
                    .ok_or_else(uniform)?;
                if next_store.agents[a_idx].status != AgentStatus::Retired {
                    return Err(FeatureError::Conflict {
                        code: Some("AGENT_NOT_RETIRED".into()),
                        message: "agent is not retired".into(),
                    });
                }
                // Subordinate may only restore retired agents whose stored parent is in caller's subtree.
                if !is_primary {
                    let stored_parent_ok = next_store.agents[a_idx]
                        .reports_to
                        .parent_agent_id()
                        .is_some_and(|pid| {
                            pid == requester_agent_id
                                || is_strict_subordinate(
                                    &stored_non_private_agents,
                                    requester_agent_id,
                                    pid,
                                )
                        });
                    if !stored_parent_ok {
                        return Err(uniform());
                    }
                }
                touched_existing_agents.insert(agent_id.clone());
                r_agents.insert(agent_id.clone());

                let next_rt = match new_parent {
                    Some(np) => {
                        let r =
                            resolve_parent_in_scope(np, &temp_to_real_agent, &next_store.agents)?;
                        if let Some(pid) = r.parent_agent_id() {
                            if pid == agent_id {
                                return Err(FeatureError::InvalidInput {
                                    message: "an agent cannot report to itself".into(),
                                });
                            }
                            if stored_agent_ids.contains(pid) {
                                touched_existing_agents.insert(pid.to_owned());
                            }
                            r_agents.insert(pid.to_owned());
                        }
                        r
                    }
                    None => next_store.agents[a_idx].reports_to.clone(),
                };
                if let Some(pid) = next_rt.parent_agent_id() {
                    if next_store
                        .agents
                        .iter()
                        .find(|a| a.agent_id == pid)
                        .is_none_or(|p| p.status == AgentStatus::Retired)
                    {
                        return Err(FeatureError::Conflict {
                            code: Some("PARENT_AGENT_RETIRED".into()),
                            message: "restored agent's parent is retired; provide a new_parent"
                                .into(),
                        });
                    }
                }

                let target_name =
                    sanitize_single_line_data(&next_store.agents[a_idx].name, 64);
                next_store.agents[a_idx].status = AgentStatus::Active;
                next_store.agents[a_idx].reports_to = next_rt.clone();
                next_store.agents[a_idx].updated_at = now_rfc.clone();

                let lookup = |id: &str| {
                    next_store
                        .agents
                        .iter()
                        .find(|a| a.agent_id == id)
                        .map(|a| sanitize_single_line_data(&a.name, 48))
                        .unwrap_or_else(|| id.to_owned())
                };
                let parent_label = format_reports_to_label(&next_rt, &lookup);

                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: target_name,
                    detail: format!("Restore to Active (unstarted) under {parent_label}"),
                    group: "other".to_owned(),
                    collapsible: false,
                    badges: Vec::new(),
                    diffs: vec![RosterFieldDiff {
                        field: "Status".into(),
                        before: "Retired".into(),
                        after: "Active".into(),
                    }],
                });
                resolved_ops.push(op.clone());
            }

            RosterProposalOp::CreateTeam {
                temp_id,
                project_id,
                name,
                description,
                supervisor_agent_id,
                parent_agent_id,
                delegate_agent_ids,
                strict_comms,
            } => {
                let tid = temp_id.trim();
                if tid.is_empty()
                    || tid.len() > 64
                    || temp_to_real_team.contains_key(tid)
                    || env.store.teams.iter().any(|t| t.team_id == tid)
                {
                    return Err(FeatureError::InvalidInput {
                        message: "create_team requires a unique non-empty temp_id".into(),
                    });
                }
                if name.trim().is_empty() {
                    return Err(FeatureError::InvalidInput {
                        message: "team name is required".into(),
                    });
                }
                // project_id MUST exist and be non-private.
                if !public_proj_ids.contains(project_id) || priv_proj_ids.contains(project_id) {
                    return Err(uniform());
                }

                let sup_real = match supervisor_agent_id.as_deref() {
                    Some(sid) => {
                        let r = resolve_agent_in_scope(sid, &temp_to_real_agent, true)?;
                        if stored_agent_ids.contains(&r) {
                            touched_existing_agents.insert(r.clone());
                        }
                        r_agents.insert(r.clone());
                        Some(r)
                    }
                    None => None,
                };
                let par_real = match parent_agent_id.as_deref() {
                    Some(pid) => {
                        let r = resolve_agent_in_scope(pid, &temp_to_real_agent, true)?;
                        if stored_agent_ids.contains(&r) {
                            touched_existing_agents.insert(r.clone());
                        }
                        r_agents.insert(r.clone());
                        Some(r)
                    }
                    None => None,
                };
                let mut del_real = Vec::new();
                if let Some(dels) = delegate_agent_ids {
                    for did in dels {
                        let r = resolve_agent_in_scope(did, &temp_to_real_agent, false)?;
                        if stored_agent_ids.contains(&r) {
                            touched_existing_agents.insert(r.clone());
                        }
                        r_agents.insert(r.clone());
                        if !del_real.contains(&r) {
                            del_real.push(r);
                        }
                    }
                }

                let eff_strict = strict_comms.unwrap_or(true);
                let mut badges = Vec::new();
                if !eff_strict {
                    badges.push("STRICT COMMS OFF".to_owned());
                    risk.strict_comms_off_count += 1;
                }

                let real_team_id = mint_team_id();
                let team = TeamRecord {
                    team_id: real_team_id.clone(),
                    project_id: project_id.clone(),
                    name: name.clone(),
                    description: description.clone().unwrap_or_default(),
                    supervisor_agent_id: sup_real.clone(),
                    delegate_agent_ids: del_real.clone(),
                    consultant_links: Vec::new(),
                    workflow_edges: Vec::new(),
                    strict_comms: eff_strict,
                    parent_agent_id: par_real,
                    reports_to: BTreeMap::new(),
                    allow_review_removal_proposals: false, // Owner-only!
                    created_at: now_rfc.clone(),
                    updated_at: now_rfc.clone(),
                };
                for member_id in sup_real.iter().chain(del_real.iter()) {
                    if let Some(a) = next_store
                        .agents
                        .iter_mut()
                        .find(|a| a.agent_id == *member_id)
                    {
                        a.team_id = Some(real_team_id.clone());
                    }
                }
                temp_to_real_team.insert(tid.to_owned(), real_team_id.clone());
                created_team_ids.push(real_team_id.clone());
                r_teams.insert(real_team_id);
                next_store.teams.push(team);

                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: sanitize_single_line_data(name, 64),
                    detail: format!(
                        "Create team ({} delegate(s), strict comms {})",
                        del_real.len(),
                        if eff_strict { "ON" } else { "OFF" }
                    ),
                    group: if badges.is_empty() {
                        "other".to_owned()
                    } else {
                        "high_risk".to_owned()
                    },
                    collapsible: false,
                    badges,
                    diffs: Vec::new(),
                });
                resolved_ops.push(op.clone());
            }

            RosterProposalOp::UpdateTeam {
                team_id,
                name,
                description,
                supervisor_agent_id,
                parent_agent_id,
                delegate_agent_ids,
                strict_comms,
            } => {
                let real_tid =
                    resolve_team_in_scope(team_id, &temp_to_real_team, &next_store.teams)?;
                if env.store.teams.iter().any(|t| t.team_id == real_tid) {
                    touched_existing_teams.insert(real_tid.clone());
                }
                r_teams.insert(real_tid.clone());

                let sup_real = match supervisor_agent_id.as_deref() {
                    Some("") => Some(None),
                    Some(sid) => {
                        let r = resolve_agent_in_scope(sid, &temp_to_real_agent, true)?;
                        if stored_agent_ids.contains(&r) {
                            touched_existing_agents.insert(r.clone());
                        }
                        r_agents.insert(r.clone());
                        Some(Some(r))
                    }
                    None => None,
                };
                let par_real = match parent_agent_id.as_deref() {
                    Some("") => Some(None),
                    Some(pid) => {
                        let r = resolve_agent_in_scope(pid, &temp_to_real_agent, true)?;
                        if stored_agent_ids.contains(&r) {
                            touched_existing_agents.insert(r.clone());
                        }
                        r_agents.insert(r.clone());
                        Some(Some(r))
                    }
                    None => None,
                };
                let del_real = match delegate_agent_ids {
                    Some(dels) => {
                        let mut v = Vec::new();
                        for did in dels {
                            let r = resolve_agent_in_scope(did, &temp_to_real_agent, false)?;
                            if stored_agent_ids.contains(&r) {
                                touched_existing_agents.insert(r.clone());
                            }
                            r_agents.insert(r.clone());
                            if !v.contains(&r) {
                                v.push(r);
                            }
                        }
                        Some(v)
                    }
                    None => None,
                };

                let t_idx = next_store
                    .teams
                    .iter()
                    .position(|t| t.team_id == real_tid)
                    .ok_or_else(uniform)?;
                let mut badges = Vec::new();
                if *strict_comms == Some(false) {
                    badges.push("STRICT COMMS OFF".to_owned());
                    risk.strict_comms_off_count += 1;
                }
                let team = &mut next_store.teams[t_idx];
                if let Some(n) = name {
                    team.name = n.clone();
                }
                if let Some(d) = description {
                    team.description = d.clone();
                }
                if let Some(s) = sup_real {
                    team.supervisor_agent_id = s;
                }
                if let Some(p) = par_real {
                    team.parent_agent_id = p;
                }
                if let Some(dels) = del_real {
                    team.delegate_agent_ids = dels;
                }
                if let Some(sc) = strict_comms {
                    team.strict_comms = *sc;
                }
                team.updated_at = now_rfc.clone();
                let label = sanitize_single_line_data(&team.name, 64);

                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: label,
                    detail: if *strict_comms == Some(false) {
                        "Update team metadata (turns strict comms OFF)".to_owned()
                    } else {
                        "Update team metadata/members".to_owned()
                    },
                    group: if badges.is_empty() {
                        "other".to_owned()
                    } else {
                        "high_risk".to_owned()
                    },
                    collapsible: false,
                    badges,
                    diffs: Vec::new(),
                });
                resolved_ops.push(op.clone());
            }

            RosterProposalOp::DeleteTeam { team_id } => {
                let real_tid =
                    resolve_team_in_scope(team_id, &temp_to_real_team, &next_store.teams)?;
                if env.store.teams.iter().any(|t| t.team_id == real_tid) {
                    touched_existing_teams.insert(real_tid.clone());
                }
                r_teams.insert(real_tid.clone());
                let t_idx = next_store
                    .teams
                    .iter()
                    .position(|t| t.team_id == real_tid)
                    .ok_or_else(uniform)?;
                let team_name =
                    sanitize_single_line_data(&next_store.teams[t_idx].name, 64);
                next_store.teams.remove(t_idx);
                for a in &mut next_store.agents {
                    if a.team_id.as_deref() == Some(real_tid.as_str()) {
                        a.team_id = None;
                    }
                }
                risk.permanent_ops_count += 1;
                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: team_name,
                    detail: "Permanently delete team record (agents remain in Roster)".to_owned(),
                    group: "high_risk".to_owned(),
                    collapsible: false,
                    badges: vec!["PERMANENT".to_owned()],
                    diffs: Vec::new(),
                });
                resolved_ops.push(op.clone());
            }

            RosterProposalOp::AddConsultantLink {
                team_id,
                target_kind,
                target_id,
                note,
                chip_code,
                is_review_gate,
            } => {
                let real_tid =
                    resolve_team_in_scope(team_id, &temp_to_real_team, &next_store.teams)?;
                if env.store.teams.iter().any(|t| t.team_id == real_tid) {
                    touched_existing_teams.insert(real_tid.clone());
                }
                r_teams.insert(real_tid.clone());

                let norm_chip = match chip_code.as_deref() {
                    Some(c) => Some(normalize_chip_code(c)?),
                    None => None,
                };
                let gate = is_review_gate.unwrap_or(false);
                let link = match target_kind.as_str() {
                    "agent" => {
                        let real_aid =
                            resolve_agent_in_scope(target_id, &temp_to_real_agent, true)?;
                        if stored_agent_ids.contains(&real_aid) {
                            touched_existing_agents.insert(real_aid.clone());
                        }
                        r_agents.insert(real_aid.clone());
                        ConsultantLink::AgentConsultant {
                            link_id: mint_link_id(),
                            target_agent_id: real_aid,
                            note: note.clone().unwrap_or_default(),
                            chip_code: norm_chip.clone(),
                            is_review_gate: gate,
                            mounted_gate_ids: Vec::new(),
                            approved_at: now_rfc.clone(),
                            approved_by: "owner".into(),
                        }
                    }
                    "team" => {
                        let real_target_tid = resolve_team_in_scope(
                            target_id,
                            &temp_to_real_team,
                            &next_store.teams,
                        )?;
                        if env.store.teams.iter().any(|t| t.team_id == real_target_tid) {
                            touched_existing_teams.insert(real_target_tid.clone());
                        }
                        r_teams.insert(real_target_tid.clone());
                        ConsultantLink::TeamConsultant {
                            link_id: mint_link_id(),
                            target_team_id: real_target_tid,
                            note: note.clone().unwrap_or_default(),
                            chip_code: norm_chip.clone(),
                            is_review_gate: gate,
                            mounted_gate_ids: Vec::new(),
                            approved_at: now_rfc.clone(),
                            approved_by: "owner".into(),
                        }
                    }
                    _ => {
                        return Err(FeatureError::InvalidInput {
                            message: "target_kind must be 'agent' or 'team'".into(),
                        });
                    }
                };
                let t_idx = next_store
                    .teams
                    .iter()
                    .position(|t| t.team_id == real_tid)
                    .ok_or_else(uniform)?;
                let team_name =
                    sanitize_single_line_data(&next_store.teams[t_idx].name, 64);
                next_store.teams[t_idx].consultant_links.push(link);
                next_store.teams[t_idx].updated_at = now_rfc.clone();

                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: team_name,
                    detail: format!(
                        "Link {} {}{}",
                        target_kind,
                        target_id,
                        if gate { " (review gate)" } else { "" }
                    ),
                    group: "other".to_owned(),
                    collapsible: false,
                    badges: Vec::new(),
                    diffs: Vec::new(),
                });
                resolved_ops.push(op.clone());
            }

            RosterProposalOp::RemoveConsultantLink { team_id, link_id } => {
                let real_tid =
                    resolve_team_in_scope(team_id, &temp_to_real_team, &next_store.teams)?;
                if env.store.teams.iter().any(|t| t.team_id == real_tid) {
                    touched_existing_teams.insert(real_tid.clone());
                }
                r_teams.insert(real_tid.clone());
                let t_idx = next_store
                    .teams
                    .iter()
                    .position(|t| t.team_id == real_tid)
                    .ok_or_else(uniform)?;
                let Some(l_idx) = next_store.teams[t_idx]
                    .consultant_links
                    .iter()
                    .position(|l| l.link_id() == link_id)
                else {
                    return Err(uniform());
                };
                let removed = next_store.teams[t_idx].consultant_links.remove(l_idx);
                let was_gate = removed.is_review_gate();
                let team_name =
                    sanitize_single_line_data(&next_store.teams[t_idx].name, 64);
                next_store.teams[t_idx].updated_at = now_rfc.clone();

                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: team_name,
                    detail: format!("Remove consultant link {link_id}"),
                    group: if was_gate {
                        "high_risk".to_owned()
                    } else {
                        "other".to_owned()
                    },
                    collapsible: false,
                    badges: Vec::new(),
                    diffs: Vec::new(),
                });
                resolved_ops.push(op.clone());
            }

            RosterProposalOp::AssignMailbox { agent_id, slug } => {
                if !is_strict_roster_slug(slug) {
                    return Err(FeatureError::InvalidInput {
                        message: format!("invalid mailbox slug '{slug}'"),
                    });
                }
                let real_id = resolve_agent_in_scope(agent_id, &temp_to_real_agent, false)?;
                if !verified_recorded_slugs.contains(slug) {
                    return Err(uniform());
                }
                if !is_primary && !stored_subtree_mailbox_slugs.contains(slug) {
                    return Err(uniform());
                }
                if stored_agent_ids.contains(&real_id) {
                    touched_existing_agents.insert(real_id.clone());
                }
                r_agents.insert(real_id.clone());
                pin_mailbox(slug, &env.mailboxes, &mut base_mailbox_snapshot);

                let a_idx = next_store
                    .agents
                    .iter()
                    .position(|a| a.agent_id == real_id)
                    .ok_or_else(uniform)?;
                if next_store.agents[a_idx].status == AgentStatus::Retired {
                    return Err(FeatureError::Conflict {
                        code: Some("AGENT_RETIRED".into()),
                        message: "cannot assign a mailbox to a retired agent".into(),
                    });
                }
                let mb_idx = next_mailboxes
                    .iter()
                    .position(|m| m.name == *slug)
                    .ok_or_else(uniform)?;
                if let Some(ref owner) = next_mailboxes[mb_idx].owner_agent_id {
                    if owner != &real_id {
                        return Err(FeatureError::Conflict {
                            code: Some("MAILBOX_ALREADY_OWNED".into()),
                            message: "mailbox is already owned by another agent".into(),
                        });
                    }
                }
                if let Some(ref cur_mb) = next_store.agents[a_idx].mailbox {
                    if cur_mb != slug {
                        return Err(FeatureError::Conflict {
                            code: Some("AGENT_ALREADY_HAS_MAILBOX".into()),
                            message: "agent already owns a different mailbox".into(),
                        });
                    }
                }

                // Cross-project check for approval card badge.
                let agent_projs = env.public_project_ids_for(
                    next_store.agents[a_idx].active_session_id.as_deref(),
                    next_store.agents[a_idx].folder.as_deref(),
                );
                let mb_chat = next_mailboxes[mb_idx].chat.clone();
                let mb_folder = env
                    .sessions
                    .iter()
                    .find(|s| s.session_id.0.as_ref() == mb_chat.as_str())
                    .map(|s| s.folder.path.as_str())
                    .or_else(|| next_mailboxes[mb_idx].alias_origin_folder.get(slug).map(String::as_str));
                let mb_projs = env.public_project_ids_for(
                    (!mb_chat.is_empty()).then_some(mb_chat.as_str()),
                    mb_folder,
                );
                let cross_proj = !agent_projs.is_empty()
                    && !mb_projs.is_empty()
                    && agent_projs.is_disjoint(&mb_projs);
                let mut badges = Vec::new();
                if cross_proj {
                    badges.push("CROSS-PROJECT".to_owned());
                    risk.cross_project_count += 1;
                }

                let target_name =
                    sanitize_single_line_data(&next_store.agents[a_idx].name, 64);
                next_mailboxes[mb_idx].owner_agent_id = Some(real_id.clone());
                if let Some(ref sid) = next_store.agents[a_idx].active_session_id {
                    if next_mailboxes[mb_idx].chat.is_empty() {
                        next_mailboxes[mb_idx].chat = sid.clone();
                    }
                }
                next_store.agents[a_idx].mailbox = Some(slug.clone());
                next_store.agents[a_idx].updated_at = now_rfc.clone();
                readme_ops.push(ReadmeOp::Add {
                    slug: slug.clone(),
                    display: target_name.clone(),
                });

                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: format!("{target_name} ← @{slug}"),
                    detail: format!("Assign recorded mailbox @{slug} to {target_name}"),
                    group: if badges.is_empty() {
                        "other".to_owned()
                    } else {
                        "high_risk".to_owned()
                    },
                    collapsible: false,
                    badges,
                    diffs: Vec::new(),
                });
                resolved_ops.push(op.clone());
            }

            RosterProposalOp::MergeMailboxes {
                target_agent_id,
                canonical_slug,
                source_slugs,
            } => {
                if !is_strict_roster_slug(canonical_slug) || source_slugs.is_empty() {
                    return Err(FeatureError::InvalidInput {
                        message: "merge_mailboxes requires valid canonical_slug and non-empty source_slugs".into(),
                    });
                }
                for s in source_slugs {
                    if !is_strict_roster_slug(s) {
                        return Err(FeatureError::InvalidInput {
                            message: format!("invalid source mailbox slug '{s}'"),
                        });
                    }
                }
                let real_id =
                    resolve_agent_in_scope(target_agent_id, &temp_to_real_agent, false)?;
                if stored_agent_ids.contains(&real_id) {
                    touched_existing_agents.insert(real_id.clone());
                }
                r_agents.insert(real_id.clone());

                let a_idx = next_store
                    .agents
                    .iter()
                    .position(|a| a.agent_id == real_id)
                    .ok_or_else(uniform)?;
                if next_store.agents[a_idx].status == AgentStatus::Retired {
                    return Err(FeatureError::Conflict {
                        code: Some("AGENT_RETIRED".into()),
                        message: "cannot merge mailboxes into a retired agent".into(),
                    });
                }

                // Validate EVERY source slug is a verified non-private recorded mailbox.
                let mut src_indices = Vec::new();
                for src in source_slugs {
                    let Some(m_idx) = next_mailboxes
                        .iter()
                        .position(|m| m.name == *src || m.answers(src))
                    else {
                        return Err(uniform());
                    };
                    let mb_name = next_mailboxes[m_idx].name.clone();
                    if !verified_recorded_slugs.contains(&mb_name) {
                        return Err(uniform());
                    }
                    if !is_primary && !stored_subtree_mailbox_slugs.contains(&mb_name) {
                        return Err(uniform());
                    }
                    if let Some(ref owner) = next_mailboxes[m_idx].owner_agent_id {
                        if owner != &real_id {
                            return Err(FeatureError::Conflict {
                                code: Some("MAILBOX_IN_USE_BY_AGENT".into()),
                                message: format!("source mailbox '{mb_name}' is owned by another agent"),
                            });
                        }
                    }
                    pin_mailbox(&mb_name, &env.mailboxes, &mut base_mailbox_snapshot);
                    if !src_indices.contains(&m_idx) {
                        src_indices.push(m_idx);
                    }
                }

                // Also pin target agent's currently owned mailbox if any (verify non-private).
                let owned_idx = next_mailboxes
                    .iter()
                    .position(|m| m.owner_agent_id.as_deref() == Some(real_id.as_str()));
                if let Some(oi) = owned_idx {
                    let oname = next_mailboxes[oi].name.clone();
                    if !verified_recorded_slugs.contains(&oname)
                        && env.mailboxes.iter().any(|m| m.name == oname)
                    {
                        return Err(uniform());
                    }
                    pin_mailbox(&oname, &env.mailboxes, &mut base_mailbox_snapshot);
                }

                // Check canonical_slug not owned outside target + sources.
                let mut included_names: BTreeSet<String> = src_indices
                    .iter()
                    .map(|&i| next_mailboxes[i].name.clone())
                    .collect();
                if let Some(oi) = owned_idx {
                    included_names.insert(next_mailboxes[oi].name.clone());
                }
                if !included_names.contains(canonical_slug)
                    && !is_strict_new_roster_slug(canonical_slug)
                {
                    return Err(FeatureError::InvalidInput {
                        message: format!("invalid canonical mailbox slug '{canonical_slug}'"),
                    });
                }
                if slug_is_taken_in_projected(
                    canonical_slug,
                    &next_store.agents,
                    &next_mailboxes,
                    Some(&real_id),
                    &included_names,
                ) {
                    return Err(FeatureError::Conflict {
                        code: Some("MAILBOX_TAKEN".into()),
                        message: format!("canonical mailbox '{canonical_slug}' is already in use"),
                    });
                }

                // Determine cross-project merge badge.
                let agent_projs = env.public_project_ids_for(
                    next_store.agents[a_idx].active_session_id.as_deref(),
                    next_store.agents[a_idx].folder.as_deref(),
                );
                let mut cross_proj = false;
                for &si in &src_indices {
                    let mc = &next_mailboxes[si].chat;
                    let mf = env
                        .sessions
                        .iter()
                        .find(|s| s.session_id.0.as_ref() == mc.as_str())
                        .map(|s| s.folder.path.as_str())
                        .or_else(|| {
                            next_mailboxes[si]
                                .alias_origin_folder
                                .get(&next_mailboxes[si].name)
                                .map(String::as_str)
                        });
                    let mp = env.public_project_ids_for(
                        (!mc.is_empty()).then_some(mc.as_str()),
                        mf,
                    );
                    if !agent_projs.is_empty() && !mp.is_empty() && agent_projs.is_disjoint(&mp) {
                        cross_proj = true;
                    }
                }

                // Build merged canonical Mailbox preserving alias_since_ms + alias_origin_folder + merged_history_handles.
                let base_mb = owned_idx
                    .or_else(|| src_indices.first().copied())
                    .map(|i| next_mailboxes[i].clone())
                    .unwrap();
                let mut merged = base_mb.clone();
                let target_folder = next_store.agents[a_idx].folder.clone();
                if merged.name != *canonical_slug {
                    merged.rename_to(canonical_slug, None, target_folder.as_deref());
                }
                merged.owner_agent_id = Some(real_id.clone());
                if let Some(ref sid) = next_store.agents[a_idx].active_session_id {
                    merged.chat = sid.clone();
                }

                let mut absorbed_handles: Vec<String> = Vec::new();
                let mut drop_indices: BTreeSet<usize> = BTreeSet::new();
                if let Some(oi) = owned_idx {
                    drop_indices.insert(oi);
                }
                for &si in &src_indices {
                    drop_indices.insert(si);
                    let src = &next_mailboxes[si];
                    let src_origin = env
                        .sessions
                        .iter()
                        .find(|s| s.session_id.0.as_ref() == src.chat.as_str())
                        .map(|s| canonical_folder_str(&s.folder.path))
                        .or_else(|| src.alias_origin_folder.get(&src.name).cloned())
                        .or_else(|| target_folder.clone());
                    if src.name != *canonical_slug {
                        if !merged.aliases.contains(&src.name) {
                            merged.aliases.push(src.name.clone());
                        }
                        merged
                            .alias_since_ms
                            .entry(src.name.clone())
                            .or_insert(src.since_ms);
                        if let Some(ref orig) = src_origin {
                            merged
                                .alias_origin_folder
                                .entry(src.name.clone())
                                .or_insert_with(|| orig.clone());
                        }
                        absorbed_handles.push(src.name.clone());
                        removed_mailbox_names.push(src.name.clone());
                        readme_ops.push(ReadmeOp::Remove {
                            slug: src.name.clone(),
                        });
                    }
                    for al in &src.aliases {
                        if al != canonical_slug {
                            if !merged.aliases.contains(al) {
                                merged.aliases.push(al.clone());
                            }
                            if let Some(&wm) = src.alias_since_ms.get(al) {
                                merged.alias_since_ms.entry(al.clone()).or_insert(wm);
                            }
                            if let Some(orig) = src.alias_origin_folder.get(al) {
                                merged
                                    .alias_origin_folder
                                    .entry(al.clone())
                                    .or_insert_with(|| orig.clone());
                            }
                            absorbed_handles.push(al.clone());
                        }
                    }
                }
                if let Some(oi) = owned_idx {
                    let old_name = next_mailboxes[oi].name.clone();
                    if old_name != *canonical_slug {
                        removed_mailbox_names.push(old_name.clone());
                        absorbed_handles.push(old_name);
                    }
                }

                // Same no-symlink / real-dir pre-check as rename & add-alias for target folder.
                if mail::check_dir_real_beneath(&env.mail_root, &format!("to-{canonical_slug}"))
                    .is_err()
                {
                    return Err(FeatureError::Denied {
                        message: format!("to-{canonical_slug}/ is not a safe directory"),
                    });
                }

                // Remove old records in reverse index order and push merged record.
                for &di in drop_indices.iter().rev() {
                    next_mailboxes.remove(di);
                }
                next_mailboxes.push(merged);
                dirs_to_ensure.push(format!("to-{canonical_slug}"));

                let target_name =
                    sanitize_single_line_data(&next_store.agents[a_idx].name, 64);
                next_store.agents[a_idx].mailbox = Some(canonical_slug.clone());
                for h in absorbed_handles {
                    if !next_store.agents[a_idx].merged_history_handles.contains(&h) {
                        next_store.agents[a_idx].merged_history_handles.push(h);
                    }
                }
                next_store.agents[a_idx].updated_at = now_rfc.clone();
                readme_ops.push(ReadmeOp::Add {
                    slug: canonical_slug.clone(),
                    display: target_name.clone(),
                });

                let mut badges = vec!["PERMANENT".to_owned()];
                risk.permanent_ops_count += 1;
                if cross_proj {
                    badges.push("CROSS-PROJECT".to_owned());
                    risk.cross_project_count += 1;
                }
                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: format!("{target_name} (@{canonical_slug})"),
                    detail: format!(
                        "Merge {} into canonical @{canonical_slug}",
                        source_slugs
                            .iter()
                            .map(|s| format!("@{s}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    group: "high_risk".to_owned(),
                    collapsible: false,
                    badges,
                    diffs: Vec::new(),
                });
                resolved_ops.push(op.clone());
            }

            RosterProposalOp::RenameMailbox { agent_id, new_slug } => {
                if !is_strict_new_roster_slug(new_slug) {
                    return Err(FeatureError::InvalidInput {
                        message: format!("invalid new mailbox slug '{new_slug}'"),
                    });
                }
                let real_id = resolve_agent_in_scope(agent_id, &temp_to_real_agent, false)?;
                if stored_agent_ids.contains(&real_id) {
                    touched_existing_agents.insert(real_id.clone());
                }
                r_agents.insert(real_id.clone());
                let a_idx = next_store
                    .agents
                    .iter()
                    .position(|a| a.agent_id == real_id)
                    .ok_or_else(uniform)?;
                if next_store.agents[a_idx].status == AgentStatus::Retired {
                    return Err(FeatureError::Conflict {
                        code: Some("AGENT_RETIRED".into()),
                        message: "cannot rename mailbox on a retired agent".into(),
                    });
                }

                // Symlink check on target dir.
                if mail::check_dir_real_beneath(&env.mail_root, &format!("to-{new_slug}")).is_err()
                {
                    return Err(FeatureError::Denied {
                        message: format!("to-{new_slug}/ is not a safe directory"),
                    });
                }

                let owned_idx = next_mailboxes
                    .iter()
                    .position(|m| m.owner_agent_id.as_deref() == Some(real_id.as_str()));
                let mut exclude_mbs = BTreeSet::new();
                if let Some(oi) = owned_idx {
                    exclude_mbs.insert(next_mailboxes[oi].name.clone());
                }
                if slug_is_taken_in_projected(
                    new_slug,
                    &next_store.agents,
                    &next_mailboxes,
                    Some(&real_id),
                    &exclude_mbs,
                ) {
                    return Err(FeatureError::Conflict {
                        code: Some("MAILBOX_TAKEN".into()),
                        message: format!("mailbox slug '{new_slug}' is already in use"),
                    });
                }

                let target_name =
                    sanitize_single_line_data(&next_store.agents[a_idx].name, 64);
                let agent_folder = next_store.agents[a_idx].folder.clone();
                let old_slug = if let Some(oi) = owned_idx {
                    let old_name = next_mailboxes[oi].name.clone();
                    if !verified_recorded_slugs.contains(&old_name)
                        && env.mailboxes.iter().any(|m| m.name == old_name)
                    {
                        return Err(uniform());
                    }
                    pin_mailbox(&old_name, &env.mailboxes, &mut base_mailbox_snapshot);
                    let prev = next_mailboxes[oi].rename_to(
                        new_slug,
                        None,
                        agent_folder.as_deref(),
                    );
                    if prev != *new_slug {
                        removed_mailbox_names.push(prev.clone());
                        readme_ops.push(ReadmeOp::Rename {
                            old: prev.clone(),
                            new: new_slug.clone(),
                            display: target_name.clone(),
                        });
                    }
                    dirs_to_ensure.push(format!("to-{new_slug}"));
                    prev
                } else if let Some(prev) = next_store.agents[a_idx].mailbox.clone() {
                    prev
                } else {
                    return Err(FeatureError::NotFound {
                        message: "agent does not hold a mailbox to rename".into(),
                    });
                };

                next_store.agents[a_idx].mailbox = Some(new_slug.clone());
                next_store.agents[a_idx].updated_at = now_rfc.clone();

                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: target_name,
                    detail: format!("Rename mailbox @{old_slug} → @{new_slug}"),
                    group: "other".to_owned(),
                    collapsible: false,
                    badges: Vec::new(),
                    diffs: vec![RosterFieldDiff {
                        field: "Mailbox".into(),
                        before: format!("@{old_slug}"),
                        after: format!("@{new_slug}"),
                    }],
                });
                resolved_ops.push(op.clone());
            }

            RosterProposalOp::AddMailboxAlias {
                agent_id,
                alias_slug,
            } => {
                if !is_strict_new_roster_slug(alias_slug) {
                    return Err(FeatureError::InvalidInput {
                        message: format!("invalid mailbox alias slug '{alias_slug}'"),
                    });
                }
                let real_id = resolve_agent_in_scope(agent_id, &temp_to_real_agent, false)?;
                if stored_agent_ids.contains(&real_id) {
                    touched_existing_agents.insert(real_id.clone());
                }
                r_agents.insert(real_id.clone());
                let a_idx = next_store
                    .agents
                    .iter()
                    .position(|a| a.agent_id == real_id)
                    .ok_or_else(uniform)?;
                if next_store.agents[a_idx].status == AgentStatus::Retired {
                    return Err(FeatureError::Conflict {
                        code: Some("AGENT_RETIRED".into()),
                        message: "cannot add mailbox alias on a retired agent".into(),
                    });
                }
                let Some(oi) = next_mailboxes
                    .iter()
                    .position(|m| m.owner_agent_id.as_deref() == Some(real_id.as_str()))
                else {
                    return Err(FeatureError::NotFound {
                        message: "agent does not own a recorded mailbox".into(),
                    });
                };
                if mail::check_dir_real_beneath(&env.mail_root, &format!("to-{alias_slug}")).is_err()
                {
                    return Err(FeatureError::Denied {
                        message: format!("to-{alias_slug}/ is not a safe directory"),
                    });
                }
                if slug_is_taken_in_projected(
                    alias_slug,
                    &next_store.agents,
                    &next_mailboxes,
                    None,
                    &BTreeSet::new(),
                ) {
                    return Err(FeatureError::Conflict {
                        code: Some("MAILBOX_TAKEN".into()),
                        message: format!("alias slug '{alias_slug}' is already in use"),
                    });
                }
                let primary_name = next_mailboxes[oi].name.clone();
                // Same verified non-private check as rename_mailbox.
                if !verified_recorded_slugs.contains(&primary_name)
                    && env.mailboxes.iter().any(|m| m.name == primary_name)
                {
                    return Err(uniform());
                }
                pin_mailbox(&primary_name, &env.mailboxes, &mut base_mailbox_snapshot);

                let target_name =
                    sanitize_single_line_data(&next_store.agents[a_idx].name, 64);
                let origin_folder = next_store.agents[a_idx]
                    .folder
                    .as_deref()
                    .map(canonical_folder_str)
                    .unwrap_or_default();
                next_mailboxes[oi].aliases.push(alias_slug.clone());
                next_mailboxes[oi]
                    .alias_since_ms
                    .insert(alias_slug.clone(), now_ms);
                if !origin_folder.is_empty() {
                    next_mailboxes[oi]
                        .alias_origin_folder
                        .insert(alias_slug.clone(), origin_folder);
                }
                dirs_to_ensure.push(format!("to-{alias_slug}"));

                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: target_name,
                    detail: format!("Add alias @{alias_slug} to @{primary_name}"),
                    group: "other".to_owned(),
                    collapsible: false,
                    badges: Vec::new(),
                    diffs: Vec::new(),
                });
                resolved_ops.push(op.clone());
            }

            RosterProposalOp::UnlinkMailboxAlias {
                agent_id,
                alias_slug,
            } => {
                if !is_strict_roster_slug(alias_slug) {
                    return Err(FeatureError::InvalidInput {
                        message: format!("invalid mailbox alias slug '{alias_slug}'"),
                    });
                }
                let real_id = resolve_agent_in_scope(agent_id, &temp_to_real_agent, false)?;
                if stored_agent_ids.contains(&real_id) {
                    touched_existing_agents.insert(real_id.clone());
                }
                r_agents.insert(real_id.clone());
                let a_idx = next_store
                    .agents
                    .iter()
                    .position(|a| a.agent_id == real_id)
                    .ok_or_else(uniform)?;
                let Some(oi) = next_mailboxes
                    .iter()
                    .position(|m| m.owner_agent_id.as_deref() == Some(real_id.as_str()))
                else {
                    return Err(uniform());
                };
                if !next_mailboxes[oi].aliases.iter().any(|a| a == alias_slug) {
                    return Err(uniform());
                }
                // Verify alias origin is not private.
                if next_mailboxes[oi]
                    .alias_origin_folder
                    .get(alias_slug)
                    .is_some_and(|f| env.folder_is_private(&priv_folders, f))
                {
                    return Err(uniform());
                }
                // Refuse if unread .md files or pending ledger/held items exist (uniform refusal at propose).
                if env.mailbox_has_pending_activity(alias_slug) {
                    return Err(if mode == SimMode::Propose {
                        uniform()
                    } else {
                        FeatureError::Conflict {
                            code: Some("ALIAS_PENDING".into()),
                            message: format!(
                                "cannot unlink alias '@{alias_slug}': unread or pending mail remains"
                            ),
                        }
                    });
                }

                let primary_name = next_mailboxes[oi].name.clone();
                // Same verified non-private check as rename_mailbox.
                if !verified_recorded_slugs.contains(&primary_name)
                    && env.mailboxes.iter().any(|m| m.name == primary_name)
                {
                    return Err(uniform());
                }
                pin_mailbox(&primary_name, &env.mailboxes, &mut base_mailbox_snapshot);
                next_mailboxes[oi].aliases.retain(|a| a != alias_slug);
                next_mailboxes[oi].alias_since_ms.remove(alias_slug);

                let target_name =
                    sanitize_single_line_data(&next_store.agents[a_idx].name, 64);
                next_store.retired_handles.push(RetiredHandleEntry {
                    handle: alias_slug.clone(),
                    retired_at: now_rfc.clone(),
                    retired_at_ms: now_ms,
                    previous_agent_id: real_id.clone(),
                    previous_agent_name: target_name.clone(),
                });

                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: target_name,
                    detail: format!("Unlink alias @{alias_slug} from @{primary_name}"),
                    group: "other".to_owned(),
                    collapsible: false,
                    badges: Vec::new(),
                    diffs: Vec::new(),
                });
                resolved_ops.push(op.clone());
            }

            RosterProposalOp::ArchiveMailboxCleanup { slug } => {
                if !is_strict_roster_slug(slug) {
                    return Err(FeatureError::InvalidInput {
                        message: format!("invalid mailbox slug '{slug}'"),
                    });
                }
                if !is_primary {
                    return Err(uniform());
                }
                // Strictly restricted to verified non-private recorded
                // archived/orphaned mailboxes (ZERO unrecorded on-disk `to-*` oracle!).
                if !verified_recorded_slugs.contains(slug) {
                    return Err(uniform());
                }
                let Some(mb_idx) = next_mailboxes.iter().position(|m| m.name == *slug) else {
                    return Err(uniform());
                };
                let mb = next_mailboxes[mb_idx].clone();

                // Refuse live/active-agent-bound mailboxes.
                let active_agent_bound = mb.owner_agent_id.as_deref().is_some_and(|oid| {
                    next_store
                        .agents
                        .iter()
                        .any(|a| a.agent_id == oid && a.status == AgentStatus::Active)
                });
                let live_session_bound = !mb.chat.is_empty()
                    && env
                        .sessions
                        .iter()
                        .any(|s| s.session_id.0.as_ref() == mb.chat.as_str() && s.archived_at.is_none());
                if active_agent_bound || live_session_bound {
                    return Err(if mode == SimMode::Propose {
                        uniform()
                    } else {
                        FeatureError::Conflict {
                            code: Some("MAILBOX_LIVE".into()),
                            message: format!(
                                "cannot archive mailbox '@{slug}': still bound to an active agent or live chat"
                            ),
                        }
                    });
                }
                // Refuse if any unread .md files or pending ledger/held items exist (uniform refusal at propose).
                if env.mailbox_has_pending_activity(slug) {
                    return Err(if mode == SimMode::Propose {
                        uniform()
                    } else {
                        FeatureError::Conflict {
                            code: Some("MAILBOX_NOT_EMPTY".into()),
                            message: format!(
                                "cannot archive mailbox '@{slug}': unread or pending mail remains"
                            ),
                        }
                    });
                }

                // Symlink-safe directory check (mail.rs strict openat2 RESOLVE_NO_SYMLINKS).
                let dir_name = format!("to-{slug}");
                let dir_exists = mail::check_dir_real_beneath(&env.mail_root, &dir_name)
                    .map_err(|_| FeatureError::Denied {
                        message: format!("to-{slug}/ is a symlink or invalid directory"),
                    })?;
                if dir_exists {
                    if mode == SimMode::Apply && !env.mail_writable {
                        return Err(FeatureError::Conflict {
                            code: Some("MAIL_READ_ONLY".into()),
                            message: "cannot move mailbox directory while PIONEER_CHAT_MAIL=off"
                                .into(),
                        });
                    }
                    // Verify archive/ is not a symlink if it already exists.
                    if mail::check_dir_real_beneath(&env.mail_root, "archive").is_err() {
                        return Err(FeatureError::Denied {
                            message: "mail archive/ destination is not a real directory".into(),
                        });
                    }
                    archive_seq += 1;
                    planned_moves.push(RosterDiskMove {
                        from_rel: dir_name,
                        to_rel: format!("archive/to-{slug}-{archive_stamp}_{archive_seq}"),
                        done: false,
                    });
                }

                pin_mailbox(slug, &env.mailboxes, &mut base_mailbox_snapshot);
                if let Some(ref oid) = mb.owner_agent_id {
                    if stored_agent_ids.contains(oid) {
                        touched_existing_agents.insert(oid.clone());
                    }
                    r_agents.insert(oid.clone());
                }
                next_mailboxes.remove(mb_idx);
                removed_mailbox_names.push(slug.clone());
                readme_ops.push(ReadmeOp::Remove { slug: slug.clone() });

                card_rows.push(RosterCardOpRow {
                    index: idx,
                    action_label: op.action_label().to_owned(),
                    target_label: format!("@{slug}"),
                    detail: format!("Archive recorded mailbox @{slug} to archive/"),
                    group: "high_risk".to_owned(),
                    collapsible: false,
                    badges: Vec::new(),
                    diffs: Vec::new(),
                });
                resolved_ops.push(op.clone());
            }
        }

        row_touched_agents.push(r_agents);
        row_touched_teams.push(r_teams);
    }

    // Post-batch invariant 1: Full combined graph acyclicity (uniform refusal if cycle involves a private agent).
    if let Err(e) = validate_hierarchy_acyclic(&next_store.agents, &[]) {
        if mode == SimMode::Propose {
            let non_priv_agents: Vec<AgentRecord> = next_store
                .agents
                .iter()
                .filter(|a| !priv_agent_ids.contains(&a.agent_id))
                .cloned()
                .collect();
            if validate_hierarchy_acyclic(&non_priv_agents, &[]).is_ok() {
                return Err(uniform());
            }
        }
        return Err(e);
    }

    // Post-batch invariant 2: No retired agent retains active direct reports at end of batch
    // (keep the block, return uniform refusal when the only blocking reports are private).
    let retired_ids: BTreeSet<&str> = next_store
        .agents
        .iter()
        .filter(|a| a.status == AgentStatus::Retired)
        .map(|a| a.agent_id.as_str())
        .collect();
    let mut blocked_by_public_report = false;
    let mut blocked_by_private_report = false;
    for a in &next_store.agents {
        if a.status == AgentStatus::Active {
            if let Some(pid) = a.reports_to.parent_agent_id() {
                if retired_ids.contains(pid) {
                    if priv_agent_ids.contains(&a.agent_id) {
                        blocked_by_private_report = true;
                    } else {
                        blocked_by_public_report = true;
                    }
                }
            }
        }
    }
    if blocked_by_public_report || blocked_by_private_report {
        if mode == SimMode::Propose && !blocked_by_public_report {
            return Err(uniform());
        }
        return Err(FeatureError::Conflict {
            code: Some("RETIRED_AGENT_HAS_REPORTS".into()),
            message: "cannot retire an agent that retains active direct reports at end of batch".into(),
        });
    }

    // Post-batch invariant 3: Result-based Review Gate diff.
    let before_gate_mbs = build_gate_mailbox_map(&env.store.agents, &env.mailboxes);
    let after_gate_mbs = build_gate_mailbox_map(&next_store.agents, &next_mailboxes);
    let gate_diff = compute_review_gate_diff(
        &env.store.agents,
        &env.store.teams,
        &before_gate_mbs,
        &next_store.agents,
        &next_store.teams,
        &after_gate_mbs,
    );
    if gate_diff.alters_review_gates {
        let touches_private_gate = !gate_diff.affected_team_ids.is_disjoint(&priv_team_ids)
            || !gate_diff.affected_agent_ids.is_disjoint(&priv_agent_ids);
        // Never let a proposal alter a Private Project's review gate, and never leak private
        // team/agent names back to the calling agent!
        if touches_private_gate {
            return Err(if mode == SimMode::Propose {
                uniform()
            } else {
                FeatureError::Denied {
                    message: "proposal affects a protected Private Project review gate and cannot be applied".into(),
                }
            });
        }
        for tid in &gate_diff.affected_team_ids {
            let allowed = env
                .store
                .teams
                .iter()
                .find(|t| t.team_id == *tid)
                .is_some_and(|t| t.allow_review_removal_proposals);
            if !allowed {
                return Err(if mode == SimMode::Propose {
                    // Fixed sentence without team or agent names to the calling agent;
                    // keep named reasons strictly for the Owner's approval card.
                    FeatureError::Denied {
                        message: "Cannot modify a protected review gate unless the Owner enables review-removal proposals on that team.".into(),
                    }
                } else {
                    FeatureError::Denied {
                        message: format!(
                            "proposal alters a protected review gate ({}); blocked unless Owner enables allow_review_removal_proposals",
                            gate_diff.reasons.join("; ")
                        ),
                    }
                });
            }
        }
        risk.alters_review_gates = true;
        // Mark every row touching any affected gate agent or team as high_risk & uncollapsible!
        for (i, row) in card_rows.iter_mut().enumerate() {
            let touches_gate = !row_touched_agents[i].is_disjoint(&gate_diff.affected_agent_ids)
                || !row_touched_teams[i].is_disjoint(&gate_diff.affected_team_ids);
            if touches_gate {
                if !row.badges.iter().any(|b| b == "ALTERS REVIEW GATE") {
                    row.badges.push("ALTERS REVIEW GATE".to_owned());
                }
                row.group = "high_risk".to_owned();
                row.collapsible = false;
            }
        }
    }

    // Expand ancestor chains for touched existing agents so any external reparenting invalidates digest.
    let mut expanded_agents = touched_existing_agents.clone();
    for id in &touched_existing_agents {
        let mut cursor = id.as_str();
        let mut seen = BTreeSet::new();
        while seen.insert(cursor) {
            if let Some(rec) = env.store.agents.iter().find(|a| a.agent_id == cursor) {
                expanded_agents.insert(rec.agent_id.clone());
                if let Some(pid) = rec.reports_to.parent_agent_id() {
                    cursor = pid;
                    continue;
                }
            }
            break;
        }
    }
    // Also pin all gate-affected teams & agents.
    for tid in &gate_diff.affected_team_ids {
        touched_existing_teams.insert(tid.clone());
    }
    for aid in &gate_diff.affected_agent_ids {
        expanded_agents.insert(aid.clone());
    }

    let mut base_revisions = BTreeMap::new();
    let mut base_edges = BTreeMap::new();
    for id in expanded_agents {
        if let Some(rec) = env.store.agents.iter().find(|a| a.agent_id == id) {
            base_revisions.insert(rec.agent_id.clone(), rec.instructions_revision);
            base_edges.insert(rec.agent_id.clone(), rec.reports_to.clone());
        }
    }
    let mut base_team_revisions = BTreeMap::new();
    for tid in touched_existing_teams {
        if let Some(t) = env.store.teams.iter().find(|t| t.team_id == tid) {
            base_team_revisions.insert(t.team_id.clone(), team_revision_hash(t));
        }
    }

    let foldable_place_count = card_rows.iter().filter(|r| r.collapsible).count();
    let card_view = RosterApprovalCardView {
        requester_name: sanitize_single_line_data(&requester.name, 64),
        requester_is_primary: is_primary,
        summary_untrusted: sanitize_single_line_data(summary, MAX_PROPOSAL_SUMMARY_CHARS),
        summary_badge: "Agent-drafted".to_owned(),
        risk,
        review_gate_warnings: gate_diff.reasons.clone(),
        warnings,
        rows: card_rows,
        foldable_place_count,
    };

    Ok(SimOutcome {
        resolved_ops,
        next_store,
        next_mailboxes,
        base_revisions,
        base_edges,
        base_team_revisions,
        base_mailbox_snapshot,
        alters_review_gates: gate_diff.alters_review_gates,
        review_gate_warnings: gate_diff.reasons,
        card_view,
        planned_moves,
        dirs_to_ensure,
        removed_mailbox_names,
        readme_ops,
        icon_syncs,
        created_agent_ids,
        created_team_ids,
    })
}

// ---------------------------------------------------------------------------
// MCP Handler: `propose_roster_edit`
// ---------------------------------------------------------------------------

/// MCP tool handler for `propose_roster_edit`.
///
/// Strictly enforces:
/// - Identical gate to `can_use_org_inventory` (`agent-teams-preview` ON, Privacy Mode OFF,
/// active non-archived non-private Registered Agent's live `team_mgmt_session_id`)
/// - `<= 40` ops, `<= 256 KiB`, `5` pending/agent, `12/hr` rate cap (counting validation refusals `)
/// - Unconditional Private Project exclusion with uniform refusal text
/// - `project-contained working folders, `result-based review-gate diff,
/// stored-graph subordinate scope, and session/chat invariants
/// - Extended SHA-256 digest pinning & 100% Gateway-computed `RosterApprovalCardView`
pub(crate) async fn handle_mcp_propose_roster_edit(
    state: &Arc<HostState>,
    sender_chat_id: &str,
    args: &Value,
) -> Result<(String, Value), String> {
    if !state.flag_on(wire::devflags::AGENT_TEAMS_PREVIEW) {
        return Err("propose_roster_edit requires agent-teams-preview to be enabled".into());
    }
    if state.any_live_window_safe_share() {
        return Err("propose_roster_edit is unavailable while Privacy Mode is active".into());
    }

    // Capture consistent snapshot for caller auth and Phase 1 validation.
    let sessions = state.sessions.read().await.clone();
    let projects = state.workspace.lock().unwrap().store.projects.clone();
    let (mailboxes, ledger, held) = {
        let r = state.mail.lock().unwrap();
        (r.mailboxes.clone(), r.ledger.clone(), r.held.clone())
    };
    let store_snap = load_roll_store(&state.state_dir)
        .map_err(|e| format!("failed to load agent roster: {e}"))?;

    let env = RosterEnv {
        sessions,
        projects,
        mailboxes,
        ledger,
        held,
        store: store_snap.clone(),
        mail_root: state.mail_cfg.folder.clone(),
        mail_writable: state.mail_folder_rw().is_some(),
    };
    let priv_proj_ids = env.private_project_ids();
    let priv_folders = env.private_project_folders();
    let priv_agent_ids = env.private_agent_ids(&priv_proj_ids, &priv_folders);
    let caller = env
        .resolve_active_team_mgmt_caller(sender_chat_id, &priv_agent_ids)?
        .clone();

    // Enforce & record hourly submission cap BEFORE payload/target validation so validation
    // refusals count toward the 12/hr cap.
    let now_ms = crate::now_ms();
    {
        let mut tracker = state.team_requests.lock().unwrap();
        tracker.check_and_record_hourly_attempt(&caller.agent_id, now_ms)?;
        tracker.check_can_submit_all(
            sender_chat_id,
            &caller.agent_id,
            &store_snap.proposals,
            &store_snap.hierarchy_proposals,
            &store_snap.roster_proposals,
            now_ms,
        )?;
    }

    let raw_ops: Vec<RosterProposalOp> = serde_json::from_value(args["ops"].clone())
        .map_err(|e| format!("invalid ops array for propose_roster_edit: {e}"))?;
    let clean_ops = sanitize_roster_ops(raw_ops);
    let summary = sanitize_single_line_data(
        args["summary"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Proposed Agent Roster update"),
        MAX_PROPOSAL_SUMMARY_CHARS,
    );
    validate_roster_proposal_bounds(&clean_ops, &summary).map_err(|e| e.to_string())?;

    let sim = simulate_roster_batch(
        state,
        &env,
        &caller.agent_id,
        &summary,
        &clean_ops,
        SimMode::Propose,
    )
    .map_err(|e| match e {
        FeatureError::Denied { message } if message == UNIFORM_REFUSAL_MSG => message,
        other => other.to_string(),
    })?;

    let digest = compute_roster_proposal_digest(
        &caller.agent_id,
        "team_management",
        &summary,
        &sim.resolved_ops,
        &sim.base_revisions,
        &sim.base_edges,
        &sim.base_team_revisions,
        &sim.base_mailbox_snapshot,
    );

    let created = update_roll_store(&state.state_dir, |store| {
        // Re-check session binding under lock so a rolled session loses authority immediately.
        let still_bound = store.agents.iter().any(|a| {
            a.agent_id == caller.agent_id
                && a.status == AgentStatus::Active
                && a.team_mgmt_session_id.as_deref() == Some(sender_chat_id)
        });
        if !still_bound {
            return Err(FeatureError::Denied {
                message: "this session was rolled and no longer holds proposal authority".into(),
            });
        }
        let proposal = RosterProposal {
            proposal_id: mint_roster_proposal_id(),
            requester_agent_id: caller.agent_id.clone(),
            requester_session_id: sender_chat_id.to_owned(),
            session_role: "team_management".to_owned(),
            summary: summary.clone(),
            ops: sim.resolved_ops.clone(),
            base_revisions: sim.base_revisions.clone(),
            base_edges: sim.base_edges.clone(),
            base_team_revisions: sim.base_team_revisions.clone(),
            base_mailbox_snapshot: sim.base_mailbox_snapshot.clone(),
            alters_review_gates: sim.alters_review_gates,
            review_gate_warnings: sim.review_gate_warnings.clone(),
            card_view: sim.card_view.clone(),
            digest: digest.clone(),
            status: ProposalStatus::Pending,
            created_at: crate::now_rfc3339(),
            decided_at: None,
            decided_by: None,
        };
        store.roster_proposals.push(proposal.clone());
        Ok(proposal)
    })
    .map_err(|e| e.to_string())?;

    state
        .team_requests
        .lock()
        .unwrap()
        .record_submitted(sender_chat_id, &created.proposal_id);
    state.roster_changed();

    Ok((
        format!(
            "Agent Roster proposal {} queued for Owner approval (digest {}, {} op(s)). No changes have been applied and 0 chats were started.",
            created.proposal_id,
            created.digest,
            created.ops.len()
        ),
        json!({
            "status": "pending_owner_approval",
            "proposal_id": created.proposal_id,
            "digest": created.digest,
            "session_role": created.session_role,
            "ops_count": created.ops.len(),
            "alters_review_gates": created.alters_review_gates,
        }),
    ))
}

// ---------------------------------------------------------------------------
// Owner RPC Handler: `roster_proposal_decide` (Two-Phase Atomic Apply + Journal)
// ---------------------------------------------------------------------------

/// `roster_proposal_decide` — Owner UI route to approve or decline a pending `RosterProposal`.
pub(crate) async fn handle_roster_proposal_decide(
    state: &Arc<HostState>,
    params: &Value,
) -> Result<Value, FeatureError> {
    decide_roster_proposal_inner(state, params, None).await
}

/// Internal implementation supporting an optional test-only post-move hook (for deterministic
/// mid-move unread-mail arrival rollback tests).
pub(crate) async fn decide_roster_proposal_inner(
    state: &Arc<HostState>,
    params: &Value,
    after_move_hook: Option<&(dyn Fn(&RosterDiskMove) + Send + Sync)>,
) -> Result<Value, FeatureError> {
    let proposal_id = params["proposal_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| FeatureError::InvalidInput {
            message: "proposal_id is required".into(),
        })?;
    let decision = params["decision"].as_str().unwrap_or("").trim();
    if decision != "approve" && decision != "decline" {
        return Err(FeatureError::InvalidInput {
            message: "decision must be 'approve' or 'decline'".into(),
        });
    }
    let expected_digest = params["expected_digest"].as_str().unwrap_or("").trim();

    // Capture async sessions & workspace projects BEFORE taking canonical sync locks.
    let sessions = state.sessions.read().await.clone();
    let projects = state.workspace.lock().unwrap().store.projects.clone();
    let mail_root = state.mail_cfg.folder.clone();
    let mail_writable = state.mail_folder_rw().is_some();

    // Canonical global lock order: mail_lock -> HostState.mail -> FEATURE_STORE_LOCK.
    // ZERO `.await` inside this block!
    let (decided_prop, created_agent_ids, created_team_ids, icon_syncs, mail_changed, post_commit_err) = {
        let _mail_gate = state.mail_lock.lock().await;
        let mut r = state.mail.lock().unwrap();
        let _fs_guard = crate::features::feature_store_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let store_path = crate::features::feature_store_path(&state.state_dir, feat_roll::FLAG);
        let map = crate::features::load_feature_map_unlocked(&store_path)?;
        let mut store: RollStore = match map.get(feat_roll::STORE_KEY) {
            None => RollStore::default(),
            Some(v) => serde_json::from_value(v.clone()).map_err(|e| FeatureError::Internal {
                message: format!("corrupt roll store: {e}"),
            })?,
        };

        let p_idx = store
            .roster_proposals
            .iter()
            .position(|p| p.proposal_id == proposal_id)
            .ok_or_else(|| FeatureError::NotFound {
                message: format!("proposal '{proposal_id}' not found"),
            })?;
        let prop = store.roster_proposals[p_idx].clone();
        if prop.status != ProposalStatus::Pending {
            return Err(FeatureError::Conflict {
                code: Some("PROPOSAL_ALREADY_DECIDED".into()),
                message: "proposal has already been decided".into(),
            });
        }

        let jpath = roster_journal_path(&state.state_dir);
        if decision == "decline" {
            // Refuse declining while an unresolved recovery journal exists for this proposal!
            if jpath.exists() {
                return Err(FeatureError::Conflict {
                    code: Some("JOURNAL_PENDING_RECOVERY".into()),
                    message: format!(
                        "cannot decline proposal while recovery journal ({}) is still pending; restart Pioneer or resolve the stranded journal first",
                        jpath.display()
                    ),
                });
            }
            store.roster_proposals[p_idx].status = ProposalStatus::Rejected;
            store.roster_proposals[p_idx].decided_at = Some(crate::now_rfc3339());
            store.roster_proposals[p_idx].decided_by = Some("owner".into());
            let decided = store.roster_proposals[p_idx].clone();
            persist_roll_store_unlocked(&state.state_dir, &store)?;
            (decided, Vec::new(), Vec::new(), Vec::new(), false, None)
        } else {
            // Refuse approving any new proposal while an unresolved recovery journal exists!
            if jpath.exists() {
                return Err(FeatureError::Conflict {
                    code: Some("JOURNAL_PENDING_RECOVERY".into()),
                    message: format!(
                        "a previous roster apply journal ({}) is still pending recovery; restart Pioneer or resolve the stranded journal before approving another proposal",
                        jpath.display()
                    ),
                });
            }

            // Phase 1: Pure in-memory + read-only verification (ZERO bytes written).
            let recomputed = compute_roster_proposal_digest(
                &prop.requester_agent_id,
                &prop.session_role,
                &prop.summary,
                &prop.ops,
                &prop.base_revisions,
                &prop.base_edges,
                &prop.base_team_revisions,
                &prop.base_mailbox_snapshot,
            );
            if expected_digest.is_empty()
                || expected_digest != prop.digest
                || expected_digest != recomputed
            {
                return Err(FeatureError::Conflict {
                    code: Some("STALE_PROPOSAL".into()),
                    message: "proposal digest does not match what you reviewed; refresh and re-review before approving".into(),
                });
            }

            // Re-verify base_revisions, base_edges, base_team_revisions, base_mailbox_snapshot.
            for (aid, &expected_rev) in &prop.base_revisions {
                let Some(rec) = store.agents.iter().find(|a| a.agent_id == *aid) else {
                    return Err(FeatureError::Conflict {
                        code: Some("STALE_PROPOSAL".into()),
                        message: format!("agent '{aid}' was removed since this proposal was drafted"),
                    });
                };
                if rec.instructions_revision != expected_rev {
                    return Err(FeatureError::Conflict {
                        code: Some("STALE_PROPOSAL".into()),
                        message: format!(
                            "agent '{}' changed since this proposal was drafted; refresh and re-review",
                            rec.name
                        ),
                    });
                }
            }
            for (aid, expected_edge) in &prop.base_edges {
                let Some(rec) = store.agents.iter().find(|a| a.agent_id == *aid) else {
                    return Err(FeatureError::Conflict {
                        code: Some("STALE_PROPOSAL".into()),
                        message: format!("agent '{aid}' was removed since this proposal was drafted"),
                    });
                };
                if rec.reports_to != *expected_edge {
                    return Err(FeatureError::Conflict {
                        code: Some("STALE_PROPOSAL".into()),
                        message: format!(
                            "reporting edge for '{}' changed since this proposal was drafted",
                            rec.name
                        ),
                    });
                }
            }
            for (tid, expected_hash) in &prop.base_team_revisions {
                let Some(team) = store.teams.iter().find(|t| t.team_id == *tid) else {
                    return Err(FeatureError::Conflict {
                        code: Some("STALE_PROPOSAL".into()),
                        message: format!("team '{tid}' was removed since this proposal was drafted"),
                    });
                };
                if team_revision_hash(team) != *expected_hash {
                    return Err(FeatureError::Conflict {
                        code: Some("STALE_PROPOSAL".into()),
                        message: format!(
                            "team '{}' changed since this proposal was drafted",
                            team.name
                        ),
                    });
                }
            }
            for (slug, expected_pin) in &prop.base_mailbox_snapshot {
                let Some(mb) = r.mailboxes.iter().find(|m| m.name == *slug) else {
                    return Err(FeatureError::Conflict {
                        code: Some("STALE_PROPOSAL".into()),
                        message: format!(
                            "mailbox '@{slug}' changed or was removed since this proposal was drafted"
                        ),
                    });
                };
                if snapshot_pin_for(mb) != *expected_pin {
                    return Err(FeatureError::Conflict {
                        code: Some("STALE_PROPOSAL".into()),
                        message: format!(
                            "mailbox '@{slug}' changed since this proposal was drafted"
                        ),
                    });
                }
            }

            let env = RosterEnv {
                sessions,
                projects,
                mailboxes: r.mailboxes.clone(),
                ledger: r.ledger.clone(),
                held: r.held.clone(),
                store: store.clone(),
                mail_root: mail_root.clone(),
                mail_writable,
            };
            let mut sim = simulate_roster_batch(
                state,
                &env,
                &prop.requester_agent_id,
                &prop.summary,
                &prop.ops,
                SimMode::Apply,
            )?;

            // Verify recomputed review-gate flag, warnings, and risk summary match what the Owner reviewed.
            if sim.alters_review_gates != prop.alters_review_gates
                || sim.review_gate_warnings != prop.review_gate_warnings
                || sim.card_view.risk != prop.card_view.risk
            {
                return Err(FeatureError::Conflict {
                    code: Some("STALE_PROPOSAL".into()),
                    message: "proposal impact or review-gate warnings changed since you reviewed it; refresh and re-review before approving".into(),
                });
            }

            let now = crate::now_rfc3339();
            sim.next_store.roster_proposals[p_idx].status = ProposalStatus::Approved;
            sim.next_store.roster_proposals[p_idx].decided_at = Some(now);
            sim.next_store.roster_proposals[p_idx].decided_by = Some("owner".into());
            let decided = sim.next_store.roster_proposals[p_idx].clone();

            // Phase 2: Journaled disk moves & multi-file commit.
            let mbs_changed = r.mailboxes != sim.next_mailboxes
                || !sim.removed_mailbox_names.is_empty()
                || !sim.dirs_to_ensure.is_empty()
                || !sim.readme_ops.is_empty();
            let has_moves = !sim.planned_moves.is_empty();
            // Write the journal whenever ANYTHING beyond the roll store changes.
            let needs_journal = has_moves || mbs_changed;

            // Hoisted rollback helpers so both move-phase errors AND a failed RollStore
            // commit cleanly undo completed moves and remove (or preserve on failure) the journal!
            let undo_moves = |completed: &[RosterDiskMove]| -> Result<(), Vec<(String, String)>> {
                let mut stranded = Vec::new();
                for mv in completed.iter().rev() {
                    match parse_and_validate_journal_move(mv) {
                        Ok((_slug, from_dir, dest_name)) => {
                            if let Err(e) = mail::restore_dir_from_archive_beneath(
                                &mail_root,
                                &dest_name,
                                &from_dir,
                            ) {
                                stranded.push((mv.to_rel.clone(), e.to_string()));
                            }
                        }
                        Err(e) => {
                            stranded.push((mv.to_rel.clone(), e));
                        }
                    }
                }
                if stranded.is_empty() {
                    Ok(())
                } else {
                    Err(stranded)
                }
            };

            let handle_rollback_failure =
                |context: String,
                 code: Option<String>,
                 completed: &[RosterDiskMove],
                 jpath: &Path|
                 -> FeatureError {
                    match undo_moves(completed) {
                        Ok(()) => {
                            if let Err(rm_err) = std::fs::remove_file(jpath)
                                && rm_err.kind() != std::io::ErrorKind::NotFound
                            {
                                return FeatureError::Internal {
                                    message: format!(
                                        "{context}; moves rolled back, but removing recovery journal ({}) failed ({rm_err})",
                                        jpath.display()
                                    ),
                                };
                            }
                            match code {
                                Some(c) => FeatureError::Conflict {
                                    code: Some(c),
                                    message: format!(
                                        "{context}; all disk moves were rolled back and no changes were committed"
                                    ),
                                },
                                None => FeatureError::Internal {
                                    message: format!(
                                        "{context}; rolled back all moves cleanly"
                                    ),
                                },
                            }
                        }
                        Err(stranded) => {
                            // Keep the journal on disk and explicitly name the stranded folder(s)!
                            let desc: Vec<String> = stranded
                                .iter()
                                .map(|(folder, err)| format!("{folder}/ ({err})"))
                                .collect();
                            FeatureError::Internal {
                                message: format!(
                                    "{context}; rollback could not restore stranded folder(s): {}. Recovery journal ({}) was preserved on disk so startup reconciliation or the Owner can finish restoring it.",
                                    desc.join(", "),
                                    jpath.display()
                                ),
                            }
                        }
                    }
                };

            let mut completed_moves_for_rollback: Vec<RosterDiskMove> = Vec::new();
            if needs_journal {
                let mut journal = RosterApplyJournal {
                    version: 1,
                    proposal_id: prop.proposal_id.clone(),
                    moves: sim.planned_moves.clone(),
                    all_moves_done: !has_moves,
                    target_roll_store: sim.next_store.clone(),
                    target_mailboxes: sim.next_mailboxes.clone(),
                    removed_mailbox_names: sim.removed_mailbox_names.clone(),
                    dirs_to_ensure: sim.dirs_to_ensure.clone(),
                    readme_ops: sim.readme_ops.clone(),
                };
                // Persist journal atomically BEFORE touching any disk directory or store!
                write_journal_atomic(&jpath, &journal)?;

                if has_moves {
                    for i in 0..journal.moves.len() {
                        let (slug, from_dir, dest_name) =
                            parse_and_validate_journal_move(&journal.moves[i]).map_err(|e| {
                                FeatureError::Internal {
                                    message: format!("invalid planned move: {e}"),
                                }
                            })?;
                        if let Err(e) =
                            mail::move_dir_to_archive_beneath(&mail_root, &from_dir, &dest_name)
                        {
                            return Err(handle_rollback_failure(
                                format!("failed to move {from_dir}/ to archive/ ({e})"),
                                None,
                                &journal.moves[..i],
                                &jpath,
                            ));
                        }
                        if let Some(hook) = after_move_hook {
                            hook(&journal.moves[i]);
                        }
                        // Immediately re-check the moved directory for any unread `.md` file
                        // that arrived mid-move! If found, undo ALL moves and abort cleanly (or preserve
                        // journal + name stranded folder if restore fails).
                        let moved_rel = format!("archive/{dest_name}");
                        let arrived = mail::count_unread_md_beneath(&mail_root, &moved_rel);
                        if arrived > 0 {
                            return Err(handle_rollback_failure(
                                format!("New unread mail arrived in to-{slug}/ during archive move"),
                                Some("MID_MOVE_MAIL_ARRIVED".into()),
                                &journal.moves[..=i],
                                &jpath,
                            ));
                        }
                        journal.moves[i].done = true;
                        // On journal write failure after a move, undo in place!
                        if let Err(e) = write_journal_atomic(&jpath, &journal) {
                            return Err(handle_rollback_failure(
                                format!("failed to update recovery journal after moving {from_dir}/ ({e})"),
                                None,
                                &journal.moves[..=i],
                                &jpath,
                            ));
                        }
                    }

                    // Mark all_moves_done = true BEFORE committing stores; undo in place on failure!
                    journal.all_moves_done = true;
                    if let Err(e) = write_journal_atomic(&jpath, &journal) {
                        return Err(handle_rollback_failure(
                            format!("failed to finalize recovery journal before commit ({e})"),
                            None,
                            &journal.moves,
                            &jpath,
                        ));
                    }
                    completed_moves_for_rollback = journal.moves;
                }
            }

            // Commit RollStore atomically; if it fails, undo any completed moves and remove
            // the journal so a restart does not apply an errored proposal!
            if let Err(store_err) = persist_roll_store_unlocked(&state.state_dir, &sim.next_store) {
                if needs_journal {
                    return Err(handle_rollback_failure(
                        format!("failed to commit RollStore ({store_err})"),
                        None,
                        &completed_moves_for_rollback,
                        &jpath,
                    ));
                }
                return Err(store_err);
            }

            // Commit mailbox records & in-memory HostState.mail.
            r.mailboxes = sim.next_mailboxes.clone();
            for old_name in &sim.removed_mailbox_names {
                if !r.mailboxes.iter().any(|m| m.name == *old_name) {
                    r.remove_mailbox_file(old_name);
                }
            }
            for mb in &r.mailboxes {
                r.save_mailbox(mb);
            }
            let mut post_commit_issues: Vec<String> = Vec::new();
            if mail_writable {
                for dir in &sim.dirs_to_ensure {
                    // Report failed mailbox folder creation instead of dropping the error.
                    if let Err(e) = mail::ensure_dir_beneath_root(&mail_root, dir) {
                        post_commit_issues.push(format!(
                            "creating mailbox folder {dir}/ failed ({e})"
                        ));
                    }
                }
                for rop in &sim.readme_ops {
                    match rop {
                        ReadmeOp::Add { slug, display } => {
                            mail::readme_add(&mail_root, slug, display);
                        }
                        ReadmeOp::Rename { old, new, display } => {
                            mail::readme_rename(&mail_root, old, new, display);
                        }
                        ReadmeOp::Remove { slug } => {
                            mail::readme_remove(&mail_root, slug);
                        }
                    }
                }
            }

            // Remove journal ONLY AFTER RollStore, every mailbox record file,
            // directories, and README.md are written; record any removal error so post-lock sync
            // still runs before surfacing the error to the Owner!
            if needs_journal {
                if let Err(e) = std::fs::remove_file(&jpath)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    post_commit_issues.push(format!(
                        "removing completed recovery journal ({}) failed ({e}); restart Pioneer or remove that file before approving another proposal",
                        jpath.display()
                    ));
                }
            }

            let post_commit_err = if post_commit_issues.is_empty() {
                None
            } else {
                Some(format!(
                    "Proposal was applied, with post-commit error(s): {}",
                    post_commit_issues.join("; ")
                ))
            };

            (
                decided,
                sim.created_agent_ids,
                sim.created_team_ids,
                sim.icon_syncs,
                mbs_changed,
                post_commit_err,
            )
        }
    };

    // Post-lock async/broadcast work AFTER dropping mail_lock, HostState.mail, and FEATURE_STORE_LOCK
    // (always runs even if journal removal or dir creation reported a post-commit error).
    for (sid, icon_opt) in icon_syncs {
        let wire_ic = icon_opt
            .as_ref()
            .map(crate::features::unified_identity::to_wire_icon);
        state
            .sync_session_entry_icon(
                &agent_client_protocol_schema::v1::SessionId::new(sid),
                wire_ic,
            )
            .await;
    }
    if mail_changed {
        state.mail_changed();
    }
    state.roster_changed();

    {
        let mut tracker = state.team_requests.lock().unwrap();
        if decision == "approve" {
            tracker.record_approval(&decided_prop.requester_agent_id);
        } else {
            tracker.record_refusal(&decided_prop.requester_agent_id, crate::now_ms());
        }
    }

    if let Some(msg) = post_commit_err {
        return Err(FeatureError::Internal { message: msg });
    }

    Ok(json!({
        "proposal": decided_prop,
        "created_agent_ids": created_agent_ids,
        "created_team_ids": created_team_ids,
    }))
}
