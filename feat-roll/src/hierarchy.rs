//! Pure Agent Hierarchy Tree, Primary Agent (Digital Twin), and Multi-Node Subordinate Proposal
//! domain model (`feat-roll::hierarchy`).
//!
//! Strictly additive over `RollStore` (`#[serde(default)]`) so every existing roster loads cleanly
//! with unplaced agents defaulting to `ReportsTo::Unplaced`. Depends strictly on `std`, `serde`,
//! `serde_json`, and `feature_slots`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use feature_slots::FeatureError;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::crypto::{mint_prefixed_id, sha256_hex};
use crate::teams::{ProposalStatus, sanitize_single_line_data};
use crate::{
    AgentRecord, AgentStatus, MAX_MISSION_CHARS, MAX_NAME_CHARS, MAX_ROLE_CHARS, MAX_RULES_CHARS,
};

pub use crate::roster_proposal::{
    GateMailboxState, MAX_ROSTER_PROPOSAL_BYTES, MAX_ROSTER_PROPOSAL_OPS, MailboxSnapshotPin,
    ReviewGateDiff, RosterApprovalCardView, RosterCardOpRow, RosterCardRiskSummary,
    RosterFieldDiff, RosterIconSpec, RosterProposal, RosterProposalOp, UNIFORM_REFUSAL_MSG,
    compute_review_gate_diff, compute_roster_proposal_digest, format_reports_to_label,
    is_strict_new_roster_slug, is_strict_roster_slug, mint_roster_proposal_id,
    sanitize_roster_ops, team_revision_hash, validate_roster_proposal_bounds,
};

/// Maximum operations allowed in one multi-node hierarchy proposal batch.
pub const MAX_HIERARCHY_PROPOSAL_NODES: usize = 12;

/// Maximum characters rendered into a `Team Management` hierarchy context header.
pub const MAX_HIERARCHY_CONTEXT_CHARS: usize = 1_500;

/// Maximum length of a proposal summary line.
pub const MAX_PROPOSAL_SUMMARY_CHARS: usize = 240;

/// Explicit 3-state reporting edge on every Registered Agent.
///
/// Defaults to `Unplaced` on deserialize so existing agents never silently attach to Owner or the
/// Primary Agent upon upgrade.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReportsTo {
    #[default]
    Unplaced,
    Owner,
    Agent {
        agent_id: String,
    },
}

impl ReportsTo {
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

/// Generate a unique `hprop_<ulid>` identifier for a hierarchy proposal.
pub fn mint_hierarchy_proposal_id() -> String {
    mint_prefixed_id("hprop")
}

/// Strip control characters and Unicode bidirectional overrides while preserving multiline prose
/// (for verbatim starter prompts, core missions, and standing rules).
pub fn sanitize_multiline_prose(input: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(input.len().min(max_chars.saturating_mul(4)));
    for ch in input.chars() {
        if matches!(
            ch,
            '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2060}'
                | '\u{FEFF}'
                | '\u{061C}'
        ) {
            continue;
        }
        if ch == '\r' {
            continue;
        }
        if ch.is_control() && ch != '\n' && ch != '\t' {
            continue;
        }
        out.push(ch);
    }
    let trimmed = out.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        trimmed.chars().take(max_chars).collect::<String>().trim_end().to_owned()
    }
}

/// Return true strictly when `target_id` descends from `ancestor_id` through explicit stored
/// `ReportsTo::Agent { agent_id }` edges (with cycle protection).
///
/// Unplaced agents and agents reporting directly to `Owner` are never strict subordinates of any
/// agent. There is no special-case Primary Agent bypass.
pub fn is_strict_subordinate(
    agents: &[AgentRecord],
    ancestor_id: &str,
    target_id: &str,
) -> bool {
    if ancestor_id.is_empty() || target_id.is_empty() || ancestor_id == target_id {
        return false;
    }
    let by_id: HashMap<&str, &AgentRecord> = agents
        .iter()
        .map(|a| (a.agent_id.as_str(), a))
        .collect();
    let mut visited = HashSet::new();
    let mut cursor = target_id;
    while visited.insert(cursor) {
        let Some(rec) = by_id.get(cursor) else {
            return false;
        };
        match &rec.reports_to {
            ReportsTo::Agent { agent_id } => {
                if agent_id == ancestor_id {
                    return true;
                }
                cursor = agent_id.as_str();
            }
            ReportsTo::Owner | ReportsTo::Unplaced => return false,
        }
    }
    false
}

