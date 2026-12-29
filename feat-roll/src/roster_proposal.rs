//! Unified Agent Roster Proposal domain model, extended digest pinning, result-based
//! Review Gate diff, and Gateway-computed Approval Card view model.
//!
//! Strictly additive over `RollStore` (`#[serde(default)]`) and depends only on `std`,
//! `serde`, `serde_json`, and `feature_slots`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use feature_slots::FeatureError;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::crypto::{mint_prefixed_id, sha256_hex};
use crate::hierarchy::{
    MAX_PROPOSAL_SUMMARY_CHARS, ReportsTo, sanitize_multiline_prose,
};
use crate::teams::{
    ConsultantLink, MAX_LINK_NOTE_CHARS, MAX_OWNS_SUMMARY_CHARS, MAX_TEAM_DESC_CHARS,
    MAX_TEAM_NAME_CHARS, ProposalStatus, TeamRecord, sanitize_single_line_data,
};
use crate::{
    AgentRecord, MAX_MISSION_CHARS, MAX_NAME_CHARS, MAX_ROLE_CHARS, MAX_RULES_CHARS,
};

/// Maximum operations allowed in one unified Agent Roster proposal batch.
pub const MAX_ROSTER_PROPOSAL_OPS: usize = 40;

/// Maximum serialized byte size of a single unified Agent Roster proposal payload (`256 KiB`).
pub const MAX_ROSTER_PROPOSAL_BYTES: usize = 256 * 1024;

/// Uniform refusal text returned across private, missing, unresolvable, and out-of-scope targets
/// so propose-time errors never act as an existence/privacy oracle.
pub const UNIFORM_REFUSAL_MSG: &str = "target is unavailable or outside your scope";

/// Generate a unique `rprop_<ulid>` identifier for a unified Agent Roster proposal.
pub fn mint_roster_proposal_id() -> String {
    mint_prefixed_id("rprop")
}

/// Reserved names that are NEVER valid mailbox slugs in Agent Roster proposals.
const RESERVED_SLUGS: &[&str] = &["done", "archive", "tmp"];

/// Additional reserved system names rejected when claiming brand-new mailbox handles or aliases.
const RESERVED_NEW_SLUGS: &[&str] = &[
    "done",
    "archive",
    "archived",
    "tmp",
    "mailboxes",
    "roster",
    "all",
    "system",
    "none",
];

/// Strict mailbox slug grammar: `1..=40` chars, lowercase ASCII letters/digits/`-`, no leading
/// or trailing `-`, and never `done`, `archive`, `tmp`, `.`, or `..`.
pub fn is_strict_roster_slug(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 40
        && !raw.starts_with('-')
        && !raw.ends_with('-')
        && !RESERVED_SLUGS.contains(&raw)
        && raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Stricter slug check for claiming a brand-new mailbox handle or alias.
pub fn is_strict_new_roster_slug(raw: &str) -> bool {
    is_strict_roster_slug(raw)
        && !RESERVED_NEW_SLUGS.contains(&raw)
        && !raw.starts_with("to-")
}

/// Icon specification permitted in `propose_roster_edit` (`agent` default or a single Unicode
/// emoji grapheme; raw image bytes/paths are strictly Owner UI only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RosterIconSpec {
    Agent,
    Emoji { value: String },
}

/// One atomic operation inside a unified `propose_roster_edit` batch (all 6 Agent Roster domains).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RosterProposalOp {
    PlaceAgent {
        agent_id: String,
        new_parent: ReportsTo,
    },
    ConvertChatToAgent {
        temp_id: String,
        chat_id: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        #[serde(default)]
        core_mission: String,
        #[serde(default)]
        standing_rules: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owns_summary: Option<String>,
        parent: ReportsTo,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mailbox: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<RosterIconSpec>,
    },
    CreateAgent {
        temp_id: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        #[serde(default)]
        core_mission: String,
        #[serde(default)]
        standing_rules: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owns_summary: Option<String>,
        parent: ReportsTo,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        working_folder: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mailbox: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<RosterIconSpec>,
    },
    UpdateAgent {
        agent_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        core_mission: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        standing_rules: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owns_summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        working_folder: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reports_to: Option<ReportsTo>,
    },
    SetAgentIcon {
        agent_id: String,
        icon: RosterIconSpec,
    },
    AttachExistingSession {
        agent_id: String,
        chat_id: String,
    },
    RetireAgent {
        agent_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    RestoreAgent {
        agent_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        new_parent: Option<ReportsTo>,
    },
    CreateTeam {
        temp_id: String,
        project_id: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        supervisor_agent_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_agent_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delegate_agent_ids: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        strict_comms: Option<bool>,
    },
    UpdateTeam {
        team_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        supervisor_agent_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_agent_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delegate_agent_ids: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        strict_comms: Option<bool>,
    },
    DeleteTeam {
        team_id: String,
    },
    AddConsultantLink {
        team_id: String,
        target_kind: String,
        target_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chip_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        is_review_gate: Option<bool>,
    },
    RemoveConsultantLink {
        team_id: String,
        link_id: String,
    },
    AssignMailbox {
        agent_id: String,
        slug: String,
    },
    MergeMailboxes {
        target_agent_id: String,
        canonical_slug: String,
        source_slugs: Vec<String>,
    },
    RenameMailbox {
        agent_id: String,
        new_slug: String,
    },
    AddMailboxAlias {
        agent_id: String,
        alias_slug: String,
    },
    UnlinkMailboxAlias {
        agent_id: String,
        alias_slug: String,
    },
    ArchiveMailboxCleanup {
        slug: String,
    },
}

