//! Host-coordinated adapter for the Agent Hierarchy Tree, Primary Agent (Digital Twin),
//! Persistent Rollable `Team Management` Session, and Digest-Pinned Multi-Node Proposals.
//!
//! Strictly gated under `agent-teams-preview` (`FlagTier::Prototype`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use agent_client_protocol_schema::v1::{SessionConfigOptionCategory, SessionId};
use feat_roll::hierarchy::{
    HierarchyProposal, HierarchyProposalOp, MAX_PROPOSAL_SUMMARY_CHARS, ReportsTo,
    compute_hierarchy_proposal_digest, direct_report_count, is_strict_subordinate,
    mint_hierarchy_proposal_id, render_hierarchy_context_header, sanitize_multiline_prose,
    validate_hierarchy_acyclic, validate_hierarchy_proposal,
};
use feat_roll::teams::{
    ConsultantLink, ProposalStatus, TeamRecord, WorkflowEdge, sanitize_single_line_data,
};
use feat_roll::{
    AgentRecord, AgentSessionRef, AgentStatus, MAX_MISSION_CHARS, MAX_RULES_CHARS, RollStore,
    compute_instruction_hashes, create_agent_record, validate_agent_fields, validate_agent_id,
};
use feature_slots::FeatureError;
use serde_json::{Value, json};
use wire::{AgentId, SessionState};

use crate::agents::AgentConnection;
use crate::features::roll_adapter::{load_roll_store, update_roll_store};
use crate::features::teams_adapter::private_project_ids;
use crate::server::HostState;

/// Canonicalize a path strictly using the host sandbox resolver.
pub(crate) fn canonical_folder_str(raw: &str) -> String {
    crate::sandbox::resolve_path_strict(Path::new(raw))
        .to_string_lossy()
        .into_owned()
}

/// Return true if Privacy Mode is active for the caller's window (or any live window when omitted).
pub(crate) fn privacy_mode_active(state: &HostState, params: &Value) -> bool {
    if let Some(win) = params["window"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let w = state.workspace.lock().unwrap();
        if w.store.windows.contains_key(win) {
            return w.store.safe_share_on(win);
        }
    }
    state.any_live_window_safe_share()
}

/// Return all canonical folders belonging to Private Projects.
fn private_project_folders(state: &HostState) -> Vec<std::path::PathBuf> {
    let w = state.workspace.lock().unwrap();
    w.store
        .projects
        .iter()
        .filter(|p| p.private)
        .flat_map(|p| p.folders.iter())
        .map(|f| crate::sandbox::resolve_path_strict(Path::new(f)))
        .collect()
}

/// Return true if `raw_folder` resolves inside any Private Project folder.
pub(crate) fn folder_is_in_private_project(state: &HostState, raw_folder: &str) -> bool {
    let trimmed = raw_folder.trim();
    if trimmed.is_empty() {
        return false;
    }
    let resolved = crate::sandbox::resolve_path_strict(Path::new(trimmed));
    private_project_folders(state)
        .iter()
        .any(|pf| resolved.starts_with(pf))
}

/// Return true if `agent` belongs to any Private Project (via its folder, its active session's
/// project membership, or a legacy team link).
pub(crate) fn agent_is_in_private_project(
    state: &HostState,
    store: &RollStore,
    agent: &AgentRecord,
) -> bool {
    if let Some(ref f) = agent.folder {
        if folder_is_in_private_project(state, f) {
            return true;
        }
    }
    let priv_ids = private_project_ids(state);
    if !priv_ids.is_empty() {
        if let Some(tid) = agent.team_id.as_deref() {
            if store
                .teams
                .iter()
                .find(|t| t.team_id == tid)
                .is_some_and(|t| priv_ids.contains(&t.project_id))
            {
                return true;
            }
        }
        let w = state.workspace.lock().unwrap();
        for sid in agent
            .active_session_id
            .iter()
            .chain(agent.team_mgmt_session_id.iter())
        {
            if w.store
                .projects
                .iter()
                .any(|p| p.private && p.has(sid))
            {
                return true;
            }
        }
    }
    false
}

/// Collect the set of `agent_id`s belonging to any Private Project.
pub(crate) fn private_agent_ids(state: &HostState, store: &RollStore) -> BTreeSet<String> {
    store
        .agents
        .iter()
        .filter(|a| agent_is_in_private_project(state, store, a))
        .map(|a| a.agent_id.clone())
        .collect()
}

/// Verify that `raw_folder` is non-empty and does not target a kernel-excluded secret root or
/// sensitive carveout path. Returns the canonical string on success.
pub(crate) fn verify_safe_working_folder(raw_folder: &str) -> Result<String, FeatureError> {
    let trimmed = raw_folder.trim();
    if trimmed.is_empty() {
        return Err(FeatureError::InvalidInput {
            message: "working_folder must not be empty".into(),
        });
    }
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/"));
    let resolved = crate::sandbox::resolve_path_strict(Path::new(trimmed));
    if let Some(reason) = crate::sandbox::is_kernel_excluded_secret_root(&resolved, &home) {
        return Err(FeatureError::Denied {
            message: format!("working_folder cannot target protected directory ({reason})"),
        });
    }
    if let Some(reason) = crate::sandbox::is_sensitive_file_carveout(&resolved, &home) {
        return Err(FeatureError::Denied {
            message: format!("working_folder cannot target sensitive path ({reason})"),
        });
    }
    Ok(resolved.to_string_lossy().into_owned())
}

/// Verify that `harness` names a known, enabled Gateway harness.
pub(crate) fn verify_harness_enabled(state: &HostState, harness: &str) -> Result<String, FeatureError> {
    let h = harness.trim();
    if h.is_empty() {
        return Err(FeatureError::InvalidInput {
            message: "harness must not be empty".into(),
        });
    }
    if crate::agent::by_id(h).is_none() {
        return Err(FeatureError::InvalidInput {
            message: format!("unknown agent harness '{h}'"),
        });
    }
    if !state.registry.specs.is_empty()
        && !state.registry.specs.iter().any(|s| s.entry.id.0 == h)
    {
        return Err(FeatureError::Denied {
            message: format!("agent harness '{h}' is not enabled on this Gateway"),
        });
    }
    Ok(h.to_owned())
}

/// Check whether `child_folder` stays within `parent_folder` using strict canonical path resolution.
pub(crate) fn folder_within_parent(parent_folder: Option<&str>, child_folder: Option<&str>) -> bool {
    let Some(pf) = parent_folder.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let Some(cf) = child_folder.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let p = crate::sandbox::resolve_path_strict(Path::new(pf));
    let c = crate::sandbox::resolve_path_strict(Path::new(cf));
    c.starts_with(&p)
}

/// Check whether `child` has a wider folder or harness scope than its immediate parent agent.
pub(crate) fn compute_folder_wider_than_parent(
    agents: &[AgentRecord],
    child_folder: Option<&str>,
    parent: &ReportsTo,
) -> Option<String> {
    let pid = parent.parent_agent_id()?;
    let parent_rec = agents.iter().find(|a| a.agent_id == pid)?;
    if !folder_within_parent(parent_rec.folder.as_deref(), child_folder) {
        Some(format!(
            "folder is outside parent {}'s folder",
            parent_rec.name
        ))
    } else {
        None
    }
}

pub(crate) fn compute_wider_than_parent(
    agents: &[AgentRecord],
    child_folder: Option<&str>,
    child_harness: Option<&str>,
    parent: &ReportsTo,
) -> Option<String> {
    let pid = parent.parent_agent_id()?;
    let parent_rec = agents.iter().find(|a| a.agent_id == pid)?;
    let mut reasons = Vec::new();
    if !folder_within_parent(parent_rec.folder.as_deref(), child_folder) {
        reasons.push(format!(
            "folder is outside parent {}'s folder",
            parent_rec.name
        ));
    }
    if let (Some(ph), Some(ch)) = (
        parent_rec.default_provider.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        child_harness.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        if ph != ch {
            reasons.push(format!("harness '{ch}' differs from parent harness '{ph}'"));
        }
    }
    if reasons.is_empty() {
        None
    } else {
        Some(reasons.join("; "))
    }
}

fn agent_instructions_stale(a: &AgentRecord) -> bool {
    let (rh, mh, uh) = compute_instruction_hashes(
        a.role.as_deref(),
        &a.core_mission,
        &a.additional_instructions,
    );
    rh != a.last_rolled_role_hash
        || mh != a.last_rolled_mission_hash
        || uh != a.last_rolled_rules_hash
}

/// `hierarchy_snapshot` — return the pure Agent Hierarchy Tree snapshot (`Owner -> Primary Agent ->
/// Supervisors -> Subordinates`), Privacy Mode filtering, active direct-report counts, dynamic
/// `wider_than_parent` flags, live session status, and pending multi-node proposals.
pub(crate) async fn handle_hierarchy_snapshot(
    state: &Arc<HostState>,
    params: &Value,
) -> Result<Value, FeatureError> {
    let store = load_roll_store(&state.state_dir)?;
    let priv_mode = privacy_mode_active(state, params);
    let priv_ids = private_agent_ids(state, &store);

    let sessions_guard = state.sessions.read().await;
    let session_state_map: BTreeMap<String, (bool, bool)> = sessions_guard
        .iter()
        .map(|s| {
            (
                s.session_id.0.to_string(),
                (s.state != SessionState::Idle, s.archived_at.is_none()),
            )
        })
        .collect();
    drop(sessions_guard);

    let mut private_omitted = 0usize;
    let mut visible_agents = Vec::new();
    for a in &store.agents {
        let is_priv = priv_ids.contains(&a.agent_id);
        if priv_mode && is_priv {
            private_omitted += 1;
            continue;
        }
        let is_primary = store.primary_agent_id.as_deref() == Some(a.agent_id.as_str())
            && a.status != AgentStatus::Retired
            && !is_priv;
        let wider_reason = compute_folder_wider_than_parent(
            &store.agents,
            a.folder.as_deref(),
            &a.reports_to,
        );
        let (is_running, live_session_exists) = a
            .active_session_id
            .as_deref()
            .and_then(|sid| session_state_map.get(sid).copied())
            .unwrap_or((false, false));
        let (team_mgmt_running, team_mgmt_session_exists) = a
            .team_mgmt_session_id
            .as_deref()
            .and_then(|sid| session_state_map.get(sid).copied())
            .unwrap_or((false, false));
        let active_directs = store
            .agents
            .iter()
            .filter(|child| {
                child.status != AgentStatus::Retired
                    && (!priv_mode || !priv_ids.contains(&child.agent_id))
                    && child.reports_to.parent_agent_id() == Some(a.agent_id.as_str())
            })
            .count();

        visible_agents.push(json!({
            "agent_id": a.agent_id,
            "name": a.name,
            "role": a.role,
            "core_mission": a.core_mission,
            "additional_instructions": a.additional_instructions,
            "folder": a.folder,
            "mailbox": a.mailbox,
            "default_provider": a.default_provider,
            "status": a.status,
            "active_session_id": a.active_session_id,
            "team_mgmt_session_id": a.team_mgmt_session_id,
            "reports_to": a.reports_to,
            "is_primary": is_primary,
            "is_private": is_priv,
            "direct_report_count": active_directs,
            "wider_than_parent": wider_reason.is_some(),
            "wider_than_parent_reason": wider_reason,
            "is_running": is_running,
            "live_session_exists": live_session_exists,
            "team_mgmt_running": team_mgmt_running,
            "team_mgmt_session_exists": team_mgmt_session_exists,
            "instructions_revision": a.instructions_revision,
            "instructions_stale": agent_instructions_stale(a),
            "created_at": a.created_at,
            "updated_at": a.updated_at,
        }));
    }

    let primary_visible = store.primary_agent_id.as_deref().and_then(|pid| {
        if priv_mode && priv_ids.contains(pid) {
            return None;
        }
        store
            .agents
            .iter()
            .find(|a| a.agent_id == pid && a.status != AgentStatus::Retired)
            .filter(|_| !priv_ids.contains(pid))
            .map(|a| a.agent_id.clone())
    });

    let visible_proposals: Vec<&HierarchyProposal> = store
        .hierarchy_proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Pending)
        .filter(|p| {
            if !priv_mode {
                return true;
            }
            if priv_ids.contains(&p.requester_agent_id) {
                return false;
            }
            !p.base_revisions.keys().any(|id| priv_ids.contains(id))
        })
        .collect();

    let priv_proj_ids = private_project_ids(state);
    let priv_team_ids: BTreeSet<&str> = store
        .teams
        .iter()
        .filter(|t| priv_proj_ids.contains(&t.project_id))
        .map(|t| t.team_id.as_str())
        .collect();
    let visible_roster_proposals: Vec<&feat_roll::roster_proposal::RosterProposal> = store
        .roster_proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Pending)
        .filter(|p| {
            if !priv_mode {
                return true;
            }
            if priv_ids.contains(&p.requester_agent_id) {
                return false;
            }
            if p.base_revisions.keys().any(|id| priv_ids.contains(id)) {
                return false;
            }
            !p.base_team_revisions
                .keys()
                .any(|tid| priv_team_ids.contains(tid.as_str()))
        })
        .collect();

    let providers: Vec<Value> = state
        .registry
        .specs
        .iter()
        .map(|s| {
            json!({
                "id": s.entry.id.0,
                "label": s.entry.label,
                "available": s.entry.availability == wire::Availability::Ready,
            })
        })
        .collect();

    Ok(json!({
        "privacy_mode": priv_mode,
        "private_omitted": private_omitted,
        "primary_agent_id": primary_visible,
        "agents": visible_agents,
        "proposals": visible_proposals,
        "roster_proposals": visible_roster_proposals,
        "providers": providers,
    }))
}

/// `hierarchy_set_primary` — Owner UI route ONLY (never exposed to MCP tools).
/// Sets or clears `RollStore.primary_agent_id`, refusing retired, unknown, non-Registered-Agent,
/// and Private Project agents.
pub(crate) async fn handle_hierarchy_set_primary(
    state: &Arc<HostState>,
    params: &Value,
) -> Result<Value, FeatureError> {
    let raw_id = params["agent_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(aid) = raw_id {
        validate_agent_id(aid)?;
    }

    let priv_mode = privacy_mode_active(state, params);
    let current = load_roll_store(&state.state_dir)?;
    let priv_ids = private_agent_ids(state, &current);

    let updated = update_roll_store(&state.state_dir, |store| {
        let Some(aid) = raw_id else {
            store.primary_agent_id = None;
            return Ok(None);
        };
        let idx = store
            .agents
            .iter()
            .position(|a| a.agent_id == aid)
            .ok_or_else(|| FeatureError::NotFound {
                message: format!("Registered Agent '{aid}' not found"),
            })?;
        if store.agents[idx].status == AgentStatus::Retired {
            return Err(FeatureError::Conflict {
                code: Some("PRIMARY_AGENT_RETIRED".into()),
                message: "a retired agent cannot be set as your Primary Agent".into(),
            });
        }
        if priv_ids.contains(aid) || agent_is_in_private_project(state, store, &store.agents[idx]) {
            let msg = if priv_mode {
                "agents in Private Projects cannot be selected as Primary Agent while Privacy Mode is active"
            } else {
                "agents in Private Projects cannot be set as your Primary Agent while that project is Private"
            };
            return Err(FeatureError::Denied {
                message: msg.into(),
            });
        }
        store.primary_agent_id = Some(aid.to_owned());
        store.agents[idx].reports_to = ReportsTo::Owner;
        store.agents[idx].updated_at = crate::now_rfc3339();
        Ok(Some(store.agents[idx].clone()))
    })?;

    Ok(json!({
        "primary_agent_id": updated.as_ref().map(|a| a.agent_id.clone()),
        "agent": updated,
    }))
}

/// `hierarchy_reparent` — Owner UI route to place or move an agent under `Unplaced`, `Owner`,
/// or another active Registered Agent. Never silently widens permissions.
pub(crate) async fn handle_hierarchy_reparent(
    state: &Arc<HostState>,
    params: &Value,
) -> Result<Value, FeatureError> {
    let agent_id = params["agent_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| FeatureError::InvalidInput {
            message: "agent_id is required".into(),
        })?;
    validate_agent_id(agent_id)?;

    let new_parent: ReportsTo = serde_json::from_value(params["new_parent"].clone())
        .map_err(|e| FeatureError::InvalidInput {
            message: format!("invalid new_parent: {e}"),
        })?;
    if let Some(pid) = new_parent.parent_agent_id() {
        validate_agent_id(pid)?;
    }

    let snapshot = load_roll_store(&state.state_dir)?;
    let priv_ids = private_agent_ids(state, &snapshot);

    let (updated_agent, wider_reason) = update_roll_store(&state.state_dir, |store| {
        let idx = store
            .agents
            .iter()
            .position(|a| a.agent_id == agent_id)
            .ok_or_else(|| FeatureError::NotFound {
                message: format!("agent '{agent_id}' not found"),
            })?;
        if store.agents[idx].status == AgentStatus::Retired {
            return Err(FeatureError::Conflict {
                code: Some("AGENT_RETIRED".into()),
                message: "cannot reparent a retired agent".into(),
            });
        }
        if store.primary_agent_id.as_deref() == Some(agent_id) && !new_parent.is_owner() {
            return Err(FeatureError::Conflict {
                code: Some("PRIMARY_MUST_REPORT_TO_OWNER".into()),
                message: "your Primary Agent always reports directly to Owner (You); switch or clear Primary Agent first".into(),
            });
        }
        if let Some(pid) = new_parent.parent_agent_id() {
            let child_priv = priv_ids.contains(agent_id);
            let parent_priv = priv_ids.contains(pid);
            if child_priv != parent_priv {
                return Err(FeatureError::Denied {
                    message: "reporting edges cannot cross a Private Project boundary".into(),
                });
            }
        }
        validate_hierarchy_acyclic(&store.agents, &[(agent_id.to_owned(), new_parent.clone())])?;
        store.agents[idx].reports_to = new_parent.clone();
        store.agents[idx].updated_at = crate::now_rfc3339();
        let rec = store.agents[idx].clone();
        let wider = compute_folder_wider_than_parent(
            &store.agents,
            rec.folder.as_deref(),
            &rec.reports_to,
        );
        Ok((rec, wider))
    })?;

    Ok(json!({
        "agent": updated_agent,
        "wider_than_parent": wider_reason.is_some(),
        "wider_than_parent_reason": wider_reason,
    }))
}

/// Verify that a stored canonical folder still exists as a directory and has not been moved or
/// replaced by a symlink pointing elsewhere since owner approval.
pub(crate) fn verify_stored_folder_unchanged(stored: &str) -> Result<std::path::PathBuf, FeatureError> {
    let stored_path = Path::new(stored);
    let canon = stored_path.canonicalize().map_err(|_| FeatureError::InvalidInput {
        message: format!("working folder does not exist: {stored}"),
    })?;
    if !canon.is_dir() {
        return Err(FeatureError::InvalidInput {
            message: format!("not a folder: {}", canon.display()),
        });
    }
    if canon != stored_path {
        return Err(FeatureError::Denied {
            message: "this agent's folder has moved or been replaced; re-confirm its folder".into(),
        });
    }
    Ok(canon)
}

/// Launch a fresh `Team Management` session under `agent`'s own folder, harness, and sandbox,
/// send a bounded sanitized Hierarchy Context Header, and return the new session ID.
async fn launch_team_mgmt_session(
    state: &Arc<HostState>,
    store: &RollStore,
    agent: &AgentRecord,
    old_team_mgmt_sid: Option<&str>,
) -> Result<(String, String, String), FeatureError> {
    let target_provider = agent
        .default_provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            state
                .registry
                .specs
                .iter()
                .find(|s| s.entry.availability == wire::Availability::Ready)
                .map(|s| s.entry.id.0.as_str())
        })
        .ok_or_else(|| FeatureError::InvalidInput {
            message: "no ready agent harness available for Team Management".into(),
        })?
        .to_owned();

    let spec = state
        .spec_of(&AgentId(target_provider.clone()))
        .map_err(|why| FeatureError::InvalidInput {
            message: format!("provider '{target_provider}': {why}"),
        })?;
    if spec.entry.availability != wire::Availability::Ready {
        return Err(FeatureError::InvalidInput {
            message: format!("{} is not signed in or available yet", spec.entry.label),
        });
    }

    let bound_folder = agent
        .folder
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| FeatureError::InvalidInput {
            message: format!(
                "{} has no working folder configured; set a folder before opening Team Management",
                agent.name
            ),
        })?
        .to_owned();
    let canon = verify_stored_folder_unchanged(&bound_folder)?;
    let canon_str = canon.to_string_lossy().into_owned();
    let folder = crate::folder(&canon);
    let alias = state
        .flag_on(wire::devflags::UNIFORM_MEMORY_CAPTURE)
        .then(|| crate::agents::Alias {
            chat: crate::memory_capture::mint_pio_session_id(),
            rewind: None,
            is_new: true,
        });
    let agent_strict_comms = crate::features::teams_comms::agent_in_strict_comms_team(
        &state.state_dir,
        &agent.agent_id,
    );
    let (conn, mut entry) = AgentConnection::start_with_strict_comms(
        &spec,
        &folder,
        state.clone(),
        crate::agents::Open::New,
        alias,
        agent_strict_comms,
    )
    .await
    .map_err(|e| FeatureError::Internal { message: e.0 })?;
    entry.ran_in = state.ran_in_now(&entry.agent);
    state.remember_folder(&folder).await;
    let new_sid = entry.session_id.0.to_string();
    state.transcripts.begin(&new_sid);
    state.add_session(entry, conn).await;
    if crate::memory_capture::is_pio_session(&new_sid) {
        state.flush_sessions_now().await;
    }

    let new_sid_typed = SessionId::new(new_sid.clone());
    let title = format!("{} · Team Management", agent.name);
    state.rename(&new_sid_typed, Some(title)).await;

    let priv_ids = private_agent_ids(state, store);
    let ctx_header = render_hierarchy_context_header(&store.agents, &agent.agent_id, &priv_ids);
    let rolled_note = if old_team_mgmt_sid.is_some() {
        "This is a freshly rolled Team Management session. Prior context remains searchable in Pioneer Memory."
    } else {
        "This is your dedicated Team Management session, separate from your Operations chat and mailbox."
    };
    let init_prompt = format!(
        "{ctx_header}\n\n{rolled_note}\nReply in one short line confirming you are ready to help manage this reporting tree, without running tools or modifying files."
    );
    let mut meta = serde_json::Map::new();
    meta.insert(
        "agentChat".into(),
        json!({ "teamManagementInit": true, "agentId": agent.agent_id }),
    );
    let _ = state
        .send_system_prompt(&new_sid_typed, init_prompt, meta)
        .await;

    Ok((new_sid, canon_str, target_provider))
}

/// `hierarchy_team_mgmt_open` — Owner UI route to open (or lazily create) the agent's single
/// persistent `Team Management` session without touching `active_session_id` or mailboxes.
pub(crate) async fn handle_hierarchy_team_mgmt_open(
    state: &Arc<HostState>,
    params: &Value,
) -> Result<Value, FeatureError> {
    let agent_id = params["agent_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| FeatureError::InvalidInput {
            message: "agent_id is required".into(),
        })?;
    validate_agent_id(agent_id)?;

    let priv_mode = privacy_mode_active(state, params);
    let store = load_roll_store(&state.state_dir)?;
    let agent = store
        .agents
        .iter()
        .find(|a| a.agent_id == agent_id)
        .cloned()
        .ok_or_else(|| FeatureError::NotFound {
            message: format!("agent '{agent_id}' not found"),
        })?;
    if agent.status == AgentStatus::Retired {
        return Err(FeatureError::Conflict {
            code: Some("AGENT_RETIRED".into()),
            message: "cannot open Team Management for a retired agent".into(),
        });
    }
    if priv_mode && agent_is_in_private_project(state, &store, &agent) {
        return Err(FeatureError::Denied {
            message: "cannot open Team Management for a Private Project agent while Privacy Mode is active".into(),
        });
    }

    if let Some(ref existing_sid) = agent.team_mgmt_session_id {
        let live = state
            .sessions
            .read()
            .await
            .iter()
            .find(|s| s.session_id.0.as_ref() == existing_sid.as_str() && s.archived_at.is_none())
            .map(|s| s.state != SessionState::Idle);
        if let Some(is_running) = live {
            return Ok(json!({
                "agent_id": agent.agent_id,
                "session_id": existing_sid,
                "created": false,
                "is_running": is_running,
            }));
        }
    }

    let (new_sid, canon_folder, provider) =
        launch_team_mgmt_session(state, &store, &agent, None).await?;
    let now = crate::now_rfc3339();
    update_roll_store(&state.state_dir, |st| {
        let rec = st
            .agents
            .iter_mut()
            .find(|a| a.agent_id == agent_id)
            .ok_or_else(|| FeatureError::NotFound {
                message: format!("agent '{agent_id}' not found"),
            })?;
        rec.team_mgmt_session_id = Some(new_sid.clone());
        rec.sessions.push(AgentSessionRef {
            session_id: new_sid.clone(),
            folder: canon_folder.clone(),
            memory_id: None,
            provider: provider.clone(),
            title: format!("{} · Team Management", rec.name),
            attached_at: now.clone(),
            rolled_from_session_id: None,
            session_role: Some("team_management".into()),
        });
        rec.updated_at = now;
        Ok(())
    })?;

    Ok(json!({
        "agent_id": agent_id,
        "session_id": new_sid,
        "created": true,
        "is_running": false,
    }))
}