/// Count active direct reports whose `reports_to` points directly to `supervisor_id`.
pub fn direct_report_count(agents: &[AgentRecord], supervisor_id: &str) -> usize {
    agents
        .iter()
        .filter(|a| {
            a.status != AgentStatus::Retired
                && a.reports_to.parent_agent_id() == Some(supervisor_id)
        })
        .count()
}

/// Validate that applying `proposed_moves` to `agents` leaves the reporting graph strictly acyclic
/// and ensures every `ReportsTo::Agent` target references an existing active agent.
pub fn validate_hierarchy_acyclic(
    agents: &[AgentRecord],
    proposed_moves: &[(String, ReportsTo)],
) -> Result<(), FeatureError> {
    let mut edges: HashMap<&str, ReportsTo> = agents
        .iter()
        .map(|a| (a.agent_id.as_str(), a.reports_to.clone()))
        .collect();
    let status_by_id: HashMap<&str, AgentStatus> = agents
        .iter()
        .map(|a| (a.agent_id.as_str(), a.status))
        .collect();

    for (agent_id, new_parent) in proposed_moves {
        if !status_by_id.contains_key(agent_id.as_str()) {
            return Err(FeatureError::NotFound {
                message: format!("agent '{agent_id}' not found"),
            });
        }
        if let ReportsTo::Agent {
            agent_id: parent_id,
        } = new_parent
        {
            if parent_id == agent_id {
                return Err(FeatureError::InvalidInput {
                    message: "an agent cannot report to itself".into(),
                });
            }
            match status_by_id.get(parent_id.as_str()) {
                None => {
                    return Err(FeatureError::NotFound {
                        message: format!("parent agent '{parent_id}' not found"),
                    });
                }
                Some(AgentStatus::Retired) => {
                    return Err(FeatureError::Conflict {
                        code: Some("PARENT_AGENT_RETIRED".into()),
                        message: "retired agents cannot supervise subordinates".into(),
                    });
                }
                Some(AgentStatus::Active) => {}
            }
        }
        edges.insert(agent_id.as_str(), new_parent.clone());
    }

    for &start in edges.keys() {
        let mut seen = HashSet::new();
        let mut cursor = start;
        while let Some(ReportsTo::Agent { agent_id: next }) = edges.get(cursor) {
            if !seen.insert(cursor) {
                return Err(FeatureError::InvalidInput {
                    message: "reporting cycle detected in hierarchy".into(),
                });
            }
            if next == start {
                return Err(FeatureError::InvalidInput {
                    message: "reporting cycle detected in hierarchy".into(),
                });
            }
            cursor = next.as_str();
        }
    }
    Ok(())
}

/// One atomic operation inside a multi-node subordinate proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HierarchyProposalOp {
    CreateSubordinate {
        temp_id: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        parent: ReportsTo,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        working_folder: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<String>,
        #[serde(default)]
        core_mission: String,
        #[serde(default)]
        standing_rules: String,
    },
    UpdateSubordinate {
        agent_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        working_folder: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        core_mission: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        standing_rules: Option<String>,
    },
    ReparentSubordinate {
        agent_id: String,
        new_parent: ReportsTo,
    },
}

/// Digest-pinned multi-node hierarchy edit proposal awaiting Owner approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HierarchyProposal {
    pub proposal_id: String,
    pub requester_agent_id: String,
    pub requester_session_id: String,
    /// Calling session role (`"team_management"` or `"operations"`), derived server-side.
    pub session_role: String,
    #[serde(default)]
    pub summary: String,
    pub ops: Vec<HierarchyProposalOp>,
    /// Snapshot of `instructions_revision` for every existing agent touched or serving as parent.
    #[serde(default)]
    pub base_revisions: BTreeMap<String, u64>,
    /// Snapshot of `reports_to` edges for every existing agent touched or serving as parent.
    #[serde(default)]
    pub base_edges: BTreeMap<String, ReportsTo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wider_than_parent_warnings: Vec<String>,
    pub digest: String,
    #[serde(default)]
    pub status: ProposalStatus,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
}