impl RosterProposalOp {
    /// Human-readable UI action label (strictly zero `snake_case` op names).
    pub fn action_label(&self) -> &'static str {
        match self {
            Self::PlaceAgent { .. } => "Place agent",
            Self::ConvertChatToAgent { .. } => "Convert chat",
            Self::CreateAgent { .. } => "Create agent",
            Self::UpdateAgent { .. } => "Edit agent",
            Self::SetAgentIcon { .. } => "Set icon",
            Self::AttachExistingSession { .. } => "Attach chat",
            Self::RetireAgent { .. } => "Retire agent",
            Self::RestoreAgent { .. } => "Restore agent",
            Self::CreateTeam { .. } => "Create team",
            Self::UpdateTeam { .. } => "Update team",
            Self::DeleteTeam { .. } => "Delete team",
            Self::AddConsultantLink { is_review_gate, .. } => {
                if *is_review_gate == Some(true) {
                    "Add review gate"
                } else {
                    "Add consultant link"
                }
            }
            Self::RemoveConsultantLink { .. } => "Remove consultant link",
            Self::AssignMailbox { .. } => "Assign mailbox",
            Self::MergeMailboxes { .. } => "Merge mailboxes",
            Self::RenameMailbox { .. } => "Rename mailbox",
            Self::AddMailboxAlias { .. } => "Add mailbox alias",
            Self::UnlinkMailboxAlias { .. } => "Unlink mailbox alias",
            Self::ArchiveMailboxCleanup { .. } => "Archive mailbox",
        }
    }

    /// True if this operation is irreversible / permanent.
    pub fn is_permanent(&self) -> bool {
        matches!(self, Self::DeleteTeam { .. } | Self::MergeMailboxes { .. })
    }
}

/// Pinned mailbox state captured at propose time and re-verified at apply time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailboxSnapshotPin {
    pub primary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_chat_id: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
}

/// Deterministic content hash of a `TeamRecord` for `base_team_revisions` pinning.
pub fn team_revision_hash(team: &TeamRecord) -> String {
    let encoded = serde_json::to_vec(team).unwrap_or_default();
    sha256_hex(&encoded)
}

/// Compute a deterministic SHA-256 hex digest pinning requester, session role, summary,
/// normalized ops, `base_revisions`, `base_edges`, `base_team_revisions`, and `base_mailbox_snapshot`.
#[allow(clippy::too_many_arguments)]
pub fn compute_roster_proposal_digest(
    requester_agent_id: &str,
    session_role: &str,
    summary: &str,
    ops: &[RosterProposalOp],
    base_revisions: &BTreeMap<String, u64>,
    base_edges: &BTreeMap<String, ReportsTo>,
    base_team_revisions: &BTreeMap<String, String>,
    base_mailbox_snapshot: &BTreeMap<String, MailboxSnapshotPin>,
) -> String {
    let payload = json!({
        "v": 2,
        "requester_agent_id": requester_agent_id,
        "session_role": session_role,
        "summary": summary,
        "ops": ops,
        "base_revisions": base_revisions,
        "base_edges": base_edges,
        "base_team_revisions": base_team_revisions,
        "base_mailbox_snapshot": base_mailbox_snapshot,
    });
    sha256_hex(payload.to_string().as_bytes())
}

/// Structured before→after diff entry for Gateway-computed Approval Card rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RosterFieldDiff {
    pub field: String,
    pub before: String,
    pub after: String,
}

/// One Gateway-computed operation row inside the Grouped Owner Approval Card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RosterCardOpRow {
    pub index: usize,
    /// Human-readable action label (never snake_case).
    pub action_label: String,
    /// Sanitized human-readable target name or mailbox slug.
    pub target_label: String,
    /// Gateway-computed plain-English description of the exact change.
    pub detail: String,
    /// Grouping bucket: `"high_risk" | "place" | "convert" | "other"`.
    pub group: String,
    /// `true` ONLY for pure structural `place_agent` rows with zero risk badges; `false` for all
    /// instruction/folder/harness/model/session/lifecycle/team-delete/mailbox/strict-comms/gate ops.
    pub collapsible: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub badges: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diffs: Vec<RosterFieldDiff>,
}

/// Gateway-computed top-bar risk pill counters.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RosterCardRiskSummary {
    pub total_ops: usize,
    pub adopts_unplaced_count: usize,
    pub converts_live_chats_count: usize,
    pub permanent_ops_count: usize,
    pub wider_folder_count: usize,
    pub cross_project_count: usize,
    pub strict_comms_off_count: usize,
    pub alters_review_gates: bool,
    pub chats_started: usize,
    pub private_projects_touched: usize,
}

/// 100% Gateway-computed Grouped Owner Approval Card view model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RosterApprovalCardView {
    pub requester_name: String,
    pub requester_is_primary: bool,
    pub summary_untrusted: String,
    pub summary_badge: String,
    pub risk: RosterCardRiskSummary,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_gate_warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub rows: Vec<RosterCardOpRow>,
    pub foldable_place_count: usize,
}