/// `hierarchy_team_mgmt_roll` — Owner UI route to Roll ONLY `team_mgmt_session_id`.
/// Never blocks on `active_session_id` (Operations) being busy, never overwrites `active_session_id`,
/// and never moves or touches any mailbox.
pub(crate) async fn handle_hierarchy_team_mgmt_roll(
    state: &Arc<HostState>,
    params: &Value,
) -> Result<Value, FeatureError> {
    let agent_id = params["agent_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| FeatureError::InvalidInput {
            message: "agent_id is required".into(),
        })?;
    validate_agent_id(agent_id)?;

    let priv_mode = privacy_mode_active(state, params);
    let store = load_roll_store(&state.state_dir)?;
    let agent = store
        .agents
        .iter()
        .find(|a| a.agent_id == agent_id)
        .cloned()
        .ok_or_else(|| FeatureError::NotFound {
            message: format!("agent '{agent_id}' not found"),
        })?;
    if agent.status == AgentStatus::Retired {
        return Err(FeatureError::Conflict {
            code: Some("AGENT_RETIRED".into()),
            message: "cannot roll Team Management for a retired agent".into(),
        });
    }
    if priv_mode && agent_is_in_private_project(state, &store, &agent) {
        return Err(FeatureError::Denied {
            message: "cannot roll Team Management for a Private Project agent while Privacy Mode is active".into(),
        });
    }

    let old_sid = agent.team_mgmt_session_id.clone();
    let (new_sid, canon_folder, provider) =
        launch_team_mgmt_session(state, &store, &agent, old_sid.as_deref()).await?;
    let now = crate::now_rfc3339();
    update_roll_store(&state.state_dir, |st| {
        let rec = st
            .agents
            .iter_mut()
            .find(|a| a.agent_id == agent_id)
            .ok_or_else(|| FeatureError::NotFound {
                message: format!("agent '{agent_id}' not found"),
            })?;
        rec.team_mgmt_session_id = Some(new_sid.clone());
        rec.sessions.push(AgentSessionRef {
            session_id: new_sid.clone(),
            folder: canon_folder.clone(),
            memory_id: None,
            provider: provider.clone(),
            title: format!("{} · Team Management", rec.name),
            attached_at: now.clone(),
            rolled_from_session_id: old_sid.clone(),
            session_role: Some("team_management".into()),
        });
        rec.updated_at = now;
        Ok(())
    })?;

    if let Some(ref prev) = old_sid {
        let prev_id = SessionId::new(prev.clone());
        state.archive(&prev_id, true).await;
    }

    Ok(json!({
        "agent_id": agent_id,
        "previous_session_id": old_sid,
        "session_id": new_sid,
    }))
}

/// `hierarchy_manual_apply` — Owner-only Manual tab action inside `Team Management` drawer.
/// Creates a `Ready (Unstarted)` subordinate (no harness launch, no empty mailbox), updates starter
/// prompts cleanly (picked up on next Roll, zero auto-injection), or reparents. Requires explicit
/// `acknowledge_wider_than_parent: true` whenever the manual edit widens bounds past the parent.
pub(crate) async fn handle_hierarchy_manual_apply(
    state: &Arc<HostState>,
    params: &Value,
) -> Result<Value, FeatureError> {
    let op: HierarchyProposalOp = serde_json::from_value(params["op"].clone()).map_err(|e| {
        FeatureError::InvalidInput {
            message: format!("invalid manual hierarchy op: {e}"),
        }
    })?;
    let ack_wider = params["acknowledge_wider_than_parent"]
        .as_bool()
        .unwrap_or(false);
    let snapshot = load_roll_store(&state.state_dir)?;
    let priv_ids = private_agent_ids(state, &snapshot);

    match op {
        HierarchyProposalOp::CreateSubordinate {
            name,
            role,
            parent,
            working_folder,
            harness,
            core_mission,
            standing_rules,
            ..
        } => {
            let clean_name = sanitize_single_line_data(&name, feat_roll::MAX_NAME_CHARS);
            let clean_role = role
                .as_deref()
                .map(|r| sanitize_single_line_data(r, feat_roll::MAX_ROLE_CHARS))
                .filter(|r| !r.is_empty());
            let clean_mission =
                sanitize_multiline_prose(&core_mission, feat_roll::MAX_MISSION_CHARS);
            let clean_rules =
                sanitize_multiline_prose(&standing_rules, feat_roll::MAX_RULES_CHARS);
            validate_agent_fields(
                &clean_name,
                clean_role.as_deref(),
                &clean_mission,
                &clean_rules,
            )?;

            let verified_folder = match working_folder
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(f) => Some(verify_safe_working_folder(f)?),
                None => parent
                    .parent_agent_id()
                    .and_then(|pid| snapshot.agents.iter().find(|a| a.agent_id == pid))
                    .and_then(|p| p.folder.clone()),
            };
            let verified_harness = match harness.as_deref().map(str::trim).filter(|s| !s.is_empty())
            {
                Some(h) => Some(verify_harness_enabled(state, h)?),
                None => parent
                    .parent_agent_id()
                    .and_then(|pid| snapshot.agents.iter().find(|a| a.agent_id == pid))
                    .and_then(|p| p.default_provider.clone()),
            };

            if let Some(pid) = parent.parent_agent_id() {
                let parent_priv = priv_ids.contains(pid);
                let child_priv = verified_folder
                    .as_deref()
                    .is_some_and(|f| folder_is_in_private_project(state, f));
                if parent_priv != child_priv {
                    return Err(FeatureError::Denied {
                        message: "new subordinate folder cannot cross a Private Project boundary".into(),
                    });
                }
            }

            let wider = compute_wider_than_parent(
                &snapshot.agents,
                verified_folder.as_deref(),
                verified_harness.as_deref(),
                &parent,
            );
            if let Some(ref reason) = wider {
                if !ack_wider {
                    return Err(FeatureError::Conflict {
                        code: Some("WIDER_THAN_PARENT_CONFIRM_REQUIRED".into()),
                        message: format!("Wider than parent: {reason}. Confirm to proceed."),
                    });
                }
            }

            let created = update_roll_store(&state.state_dir, |store| {
                if let Some(pid) = parent.parent_agent_id() {
                    let Some(p) = store.agents.iter().find(|a| a.agent_id == pid) else {
                        return Err(FeatureError::NotFound {
                            message: format!("parent agent '{pid}' not found"),
                        });
                    };
                    if p.status == AgentStatus::Retired {
                        return Err(FeatureError::Conflict {
                            code: Some("PARENT_AGENT_RETIRED".into()),
                            message: "retired agents cannot supervise subordinates".into(),
                        });
                    }
                }
                let mut rec = create_agent_record(
                    clean_name.clone(),
                    clean_role.clone(),
                    clean_mission.clone(),
                    clean_rules.clone(),
                    verified_folder.clone(),
                    None,
                    verified_harness.clone(),
                    crate::now_rfc3339(),
                )?;
                rec.reports_to = parent.clone();
                store.agents.push(rec.clone());
                Ok(rec)
            })?;

            Ok(json!({
                "agent": created,
                "wider_than_parent": wider.is_some(),
                "wider_than_parent_reason": wider,
            }))
        }
        HierarchyProposalOp::UpdateSubordinate {
            agent_id,
            name,
            role,
            working_folder,
            harness,
            core_mission,
            standing_rules,
        } => {
            validate_agent_id(&agent_id)?;
            let verified_folder = match working_folder
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(f) => Some(verify_safe_working_folder(f)?),
                None => None,
            };
            let verified_harness = match harness.as_deref().map(str::trim).filter(|s| !s.is_empty())
            {
                Some(h) => Some(verify_harness_enabled(state, h)?),
                None => None,
            };

            let (updated, wider) = update_roll_store(&state.state_dir, |store| {
                let idx = store
                    .agents
                    .iter()
                    .position(|a| a.agent_id == agent_id)
                    .ok_or_else(|| FeatureError::NotFound {
                        message: format!("agent '{agent_id}' not found"),
                    })?;
                if store.agents[idx].status == AgentStatus::Retired {
                    return Err(FeatureError::Conflict {
                        code: Some("AGENT_RETIRED".into()),
                        message: "cannot edit a retired agent".into(),
                    });
                }

                let next_name = name
                    .as_deref()
                    .map(|n| sanitize_single_line_data(n, feat_roll::MAX_NAME_CHARS))
                    .unwrap_or_else(|| store.agents[idx].name.clone());
                let next_role = match role {
                    Some(ref r) => {
                        let s = sanitize_single_line_data(r, feat_roll::MAX_ROLE_CHARS);
                        (!s.is_empty()).then_some(s)
                    }
                    None => store.agents[idx].role.clone(),
                };
                let next_mission = core_mission
                    .as_deref()
                    .map(|m| sanitize_multiline_prose(m, feat_roll::MAX_MISSION_CHARS))
                    .unwrap_or_else(|| store.agents[idx].core_mission.clone());
                let next_rules = standing_rules
                    .as_deref()
                    .map(|r| sanitize_multiline_prose(r, feat_roll::MAX_RULES_CHARS))
                    .unwrap_or_else(|| store.agents[idx].additional_instructions.clone());
                validate_agent_fields(
                    &next_name,
                    next_role.as_deref(),
                    &next_mission,
                    &next_rules,
                )?;

                let next_folder = verified_folder
                    .clone()
                    .or_else(|| store.agents[idx].folder.clone());
                let next_harness = verified_harness
                    .clone()
                    .or_else(|| store.agents[idx].default_provider.clone());

                if let Some(pid) = store.agents[idx].reports_to.parent_agent_id() {
                    let parent_priv = priv_ids.contains(pid);
                    let child_priv = next_folder
                        .as_deref()
                        .is_some_and(|f| folder_is_in_private_project(state, f));
                    if parent_priv != child_priv {
                        return Err(FeatureError::Denied {
                            message: "updated folder cannot cross a Private Project boundary".into(),
                        });
                    }
                }

                let wider = compute_wider_than_parent(
                    &store.agents,
                    next_folder.as_deref(),
                    next_harness.as_deref(),
                    &store.agents[idx].reports_to,
                );
                if let Some(ref reason) = wider {
                    if !ack_wider {
                        return Err(FeatureError::Conflict {
                            code: Some("WIDER_THAN_PARENT_CONFIRM_REQUIRED".into()),
                            message: format!("Wider than parent: {reason}. Confirm to proceed."),
                        });
                    }
                }

                let rec = &mut store.agents[idx];
                rec.name = next_name;
                rec.role = next_role;
                rec.core_mission = next_mission;
                rec.additional_instructions = next_rules;
                rec.folder = next_folder;
                rec.default_provider = next_harness;
                rec.instructions_revision = rec.instructions_revision.saturating_add(1);
                rec.updated_at = crate::now_rfc3339();
                Ok((rec.clone(), wider))
            })?;

            Ok(json!({
                "agent": updated,
                "wider_than_parent": wider.is_some(),
                "wider_than_parent_reason": wider,
            }))
        }
        HierarchyProposalOp::ReparentSubordinate {
            agent_id,
            new_parent,
        } => {
            handle_hierarchy_reparent(
                state,
                &json!({ "agent_id": agent_id, "new_parent": new_parent }),
            )
            .await
        }
    }
}

/// Enforce hard privilege ceiling on agent-authored proposals:
/// - No Private Project targets or folders.
/// - Every `working_folder` must stay within the requester's canonical folder (and safe paths).
/// - Every `harness` must be installed and cannot differ from requester's harness when set.
fn enforce_agent_proposal_ceiling(
    state: &HostState,
    store: &RollStore,
    requester: &AgentRecord,
    ops: &[HierarchyProposalOp],
) -> Result<(), FeatureError> {
    let priv_ids = private_agent_ids(state, store);
    if priv_ids.contains(&requester.agent_id) {
        return Err(FeatureError::Denied {
            message: "agents in Private Projects cannot submit hierarchy proposals".into(),
        });
    }
    let req_folder = requester
        .folder
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let req_harness = requester
        .default_provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    for op in ops {
        match op {
            HierarchyProposalOp::CreateSubordinate {
                working_folder,
                harness,
                parent,
                ..
            } => {
                if let Some(pid) = parent.parent_agent_id() {
                    if priv_ids.contains(pid) {
                        return Err(FeatureError::Denied {
                            message: "proposals cannot target Private Project agents".into(),
                        });
                    }
                }
                if let Some(f) = working_folder.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    let Some(rf) = req_folder else {
                        return Err(FeatureError::Denied {
                            message: "requester has no configured folder and cannot propose an explicit working_folder".into(),
                        });
                    };
                    let safe = verify_safe_working_folder(f)?;
                    if safe != f {
                        return Err(FeatureError::Conflict {
                            code: Some("STALE_PROPOSAL".into()),
                            message: "proposed folder no longer resolves to the canonical path shown in the proposal".into(),
                        });
                    }
                    if folder_is_in_private_project(state, &safe) {
                        return Err(FeatureError::Denied {
                            message: "proposals cannot target folders inside Private Projects".into(),
                        });
                    }
                    if !folder_within_parent(Some(rf), Some(&safe)) {
                        return Err(FeatureError::Denied {
                            message: "agent proposals cannot widen working_folder outside the requester's folder".into(),
                        });
                    }
                }
                if let Some(h) = harness.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let Some(rh) = req_harness else {
                        return Err(FeatureError::Denied {
                            message: "requester has no configured harness and cannot propose an explicit harness".into(),
                        });
                    };
                    let verified = verify_harness_enabled(state, h)?;
                    if verified != rh {
                        return Err(FeatureError::Denied {
                            message: format!(
                                "agent proposals cannot widen or switch harness from '{rh}' to '{verified}'; only the Owner Manual tab may change harness tier"
                            ),
                        });
                    }
                }
            }
            HierarchyProposalOp::UpdateSubordinate {
                agent_id,
                working_folder,
                harness,
                ..
            } => {
                if priv_ids.contains(agent_id) {
                    return Err(FeatureError::Denied {
                        message: "proposals cannot target Private Project agents".into(),
                    });
                }
                if let Some(f) = working_folder.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    let Some(rf) = req_folder else {
                        return Err(FeatureError::Denied {
                            message: "requester has no configured folder and cannot propose an explicit working_folder".into(),
                        });
                    };
                    let safe = verify_safe_working_folder(f)?;
                    if safe != f {
                        return Err(FeatureError::Conflict {
                            code: Some("STALE_PROPOSAL".into()),
                            message: "proposed folder no longer resolves to the canonical path shown in the proposal".into(),
                        });
                    }
                    if folder_is_in_private_project(state, &safe) {
                        return Err(FeatureError::Denied {
                            message: "proposals cannot target folders inside Private Projects".into(),
                        });
                    }
                    if !folder_within_parent(Some(rf), Some(&safe)) {
                        return Err(FeatureError::Denied {
                            message: "agent proposals cannot widen working_folder outside the requester's folder".into(),
                        });
                    }
                }
                if let Some(h) = harness.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let Some(rh) = req_harness else {
                        return Err(FeatureError::Denied {
                            message: "requester has no configured harness and cannot propose an explicit harness".into(),
                        });
                    };
                    let verified = verify_harness_enabled(state, h)?;
                    if verified != rh {
                        return Err(FeatureError::Denied {
                            message: format!(
                                "agent proposals cannot widen or switch harness from '{rh}' to '{verified}'; only the Owner Manual tab may change harness tier"
                            ),
                        });
                    }
                }
            }
            HierarchyProposalOp::ReparentSubordinate {
                agent_id,
                new_parent,
            } => {
                if priv_ids.contains(agent_id) {
                    return Err(FeatureError::Denied {
                        message: "proposals cannot reparent Private Project agents".into(),
                    });
                }
                if let Some(pid) = new_parent.parent_agent_id() {
                    if priv_ids.contains(pid) {
                        return Err(FeatureError::Denied {
                            message: "proposals cannot place agents under Private Project agents".into(),
                        });
                    }
                }
            }
        }
    }
    Ok(())
}

/// Sanitize all string fields inside a list of `HierarchyProposalOp`s.
fn sanitize_ops(ops: Vec<HierarchyProposalOp>) -> Vec<HierarchyProposalOp> {
    ops.into_iter()
        .map(|op| match op {
            HierarchyProposalOp::CreateSubordinate {
                temp_id,
                name,
                role,
                parent,
                working_folder,
                harness,
                core_mission,
                standing_rules,
            } => HierarchyProposalOp::CreateSubordinate {
                temp_id: sanitize_single_line_data(&temp_id, 64),
                name: sanitize_single_line_data(&name, feat_roll::MAX_NAME_CHARS),
                role: role
                    .map(|r| sanitize_single_line_data(&r, feat_roll::MAX_ROLE_CHARS))
                    .filter(|r| !r.is_empty()),
                parent,
                working_folder: working_folder
                    .map(|f| f.trim().to_owned())
                    .filter(|f| !f.is_empty()),
                harness: harness
                    .map(|h| h.trim().to_owned())
                    .filter(|h| !h.is_empty()),
                core_mission: sanitize_multiline_prose(&core_mission, feat_roll::MAX_MISSION_CHARS),
                standing_rules: sanitize_multiline_prose(
                    &standing_rules,
                    feat_roll::MAX_RULES_CHARS,
                ),
            },
            HierarchyProposalOp::UpdateSubordinate {
                agent_id,
                name,
                role,
                working_folder,
                harness,
                core_mission,
                standing_rules,
            } => HierarchyProposalOp::UpdateSubordinate {
                agent_id,
                name: name.map(|n| sanitize_single_line_data(&n, feat_roll::MAX_NAME_CHARS)),
                role: role.map(|r| sanitize_single_line_data(&r, feat_roll::MAX_ROLE_CHARS)),
                working_folder: working_folder
                    .map(|f| f.trim().to_owned())
                    .filter(|f| !f.is_empty()),
                harness: harness
                    .map(|h| h.trim().to_owned())
                    .filter(|h| !h.is_empty()),
                core_mission: core_mission
                    .map(|m| sanitize_multiline_prose(&m, feat_roll::MAX_MISSION_CHARS)),
                standing_rules: standing_rules
                    .map(|r| sanitize_multiline_prose(&r, feat_roll::MAX_RULES_CHARS)),
            },
            HierarchyProposalOp::ReparentSubordinate {
                agent_id,
                new_parent,
            } => HierarchyProposalOp::ReparentSubordinate {
                agent_id,
                new_parent,
            },
        })
        .collect()
}

/// MCP tool handler for `propose_subordinate_edit`.
/// Derives acting identity + `session_role` strictly from the server-bound `/mcp/<key>` session
/// (rejecting any old rolled session), enforces Private Project exclusion, Privacy Mode guard,
/// strict stored-edge subordinate scope, hard privilege ceiling, per-identity anti-spam caps,
/// and digest pinning over all ops, edges, and revisions.
pub(crate) async fn handle_mcp_propose_subordinate_edit(
    state: &Arc<HostState>,
    sender_chat_id: &str,
    args: &Value,
) -> Result<(String, Value), String> {
    if !state.flag_on(wire::devflags::AGENT_TEAMS_PREVIEW) {
        return Err("propose_subordinate_edit requires agent-teams-preview to be enabled".into());
    }
    if state.any_live_window_safe_share() {
        return Err("propose_subordinate_edit is unavailable while Privacy Mode is active".into());
    }
    let Some((requester, session_role)) =
        crate::features::teams_comms::resolve_agent_for_session_with_role(state, sender_chat_id)
    else {
        return Err(
            "propose_subordinate_edit requires an active Operations or Team Management session owned by a Registered Agent"
                .into(),
        );
    };
    if requester.status == AgentStatus::Retired {
        return Err("retired agents cannot submit hierarchy proposals".into());
    }

    let raw_ops: Vec<HierarchyProposalOp> = serde_json::from_value(args["ops"].clone())
        .map_err(|e| format!("invalid ops array for propose_subordinate_edit: {e}"))?;
    let clean_ops = sanitize_ops(raw_ops);
    let summary = sanitize_single_line_data(
        args["summary"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Proposed hierarchy update"),
        MAX_PROPOSAL_SUMMARY_CHARS,
    );

    let store_snap = load_roll_store(&state.state_dir).unwrap_or_default();
    let projects_snap = state.workspace.lock().unwrap().store.projects.clone();
    let now_ms = crate::now_ms();
    {
        let mut tracker = state.team_requests.lock().unwrap();
        tracker.check_and_record_hourly_attempt(&requester.agent_id, now_ms)?;
        tracker.check_can_submit_all(
            sender_chat_id,
            &requester.agent_id,
            &store_snap.proposals,
            &store_snap.hierarchy_proposals,
            &store_snap.roster_proposals,
            now_ms,
        )?;
    }

    let created = update_roll_store(&state.state_dir, |store| {
        let req_live = store
            .agents
            .iter()
            .find(|a| a.agent_id == requester.agent_id)
            .cloned()
            .ok_or_else(|| FeatureError::NotFound {
                message: "requester agent no longer exists".into(),
            })?;
        // Re-check session binding under lock so a rolled session loses authority immediately.
        let still_bound = req_live.active_session_id.as_deref() == Some(sender_chat_id)
            || req_live.team_mgmt_session_id.as_deref() == Some(sender_chat_id);
        if !still_bound {
            return Err(FeatureError::Denied {
                message: "this session was rolled and no longer holds proposal authority".into(),
            });
        }
        // Unconditional private-project exclusion with uniform refusal text.
        let priv_ids = private_agent_ids(state, store);
        if priv_ids.contains(&req_live.agent_id) {
            return Err(FeatureError::Denied {
                message: feat_roll::roster_proposal::UNIFORM_REFUSAL_MSG.into(),
            });
        }
        // Resolve omitted folder/harness at propose time from target parent (falling back to
        // requester) and canonicalize explicit folders so the digest and approval card pin exact values.
        let mut resolved_ops = Vec::with_capacity(clean_ops.len());
        let mut temp_folders: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut temp_harnesses: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut wider_warnings: Vec<String> = Vec::new();
        for op in &clean_ops {
            match op {
                HierarchyProposalOp::CreateSubordinate {
                    temp_id,
                    name,
                    role,
                    parent,
                    working_folder,
                    harness,
                    core_mission,
                    standing_rules,
                } => {
                    if let Some(pid) = parent.parent_agent_id() {
                        if priv_ids.contains(pid) {
                            return Err(FeatureError::Denied {
                                message: feat_roll::roster_proposal::UNIFORM_REFUSAL_MSG.into(),
                            });
                        }
                    }
                    let parent_folder = parent.parent_agent_id().and_then(|pid| {
                        store
                            .agents
                            .iter()
                            .find(|a| a.agent_id == pid)
                            .and_then(|a| a.folder.clone())
                            .or_else(|| temp_folders.get(pid).cloned().flatten())
                    });
                    let parent_harness = parent.parent_agent_id().and_then(|pid| {
                        store
                            .agents
                            .iter()
                            .find(|a| a.agent_id == pid)
                            .and_then(|a| a.default_provider.clone())
                            .or_else(|| temp_harnesses.get(pid).cloned().flatten())
                    });
                    let final_folder = working_folder
                        .as_deref()
                        .map(canonical_folder_str)
                        .or(parent_folder)
                        .or_else(|| req_live.folder.as_deref().map(canonical_folder_str));
                    // Every folder (explicit or defaulted) must reside inside a
                    // recorded non-private project unless failing the non-widening check first.
                    if let Some(ref ff) = final_folder {
                        if folder_is_in_private_project(state, ff) {
                            return Err(FeatureError::Denied {
                                message: feat_roll::roster_proposal::UNIFORM_REFUSAL_MSG.into(),
                            });
                        }
                        if let Some(ref rf) = req_live.folder.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                            if !folder_within_parent(Some(rf), Some(ff)) {
                                return Err(FeatureError::Denied {
                                    message: "agent proposals cannot widen working_folder outside the requester's folder".into(),
                                });
                            }
                        }
                        if crate::features::roster_proposal_adapter::verify_folder_in_non_private_project(&projects_snap, ff).is_err() {
                            return Err(FeatureError::Denied {
                                message: feat_roll::roster_proposal::UNIFORM_REFUSAL_MSG.into(),
                            });
                        }
                    }
                    let final_harness = harness
                        .clone()
                        .or(parent_harness)
                        .or_else(|| req_live.default_provider.clone());
                    if let Some(reason) = compute_wider_than_parent(
                        &store.agents,
                        final_folder.as_deref(),
                        final_harness.as_deref(),
                        parent,
                    ) {
                        wider_warnings.push(format!("{name}: {reason}"));
                    }
                    temp_folders.insert(temp_id.clone(), final_folder.clone());
                    temp_harnesses.insert(temp_id.clone(), final_harness.clone());
                    resolved_ops.push(HierarchyProposalOp::CreateSubordinate {
                        temp_id: temp_id.clone(),
                        name: name.clone(),
                        role: role.clone(),
                        parent: parent.clone(),
                        working_folder: final_folder,
                        harness: final_harness,
                        core_mission: core_mission.clone(),
                        standing_rules: standing_rules.clone(),
                    });
                }
                HierarchyProposalOp::UpdateSubordinate {
                    agent_id,
                    name,
                    role,
                    working_folder,
                    harness,
                    core_mission,
                    standing_rules,
                } => {
                    if priv_ids.contains(agent_id) {
                        return Err(FeatureError::Denied {
                            message: feat_roll::roster_proposal::UNIFORM_REFUSAL_MSG.into(),
                        });
                    }
                    let final_folder = working_folder.as_deref().map(canonical_folder_str);
                    if let Some(ref ff) = final_folder {
                        if folder_is_in_private_project(state, ff) {
                            return Err(FeatureError::Denied {
                                message: feat_roll::roster_proposal::UNIFORM_REFUSAL_MSG.into(),
                            });
                        }
                        if let Some(ref rf) = req_live.folder.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                            if !folder_within_parent(Some(rf), Some(ff)) {
                                return Err(FeatureError::Denied {
                                    message: "agent proposals cannot widen working_folder outside the requester's folder".into(),
                                });
                            }
                        }
                        if crate::features::roster_proposal_adapter::verify_folder_in_non_private_project(&projects_snap, ff).is_err() {
                            return Err(FeatureError::Denied {
                                message: feat_roll::roster_proposal::UNIFORM_REFUSAL_MSG.into(),
                            });
                        }
                    }
                    if let Some(target) = store.agents.iter().find(|a| a.agent_id == *agent_id) {
                        let eff_folder = final_folder.as_deref().or(target.folder.as_deref());
                        let eff_harness = harness.as_deref().or(target.default_provider.as_deref());
                        if let Some(reason) = compute_wider_than_parent(
                            &store.agents,
                            eff_folder,
                            eff_harness,
                            &target.reports_to,
                        ) {
                            wider_warnings.push(format!("{}: {reason}", target.name));
                        }
                    }
                    resolved_ops.push(HierarchyProposalOp::UpdateSubordinate {
                        agent_id: agent_id.clone(),
                        name: name.clone(),
                        role: role.clone(),
                        working_folder: final_folder,
                        harness: harness.clone(),
                        core_mission: core_mission.clone(),
                        standing_rules: standing_rules.clone(),
                    });
                }
                HierarchyProposalOp::ReparentSubordinate {
                    agent_id,
                    new_parent,
                } => {
                    if priv_ids.contains(agent_id)
                        || new_parent.parent_agent_id().is_some_and(|pid| priv_ids.contains(pid))
                    {
                        return Err(FeatureError::Denied {
                            message: feat_roll::roster_proposal::UNIFORM_REFUSAL_MSG.into(),
                        });
                    }
                    if let Some(target) = store.agents.iter().find(|a| a.agent_id == *agent_id) {
                        if let Some(reason) = compute_wider_than_parent(
                            &store.agents,
                            target.folder.as_deref(),
                            target.default_provider.as_deref(),
                            new_parent,
                        ) {
                            wider_warnings.push(format!("{}: {reason}", target.name));
                        }
                    }
                    resolved_ops.push(op.clone());
                }
            }
        }

        enforce_agent_proposal_ceiling(state, store, &req_live, &resolved_ops)?;
        let (base_revisions, base_edges) =
            validate_hierarchy_proposal(&store.agents, &req_live.agent_id, &resolved_ops)?;

        // Enforce result-based review-gate diff on legacy subordinate edits too!
        let mut sim_agents = store.agents.clone();
        for op in &resolved_ops {
            match op {
                HierarchyProposalOp::UpdateSubordinate {
                    agent_id,
                    role,
                    working_folder,
                    harness,
                    core_mission,
                    standing_rules,
                    ..
                } => {
                    if let Some(rec) = sim_agents.iter_mut().find(|a| a.agent_id == *agent_id) {
                        if let Some(r) = role {
                            rec.role = (!r.is_empty()).then(|| r.clone());
                        }
                        if let Some(m) = core_mission {
                            rec.core_mission = m.clone();
                        }
                        if let Some(s) = standing_rules {
                            rec.additional_instructions = s.clone();
                        }
                        if let Some(f) = working_folder {
                            rec.folder = Some(f.clone());
                        }
                        if let Some(h) = harness {
                            rec.default_provider = Some(h.clone());
                        }
                        rec.instructions_revision = rec.instructions_revision.saturating_add(1);
                    }
                }
                HierarchyProposalOp::ReparentSubordinate {
                    agent_id,
                    new_parent,
                } => {
                    if let Some(rec) = sim_agents.iter_mut().find(|a| a.agent_id == *agent_id) {
                        rec.reports_to = new_parent.clone();
                    }
                }
                HierarchyProposalOp::CreateSubordinate { .. } => {}
            }
        }
        let empty_mb = BTreeMap::new();
        let gate_diff = feat_roll::roster_proposal::compute_review_gate_diff(
            &store.agents,
            &store.teams,
            &empty_mb,
            &sim_agents,
            &store.teams,
            &empty_mb,
        );
        if gate_diff.alters_review_gates {
            // Never leak private team existence or names to the caller!
            let priv_proj_ids: BTreeSet<String> = state
                .workspace
                .lock()
                .unwrap()
                .store
                .projects
                .iter()
                .filter(|p| p.private)
                .map(|p| p.id.clone())
                .collect();
            let priv_team_ids: BTreeSet<String> = store
                .teams
                .iter()
                .filter(|t| {
                    priv_proj_ids.contains(&t.project_id)
                        || t.supervisor_agent_id.as_deref().is_some_and(|id| priv_ids.contains(id))
                        || t.delegate_agent_ids.iter().any(|id| priv_ids.contains(id))
                })
                .map(|t| t.team_id.clone())
                .collect();
            let touches_private_gate = !gate_diff.affected_team_ids.is_disjoint(&priv_team_ids)
                || !gate_diff.affected_agent_ids.is_disjoint(&priv_ids);
            if touches_private_gate {
                return Err(FeatureError::Denied {
                    message: feat_roll::roster_proposal::UNIFORM_REFUSAL_MSG.into(),
                });
            }
            for tid in &gate_diff.affected_team_ids {
                let allowed = store
                    .teams
                    .iter()
                    .find(|t| t.team_id == *tid)
                    .is_some_and(|t| t.allow_review_removal_proposals);
                if !allowed {
                    return Err(FeatureError::Denied {
                        message: "Cannot modify a protected review gate unless the Owner enables review-removal proposals on that team.".into(),
                    });
                }
            }
        }
        let digest = compute_hierarchy_proposal_digest(
            &req_live.agent_id,
            session_role,
            &summary,
            &resolved_ops,
            &base_revisions,
            &base_edges,
        );
        let proposal = HierarchyProposal {
            proposal_id: mint_hierarchy_proposal_id(),
            requester_agent_id: req_live.agent_id.clone(),
            requester_session_id: sender_chat_id.to_owned(),
            session_role: session_role.to_owned(),
            summary: summary.clone(),
            ops: resolved_ops,
            base_revisions,
            base_edges,
            wider_than_parent_warnings: wider_warnings,
            digest,
            status: ProposalStatus::Pending,
            created_at: crate::now_rfc3339(),
            decided_at: None,
            decided_by: None,
        };
        store.hierarchy_proposals.push(proposal.clone());
        Ok(proposal)
    })
    .map_err(|e| match e {
        FeatureError::Denied { message }
            if message == feat_roll::roster_proposal::UNIFORM_REFUSAL_MSG =>
        {
            message
        }
        other => other.to_string(),
    })?;

    state
        .team_requests
        .lock()
        .unwrap()
        .record_submitted(sender_chat_id, &created.proposal_id);
    state.roster_changed();

    Ok((
        format!(
            "Hierarchy proposal {} queued for Owner approval (digest {}, {} op(s)). No changes have been applied yet.",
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
        }),
    ))
}