/// Compute a deterministic SHA-256 digest covering requester, session role, summary, every op and
/// field (including verbatim starter prompts), base revisions, and base reporting edges.
pub fn compute_hierarchy_proposal_digest(
    requester_agent_id: &str,
    session_role: &str,
    summary: &str,
    ops: &[HierarchyProposalOp],
    base_revisions: &BTreeMap<String, u64>,
    base_edges: &BTreeMap<String, ReportsTo>,
) -> String {
    let payload = json!({
        "v": 1,
        "requester_agent_id": requester_agent_id,
        "session_role": session_role,
        "summary": summary,
        "ops": ops,
        "base_revisions": base_revisions,
        "base_edges": base_edges,
    });
    sha256_hex(payload.to_string().as_bytes())
}

/// Validate a multi-node hierarchy proposal against explicit stored-edge subordinate scope,
/// node batch cap (`<= 12`), field ceilings, and combined acyclicity.
///
/// Returns `(base_revisions, base_edges)` captured from the current store for digest pinning.
pub fn validate_hierarchy_proposal(
    agents: &[AgentRecord],
    requester_agent_id: &str,
    ops: &[HierarchyProposalOp],
) -> Result<(BTreeMap<String, u64>, BTreeMap<String, ReportsTo>), FeatureError> {
    if ops.is_empty() {
        return Err(FeatureError::InvalidInput {
            message: "proposal must include at least one operation".into(),
        });
    }
    if ops.len() > MAX_HIERARCHY_PROPOSAL_NODES {
        return Err(FeatureError::InvalidInput {
            message: format!(
                "proposal exceeds maximum of {MAX_HIERARCHY_PROPOSAL_NODES} operations"
            ),
        });
    }

    let Some(requester) = agents.iter().find(|a| a.agent_id == requester_agent_id) else {
        return Err(FeatureError::NotFound {
            message: format!("requester agent '{requester_agent_id}' not found"),
        });
    };
    if requester.status == AgentStatus::Retired {
        return Err(FeatureError::Denied {
            message: "retired agents cannot submit hierarchy proposals".into(),
        });
    }

    let by_id: HashMap<&str, &AgentRecord> = agents
        .iter()
        .map(|a| (a.agent_id.as_str(), a))
        .collect();
    let mut created_temps: BTreeSet<String> = BTreeSet::new();
    let mut combined_edges: HashMap<String, ReportsTo> = agents
        .iter()
        .map(|a| (a.agent_id.clone(), a.reports_to.clone()))
        .collect();
    let mut touched_ids: BTreeSet<String> = BTreeSet::new();
    touched_ids.insert(requester_agent_id.to_owned());

    let parent_in_scope = |parent: &ReportsTo, temps: &BTreeSet<String>| -> Result<(), FeatureError> {
        match parent {
            ReportsTo::Agent { agent_id } => {
                if temps.contains(agent_id) || agent_id == requester_agent_id {
                    return Ok(());
                }
                let Some(p) = by_id.get(agent_id.as_str()) else {
                    return Err(FeatureError::NotFound {
                        message: format!("parent agent '{agent_id}' not found"),
                    });
                };
                if p.status == AgentStatus::Retired {
                    return Err(FeatureError::Conflict {
                        code: Some("PARENT_AGENT_RETIRED".into()),
                        message: "retired agents cannot supervise subordinates".into(),
                    });
                }
                if !is_strict_subordinate(agents, requester_agent_id, agent_id) {
                    return Err(FeatureError::Denied {
                        message: format!(
                            "parent '{agent_id}' is outside requester's subordinate tree"
                        ),
                    });
                }
                Ok(())
            }
            ReportsTo::Owner | ReportsTo::Unplaced => Err(FeatureError::Denied {
                message: "agent proposals must place subordinates under the requester or a strict subordinate".into(),
            }),
        }
    };

    for op in ops {
        match op {
            HierarchyProposalOp::CreateSubordinate {
                temp_id,
                name,
                role,
                parent,
                core_mission,
                standing_rules,
                ..
            } => {
                let tid = temp_id.trim();
                if tid.is_empty() || tid.len() > 64 || !created_temps.insert(tid.to_owned()) {
                    return Err(FeatureError::InvalidInput {
                        message: "each CreateSubordinate op requires a unique non-empty temp_id".into(),
                    });
                }
                if by_id.contains_key(tid) {
                    return Err(FeatureError::InvalidInput {
                        message: "temp_id must not collide with an existing agent_id".into(),
                    });
                }
                if name.trim().is_empty() || name.trim().chars().count() > MAX_NAME_CHARS {
                    return Err(FeatureError::InvalidInput {
                        message: format!("subordinate name must be 1..={MAX_NAME_CHARS} chars"),
                    });
                }
                if let Some(r) = role.as_deref() {
                    if r.trim().chars().count() > MAX_ROLE_CHARS {
                        return Err(FeatureError::InvalidInput {
                            message: format!("role exceeds {MAX_ROLE_CHARS} chars"),
                        });
                    }
                }
                if core_mission.chars().count() > MAX_MISSION_CHARS {
                    return Err(FeatureError::InvalidInput {
                        message: format!("core_mission exceeds {MAX_MISSION_CHARS} chars"),
                    });
                }
                if standing_rules.chars().count() > MAX_RULES_CHARS {
                    return Err(FeatureError::InvalidInput {
                        message: format!("standing_rules exceeds {MAX_RULES_CHARS} chars"),
                    });
                }
                parent_in_scope(parent, &created_temps)?;
                combined_edges.insert(tid.to_owned(), parent.clone());
                if let Some(pid) = parent.parent_agent_id() {
                    if by_id.contains_key(pid) {
                        touched_ids.insert(pid.to_owned());
                    }
                }
            }
            HierarchyProposalOp::UpdateSubordinate {
                agent_id,
                name,
                role,
                core_mission,
                standing_rules,
                ..
            } => {
                let Some(target) = by_id.get(agent_id.as_str()) else {
                    return Err(FeatureError::NotFound {
                        message: format!("target agent '{agent_id}' not found"),
                    });
                };
                if target.status == AgentStatus::Retired {
                    return Err(FeatureError::Denied {
                        message: "cannot edit a retired subordinate".into(),
                    });
                }
                if !is_strict_subordinate(agents, requester_agent_id, agent_id) {
                    return Err(FeatureError::Denied {
                        message: format!(
                            "agent '{agent_id}' is not a strict subordinate of requester"
                        ),
                    });
                }
                if let Some(n) = name.as_deref() {
                    if n.trim().is_empty() || n.trim().chars().count() > MAX_NAME_CHARS {
                        return Err(FeatureError::InvalidInput {
                            message: format!("subordinate name must be 1..={MAX_NAME_CHARS} chars"),
                        });
                    }
                }
                if let Some(r) = role.as_deref() {
                    if r.trim().chars().count() > MAX_ROLE_CHARS {
                        return Err(FeatureError::InvalidInput {
                            message: format!("role exceeds {MAX_ROLE_CHARS} chars"),
                        });
                    }
                }
                if let Some(m) = core_mission.as_deref() {
                    if m.chars().count() > MAX_MISSION_CHARS {
                        return Err(FeatureError::InvalidInput {
                            message: format!("core_mission exceeds {MAX_MISSION_CHARS} chars"),
                        });
                    }
                }
                if let Some(s) = standing_rules.as_deref() {
                    if s.chars().count() > MAX_RULES_CHARS {
                        return Err(FeatureError::InvalidInput {
                            message: format!("standing_rules exceeds {MAX_RULES_CHARS} chars"),
                        });
                    }
                }
                touched_ids.insert(agent_id.clone());
            }
            HierarchyProposalOp::ReparentSubordinate {
                agent_id,
                new_parent,
            } => {
                let Some(target) = by_id.get(agent_id.as_str()) else {
                    return Err(FeatureError::NotFound {
                        message: format!("target agent '{agent_id}' not found"),
                    });
                };
                if target.status == AgentStatus::Retired {
                    return Err(FeatureError::Denied {
                        message: "cannot reparent a retired subordinate".into(),
                    });
                }
                if !is_strict_subordinate(agents, requester_agent_id, agent_id) {
                    return Err(FeatureError::Denied {
                        message: format!(
                            "agent '{agent_id}' is not a strict subordinate of requester"
                        ),
                    });
                }
                parent_in_scope(new_parent, &created_temps)?;
                if let Some(pid) = new_parent.parent_agent_id() {
                    if by_id.contains_key(pid) {
                        touched_ids.insert(pid.to_owned());
                    }
                }
                touched_ids.insert(agent_id.clone());
                combined_edges.insert(agent_id.clone(), new_parent.clone());
            }
        }
    }

    // Validate full combined graph acyclicity including temp nodes created in this batch.
    for start in combined_edges.keys() {
        let mut seen = HashSet::new();
        let mut cursor = start.as_str();
        while let Some(ReportsTo::Agent { agent_id: next }) = combined_edges.get(cursor) {
            if !seen.insert(cursor) || next == start {
                return Err(FeatureError::InvalidInput {
                    message: "reporting cycle detected in hierarchy proposal".into(),
                });
            }
            cursor = next.as_str();
        }
    }

    // Record ancestor chain edges for every touched existing agent so any external reparenting
    // breaks the digest at apply time.
    let mut expanded_ids = touched_ids.clone();
    for id in &touched_ids {
        let mut cursor = id.as_str();
        let mut seen = HashSet::new();
        while seen.insert(cursor) {
            if let Some(rec) = by_id.get(cursor) {
                expanded_ids.insert(rec.agent_id.clone());
                if let Some(pid) = rec.reports_to.parent_agent_id() {
                    cursor = pid;
                    continue;
                }
            }
            break;
        }
    }

    let mut base_revisions = BTreeMap::new();
    let mut base_edges = BTreeMap::new();
    for id in expanded_ids {
        if let Some(rec) = by_id.get(id.as_str()) {
            base_revisions.insert(rec.agent_id.clone(), rec.instructions_revision);
            base_edges.insert(rec.agent_id.clone(), rec.reports_to.clone());
        }
    }

    Ok((base_revisions, base_edges))
}