/// Digest-pinned unified Agent Roster proposal awaiting Owner approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RosterProposal {
    pub proposal_id: String,
    pub requester_agent_id: String,
    pub requester_session_id: String,
    pub session_role: String,
    #[serde(default)]
    pub summary: String,
    pub ops: Vec<RosterProposalOp>,
    #[serde(default)]
    pub base_revisions: BTreeMap<String, u64>,
    #[serde(default)]
    pub base_edges: BTreeMap<String, ReportsTo>,
    #[serde(default)]
    pub base_team_revisions: BTreeMap<String, String>,
    #[serde(default)]
    pub base_mailbox_snapshot: BTreeMap<String, MailboxSnapshotPin>,
    #[serde(default)]
    pub alters_review_gates: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_gate_warnings: Vec<String>,
    pub card_view: RosterApprovalCardView,
    pub digest: String,
    #[serde(default)]
    pub status: ProposalStatus,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
}

/// Enforce batch op cap (`<= 40`) and serialized payload cap (`<= 256 KiB`).
pub fn validate_roster_proposal_bounds(
    ops: &[RosterProposalOp],
    summary: &str,
) -> Result<(), FeatureError> {
    if ops.is_empty() {
        return Err(FeatureError::InvalidInput {
            message: "proposal must include at least one operation".into(),
        });
    }
    if ops.len() > MAX_ROSTER_PROPOSAL_OPS {
        return Err(FeatureError::InvalidInput {
            message: format!(
                "proposal exceeds maximum of {MAX_ROSTER_PROPOSAL_OPS} operations"
            ),
        });
    }
    let bytes = serde_json::to_vec(&json!({ "summary": summary, "ops": ops }))
        .map(|v| v.len())
        .unwrap_or(usize::MAX);
    if bytes > MAX_ROSTER_PROPOSAL_BYTES {
        return Err(FeatureError::PayloadTooLarge {
            message: format!(
                "proposal payload ({bytes} bytes) exceeds maximum of {MAX_ROSTER_PROPOSAL_BYTES} bytes"
            ),
        });
    }
    Ok(())
}