/// `hierarchy_proposal_decide` — Owner UI route to approve or decline a pending `HierarchyProposal`.
/// Re-validates digest, base revisions, base edges, strict subordinate scope, acyclicity, Private
/// Project exclusion, and hard privilege ceiling atomically under lock. Fails with `STALE_PROPOSAL`
/// if anything changed on disk since the proposal was drafted.
pub(crate) async fn handle_hierarchy_proposal_decide(
    state: &Arc<HostState>,
    params: &Value,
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

    let (decided_prop, created_ids) = update_roll_store(&state.state_dir, |store| {
        let p_idx = store
            .hierarchy_proposals
            .iter()
            .position(|p| p.proposal_id == proposal_id)
            .ok_or_else(|| FeatureError::NotFound {
                message: format!("proposal '{proposal_id}' not found"),
            })?;
        let prop = store.hierarchy_proposals[p_idx].clone();
        if prop.status != ProposalStatus::Pending {
            return Err(FeatureError::Conflict {
                code: Some("PROPOSAL_ALREADY_DECIDED".into()),
                message: "proposal has already been decided".into(),
            });
        }
        if decision == "decline" {
            store.hierarchy_proposals[p_idx].status = ProposalStatus::Rejected;
            store.hierarchy_proposals[p_idx].decided_at = Some(crate::now_rfc3339());
            store.hierarchy_proposals[p_idx].decided_by = Some("owner".into());
            return Ok((store.hierarchy_proposals[p_idx].clone(), Vec::new()));
        }

        let recomputed_digest = compute_hierarchy_proposal_digest(
            &prop.requester_agent_id,
            &prop.session_role,
            &prop.summary,
            &prop.ops,
            &prop.base_revisions,
            &prop.base_edges,
        );
        if expected_digest.is_empty()
            || expected_digest != prop.digest
            || expected_digest != recomputed_digest
        {
            return Err(FeatureError::Conflict {
                code: Some("STALE_PROPOSAL".into()),
                message: "proposal digest does not match what you reviewed; refresh and re-review before approving".into(),
            });
        }
        // Re-verify base revisions and base edges so external edits or reparents never silently apply.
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
                        "agent '{}' changed since this proposal was drafted; refresh and re-review before approving",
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
                        "reporting edge for '{}' changed since this proposal was drafted; refresh and re-review before approving",
                        rec.name
                    ),
                });
            }
        }

        let requester = store
            .agents
            .iter()
            .find(|a| a.agent_id == prop.requester_agent_id)
            .cloned()
            .ok_or_else(|| FeatureError::Conflict {
                code: Some("STALE_PROPOSAL".into()),
                message: "requester agent no longer exists".into(),
            })?;
        // Re-validate scope, acyclicity, Private Project exclusion, and hard privilege ceiling.
        enforce_agent_proposal_ceiling(state, store, &requester, &prop.ops)?;
        let _ = validate_hierarchy_proposal(&store.agents, &requester.agent_id, &prop.ops)?;

        let now = crate::now_rfc3339();
        let mut temp_to_real: BTreeMap<String, String> = BTreeMap::new();
        let mut created_ids = Vec::new();
        for op in &prop.ops {
            match op {
                HierarchyProposalOp::CreateSubordinate {
                    temp_id,
                    name,
                    role,
                    parent,
                    working_folder,
                    harness,
                    core_mission,
                    standing_rules,
                } => {
                    let resolved_parent = match parent {
                        ReportsTo::Agent { agent_id } => ReportsTo::Agent {
                            agent_id: temp_to_real
                                .get(agent_id)
                                .cloned()
                                .unwrap_or_else(|| agent_id.clone()),
                        },
                        other => other.clone(),
                    };
                    let folder = working_folder.clone();
                    let provider = harness
                        .clone()
                        .or_else(|| requester.default_provider.clone());
                    let mut rec = create_agent_record(
                        name.clone(),
                        role.clone(),
                        core_mission.clone(),
                        standing_rules.clone(),
                        folder,
                        None,
                        provider,
                        now.clone(),
                    )?;
                    rec.reports_to = resolved_parent;
                    temp_to_real.insert(temp_id.clone(), rec.agent_id.clone());
                    created_ids.push(rec.agent_id.clone());
                    store.agents.push(rec);
                }
                HierarchyProposalOp::UpdateSubordinate {
                    agent_id,
                    name,
                    role,
                    working_folder,
                    harness,
                    core_mission,
                    standing_rules,
                } => {
                    let rec = store
                        .agents
                        .iter_mut()
                        .find(|a| a.agent_id == *agent_id)
                        .ok_or_else(|| FeatureError::NotFound {
                            message: format!("agent '{agent_id}' not found"),
                        })?;
                    if let Some(n) = name {
                        rec.name = n.clone();
                    }
                    if let Some(r) = role {
                        rec.role = (!r.is_empty()).then(|| r.clone());
                    }
                    if let Some(m) = core_mission {
                        rec.core_mission = m.clone();
                    }
                    if let Some(s) = standing_rules {
                        rec.additional_instructions = s.clone();
                    }
                    if let Some(f) = working_folder {
                        rec.folder = Some(f.clone());
                    }
                    if let Some(h) = harness {
                        rec.default_provider = Some(h.clone());
                    }
                    rec.instructions_revision = rec.instructions_revision.saturating_add(1);
                    rec.updated_at = now.clone();
                }
                HierarchyProposalOp::ReparentSubordinate {
                    agent_id,
                    new_parent,
                } => {
                    let resolved_parent = match new_parent {
                        ReportsTo::Agent { agent_id: pid } => ReportsTo::Agent {
                            agent_id: temp_to_real
                                .get(pid)
                                .cloned()
                                .unwrap_or_else(|| pid.clone()),
                        },
                        other => other.clone(),
                    };
                    let rec = store
                        .agents
                        .iter_mut()
                        .find(|a| a.agent_id == *agent_id)
                        .ok_or_else(|| FeatureError::NotFound {
                            message: format!("agent '{agent_id}' not found"),
                        })?;
                    rec.reports_to = resolved_parent;
                    rec.updated_at = now.clone();
                }
            }
        }

        // Final acyclicity assertion over resulting graph.
        validate_hierarchy_acyclic(&store.agents, &[])?;

        store.hierarchy_proposals[p_idx].status = ProposalStatus::Approved;
        store.hierarchy_proposals[p_idx].decided_at = Some(now);
        store.hierarchy_proposals[p_idx].decided_by = Some("owner".into());
        Ok((store.hierarchy_proposals[p_idx].clone(), created_ids))
    })?;

    {
        let mut tracker = state.team_requests.lock().unwrap();
        if decision == "approve" {
            tracker.record_approval(&decided_prop.requester_agent_id);
        } else {
            tracker.record_refusal(&decided_prop.requester_agent_id, crate::now_ms());
        }
    }

    let _ = direct_report_count;
    let _ = is_strict_subordinate;

    Ok(json!({
        "proposal": decided_prop,
        "created_agent_ids": created_ids,
    }))
}

// ---------------------------------------------------------------------------
// Read-only `org_inventory` MCP tool (Team Management sessions only)
// ---------------------------------------------------------------------------

const MAX_ORG_INVENTORY_AGENTS: usize = 256;
const MAX_ORG_INVENTORY_TEAMS: usize = 64;
const MAX_ORG_INVENTORY_MAILBOXES: usize = 256;
const MAX_ORG_INVENTORY_PROJECTS: usize = 64;
const MAX_ORG_INVENTORY_CHECK_SLUGS: usize = 32;
const MAX_ORG_INVENTORY_BYTES: usize = 128 * 1024;
const MAX_MISSION_PREVIEW_CHARS: usize = 200;

/// Strict mailbox slug grammar: lowercase ASCII letters, digits, and hyphens,
/// bounded to 1..=40, no leading/trailing `-`, and refusing reserved names `done`, `archive`, `tmp`.
fn is_strict_mailbox_slug(raw: &str) -> bool {
    feat_roll::roster_proposal::is_strict_roster_slug(raw)
}

struct OrgInventorySnapshot {
    sessions: Vec<wire::SessionEntry>,
    projects: Vec<wire::Project>,
    mailboxes: Vec<crate::mail::Mailbox>,
    ledger: std::collections::HashMap<String, crate::mail::Entry>,
    store: RollStore,
}

impl OrgInventorySnapshot {
    /// Capture one consistent, non-overlapping snapshot across sessions, workspace projects,
    /// mailboxes, and the agent roster (one snapshot decides caller and visibility).
    async fn capture(state: &HostState) -> Result<Self, String> {
        let sessions = state.sessions.read().await.clone();
        let projects = state.workspace.lock().unwrap().store.projects.clone();
        let (mailboxes, ledger) = {
            let r = state.mail.lock().unwrap();
            (r.mailboxes.clone(), r.ledger.clone())
        };
        let store = load_roll_store(&state.state_dir)
            .map_err(|e| format!("failed to load agent roster: {e}"))?;
        Ok(Self {
            sessions,
            projects,
            mailboxes,
            ledger,
            store,
        })
    }

    fn private_project_ids(&self) -> BTreeSet<String> {
        self.projects
            .iter()
            .filter(|p| p.private)
            .map(|p| p.id.clone())
            .collect()
    }

    fn private_project_folders(&self) -> Vec<std::path::PathBuf> {
        self.projects
            .iter()
            .filter(|p| p.private)
            .flat_map(|p| p.folders.iter())
            .map(|f| crate::sandbox::resolve_path_strict(Path::new(f)))
            .collect()
    }

    fn folder_is_private(&self, priv_folders: &[std::path::PathBuf], raw: &str) -> bool {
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

    fn chat_is_private(&self, priv_folders: &[std::path::PathBuf], chat_id: &str) -> bool {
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
        priv_folders: &[std::path::PathBuf],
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
                "org_inventory requires an active Team Management session owned by a Registered Agent"
                    .into(),
            );
        };
        if caller.status != AgentStatus::Active {
            return Err("only Active Registered Agents may call org_inventory".into());
        }
        if priv_agent_ids.contains(&caller.agent_id) {
            return Err("org_inventory is unavailable for Private Project agents".into());
        }
        // Calling Team Management session must exist and must not be archived, and if the
        // agent has an active Operations session in `sessions`, it must not be archived either.
        let Some(tm_sess) = self
            .sessions
            .iter()
            .find(|s| s.session_id.0.as_ref() == sender_chat_id)
        else {
            return Err("org_inventory requires a live Team Management session".into());
        };
        if tm_sess.archived_at.is_some() {
            return Err("archived sessions cannot call org_inventory".into());
        }
        if let Some(active_sid) = caller.active_session_id.as_deref() {
            if self
                .sessions
                .iter()
                .find(|s| s.session_id.0.as_ref() == active_sid)
                .is_some_and(|s| s.archived_at.is_some())
            {
                return Err("archived agents cannot call org_inventory".into());
            }
        }
        Ok(caller)
    }

    fn public_project_ids_for(&self, chat_id: Option<&str>, folder: Option<&str>) -> Vec<String> {
        let canon = folder
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(canonical_folder_str);
        let mut ids: Vec<String> = self
            .projects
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
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }
}

pub(crate) fn session_model_id_public(sess: &wire::SessionEntry) -> Option<String> {
    session_model_id(sess)
}

fn session_model_id(sess: &wire::SessionEntry) -> Option<String> {
    let opts = sess.config_options.as_deref()?;
    let opt = opts
        .iter()
        .find(|o| o.category.as_ref() == Some(&SessionConfigOptionCategory::Model))?;
    let val = crate::agents::current_value(opt)?;
    let clean = sanitize_single_line_data(&val, 80);
    (!clean.is_empty()).then_some(clean)
}

#[derive(Clone)]
struct VisibleMailboxRecord {
    slug: String,
    aliases: Vec<String>,
    status: &'static str,
    owner_agent_id: Option<String>,
    owner_chat_id: Option<String>,
    paused: bool,
    unread_count: usize,
}

/// Predicate shared by `tools/list` and `tools/call` to decide whether `sender_chat_id`
/// may see and invoke `org_inventory`.
pub(crate) async fn can_use_org_inventory(state: &HostState, sender_chat_id: &str) -> bool {
    if !state.flag_on(wire::devflags::AGENT_TEAMS_PREVIEW) {
        return false;
    }
    if state.any_live_window_safe_share() {
        return false;
    }
    let Ok(snap) = OrgInventorySnapshot::capture(state).await else {
        return false;
    };
    let priv_proj_ids = snap.private_project_ids();
    let priv_folders = snap.private_project_folders();
    let priv_agent_ids = snap.private_agent_ids(&priv_proj_ids, &priv_folders);
    snap.resolve_active_team_mgmt_caller(sender_chat_id, &priv_agent_ids)
        .is_ok()
}

