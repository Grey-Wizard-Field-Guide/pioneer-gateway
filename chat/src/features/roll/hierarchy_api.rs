//! Typed client API for the Agent Hierarchy Tree, Primary Agent (Digital Twin),
//! Persistent Rollable `Team Management` Session, and Multi-Node Proposals
//! (`/api/features/agent-teams-preview/hierarchy_*`).
//!
//! Strictly invoked only when `wire::devflags::AGENT_TEAMS_PREVIEW` is enabled.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::api::{ApiError, post_feature};

const FLAG: &str = wire::devflags::AGENT_TEAMS_PREVIEW;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReportsToDto {
    #[default]
    Unplaced,
    Owner,
    Agent {
        agent_id: String,
    },
}

impl ReportsToDto {
    pub fn is_unplaced(&self) -> bool {
        matches!(self, Self::Unplaced)
    }

    pub fn is_owner(&self) -> bool {
        matches!(self, Self::Owner)
    }

    pub fn parent_agent_id(&self) -> Option<&str> {
        match self {
            Self::Agent { agent_id } => Some(agent_id.as_str()),
            Self::Unplaced | Self::Owner => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HierarchyAgentDto {
    pub agent_id: String,
    pub name: String,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub core_mission: String,
    #[serde(default)]
    pub additional_instructions: String,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub mailbox: Option<String>,
    #[serde(default)]
    pub default_provider: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub active_session_id: Option<String>,
    #[serde(default)]
    pub team_mgmt_session_id: Option<String>,
    #[serde(default)]
    pub reports_to: ReportsToDto,
    #[serde(default)]
    pub is_primary: bool,
    #[serde(default)]
    pub is_private: bool,
    #[serde(default)]
    pub direct_report_count: usize,
    #[serde(default)]
    pub wider_than_parent: bool,
    #[serde(default)]
    pub wider_than_parent_reason: Option<String>,
    #[serde(default)]
    pub is_running: bool,
    #[serde(default)]
    pub live_session_exists: bool,
    #[serde(default)]
    pub team_mgmt_running: bool,
    #[serde(default)]
    pub team_mgmt_session_exists: bool,
    #[serde(default)]
    pub instructions_revision: u64,
    #[serde(default)]
    pub instructions_stale: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HierarchyProviderDto {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HierarchyProposalOpDto {
    CreateSubordinate {
        temp_id: String,
        name: String,
        #[serde(default)]
        role: Option<String>,
        parent: ReportsToDto,
        #[serde(default)]
        working_folder: Option<String>,
        #[serde(default)]
        harness: Option<String>,
        #[serde(default)]
        core_mission: String,
        #[serde(default)]
        standing_rules: String,
    },
    UpdateSubordinate {
        agent_id: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        role: Option<String>,
        #[serde(default)]
        working_folder: Option<String>,
        #[serde(default)]
        harness: Option<String>,
        #[serde(default)]
        core_mission: Option<String>,
        #[serde(default)]
        standing_rules: Option<String>,
    },
    ReparentSubordinate {
        agent_id: String,
        new_parent: ReportsToDto,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HierarchyProposalDto {
    pub proposal_id: String,
    pub requester_agent_id: String,
    pub requester_session_id: String,
    #[serde(default)]
    pub session_role: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub ops: Vec<HierarchyProposalOpDto>,
    #[serde(default)]
    pub base_revisions: BTreeMap<String, u64>,
    #[serde(default)]
    pub base_edges: BTreeMap<String, ReportsToDto>,
    #[serde(default)]
    pub wider_than_parent_warnings: Vec<String>,
    pub digest: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RosterFieldDiffDto {
    #[serde(default)]
    pub field: String,
    #[serde(default)]
    pub before: String,
    #[serde(default)]
    pub after: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RosterCardOpRowDto {
    #[serde(default)]
    pub index: usize,
    #[serde(default)]
    pub action_label: String,
    #[serde(default)]
    pub target_label: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub collapsible: bool,
    #[serde(default)]
    pub badges: Vec<String>,
    #[serde(default)]
    pub diffs: Vec<RosterFieldDiffDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RosterCardRiskSummaryDto {
    #[serde(default)]
    pub total_ops: usize,
    #[serde(default)]
    pub adopts_unplaced_count: usize,
    #[serde(default)]
    pub converts_live_chats_count: usize,
    #[serde(default)]
    pub permanent_ops_count: usize,
    #[serde(default)]
    pub wider_folder_count: usize,
    #[serde(default)]
    pub cross_project_count: usize,
    #[serde(default)]
    pub strict_comms_off_count: usize,
    #[serde(default)]
    pub alters_review_gates: bool,
    #[serde(default)]
    pub chats_started: usize,
    #[serde(default)]
    pub private_projects_touched: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RosterApprovalCardViewDto {
    #[serde(default)]
    pub requester_name: String,
    #[serde(default)]
    pub requester_is_primary: bool,
    #[serde(default)]
    pub summary_untrusted: String,
    #[serde(default)]
    pub summary_badge: String,
    #[serde(default)]
    pub risk: RosterCardRiskSummaryDto,
    #[serde(default)]
    pub review_gate_warnings: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub rows: Vec<RosterCardOpRowDto>,
    #[serde(default)]
    pub foldable_place_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RosterProposalDto {
    pub proposal_id: String,
    pub requester_agent_id: String,
    #[serde(default)]
    pub requester_session_id: String,
    #[serde(default)]
    pub session_role: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub alters_review_gates: bool,
    #[serde(default)]
    pub review_gate_warnings: Vec<String>,
    #[serde(default)]
    pub card_view: RosterApprovalCardViewDto,
    pub digest: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub decided_at: Option<String>,
    #[serde(default)]
    pub decided_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HierarchySnapshotDto {
    #[serde(default)]
    pub privacy_mode: bool,
    #[serde(default)]
    pub private_omitted: usize,
    #[serde(default)]
    pub primary_agent_id: Option<String>,
    #[serde(default)]
    pub agents: Vec<HierarchyAgentDto>,
    #[serde(default)]
    pub proposals: Vec<HierarchyProposalDto>,
    #[serde(default)]
    pub roster_proposals: Vec<RosterProposalDto>,
    #[serde(default)]
    pub providers: Vec<HierarchyProviderDto>,
}

impl HierarchySnapshotDto {
    pub fn total_pending_proposals(&self) -> usize {
        self.roster_proposals.len() + self.proposals.len()
    }
}

pub async fn fetch_hierarchy_snapshot() -> Result<HierarchySnapshotDto, ApiError> {
    let v = post_feature(
        FLAG,
        "hierarchy_snapshot",
        &json!({ "window": crate::link::window_id() }),
    )
    .await?;
    serde_json::from_value(v).map_err(|e| ApiError {
        status: 0,
        code: Some("DECODE_ERROR".into()),
        message: format!("failed to decode hierarchy snapshot: {e}"),
        detail: None,
    })
}

pub async fn set_primary_agent(agent_id: Option<&str>) -> Result<Value, ApiError> {
    post_feature(
        FLAG,
        "hierarchy_set_primary",
        &json!({
            "window": crate::link::window_id(),
            "agent_id": agent_id,
        }),
    )
    .await
}

pub async fn reparent_agent(agent_id: &str, new_parent: &ReportsToDto) -> Result<Value, ApiError> {
    post_feature(
        FLAG,
        "hierarchy_reparent",
        &json!({
            "window": crate::link::window_id(),
            "agent_id": agent_id,
            "new_parent": new_parent,
        }),
    )
    .await
}

pub async fn open_team_mgmt(agent_id: &str) -> Result<Value, ApiError> {
    post_feature(
        FLAG,
        "hierarchy_team_mgmt_open",
        &json!({
            "window": crate::link::window_id(),
            "agent_id": agent_id,
        }),
    )
    .await
}

pub async fn roll_team_mgmt(agent_id: &str) -> Result<Value, ApiError> {
    post_feature(
        FLAG,
        "hierarchy_team_mgmt_roll",
        &json!({
            "window": crate::link::window_id(),
            "agent_id": agent_id,
        }),
    )
    .await
}

pub async fn apply_manual_op(
    op: &HierarchyProposalOpDto,
    acknowledge_wider_than_parent: bool,
) -> Result<Value, ApiError> {
    post_feature(
        FLAG,
        "hierarchy_manual_apply",
        &json!({
            "window": crate::link::window_id(),
            "op": op,
            "acknowledge_wider_than_parent": acknowledge_wider_than_parent,
        }),
    )
    .await
}

pub async fn decide_hierarchy_proposal(
    proposal_id: &str,
    decision: &str,
    expected_digest: &str,
) -> Result<Value, ApiError> {
    post_feature(
        FLAG,
        "hierarchy_proposal_decide",
        &json!({
            "window": crate::link::window_id(),
            "proposal_id": proposal_id,
            "decision": decision,
            "expected_digest": expected_digest,
        }),
    )
    .await
}

pub async fn decide_roster_proposal(
    proposal_id: &str,
    decision: &str,
    expected_digest: &str,
) -> Result<Value, ApiError> {
    post_feature(
        FLAG,
        "roster_proposal_decide",
        &json!({
            "window": crate::link::window_id(),
            "proposal_id": proposal_id,
            "decision": decision,
            "expected_digest": expected_digest,
        }),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_hierarchy_snapshot_with_gateway_roster_proposals_card_view() {
        let payload = json!({
            "privacy_mode": false,
            "private_omitted": 0,
            "primary_agent_id": "agt_primary",
            "agents": [],
            "proposals": [],
            "roster_proposals": [
                {
                    "proposal_id": "rprop_01TEST",
                    "requester_agent_id": "agt_primary",
                    "requester_session_id": "sess-tm-1",
                    "session_role": "team_management",
                    "summary": "Reorganize delivery roster",
                    "alters_review_gates": true,
                    "review_gate_warnings": ["Alters review gate agent 'Reviewer' (mailbox)"],
                    "card_view": {
                        "requester_name": "Primary Lead",
                        "requester_is_primary": true,
                        "summary_untrusted": "Reorganize delivery roster",
                        "summary_badge": "Agent-drafted",
                        "risk": {
                            "total_ops": 9,
                            "adopts_unplaced_count": 7,
                            "converts_live_chats_count": 1,
                            "permanent_ops_count": 1,
                            "wider_folder_count": 0,
                            "cross_project_count": 0,
                            "strict_comms_off_count": 0,
                            "alters_review_gates": true,
                            "chats_started": 0,
                            "private_projects_touched": 0
                        },
                        "review_gate_warnings": ["Alters review gate agent 'Reviewer' (mailbox)"],
                        "warnings": ["Check archived mail before merging"],
                        "rows": [
                            {
                                "index": 0,
                                "action_label": "Merge mailboxes",
                                "target_label": "@skeptic",
                                "detail": "Merge @skeptic-old into @skeptic",
                                "group": "high_risk",
                                "collapsible": false,
                                "badges": ["PERMANENT", "ALTERS REVIEW GATE"],
                                "diffs": [
                                    {
                                        "field": "Mailbox",
                                        "before": "@skeptic-old",
                                        "after": "@skeptic"
                                    }
                                ]
                            },
                            {
                                "index": 1,
                                "action_label": "Place agent",
                                "target_label": "Builder 1",
                                "detail": "Place under Primary Lead",
                                "group": "place",
                                "collapsible": true
                            }
                        ],
                        "foldable_place_count": 7
                    },
                    "digest": "abcdef1234567890",
                    "status": "pending",
                    "created_at": "2026-12-28T22:00:00Z"
                }
            ],
            "providers": []
        });

        let snap: HierarchySnapshotDto = serde_json::from_value(payload).unwrap();
        assert_eq!(snap.total_pending_proposals(), 1);
        assert_eq!(snap.roster_proposals.len(), 1);
        let rp = &snap.roster_proposals[0];
        assert_eq!(rp.card_view.summary_badge, "Agent-drafted");
        assert_eq!(rp.card_view.risk.total_ops, 9);
        assert_eq!(rp.card_view.risk.permanent_ops_count, 1);
        assert_eq!(rp.card_view.risk.chats_started, 0);
        assert_eq!(rp.card_view.risk.private_projects_touched, 0);
        assert!(rp.card_view.risk.alters_review_gates);
        assert_eq!(rp.card_view.foldable_place_count, 7);
        assert_eq!(rp.card_view.rows.len(), 2);
        assert_eq!(rp.card_view.rows[0].badges, vec!["PERMANENT", "ALTERS REVIEW GATE"]);
        assert_eq!(rp.card_view.rows[0].diffs[0].field, "Mailbox");
    }

    #[test]
    fn decodes_legacy_snapshot_without_roster_proposals() {
        let snap: HierarchySnapshotDto = serde_json::from_value(json!({
            "agents": [],
            "proposals": []
        }))
        .unwrap();
        assert!(snap.roster_proposals.is_empty());
        assert_eq!(snap.total_pending_proposals(), 0);
    }
}