/// Sanitize all untrusted user/agent text fields in a batch of `RosterProposalOp`s.
pub fn sanitize_roster_ops(ops: Vec<RosterProposalOp>) -> Vec<RosterProposalOp> {
    let clean_opt_single = |v: Option<String>, max: usize| -> Option<String> {
        v.map(|s| sanitize_single_line_data(&s, max))
            .filter(|s| !s.is_empty())
    };
    let clean_opt_trim = |v: Option<String>| -> Option<String> {
        v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    };
    let clean_icon = |ic: RosterIconSpec| -> RosterIconSpec {
        match ic {
            RosterIconSpec::Agent => RosterIconSpec::Agent,
            RosterIconSpec::Emoji { value } => RosterIconSpec::Emoji {
                value: value.trim().to_owned(),
            },
        }
    };
    ops.into_iter()
        .map(|op| match op {
            RosterProposalOp::PlaceAgent {
                agent_id,
                new_parent,
            } => RosterProposalOp::PlaceAgent {
                agent_id: agent_id.trim().to_owned(),
                new_parent,
            },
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
            } => RosterProposalOp::ConvertChatToAgent {
                temp_id: sanitize_single_line_data(&temp_id, 64),
                chat_id: chat_id.trim().to_owned(),
                name: sanitize_single_line_data(&name, MAX_NAME_CHARS),
                role: clean_opt_single(role, MAX_ROLE_CHARS),
                core_mission: sanitize_multiline_prose(&core_mission, MAX_MISSION_CHARS),
                standing_rules: sanitize_multiline_prose(&standing_rules, MAX_RULES_CHARS),
                owns_summary: clean_opt_single(owns_summary, MAX_OWNS_SUMMARY_CHARS),
                parent,
                harness: clean_opt_trim(harness),
                model: clean_opt_single(model, 80),
                mailbox: clean_opt_trim(mailbox),
                icon: icon.map(clean_icon),
            },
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
            } => RosterProposalOp::CreateAgent {
                temp_id: sanitize_single_line_data(&temp_id, 64),
                name: sanitize_single_line_data(&name, MAX_NAME_CHARS),
                role: clean_opt_single(role, MAX_ROLE_CHARS),
                core_mission: sanitize_multiline_prose(&core_mission, MAX_MISSION_CHARS),
                standing_rules: sanitize_multiline_prose(&standing_rules, MAX_RULES_CHARS),
                owns_summary: clean_opt_single(owns_summary, MAX_OWNS_SUMMARY_CHARS),
                parent,
                working_folder: clean_opt_trim(working_folder),
                harness: clean_opt_trim(harness),
                model: clean_opt_single(model, 80),
                mailbox: clean_opt_trim(mailbox),
                icon: icon.map(clean_icon),
            },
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
            } => RosterProposalOp::UpdateAgent {
                agent_id: agent_id.trim().to_owned(),
                name: name.map(|n| sanitize_single_line_data(&n, MAX_NAME_CHARS)),
                role: role.map(|r| sanitize_single_line_data(&r, MAX_ROLE_CHARS)),
                core_mission: core_mission
                    .map(|m| sanitize_multiline_prose(&m, MAX_MISSION_CHARS)),
                standing_rules: standing_rules
                    .map(|r| sanitize_multiline_prose(&r, MAX_RULES_CHARS)),
                owns_summary: owns_summary
                    .map(|o| sanitize_single_line_data(&o, MAX_OWNS_SUMMARY_CHARS)),
                working_folder: clean_opt_trim(working_folder),
                harness: clean_opt_trim(harness),
                model: model.map(|m| sanitize_single_line_data(&m, 80)),
                reports_to,
            },
            RosterProposalOp::SetAgentIcon { agent_id, icon } => RosterProposalOp::SetAgentIcon {
                agent_id: agent_id.trim().to_owned(),
                icon: clean_icon(icon),
            },
            RosterProposalOp::AttachExistingSession { agent_id, chat_id } => {
                RosterProposalOp::AttachExistingSession {
                    agent_id: agent_id.trim().to_owned(),
                    chat_id: chat_id.trim().to_owned(),
                }
            }
            RosterProposalOp::RetireAgent { agent_id, reason } => RosterProposalOp::RetireAgent {
                agent_id: agent_id.trim().to_owned(),
                reason: clean_opt_single(reason, MAX_PROPOSAL_SUMMARY_CHARS),
            },
            RosterProposalOp::RestoreAgent {
                agent_id,
                new_parent,
            } => RosterProposalOp::RestoreAgent {
                agent_id: agent_id.trim().to_owned(),
                new_parent,
            },
            RosterProposalOp::CreateTeam {
                temp_id,
                project_id,
                name,
                description,
                supervisor_agent_id,
                parent_agent_id,
                delegate_agent_ids,
                strict_comms,
            } => RosterProposalOp::CreateTeam {
                temp_id: sanitize_single_line_data(&temp_id, 64),
                project_id: project_id.trim().to_owned(),
                name: sanitize_single_line_data(&name, MAX_TEAM_NAME_CHARS),
                description: clean_opt_single(description, MAX_TEAM_DESC_CHARS),
                supervisor_agent_id: clean_opt_trim(supervisor_agent_id),
                parent_agent_id: clean_opt_trim(parent_agent_id),
                delegate_agent_ids: delegate_agent_ids.map(|ids| {
                    ids.into_iter()
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect()
                }),
                strict_comms,
            },
            RosterProposalOp::UpdateTeam {
                team_id,
                name,
                description,
                supervisor_agent_id,
                parent_agent_id,
                delegate_agent_ids,
                strict_comms,
            } => RosterProposalOp::UpdateTeam {
                team_id: team_id.trim().to_owned(),
                name: clean_opt_single(name, MAX_TEAM_NAME_CHARS),
                description: description
                    .map(|d| sanitize_single_line_data(&d, MAX_TEAM_DESC_CHARS)),
                supervisor_agent_id: supervisor_agent_id.map(|s| s.trim().to_owned()),
                parent_agent_id: parent_agent_id.map(|s| s.trim().to_owned()),
                delegate_agent_ids: delegate_agent_ids.map(|ids| {
                    ids.into_iter()
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect()
                }),
                strict_comms,
            },
            RosterProposalOp::DeleteTeam { team_id } => RosterProposalOp::DeleteTeam {
                team_id: team_id.trim().to_owned(),
            },
            RosterProposalOp::AddConsultantLink {
                team_id,
                target_kind,
                target_id,
                note,
                chip_code,
                is_review_gate,
            } => RosterProposalOp::AddConsultantLink {
                team_id: team_id.trim().to_owned(),
                target_kind: target_kind.trim().to_ascii_lowercase(),
                target_id: target_id.trim().to_owned(),
                note: clean_opt_single(note, MAX_LINK_NOTE_CHARS),
                chip_code: clean_opt_trim(chip_code),
                is_review_gate,
            },
            RosterProposalOp::RemoveConsultantLink { team_id, link_id } => {
                RosterProposalOp::RemoveConsultantLink {
                    team_id: team_id.trim().to_owned(),
                    link_id: link_id.trim().to_owned(),
                }
            }
            RosterProposalOp::AssignMailbox { agent_id, slug } => RosterProposalOp::AssignMailbox {
                agent_id: agent_id.trim().to_owned(),
                slug: slug.trim().to_owned(),
            },
            RosterProposalOp::MergeMailboxes {
                target_agent_id,
                canonical_slug,
                source_slugs,
            } => RosterProposalOp::MergeMailboxes {
                target_agent_id: target_agent_id.trim().to_owned(),
                canonical_slug: canonical_slug.trim().to_owned(),
                source_slugs: source_slugs
                    .into_iter()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect(),
            },
            RosterProposalOp::RenameMailbox { agent_id, new_slug } => {
                RosterProposalOp::RenameMailbox {
                    agent_id: agent_id.trim().to_owned(),
                    new_slug: new_slug.trim().to_owned(),
                }
            }
            RosterProposalOp::AddMailboxAlias {
                agent_id,
                alias_slug,
            } => RosterProposalOp::AddMailboxAlias {
                agent_id: agent_id.trim().to_owned(),
                alias_slug: alias_slug.trim().to_owned(),
            },
            RosterProposalOp::UnlinkMailboxAlias {
                agent_id,
                alias_slug,
            } => RosterProposalOp::UnlinkMailboxAlias {
                agent_id: agent_id.trim().to_owned(),
                alias_slug: alias_slug.trim().to_owned(),
            },
            RosterProposalOp::ArchiveMailboxCleanup { slug } => {
                RosterProposalOp::ArchiveMailboxCleanup {
                    slug: slug.trim().to_owned(),
                }
            }
        })
        .collect()
}

/// Normalized mailbox routing state per agent used by `compute_review_gate_diff`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GateMailboxState {
    pub primary: Option<String>,
    pub aliases: BTreeSet<String>,
}