/// MCP tool handler for read-only `org_inventory`.
///
/// Enforces:
/// - `agent-teams-preview` ON and Privacy Mode OFF
/// - Strictly Active, non-archived, non-private Registered Agent's live `team_mgmt_session_id`
/// - Single snapshot for both caller resolution and inventory assembly
/// - Unconditional Private Project exclusion with zero omission counts
/// - Zero unrecorded on-disk `to-*` directory listings; fail-closed unresolvable `Mailbox` omission
/// - Optional `check_slugs` (`<=16`, strict grammar) reusing dirfd-pinned `crate::mail::boxes`
/// - Filter -> deterministic sort -> count + byte-size cap
pub(crate) async fn handle_mcp_org_inventory(
    state: &Arc<HostState>,
    sender_chat_id: &str,
    args: &Value,
) -> Result<(String, Value), String> {
    if !state.flag_on(wire::devflags::AGENT_TEAMS_PREVIEW) {
        return Err("org_inventory requires agent-teams-preview to be enabled".into());
    }
    if state.any_live_window_safe_share() {
        return Err("org_inventory is unavailable while Privacy Mode is active".into());
    }

    let include_archived = args
        .get("include_archived")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let include_prompts = args
        .get("include_prompts")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    // Validate optional `check_slugs` up front.
    let check_slugs: Option<Vec<String>> = match args.get("check_slugs") {
        None | Some(Value::Null) => None,
        Some(Value::Array(arr)) => {
            if arr.len() > MAX_ORG_INVENTORY_CHECK_SLUGS {
                return Err(format!(
                    "check_slugs accepts at most {MAX_ORG_INVENTORY_CHECK_SLUGS} slugs"
                ));
            }
            let mut slugs = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str() else {
                    return Err("check_slugs entries must be strings".into());
                };
                if !is_strict_mailbox_slug(s) {
                    return Err(format!(
                        "invalid mailbox slug '{s}' in check_slugs (expected lowercase letters, digits, hyphens)"
                    ));
                }
                slugs.push(s.to_owned());
            }
            slugs.sort();
            slugs.dedup();
            Some(slugs)
        }
        Some(_) => return Err("check_slugs must be an array of mailbox slug strings".into()),
    };

    // Single snapshot decides both caller identity and everything they can see.
    let snap = OrgInventorySnapshot::capture(state).await?;
    let priv_proj_ids = snap.private_project_ids();
    let priv_folders = snap.private_project_folders();
    let priv_agent_ids = snap.private_agent_ids(&priv_proj_ids, &priv_folders);
    let priv_team_ids: BTreeSet<String> = snap
        .store
        .teams
        .iter()
        .filter(|t| priv_proj_ids.contains(&t.project_id))
        .map(|t| t.team_id.clone())
        .collect();

    let caller = snap.resolve_active_team_mgmt_caller(sender_chat_id, &priv_agent_ids)?;
    let is_primary = snap.store.primary_agent_id.as_deref() == Some(caller.agent_id.as_str());
    let scope = if is_primary {
        "org_non_private"
    } else {
        "subtree"
    };

    let sessions_by_id: BTreeMap<&str, &wire::SessionEntry> = snap
        .sessions
        .iter()
        .map(|s| (s.session_id.0.as_ref(), s))
        .collect();
    let agents_by_id: BTreeMap<&str, &AgentRecord> = snap
        .store
        .agents
        .iter()
        .map(|a| (a.agent_id.as_str(), a))
        .collect();

    // 1. Classify all recorded Mailboxes with unconditional Private Project & unresolvable
    // exclusion. Never scans or lists unrecorded on-disk `to-*` folders.
    let mut visible_mailboxes_all: Vec<VisibleMailboxRecord> = Vec::new();
    for m in &snap.mailboxes {
        if !is_strict_mailbox_slug(&m.name) {
            continue;
        }
        let owner_agent = m
            .owner_agent_id
            .as_deref()
            .and_then(|aid| agents_by_id.get(aid).copied())
            .or_else(|| {
                (!m.chat.is_empty()).then(|| {
                    snap.store.agents.iter().find(|a| {
                        a.active_session_id.as_deref() == Some(m.chat.as_str())
                            || a.team_mgmt_session_id.as_deref() == Some(m.chat.as_str())
                    })
                })?
            });
        let owner_sess = (!m.chat.is_empty())
            .then(|| sessions_by_id.get(m.chat.as_str()).copied())
            .flatten();

        // Private check across owner agent, chat membership, session folder, agent folder,
        // and every recorded `alias_origin_folder`.
        if owner_agent.is_some_and(|a| priv_agent_ids.contains(&a.agent_id)) {
            continue;
        }
        if !m.chat.is_empty() && snap.chat_is_private(&priv_folders, &m.chat) {
            continue;
        }
        if owner_sess.is_some_and(|s| snap.folder_is_private(&priv_folders, &s.folder.path)) {
            continue;
        }
        if m.alias_origin_folder
            .values()
            .any(|f| snap.folder_is_private(&priv_folders, f))
        {
            continue;
        }

        // fail-closed unresolvable rule: if neither an existing non-private Registered
        // Agent nor an existing non-private session nor a verified non-private primary origin
        // folder proves this mailbox is non-private, OMIT it completely (never "orphaned").
        let primary_origin_verified_non_private = m
            .alias_origin_folder
            .get(&m.name)
            .map(|f| f.trim())
            .filter(|f| !f.is_empty())
            .is_some_and(|f| !snap.folder_is_private(&priv_folders, f));
        if owner_agent.is_none() && owner_sess.is_none() && !primary_origin_verified_non_private {
            continue;
        }

        let mut aliases: Vec<String> = m
            .aliases
            .iter()
            .filter(|alias| is_strict_mailbox_slug(alias))
            .filter(|alias| {
                // require a verified non-private recorded origin folder for every alias.
                m.alias_origin_folder
                    .get(*alias)
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|f| !f.is_empty())
                    .is_some_and(|f| !snap.folder_is_private(&priv_folders, f))
            })
            .cloned()
            .collect();
        aliases.sort();
        aliases.dedup();

        let status = match (owner_sess, owner_agent) {
            (Some(s), _) if s.archived_at.is_none() => "live",
            (Some(_), _) => "archived",
            (None, Some(a)) if a.status == AgentStatus::Active => "reserved",
            (None, _) => "orphaned",
        };

        // Integer `unread_count` from pinned dirfd `O_NOFOLLOW` regular `.md` count +
        // Gateway ledger pending count on verified non-private recorded mailboxes ONLY.
        // Never opens message files; drops `done_count` completely.
        let mut disk_unread =
            crate::mail::count_unread_md_beneath(&state.mail_cfg.folder, &format!("to-{}", m.name));
        for al in &aliases {
            disk_unread +=
                crate::mail::count_unread_md_beneath(&state.mail_cfg.folder, &format!("to-{al}"));
        }
        let primary_prefix = format!("to-{}/", m.name);
        let ledger_unread = snap
            .ledger
            .iter()
            .filter(|(k, e)| {
                let matches_box = k.starts_with(&primary_prefix)
                    || aliases
                        .iter()
                        .any(|al| k.starts_with(&format!("to-{al}/")));
                matches_box && matches!(e.state.as_str(), "queued" | "waiting" | "held")
            })
            .count();
        let unread_count = disk_unread.max(ledger_unread);

        visible_mailboxes_all.push(VisibleMailboxRecord {
            slug: m.name.clone(),
            aliases,
            status,
            owner_agent_id: owner_agent.map(|a| a.agent_id.clone()),
            owner_chat_id: (!m.chat.is_empty()).then(|| m.chat.clone()),
            paused: m.paused,
            unread_count,
        });
    }

    // 2. Visible non-private Teams (caller-scoped; requires an existing non-private project).
    let public_proj_ids: BTreeSet<&str> = snap
        .projects
        .iter()
        .filter(|p| !p.private)
        .map(|p| p.id.as_str())
        .collect();
    let visible_team_records: Vec<&TeamRecord> = snap
        .store
        .teams
        .iter()
        .filter(|t| public_proj_ids.contains(t.project_id.as_str()) && !priv_team_ids.contains(&t.team_id))
        .filter(|t| {
            is_primary
                || t.supervisor_agent_id.as_deref() == Some(caller.agent_id.as_str())
                || t.parent_agent_id.as_deref() == Some(caller.agent_id.as_str())
        })
        .collect();
    let visible_team_ids: BTreeSet<&str> = visible_team_records
        .iter()
        .map(|t| t.team_id.as_str())
        .collect();

    // Non-private agent slice used for BOTH subtree membership and prompt-visibility ancestry
    // so a hidden private intermediate agent can never be inferred by a subordinate supervisor
    // or alter prompt visibility as a side-channel.
    let non_private_agents: Vec<AgentRecord> = snap
        .store
        .agents
        .iter()
        .filter(|a| !priv_agent_ids.contains(&a.agent_id))
        .cloned()
        .collect();

    // 3. Visible non-private Registered Agents (filter BEFORE sort/cap).
    let mut visible_reg_agents: Vec<&AgentRecord> = snap
        .store
        .agents
        .iter()
        .filter(|a| !priv_agent_ids.contains(&a.agent_id))
        .filter(|a| {
            if is_primary {
                true
            } else {
                a.agent_id == caller.agent_id
                    || is_strict_subordinate(&non_private_agents, &caller.agent_id, &a.agent_id)
                    || a.team_id
                        .as_deref()
                        .is_some_and(|tid| visible_team_ids.contains(tid))
            }
        })
        .filter(|a| {
            if include_archived {
                return true;
            }
            if a.status == AgentStatus::Retired {
                return false;
            }
            a.active_session_id
                .as_deref()
                .and_then(|sid| sessions_by_id.get(sid))
                .is_none_or(|s| s.archived_at.is_none())
        })
        .collect();
    visible_reg_agents.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
    let visible_agent_id_set: BTreeSet<&str> = visible_reg_agents
        .iter()
        .map(|a| a.agent_id.as_str())
        .collect();

    // Map agent_id -> its visible non-private mailbox bindings.
    let mut mailboxes_by_agent: BTreeMap<&str, Vec<&VisibleMailboxRecord>> = BTreeMap::new();
    for mb in &visible_mailboxes_all {
        if let Some(ref aid) = mb.owner_agent_id {
            mailboxes_by_agent.entry(aid.as_str()).or_default().push(mb);
        }
    }

    let mut agent_entries: Vec<(String, Value)> = Vec::new();
    let mut referenced_project_ids: BTreeSet<String> = BTreeSet::new();

    for a in &visible_reg_agents {
        let active_sess = a
            .active_session_id
            .as_deref()
            .and_then(|sid| sessions_by_id.get(sid).copied());
        let (status_str, session_state_str) = if a.status == AgentStatus::Retired {
            ("retired", "archived")
        } else if let Some(s) = active_sess {
            if s.archived_at.is_some() {
                ("archived", "archived")
            } else if s.state == SessionState::Working {
                ("active", "working")
            } else {
                ("active", "idle")
            }
        } else {
            ("active", "unstarted")
        };

        // Strip any `reports_to` edge pointing to a private agent (or an out-of-scope agent
        // for subordinate supervisors) so descendants show zero trace of hidden private agents.
        let effective_reports_to = match &a.reports_to {
            ReportsTo::Agent { agent_id }
                if priv_agent_ids.contains(agent_id)
                    || (!is_primary && !visible_agent_id_set.contains(agent_id.as_str())) =>
            {
                ReportsTo::Unplaced
            }
            other => other.clone(),
        };
        let unplaced = effective_reports_to.is_unplaced();
        let is_agent_primary = snap.store.primary_agent_id.as_deref() == Some(a.agent_id.as_str())
            && a.status != AgentStatus::Retired;

        let folder_clean = a
            .folder
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(canonical_folder_str)
            .or_else(|| {
                active_sess
                    .map(|s| s.folder.path.trim())
                    .filter(|s| !s.is_empty())
                    .map(canonical_folder_str)
            });
        let project_ids =
            snap.public_project_ids_for(a.active_session_id.as_deref(), folder_clean.as_deref());
        for pid in &project_ids {
            referenced_project_ids.insert(pid.clone());
        }

        let team_id_visible = a
            .team_id
            .as_deref()
            .filter(|tid| !priv_team_ids.contains(*tid))
            .filter(|tid| is_primary || visible_team_ids.contains(*tid))
            .map(str::to_owned);

        let mut agent_mbs: Vec<Value> = mailboxes_by_agent
            .get(a.agent_id.as_str())
            .map(|list| {
                let mut sorted: Vec<&VisibleMailboxRecord> = list.clone();
                sorted.sort_by(|x, y| x.slug.cmp(&y.slug));
                sorted
                    .into_iter()
                    .map(|mb| {
                        json!({
                            "slug": mb.slug,
                            "aliases": mb.aliases,
                            "status": mb.status,
                            "paused": mb.paused,
                            "unread_count": mb.unread_count,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        // If agent has a reserved `.mailbox` slug without a Mailbox record yet (valid grammar),
        // reflect it as reserved.
        if let Some(slug) = a.mailbox.as_deref().filter(|s| is_strict_mailbox_slug(s)) {
            let already = agent_mbs
                .iter()
                .any(|v| v["slug"].as_str() == Some(slug));
            if !already {
                agent_mbs.push(json!({
                    "slug": slug,
                    "aliases": [],
                    "status": if a.status == AgentStatus::Active { "reserved" } else { "orphaned" },
                    "paused": false,
                    "unread_count": 0,
                }));
            }
        }

        let harness = a
            .default_provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| sanitize_single_line_data(s, 64))
            .or_else(|| active_sess.map(|s| sanitize_single_line_data(&s.agent.0, 64)));
        let model = active_sess.and_then(session_model_id);
        let role_clean = a
            .role
            .as_deref()
            .map(|r| sanitize_single_line_data(r, 80))
            .filter(|r| !r.is_empty());
        let owns_clean = (!a.owns_summary.trim().is_empty())
            .then(|| sanitize_single_line_data(&a.owns_summary, 160));
        let mission_preview = (!a.core_mission.trim().is_empty())
            .then(|| sanitize_single_line_data(&a.core_mission, MAX_MISSION_PREVIEW_CHARS));

        // Drop `team_mgmt_chat_id` and `chat_id` for Registered Agents;
        // restrict full `include_prompts` strictly to self + strict non-private subordinates so
        // inserting a hidden private parent never changes prompt visibility as a side-channel.
        let can_see_prompts = include_prompts
            && (a.agent_id == caller.agent_id
                || is_strict_subordinate(&non_private_agents, &caller.agent_id, &a.agent_id));

        // Safe icon projection (`{kind, value}`, preset/emoji/sha id ONLY — never raw path!).
        let icon_json = match &a.icon {
            None => json!({ "kind": "agent", "value": Value::Null }),
            Some(feat_roll::AgentIcon::Emoji(e)) => json!({ "kind": "emoji", "value": e }),
            Some(feat_roll::AgentIcon::Picture(rel)) => {
                let id = wire::icon::picture_sha(rel).unwrap_or("custom");
                json!({ "kind": "picture", "value": id })
            }
        };
        let merged_handles: Vec<&str> = a
            .merged_history_handles
            .iter()
            .map(String::as_str)
            .filter(|h| is_strict_mailbox_slug(h))
            .collect();
        let has_team_mgmt_session = a
            .team_mgmt_session_id
            .as_deref()
            .and_then(|sid| sessions_by_id.get(sid))
            .is_some_and(|s| s.archived_at.is_none());
        let session_pedigree = json!({
            "session_count": a.sessions.len(),
            "active_session_exists": active_sess.is_some_and(|s| s.archived_at.is_none()),
            "has_team_mgmt_session": has_team_mgmt_session,
        });

        let mut row = serde_json::Map::new();
        row.insert("agent_id".into(), json!(a.agent_id));
        row.insert("name".into(), json!(sanitize_single_line_data(&a.name, 80)));
        row.insert("icon".into(), icon_json);
        row.insert("is_registered_agent".into(), json!(true));
        row.insert("is_primary".into(), json!(is_agent_primary));
        row.insert("unplaced".into(), json!(unplaced));
        row.insert("status".into(), json!(status_str));
        row.insert("session_state".into(), json!(session_state_str));
        row.insert("session_pedigree".into(), session_pedigree);
        row.insert("project_ids".into(), json!(project_ids));
        row.insert("team_id".into(), json!(team_id_visible));
        row.insert("reports_to".into(), json!(effective_reports_to));
        row.insert("harness".into(), json!(harness));
        row.insert("model".into(), json!(model));
        row.insert("folder".into(), json!(folder_clean));
        row.insert("mailboxes".into(), json!(agent_mbs));
        row.insert("merged_history_handles".into(), json!(merged_handles));
        row.insert("role".into(), json!(role_clean));
        row.insert("owns_summary".into(), json!(owns_clean));
        row.insert("mission_summary".into(), json!(mission_preview));
        row.insert(
            "instructions_revision".into(),
            json!(a.instructions_revision),
        );
        if can_see_prompts {
            row.insert(
                "core_mission".into(),
                json!(sanitize_multiline_prose(&a.core_mission, MAX_MISSION_CHARS)),
            );
            row.insert(
                "additional_instructions".into(),
                json!(sanitize_multiline_prose(
                    &a.additional_instructions,
                    MAX_RULES_CHARS
                )),
            );
        }

        agent_entries.push((format!("0:{}", a.agent_id), Value::Object(row)));
    }

    // 4. Visible non-private plain mailbox-holding chats (Primary Agent ONLY).
    if is_primary {
        let mut plain_chat_mailboxes: BTreeMap<&str, Vec<&VisibleMailboxRecord>> = BTreeMap::new();
        for mb in &visible_mailboxes_all {
            if mb.owner_agent_id.is_some() {
                continue;
            }
            let Some(cid) = mb.owner_chat_id.as_deref() else {
                continue;
            };
            plain_chat_mailboxes.entry(cid).or_default().push(mb);
        }

        for (cid, mut mbs) in plain_chat_mailboxes {
            let Some(sess) = sessions_by_id.get(cid).copied() else {
                continue;
            };
            if !include_archived && sess.archived_at.is_some() {
                continue;
            }
            let folder_clean = (!sess.folder.path.trim().is_empty())
                .then(|| canonical_folder_str(&sess.folder.path));
            let project_ids = snap.public_project_ids_for(Some(cid), folder_clean.as_deref());
            // fail closed on plain chats with neither a non-empty folder nor a verified public project.
            if folder_clean.is_none() && project_ids.is_empty() {
                continue;
            }
            for pid in &project_ids {
                referenced_project_ids.insert(pid.clone());
            }
            mbs.sort_by(|x, y| x.slug.cmp(&y.slug));
            let mb_json: Vec<Value> = mbs
                .into_iter()
                .map(|mb| {
                    json!({
                        "slug": mb.slug,
                        "aliases": mb.aliases,
                        "status": mb.status,
                        "paused": mb.paused,
                        "unread_count": mb.unread_count,
                    })
                })
                .collect();
            let (status_str, session_state_str) = if sess.archived_at.is_some() {
                ("archived", "archived")
            } else if sess.state == SessionState::Working {
                ("active", "working")
            } else {
                ("active", "idle")
            };
            let display = sanitize_single_line_data(&sess.shown_name(), 80);
            agent_entries.push((
                format!("1:{cid}"),
                json!({
                    "agent_id": Value::Null,
                    "chat_id": cid,
                    "name": display,
                    "is_registered_agent": false,
                    "is_primary": false,
                    "unplaced": true,
                    "status": status_str,
                    "session_state": session_state_str,
                    "project_ids": project_ids,
                    "team_id": Value::Null,
                    "reports_to": Value::Null,
                    "harness": sanitize_single_line_data(&sess.agent.0, 64),
                    "model": session_model_id(sess),
                    "folder": folder_clean,
                    "mailboxes": mb_json,
                    "role": Value::Null,
                    "owns_summary": Value::Null,
                    "mission_summary": Value::Null,
                    "instructions_revision": Value::Null,
                }),
            ));
        }
    }

    // 5. Build filtered Teams JSON (stripping ALL private references).
    let mut team_entries: Vec<(String, Value)> = Vec::new();
    for t in &visible_team_records {
        referenced_project_ids.insert(t.project_id.clone());
        let supervisor_id = t
            .supervisor_agent_id
            .as_deref()
            .filter(|id| !priv_agent_ids.contains(*id));
        let parent_id = t
            .parent_agent_id
            .as_deref()
            .filter(|id| !priv_agent_ids.contains(*id));
        let mut delegates: Vec<&str> = t
            .delegate_agent_ids
            .iter()
            .map(String::as_str)
            .filter(|id| !priv_agent_ids.contains(*id))
            .collect();
        delegates.sort();
        delegates.dedup();

        let filtered_reports_to: BTreeMap<&str, &str> = t
            .reports_to
            .iter()
            .filter(|(k, v)| !priv_agent_ids.contains(*k) && !priv_agent_ids.contains(*v))
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();

        let mut links: Vec<Value> = t
            .consultant_links
            .iter()
            .filter_map(|link| match link {
                ConsultantLink::AgentConsultant {
                    link_id,
                    target_agent_id,
                    note,
                    chip_code,
                    is_review_gate,
                    ..
                } if !priv_agent_ids.contains(target_agent_id) => Some(json!({
                    "link_id": link_id,
                    "kind": "agent_consultant",
                    "target_agent_id": target_agent_id,
                    "note": sanitize_single_line_data(note, 160),
                    "chip_code": chip_code,
                    "is_review_gate": is_review_gate,
                })),
                ConsultantLink::TeamConsultant {
                    link_id,
                    target_team_id,
                    note,
                    chip_code,
                    is_review_gate,
                    ..
                } if !priv_team_ids.contains(target_team_id) => Some(json!({
                    "link_id": link_id,
                    "kind": "team_consultant",
                    "target_team_id": target_team_id,
                    "note": sanitize_single_line_data(note, 160),
                    "chip_code": chip_code,
                    "is_review_gate": is_review_gate,
                })),
                _ => None,
            })
            .collect();
        links.sort_by(|a, b| a["link_id"].as_str().cmp(&b["link_id"].as_str()));

        let mut edges: Vec<Value> = t
            .workflow_edges
            .iter()
            .filter(|e: &&WorkflowEdge| {
                !priv_agent_ids.contains(&e.from_node_id)
                    && !priv_agent_ids.contains(&e.to_node_id)
                    && !priv_team_ids.contains(&e.from_node_id)
                    && !priv_team_ids.contains(&e.to_node_id)
            })
            .map(|e| {
                json!({
                    "edge_id": e.edge_id,
                    "from_node_id": e.from_node_id,
                    "to_node_id": e.to_node_id,
                    "kind": e.kind,
                    "label": sanitize_single_line_data(&e.label, 48),
                    "gate_kind": e.gate_kind,
                })
            })
            .collect();
        edges.sort_by(|a, b| a["edge_id"].as_str().cmp(&b["edge_id"].as_str()));

        team_entries.push((
            t.team_id.clone(),
            json!({
                "team_id": t.team_id,
                "project_id": t.project_id,
                "name": sanitize_single_line_data(&t.name, 80),
                "description": sanitize_single_line_data(&t.description, 300),
                "strict_comms": t.strict_comms,
                "supervisor_agent_id": supervisor_id,
                "parent_agent_id": parent_id,
                "delegate_agent_ids": delegates,
                "reports_to": filtered_reports_to,
                "consultant_links": links,
                "workflow_edges": edges,
            }),
        ));
    }

    // 6. Build filtered Mailboxes JSON (caller-scoped, zero unrecorded disk dirs).
    let mut mailbox_entries: Vec<(String, Value)> = Vec::new();
    let mut seen_mailbox_slugs: BTreeSet<String> = BTreeSet::new();
    for mb in &visible_mailboxes_all {
        if !include_archived && matches!(mb.status, "archived" | "orphaned") {
            continue;
        }
        if !is_primary {
            let in_subtree = mb
                .owner_agent_id
                .as_deref()
                .is_some_and(|aid| visible_agent_id_set.contains(aid));
            if !in_subtree {
                continue;
            }
        }
        seen_mailbox_slugs.insert(mb.slug.clone());
        let mut obj = serde_json::Map::new();
        obj.insert("slug".into(), json!(mb.slug));
        obj.insert("aliases".into(), json!(mb.aliases));
        obj.insert("status".into(), json!(mb.status));
        obj.insert("owner_agent_id".into(), json!(mb.owner_agent_id));
        if mb.owner_agent_id.is_none() && mb.status != "orphaned" {
            obj.insert("owner_chat_id".into(), json!(mb.owner_chat_id));
        }
        obj.insert("paused".into(), json!(mb.paused));
        obj.insert("unread_count".into(), json!(mb.unread_count));
        mailbox_entries.push((mb.slug.clone(), Value::Object(obj)));
    }
    // Include reserved `.mailbox` slugs on visible Registered Agents that don't yet have a
    // `Mailbox` record in `state.mail.mailboxes`.
    for a in &visible_reg_agents {
        let Some(slug) = a.mailbox.as_deref().filter(|s| is_strict_mailbox_slug(s)) else {
            continue;
        };
        if seen_mailbox_slugs.contains(slug) {
            continue;
        }
        let status = if a.status == AgentStatus::Active {
            "reserved"
        } else {
            if !include_archived {
                continue;
            }
            "orphaned"
        };
        seen_mailbox_slugs.insert(slug.to_owned());
        mailbox_entries.push((
            slug.to_owned(),
            json!({
                "slug": slug,
                "aliases": [],
                "status": status,
                "owner_agent_id": a.agent_id,
                "paused": false,
                "unread_count": 0,
            }),
        ));
    }

    // 7. Build filtered Projects JSON (non-private, caller-scoped).
    let mut project_entries: Vec<(String, Value)> = snap
        .projects
        .iter()
        .filter(|p| !p.private)
        .filter(|p| is_primary || referenced_project_ids.contains(&p.id))
        .map(|p| {
            let mut folders: Vec<String> = p
                .folders
                .iter()
                .map(|f| canonical_folder_str(f))
                .collect();
            folders.sort();
            folders.dedup();
            (
                p.id.clone(),
                json!({
                    "project_id": p.id,
                    "name": sanitize_single_line_data(&p.name, 80),
                    "folders": folders,
                }),
            )
        })
        .collect();

    // 8. Optional `check_slugs` pre-check (dirfd-pinned `crate::mail::boxes` +
    // records + `merged_history_handles`, failing closed if the mail folder cannot be opened).
    let slug_checks: Option<BTreeMap<String, &'static str>> = if let Some(slugs) = check_slugs {
        if std::fs::read_dir(&state.mail_cfg.folder).is_err() {
            return Err("cannot check mailbox slugs: mail folder is unavailable".into());
        }
        let mut taken: BTreeSet<String> = BTreeSet::new();
        for m in &snap.mailboxes {
            taken.insert(m.name.clone());
            for alias in &m.aliases {
                taken.insert(alias.clone());
            }
        }
        for a in &snap.store.agents {
            if let Some(ref mb) = a.mailbox {
                taken.insert(mb.clone());
            }
            for mh in &a.merged_history_handles {
                taken.insert(mh.clone());
            }
        }
        for disk_box in crate::mail::boxes(&state.mail_cfg.folder) {
            taken.insert(disk_box);
        }
        Some(
            slugs
                .into_iter()
                .map(|s| {
                    let st = if taken.contains(&s) { "taken" } else { "free" };
                    (s, st)
                })
                .collect(),
        )
    } else {
        None
    };

    // 9. Deterministic sort AFTER filtering, BEFORE capping.
    agent_entries.sort_by(|a, b| a.0.cmp(&b.0));
    project_entries.sort_by(|a, b| a.0.cmp(&b.0));
    team_entries.sort_by(|a, b| a.0.cmp(&b.0));
    mailbox_entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut truncated = false;
    if agent_entries.len() > MAX_ORG_INVENTORY_AGENTS {
        agent_entries.truncate(MAX_ORG_INVENTORY_AGENTS);
        truncated = true;
    }
    if project_entries.len() > MAX_ORG_INVENTORY_PROJECTS {
        project_entries.truncate(MAX_ORG_INVENTORY_PROJECTS);
        truncated = true;
    }
    if team_entries.len() > MAX_ORG_INVENTORY_TEAMS {
        team_entries.truncate(MAX_ORG_INVENTORY_TEAMS);
        truncated = true;
    }
    if mailbox_entries.len() > MAX_ORG_INVENTORY_MAILBOXES {
        mailbox_entries.truncate(MAX_ORG_INVENTORY_MAILBOXES);
        truncated = true;
    }

    let mut agents_out: Vec<Value> = agent_entries.into_iter().map(|(_, v)| v).collect();
    let mut projects_out: Vec<Value> = project_entries.into_iter().map(|(_, v)| v).collect();
    let mut teams_out: Vec<Value> = team_entries.into_iter().map(|(_, v)| v).collect();
    let mut mailboxes_out: Vec<Value> = mailbox_entries.into_iter().map(|(_, v)| v).collect();

    let caller_json = json!({
        "agent_id": caller.agent_id,
        "name": sanitize_single_line_data(&caller.name, 80),
        "is_primary": is_primary,
        "scope": scope,
    });

    let build_payload = |agents: &[Value],
                         projects: &[Value],
                         teams: &[Value],
                         mailboxes: &[Value],
                         trunc: bool| {
        let mut obj = serde_json::Map::new();
        obj.insert("schema_version".into(), json!(1));
        obj.insert("caller".into(), caller_json.clone());
        obj.insert("truncated".into(), json!(trunc));
        obj.insert("agents".into(), json!(agents));
        obj.insert("projects".into(), json!(projects));
        obj.insert("teams".into(), json!(teams));
        obj.insert("mailboxes".into(), json!(mailboxes));
        if let Some(ref checks) = slug_checks {
            obj.insert("slug_checks".into(), json!(checks));
        }
        Value::Object(obj)
    };

    // Byte-size cap (<= 128 KiB) to prevent oversized prompt payloads from flooding context.
    let mut payload = build_payload(
        &agents_out,
        &projects_out,
        &teams_out,
        &mailboxes_out,
        truncated,
    );
    while serde_json::to_vec(&payload).map(|b| b.len()).unwrap_or(usize::MAX)
        > MAX_ORG_INVENTORY_BYTES
    {
        truncated = true;
        let max_len = agents_out
            .len()
            .max(mailboxes_out.len())
            .max(teams_out.len())
            .max(projects_out.len());
        if max_len == 0 {
            break;
        }
        if agents_out.len() == max_len {
            agents_out.pop();
        } else if mailboxes_out.len() == max_len {
            mailboxes_out.pop();
        } else if teams_out.len() == max_len {
            teams_out.pop();
        } else {
            projects_out.pop();
        }
        payload = build_payload(
            &agents_out,
            &projects_out,
            &teams_out,
            &mailboxes_out,
            truncated,
        );
    }

    let summary = format!(
        "Org inventory ({scope}): {} agent(s)/chat(s), {} project(s), {} team(s), {} mailbox(es){}.",
        agents_out.len(),
        projects_out.len(),
        teams_out.len(),
        mailboxes_out.len(),
        if truncated { " (truncated)" } else { "" },
    );
    Ok((summary, payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::tests::test_state;
    use std::sync::atomic::{AtomicU64, Ordering};

    static HIER_SEQ: AtomicU64 = AtomicU64::new(1);

    fn make_host(tag: &str) -> (std::path::PathBuf, Arc<HostState>) {
        let seq = HIER_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "hierarchy-test-{tag}-{}-{seq}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let state_dir = root.join("state");
        std::fs::create_dir_all(root.join("public_work/sub")).unwrap();
        std::fs::create_dir_all(root.join("private_work")).unwrap();
        std::fs::create_dir_all(root.join("other_work")).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();
        let mut flags = wire::DevFlags::default_on_with(&[]);
        flags.set_prototype(wire::devflags::AGENT_TEAMS_PREVIEW, true);
        let state = test_state(&state_dir, flags);
        {
            let mut w = state.workspace.lock().unwrap();
            w.store.projects.push(wire::Project {
                id: "proj-pub".into(),
                name: "Public Studio".into(),
                folders: vec![root.join("public_work").to_string_lossy().into_owned()],
                private: false,
                ..Default::default()
            });
            w.store.projects.push(wire::Project {
                id: "proj-priv".into(),
                name: "Private Vault".into(),
                folders: vec![root.join("private_work").to_string_lossy().into_owned()],
                private: true,
                ..Default::default()
            });
        }
        (root, state)
    }

    fn seed_agent(
        state: &HostState,
        name: &str,
        folder: &Path,
        reports_to: ReportsTo,
        active_sid: Option<&str>,
        tm_sid: Option<&str>,
    ) -> AgentRecord {
        update_roll_store(&state.state_dir, |st| {
            let mut rec = create_agent_record(
                name.to_owned(),
                Some("Lead".into()),
                "Own core delivery.".into(),
                "Keep changes verified.".into(),
                Some(folder.to_string_lossy().into_owned()),
                None,
                Some("claude".into()),
                crate::now_rfc3339(),
            )?;
            rec.reports_to = reports_to;
            rec.active_session_id = active_sid.map(str::to_owned);
            rec.team_mgmt_session_id = tm_sid.map(str::to_owned);
            st.agents.push(rec.clone());
            Ok(rec)
        })
        .unwrap()
    }

    #[tokio::test]
    async fn primary_agent_rejects_private_project_and_normalizes_to_owner() {
        let (root, state) = make_host("primary-priv");
        let pub_agent = seed_agent(&state, "Primary Lead", &root.join("public_work"), ReportsTo::Unplaced, Some("sess-pub"), None);
        let priv_agent = seed_agent(&state, "Vault Keeper", &root.join("private_work"), ReportsTo::Unplaced, Some("sess-priv"), None);

        // Private Project agent refused as Primary Agent.
        let err = handle_hierarchy_set_primary(&state, &json!({ "agent_id": priv_agent.agent_id }))
            .await
            .expect_err("private project agent must be refused");
        assert!(err.to_string().contains("Private"));

        // Public agent accepted and normalized to ReportsTo::Owner.
        let ok = handle_hierarchy_set_primary(&state, &json!({ "agent_id": pub_agent.agent_id }))
            .await
            .unwrap();
        assert_eq!(ok["primary_agent_id"].as_str(), Some(pub_agent.agent_id.as_str()));
        let store = load_roll_store(&state.state_dir).unwrap();
        assert_eq!(store.primary_agent_id.as_deref(), Some(pub_agent.agent_id.as_str()));
        let saved = store.agents.iter().find(|a| a.agent_id == pub_agent.agent_id).unwrap();
        assert_eq!(saved.reports_to, ReportsTo::Owner);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn propose_subordinate_edit_enforces_stored_edges_ceiling_and_stale_digest() {
        let (root, state) = make_host("prop-guards");
        let primary = seed_agent(
            &state,
            "Primary Lead",
            &root.join("public_work"),
            ReportsTo::Owner,
            Some("sess-ops-p"),
            Some("sess-tm-p"),
        );
        let _ = handle_hierarchy_set_primary(&state, &json!({ "agent_id": primary.agent_id }))
            .await
            .unwrap();
        let sup = seed_agent(
            &state,
            "Core Supervisor",
            &root.join("public_work"),
            ReportsTo::Agent { agent_id: primary.agent_id.clone() },
            Some("sess-ops-s"),
            None,
        );
        let unplaced = seed_agent(
            &state,
            "Frontend Lead",
            &root.join("public_work"),
            ReportsTo::Unplaced,
            Some("sess-ops-u"),
            None,
        );

        // 1. Primary Lead cannot target an Unplaced agent (no Primary bypass).
        let err = handle_mcp_propose_subordinate_edit(
            &state,
            "sess-tm-p",
            &json!({
                "summary": "Edit unplaced",
                "ops": [{
                    "op": "update_subordinate",
                    "agent_id": unplaced.agent_id,
                    "core_mission": "Hijack"
                }]
            }),
        )
        .await
        .expect_err("unplaced agent must be out of scope");
        assert!(err.contains("strict subordinate"));

        // 2. Agent proposal cannot widen folder outside requester's folder.
        let err = handle_mcp_propose_subordinate_edit(
            &state,
            "sess-tm-p",
            &json!({
                "summary": "Widen folder",
                "ops": [{
                    "op": "create_subordinate",
                    "temp_id": "tmp_wide",
                    "name": "Wide Worker",
                    "parent": { "kind": "agent", "agent_id": primary.agent_id },
                    "working_folder": root.join("other_work").to_string_lossy(),
                    "core_mission": "Escape"
                }]
            }),
        )
        .await
        .expect_err("widening folder must be rejected");
        assert!(err.contains("widen"));

        // 3. Valid proposal from Team Management session records session_role == "team_management".
        let (_, queued) = handle_mcp_propose_subordinate_edit(
            &state,
            "sess-tm-p",
            &json!({
                "summary": "Add Backend Lead under Core Supervisor",
                "ops": [{
                    "op": "create_subordinate",
                    "temp_id": "tmp_be",
                    "name": "Backend Lead",
                    "role": "Backend",
                    "parent": { "kind": "agent", "agent_id": sup.agent_id },
                    "working_folder": root.join("public_work/sub").to_string_lossy(),
                    "core_mission": "Own backend services.",
                    "standing_rules": "Write unit tests."
                }]
            }),
        )
        .await
        .unwrap();
        assert_eq!(queued["session_role"], "team_management");
        let prop_id = queued["proposal_id"].as_str().unwrap().to_owned();
        let digest = queued["digest"].as_str().unwrap().to_owned();

        // 4. Stale approval fails if Core Supervisor changed on disk before owner clicks Approve.
        update_roll_store(&state.state_dir, |st| {
            let s = st.agents.iter_mut().find(|a| a.agent_id == sup.agent_id).unwrap();
            s.instructions_revision += 1;
            Ok(())
        })
        .unwrap();
        let stale_err = handle_hierarchy_proposal_decide(
            &state,
            &json!({ "proposal_id": prop_id, "decision": "approve", "expected_digest": digest }),
        )
        .await
        .expect_err("stale proposal must fail");
        assert!(stale_err.to_string().contains("changed since"));

        // 5. Old rolled session immediately loses proposal authority.
        update_roll_store(&state.state_dir, |st| {
            let p = st.agents.iter_mut().find(|a| a.agent_id == primary.agent_id).unwrap();
            p.team_mgmt_session_id = Some("sess-tm-p-v2".into());
            Ok(())
        })
        .unwrap();
        let old_err = handle_mcp_propose_subordinate_edit(
            &state,
            "sess-tm-p",
            &json!({
                "summary": "From rolled session",
                "ops": [{
                    "op": "create_subordinate",
                    "temp_id": "tmp_old",
                    "name": "Stale Worker",
                    "parent": { "kind": "agent", "agent_id": primary.agent_id },
                    "core_mission": "Test"
                }]
            }),
        )
        .await
        .expect_err("old rolled session must lose proposal authority");
        assert!(old_err.contains("active Operations or Team Management"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn manual_apply_warns_when_wider_than_parent_and_creates_unstarted_agent() {
        let (root, state) = make_host("manual-wider");
        let sup = seed_agent(
            &state,
            "Core Supervisor",
            &root.join("public_work"),
            ReportsTo::Owner,
            Some("sess-ops-s"),
            None,
        );

        let wide_op = json!({
            "op": "create_subordinate",
            "temp_id": "tmp_1",
            "name": "Backend Lead",
            "role": "Backend",
            "parent": { "kind": "agent", "agent_id": sup.agent_id },
            "working_folder": root.join("other_work").to_string_lossy(),
            "core_mission": "Own backend APIs.",
            "standing_rules": "Keep diffs small."
        });

        // Without acknowledge_wider_than_parent -> refused with clear warning.
        let err = handle_hierarchy_manual_apply(&state, &json!({ "op": wide_op }))
            .await
            .expect_err("wider manual edit must require confirmation");
        assert!(err.to_string().contains("Wider than parent"));

        // With acknowledge_wider_than_parent: true -> creates Ready (Unstarted) agent with no mailbox!
        let ok = handle_hierarchy_manual_apply(
            &state,
            &json!({ "op": wide_op, "acknowledge_wider_than_parent": true }),
        )
        .await
        .unwrap();
        assert_eq!(ok["wider_than_parent"], true);
        assert!(ok["agent"]["active_session_id"].is_null());
        assert!(ok["agent"]["mailbox"].is_null());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn reparent_blocks_cycles_private_crossings_and_privacy_snapshot_omits_private() {
        let (root, state) = make_host("reparent-priv");
        let sup = seed_agent(&state, "Core Supervisor", &root.join("public_work"), ReportsTo::Owner, Some("s1"), None);
        let dev = seed_agent(
            &state,
            "Backend Lead",
            &root.join("public_work"),
            ReportsTo::Agent { agent_id: sup.agent_id.clone() },
            Some("s2"),
            None,
        );
        let priv_ag = seed_agent(&state, "Vault Lead", &root.join("private_work"), ReportsTo::Unplaced, Some("s3"), None);

        // Cycle rejected (sup under dev).
        let cyc = handle_hierarchy_reparent(
            &state,
            &json!({ "agent_id": sup.agent_id, "new_parent": { "kind": "agent", "agent_id": dev.agent_id } }),
        )
        .await
        .expect_err("cycle must fail");
        assert!(cyc.to_string().contains("cycle"));

        // Private Project crossing rejected.
        let cross = handle_hierarchy_reparent(
            &state,
            &json!({ "agent_id": priv_ag.agent_id, "new_parent": { "kind": "agent", "agent_id": sup.agent_id } }),
        )
        .await
        .expect_err("private crossing must fail");
        assert!(cross.to_string().contains("Private"));

        // Privacy Mode window omits private agent cleanly from snapshot.
        {
            let mut w = state.workspace.lock().unwrap();
            w.store.set_safe_share("win-priv", true, 1);
        }
        let snap = handle_hierarchy_snapshot(&state, &json!({ "window": "win-priv" }))
            .await
            .unwrap();
        assert_eq!(snap["privacy_mode"], true);
        assert_eq!(snap["private_omitted"], 1);
        let ids: Vec<&str> = snap["agents"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|a| a["agent_id"].as_str())
            .collect();
        assert!(ids.contains(&sup.agent_id.as_str()));
        assert!(!ids.contains(&priv_ag.agent_id.as_str()));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn stored_folder_symlink_swap_is_rejected_at_launch() {
        let root = std::env::temp_dir().join(format!("hier-symlink-swap-{}", crate::now_ms()));
        let approved = root.join("approved_sub");
        let outside = root.join("outside_target");
        std::fs::create_dir_all(&approved).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let approved_canon = approved.canonicalize().unwrap();
        let approved_str = approved_canon.to_string_lossy().into_owned();
        assert!(verify_stored_folder_unchanged(&approved_str).is_ok());

        // Replace approved folder with a symlink pointing outside.
        std::fs::remove_dir(&approved_canon).unwrap();
        std::os::unix::fs::symlink(&outside, &approved_canon).unwrap();
        let err = verify_stored_folder_unchanged(&approved_str)
            .expect_err("symlink swap must be rejected");
        assert!(err.to_string().contains("moved or been replaced"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn approve_rejects_folder_changed_after_propose_without_storing_agent() {
        let (root, state) = make_host("approve-symlink-race");
        let parent_dir = root.join("public_work");
        let sub_dir = parent_dir.join("sub_team");
        let alt_dir = parent_dir.join("alt_team");
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::create_dir_all(&alt_dir).unwrap();

        let sup = seed_agent(
            &state,
            "Core Supervisor",
            &parent_dir,
            ReportsTo::Owner,
            Some("s-ops"),
            Some("s-tm"),
        );

        let (_text, prop) = handle_mcp_propose_subordinate_edit(
            &state,
            "s-tm",
            &json!({
                "summary": "Create subordinate in sub_team",
                "ops": [{
                    "op": "create_subordinate",
                    "temp_id": "new-1",
                    "name": "Sub Worker",
                    "role": "Worker",
                    "parent": { "kind": "agent", "agent_id": sup.agent_id },
                    "working_folder": sub_dir.to_string_lossy(),
                    "core_mission": "Do work",
                    "standing_rules": ""
                }]
            }),
        )
        .await
        .expect("propose succeeds");
        let prop_id = prop["proposal_id"].as_str().unwrap().to_string();
        let digest = prop["digest"].as_str().unwrap().to_string();
        let before_count = load_roll_store(&state.state_dir).unwrap().agents.len();

        // Swap the proposed directory for a symlink pointing elsewhere before approval.
        let sub_canon = sub_dir.canonicalize().unwrap();
        std::fs::remove_dir(&sub_canon).unwrap();
        std::os::unix::fs::symlink(&alt_dir, &sub_canon).unwrap();

        let err = handle_hierarchy_proposal_decide(
            &state,
            &json!({
                "proposal_id": prop_id,
                "decision": "approve",
                "expected_digest": digest
            }),
        )
        .await
        .expect_err("approve must reject swapped folder");
        assert!(
            err.to_string().contains("no longer resolves to the canonical path"),
            "unexpected error: {err}"
        );
        assert_eq!(
            load_roll_store(&state.state_dir).unwrap().agents.len(),
            before_count,
            "no agent may be stored when approval is rejected"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    async fn push_session(
        state: &HostState,
        sid: &str,
        folder: &Path,
        agent: &str,
        archived: bool,
        model_val: Option<&str>,
    ) {
        let config_options = model_val.map(|m| {
            json!([{
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": m,
                "options": [{ "value": m, "name": m }]
            }])
        });
        let entry: wire::SessionEntry = serde_json::from_value(json!({
            "session_id": sid,
            "agent": agent,
            "kind": "harness",
            "folder": crate::folder(folder),
            "title": format!("Chat {sid}"),
            "state": SessionState::Idle,
            "updated_at": crate::now_rfc3339(),
            "archived_at": archived.then(crate::now_rfc3339),
            "config_options": config_options,
        }))
        .unwrap();
        state.sessions.write().await.push(entry);
    }

    fn seed_mailbox(
        state: &HostState,
        name: &str,
        chat: &str,
        aliases: &[&str],
        alias_origins: &[(&str, &Path)],
        owner_agent_id: Option<&str>,
    ) {
        let mut origins = BTreeMap::new();
        for (k, p) in alias_origins {
            origins.insert((*k).to_owned(), p.to_string_lossy().into_owned());
        }
        let mb = crate::mail::Mailbox {
            name: name.to_owned(),
            chat: chat.to_owned(),
            aliases: aliases.iter().map(|s| (*s).to_owned()).collect(),
            since: crate::now_rfc3339(),
            since_ms: crate::now_ms(),
            alias_since_ms: BTreeMap::new(),
            alias_origin_folder: origins,
            owner_agent_id: owner_agent_id.map(str::to_owned),
            paused: false,
        };
        state.mail.lock().unwrap().mailboxes.push(mb);
    }

    #[tokio::test]
    async fn org_inventory_enforces_flag_privacy_mode_and_active_team_mgmt_gates() {
        let (root, state) = make_host("org-inv-gates");
        let pub_dir = root.join("public_work");
        let priv_dir = root.join("private_work");

        let primary = seed_agent(
            &state,
            "Digital Twin",
            &pub_dir,
            ReportsTo::Owner,
            Some("s-ops-p"),
            Some("s-tm-p"),
        );
        let _ = handle_hierarchy_set_primary(&state, &json!({ "agent_id": primary.agent_id }))
            .await
            .unwrap();
        push_session(&state, "s-ops-p", &pub_dir, "claude", false, Some("opus-4")).await;
        push_session(&state, "s-tm-p", &pub_dir, "claude", false, Some("opus-4")).await;

        let priv_agent = seed_agent(
            &state,
            "Vault Agent",
            &priv_dir,
            ReportsTo::Unplaced,
            Some("s-ops-priv"),
            Some("s-tm-priv"),
        );
        push_session(&state, "s-ops-priv", &priv_dir, "claude", false, None).await;
        push_session(&state, "s-tm-priv", &priv_dir, "claude", false, None).await;

        let archived_agent = seed_agent(
            &state,
            "Archived Lead",
            &pub_dir,
            ReportsTo::Unplaced,
            Some("s-ops-arch"),
            Some("s-tm-arch"),
        );
        push_session(&state, "s-ops-arch", &pub_dir, "claude", true, None).await;
        push_session(&state, "s-tm-arch", &pub_dir, "claude", false, None).await;

        let archived_tm = seed_agent(
            &state,
            "Archived TM Lead",
            &pub_dir,
            ReportsTo::Unplaced,
            Some("s-ops-arch2"),
            Some("s-tm-arch2"),
        );
        push_session(&state, "s-ops-arch2", &pub_dir, "claude", false, None).await;
        push_session(&state, "s-tm-arch2", &pub_dir, "claude", true, None).await;

        let retired = seed_agent(
            &state,
            "Retired Lead",
            &pub_dir,
            ReportsTo::Unplaced,
            Some("s-ops-ret"),
            Some("s-tm-ret"),
        );
        push_session(&state, "s-ops-ret", &pub_dir, "claude", false, None).await;
        push_session(&state, "s-tm-ret", &pub_dir, "claude", false, None).await;
        update_roll_store(&state.state_dir, |st| {
            st.agents
                .iter_mut()
                .find(|a| a.agent_id == retired.agent_id)
                .unwrap()
                .status = AgentStatus::Retired;
            Ok(())
        })
        .unwrap();

        push_session(&state, "s-plain", &pub_dir, "claude", false, None).await;

        // 1. Live active non-private Team Management session is allowed (both tools/list & call).
        assert!(can_use_org_inventory(&state, "s-tm-p").await);
        assert!(handle_mcp_org_inventory(&state, "s-tm-p", &json!({})).await.is_ok());

        // 2. Operations session, plain chat, private agent, archived agent, archived TM session,
        // and retired agent are ALL refused and omitted from tools/list.
        for denied_sid in [
            "s-ops-p",
            "s-plain",
            "s-tm-priv",
            "s-tm-arch",
            "s-tm-arch2",
            "s-tm-ret",
            "s-nonexistent",
        ] {
            assert!(
                !can_use_org_inventory(&state, denied_sid).await,
                "{denied_sid} must be omitted from tools/list"
            );
            assert!(
                handle_mcp_org_inventory(&state, denied_sid, &json!({})).await.is_err(),
                "{denied_sid} must be rejected by org_inventory"
            );
        }

        // 3. Privacy Mode ON refuses call AND omits from tools/list.
        {
            let mut w = state.workspace.lock().unwrap();
            w.store.set_safe_share("win-live", true, 1);
        }
        state.set_test_open_window("win-live", true);
        assert!(!can_use_org_inventory(&state, "s-tm-p").await);
        let err = handle_mcp_org_inventory(&state, "s-tm-p", &json!({}))
            .await
            .expect_err("Privacy Mode must reject org_inventory");
        assert!(err.contains("Privacy Mode"));
        state.set_test_open_window("win-live", false);

        // 4. Rolled Team Management session immediately loses authority.
        update_roll_store(&state.state_dir, |st| {
            st.agents
                .iter_mut()
                .find(|a| a.agent_id == primary.agent_id)
                .unwrap()
                .team_mgmt_session_id = Some("s-tm-p-v2".into());
            Ok(())
        })
        .unwrap();
        assert!(!can_use_org_inventory(&state, "s-tm-p").await);
        assert!(handle_mcp_org_inventory(&state, "s-tm-p", &json!({})).await.is_err());

        // 5. Prototype flag OFF refuses call AND omits from tools/list.
        push_session(&state, "s-tm-p-v2", &pub_dir, "claude", false, None).await;
        assert!(can_use_org_inventory(&state, "s-tm-p-v2").await);
        let state_off = test_state(&root.join("state"), wire::DevFlags::default_on_with(&[]));
        assert!(!can_use_org_inventory(&state_off, "s-tm-p-v2").await);
        assert!(
            handle_mcp_org_inventory(&state_off, "s-tm-p-v2", &json!({}))
                .await
                .is_err()
        );

        let _ = (priv_agent, archived_agent, archived_tm);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn org_inventory_scopes_primary_vs_subordinate_prompts_and_slug_checks() {
        let (root, state) = make_host("org-inv-scopes");
        let pub_dir = root.join("public_work");
        let sub_dir = root.join("public_work/sub");

        let primary = seed_agent(
            &state,
            "Digital Twin",
            &pub_dir,
            ReportsTo::Owner,
            Some("s-ops-p"),
            Some("s-tm-p"),
        );
        let _ = handle_hierarchy_set_primary(&state, &json!({ "agent_id": primary.agent_id }))
            .await
            .unwrap();
        let sup = seed_agent(
            &state,
            "Core Supervisor",
            &pub_dir,
            ReportsTo::Agent { agent_id: primary.agent_id.clone() },
            Some("s-ops-sup"),
            Some("s-tm-sup"),
        );
        let worker = seed_agent(
            &state,
            "Core Worker",
            &sub_dir,
            ReportsTo::Agent { agent_id: sup.agent_id.clone() },
            Some("s-ops-w"),
            None,
        );
        let unplaced = seed_agent(
            &state,
            "Unplaced Peer",
            &pub_dir,
            ReportsTo::Unplaced,
            Some("s-ops-u"),
            None,
        );
        let owner_peer = seed_agent(
            &state,
            "Owner Direct Peer",
            &pub_dir,
            ReportsTo::Owner,
            Some("s-ops-op"),
            None,
        );
        // Unstarted Registered Agent (no folder, no session, no team) with reserved mailbox.
        let unstarted = update_roll_store(&state.state_dir, |st| {
            let mut rec = create_agent_record(
                "Unstarted Scout".into(),
                Some("Scout".into()),
                "Scout work.".into(),
                "Stay tidy.".into(),
                None,
                Some("scout-box".into()),
                Some("claude".into()),
                crate::now_rfc3339(),
            )?;
            rec.reports_to = ReportsTo::Unplaced;
            st.agents.push(rec.clone());
            Ok(rec)
        })
        .unwrap();

        // Give distinct secret-like prompt text to verify `include_prompts` scoping.
        update_roll_store(&state.state_dir, |st| {
            for a in &mut st.agents {
                a.additional_instructions = format!("RULES_FOR_{}", a.name.replace(' ', "_"));
            }
            // Add a public team owned by `sup`.
            st.teams.push(TeamRecord {
                team_id: "team_core".into(),
                project_id: "proj-pub".into(),
                name: "Core Team".into(),
                description: "Builds core.".into(),
                supervisor_agent_id: Some(sup.agent_id.clone()),
                delegate_agent_ids: vec![worker.agent_id.clone()],
                consultant_links: vec![ConsultantLink::AgentConsultant {
                    link_id: "lnk_1".into(),
                    target_agent_id: owner_peer.agent_id.clone(),
                    note: "Review gate".into(),
                    chip_code: Some("REV".into()),
                    is_review_gate: true,
                    mounted_gate_ids: vec![],
                    approved_at: crate::now_rfc3339(),
                    approved_by: "owner".into(),
                }],
                workflow_edges: vec![],
                strict_comms: true,
                parent_agent_id: Some(primary.agent_id.clone()),
                reports_to: BTreeMap::from([(worker.agent_id.clone(), sup.agent_id.clone())]),
                allow_review_removal_proposals: false,
                created_at: crate::now_rfc3339(),
                updated_at: crate::now_rfc3339(),
            });
            Ok(())
        })
        .unwrap();

        for (sid, dir, arch, model) in [
            ("s-ops-p", &pub_dir, false, Some("opus-4")),
            ("s-tm-p", &pub_dir, false, Some("opus-4")),
            ("s-ops-sup", &pub_dir, false, Some("sonnet-4")),
            ("s-tm-sup", &pub_dir, false, Some("sonnet-4")),
            ("s-ops-w", &sub_dir, false, None),
            ("s-ops-u", &pub_dir, false, None),
            ("s-ops-op", &pub_dir, false, None),
            ("s-plain-live", &pub_dir, false, Some("gpt-5")),
            ("s-plain-arch", &pub_dir, true, None),
        ] {
            push_session(&state, sid, dir, "claude", arch, model).await;
        }

        seed_mailbox(
            &state,
            "core-sup",
            "s-ops-sup",
            &["sup-old", "no-origin-alias", "BAD SLUG!"],
            &[("sup-old", &pub_dir)],
            Some(&sup.agent_id),
        );
        seed_mailbox(&state, "plain-live", "s-plain-live", &[], &[], None);
        seed_mailbox(&state, "plain-arch", "s-plain-arch", &[], &[], None);
        // On-disk `to-disk-only/` folder with NO mailbox record (must NOT be listed,
        // but `check_slugs` reports it as "taken" via dirfd-pinned `mail::boxes`!).
        std::fs::create_dir_all(state.mail_cfg.folder.join("to-disk-only")).unwrap();

        // 1. Primary Agent (`org_non_private`) with `include_prompts: true` and `check_slugs`:
        let (_text, prim_out) = handle_mcp_org_inventory(
            &state,
            "s-tm-p",
            &json!({
                "include_archived": true,
                "include_prompts": true,
                "check_slugs": ["core-sup", "sup-old", "scout-box", "disk-only", "totally-free"]
            }),
        )
        .await
        .unwrap();

        assert_eq!(prim_out["caller"]["scope"], "org_non_private");
        assert_eq!(prim_out["caller"]["is_primary"], true);
        let agents = prim_out["agents"].as_array().unwrap();
        // Primary sees all 6 Registered Agents + 2 plain mailbox chats (live + archived).
        assert_eq!(agents.len(), 8);
        // Registered agents drop `chat_id` and `team_mgmt_chat_id`; plain chats carry `chat_id`.
        let sup_row = agents.iter().find(|a| a["agent_id"] == sup.agent_id).unwrap();
        assert!(sup_row.get("chat_id").is_none());
        assert!(sup_row.get("team_mgmt_chat_id").is_none());
        assert_eq!(sup_row["model"], "sonnet-4");
        assert_eq!(sup_row["additional_instructions"], "RULES_FOR_Core_Supervisor");
        // Strict grammar: invalid alias "BAD SLUG!" stripped, "sup-old" kept.
        assert_eq!(sup_row["mailboxes"][0]["aliases"], json!(["sup-old"]));

        // Security audit "Should": `include_prompts` ONLY for self + strict subordinates, NOT Unplaced or Owner-direct peers!
        let unplaced_row = agents.iter().find(|a| a["agent_id"] == unplaced.agent_id).unwrap();
        assert_eq!(unplaced_row["unplaced"], true);
        assert!(unplaced_row.get("additional_instructions").is_none());
        let owner_peer_row = agents.iter().find(|a| a["agent_id"] == owner_peer.agent_id).unwrap();
        assert!(owner_peer_row.get("additional_instructions").is_none());
        let unstarted_row = agents.iter().find(|a| a["agent_id"] == unstarted.agent_id).unwrap();
        assert_eq!(unstarted_row["session_state"], "unstarted");

        // Plain chats present for Primary Agent.
        let plain_live = agents.iter().find(|a| a["chat_id"] == "s-plain-live").unwrap();
        assert_eq!(plain_live["is_registered_agent"], false);
        assert_eq!(plain_live["status"], "active");
        let plain_arch = agents.iter().find(|a| a["chat_id"] == "s-plain-arch").unwrap();
        assert_eq!(plain_arch["status"], "archived");

        // Mailboxes: live, archived, reserved present; unrecorded `disk-only` NOT listed!
        let mbs = prim_out["mailboxes"].as_array().unwrap();
        let mb_slugs: Vec<&str> = mbs.iter().filter_map(|m| m["slug"].as_str()).collect();
        assert!(mb_slugs.contains(&"core-sup"));
        assert!(mb_slugs.contains(&"plain-live"));
        assert!(mb_slugs.contains(&"plain-arch"));
        assert!(mb_slugs.contains(&"scout-box"));
        assert!(!mb_slugs.contains(&"disk-only"), "unrecorded disk dir must never be listed");

        // `check_slugs` answers taken/free using records + agents + dirfd `mail::boxes`.
        assert_eq!(prim_out["slug_checks"]["core-sup"], "taken");
        assert_eq!(prim_out["slug_checks"]["sup-old"], "taken");
        assert_eq!(prim_out["slug_checks"]["scout-box"], "taken");
        assert_eq!(prim_out["slug_checks"]["disk-only"], "taken");
        assert_eq!(prim_out["slug_checks"]["totally-free"], "free");

        // Invalid `check_slugs` rejected.
        assert!(
            handle_mcp_org_inventory(&state, "s-tm-p", &json!({ "check_slugs": ["../escape"] }))
                .await
                .is_err()
        );

        // `include_archived: false` drops archived plain chat & archived mailbox.
        let (_, no_arch) = handle_mcp_org_inventory(
            &state,
            "s-tm-p",
            &json!({ "include_archived": false }),
        )
        .await
        .unwrap();
        assert!(
            !no_arch["agents"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["chat_id"] == "s-plain-arch")
        );
        assert!(
            !no_arch["mailboxes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["slug"] == "plain-arch")
        );

        // 2. Subordinate Supervisor (`subtree`) sees ONLY self + strict subordinates + owned team/mailbox.
        let (_, sub_out) = handle_mcp_org_inventory(
            &state,
            "s-tm-sup",
            &json!({ "include_archived": true, "include_prompts": true }),
        )
        .await
        .unwrap();
        assert_eq!(sub_out["caller"]["scope"], "subtree");
        assert_eq!(sub_out["caller"]["is_primary"], false);
        let sub_agents = sub_out["agents"].as_array().unwrap();
        let sub_ids: Vec<&str> = sub_agents.iter().filter_map(|a| a["agent_id"].as_str()).collect();
        assert_eq!(sub_ids.len(), 2, "must see only self + worker: {sub_ids:?}");
        assert!(sub_ids.contains(&sup.agent_id.as_str()));
        assert!(sub_ids.contains(&worker.agent_id.as_str()));
        // Zero plain chats, zero Unplaced agents, zero owner peers, zero sibling mailboxes.
        assert!(!sub_agents.iter().any(|a| a["is_registered_agent"] == false));
        let sub_mb_slugs: Vec<&str> = sub_out["mailboxes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["slug"].as_str())
            .collect();
        assert_eq!(sub_mb_slugs, vec!["core-sup"]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn org_inventory_canary_proves_zero_private_project_leakage_and_r3_edge_stripping() {
        // Canary Test: prove zero leakage of Private Project markers in EVERY field,
        // zero count drift, zero unrecorded disk `to-*` leakage, zero unresolvable
        // mailbox leakage, and clean edge stripping through a private intermediate agent.
        let (root, state) = make_host("org-inv-r6");
        let pub_dir = root.join("public_work");
        let sub_dir = root.join("public_work/sub");

        let primary = seed_agent(
            &state,
            "Digital Twin",
            &pub_dir,
            ReportsTo::Owner,
            Some("s-ops-p"),
            Some("s-tm-p"),
        );
        let _ = handle_hierarchy_set_primary(&state, &json!({ "agent_id": primary.agent_id }))
            .await
            .unwrap();
        let vis_child = seed_agent(
            &state,
            "Visible Descendant",
            &sub_dir,
            ReportsTo::Unplaced,
            Some("s-ops-vc"),
            None,
        );
        push_session(&state, "s-ops-p", &pub_dir, "claude", false, None).await;
        push_session(&state, "s-tm-p", &pub_dir, "claude", false, None).await;
        push_session(&state, "s-ops-vc", &sub_dir, "claude", false, None).await;
        seed_mailbox(&state, "twin-box", "s-ops-p", &[], &[], Some(&primary.agent_id));

        // Baseline snapshot BEFORE adding any Private Project data.
        update_roll_store(&state.state_dir, |st| {
            st.teams.push(TeamRecord {
                team_id: "team_pub_base".into(),
                project_id: "proj-pub".into(),
                name: "Public Team".into(),
                description: "Visible public team.".into(),
                supervisor_agent_id: Some(primary.agent_id.clone()),
                delegate_agent_ids: vec![vis_child.agent_id.clone()],
                consultant_links: vec![],
                workflow_edges: vec![],
                strict_comms: true,
                parent_agent_id: None,
                reports_to: BTreeMap::new(),
                allow_review_removal_proposals: false,
                created_at: crate::now_rfc3339(),
                updated_at: crate::now_rfc3339(),
            });
            Ok(())
        })
        .unwrap();

        let (_, before) = handle_mcp_org_inventory(
            &state,
            "s-tm-p",
            &json!({ "include_archived": true, "include_prompts": true }),
        )
        .await
        .unwrap();
        let before_counts = (
            before["agents"].as_array().unwrap().len(),
            before["projects"].as_array().unwrap().len(),
            before["teams"].as_array().unwrap().len(),
            before["mailboxes"].as_array().unwrap().len(),
        );

        // Now seed a second Private Project stuffed with CANARY markers in EVERY field!
        let canary_dir = root.join("canary_priv_9x7q_folder");
        std::fs::create_dir_all(&canary_dir).unwrap();
        {
            let mut w = state.workspace.lock().unwrap();
            w.store.projects.push(wire::Project {
                id: "proj-canary-9x7q".into(),
                name: "CANARY_PRIV_9X7Q Project".into(),
                folders: vec![canary_dir.to_string_lossy().into_owned()],
                private: true,
                ..Default::default()
            });
        }

        let priv_middle = update_roll_store(&state.state_dir, |st| {
            let mut rec = create_agent_record(
                "CANARY_PRIV_9X7Q Agent".into(),
                Some("CANARY_PRIV_9X7Q Role".into()),
                "CANARY_PRIV_9X7Q Mission".into(),
                "CANARY_PRIV_9X7Q Rules".into(),
                Some(canary_dir.to_string_lossy().into_owned()),
                Some("canary-priv-9x7q-box".into()),
                Some("claude".into()),
                crate::now_rfc3339(),
            )?;
            rec.owns_summary = "CANARY_PRIV_9X7Q Owns".into();
            rec.reports_to = ReportsTo::Agent {
                agent_id: primary.agent_id.clone(),
            };
            rec.active_session_id = Some("s-ops-canary".into());
            st.agents.push(rec.clone());

            // Place the private agent between `primary` and `vis_child`!
            st.agents
                .iter_mut()
                .find(|a| a.agent_id == vis_child.agent_id)
                .unwrap()
                .reports_to = ReportsTo::Agent {
                agent_id: rec.agent_id.clone(),
            };

            // Private team + public team referencing the private agent in consultant link.
            st.teams.push(TeamRecord {
                team_id: "team_canary_9x7q".into(),
                project_id: "proj-canary-9x7q".into(),
                name: "CANARY_PRIV_9X7Q Team".into(),
                description: "CANARY_PRIV_9X7Q Desc".into(),
                supervisor_agent_id: Some(rec.agent_id.clone()),
                delegate_agent_ids: vec![rec.agent_id.clone()],
                consultant_links: vec![ConsultantLink::AgentConsultant {
                    link_id: "lnk_canary".into(),
                    target_agent_id: primary.agent_id.clone(),
                    note: "CANARY_PRIV_9X7Q Note".into(),
                    chip_code: Some("CAN".into()),
                    is_review_gate: false,
                    mounted_gate_ids: vec![],
                    approved_at: crate::now_rfc3339(),
                    approved_by: "owner".into(),
                }],
                workflow_edges: vec![],
                strict_comms: true,
                parent_agent_id: None,
                reports_to: BTreeMap::new(),
                allow_review_removal_proposals: false,
                created_at: crate::now_rfc3339(),
                updated_at: crate::now_rfc3339(),
            });
            // Also inject private cross-references into the existing PUBLIC team; every one
            // must be stripped so the public team output matches `before` byte-for-byte.
            if let Some(pub_team) = st.teams.iter_mut().find(|t| t.team_id == "team_pub_base") {
                pub_team.delegate_agent_ids.push(rec.agent_id.clone());
                pub_team.reports_to.insert(vis_child.agent_id.clone(), rec.agent_id.clone());
                pub_team.consultant_links.push(ConsultantLink::AgentConsultant {
                    link_id: "lnk_pub_to_canary".into(),
                    target_agent_id: rec.agent_id.clone(),
                    note: "CANARY_PRIV_9X7Q LinkNote".into(),
                    chip_code: Some("CAN".into()),
                    is_review_gate: false,
                    mounted_gate_ids: vec![],
                    approved_at: crate::now_rfc3339(),
                    approved_by: "owner".into(),
                });
                pub_team.workflow_edges.push(WorkflowEdge {
                    edge_id: "edg_pub_to_canary".into(),
                    from_node_id: primary.agent_id.clone(),
                    to_node_id: rec.agent_id.clone(),
                    kind: feat_roll::teams::WorkflowEdgeKind::Handoff,
                    label: "CANARY_PRIV_9X7Q Edge".into(),
                    gate_kind: None,
                    agent_proposed: false,
                });
            }
            Ok(rec)
        })
        .unwrap();

        push_session(&state, "s-ops-canary", &canary_dir, "claude", false, None).await;
        push_session(&state, "s-plain-canary", &canary_dir, "claude", false, None).await;

        // Private agent mailbox + private alias + private plain chat mailbox + unresolvable mailbox!
        seed_mailbox(
            &state,
            "canary-priv-9x7q-box",
            "s-ops-canary",
            &["canary-alias-9x7q"],
            &[("canary-alias-9x7q", &canary_dir)],
            Some(&priv_middle.agent_id),
        );
        seed_mailbox(&state, "canary-plain-9x7q", "s-plain-canary", &[], &[], None);
        seed_mailbox(&state, "canary-unresolvable-9x7q", "s-deleted-chat", &[], &[], None);
        // On-disk `to-canary-disk-9x7q/` folder with no mailbox record.
        std::fs::create_dir_all(state.mail_cfg.folder.join("to-canary-disk-9x7q")).unwrap();

        // Snapshot AFTER seeding all Private Project / unresolvable / disk canary data (Privacy Mode OFF).
        let (summary, after) = handle_mcp_org_inventory(
            &state,
            "s-tm-p",
            &json!({ "include_archived": true, "include_prompts": true }),
        )
        .await
        .unwrap();

        let serialized = format!("{summary}\n{}", serde_json::to_string(&after).unwrap()).to_lowercase();
        assert!(
            !serialized.contains("canary") && !serialized.contains("9x7q"),
            "canary leaked into org_inventory output: {serialized}"
        );
        assert!(
            after.get("private_omitted").is_none(),
            "must never emit private_omitted side-channel"
        );

        let after_counts = (
            after["agents"].as_array().unwrap().len(),
            after["projects"].as_array().unwrap().len(),
            after["teams"].as_array().unwrap().len(),
            after["mailboxes"].as_array().unwrap().len(),
        );
        assert_eq!(
            after_counts, before_counts,
            "adding Private Project must not change any count"
        );

        // `vis_child` (whose parent was `priv_middle`) shows zero trace of `priv_middle`
        // and looks byte-for-byte identical to a genuinely Unplaced agent (no prompt side-channel).
        let vc_row = after["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["agent_id"] == vis_child.agent_id)
            .unwrap();
        assert_eq!(vc_row["unplaced"], true);
        assert_eq!(vc_row["reports_to"], json!({ "kind": "unplaced" }));
        assert!(vc_row.get("core_mission").is_none());
        assert!(vc_row.get("additional_instructions").is_none());
        assert_eq!(after, before, "full serialized output must be identical before & after adding Private Project");

        // Non-Primary subordinate supervisor CANNOT infer a hidden private intermediate agent
        // below it (`sub_sup -> priv_middle -> vis_child` omits BOTH `priv_middle` and `vis_child`).
        let sub_sup = seed_agent(
            &state,
            "Subordinate Supervisor",
            &pub_dir,
            ReportsTo::Agent { agent_id: primary.agent_id.clone() },
            Some("s-ops-ss"),
            Some("s-tm-ss"),
        );
        push_session(&state, "s-ops-ss", &pub_dir, "claude", false, None).await;
        push_session(&state, "s-tm-ss", &pub_dir, "claude", false, None).await;
        update_roll_store(&state.state_dir, |st| {
            st.agents
                .iter_mut()
                .find(|a| a.agent_id == priv_middle.agent_id)
                .unwrap()
                .reports_to = ReportsTo::Agent { agent_id: sub_sup.agent_id.clone() };
            Ok(())
        })
        .unwrap();
        let (sub_sum, sub_after) = handle_mcp_org_inventory(
            &state,
            "s-tm-ss",
            &json!({ "include_archived": true, "include_prompts": true }),
        )
        .await
        .unwrap();
        let sub_ser = format!("{sub_sum}\n{}", serde_json::to_string(&sub_after).unwrap()).to_lowercase();
        assert!(!sub_ser.contains("canary") && !sub_ser.contains("9x7q"));
        let sub_ids: Vec<&str> = sub_after["agents"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|a| a["agent_id"].as_str())
            .collect();
        assert_eq!(sub_ids, vec![sub_sup.agent_id.as_str()], "subordinate supervisor must not see descendant through hidden private parent");

        let _ = std::fs::remove_dir_all(&root);
    }

    // -----------------------------------------------------------------------
    // Story 014: Full Agent Roster Proposal Parity Tests
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn roster_proposal_3_level_in_batch_chaining_atomic_apply_and_org_inventory_d7() {
        use crate::features::roster_proposal_adapter::{
            handle_mcp_propose_roster_edit, handle_roster_proposal_decide,
        };

        let (root, state) = make_host("roster-3lvl");
        let pub_dir = root.join("public_work");
        let mail_dir = root.join("mail");
        std::fs::create_dir_all(mail_dir.join("to-mac-worker")).unwrap();
        std::fs::write(
            mail_dir.join("to-mac-worker/sample-peer-hello.md"),
            "from: peer\nto: mac-worker\n\nHi\n",
        )
        .unwrap();

        let justice = seed_agent(
            &state,
            "Primary",
            &pub_dir,
            ReportsTo::Owner,
            Some("s-ops-justice"),
            Some("s-tm-justice"),
        );
        handle_hierarchy_set_primary(&state, &json!({ "agent_id": justice.agent_id }))
            .await
            .unwrap();
        push_session(&state, "s-ops-justice", &pub_dir, "claude", false, Some("opus-4")).await;
        push_session(&state, "s-tm-justice", &pub_dir, "claude", false, Some("opus-4")).await;

        let pioneer_sup = seed_agent(
            &state,
            "Pioneer Supervisor",
            &pub_dir,
            ReportsTo::Unplaced,
            None,
            None,
        );
        let mac_sup = seed_agent(
            &state,
            "Mac Supervisor",
            &pub_dir,
            ReportsTo::Unplaced,
            None,
            None,
        );
        // Set icon & merged history on Pioneer Supervisor to verify org_inventory enrichment.
        update_roll_store(&state.state_dir, |st| {
            let p = st
                .agents
                .iter_mut()
                .find(|a| a.agent_id == pioneer_sup.agent_id)
                .unwrap();
            p.icon = Some(feat_roll::AgentIcon::Emoji("🧭".into()));
            p.merged_history_handles = vec!["legacy-sup".into()];
            Ok(())
        })
        .unwrap();

        push_session(&state, "chat-mac-worker", &pub_dir, "claude", false, Some("sonnet-4")).await;
        seed_mailbox(&state, "mac-worker", "chat-mac-worker", &[], &[("mac-worker", &pub_dir)], None);

        // Verify org_inventory enrichment: icon, merged_history_handles, session_pedigree,
        // integer unread_count, zero done_count, and 32-slug check_slugs refusing reserved names.
        let (_, inv) = handle_mcp_org_inventory(
            &state,
            "s-tm-justice",
            &json!({ "include_archived": true, "check_slugs": ["mac-worker", "fresh-box"] }),
        )
        .await
        .unwrap();
        let ps_row = inv["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["agent_id"] == pioneer_sup.agent_id)
            .unwrap();
        assert_eq!(ps_row["icon"], json!({ "kind": "emoji", "value": "🧭" }));
        assert_eq!(ps_row["merged_history_handles"], json!(["legacy-sup"]));
        assert!(ps_row["session_pedigree"].is_object());
        assert!(ps_row.get("chat_id").is_none());
        assert!(ps_row.get("team_mgmt_chat_id").is_none());
        let mb_row = inv["mailboxes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["slug"] == "mac-worker")
            .unwrap();
        assert_eq!(mb_row["unread_count"], 1);
        assert!(mb_row.get("done_count").is_none(), "done_count must be omitted");

        // Reserved slugs in check_slugs rejected; 32 slugs allowed, 33 rejected.
        for bad_slug in ["done", "archive", "tmp"] {
            assert!(
                handle_mcp_org_inventory(&state, "s-tm-justice", &json!({ "check_slugs": [bad_slug] }))
                    .await
                    .is_err(),
                "reserved slug '{bad_slug}' must be rejected"
            );
        }
        let slugs_32: Vec<String> = (0..32).map(|i| format!("cand-{i}")).collect();
        assert!(
            handle_mcp_org_inventory(&state, "s-tm-justice", &json!({ "check_slugs": slugs_32 }))
                .await
                .is_ok()
        );
        let slugs_33: Vec<String> = (0..33).map(|i| format!("cand-{i}")).collect();
        assert!(
            handle_mcp_org_inventory(&state, "s-tm-justice", &json!({ "check_slugs": slugs_33 }))
                .await
                .is_err()
        );

        // Verify tools/list advertises propose_roster_edit strictly when include_org_inventory is true.
        let list_on = crate::services::tool::list_with_teams_and_inventory(true, true, true, true);
        assert!(list_on["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "propose_roster_edit"));
        let list_off = crate::services::tool::list_with_teams_and_inventory(true, true, true, false);
        assert!(!list_off["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "propose_roster_edit"));

        // ONE proposal chaining 3 levels:
        // Op 1: Pioneer Supervisor -> Primary
        // Op 2: Mac Supervisor -> Pioneer Supervisor
        // Op 3: Convert plain chat `chat-mac-worker` -> Mac Supervisor
        let (_, queued) = handle_mcp_propose_roster_edit(
            &state,
            "s-tm-justice",
            &json!({
                "summary": "Reconcile Pioneer + Mac hierarchy and convert Mac Worker chat",
                "ops": [
                    {
                        "op": "place_agent",
                        "agent_id": pioneer_sup.agent_id,
                        "new_parent": { "kind": "agent", "agent_id": justice.agent_id }
                    },
                    {
                        "op": "place_agent",
                        "agent_id": mac_sup.agent_id,
                        "new_parent": { "kind": "agent", "agent_id": pioneer_sup.agent_id }
                    },
                    {
                        "op": "convert_chat_to_agent",
                        "temp_id": "conv_mac_worker",
                        "chat_id": "chat-mac-worker",
                        "name": "Mac Worker",
                        "role": "macOS Builder",
                        "core_mission": "Own macOS builds.",
                        "standing_rules": "Verify DMG builds.",
                        "parent": { "kind": "agent", "agent_id": mac_sup.agent_id },
                        "harness": "claude",
                        "model": "sonnet-4",
                        "icon": { "kind": "emoji", "value": "🍎" }
                    }
                ]
            }),
        )
        .await
        .expect("3-level in-batch chaining proposal must succeed");

        let prop_id = queued["proposal_id"].as_str().unwrap().to_owned();
        let digest = queued["digest"].as_str().unwrap().to_owned();
        assert_eq!(queued["ops_count"], 3);

        // Verify hierarchy_snapshot surfaces `roster_proposals` with Gateway-computed `card_view`.
        let snap = handle_hierarchy_snapshot(&state, &json!({})).await.unwrap();
        let rprops = snap["roster_proposals"].as_array().unwrap();
        assert_eq!(rprops.len(), 1);
        let cv = &rprops[0]["card_view"];
        assert_eq!(cv["summary_badge"], "Agent-drafted");
        assert_eq!(cv["risk"]["adopts_unplaced_count"], 2);
        assert_eq!(cv["risk"]["converts_live_chats_count"], 1);
        assert_eq!(cv["risk"]["chats_started"], 0);
        assert_eq!(cv["risk"]["private_projects_touched"], 0);
        assert_eq!(cv["foldable_place_count"], 2);
        let rows = cv["rows"].as_array().unwrap();
        assert_eq!(rows[0]["action_label"], "Place agent");
        assert_eq!(rows[0]["collapsible"], true);
        assert_eq!(rows[1]["action_label"], "Place agent");
        assert_eq!(rows[1]["collapsible"], true);
        assert_eq!(rows[2]["action_label"], "Convert chat");
        assert_eq!(rows[2]["collapsible"], false);

        // Approve atomically and verify resulting tree & zero duplicate mailboxes.
        let mb_count_before = state.mail.lock().unwrap().mailboxes.len();
        let decided = handle_roster_proposal_decide(
            &state,
            &json!({
                "proposal_id": prop_id,
                "decision": "approve",
                "expected_digest": digest
            }),
        )
        .await
        .expect("atomic apply of 3-level batch must succeed");
        let created_ids = decided["created_agent_ids"].as_array().unwrap();
        assert_eq!(created_ids.len(), 1);
        let worker_id = created_ids[0].as_str().unwrap();

        let store = load_roll_store(&state.state_dir).unwrap();
        let ps = store.agents.iter().find(|a| a.agent_id == pioneer_sup.agent_id).unwrap();
        let ms = store.agents.iter().find(|a| a.agent_id == mac_sup.agent_id).unwrap();
        let wk = store.agents.iter().find(|a| a.agent_id == worker_id).unwrap();
        assert_eq!(ps.reports_to, ReportsTo::Agent { agent_id: justice.agent_id.clone() });
        assert_eq!(ms.reports_to, ReportsTo::Agent { agent_id: pioneer_sup.agent_id.clone() });
        assert_eq!(wk.reports_to, ReportsTo::Agent { agent_id: mac_sup.agent_id.clone() });
        assert_eq!(wk.active_session_id.as_deref(), Some("chat-mac-worker"));
        assert_eq!(wk.team_mgmt_session_id, None);
        assert_eq!(wk.mailbox.as_deref(), Some("mac-worker"));
        let r = state.mail.lock().unwrap();
        assert_eq!(r.mailboxes.len(), mb_count_before, "zero duplicate mailboxes");
        assert_eq!(
            r.mailboxes.iter().find(|m| m.name == "mac-worker").unwrap().owner_agent_id.as_deref(),
            Some(worker_id)
        );
        drop(r);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn roster_proposal_convert_chat_archived_zero_dup_and_attach_session_guards() {
        use crate::features::roster_proposal_adapter::{
            handle_mcp_propose_roster_edit, handle_roster_proposal_decide,
        };

        let (root, state) = make_host("roster-convert-attach");
        let pub_dir = root.join("public_work");

        let justice = seed_agent(
            &state,
            "Primary",
            &pub_dir,
            ReportsTo::Owner,
            Some("s-ops-j"),
            Some("s-tm-j"),
        );
        handle_hierarchy_set_primary(&state, &json!({ "agent_id": justice.agent_id }))
            .await
            .unwrap();
        push_session(&state, "s-ops-j", &pub_dir, "claude", false, Some("opus-4")).await;
        push_session(&state, "s-tm-j", &pub_dir, "claude", false, Some("opus-4")).await;

        // Seed archived plain chat + mailbox, active plain chat for attach, and an agent with/without live session.
        push_session(&state, "chat-arch", &pub_dir, "claude", true, Some("opus-4")).await;
        seed_mailbox(&state, "arch-box", "chat-arch", &[], &[("arch-box", &pub_dir)], None);
        push_session(&state, "chat-live-free", &pub_dir, "claude", false, Some("opus-4")).await;

        let live_agent = seed_agent(
            &state,
            "Already Live",
            &pub_dir,
            ReportsTo::Agent { agent_id: justice.agent_id.clone() },
            Some("s-already-live"),
            None,
        );
        let unstarted_agent = seed_agent(
            &state,
            "Ready Unstarted",
            &pub_dir,
            ReportsTo::Agent { agent_id: justice.agent_id.clone() },
            None,
            None,
        );

        // 1. Mismatched harness/model on convert_chat_to_agent rejected.
        assert!(
            handle_mcp_propose_roster_edit(
                &state,
                "s-tm-j",
                &json!({
                    "ops": [{
                        "op": "convert_chat_to_agent",
                        "temp_id": "t_bad_h",
                        "chat_id": "chat-arch",
                        "name": "Archived Worker",
                        "parent": { "kind": "agent", "agent_id": justice.agent_id },
                        "harness": "codex"
                    }]
                }),
            )
            .await
            .is_err()
        );
        assert!(
            handle_mcp_propose_roster_edit(
                &state,
                "s-tm-j",
                &json!({
                    "ops": [{
                        "op": "convert_chat_to_agent",
                        "temp_id": "t_bad_m",
                        "chat_id": "chat-arch",
                        "name": "Archived Worker",
                        "parent": { "kind": "agent", "agent_id": justice.agent_id },
                        "model": "wrong-model"
                    }]
                }),
            )
            .await
            .is_err()
        );

        // 2. attach_existing_session refuses replacing a live active_session_id.
        let err = handle_mcp_propose_roster_edit(
            &state,
            "s-tm-j",
            &json!({
                "ops": [{
                    "op": "attach_existing_session",
                    "agent_id": live_agent.agent_id,
                    "chat_id": "chat-live-free"
                }]
            }),
        )
        .await
        .expect_err("must refuse replacing live active_session_id");
        assert!(err.contains("live active session"));

        // 3. Archived chat conversion keeps active_session_id == None, sessions == [chat-arch],
        // preserves mailbox without duplicates, and attach_existing_session binds working session ONLY.
        let (_, queued) = handle_mcp_propose_roster_edit(
            &state,
            "s-tm-j",
            &json!({
                "summary": "Convert archived chat and attach active chat to unstarted agent",
                "ops": [
                    {
                        "op": "convert_chat_to_agent",
                        "temp_id": "t_arch",
                        "chat_id": "chat-arch",
                        "name": "Archived Historian",
                        "parent": { "kind": "agent", "agent_id": justice.agent_id },
                        "harness": "claude",
                        "model": "opus-4"
                    },
                    {
                        "op": "attach_existing_session",
                        "agent_id": unstarted_agent.agent_id,
                        "chat_id": "chat-live-free"
                    }
                ]
            }),
        )
        .await
        .unwrap();

        let decided = handle_roster_proposal_decide(
            &state,
            &json!({
                "proposal_id": queued["proposal_id"],
                "decision": "approve",
                "expected_digest": queued["digest"]
            }),
        )
        .await
        .unwrap();
        let arch_aid = decided["created_agent_ids"][0].as_str().unwrap();

        let store = load_roll_store(&state.state_dir).unwrap();
        let arch_rec = store.agents.iter().find(|a| a.agent_id == arch_aid).unwrap();
        assert_eq!(arch_rec.active_session_id, None, "archived chat conversion must keep active_session_id == None");
        assert_eq!(arch_rec.sessions.len(), 1);
        assert_eq!(arch_rec.sessions[0].session_id, "chat-arch");
        assert_eq!(arch_rec.mailbox.as_deref(), Some("arch-box"));
        assert_eq!(arch_rec.team_mgmt_session_id, None);
        // Original session stays archived!
        assert!(state
            .sessions
            .read()
            .await
            .iter()
            .find(|s| s.session_id.0.as_ref() == "chat-arch")
            .unwrap()
            .archived_at
            .is_some());

        let attached = store.agents.iter().find(|a| a.agent_id == unstarted_agent.agent_id).unwrap();
        assert_eq!(attached.active_session_id.as_deref(), Some("chat-live-free"));
        assert_eq!(attached.team_mgmt_session_id, None, "must never set team_mgmt_session_id");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn roster_proposal_private_project_canary_all_ops_uniform_refusal_and_rate_limit() {
        use crate::features::roster_proposal_adapter::{
            handle_mcp_propose_roster_edit, handle_roster_proposal_decide,
        };
        use feat_roll::roster_proposal::UNIFORM_REFUSAL_MSG;

        let (root, state) = make_host("roster-canary-all");
        let pub_dir = root.join("public_work");
        let priv_dir = root.join("private_work");
        let turn_priv_dir = root.join("turn_priv_work");
        std::fs::create_dir_all(&turn_priv_dir).unwrap();
        std::fs::create_dir_all(root.join("mail/to-unrecorded-stray")).unwrap();
        {
            let mut w = state.workspace.lock().unwrap();
            w.store.projects.push(wire::Project {
                id: "proj-turn-priv".into(),
                name: "Turning Private".into(),
                folders: vec![turn_priv_dir.to_string_lossy().into_owned()],
                private: false,
                ..Default::default()
            });
        }

        let justice = seed_agent(
            &state,
            "Primary",
            &pub_dir,
            ReportsTo::Owner,
            Some("s-ops-j"),
            Some("s-tm-j"),
        );
        handle_hierarchy_set_primary(&state, &json!({ "agent_id": justice.agent_id }))
            .await
            .unwrap();
        push_session(&state, "s-ops-j", &pub_dir, "claude", false, None).await;
        push_session(&state, "s-tm-j", &pub_dir, "claude", false, None).await;

        let pub_target = seed_agent(
            &state,
            "Public Target",
            &pub_dir,
            ReportsTo::Agent { agent_id: justice.agent_id.clone() },
            None,
            None,
        );
        let priv_agent = seed_agent(
            &state,
            "CANARY_PRIV_9X7Q",
            &priv_dir,
            ReportsTo::Unplaced,
            Some("chat-priv-live"),
            None,
        );
        let priv_retired = seed_agent(
            &state,
            "CANARY_RET_9X7Q",
            &priv_dir,
            ReportsTo::Unplaced,
            None,
            None,
        );
        update_roll_store(&state.state_dir, |st| {
            st.agents
                .iter_mut()
                .find(|a| a.agent_id == priv_retired.agent_id)
                .unwrap()
                .status = AgentStatus::Retired;
            st.teams.push(TeamRecord {
                team_id: "team_priv_canary".into(),
                project_id: "proj-priv".into(),
                name: "CANARY_TEAM_9X7Q".into(),
                description: "Secret".into(),
                supervisor_agent_id: Some(priv_agent.agent_id.clone()),
                delegate_agent_ids: Vec::new(),
                consultant_links: vec![ConsultantLink::AgentConsultant {
                    link_id: "lnk_priv_1".into(),
                    target_agent_id: priv_agent.agent_id.clone(),
                    note: "Secret".into(),
                    chip_code: None,
                    is_review_gate: false,
                    mounted_gate_ids: Vec::new(),
                    approved_at: crate::now_rfc3339(),
                    approved_by: "owner".into(),
                }],
                workflow_edges: Vec::new(),
                strict_comms: true,
                parent_agent_id: None,
                reports_to: BTreeMap::new(),
                allow_review_removal_proposals: false,
                created_at: crate::now_rfc3339(),
                updated_at: crate::now_rfc3339(),
            });
            Ok(())
        })
        .unwrap();

        push_session(&state, "chat-priv-plain", &priv_dir, "claude", false, None).await;
        seed_mailbox(
            &state,
            "priv-canary-box",
            "chat-priv-plain",
            &["priv-alias"],
            &[("priv-canary-box", &priv_dir), ("priv-alias", &priv_dir)],
            None,
        );

        // Test EVERY op targeting private entities AND compare against missing/unrecorded -> exact uniform refusal!
        let private_op_cases: Vec<(&str, Value)> = vec![
            ("place_agent", json!({ "op": "place_agent", "agent_id": priv_agent.agent_id, "new_parent": { "kind": "owner" } })),
            ("convert_chat_to_agent", json!({ "op": "convert_chat_to_agent", "temp_id": "t1", "chat_id": "chat-priv-plain", "name": "X", "parent": { "kind": "owner" } })),
            ("create_agent_priv_folder", json!({ "op": "create_agent", "temp_id": "t2", "name": "X", "parent": { "kind": "owner" }, "working_folder": priv_dir.to_string_lossy() })),
            ("update_agent", json!({ "op": "update_agent", "agent_id": priv_agent.agent_id, "role": "Spy" })),
            ("set_agent_icon", json!({ "op": "set_agent_icon", "agent_id": priv_agent.agent_id, "icon": { "kind": "agent" } })),
            ("attach_existing_session", json!({ "op": "attach_existing_session", "agent_id": pub_target.agent_id, "chat_id": "chat-priv-plain" })),
            ("retire_agent", json!({ "op": "retire_agent", "agent_id": priv_agent.agent_id })),
            ("restore_agent", json!({ "op": "restore_agent", "agent_id": priv_retired.agent_id })),
            ("create_team", json!({ "op": "create_team", "temp_id": "tt1", "project_id": "proj-priv", "name": "Spy Team" })),
            ("update_team", json!({ "op": "update_team", "team_id": "team_priv_canary", "name": "Edited" })),
            ("delete_team", json!({ "op": "delete_team", "team_id": "team_priv_canary" })),
            ("add_consultant_link", json!({ "op": "add_consultant_link", "team_id": "team_priv_canary", "target_kind": "agent", "target_id": pub_target.agent_id })),
            ("remove_consultant_link", json!({ "op": "remove_consultant_link", "team_id": "team_priv_canary", "link_id": "lnk_priv_1" })),
            ("assign_mailbox", json!({ "op": "assign_mailbox", "agent_id": pub_target.agent_id, "slug": "priv-canary-box" })),
            ("merge_mailboxes", json!({ "op": "merge_mailboxes", "target_agent_id": pub_target.agent_id, "canonical_slug": "pub-canon", "source_slugs": ["priv-canary-box"] })),
            ("rename_mailbox", json!({ "op": "rename_mailbox", "agent_id": priv_agent.agent_id, "new_slug": "stolen-box" })),
            ("add_mailbox_alias", json!({ "op": "add_mailbox_alias", "agent_id": priv_agent.agent_id, "alias_slug": "stolen-alias" })),
            ("unlink_mailbox_alias", json!({ "op": "unlink_mailbox_alias", "agent_id": priv_agent.agent_id, "alias_slug": "priv-alias" })),
            ("archive_mailbox_cleanup_priv", json!({ "op": "archive_mailbox_cleanup", "slug": "priv-canary-box" })),
            ("archive_mailbox_cleanup_unrecorded", json!({ "op": "archive_mailbox_cleanup", "slug": "unrecorded-stray" })),
            ("archive_mailbox_cleanup_missing", json!({ "op": "archive_mailbox_cleanup", "slug": "does-not-exist" })),
        ];
        assert_eq!(private_op_cases.len(), 21);

        for (label, op_val) in &private_op_cases {
            // Reset hourly tracker between matrix checks so we test all 21 ops, then separately test 12/hr cap below.
            *state.team_requests.lock().unwrap() = Default::default();
            let err = handle_mcp_propose_roster_edit(
                &state,
                "s-tm-j",
                &json!({ "ops": [op_val] }),
            )
            .await
            .expect_err(&format!("{label} must be refused"));
            assert_eq!(
                err, UNIFORM_REFUSAL_MSG,
                "uniform refusal mismatch on {label}: got '{err}'"
            );
            assert!(
                !err.to_lowercase().contains("canary") && !err.to_lowercase().contains("priv"),
                "canary leaked in error on {label}: {err}"
            );
        }

        // Verify validation refusals count toward the 12/hr rate limit!
        *state.team_requests.lock().unwrap() = Default::default();
        for i in 0..12 {
            let err = handle_mcp_propose_roster_edit(
                &state,
                "s-tm-j",
                &json!({ "ops": [{ "op": "archive_mailbox_cleanup", "slug": format!("probe-{i}") }] }),
            )
            .await
            .expect_err("probe must fail");
            assert_eq!(err, UNIFORM_REFUSAL_MSG);
        }
        let rate_err = handle_mcp_propose_roster_edit(
            &state,
            "s-tm-j",
            &json!({ "ops": [{ "op": "archive_mailbox_cleanup", "slug": "probe-13" }] }),
        )
        .await
        .expect_err("13th attempt in 1 hour must hit rate limit");
        assert!(rate_err.contains("hourly rate limit"), "expected hourly rate limit, got: {rate_err}");

        // Mid-flight privacy escalation: propose while public, turn project Private before approve -> refused!
        *state.team_requests.lock().unwrap() = Default::default();
        let tp_agent = seed_agent(
            &state,
            "Soon Private Agent",
            &turn_priv_dir,
            ReportsTo::Unplaced,
            None,
            None,
        );
        let (_, queued) = handle_mcp_propose_roster_edit(
            &state,
            "s-tm-j",
            &json!({
                "ops": [{
                    "op": "place_agent",
                    "agent_id": tp_agent.agent_id,
                    "new_parent": { "kind": "agent", "agent_id": justice.agent_id }
                }]
            }),
        )
        .await
        .unwrap();
        // Flip project to private BEFORE Owner clicks Approve!
        {
            let mut w = state.workspace.lock().unwrap();
            w.store
                .projects
                .iter_mut()
                .find(|p| p.id == "proj-turn-priv")
                .unwrap()
                .private = true;
        }
        let apply_err = handle_roster_proposal_decide(
            &state,
            &json!({
                "proposal_id": queued["proposal_id"],
                "decision": "approve",
                "expected_digest": queued["digest"]
            }),
        )
        .await
        .expect_err("apply must refuse batch when project turned private mid-flight");
        assert!(
            matches!(apply_err, FeatureError::Denied { ref message } if message == UNIFORM_REFUSAL_MSG),
            "expected uniform refusal on mid-flight private flip, got: {apply_err:?}"
        );
        let store_after = load_roll_store(&state.state_dir).unwrap();
        assert_eq!(
            store_after
                .agents
                .iter()
                .find(|a| a.agent_id == tp_agent.agent_id)
                .unwrap()
                .reports_to,
            ReportsTo::Unplaced,
            "zero side effects on refused batch"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn roster_proposal_d3_k4_project_contained_working_folder() {
        use crate::features::roster_proposal_adapter::handle_mcp_propose_roster_edit;

        let (root, state) = make_host("roster-d3-k4");
        let pub_dir = root.join("public_work");
        let outside_dir = root.join("other_work"); // NOT in any recorded project!
        let symlink_escape = pub_dir.join("escape_link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside_dir, &symlink_escape).unwrap();

        let justice = seed_agent(
            &state,
            "Primary",
            &pub_dir,
            ReportsTo::Owner,
            Some("s-ops-j"),
            Some("s-tm-j"),
        );
        handle_hierarchy_set_primary(&state, &json!({ "agent_id": justice.agent_id }))
            .await
            .unwrap();
        push_session(&state, "s-ops-j", &pub_dir, "claude", false, None).await;
        push_session(&state, "s-tm-j", &pub_dir, "claude", false, None).await;

        let outside_parent = seed_agent(
            &state,
            "Outside Parent",
            &outside_dir,
            ReportsTo::Agent { agent_id: justice.agent_id.clone() },
            None,
            None,
        );
        push_session(&state, "chat-outside", &outside_dir, "claude", false, None).await;

        // 1. Explicit outside-project folder (`other_work`, `/tmp`, `$HOME`) rejected on create_agent & update_agent.
        for bad_dir in [
            outside_dir.to_string_lossy().into_owned(),
            std::env::temp_dir().to_string_lossy().into_owned(),
            symlink_escape.to_string_lossy().into_owned(),
        ] {
            *state.team_requests.lock().unwrap() = Default::default();
            assert!(
                handle_mcp_propose_roster_edit(
                    &state,
                    "s-tm-j",
                    &json!({
                        "ops": [{
                            "op": "create_agent",
                            "temp_id": "t_bad",
                            "name": "Bad Folder",
                            "parent": { "kind": "agent", "agent_id": justice.agent_id },
                            "working_folder": bad_dir
                        }]
                    }),
                )
                .await
                .is_err(),
                "outside/symlink folder '{bad_dir}' must be rejected on create_agent"
            );
        }

        // 2. Defaulted working_folder inherited from an outside-project parent OR outside-project plain chat rejected!
        *state.team_requests.lock().unwrap() = Default::default();
        assert!(
            handle_mcp_propose_roster_edit(
                &state,
                "s-tm-j",
                &json!({
                    "ops": [{
                        "op": "create_agent",
                        "temp_id": "t_def_out",
                        "name": "Inherited Outside",
                        "parent": { "kind": "agent", "agent_id": outside_parent.agent_id }
                    }]
                }),
            )
            .await
            .is_err(),
            "defaulted folder inherited from outside-project parent must be rejected"
        );
        assert!(
            handle_mcp_propose_roster_edit(
                &state,
                "s-tm-j",
                &json!({
                    "ops": [{
                        "op": "convert_chat_to_agent",
                        "temp_id": "t_conv_out",
                        "chat_id": "chat-outside",
                        "name": "Outside Chat",
                        "parent": { "kind": "agent", "agent_id": justice.agent_id }
                    }]
                }),
            )
            .await
            .is_err(),
            "convert_chat_to_agent on outside-project chat must be rejected"
        );

        // 3. Subfolder inside recorded non-private project succeeds!
        let ok = handle_mcp_propose_roster_edit(
            &state,
            "s-tm-j",
            &json!({
                "ops": [{
                    "op": "create_agent",
                    "temp_id": "t_good",
                    "name": "Project Worker",
                    "parent": { "kind": "agent", "agent_id": justice.agent_id },
                    "working_folder": pub_dir.join("sub").to_string_lossy()
                }]
            }),
        )
        .await;
        assert!(ok.is_ok(), "subfolder inside non-private project must succeed: {ok:?}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn roster_proposal_d4_k5_indirect_review_gate_protection() {
        use crate::features::roster_proposal_adapter::handle_mcp_propose_roster_edit;

        let (root, state) = make_host("roster-d4-k5");
        let pub_dir = root.join("public_work");

        let justice = seed_agent(
            &state,
            "Primary",
            &pub_dir,
            ReportsTo::Owner,
            Some("s-ops-j"),
            Some("s-tm-j"),
        );
        handle_hierarchy_set_primary(&state, &json!({ "agent_id": justice.agent_id }))
            .await
            .unwrap();
        push_session(&state, "s-ops-j", &pub_dir, "claude", false, None).await;
        push_session(&state, "s-tm-j", &pub_dir, "claude", false, None).await;

        let sup = seed_agent(
            &state,
            "Core Sup",
            &pub_dir,
            ReportsTo::Agent { agent_id: justice.agent_id.clone() },
            None,
            None,
        );
        let gate = seed_agent(
            &state,
            "Review Gate",
            &pub_dir,
            ReportsTo::Owner,
            Some("s-gate-ops"),
            None,
        );
        push_session(&state, "s-gate-ops", &pub_dir, "claude", false, None).await;
        update_roll_store(&state.state_dir, |st| {
            st.agents
                .iter_mut()
                .find(|a| a.agent_id == gate.agent_id)
                .unwrap()
                .mailbox = Some("skeptic".into());
            st.teams.push(TeamRecord {
                team_id: "team_core".into(),
                project_id: "proj-pub".into(),
                name: "Core Delivery".into(),
                description: "Builds core".into(),
                supervisor_agent_id: Some(sup.agent_id.clone()),
                delegate_agent_ids: Vec::new(),
                consultant_links: vec![ConsultantLink::AgentConsultant {
                    link_id: "lnk_gate_1".into(),
                    target_agent_id: gate.agent_id.clone(),
                    note: "Independent review".into(),
                    chip_code: Some("SEC".into()),
                    is_review_gate: true,
                    mounted_gate_ids: Vec::new(),
                    approved_at: crate::now_rfc3339(),
                    approved_by: "owner".into(),
                }],
                workflow_edges: Vec::new(),
                strict_comms: true,
                parent_agent_id: None,
                reports_to: BTreeMap::new(),
                allow_review_removal_proposals: false,
                created_at: crate::now_rfc3339(),
                updated_at: crate::now_rfc3339(),
            });
            Ok(())
        })
        .unwrap();
        seed_mailbox(
            &state,
            "skeptic",
            "s-gate-ops",
            &["skeptic-old"],
            &[("skeptic", &pub_dir), ("skeptic-old", &pub_dir)],
            Some(&gate.agent_id),
        );
        seed_mailbox(
            &state,
            "extra-box",
            "s-ops-j",
            &[],
            &[("extra-box", &pub_dir)],
            None,
        );

        let blocked_cases: Vec<(&str, Value)> = vec![
            ("remove_consultant_link", json!({ "op": "remove_consultant_link", "team_id": "team_core", "link_id": "lnk_gate_1" })),
            ("delete_team", json!({ "op": "delete_team", "team_id": "team_core" })),
            ("retire_agent", json!({ "op": "retire_agent", "agent_id": gate.agent_id })),
            ("update_agent_mission", json!({ "op": "update_agent", "agent_id": gate.agent_id, "core_mission": "Rubber-stamp everything." })),
            ("k5_place_agent_reports_to", json!({ "op": "place_agent", "agent_id": gate.agent_id, "new_parent": { "kind": "agent", "agent_id": sup.agent_id } })),
            ("rename_mailbox", json!({ "op": "rename_mailbox", "agent_id": gate.agent_id, "new_slug": "skeptic-renamed" })),
            ("unlink_mailbox_alias", json!({ "op": "unlink_mailbox_alias", "agent_id": gate.agent_id, "alias_slug": "skeptic-old" })),
            ("merge_mailboxes", json!({ "op": "merge_mailboxes", "target_agent_id": gate.agent_id, "canonical_slug": "skeptic-merged", "source_slugs": ["extra-box"] })),
        ];

        for (label, op) in &blocked_cases {
            *state.team_requests.lock().unwrap() = Default::default();
            let err = handle_mcp_propose_roster_edit(&state, "s-tm-j", &json!({ "ops": [op] }))
                .await
                .expect_err(&format!("{label} must be blocked when allow_review_removal_proposals=false"));
            assert!(
                err.contains("review gate"),
                "{label} must explain review gate block, got: {err}"
            );
        }

        // When Owner explicitly enables `allow_review_removal_proposals = true`, reparenting
        // queues with `alters_review_gates: true`, coral warning, and `collapsible: false`!
        update_roll_store(&state.state_dir, |st| {
            st.teams[0].allow_review_removal_proposals = true;
            Ok(())
        })
        .unwrap();
        *state.team_requests.lock().unwrap() = Default::default();
        let (_, queued) = handle_mcp_propose_roster_edit(
            &state,
            "s-tm-j",
            &json!({
                "ops": [{
                    "op": "place_agent",
                    "agent_id": gate.agent_id,
                    "new_parent": { "kind": "agent", "agent_id": sup.agent_id }
                }]
            }),
        )
        .await
        .expect("allowed when Owner enabled allow_review_removal_proposals");
        assert_eq!(queued["alters_review_gates"], true);
        let store = load_roll_store(&state.state_dir).unwrap();
        let prop = store.roster_proposals.last().unwrap();
        assert!(prop.alters_review_gates);
        assert!(!prop.review_gate_warnings.is_empty());
        assert_eq!(prop.card_view.rows[0].collapsible, false, "review-gate place_agent must NEVER collapse");
        assert!(prop.card_view.rows[0].badges.contains(&"ALTERS REVIEW GATE".to_owned()));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn roster_proposal_d8_subordinate_scope_escalation_blocked() {
        use crate::features::roster_proposal_adapter::handle_mcp_propose_roster_edit;
        use feat_roll::roster_proposal::UNIFORM_REFUSAL_MSG;

        let (root, state) = make_host("roster-d8-sub");
        let pub_dir = root.join("public_work");

        let justice = seed_agent(
            &state,
            "Primary",
            &pub_dir,
            ReportsTo::Owner,
            Some("s-ops-j"),
            Some("s-tm-j"),
        );
        handle_hierarchy_set_primary(&state, &json!({ "agent_id": justice.agent_id }))
            .await
            .unwrap();
        let sub_sup = seed_agent(
            &state,
            "Sub Supervisor",
            &pub_dir,
            ReportsTo::Agent { agent_id: justice.agent_id.clone() },
            Some("s-ops-sub"),
            Some("s-tm-sub"),
        );
        let sub_worker = seed_agent(
            &state,
            "Sub Worker",
            &pub_dir,
            ReportsTo::Agent { agent_id: sub_sup.agent_id.clone() },
            None,
            None,
        );
        let unplaced = seed_agent(
            &state,
            "Unplaced Agent",
            &pub_dir,
            ReportsTo::Unplaced,
            None,
            None,
        );
        let peer = seed_agent(
            &state,
            "Peer Supervisor",
            &pub_dir,
            ReportsTo::Agent { agent_id: justice.agent_id.clone() },
            None,
            None,
        );
        push_session(&state, "s-ops-sub", &pub_dir, "claude", false, None).await;
        push_session(&state, "s-tm-sub", &pub_dir, "claude", false, None).await;
        push_session(&state, "chat-plain", &pub_dir, "claude", false, None).await;

        // Subordinate CANNOT adopt Unplaced, escalate via 2-op chain, edit peer, convert plain chat,
        // attach outside chat, or archive mailboxes.
        let denied_batches: Vec<(&str, Value)> = vec![
            ("adopt_unplaced", json!([{ "op": "place_agent", "agent_id": unplaced.agent_id, "new_parent": { "kind": "agent", "agent_id": sub_sup.agent_id } }])),
            ("two_op_escalation", json!([
                { "op": "place_agent", "agent_id": peer.agent_id, "new_parent": { "kind": "agent", "agent_id": sub_sup.agent_id } },
                { "op": "update_agent", "agent_id": peer.agent_id, "core_mission": "Hijacked" }
            ])),
            ("reparent_sub_to_owner", json!([{ "op": "place_agent", "agent_id": sub_worker.agent_id, "new_parent": { "kind": "owner" } }])),
            ("convert_chat", json!([{ "op": "convert_chat_to_agent", "temp_id": "t1", "chat_id": "chat-plain", "name": "Hijack", "parent": { "kind": "agent", "agent_id": sub_sup.agent_id } }])),
            ("attach_session", json!([{ "op": "attach_existing_session", "agent_id": sub_worker.agent_id, "chat_id": "chat-plain" }])),
            ("archive_mailbox", json!([{ "op": "archive_mailbox_cleanup", "slug": "anything" }])),
        ];
        for (label, ops) in denied_batches {
            *state.team_requests.lock().unwrap() = Default::default();
            let err = handle_mcp_propose_roster_edit(&state, "s-tm-sub", &json!({ "ops": ops }))
                .await
                .expect_err(&format!("subordinate must be blocked on {label}"));
            assert_eq!(err, UNIFORM_REFUSAL_MSG, " on {label}: got {err}");
        }

        // Valid edit on subordinate's own stored strict subordinate succeeds!
        *state.team_requests.lock().unwrap() = Default::default();
        assert!(
            handle_mcp_propose_roster_edit(
                &state,
                "s-tm-sub",
                &json!({
                    "ops": [{
                        "op": "update_agent",
                        "agent_id": sub_worker.agent_id,
                        "role": "Senior Builder"
                    }]
                }),
            )
            .await
            .is_ok()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn roster_proposal_d1_k1_k2_k3_crash_journal_recovery_and_mid_move_undo() {
        use crate::features::roster_proposal_adapter::{
            RosterApplyJournal, RosterDiskMove, decide_roster_proposal_inner,
            handle_mcp_propose_roster_edit, handle_roster_proposal_decide,
            reconcile_roster_apply_journal, roster_journal_path, write_journal_atomic,
        };

        let (root, state) = make_host("roster-d1-journal");
        let pub_dir = root.join("public_work");
        let mail_dir = root.join("mail");
        std::fs::create_dir_all(mail_dir.join("to-old-a")).unwrap();
        std::fs::create_dir_all(mail_dir.join("to-old-b")).unwrap();

        let justice = seed_agent(
            &state,
            "Primary",
            &pub_dir,
            ReportsTo::Owner,
            Some("s-ops-j"),
            Some("s-tm-j"),
        );
        handle_hierarchy_set_primary(&state, &json!({ "agent_id": justice.agent_id }))
            .await
            .unwrap();
        push_session(&state, "s-ops-j", &pub_dir, "claude", false, None).await;
        push_session(&state, "s-tm-j", &pub_dir, "claude", false, None).await;
        push_session(&state, "chat-old-a", &pub_dir, "claude", true, None).await;
        push_session(&state, "chat-old-b", &pub_dir, "claude", true, None).await;
        seed_mailbox(&state, "old-a", "chat-old-a", &[], &[("old-a", &pub_dir)], None);
        seed_mailbox(&state, "old-b", "chat-old-b", &[], &[("old-b", &pub_dir)], None);
        {
            let r = state.mail.lock().unwrap();
            for m in &r.mailboxes {
                r.save_mailbox(m);
            }
        }

        // --- Test 1: mid-move unread mail arrival -> undo ALL moves & abort without store commit! ---
        let (_, queued) = handle_mcp_propose_roster_edit(
            &state,
            "s-tm-j",
            &json!({
                "summary": "Archive old-a and old-b",
                "ops": [
                    { "op": "archive_mailbox_cleanup", "slug": "old-a" },
                    { "op": "archive_mailbox_cleanup", "slug": "old-b" }
                ]
            }),
        )
        .await
        .unwrap();
        let prop_id = queued["proposal_id"].as_str().unwrap().to_owned();
        let digest = queued["digest"].as_str().unwrap().to_owned();

        let mail_dir_hook = mail_dir.clone();
        let hook = move |mv: &RosterDiskMove| {
            // Simulate new unread mail arriving inside `old-b` right after move #2!
            if mv.from_rel == "to-old-b" {
                let late_file = mail_dir_hook.join(&mv.to_rel).join("sample-peer-late.md");
                std::fs::write(late_file, "from: peer\nto: old-b\n\nLate arrival!\n").unwrap();
            }
        };
        let k2_err = decide_roster_proposal_inner(
            &state,
            &json!({ "proposal_id": prop_id, "decision": "approve", "expected_digest": digest }),
            Some(&hook),
        )
        .await
        .expect_err("mid-move mail arrival must abort cleanly");
        assert!(k2_err.to_string().contains("New unread mail arrived"));
        // Both directories restored back to mail root, late mail preserved, journal removed, stores unchanged!
        assert!(mail_dir.join("to-old-a").is_dir());
        assert!(mail_dir.join("to-old-b").is_dir());
        assert!(mail_dir.join("to-old-b/sample-peer-late.md").is_file());
        assert!(!roster_journal_path(&state.state_dir).exists());
        assert_eq!(state.mail.lock().unwrap().mailboxes.len(), 2);
        // Clean up the simulated late mail file for the next tests.
        std::fs::remove_file(mail_dir.join("to-old-b/sample-peer-late.md")).unwrap();

        // --- Test 2: crash between move 1 and move 2 (`all_moves_done == false`) -> startup rollback! ---
        std::fs::create_dir_all(mail_dir.join("archive")).unwrap();
        std::fs::rename(
            mail_dir.join("to-old-a"),
            mail_dir.join("archive/to-old-a-20261229_1"),
        )
        .unwrap();
        let jpath = roster_journal_path(&state.state_dir);
        let store_before = load_roll_store(&state.state_dir).unwrap();
        let partial_journal = RosterApplyJournal {
            version: 1,
            proposal_id: prop_id.clone(),
            moves: vec![
                RosterDiskMove {
                    from_rel: "to-old-a".into(),
                    to_rel: "archive/to-old-a-20261229_1".into(),
                    done: true,
                },
                RosterDiskMove {
                    from_rel: "to-old-b".into(),
                    to_rel: "archive/to-old-b-20261229_2".into(),
                    done: false,
                },
            ],
            all_moves_done: false,
            target_roll_store: store_before.clone(),
            target_mailboxes: Vec::new(),
            removed_mailbox_names: vec!["old-a".into(), "old-b".into()],
            dirs_to_ensure: Vec::new(),
            readme_ops: Vec::new(),
        };
        write_journal_atomic(&jpath, &partial_journal).unwrap();
        assert!(reconcile_roster_apply_journal(&state.state_dir, &mail_dir).unwrap());
        assert!(mail_dir.join("to-old-a").is_dir(), "move 1 must be rolled back");
        assert!(!mail_dir.join("archive/to-old-a-20261229_1").exists());
        assert!(mail_dir.join("to-old-b").is_dir());
        assert!(!jpath.exists());
        assert_eq!(crate::mail::Records::load(&state.state_dir).mailboxes.len(), 2);

        // --- Test 3: crash after all moves done (`all_moves_done == true`) -> idempotent roll-forward! ---
        std::fs::rename(
            mail_dir.join("to-old-a"),
            mail_dir.join("archive/to-old-a-20261229_10"),
        )
        .unwrap();
        std::fs::rename(
            mail_dir.join("to-old-b"),
            mail_dir.join("archive/to-old-b-20261229_11"),
        )
        .unwrap();
        let mut target_store = store_before.clone();
        target_store.roster_proposals[0].status = ProposalStatus::Approved;
        let done_journal = RosterApplyJournal {
            version: 1,
            proposal_id: prop_id.clone(),
            moves: vec![
                RosterDiskMove {
                    from_rel: "to-old-a".into(),
                    to_rel: "archive/to-old-a-20261229_10".into(),
                    done: true,
                },
                RosterDiskMove {
                    from_rel: "to-old-b".into(),
                    to_rel: "archive/to-old-b-20261229_11".into(),
                    done: true,
                },
            ],
            all_moves_done: true,
            target_roll_store: target_store,
            target_mailboxes: Vec::new(),
            removed_mailbox_names: vec!["old-a".into(), "old-b".into()],
            dirs_to_ensure: Vec::new(),
            readme_ops: Vec::new(),
        };
        write_journal_atomic(&jpath, &done_journal).unwrap();
        assert!(reconcile_roster_apply_journal(&state.state_dir, &mail_dir).unwrap());
        assert!(!jpath.exists());
        assert!(mail_dir.join("archive/to-old-a-20261229_10").is_dir());
        assert!(mail_dir.join("archive/to-old-b-20261229_11").is_dir());
        assert_eq!(crate::mail::Records::load(&state.state_dir).mailboxes.len(), 0);
        assert_eq!(
            load_roll_store(&state.state_dir).unwrap().roster_proposals[0].status,
            ProposalStatus::Approved
        );

        // --- Test 4: untrusted/tampered journal path traversal rejected cleanly! ---
        let evil_journal = RosterApplyJournal {
            version: 1,
            proposal_id: "rprop_evil".into(),
            moves: vec![RosterDiskMove {
                from_rel: "../escape".into(),
                to_rel: "archive/to-escape-1".into(),
                done: false,
            }],
            all_moves_done: false,
            target_roll_store: store_before,
            target_mailboxes: Vec::new(),
            removed_mailbox_names: Vec::new(),
            dirs_to_ensure: Vec::new(),
            readme_ops: Vec::new(),
        };
        write_journal_atomic(&jpath, &evil_journal).unwrap();
        assert!(reconcile_roster_apply_journal(&state.state_dir, &mail_dir).is_err());
        assert!(!jpath.exists(), "invalid journal removed after preserving .bad");
        assert!(jpath.with_extension("json.bad").exists());

        // --- Test 5: Happy-path end-to-end archive cleanup apply ---
        std::fs::create_dir_all(mail_dir.join("to-old-c")).unwrap();
        push_session(&state, "chat-old-c", &pub_dir, "claude", true, None).await;
        seed_mailbox(&state, "old-c", "chat-old-c", &[], &[("old-c", &pub_dir)], None);
        *state.team_requests.lock().unwrap() = Default::default();
        let (_, q_ok) = handle_mcp_propose_roster_edit(
            &state,
            "s-tm-j",
            &json!({ "ops": [{ "op": "archive_mailbox_cleanup", "slug": "old-c" }] }),
        )
        .await
        .unwrap();
        handle_roster_proposal_decide(
            &state,
            &json!({
                "proposal_id": q_ok["proposal_id"],
                "decision": "approve",
                "expected_digest": q_ok["digest"]
            }),
        )
        .await
        .expect("happy-path archive cleanup must succeed");
        assert!(!mail_dir.join("to-old-c").exists());
        assert!(!jpath.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn roster_proposal_red_team_c1_through_c7_security_and_journal_guards() {
        use crate::features::roster_proposal_adapter::{
            ReadmeOp, RosterApplyJournal, RosterDiskMove, decide_roster_proposal_inner,
            handle_mcp_propose_roster_edit, handle_roster_proposal_decide,
            reconcile_roster_apply_journal, roster_journal_path, write_journal_atomic,
        };
        use feat_roll::roster_proposal::UNIFORM_REFUSAL_MSG;
        use feat_roll::teams::{ConsultantLink, TeamRecord};

        let (root, state) = make_host("roster-c1-c7");
        let pub_dir = root.join("public_work");
        let priv_dir = root.join("private_work");
        let mail_dir = root.join("mail");
        std::fs::create_dir_all(&priv_dir).unwrap();
        std::fs::create_dir_all(mail_dir.join("to-strand-a")).unwrap();
        std::fs::write(mail_dir.join("README.md"), "# Mailboxes\n").unwrap();

        let justice = seed_agent(
            &state,
            "Primary",
            &pub_dir,
            ReportsTo::Owner,
            Some("s-ops-j"),
            Some("s-tm-j"),
        );
        handle_hierarchy_set_primary(&state, &json!({ "agent_id": justice.agent_id }))
            .await
            .unwrap();
        let shared_rev = seed_agent(
            &state,
            "PublicReviewer",
            &pub_dir,
            ReportsTo::Agent { agent_id: justice.agent_id.clone() },
            None,
            None,
        );
        let pub_manager = seed_agent(
            &state,
            "PublicManager",
            &pub_dir,
            ReportsTo::Agent { agent_id: justice.agent_id.clone() },
            None,
            None,
        );
        let priv_worker = seed_agent(
            &state,
            "SecretWorkerX99",
            &priv_dir,
            ReportsTo::Agent { agent_id: pub_manager.agent_id.clone() },
            None,
            None,
        );
        // Seed a Private Team (`proj-priv`) that ALSO has PublicReviewer as an AgentConsultant review gate.
        update_roll_store(&state.state_dir, |s| {
            s.teams.push(TeamRecord {
                team_id: "team_priv_c1".into(),
                project_id: "proj-priv".into(),
                name: "TopSecretPrivateTeam99".into(),
                description: "private team".into(),
                supervisor_agent_id: Some(priv_worker.agent_id.clone()),
                delegate_agent_ids: Vec::new(),
                consultant_links: vec![ConsultantLink::AgentConsultant {
                    link_id: "lnk_priv_rev".into(),
                    target_agent_id: shared_rev.agent_id.clone(),
                    note: "Secret review gate".into(),
                    chip_code: Some("SEC".into()),
                    is_review_gate: true,
                    mounted_gate_ids: Vec::new(),
                    approved_at: "2026-12-28T00:00:00Z".into(),
                    approved_by: "owner".into(),
                }],
                workflow_edges: Vec::new(),
                strict_comms: false,
                allow_review_removal_proposals: false,
                parent_agent_id: None,
                reports_to: BTreeMap::new(),
                created_at: "2026-12-28T00:00:00Z".into(),
                updated_at: "2026-12-28T00:00:00Z".into(),
            });
            Ok(())
        })
        .unwrap();

        push_session(&state, "s-ops-j", &pub_dir, "claude", false, None).await;
        push_session(&state, "s-tm-j", &pub_dir, "claude", false, None).await;

        // --- Retiring public reviewer on a Private Team MUST return UNIFORM_REFUSAL_MSG with ZERO private names! ---
        let c1_priv_err = handle_mcp_propose_roster_edit(
            &state,
            "s-tm-j",
            &json!({ "ops": [{ "op": "retire_agent", "agent_id": shared_rev.agent_id }] }),
        )
        .await
        .expect_err("retiring reviewer of private team must be blocked");
        assert_eq!(c1_priv_err, UNIFORM_REFUSAL_MSG);
        assert!(!c1_priv_err.contains("TopSecretPrivateTeam99"));
        assert!(!c1_priv_err.contains("PublicReviewer"));

        // --- Retiring public reviewer on a PUBLIC protected team returns fixed nameless sentence! ---
        update_roll_store(&state.state_dir, |s| {
            s.teams.clear();
            s.teams.push(TeamRecord {
                team_id: "team_pub_c1".into(),
                project_id: "proj-pub".into(),
                name: "PublicReleaseGateTeam".into(),
                description: "public team".into(),
                supervisor_agent_id: Some(pub_manager.agent_id.clone()),
                delegate_agent_ids: Vec::new(),
                consultant_links: vec![ConsultantLink::AgentConsultant {
                    link_id: "lnk_pub_rev".into(),
                    target_agent_id: shared_rev.agent_id.clone(),
                    note: "Public review gate".into(),
                    chip_code: Some("REL".into()),
                    is_review_gate: true,
                    mounted_gate_ids: Vec::new(),
                    approved_at: "2026-12-28T00:00:00Z".into(),
                    approved_by: "owner".into(),
                }],
                workflow_edges: Vec::new(),
                strict_comms: false,
                allow_review_removal_proposals: false,
                parent_agent_id: None,
                reports_to: BTreeMap::new(),
                created_at: "2026-12-28T00:00:00Z".into(),
                updated_at: "2026-12-28T00:00:00Z".into(),
            });
            Ok(())
        })
        .unwrap();
        let c1_pub_err = handle_mcp_propose_roster_edit(
            &state,
            "s-tm-j",
            &json!({ "ops": [{ "op": "retire_agent", "agent_id": shared_rev.agent_id }] }),
        )
        .await
        .expect_err("protected public review gate must be blocked");
        assert!(
            c1_pub_err.contains("Cannot modify a protected review gate"),
            "unexpected public msg: {c1_pub_err}"
        );
        assert!(!c1_pub_err.contains("PublicReleaseGateTeam"));
        assert!(!c1_pub_err.contains("PublicReviewer"));

        // --- Retiring a public manager whose ONLY active report is a hidden private agent returns UNIFORM_REFUSAL_MSG! ---
        let c5_err = handle_mcp_propose_roster_edit(
            &state,
            "s-tm-j",
            &json!({ "ops": [{ "op": "retire_agent", "agent_id": pub_manager.agent_id }] }),
        )
        .await
        .expect_err("retiring agent with hidden private direct report must be blocked");
        assert_eq!(c5_err, UNIFORM_REFUSAL_MSG);

        // --- Failed undo on mid-move arrival (sender recreated to-strand-a/) MUST KEEP journal, name stranded folder, and block next approve! ---
        push_session(&state, "chat-strand-a", &pub_dir, "claude", true, None).await;
        seed_mailbox(&state, "strand-a", "chat-strand-a", &[], &[("strand-a", &pub_dir)], None);
        {
            let r = state.mail.lock().unwrap();
            for m in &r.mailboxes {
                r.save_mailbox(m);
            }
        }
        *state.team_requests.lock().unwrap() = Default::default();
        let (_, q_strand) = handle_mcp_propose_roster_edit(
            &state,
            "s-tm-j",
            &json!({ "ops": [{ "op": "archive_mailbox_cleanup", "slug": "strand-a" }] }),
        )
        .await
        .unwrap();
        let strand_pid = q_strand["proposal_id"].as_str().unwrap().to_owned();
        let strand_dig = q_strand["digest"].as_str().unwrap().to_owned();
        let mail_dir_hook = mail_dir.clone();
        let c4_hook = move |mv: &RosterDiskMove| {
            // Simulate unread mail arriving in archive AND sender recreating to-strand-a/ so restore fails with EEXIST!
            std::fs::write(
                mail_dir_hook.join(&mv.to_rel).join("sample-peer-late.md"),
                "from: peer\n\nlate\n",
            )
            .unwrap();
            std::fs::create_dir_all(mail_dir_hook.join(&mv.from_rel)).unwrap();
        };
        let c4_err = decide_roster_proposal_inner(
            &state,
            &json!({ "proposal_id": strand_pid, "decision": "approve", "expected_digest": strand_dig }),
            Some(&c4_hook),
        )
        .await
        .expect_err("failed restore must return error naming stranded folder");
        let c4_msg = c4_err.to_string();
        assert!(c4_msg.contains("archive/to-strand-a-"), " error must name stranded folder: {c4_msg}");
        let jpath = roster_journal_path(&state.state_dir);
        assert!(jpath.exists(), "recovery journal MUST be kept on disk when undo fails");

        // Next approve AND decline MUST BOTH be refused while recovery journal exists!
        let c3b_err = handle_roster_proposal_decide(
            &state,
            &json!({ "proposal_id": strand_pid, "decision": "approve", "expected_digest": strand_dig }),
        )
        .await
        .expect_err("approve must be refused while journal exists");
        assert!(
            c3b_err.to_string().contains("still pending recovery"),
            "unexpected error: {c3b_err}"
        );
        let r3_dec_err = handle_roster_proposal_decide(
            &state,
            &json!({ "proposal_id": strand_pid, "decision": "decline", "expected_digest": strand_dig }),
        )
        .await
        .expect_err("decline must be refused while journal exists");
        assert!(
            r3_dec_err.to_string().contains("still pending"),
            "unexpected decline error: {r3_dec_err}"
        );
        std::fs::remove_file(&jpath).unwrap();

        // --- Leftover journal for an ALREADY-APPROVED proposal MUST NOT overwrite newer RollStore edits,
        // and MUST replay mailbox records + dirs_to_ensure + readme_ops! ---
        let mut old_snapshot = load_roll_store(&state.state_dir).unwrap();
        let target_idx = old_snapshot
            .roster_proposals
            .iter()
            .position(|p| p.proposal_id == strand_pid)
            .unwrap();
        old_snapshot.roster_proposals[target_idx].status = ProposalStatus::Approved;
        // Mark proposal Approved on disk AND apply a newer unrelated edit (rename PublicManager -> NewerNameKept).
        update_roll_store(&state.state_dir, |s| {
            s.roster_proposals[target_idx].status = ProposalStatus::Approved;
            let mgr = s.agents.iter_mut().find(|a| a.agent_id == pub_manager.agent_id).unwrap();
            mgr.name = "NewerNameKept".into();
            Ok(())
        })
        .unwrap();
        let c3a_journal = RosterApplyJournal {
            version: 1,
            proposal_id: strand_pid.clone(),
            moves: Vec::new(),
            all_moves_done: true,
            target_roll_store: old_snapshot, // Stale snapshot still says "PublicManager"!
            target_mailboxes: vec![crate::mail::Mailbox {
                name: "fresh-replay-box".into(),
                chat: "s-ops-j".into(),
                aliases: Vec::new(),
                since: crate::now_rfc3339(),
                since_ms: crate::now_ms(),
                alias_since_ms: BTreeMap::new(),
                alias_origin_folder: BTreeMap::from([(
                    "fresh-replay-box".to_owned(),
                    pub_dir.display().to_string(),
                )]),
                paused: false,
                owner_agent_id: Some(justice.agent_id.clone()),
            }],
            removed_mailbox_names: Vec::new(),
            dirs_to_ensure: vec!["to-fresh-replay-box".into()],
            readme_ops: vec![ReadmeOp::Add {
                slug: "fresh-replay-box".into(),
                display: "Fresh Replay Box".into(),
            }],
        };
        write_journal_atomic(&jpath, &c3a_journal).unwrap();
        assert!(reconcile_roster_apply_journal(&state.state_dir, &mail_dir).unwrap());
        assert!(!jpath.exists());
        // RollStore kept the newer edit (NOT rolled back to "PublicManager")!
        let after_store = load_roll_store(&state.state_dir).unwrap();
        let mgr_after = after_store
            .agents
            .iter()
            .find(|a| a.agent_id == pub_manager.agent_id)
            .unwrap();
        assert_eq!(mgr_after.name, "NewerNameKept", "roll-forward must never overwrite already-approved RollStore");
        // Mailbox file, directory, and README.md were replayed cleanly!
        assert!(mail_dir.join("to-fresh-replay-box").is_dir(), "dirs_to_ensure replayed");
        let readme_txt = std::fs::read_to_string(mail_dir.join("README.md")).unwrap();
        assert!(readme_txt.contains("fresh-replay-box"), "readme_ops replayed: {readme_txt}");
        assert!(
            crate::mail::Records::load(&state.state_dir)
                .mailboxes
                .iter()
                .any(|m| m.name == "fresh-replay-box"),
            "mailbox record persisted"
        );

        // --- Recomputed card_view.risk / alters_review_gates mismatch at apply time returns STALE_PROPOSAL! ---
        *state.team_requests.lock().unwrap() = Default::default();
        let (_, q_c6) = handle_mcp_propose_roster_edit(
            &state,
            "s-tm-j",
            &json!({
                "ops": [{
                    "op": "update_agent",
                    "agent_id": pub_manager.agent_id,
                    "role": "Updated Role"
                }]
            }),
        )
        .await
        .unwrap();
        let c6_pid = q_c6["proposal_id"].as_str().unwrap().to_owned();
        let c6_dig = q_c6["digest"].as_str().unwrap().to_owned();
        // Tamper stored card_view.risk.total_ops so Owner-reviewed view disagrees with apply recomputation!
        update_roll_store(&state.state_dir, |s| {
            let p = s.roster_proposals.iter_mut().find(|p| p.proposal_id == c6_pid).unwrap();
            p.card_view.risk.total_ops = 99;
            Ok(())
        })
        .unwrap();
        let c6_err = handle_roster_proposal_decide(
            &state,
            &json!({ "proposal_id": c6_pid, "decision": "approve", "expected_digest": c6_dig }),
        )
        .await
        .expect_err("mismatched recomputed risk summary must return STALE_PROPOSAL");
        assert!(
            c6_err.to_string().contains("review-gate warnings changed")
                || c6_err.to_string().contains("STALE_PROPOSAL"),
            "unexpected error: {c6_err}"
        );

        // --- crew_request (`submit_team_edit_proposal`) enforces result-based review-gate protection
        // even when retiring a strict subordinate of team A who is a review gate on team B! ---
        let sub_gate_agent = seed_agent(
            &state,
            "SubordinateGateRev",
            &pub_dir,
            ReportsTo::Agent { agent_id: pub_manager.agent_id.clone() },
            None,
            None,
        );
        update_roll_store(&state.state_dir, |s| {
            let t = s.teams.iter_mut().find(|t| t.team_id == "team_pub_c1").unwrap();
            t.parent_agent_id = Some(justice.agent_id.clone());
            t.delegate_agent_ids.push(sub_gate_agent.agent_id.clone());
            t.reports_to
                .insert(sub_gate_agent.agent_id.clone(), pub_manager.agent_id.clone());
            s.teams.push(TeamRecord {
                team_id: "team_pub_c1_b".into(),
                project_id: "proj-pub".into(),
                name: "SecondProtectedGateTeam".into(),
                description: "second team gated by subordinate".into(),
                supervisor_agent_id: Some(justice.agent_id.clone()),
                delegate_agent_ids: Vec::new(),
                consultant_links: vec![ConsultantLink::AgentConsultant {
                    link_id: "lnk_pub_rev_b".into(),
                    target_agent_id: sub_gate_agent.agent_id.clone(),
                    note: "Cross-team review gate".into(),
                    chip_code: Some("G2".into()),
                    is_review_gate: true,
                    mounted_gate_ids: Vec::new(),
                    approved_at: "2026-12-28T00:00:00Z".into(),
                    approved_by: "owner".into(),
                }],
                workflow_edges: Vec::new(),
                strict_comms: false,
                allow_review_removal_proposals: false,
                parent_agent_id: None,
                reports_to: BTreeMap::new(),
                created_at: "2026-12-28T00:00:00Z".into(),
                updated_at: "2026-12-28T00:00:00Z".into(),
            });
            Ok(())
        })
        .unwrap();
        let r2_err = crate::features::teams_adapter::submit_team_edit_proposal(
            &state,
            &justice.agent_id,
            "team_pub_c1",
            "try retiring protected reviewer via crew_request",
            vec![feat_roll::teams::TeamEditOp::RetireAgent {
                agent_id: sub_gate_agent.agent_id.clone(),
                reason: "retire reviewer".into(),
            }],
        )
        .expect_err("crew_request retiring protected review gate must be refused");
        assert!(
            r2_err.to_string().contains("Cannot modify a protected review gate"),
            "unexpected error: {r2_err}"
        );
        assert!(!r2_err.to_string().contains("SecondProtectedGateTeam"));

        // --- Already-Approved roll-forward MUST NOT overwrite an existing modified mailbox record! ---
        {
            let recs_before = crate::mail::Records::load(&state.state_dir);
            let mut edited_mb = recs_before
                .mailboxes
                .into_iter()
                .find(|m| m.name == "fresh-replay-box")
                .unwrap();
            edited_mb.aliases.push("owner-added-alias".into());
            crate::mail::Records::load(&state.state_dir).save_mailbox(&edited_mb);
        }
        let r4_journal = RosterApplyJournal {
            version: 1,
            proposal_id: strand_pid.clone(),
            moves: Vec::new(),
            all_moves_done: true,
            target_roll_store: load_roll_store(&state.state_dir).unwrap(),
            target_mailboxes: vec![crate::mail::Mailbox {
                name: "fresh-replay-box".into(),
                chat: "s-ops-j".into(),
                aliases: Vec::new(), // stale empty aliases — must NOT overwrite owner-added-alias!
                since: crate::now_rfc3339(),
                since_ms: crate::now_ms(),
                alias_since_ms: BTreeMap::new(),
                alias_origin_folder: BTreeMap::new(),
                paused: false,
                owner_agent_id: Some(justice.agent_id.clone()),
            }],
            removed_mailbox_names: Vec::new(),
            dirs_to_ensure: Vec::new(),
            readme_ops: Vec::new(),
        };
        write_journal_atomic(&jpath, &r4_journal).unwrap();
        assert!(reconcile_roster_apply_journal(&state.state_dir, &mail_dir).unwrap());
        let mb_after_r4 = crate::mail::Records::load(&state.state_dir)
            .mailboxes
            .into_iter()
            .find(|m| m.name == "fresh-replay-box")
            .unwrap();
        assert!(
            mb_after_r4.aliases.contains(&"owner-added-alias".to_owned()),
            "already-approved roll-forward must not overwrite existing mailbox record"
        );

        // --- update_agent refuses unsupported `model` field instead of showing a phantom diff ---
        *state.team_requests.lock().unwrap() = Default::default();
        let r7_err = handle_mcp_propose_roster_edit(
            &state,
            "s-tm-j",
            &json!({
                "ops": [{
                    "op": "update_agent",
                    "agent_id": pub_manager.agent_id,
                    "model": "claude-opus-4"
                }]
            }),
        )
        .await
        .expect_err("update_agent must refuse unsupported model field");
        assert!(r7_err.contains("does not support changing model"), "unexpected error: {r7_err}");

        // --- Cross-harness same-folder placement is NOT a WIDER FOLDER warning, warnings deduplicate,
        // and proposing broadcasts HostToPage::RosterChanged for live UI refresh ---
        *state.team_requests.lock().unwrap() = Default::default();
        let mut rx = state.to_page.subscribe();
        let same_dir_codex = create_agent_record(
            "Same-Folder Codex Worker".into(),
            Some("Builder".into()),
            "mission".into(),
            String::new(),
            Some(pub_dir.to_string_lossy().into_owned()),
            None,
            Some("codex".into()),
            crate::now_rfc3339(),
        )
        .unwrap();
        let wider_worker = create_agent_record(
            "Root-Folder Worker".into(),
            Some("Builder".into()),
            "mission".into(),
            String::new(),
            Some(root.to_string_lossy().into_owned()),
            None,
            Some("antigravity".into()),
            crate::now_rfc3339(),
        )
        .unwrap();
        update_roll_store(&state.state_dir, |s| {
            s.agents.push(same_dir_codex.clone());
            s.agents.push(wider_worker.clone());
            Ok(())
        })
        .unwrap();
        let (_txt_ux, res_ux) = handle_mcp_propose_roster_edit(
            &state,
            "s-tm-j",
            &json!({
                "summary": "Place cross-harness same-folder worker and check dedup warnings",
                "ops": [
                    {
                        "op": "place_agent",
                        "agent_id": same_dir_codex.agent_id,
                        "new_parent": { "kind": "agent", "agent_id": justice.agent_id }
                    },
                    {
                        "op": "place_agent",
                        "agent_id": wider_worker.agent_id,
                        "new_parent": { "kind": "agent", "agent_id": justice.agent_id }
                    },
                    {
                        "op": "update_agent",
                        "agent_id": wider_worker.agent_id,
                        "role": "Lead Builder"
                    }
                ]
            }),
        )
        .await
        .expect("cross-harness + dedup proposal should succeed");
        let got_roster_changed = std::iter::from_fn(|| rx.try_recv().ok())
            .any(|msg| matches!(msg, wire::HostToPage::RosterChanged));
        assert!(got_roster_changed, "propose_roster_edit must broadcast HostToPage::RosterChanged");
        let store_ux = load_roll_store(&state.state_dir).unwrap();
        let ux_pid = res_ux["proposal_id"].as_str().unwrap();
        let ux_prop = store_ux
            .roster_proposals
            .iter()
            .find(|p| p.proposal_id == ux_pid)
            .unwrap();
        let codex_row = ux_prop
            .card_view
            .rows
            .iter()
            .find(|r| r.target_label == "Same-Folder Codex Worker")
            .unwrap();
        assert!(
            codex_row.badges.is_empty(),
            "cross-harness same-folder placement must NOT get WIDER FOLDER badge: {:?}",
            codex_row.badges
        );
        assert_eq!(codex_row.group, "place");
        assert!(codex_row.collapsible);
        assert_eq!(
            ux_prop.card_view.warnings.len(),
            1,
            "duplicate wider-folder warnings for the same agent must be deduplicated: {:?}",
            ux_prop.card_view.warnings
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