/// Render a bounded, single-line-sanitized Hierarchy Context Header for a `Team Management`
/// session, strictly excluding all Private Project agents.
pub fn render_hierarchy_context_header(
    agents: &[AgentRecord],
    self_agent_id: &str,
    private_agent_ids: &BTreeSet<String>,
) -> String {
    let Some(self_rec) = agents.iter().find(|a| a.agent_id == self_agent_id) else {
        return String::new();
    };
    let self_name = sanitize_single_line_data(&self_rec.name, 64);
    let mut lines = vec![
        format!("[Team Management Context: {self_name}]"),
        "Use `propose_subordinate_edit` to draft subordinate additions, starter-prompt updates, or reparenting for Owner approval. Never auto-start chats or assume scope over Unplaced or Private Project agents.".to_owned(),
    ];

    let mut subs: Vec<&AgentRecord> = agents
        .iter()
        .filter(|a| {
            a.status != AgentStatus::Retired
                && !private_agent_ids.contains(&a.agent_id)
                && is_strict_subordinate(agents, self_agent_id, &a.agent_id)
        })
        .collect();
    subs.sort_by(|a, b| a.name.cmp(&b.name));

    if subs.is_empty() {
        lines.push("Active subordinates: (none yet)".to_owned());
    } else {
        lines.push(format!("Active subordinates ({}):", subs.len()));
        for s in subs {
            let name = sanitize_single_line_data(&s.name, 48);
            let role = s
                .role
                .as_deref()
                .map(|r| sanitize_single_line_data(r, 40))
                .filter(|r| !r.is_empty())
                .unwrap_or_else(|| "Agent".to_owned());
            let parent_name = s
                .reports_to
                .parent_agent_id()
                .and_then(|pid| agents.iter().find(|a| a.agent_id == pid))
                .map(|p| sanitize_single_line_data(&p.name, 36))
                .unwrap_or_else(|| "Owner".to_owned());
            let line = format!("- {name} ({}, {role}; reports to {parent_name})", s.agent_id);
            let candidate = format!("{}\n{}", lines.join("\n"), line);
            if candidate.chars().count() > MAX_HIERARCHY_CONTEXT_CHARS {
                lines.push("- ... (additional subordinates omitted for length)".to_owned());
                break;
            }
            lines.push(line);
        }
    }

    let joined = lines.join("\n");
    if joined.chars().count() <= MAX_HIERARCHY_CONTEXT_CHARS {
        joined
    } else {
        joined
            .chars()
            .take(MAX_HIERARCHY_CONTEXT_CHARS)
            .collect::<String>()
            .trim_end()
            .to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::create_agent_record;

    fn mk(id: &str, name: &str, reports_to: ReportsTo) -> AgentRecord {
        let mut r = create_agent_record(
            name.to_owned(),
            Some("Lead".to_owned()),
            "Deliver working software.".to_owned(),
            "Keep changes focused.".to_owned(),
            Some("/work/pioneer".to_owned()),
            None,
            Some("claude".to_owned()),
            "2026-12-27T00:00:00Z".to_owned(),
        )
        .unwrap();
        r.agent_id = id.to_owned();
        r.reports_to = reports_to;
        r
    }

    #[test]
    fn reports_to_defaults_to_unplaced_on_legacy_json() {
        let legacy = json!({
            "agent_id": "agt_1",
            "name": "Core Supervisor",
            "created_at": "2026-12-27T00:00:00Z",
            "updated_at": "2026-12-27T00:00:00Z"
        });
        let rec: AgentRecord = serde_json::from_value(legacy).unwrap();
        assert_eq!(rec.reports_to, ReportsTo::Unplaced);
        assert!(rec.team_mgmt_session_id.is_none());
    }

    #[test]
    fn strict_subordinate_uses_stored_edges_only_with_no_primary_bypass() {
        let primary = mk("agt_primary", "Primary Lead", ReportsTo::Owner);
        let sup = mk(
            "agt_sup",
            "Core Supervisor",
            ReportsTo::Agent {
                agent_id: "agt_primary".into(),
            },
        );
        let dev = mk(
            "agt_dev",
            "Backend Lead",
            ReportsTo::Agent {
                agent_id: "agt_sup".into(),
            },
        );
        let direct_owner = mk("agt_peer", "QA Lead", ReportsTo::Owner);
        let unplaced = mk("agt_unplaced", "Frontend Lead", ReportsTo::Unplaced);
        let agents = vec![primary, sup, dev, direct_owner, unplaced];

        assert!(is_strict_subordinate(&agents, "agt_primary", "agt_sup"));
        assert!(is_strict_subordinate(&agents, "agt_primary", "agt_dev"));
        assert!(is_strict_subordinate(&agents, "agt_sup", "agt_dev"));

        // Unplaced, Owner-direct peers, self, and ancestors are never subordinates.
        assert!(!is_strict_subordinate(&agents, "agt_primary", "agt_peer"));
        assert!(!is_strict_subordinate(&agents, "agt_primary", "agt_unplaced"));
        assert!(!is_strict_subordinate(&agents, "agt_primary", "agt_primary"));
        assert!(!is_strict_subordinate(&agents, "agt_sup", "agt_primary"));
        assert!(!is_strict_subordinate(&agents, "agt_dev", "agt_sup"));
    }

    #[test]
    fn acyclicity_rejects_self_two_node_and_three_node_cycles() {
        let a = mk("agt_a", "Primary Lead", ReportsTo::Owner);
        let b = mk(
            "agt_b",
            "Core Supervisor",
            ReportsTo::Agent {
                agent_id: "agt_a".into(),
            },
        );
        let c = mk(
            "agt_c",
            "Backend Lead",
            ReportsTo::Agent {
                agent_id: "agt_b".into(),
            },
        );
        let agents = vec![a, b, c];

        assert!(validate_hierarchy_acyclic(
            &agents,
            &[("agt_a".into(), ReportsTo::Agent { agent_id: "agt_a".into() })]
        )
        .is_err());
        assert!(validate_hierarchy_acyclic(
            &agents,
            &[("agt_a".into(), ReportsTo::Agent { agent_id: "agt_b".into() })]
        )
        .is_err());
        assert!(validate_hierarchy_acyclic(
            &agents,
            &[("agt_a".into(), ReportsTo::Agent { agent_id: "agt_c".into() })]
        )
        .is_err());
        assert!(validate_hierarchy_acyclic(
            &agents,
            &[("agt_c".into(), ReportsTo::Agent { agent_id: "agt_a".into() })]
        )
        .is_ok());
    }

    #[test]
    fn proposal_validation_enforces_scope_node_cap_and_digest_sensitivity() {
        let primary = mk("agt_primary", "Primary Lead", ReportsTo::Owner);
        let sup = mk(
            "agt_sup",
            "Core Supervisor",
            ReportsTo::Agent {
                agent_id: "agt_primary".into(),
            },
        );
        let unplaced = mk("agt_unplaced", "Frontend Lead", ReportsTo::Unplaced);
        let agents = vec![primary, sup, unplaced];

        // Unplaced target rejected for Primary Lead.
        let bad = vec![HierarchyProposalOp::UpdateSubordinate {
            agent_id: "agt_unplaced".into(),
            name: None,
            role: Some("Builder".into()),
            working_folder: None,
            harness: None,
            core_mission: None,
            standing_rules: None,
        }];
        assert!(validate_hierarchy_proposal(&agents, "agt_primary", &bad).is_err());

        // Exceeding 12 ops rejected.
        let too_many: Vec<HierarchyProposalOp> = (0..13)
            .map(|i| HierarchyProposalOp::CreateSubordinate {
                temp_id: format!("tmp_{i}"),
                name: format!("Worker {i}"),
                role: Some("Builder".into()),
                parent: ReportsTo::Agent {
                    agent_id: "agt_primary".into(),
                },
                working_folder: None,
                harness: None,
                core_mission: "Ship cleanly.".into(),
                standing_rules: String::new(),
            })
            .collect();
        assert!(validate_hierarchy_proposal(&agents, "agt_primary", &too_many).is_err());

        // Valid multi-node proposal succeeds and digest changes when starter prompt changes.
        let ops = vec![
            HierarchyProposalOp::CreateSubordinate {
                temp_id: "tmp_be".into(),
                name: "Backend Lead".into(),
                role: Some("Backend".into()),
                parent: ReportsTo::Agent {
                    agent_id: "agt_sup".into(),
                },
                working_folder: Some("/work/pioneer".into()),
                harness: Some("claude".into()),
                core_mission: "Own backend APIs.".into(),
                standing_rules: "Write unit tests.".into(),
            },
            HierarchyProposalOp::UpdateSubordinate {
                agent_id: "agt_sup".into(),
                name: None,
                role: None,
                working_folder: None,
                harness: None,
                core_mission: Some("Coordinate Backend Lead.".into()),
                standing_rules: None,
            },
        ];
        let (revs, edges) = validate_hierarchy_proposal(&agents, "agt_primary", &ops).unwrap();
        let d1 = compute_hierarchy_proposal_digest(
            "agt_primary",
            "team_management",
            "Add Backend Lead",
            &ops,
            &revs,
            &edges,
        );
        let mut ops2 = ops.clone();
        if let HierarchyProposalOp::CreateSubordinate {
            ref mut standing_rules,
            ..
        } = ops2[0]
        {
            *standing_rules = "Write unit tests and fuzzers.".into();
        }
        let d2 = compute_hierarchy_proposal_digest(
            "agt_primary",
            "team_management",
            "Add Backend Lead",
            &ops2,
            &revs,
            &edges,
        );
        assert_ne!(d1, d2);
    }

    #[test]
    fn context_header_omits_private_agents_and_enforces_char_cap() {
        let primary = mk("agt_primary", "Primary Lead", ReportsTo::Owner);
        let pub_sub = mk(
            "agt_pub",
            "Core Supervisor",
            ReportsTo::Agent {
                agent_id: "agt_primary".into(),
            },
        );
        let priv_sub = mk(
            "agt_priv",
            "Secret Project Lead",
            ReportsTo::Agent {
                agent_id: "agt_primary".into(),
            },
        );
        let agents = vec![primary, pub_sub, priv_sub];
        let mut private_ids = BTreeSet::new();
        private_ids.insert("agt_priv".to_owned());

        let hdr = render_hierarchy_context_header(&agents, "agt_primary", &private_ids);
        assert!(hdr.contains("Core Supervisor"));
        assert!(!hdr.contains("Secret Project Lead"));
        assert!(!hdr.contains("agt_priv"));
        assert!(hdr.chars().count() <= MAX_HIERARCHY_CONTEXT_CHARS);
    }
}