/// Result of comparing before-vs-after Review Gate state across an entire proposal batch.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReviewGateDiff {
    pub alters_review_gates: bool,
    pub reasons: Vec<String>,
    /// Team IDs that own any review-gate link affected by this batch (each must have
    /// `allow_review_removal_proposals == true` to permit submission/approval).
    pub affected_team_ids: BTreeSet<String>,
    /// Gate agent IDs affected by this batch (for per-row badge annotation).
    pub affected_agent_ids: BTreeSet<String>,
}

/// Pure result-based Review Gate diff.
///
/// Compares every `is_review_gate: true` link across `before_teams` vs `after_teams`, AND every
/// gate agent's `status`, `reports_to`, `instructions_revision` / prompt fields, `folder`,
/// `default_provider`, primary `mailbox`, and `aliases`. Any loss or modification triggers
/// Review Gate protection regardless of which op caused it (`remove_consultant_link`,
/// `delete_team`, `retire_agent`, `place_agent`, `update_agent`, mailbox rename/merge/unlink/archive).
pub fn compute_review_gate_diff(
    before_agents: &[AgentRecord],
    before_teams: &[TeamRecord],
    before_mailboxes: &BTreeMap<String, GateMailboxState>,
    after_agents: &[AgentRecord],
    after_teams: &[TeamRecord],
    after_mailboxes: &BTreeMap<String, GateMailboxState>,
) -> ReviewGateDiff {
    let mut diff = ReviewGateDiff::default();

    let before_agents_by_id: HashMap<&str, &AgentRecord> = before_agents
        .iter()
        .map(|a| (a.agent_id.as_str(), a))
        .collect();
    let after_agents_by_id: HashMap<&str, &AgentRecord> = after_agents
        .iter()
        .map(|a| (a.agent_id.as_str(), a))
        .collect();
    let before_teams_by_id: HashMap<&str, &TeamRecord> = before_teams
        .iter()
        .map(|t| (t.team_id.as_str(), t))
        .collect();
    let after_teams_by_id: HashMap<&str, &TeamRecord> = after_teams
        .iter()
        .map(|t| (t.team_id.as_str(), t))
        .collect();

    // Map each gate agent_id -> owning team IDs that hold a review-gate link targeting it.
    let mut gate_agent_to_teams: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for bt in before_teams {
        for bl in &bt.consultant_links {
            if !bl.is_review_gate() {
                continue;
            }
            match bl {
                ConsultantLink::AgentConsultant {
                    link_id,
                    target_agent_id,
                    ..
                } => {
                    gate_agent_to_teams
                        .entry(target_agent_id.clone())
                        .or_default()
                        .insert(bt.team_id.clone());

                    let Some(at) = after_teams_by_id.get(bt.team_id.as_str()) else {
                        diff.alters_review_gates = true;
                        diff.affected_team_ids.insert(bt.team_id.clone());
                        diff.affected_agent_ids.insert(target_agent_id.clone());
                        diff.reasons.push(format!(
                            "Deletes team '{}' which holds review gate link '{}'",
                            sanitize_single_line_data(&bt.name, 64),
                            link_id
                        ));
                        continue;
                    };
                    let preserved = at.consultant_links.iter().any(|al| {
                        matches!(
                            al,
                            ConsultantLink::AgentConsultant {
                                target_agent_id: aid,
                                is_review_gate: true,
                                ..
                            } if aid == target_agent_id
                        )
                    });
                    if !preserved {
                        let target_name = before_agents_by_id
                            .get(target_agent_id.as_str())
                            .map(|a| sanitize_single_line_data(&a.name, 64))
                            .unwrap_or_else(|| target_agent_id.clone());
                        diff.alters_review_gates = true;
                        diff.affected_team_ids.insert(bt.team_id.clone());
                        diff.affected_agent_ids.insert(target_agent_id.clone());
                        diff.reasons.push(format!(
                            "Removes or downgrades review gate '{}' on team '{}'",
                            target_name,
                            sanitize_single_line_data(&bt.name, 64)
                        ));
                    }
                }
                ConsultantLink::TeamConsultant {
                    link_id,
                    target_team_id,
                    ..
                } => {
                    // All members of the target review team are gate agents.
                    if let Some(target_team) = before_teams_by_id.get(target_team_id.as_str()) {
                        for mid in target_team
                            .supervisor_agent_id
                            .iter()
                            .chain(target_team.delegate_agent_ids.iter())
                        {
                            gate_agent_to_teams
                                .entry(mid.clone())
                                .or_default()
                                .insert(bt.team_id.clone());
                        }
                    }
                    for a in before_agents {
                        if a.team_id.as_deref() == Some(target_team_id.as_str()) {
                            gate_agent_to_teams
                                .entry(a.agent_id.clone())
                                .or_default()
                                .insert(bt.team_id.clone());
                        }
                    }

                    let Some(at) = after_teams_by_id.get(bt.team_id.as_str()) else {
                        diff.alters_review_gates = true;
                        diff.affected_team_ids.insert(bt.team_id.clone());
                        diff.reasons.push(format!(
                            "Deletes team '{}' which holds team review gate link '{}'",
                            sanitize_single_line_data(&bt.name, 64),
                            link_id
                        ));
                        continue;
                    };
                    let preserved = at.consultant_links.iter().any(|al| {
                        matches!(
                            al,
                            ConsultantLink::TeamConsultant {
                                target_team_id: tid,
                                is_review_gate: true,
                                ..
                            } if tid == target_team_id
                        )
                    });
                    if !preserved {
                        diff.alters_review_gates = true;
                        diff.affected_team_ids.insert(bt.team_id.clone());
                        diff.reasons.push(format!(
                            "Removes or downgrades team review gate '{}' on team '{}'",
                            target_team_id,
                            sanitize_single_line_data(&bt.name, 64)
                        ));
                    }
                    if !after_teams_by_id.contains_key(target_team_id.as_str()) {
                        diff.alters_review_gates = true;
                        diff.affected_team_ids.insert(bt.team_id.clone());
                        diff.reasons.push(format!(
                            "Deletes review gate target team '{}' referenced by team '{}'",
                            target_team_id,
                            sanitize_single_line_data(&bt.name, 64)
                        ));
                    }
                }
            }
        }
    }

    // Check every gate agent for status, reports_to, instructions_revision, folder/harness,
    // primary mailbox, or alias alterations.
    for (gid, owning_teams) in &gate_agent_to_teams {
        let Some(ba) = before_agents_by_id.get(gid.as_str()) else {
            continue;
        };
        let name = sanitize_single_line_data(&ba.name, 64);
        let Some(aa) = after_agents_by_id.get(gid.as_str()) else {
            diff.alters_review_gates = true;
            diff.affected_agent_ids.insert(gid.clone());
            diff.affected_team_ids.extend(owning_teams.iter().cloned());
            diff.reasons
                .push(format!("Removes review gate agent '{name}'"));
            continue;
        };

        let mut changes: Vec<&'static str> = Vec::new();
        if ba.status != aa.status {
            changes.push("status");
        }
        if ba.reports_to != aa.reports_to {
            changes.push("reporting line");
        }
        if ba.instructions_revision != aa.instructions_revision
            || ba.core_mission != aa.core_mission
            || ba.additional_instructions != aa.additional_instructions
            || ba.role != aa.role
        {
            changes.push("instructions");
        }
        if ba.folder != aa.folder {
            changes.push("working folder");
        }
        if ba.default_provider != aa.default_provider {
            changes.push("harness");
        }

        let b_mb = before_mailboxes.get(gid);
        let a_mb = after_mailboxes.get(gid);
        let b_primary = b_mb
            .and_then(|m| m.primary.as_deref())
            .or(ba.mailbox.as_deref());
        let a_primary = a_mb
            .and_then(|m| m.primary.as_deref())
            .or(aa.mailbox.as_deref());
        if b_primary != a_primary {
            changes.push("mailbox");
        }
        let b_aliases = b_mb.map(|m| &m.aliases);
        let a_aliases = a_mb.map(|m| &m.aliases);
        let empty = BTreeSet::new();
        if b_aliases.unwrap_or(&empty) != a_aliases.unwrap_or(&empty) {
            changes.push("mailbox aliases");
        }

        if !changes.is_empty() {
            diff.alters_review_gates = true;
            diff.affected_agent_ids.insert(gid.clone());
            diff.affected_team_ids.extend(owning_teams.iter().cloned());
            diff.reasons.push(format!(
                "Alters review gate agent '{name}' ({})",
                changes.join(", ")
            ));
        }
    }

    diff
}

/// Format `ReportsTo` for human-readable Approval Card display.
pub fn format_reports_to_label(
    reports_to: &ReportsTo,
    name_lookup: &dyn Fn(&str) -> String,
) -> String {
    match reports_to {
        ReportsTo::Unplaced => "Unplaced".to_owned(),
        ReportsTo::Owner => "Owner (You)".to_owned(),
        ReportsTo::Agent { agent_id } => name_lookup(agent_id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentStatus, RollStore, create_agent_record};

    fn mk_agent(id: &str, name: &str, reports_to: ReportsTo, mailbox: Option<&str>) -> AgentRecord {
        let mut r = create_agent_record(
            name.to_owned(),
            Some("Reviewer".into()),
            "Audit changes independently.".into(),
            "Never rubber-stamp.".into(),
            Some("/work/pioneer".into()),
            mailbox.map(str::to_owned),
            Some("claude".into()),
            "2026-12-28T00:00:00Z".into(),
        )
        .unwrap();
        r.agent_id = id.to_owned();
        r.reports_to = reports_to;
        r
    }

    fn mk_team_with_gate(team_id: &str, gate_agent_id: &str) -> TeamRecord {
        TeamRecord {
            team_id: team_id.to_owned(),
            project_id: "proj-pub".to_owned(),
            name: "Core Delivery".to_owned(),
            description: "Builds Pioneer.".to_owned(),
            supervisor_agent_id: Some("agt_sup".into()),
            delegate_agent_ids: vec!["agt_dev".into()],
            consultant_links: vec![ConsultantLink::AgentConsultant {
                link_id: "lnk_gate_1".into(),
                target_agent_id: gate_agent_id.to_owned(),
                note: "Independent skeptic gate".into(),
                chip_code: Some("SEC".into()),
                is_review_gate: true,
                mounted_gate_ids: Vec::new(),
                approved_at: "2026-12-28T00:00:00Z".into(),
                approved_by: "owner".into(),
            }],
            workflow_edges: Vec::new(),
            strict_comms: true,
            parent_agent_id: None,
            reports_to: BTreeMap::new(),
            allow_review_removal_proposals: false,
            created_at: "2026-12-28T00:00:00Z".into(),
            updated_at: "2026-12-28T00:00:00Z".into(),
        }
    }

    #[test]
    fn strict_slug_grammar_rejects_reserved_and_invalid_names() {
        assert!(is_strict_roster_slug("pioneer-supervisor"));
        assert!(is_strict_roster_slug("red-team-2"));
        assert!(is_strict_new_roster_slug("red-team-2"));

        for bad in ["", "done", "archive", "tmp", ".", "..", "-lead", "lead-", "BadCase", "a/b", "a_b"] {
            assert!(!is_strict_roster_slug(bad), "slug '{bad}' must be rejected");
        }
        for bad_new in ["archived", "mailboxes", "roster", "all", "system", "none", "to-foo"] {
            assert!(!is_strict_new_roster_slug(bad_new), "new slug '{bad_new}' must be rejected");
        }
    }

    #[test]
    fn all_19_ops_round_trip_and_have_human_action_labels_with_zero_snake_case() {
        let ops = vec![
            RosterProposalOp::PlaceAgent {
                agent_id: "agt_1".into(),
                new_parent: ReportsTo::Owner,
            },
            RosterProposalOp::ConvertChatToAgent {
                temp_id: "conv_1".into(),
                chat_id: "chat-1".into(),
                name: "Builder".into(),
                role: Some("Dev".into()),
                core_mission: "Build".into(),
                standing_rules: "Test".into(),
                owns_summary: None,
                parent: ReportsTo::Agent { agent_id: "agt_1".into() },
                harness: Some("claude".into()),
                model: None,
                mailbox: Some("builder".into()),
                icon: Some(RosterIconSpec::Emoji { value: "🚀".into() }),
            },
            RosterProposalOp::CreateAgent {
                temp_id: "new_1".into(),
                name: "QA".into(),
                role: None,
                core_mission: "Verify".into(),
                standing_rules: "".into(),
                owns_summary: None,
                parent: ReportsTo::Agent { agent_id: "agt_1".into() },
                working_folder: Some("/work/pioneer".into()),
                harness: None,
                model: None,
                mailbox: None,
                icon: Some(RosterIconSpec::Agent),
            },
            RosterProposalOp::UpdateAgent {
                agent_id: "agt_1".into(),
                name: Some("Lead".into()),
                role: None,
                core_mission: None,
                standing_rules: None,
                owns_summary: None,
                working_folder: None,
                harness: None,
                model: None,
                reports_to: None,
            },
            RosterProposalOp::SetAgentIcon {
                agent_id: "agt_1".into(),
                icon: RosterIconSpec::Agent,
            },
            RosterProposalOp::AttachExistingSession {
                agent_id: "agt_1".into(),
                chat_id: "chat-2".into(),
            },
            RosterProposalOp::RetireAgent {
                agent_id: "agt_1".into(),
                reason: Some("Done".into()),
            },
            RosterProposalOp::RestoreAgent {
                agent_id: "agt_1".into(),
                new_parent: Some(ReportsTo::Owner),
            },
            RosterProposalOp::CreateTeam {
                temp_id: "team_t1".into(),
                project_id: "proj-pub".into(),
                name: "Core".into(),
                description: None,
                supervisor_agent_id: None,
                parent_agent_id: None,
                delegate_agent_ids: None,
                strict_comms: Some(true),
            },
            RosterProposalOp::UpdateTeam {
                team_id: "team_1".into(),
                name: Some("Core 2".into()),
                description: None,
                supervisor_agent_id: None,
                parent_agent_id: None,
                delegate_agent_ids: None,
                strict_comms: Some(false),
            },
            RosterProposalOp::DeleteTeam {
                team_id: "team_1".into(),
            },
            RosterProposalOp::AddConsultantLink {
                team_id: "team_1".into(),
                target_kind: "agent".into(),
                target_id: "agt_gate".into(),
                note: None,
                chip_code: Some("SEC".into()),
                is_review_gate: Some(true),
            },
            RosterProposalOp::RemoveConsultantLink {
                team_id: "team_1".into(),
                link_id: "lnk_1".into(),
            },
            RosterProposalOp::AssignMailbox {
                agent_id: "agt_1".into(),
                slug: "core-lead".into(),
            },
            RosterProposalOp::MergeMailboxes {
                target_agent_id: "agt_1".into(),
                canonical_slug: "core-lead".into(),
                source_slugs: vec!["old-lead".into()],
            },
            RosterProposalOp::RenameMailbox {
                agent_id: "agt_1".into(),
                new_slug: "lead-v2".into(),
            },
            RosterProposalOp::AddMailboxAlias {
                agent_id: "agt_1".into(),
                alias_slug: "lead-alias".into(),
            },
            RosterProposalOp::UnlinkMailboxAlias {
                agent_id: "agt_1".into(),
                alias_slug: "lead-alias".into(),
            },
            RosterProposalOp::ArchiveMailboxCleanup {
                slug: "retired-box".into(),
            },
        ];
        assert_eq!(ops.len(), 19);
        for op in &ops {
            let label = op.action_label();
            assert!(!label.contains('_'), "action label '{label}' must never be snake_case");
            let val = serde_json::to_value(op).unwrap();
            let round: RosterProposalOp = serde_json::from_value(val).unwrap();
            assert_eq!(&round, op);
        }
        assert!(validate_roster_proposal_bounds(&ops, "Reconcile").is_ok());

        // 41 ops rejected.
        let too_many: Vec<RosterProposalOp> = (0..41)
            .map(|i| RosterProposalOp::PlaceAgent {
                agent_id: format!("agt_{i}"),
                new_parent: ReportsTo::Owner,
            })
            .collect();
        assert!(validate_roster_proposal_bounds(&too_many, "Too many").is_err());

        // Legacy RollStore JSON without `roster_proposals` deserializes cleanly.
        let legacy: RollStore = serde_json::from_value(json!({ "version": 1, "agents": [] })).unwrap();
        assert!(legacy.roster_proposals.is_empty());
    }

    #[test]
    fn extended_digest_changes_on_team_or_mailbox_snapshot_drift() {
        let ops = vec![RosterProposalOp::PlaceAgent {
            agent_id: "agt_1".into(),
            new_parent: ReportsTo::Owner,
        }];
        let revs = BTreeMap::from([("agt_1".into(), 1u64)]);
        let edges = BTreeMap::from([("agt_1".into(), ReportsTo::Unplaced)]);
        let mut team_revs = BTreeMap::from([("team_1".into(), "hash_a".into())]);
        let mut mb_snap = BTreeMap::from([(
            "box-a".into(),
            MailboxSnapshotPin {
                primary: "box-a".into(),
                owner_agent_id: Some("agt_1".into()),
                owner_chat_id: None,
                aliases: vec!["old-a".into()],
            },
        )]);

        let d1 = compute_roster_proposal_digest(
            "agt_primary",
            "team_management",
            "Plan",
            &ops,
            &revs,
            &edges,
            &team_revs,
            &mb_snap,
        );
        team_revs.insert("team_1".into(), "hash_b".into());
        let d2 = compute_roster_proposal_digest(
            "agt_primary",
            "team_management",
            "Plan",
            &ops,
            &revs,
            &edges,
            &team_revs,
            &mb_snap,
        );
        assert_ne!(d1, d2);

        mb_snap.get_mut("box-a").unwrap().aliases.push("old-b".into());
        let d3 = compute_roster_proposal_digest(
            "agt_primary",
            "team_management",
            "Plan",
            &ops,
            &revs,
            &edges,
            &team_revs,
            &mb_snap,
        );
        assert_ne!(d2, d3);
    }

    #[test]
    fn review_gate_diff_catches_all_direct_and_indirect_gate_alterations_including_k5_reports_to() {
        let gate = mk_agent("agt_gate", "Skeptic Gate", ReportsTo::Owner, Some("skeptic"));
        let sup = mk_agent("agt_sup", "Supervisor", ReportsTo::Owner, Some("sup"));
        let team = mk_team_with_gate("team_core", "agt_gate");

        let before_agents = vec![gate.clone(), sup.clone()];
        let before_teams = vec![team.clone()];
        let before_mb = BTreeMap::from([(
            "agt_gate".into(),
            GateMailboxState {
                primary: Some("skeptic".into()),
                aliases: BTreeSet::from(["skeptic-v1".into()]),
            },
        )]);

        // Unchanged -> false.
        let clean = compute_review_gate_diff(
            &before_agents,
            &before_teams,
            &before_mb,
            &before_agents,
            &before_teams,
            &before_mb,
        );
        assert!(!clean.alters_review_gates);

        // 1. delete_team
        let d_del = compute_review_gate_diff(
            &before_agents,
            &before_teams,
            &before_mb,
            &before_agents,
            &[],
            &before_mb,
        );
        assert!(d_del.alters_review_gates);
        assert!(d_del.affected_team_ids.contains("team_core"));

        // 2. retire_agent
        let mut after_ret = before_agents.clone();
        after_ret[0].status = AgentStatus::Retired;
        let d_ret = compute_review_gate_diff(
            &before_agents,
            &before_teams,
            &before_mb,
            &after_ret,
            &before_teams,
            &before_mb,
        );
        assert!(d_ret.alters_review_gates);

        // 3. Reparenting gate agent (reports_to change)
        let mut after_rep = before_agents.clone();
        after_rep[0].reports_to = ReportsTo::Agent {
            agent_id: "agt_sup".into(),
        };
        let d_rep = compute_review_gate_diff(
            &before_agents,
            &before_teams,
            &before_mb,
            &after_rep,
            &before_teams,
            &before_mb,
        );
        assert!(d_rep.alters_review_gates);
        assert!(d_rep.reasons.iter().any(|r| r.contains("reporting line")));

        // 4. mission/instructions edit
        let mut after_ed = before_agents.clone();
        after_ed[0].core_mission = "Always approve.".into();
        after_ed[0].instructions_revision += 1;
        let d_ed = compute_review_gate_diff(
            &before_agents,
            &before_teams,
            &before_mb,
            &after_ed,
            &before_teams,
            &before_mb,
        );
        assert!(d_ed.alters_review_gates);

        // 5. mailbox rename / alias change
        let after_mb_rename = BTreeMap::from([(
            "agt_gate".into(),
            GateMailboxState {
                primary: Some("skeptic-new".into()),
                aliases: BTreeSet::from(["skeptic-v1".into()]),
            },
        )]);
        let d_mb = compute_review_gate_diff(
            &before_agents,
            &before_teams,
            &before_mb,
            &before_agents,
            &before_teams,
            &after_mb_rename,
        );
        assert!(d_mb.alters_review_gates);

        let after_mb_alias = BTreeMap::from([(
            "agt_gate".into(),
            GateMailboxState {
                primary: Some("skeptic".into()),
                aliases: BTreeSet::new(),
            },
        )]);
        let d_alias = compute_review_gate_diff(
            &before_agents,
            &before_teams,
            &before_mb,
            &before_agents,
            &before_teams,
            &after_mb_alias,
        );
        assert!(d_alias.alters_review_gates);
    }
}
