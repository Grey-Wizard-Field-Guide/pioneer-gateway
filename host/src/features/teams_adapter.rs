//! Host-coordinated adapter for `agent-teams-preview`.
//!
//! Enforces fail-closed feature gating, global lock ordering (`mail_lock -> HostState.mail ->
//! FEATURE_STORE_LOCK`), atomic `teams_spin_up` batch validation, server-side Privacy Mode
//! omission, acyclic reporting validation, digest-pinned `propose_team_edit` approval,
//! independent-reviewer/gate protection, and rollback-safe unstarted-agent mailboxes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use feat_roll::teams::{
    BlueprintEdgeSpec, BlueprintRoleSpec, ConsultantLink, GateKind, MAX_CANVAS_STAGE_CHARS,
    MAX_EDGE_LABEL_CHARS, MAX_LINK_NOTE_CHARS, MAX_OWNS_SUMMARY_CHARS, MAX_SPIN_UP_BATCH,
    MAX_TEAM_DESC_CHARS, MAX_TEAM_NAME_CHARS, ProposalStatus, TeamBlueprint, TeamEditOp,
    TeamEditProposal, TeamRecord, WorkflowEdge, WorkflowEdgeKind, builtin_blueprints,
    compute_proposal_digest, mint_blueprint_id, mint_edge_id, mint_link_id, mint_proposal_id,
    mint_team_id, normalize_chip_code, sanitize_single_line_data, validate_acyclic_reporting,
    validate_team_edit_proposal,
};
use feat_roll::{
    AgentRecord, AgentStatus, MAX_NAME_CHARS, MAX_ROLE_CHARS, RollStore, compute_instruction_hashes,
    create_agent_record, mint_agent_id, validate_agent_fields,
};
use feature_slots::{FeatureError, FeatureRpcRequest, FeatureRpcResponse};
use serde::Deserialize;
use serde_json::{Value, json};
use wire::SessionState;

use crate::features::roll_adapter::{load_roll_store, update_roll_store};
use crate::mail;
use crate::server::HostState;

/// Entry point for `/api/features/agent-teams-preview/{method}` (already gated by `require_flag`).
pub async fn dispatch(
    state: &Arc<HostState>,
    req: &FeatureRpcRequest,
) -> Result<FeatureRpcResponse, FeatureError> {
    let data = match req.method.as_str() {
        "hierarchy_snapshot" => {
            crate::features::hierarchy_adapter::handle_hierarchy_snapshot(state, &req.params).await?
        }
        "hierarchy_set_primary" => {
            crate::features::hierarchy_adapter::handle_hierarchy_set_primary(state, &req.params).await?
        }
        "hierarchy_reparent" => {
            crate::features::hierarchy_adapter::handle_hierarchy_reparent(state, &req.params).await?
        }
        "hierarchy_team_mgmt_open" => {
            crate::features::hierarchy_adapter::handle_hierarchy_team_mgmt_open(state, &req.params).await?
        }
        "hierarchy_team_mgmt_roll" => {
            crate::features::hierarchy_adapter::handle_hierarchy_team_mgmt_roll(state, &req.params).await?
        }
        "hierarchy_manual_apply" => {
            crate::features::hierarchy_adapter::handle_hierarchy_manual_apply(state, &req.params).await?
        }
        "hierarchy_proposal_decide" => {
            crate::features::hierarchy_adapter::handle_hierarchy_proposal_decide(state, &req.params).await?
        }
        "roster_proposal_decide" => {
            crate::features::roster_proposal_adapter::handle_roster_proposal_decide(state, &req.params).await?
        }
        "canvas_snapshot" | "teams_list" => handle_canvas_snapshot(state, &req.params).await?,
        "teams_spin_up" => handle_teams_spin_up(state, &req.params).await?,
        "teams_update" => handle_teams_update(state, &req.params).await?,
        "teams_reparent" => handle_teams_reparent(state, &req.params).await?,
        "teams_workflow_save" => handle_teams_workflow_save(state, &req.params).await?,
        "teams_delete" => handle_teams_delete(state, &req.params).await?,
        "teams_blueprint_save" => handle_teams_blueprint_save(state, &req.params).await?,
        "teams_blueprint_delete" => handle_teams_blueprint_delete(state, &req.params).await?,
        "teams_proposal_decide" => handle_teams_proposal_decide(state, &req.params).await?,
        "teams_held_mail_list" => {
            let priv_on = privacy_mode_active(state, &req.params);
            let held = crate::features::teams_comms::list_held_team_mail(state, priv_on);
            json!({ "held": held })
        }
        "teams_held_mail_decide" => {
            let held_id = req.params["held_id"].as_str().unwrap_or("").trim();
            let decision = req.params["decision"].as_str().unwrap_or("").trim();
            crate::features::teams_comms::decide_held_team_mail(state, held_id, decision).await?
        }
        "teams_proposal_reset_pause" => {
            let agent_id = req.params["agent_id"].as_str().unwrap_or("").trim();
            if agent_id.is_empty() {
                return Err(FeatureError::InvalidInput {
                    message: "agent_id is required".into(),
                });
            }
            state.team_requests.lock().unwrap().reset_agent_pause(agent_id);
            json!({ "reset": true, "agent_id": agent_id })
        }
        other => {
            return Err(FeatureError::UnknownMethod {
                flag: req.flag.clone(),
                method: other.to_owned(),
            });
        }
    };
    if !matches!(
        req.method.as_str(),
        "hierarchy_snapshot" | "canvas_snapshot" | "teams_list" | "teams_held_mail_list"
    ) {
        state.roster_changed();
    }
    Ok(FeatureRpcResponse {
        result: data,
        intents: Vec::new(),
    })
}

/// Return the set of project IDs marked Private in workspace state.
pub(crate) fn private_project_ids(state: &HostState) -> BTreeSet<String> {
    state
        .workspace
        .lock()
        .unwrap()
        .store
        .projects
        .iter()
        .filter(|p| p.private)
        .map(|p| p.id.clone())
        .collect()
}

/// Check whether Privacy Mode is active for the caller's window.
/// If `window` identifies a known window, returns its exact `safe_share` state (never poisoned by
/// stale/closed historical windows in `workspace.json`). If omitted or unknown, checks only
/// currently connected live windows (`open_windows`).
fn privacy_mode_active(state: &HostState, params: &Value) -> bool {
    if let Some(win) = params["window"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        let w = state.workspace.lock().unwrap();
        if w.store.windows.contains_key(win) {
            return w.store.safe_share_on(win);
        }
    }
    state.any_live_window_safe_share()
}

fn canonical_folder_str(raw: &str) -> String {
    let p = crate::sandbox::resolve_path_strict(Path::new(raw));
    p.to_string_lossy().into_owned()
}

fn verify_folder_in_project(
    state: &HostState,
    project_id: &str,
    raw_folder: &str,
) -> Result<String, FeatureError> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/"));
    let resolved = crate::sandbox::resolve_path_strict(Path::new(raw_folder));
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
    let proj_folders: Vec<std::path::PathBuf> = {
        let w = state.workspace.lock().unwrap();
        let Some(p) = w.store.projects.iter().find(|p| p.id == project_id) else {
            return Err(FeatureError::NotFound {
                message: format!("project '{project_id}' not found"),
            });
        };
        p.folders
            .iter()
            .map(|f| crate::sandbox::resolve_path_strict(Path::new(f)))
            .collect()
    };
    if proj_folders.is_empty() {
        return Err(FeatureError::Denied {
            message: "working_folder cannot be set on a project with no configured folders".into(),
        });
    }
    if !proj_folders.iter().any(|pf| resolved.starts_with(pf)) {
        return Err(FeatureError::Denied {
            message: "working_folder must resolve inside the team's existing project folders".into(),
        });
    }
    Ok(resolved.to_string_lossy().into_owned())
}

fn verify_harness_installed(state: &HostState, harness: &str) -> Result<(), FeatureError> {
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
    Ok(())
}

fn verify_parent_agent(
    state: &HostState,
    store: &RollStore,
    target_project_id: &str,
    parent_agent_id: &str,
) -> Result<(), FeatureError> {
    let Some(parent) = store.agents.iter().find(|a| a.agent_id == parent_agent_id) else {
        return Err(FeatureError::NotFound {
            message: format!("parent agent '{parent_agent_id}' not found"),
        });
    };
    if parent.status == AgentStatus::Retired {
        return Err(FeatureError::Conflict {
            code: Some("PARENT_AGENT_RETIRED".into()),
            message: format!("parent agent '{}' is retired and cannot supervise a team", parent.name),
        });
    }
    let priv_ids = private_project_ids(state);
    let target_is_priv = priv_ids.contains(target_project_id);
    let parent_proj = parent
        .team_id
        .as_deref()
        .and_then(|tid| store.teams.iter().find(|t| t.team_id == tid))
        .map(|t| t.project_id.as_str());
    let parent_is_priv = parent_proj.is_some_and(|pid| priv_ids.contains(pid));
    if (target_is_priv || parent_is_priv) && parent_proj != Some(target_project_id) {
        return Err(FeatureError::Denied {
            message: "parent_agent_id cannot cross a Private Project boundary".into(),
        });
    }
    Ok(())
}

fn dir_has_orphan_mail_files(mail_root: &Path, slug: &str) -> bool {
    let dir = mail_root.join(format!("to-{slug}"));
    let Ok(meta) = std::fs::symlink_metadata(&dir) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        // Fail closed: never follow or adopt a symlinked mailbox directory.
        return true;
    }
    if !meta.is_dir() {
        return true;
    }
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return false;
    };
    rd.flatten().any(|e| {
        e.file_type()
            .map(|ft| ft.is_file() || ft.is_symlink())
            .unwrap_or(false)
    })
}

fn agent_instructions_stale(a: &AgentRecord) -> bool {
    let (rh, mh, uh) = compute_instruction_hashes(
        a.role.as_deref(),
        &a.core_mission,
        &a.additional_instructions,
    );
    rh != a.last_rolled_role_hash || mh != a.last_rolled_mission_hash || uh != a.last_rolled_rules_hash
}

async fn handle_canvas_snapshot(state: &Arc<HostState>, params: &Value) -> Result<Value, FeatureError> {
    let store = load_roll_store(&state.state_dir)?;
    let priv_ids = private_project_ids(state);
    let priv_on = privacy_mode_active(state, params);

    let projects: Vec<Value> = {
        let w = state.workspace.lock().unwrap();
        w.store
            .projects
            .iter()
            .filter(|p| !(priv_on && p.private))
            .map(|p| {
                json!({
                    "id": p.id,
                    "name": p.name,
                    "private": p.private,
                    "folders": p.folders,
                })
            })
            .collect()
    };

    let hidden_team_ids: BTreeSet<String> = if priv_on {
        store
            .teams
            .iter()
            .filter(|t| priv_ids.contains(&t.project_id))
            .map(|t| t.team_id.clone())
            .collect()
    } else {
        BTreeSet::new()
    };

    let teams: Vec<TeamRecord> = store
        .teams
        .iter()
        .filter(|t| !hidden_team_ids.contains(&t.team_id))
        .cloned()
        .collect();

    let hidden_agent_ids: BTreeSet<String> = if priv_on {
        store
            .agents
            .iter()
            .filter(|a| a.team_id.as_deref().is_some_and(|tid| hidden_team_ids.contains(tid)))
            .map(|a| a.agent_id.clone())
            .collect()
    } else {
        BTreeSet::new()
    };

    // Build live session status + pending mail counts for LOD 3 live ops tiles.
    let sessions_snap = state.sessions.read().await.clone();
    let mail_waiting: BTreeMap<String, usize> = {
        let r = state.mail.lock().unwrap();
        let mut counts = BTreeMap::new();
        for m in &r.mailboxes {
            let prefix = format!("{}/", m.name);
            let n = r
                .ledger
                .iter()
                .filter(|(k, rec)| {
                    (k.starts_with(&prefix) || (!m.chat.is_empty() && rec.chat == m.chat))
                        && matches!(rec.state.as_str(), "waiting" | "queued" | "held")
                })
                .count();
            counts.insert(m.name.clone(), n);
        }
        counts
    };

    let agents_json: Vec<Value> = store
        .agents
        .iter()
        .filter(|a| !hidden_agent_ids.contains(&a.agent_id))
        .map(|a| {
            let sess = a
                .active_session_id
                .as_deref()
                .and_then(|sid| sessions_snap.iter().find(|s| s.session_id.0.as_ref() == sid));
            let live_state = match sess {
                Some(s) if s.state == SessionState::Working => "working",
                Some(s) if s.archived_at.is_none() => "idle",
                _ => "shut_down",
            };
            let unread = a
                .mailbox
                .as_deref()
                .and_then(|mb| mail_waiting.get(mb).copied())
                .unwrap_or(0);
            json!({
                "agent": a,
                "live_state": live_state,
                "unread_mail": unread,
                "instructions_stale": agent_instructions_stale(a),
            })
        })
        .collect();

    let proposals: Vec<TeamEditProposal> = store
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Pending && !hidden_team_ids.contains(&p.target_team_id))
        .cloned()
        .collect();

    let mut blueprints = builtin_blueprints();
    if !priv_on {
        blueprints.extend(store.blueprints.iter().cloned());
    }

    let enabled_harnesses: Vec<String> = state
        .registry
        .specs
        .iter()
        .map(|s| s.entry.id.0.clone())
        .collect();

    let held_team_mail = crate::features::teams_comms::list_held_team_mail(state, priv_on);

    Ok(json!({
        "privacy_mode_active": priv_on,
        "projects": projects,
        "teams": teams,
        "agents": agents_json,
        "proposals": proposals,
        "held_team_mail": held_team_mail,
        "blueprints": blueprints,
        "enabled_harnesses": enabled_harnesses,
    }))
}

#[derive(Debug, Deserialize)]
struct SpinUpMemberInput {
    #[serde(default)]
    slot_id: Option<String>,
    #[serde(default)]
    existing_agent_id: Option<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    core_mission: String,
    #[serde(default)]
    standing_rules: String,
    #[serde(default)]
    owns_summary: String,
    #[serde(default)]
    consult_me_for: String,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    mailbox: Option<String>,
    #[serde(default)]
    folder: Option<String>,
    #[serde(default)]
    canvas_stage: Option<String>,
    #[serde(default)]
    is_supervisor: bool,
    #[serde(default)]
    is_independent_reviewer: bool,
    #[serde(default)]
    reports_to_slot: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SpinUpEdgeInput {
    from_slot: String,
    to_slot: String,
    kind: WorkflowEdgeKind,
    #[serde(default)]
    label: String,
    #[serde(default)]
    gate_kind: Option<GateKind>,
}

#[derive(Debug, Deserialize)]
struct SpinUpRequest {
    project_id: String,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_true_bool")]
    strict_comms: bool,
    #[serde(default)]
    parent_agent_id: Option<String>,
    #[serde(default)]
    members: Vec<SpinUpMemberInput>,
    #[serde(default)]
    edges: Vec<SpinUpEdgeInput>,
}

fn default_true_bool() -> bool {
    true
}

async fn handle_teams_spin_up(state: &Arc<HostState>, params: &Value) -> Result<Value, FeatureError> {
    let req: SpinUpRequest = serde_json::from_value(params.clone()).map_err(|e| {
        FeatureError::InvalidInput {
            message: format!("invalid teams_spin_up payload: {e}"),
        }
    })?;

    let clean_team_name = sanitize_single_line_data(&req.name, MAX_TEAM_NAME_CHARS);
    if clean_team_name.is_empty() {
        return Err(FeatureError::InvalidInput {
            message: "team name is required".into(),
        });
    }
    if req.description.chars().count() > MAX_TEAM_DESC_CHARS {
        return Err(FeatureError::InvalidInput {
            message: format!("team description exceeds {MAX_TEAM_DESC_CHARS} chars"),
        });
    }
    if req.members.len() > MAX_SPIN_UP_BATCH {
        return Err(FeatureError::InvalidInput {
            message: format!("teams_spin_up supports at most {MAX_SPIN_UP_BATCH} agents per call"),
        });
    }

    // Verify project exists and grab default folder.
    let default_project_folder: Option<String> = {
        let w = state.workspace.lock().unwrap();
        let Some(p) = w.store.projects.iter().find(|p| p.id == req.project_id) else {
            return Err(FeatureError::NotFound {
                message: format!("project '{}' not found", req.project_id),
            });
        };
        p.folders.first().map(|f| canonical_folder_str(f))
    };

    // Pre-validate every member before touching any lock or disk.
    let mut seen_names: BTreeSet<String> = BTreeSet::new();
    let mut seen_mailboxes: BTreeSet<String> = BTreeSet::new();
    for m in &req.members {
        if m.existing_agent_id.is_none() {
            let nm = sanitize_single_line_data(&m.name, MAX_NAME_CHARS);
            if nm.is_empty() {
                return Err(FeatureError::InvalidInput {
                    message: "each new agent must have a non-empty name".into(),
                });
            }
            if !seen_names.insert(nm.to_ascii_lowercase()) {
                return Err(FeatureError::Conflict {
                    code: Some("DUPLICATE_AGENT_NAME".into()),
                    message: format!("duplicate agent name '{nm}' in batch"),
                });
            }
            validate_agent_fields(&nm, Some(&m.role), &m.core_mission, &m.standing_rules)?;
            if m.owns_summary.chars().count() > MAX_OWNS_SUMMARY_CHARS
                || m.consult_me_for.chars().count() > MAX_OWNS_SUMMARY_CHARS
            {
                return Err(FeatureError::InvalidInput {
                    message: "agent summary exceeds 160 chars".into(),
                });
            }
            if let Some(ref st) = m.canvas_stage {
                if st.chars().count() > MAX_CANVAS_STAGE_CHARS {
                    return Err(FeatureError::InvalidInput {
                        message: format!("canvas_stage exceeds {MAX_CANVAS_STAGE_CHARS} chars"),
                    });
                }
            }
            if let Some(ref mb_raw) = m.mailbox {
                let mb = mb_raw.trim();
                if !mb.is_empty() {
                    if !wire::mail::valid_name(mb) {
                        return Err(FeatureError::InvalidInput {
                            message: format!("invalid mailbox slug '{mb}'"),
                        });
                    }
                    if !seen_mailboxes.insert(mb.to_owned()) {
                        return Err(FeatureError::Conflict {
                            code: Some("MAILBOX_TAKEN".into()),
                            message: format!("duplicate mailbox '{mb}' in batch"),
                        });
                    }
                }
            }
            if let Some(ref f) = m.folder {
                if !f.trim().is_empty() {
                    verify_folder_in_project(state, &req.project_id, f)?;
                }
            }
        }
    }
    if seen_mailboxes.len() > MAX_SPIN_UP_BATCH {
        return Err(FeatureError::InvalidInput {
            message: format!("teams_spin_up supports at most {MAX_SPIN_UP_BATCH} mailboxes per call"),
        });
    }

    let now = crate::now_rfc3339();
    let team_id = mint_team_id();
    let mut created_mailboxes: Vec<(String, String)> = Vec::new();

    // Global lock order: mail_lock -> HostState.mail -> FEATURE_STORE_LOCK.
    let (team_out, new_agents_out) = {
        let _mail_gate = state.mail_lock.lock().await;
        let mail_r = state.mail.lock().unwrap();
        let mail_root = state.mail_folder_rw().map(Path::to_path_buf);

        for mb in &seen_mailboxes {
            if mail_r.holder(mb).is_some() {
                return Err(FeatureError::Conflict {
                    code: Some("MAILBOX_TAKEN".into()),
                    message: format!("mailbox '{mb}' is already in use"),
                });
            }
            if let Some(ref root) = mail_root {
                if dir_has_orphan_mail_files(root, mb) {
                    return Err(FeatureError::Conflict {
                        code: Some("ORPHAN_MAILBOX_FILES".into()),
                        message: format!("mailbox folder to-{mb}/ already contains orphan files on disk"),
                    });
                }
            }
        }

        update_roll_store(&state.state_dir, |store| {
            // Validate parent_agent_id existence, active status, and Private Project boundary.
            if let Some(ref pa) = req.parent_agent_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                verify_parent_agent(state, store, &req.project_id, pa)?;
            }
            for m in &req.members {
                if m.existing_agent_id.is_none() {
                    if let Some(ref h) = m.harness.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        verify_harness_installed(state, h)?;
                    }
                }
            }
            // Unique team name per project.
            if store.teams.iter().any(|t| {
                t.project_id == req.project_id
                    && t.name.eq_ignore_ascii_case(&clean_team_name)
            }) {
                return Err(FeatureError::Conflict {
                    code: Some("TEAM_NAME_TAKEN".into()),
                    message: format!("a team named '{clean_team_name}' already exists in this project"),
                });
            }

            // Validate mailbox & display-name uniqueness against existing RollStore agents.
            for mb in &seen_mailboxes {
                if store.agents.iter().any(|a| a.mailbox.as_deref() == Some(mb.as_str())) {
                    return Err(FeatureError::Conflict {
                        code: Some("MAILBOX_TAKEN".into()),
                        message: format!("mailbox '{mb}' is already assigned to another agent"),
                    });
                }
            }
            let mut batch_names: BTreeSet<String> = BTreeSet::new();
            for m in &req.members {
                if m.existing_agent_id.is_none() {
                    let clean_nm = sanitize_single_line_data(&m.name, MAX_NAME_CHARS);
                    let key_nm = clean_nm.to_ascii_lowercase();
                    if !batch_names.insert(key_nm) {
                        return Err(FeatureError::Conflict {
                            code: Some("DUPLICATE_AGENT_NAME".into()),
                            message: format!("duplicate agent name '{clean_nm}' in batch"),
                        });
                    }
                    if store.agents.iter().any(|a| {
                        a.status != AgentStatus::Retired && a.name.eq_ignore_ascii_case(&clean_nm)
                    }) {
                        return Err(FeatureError::Conflict {
                            code: Some("AGENT_NAME_TAKEN".into()),
                            message: format!("an active agent named '{clean_nm}' already exists"),
                        });
                    }
                }
            }

            let mut slot_to_agent_id: BTreeMap<String, String> = BTreeMap::new();
            let mut created_agents: Vec<AgentRecord> = Vec::new();
            let mut supervisor_agent_id: Option<String> = None;
            let mut delegate_agent_ids: Vec<String> = Vec::new();

            for (idx, m) in req.members.iter().enumerate() {
                let slot_key = m
                    .slot_id
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("slot-{idx}"));

                let aid = if let Some(ref existing_id) = m.existing_agent_id {
                    let Some(existing) = store.agents.iter_mut().find(|a| a.agent_id == *existing_id) else {
                        return Err(FeatureError::NotFound {
                            message: format!("existing agent '{existing_id}' not found"),
                        });
                    };
                    if let Some(ref other_tid) = existing.team_id {
                        if other_tid != &team_id {
                            return Err(FeatureError::Conflict {
                                code: Some("AGENT_IN_OTHER_TEAM".into()),
                                message: format!("agent '{}' already belongs to another team", existing.name),
                            });
                        }
                    }
                    existing.team_id = Some(team_id.clone());
                    if m.is_supervisor {
                        existing.is_supervisor = true;
                    }
                    if m.is_independent_reviewer {
                        existing.is_independent_reviewer = true;
                    }
                    if let Some(ref st) = m.canvas_stage {
                        existing.canvas_stage = Some(sanitize_single_line_data(st, MAX_CANVAS_STAGE_CHARS));
                    }
                    existing.updated_at = now.clone();
                    existing.agent_id.clone()
                } else {
                    let nm = sanitize_single_line_data(&m.name, MAX_NAME_CHARS);
                    let mb = m
                        .mailbox
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let folder = match m.folder.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        Some(f) => Some(canonical_folder_str(f)),
                        None => default_project_folder.clone(),
                    };
                    let mut rec = create_agent_record(
                        nm.clone(),
                        Some(sanitize_single_line_data(&m.role, MAX_ROLE_CHARS))
                            .filter(|s| !s.is_empty()),
                        m.core_mission.clone(),
                        m.standing_rules.clone(),
                        folder,
                        mb.clone(),
                        m.harness
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned),
                        now.clone(),
                    )?;
                    rec.is_supervisor = m.is_supervisor;
                    rec.is_independent_reviewer = m.is_independent_reviewer;
                    rec.team_id = Some(team_id.clone());
                    rec.owns_summary = sanitize_single_line_data(&m.owns_summary, MAX_OWNS_SUMMARY_CHARS);
                    rec.consult_me_for = sanitize_single_line_data(&m.consult_me_for, MAX_OWNS_SUMMARY_CHARS);
                    rec.canvas_stage = m
                        .canvas_stage
                        .as_deref()
                        .map(|s| sanitize_single_line_data(s, MAX_CANVAS_STAGE_CHARS))
                        .filter(|s| !s.is_empty());
                    let id = rec.agent_id.clone();
                    if let Some(slug) = mb {
                        created_mailboxes.push((slug, nm));
                    }
                    created_agents.push(rec.clone());
                    store.agents.push(rec);
                    id
                };

                slot_to_agent_id.insert(slot_key, aid.clone());
                if m.is_supervisor && supervisor_agent_id.is_none() {
                    supervisor_agent_id = Some(aid);
                } else {
                    delegate_agent_ids.push(aid);
                }
            }

            let mut reports_to: BTreeMap<String, String> = BTreeMap::new();
            for (idx, m) in req.members.iter().enumerate() {
                if let Some(ref mgr_slot) = m.reports_to_slot {
                    let slot_key = m
                        .slot_id
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("slot-{idx}"));
                    if let (Some(sub_id), Some(mgr_id)) =
                        (slot_to_agent_id.get(&slot_key), slot_to_agent_id.get(mgr_slot))
                    {
                        if sub_id != mgr_id {
                            reports_to.insert(sub_id.clone(), mgr_id.clone());
                        }
                    }
                }
            }

            let mut workflow_edges: Vec<WorkflowEdge> = Vec::new();
            for e in &req.edges {
                let from_id = slot_to_agent_id
                    .get(&e.from_slot)
                    .cloned()
                    .unwrap_or_else(|| e.from_slot.clone());
                let to_id = slot_to_agent_id
                    .get(&e.to_slot)
                    .cloned()
                    .unwrap_or_else(|| e.to_slot.clone());
                if e.kind == WorkflowEdgeKind::CrossTeamHandoff {
                    return Err(FeatureError::Denied {
                        message: "CrossTeamHandoff requires an existing owner-approved TeamConsultant link".into(),
                    });
                }
                workflow_edges.push(WorkflowEdge {
                    edge_id: mint_edge_id(),
                    from_node_id: from_id,
                    to_node_id: to_id,
                    kind: e.kind,
                    label: sanitize_single_line_data(&e.label, MAX_EDGE_LABEL_CHARS),
                    gate_kind: e.gate_kind,
                    agent_proposed: false,
                });
            }

            let team = TeamRecord {
                team_id: team_id.clone(),
                project_id: req.project_id.clone(),
                name: clean_team_name.clone(),
                description: req.description.trim().to_owned(),
                supervisor_agent_id,
                delegate_agent_ids,
                consultant_links: Vec::new(),
                workflow_edges,
                strict_comms: req.strict_comms,
                parent_agent_id: req.parent_agent_id.clone(),
                reports_to,
                allow_review_removal_proposals: false,
                created_at: now.clone(),
                updated_at: now.clone(),
            };
            store.teams.push(team.clone());
            validate_acyclic_reporting(&store.teams)?;
            Ok((team, created_agents))
        })?
    };

    // Provision durable mailbox directories + README entries cleanly WITHOUT inserting empty-chat
    // rows into HostState.mail.mailboxes (preserves 0.1.1/0.1.2 mailserve rollback safety).
    if !created_mailboxes.is_empty() {
        if let Some(f) = state.mail_folder_rw() {
            for (slug, display_name) in &created_mailboxes {
                let _ = std::fs::create_dir_all(f.join(format!("to-{slug}")));
                mail::readme_add(f, slug, display_name);
            }
        }
    }

    Ok(json!({
        "team": team_out,
        "created_agents": new_agents_out,
    }))
}

async fn handle_teams_update(state: &Arc<HostState>, params: &Value) -> Result<Value, FeatureError> {
    let team_id = params["team_id"]
        .as_str()
        .ok_or_else(|| FeatureError::InvalidInput { message: "team_id is required".into() })?;
    let now = crate::now_rfc3339();

    let updated = update_roll_store(&state.state_dir, |store| {
        let idx = store
            .teams
            .iter()
            .position(|t| t.team_id == team_id)
            .ok_or_else(|| FeatureError::NotFound {
                message: format!("team '{team_id}' not found"),
            })?;

        if let Some(n) = params["name"].as_str() {
            let clean = sanitize_single_line_data(n, MAX_TEAM_NAME_CHARS);
            if clean.is_empty() {
                return Err(FeatureError::InvalidInput { message: "team name cannot be empty".into() });
            }
            let proj = store.teams[idx].project_id.clone();
            if store.teams.iter().enumerate().any(|(i, t)| i != idx && t.project_id == proj && t.name.eq_ignore_ascii_case(&clean)) {
                return Err(FeatureError::Conflict {
                    code: Some("TEAM_NAME_TAKEN".into()),
                    message: format!("a team named '{clean}' already exists in this project"),
                });
            }
            store.teams[idx].name = clean;
        }
        if let Some(d) = params["description"].as_str() {
            if d.chars().count() > MAX_TEAM_DESC_CHARS {
                return Err(FeatureError::InvalidInput {
                    message: format!("team description exceeds {MAX_TEAM_DESC_CHARS} chars"),
                });
            }
            store.teams[idx].description = d.trim().to_owned();
        }
        if let Some(sc) = params["strict_comms"].as_bool() {
            store.teams[idx].strict_comms = sc;
        }
        if let Some(allow_rev) = params["allow_review_removal_proposals"].as_bool() {
            store.teams[idx].allow_review_removal_proposals = allow_rev;
        }
        if let Some(sup_val) = params.get("supervisor_agent_id") {
            if sup_val.is_null() {
                store.teams[idx].supervisor_agent_id = None;
            } else if let Some(sid) = sup_val.as_str() {
                store.teams[idx].supervisor_agent_id = Some(sid.to_owned());
                store.teams[idx].delegate_agent_ids.retain(|id| id != sid);
                if let Some(a) = store.agents.iter_mut().find(|a| a.agent_id == sid) {
                    a.is_supervisor = true;
                    a.team_id = Some(team_id.to_owned());
                }
            }
        }
        if let Some(add_link) = params.get("add_consultant").and_then(Value::as_object) {
            let kind = add_link.get("kind").and_then(Value::as_str).unwrap_or("agent");
            let target_id = add_link
                .get("target_id")
                .and_then(Value::as_str)
                .ok_or_else(|| FeatureError::InvalidInput { message: "add_consultant.target_id required".into() })?;
            let note = sanitize_single_line_data(
                add_link.get("note").and_then(Value::as_str).unwrap_or(""),
                MAX_LINK_NOTE_CHARS,
            );
            let chip_code = match add_link.get("chip_code").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                Some(raw) => Some(normalize_chip_code(raw)?),
                None => None,
            };
            let is_review_gate = add_link.get("is_review_gate").and_then(Value::as_bool).unwrap_or(false);
            let mounted_gate_ids: Vec<String> = add_link
                .get("mounted_gate_ids")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default();
            let link = if kind == "team" {
                ConsultantLink::TeamConsultant {
                    link_id: mint_link_id(),
                    target_team_id: target_id.to_owned(),
                    note,
                    chip_code,
                    is_review_gate,
                    mounted_gate_ids,
                    approved_at: now.clone(),
                    approved_by: "owner".to_owned(),
                }
            } else {
                ConsultantLink::AgentConsultant {
                    link_id: mint_link_id(),
                    target_agent_id: target_id.to_owned(),
                    note,
                    chip_code,
                    is_review_gate,
                    mounted_gate_ids,
                    approved_at: now.clone(),
                    approved_by: "owner".to_owned(),
                }
            };
            store.teams[idx].consultant_links.push(link);
        }
        if let Some(rm_link_id) = params["remove_consultant_link_id"].as_str() {
            store.teams[idx].consultant_links.retain(|l| l.link_id() != rm_link_id);
        }
        store.teams[idx].updated_at = now.clone();
        validate_acyclic_reporting(&store.teams)?;
        Ok(store.teams[idx].clone())
    })?;

    Ok(json!({ "team": updated }))
}

async fn handle_teams_reparent(state: &Arc<HostState>, params: &Value) -> Result<Value, FeatureError> {
    if params["confirmed"].as_bool() != Some(true) {
        return Err(FeatureError::Denied {
            message: "explicit owner confirmation (`confirmed: true`) is required for every re-parent".into(),
        });
    }
    let team_id = params["team_id"]
        .as_str()
        .ok_or_else(|| FeatureError::InvalidInput { message: "team_id is required".into() })?;
    let now = crate::now_rfc3339();

    let updated = update_roll_store(&state.state_dir, |store| {
        let idx = store
            .teams
            .iter()
            .position(|t| t.team_id == team_id)
            .ok_or_else(|| FeatureError::NotFound {
                message: format!("team '{team_id}' not found"),
            })?;
        let team_proj_id = store.teams[idx].project_id.clone();

        if let Some(agent_id) = params["agent_id"].as_str() {
            let member_ok = store
                .agents
                .iter()
                .any(|a| a.agent_id == agent_id && a.team_id.as_deref() == Some(team_id));
            if !member_ok {
                return Err(FeatureError::Denied {
                    message: format!("agent '{agent_id}' does not belong to team '{team_id}'"),
                });
            }
            if let Some(mgr) = params["reports_to"].as_str().filter(|s| !s.is_empty()) {
                if mgr == agent_id {
                    return Err(FeatureError::InvalidInput {
                        message: "an agent cannot report to itself".into(),
                    });
                }
                let mgr_ok = store
                    .agents
                    .iter()
                    .any(|a| a.agent_id == mgr && a.team_id.as_deref() == Some(team_id));
                if !mgr_ok {
                    return Err(FeatureError::Denied {
                        message: format!("manager '{mgr}' does not belong to team '{team_id}'"),
                    });
                }
                store.teams[idx].reports_to.insert(agent_id.to_owned(), mgr.to_owned());
            } else {
                store.teams[idx].reports_to.remove(agent_id);
            }
        } else if let Some(pa) = params.get("parent_agent_id") {
            let next_pa = pa
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if let Some(ref pid) = next_pa {
                verify_parent_agent(state, store, &team_proj_id, pid)?;
            }
            store.teams[idx].parent_agent_id = next_pa;
        } else {
            return Err(FeatureError::InvalidInput {
                message: "specify either parent_agent_id (team re-parent) or agent_id + reports_to".into(),
            });
        }
        store.teams[idx].updated_at = now.clone();
        validate_acyclic_reporting(&store.teams)?;
        Ok(store.teams[idx].clone())
    })?;

    Ok(json!({ "team": updated }))
}

async fn handle_teams_workflow_save(state: &Arc<HostState>, params: &Value) -> Result<Value, FeatureError> {
    let team_id = params["team_id"]
        .as_str()
        .ok_or_else(|| FeatureError::InvalidInput { message: "team_id is required".into() })?;
    let raw_edges: Vec<WorkflowEdge> = serde_json::from_value(params["workflow_edges"].clone())
        .map_err(|e| FeatureError::InvalidInput {
            message: format!("invalid workflow_edges: {e}"),
        })?;
    let now = crate::now_rfc3339();

    let updated = update_roll_store(&state.state_dir, |store| {
        let idx = store
            .teams
            .iter()
            .position(|t| t.team_id == team_id)
            .ok_or_else(|| FeatureError::NotFound {
                message: format!("team '{team_id}' not found"),
            })?;

        let mut cleaned = Vec::with_capacity(raw_edges.len());
        for mut e in raw_edges.clone() {
            if e.edge_id.trim().is_empty() {
                e.edge_id = mint_edge_id();
            }
            e.label = sanitize_single_line_data(&e.label, MAX_EDGE_LABEL_CHARS);
            if e.kind == WorkflowEdgeKind::CrossTeamHandoff {
                let has_link = store.teams[idx].consultant_links.iter().any(|l| match l {
                    ConsultantLink::TeamConsultant { target_team_id, .. } => {
                        target_team_id == &e.to_node_id || target_team_id == &e.from_node_id
                    }
                    _ => false,
                });
                if !has_link {
                    return Err(FeatureError::Denied {
                        message: "CrossTeamHandoff requires an existing owner-approved TeamConsultant link".into(),
                    });
                }
            }
            cleaned.push(e);
        }
        store.teams[idx].workflow_edges = cleaned;
        store.teams[idx].updated_at = now.clone();
        Ok(store.teams[idx].clone())
    })?;

    Ok(json!({ "team": updated }))
}

async fn handle_teams_delete(state: &Arc<HostState>, params: &Value) -> Result<Value, FeatureError> {
    let team_id = params["team_id"]
        .as_str()
        .ok_or_else(|| FeatureError::InvalidInput { message: "team_id is required".into() })?;

    let removed = update_roll_store(&state.state_dir, |store| {
        let idx = store
            .teams
            .iter()
            .position(|t| t.team_id == team_id)
            .ok_or_else(|| FeatureError::NotFound {
                message: format!("team '{team_id}' not found"),
            })?;
        let removed = store.teams.remove(idx);
        for a in &mut store.agents {
            if a.team_id.as_deref() == Some(team_id) {
                a.team_id = None;
            }
        }
        for t in &mut store.teams {
            t.consultant_links.retain(|l| !matches!(l, ConsultantLink::TeamConsultant { target_team_id, .. } if target_team_id == team_id));
        }
        store.proposals.retain(|p| p.target_team_id != team_id);
        Ok(removed)
    })?;

    Ok(json!({ "deleted": removed.team_id }))
}

async fn handle_teams_blueprint_save(state: &Arc<HostState>, params: &Value) -> Result<Value, FeatureError> {
    let name = sanitize_single_line_data(
        params["name"]
            .as_str()
            .ok_or_else(|| FeatureError::InvalidInput { message: "blueprint name is required".into() })?,
        MAX_TEAM_NAME_CHARS,
    );
    if name.is_empty() {
        return Err(FeatureError::InvalidInput { message: "blueprint name cannot be empty".into() });
    }
    let description = params["description"].as_str().unwrap_or("").trim().to_owned();
    let strict_comms = params["strict_comms"].as_bool().unwrap_or(true);
    let now = crate::now_rfc3339();

    let bp = if let Some(from_team_id) = params["from_team_id"].as_str() {
        // Save an existing team as an owner Blueprint (no secrets, no session IDs).
        update_roll_store(&state.state_dir, |store| {
            let team = store
                .teams
                .iter()
                .find(|t| t.team_id == from_team_id)
                .ok_or_else(|| FeatureError::NotFound {
                    message: format!("team '{from_team_id}' not found"),
                })?;
            let mut roles: Vec<BlueprintRoleSpec> = Vec::new();
            let mut id_to_slot: BTreeMap<String, String> = BTreeMap::new();
            let mut members: Vec<&str> = Vec::new();
            if let Some(sup) = team.supervisor_agent_id.as_deref() {
                members.push(sup);
            }
            for d in &team.delegate_agent_ids {
                if !members.contains(&d.as_str()) {
                    members.push(d.as_str());
                }
            }
            for (i, aid) in members.iter().enumerate() {
                if let Some(a) = store.agents.iter().find(|x| x.agent_id == *aid && x.status == AgentStatus::Active) {
                    let slot = format!("role-{i}");
                    id_to_slot.insert(a.agent_id.clone(), slot.clone());
                    roles.push(BlueprintRoleSpec {
                        slot_id: slot,
                        name: a.name.clone(),
                        role: a.role.clone().unwrap_or_default(),
                        owns_summary: a.owns_summary.clone(),
                        core_mission: a.core_mission.clone(),
                        standing_rules: a.additional_instructions.clone(),
                        suggested_harness: a.default_provider.clone().unwrap_or_else(|| "claude".to_owned()),
                        canvas_stage: a.canvas_stage.clone().unwrap_or_else(|| "build".to_owned()),
                        is_supervisor: team.supervisor_agent_id.as_deref() == Some(a.agent_id.as_str()) || a.is_supervisor,
                        is_independent_reviewer: a.is_independent_reviewer,
                        reports_to_slot: None,
                    });
                }
            }
            for r in &mut roles {
                if let Some(aid) = id_to_slot.iter().find(|(_, s)| *s == &r.slot_id).map(|(id, _)| id) {
                    if let Some(mgr) = team.reports_to.get(aid) {
                        r.reports_to_slot = id_to_slot.get(mgr).cloned();
                    }
                }
            }
            let edges: Vec<BlueprintEdgeSpec> = team
                .workflow_edges
                .iter()
                .filter(|e| e.kind != WorkflowEdgeKind::CrossTeamHandoff)
                .filter_map(|e| {
                    Some(BlueprintEdgeSpec {
                        from_slot: id_to_slot.get(&e.from_node_id)?.clone(),
                        to_slot: id_to_slot.get(&e.to_node_id)?.clone(),
                        kind: e.kind,
                        label: e.label.clone(),
                        gate_kind: e.gate_kind,
                    })
                })
                .collect();
            let bp = TeamBlueprint {
                blueprint_id: mint_blueprint_id(),
                name: name.clone(),
                description: if description.is_empty() { team.description.clone() } else { description.clone() },
                builtin: false,
                strict_comms: team.strict_comms,
                roles,
                edges,
                created_at: now.clone(),
            };
            store.blueprints.push(bp.clone());
            Ok(bp)
        })?
    } else {
        let roles: Vec<BlueprintRoleSpec> = serde_json::from_value(params["roles"].clone()).unwrap_or_default();
        let edges: Vec<BlueprintEdgeSpec> = serde_json::from_value(params["edges"].clone()).unwrap_or_default();
        update_roll_store(&state.state_dir, |store| {
            let bp = TeamBlueprint {
                blueprint_id: mint_blueprint_id(),
                name: name.clone(),
                description: description.clone(),
                builtin: false,
                strict_comms,
                roles: roles.clone(),
                edges: edges.clone(),
                created_at: now.clone(),
            };
            store.blueprints.push(bp.clone());
            Ok(bp)
        })?
    };

    Ok(json!({ "blueprint": bp }))
}

async fn handle_teams_blueprint_delete(state: &Arc<HostState>, params: &Value) -> Result<Value, FeatureError> {
    let blueprint_id = params["blueprint_id"]
        .as_str()
        .ok_or_else(|| FeatureError::InvalidInput { message: "blueprint_id is required".into() })?;
    update_roll_store(&state.state_dir, |store| {
        let before = store.blueprints.len();
        store.blueprints.retain(|b| b.blueprint_id != blueprint_id);
        if store.blueprints.len() == before {
            return Err(FeatureError::NotFound {
                message: format!("custom blueprint '{blueprint_id}' not found"),
            });
        }
        Ok(())
    })?;
    Ok(json!({ "deleted": blueprint_id }))
}

/// Submit a server-side digest-pinned subordinate team-edit proposal (invoked by MCP `crew_request`
/// `propose_team_edit` after `asker(key)` derives `requester_agent_id`).
/// Enforces unconditional Private Project exclusion, project-contained folders, result-based
/// review-gate protection, and uniform refusal text.
pub(crate) fn submit_team_edit_proposal(
    state: &HostState,
    requester_agent_id: &str,
    target_team_id: &str,
    reason: &str,
    mut ops: Vec<TeamEditOp>,
) -> Result<TeamEditProposal, FeatureError> {
    let now = crate::now_rfc3339();
    let clean_reason = sanitize_single_line_data(reason, 300);
    let uniform_err = || FeatureError::Denied {
        message: feat_roll::roster_proposal::UNIFORM_REFUSAL_MSG.into(),
    };

    // Unconditional Private Project exclusion on requester, target team, and all
    // referenced agents/teams/folders (never distinguishing private vs missing).
    let (target_project_id, priv_ids, priv_agent_ids) = {
        let store = load_roll_store(&state.state_dir)?;
        let priv_ids = private_project_ids(state);
        let priv_agents = crate::features::hierarchy_adapter::private_agent_ids(state, &store);
        if priv_agents.contains(requester_agent_id) {
            return Err(uniform_err());
        }
        let Some(team) = store.teams.iter().find(|t| t.team_id == target_team_id) else {
            return Err(uniform_err());
        };
        if priv_ids.contains(&team.project_id) {
            return Err(uniform_err());
        }
        let public_proj_exists = state
            .workspace
            .lock()
            .unwrap()
            .store
            .projects
            .iter()
            .any(|p| p.id == team.project_id && !p.private);
        if !public_proj_exists {
            return Err(uniform_err());
        }
        for op in &ops {
            match op {
                TeamEditOp::UpdateAgent { agent_id, reports_to, .. } => {
                    if priv_agents.contains(agent_id)
                        || reports_to.as_deref().is_some_and(|r| priv_agents.contains(r))
                    {
                        return Err(uniform_err());
                    }
                }
                TeamEditOp::RetireAgent { agent_id, .. } => {
                    if priv_agents.contains(agent_id) {
                        return Err(uniform_err());
                    }
                }
                TeamEditOp::UpdateTeam { supervisor_agent_id: Some(sid), .. } => {
                    if priv_agents.contains(sid) {
                        return Err(uniform_err());
                    }
                }
                TeamEditOp::LinkConsultant { target_kind, target_id, .. } => {
                    if target_kind == "agent" && priv_agents.contains(target_id) {
                        return Err(uniform_err());
                    }
                    if target_kind == "team" {
                        let target_priv = store
                            .teams
                            .iter()
                            .find(|t| t.team_id == *target_id)
                            .is_none_or(|t| priv_ids.contains(&t.project_id));
                        if target_priv {
                            return Err(uniform_err());
                        }
                    }
                }
                TeamEditOp::SpinUpAgent { reports_to: Some(rid), .. } => {
                    if priv_agents.contains(rid) {
                        return Err(uniform_err());
                    }
                }
                _ => {}
            }
        }
        (team.project_id.clone(), priv_ids, priv_agents)
    };

    for op in &mut ops {
        match op {
            TeamEditOp::SpinUpAgent { working_folder, harness, .. } => {
                verify_harness_installed(state, harness)?;
                if let Some(wf) = working_folder.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if crate::features::hierarchy_adapter::folder_is_in_private_project(state, wf) {
                        return Err(uniform_err());
                    }
                    let canon = verify_folder_in_project(state, &target_project_id, wf)?;
                    *working_folder = Some(canon);
                }
            }
            TeamEditOp::UpdateAgent { default_provider: Some(dp), .. } => {
                verify_harness_installed(state, dp)?;
            }
            _ => {}
        }
    }

    let created = update_roll_store(&state.state_dir, |store| {
        let val = validate_team_edit_proposal(
            &store.agents,
            &store.teams,
            requester_agent_id,
            target_team_id,
            &clean_reason,
            &ops,
        )?;

        // Result-based review-gate diff on projected TeamEditOp state.
        let mut sim_agents = store.agents.clone();
        let mut sim_teams = store.teams.clone();
        for op in &ops {
            match op {
                TeamEditOp::RetireAgent { agent_id, .. } => {
                    if let Some(a) = sim_agents.iter_mut().find(|a| a.agent_id == *agent_id) {
                        a.status = AgentStatus::Retired;
                    }
                }
                TeamEditOp::UpdateAgent {
                    agent_id,
                    role,
                    core_mission,
                    standing_rules,
                    default_provider,
                    ..
                } => {
                    if let Some(a) = sim_agents.iter_mut().find(|a| a.agent_id == *agent_id) {
                        if let Some(r) = role {
                            a.role = Some(r.clone());
                        }
                        if let Some(m) = core_mission {
                            a.core_mission = m.clone();
                        }
                        if let Some(i) = standing_rules {
                            a.additional_instructions = i.clone();
                        }
                        if let Some(dp) = default_provider {
                            a.default_provider = Some(dp.clone());
                        }
                        a.instructions_revision = a.instructions_revision.saturating_add(1);
                    }
                }
                TeamEditOp::UpdateTeam {
                    supervisor_agent_id,
                    ..
                } => {
                    if let Some(t) = sim_teams.iter_mut().find(|t| t.team_id == target_team_id) {
                        if let Some(sup) = supervisor_agent_id {
                            t.supervisor_agent_id = Some(sup.clone());
                        }
                    }
                }
                TeamEditOp::UnlinkConsultant { link_id } => {
                    if let Some(t) = sim_teams.iter_mut().find(|t| t.team_id == target_team_id) {
                        t.consultant_links.retain(|l| l.link_id() != link_id);
                    }
                }
                _ => {}
            }
        }
        let empty_mb = BTreeMap::new();
        let gate_diff = feat_roll::roster_proposal::compute_review_gate_diff(
            &store.agents,
            &store.teams,
            &empty_mb,
            &sim_agents,
            &sim_teams,
            &empty_mb,
        );
        if gate_diff.alters_review_gates {
            let priv_team_ids: BTreeSet<String> = store
                .teams
                .iter()
                .filter(|t| {
                    priv_ids.contains(&t.project_id)
                        || t.supervisor_agent_id
                            .as_deref()
                            .is_some_and(|id| priv_agent_ids.contains(id))
                        || t.delegate_agent_ids
                            .iter()
                            .any(|id| priv_agent_ids.contains(id))
                })
                .map(|t| t.team_id.clone())
                .collect();
            let touches_private_gate = !gate_diff.affected_team_ids.is_disjoint(&priv_team_ids)
                || !gate_diff.affected_agent_ids.is_disjoint(&priv_agent_ids);
            if touches_private_gate {
                return Err(uniform_err());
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

        let proposal = TeamEditProposal {
            proposal_id: mint_proposal_id(),
            requester_agent_id: requester_agent_id.to_owned(),
            target_team_id: target_team_id.to_owned(),
            reason: clean_reason.clone(),
            ops: ops.clone(),
            proposal_digest: val.digest,
            removes_independent_review: val.removes_independent_review
                || gate_diff.alters_review_gates,
            status: ProposalStatus::Pending,
            created_at: now.clone(),
            decided_at: None,
        };
        store.proposals.push(proposal.clone());
        Ok(proposal)
    })?;
    state.roster_changed();
    Ok(created)
}

async fn handle_teams_proposal_decide(state: &Arc<HostState>, params: &Value) -> Result<Value, FeatureError> {
    let proposal_id = params["proposal_id"]
        .as_str()
        .ok_or_else(|| FeatureError::InvalidInput { message: "proposal_id is required".into() })?;
    let decision = params["decision"]
        .as_str()
        .ok_or_else(|| FeatureError::InvalidInput { message: "decision is required (approve|reject|edit_on_canvas)".into() })?;
    let expected_digest = params["expected_digest"].as_str().unwrap_or("");
    let viewed_rule_ops = params["viewed_rule_ops"].as_bool().unwrap_or(false);
    let confirm_review_removal = params["confirm_review_removal"].as_bool().unwrap_or(false);
    let now = crate::now_rfc3339();
    let mut created_mailboxes: Vec<(String, String)> = Vec::new();

    let result = {
        let _mail_gate = state.mail_lock.lock().await;
        let mail_r = state.mail.lock().unwrap();
        let mail_root = state.mail_folder_rw().map(Path::to_path_buf);

        update_roll_store(&state.state_dir, |store| {
            let pidx = store
                .proposals
                .iter()
                .position(|p| p.proposal_id == proposal_id)
                .ok_or_else(|| FeatureError::NotFound {
                    message: format!("proposal '{proposal_id}' not found"),
                })?;
            let prop = store.proposals[pidx].clone();
            if prop.status != ProposalStatus::Pending {
                return Err(FeatureError::Conflict {
                    code: Some("PROPOSAL_ALREADY_DECIDED".into()),
                    message: format!("proposal '{proposal_id}' is already {:?}", prop.status),
                });
            }

            match decision {
                "reject" => {
                    store.proposals[pidx].status = ProposalStatus::Rejected;
                    store.proposals[pidx].decided_at = Some(now.clone());
                    state
                        .team_requests
                        .lock()
                        .unwrap()
                        .record_refusal(&prop.requester_agent_id, crate::now_ms());
                    return Ok(json!({ "proposal": store.proposals[pidx], "applied": false }));
                }
                "edit_on_canvas" => {
                    // Closing on Edit on Canvas immediately invalidates the agent proposal so its
                    // pinned digest can never be approved later.
                    store.proposals[pidx].status = ProposalStatus::SupersededByOwnerEdit;
                    store.proposals[pidx].decided_at = Some(now.clone());
                    return Ok(json!({
                        "proposal": store.proposals[pidx],
                        "applied": false,
                        "editable_ops": prop.ops,
                    }));
                }
                "approve" => {}
                other => {
                    return Err(FeatureError::InvalidInput {
                        message: format!("unknown decision '{other}'"),
                    });
                }
            }

            // Digest verification + mandatory plain-text rule-diff view check.
            let recomputed = compute_proposal_digest(
                &prop.requester_agent_id,
                &prop.target_team_id,
                &prop.reason,
                &prop.ops,
            );
            if expected_digest != prop.proposal_digest || recomputed != prop.proposal_digest {
                return Err(FeatureError::Conflict {
                    code: Some("PROPOSAL_DIGEST_MISMATCH".into()),
                    message: "proposal digest mismatch; refresh and re-inspect the plain-text diff before approving".into(),
                });
            }
            let has_rule_text = prop.ops.iter().any(|op| {
                matches!(
                    op,
                    TeamEditOp::SpinUpAgent { .. }
                        | TeamEditOp::UpdateAgent {
                            role: Some(_),
                            ..
                        }
                        | TeamEditOp::UpdateAgent {
                            core_mission: Some(_),
                            ..
                        }
                        | TeamEditOp::UpdateAgent {
                            standing_rules: Some(_),
                            ..
                        }
                )
            });
            if has_rule_text && !viewed_rule_ops {
                return Err(FeatureError::Denied {
                    message: "open and inspect every plain-text rule/mission change before approving".into(),
                });
            }

            // TOCTOU re-validation against current store state!
            let val = validate_team_edit_proposal(
                &store.agents,
                &store.teams,
                &prop.requester_agent_id,
                &prop.target_team_id,
                &prop.reason,
                &prop.ops,
            )?;
            if val.removes_independent_review && !confirm_review_removal {
                return Err(FeatureError::Denied {
                    message: "this proposal removes independent review and requires explicit separate confirmation".into(),
                });
            }

            let tidx = store
                .teams
                .iter()
                .position(|t| t.team_id == prop.target_team_id)
                .ok_or_else(|| FeatureError::NotFound {
                    message: format!("team '{}' not found", prop.target_team_id),
                })?;
            let target_project_id = store.teams[tidx].project_id.clone();

            // Apply-time TOCTOU re-validation of folders and installed harnesses.
            for op in &prop.ops {
                match op {
                    TeamEditOp::SpinUpAgent { working_folder, harness, .. } => {
                        verify_harness_installed(state, harness)?;
                        if let Some(wf) = working_folder.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                            verify_folder_in_project(state, &target_project_id, wf)?;
                        }
                    }
                    TeamEditOp::UpdateAgent { default_provider: Some(dp), .. } => {
                        verify_harness_installed(state, dp)?;
                    }
                    _ => {}
                }
            }

            // Apply all ops atomically on a cloned store first; commit only if everything succeeds.
            let mut next_store: RollStore = store.clone();
            for op in &prop.ops {
                match op {
                    TeamEditOp::SpinUpAgent {
                        name,
                        role,
                        core_mission,
                        standing_rules,
                        owns_summary,
                        harness,
                        mailbox,
                        reports_to,
                        canvas_stage,
                        working_folder,
                        ..
                    } => {
                        let nm = sanitize_single_line_data(name, MAX_NAME_CHARS);
                        if next_store.agents.iter().any(|a| {
                            a.status != AgentStatus::Retired && a.name.eq_ignore_ascii_case(&nm)
                        }) {
                            return Err(FeatureError::Conflict {
                                code: Some("AGENT_NAME_TAKEN".into()),
                                message: format!("an active agent named '{nm}' already exists"),
                            });
                        }
                        let mb = mailbox
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        if let Some(ref slug) = mb {
                            if !wire::mail::valid_name(slug) {
                                return Err(FeatureError::InvalidInput {
                                    message: format!("invalid mailbox slug '{slug}'"),
                                });
                            }
                            if mail_r.holder(slug).is_some()
                                || next_store.agents.iter().any(|a| a.mailbox.as_deref() == Some(slug.as_str()))
                            {
                                return Err(FeatureError::Conflict {
                                    code: Some("MAILBOX_TAKEN".into()),
                                    message: format!("mailbox '{slug}' is already taken"),
                                });
                            }
                            if let Some(ref root) = mail_root {
                                if dir_has_orphan_mail_files(root, slug) {
                                    return Err(FeatureError::Conflict {
                                        code: Some("ORPHAN_MAILBOX_FILES".into()),
                                        message: format!("orphan files exist in to-{slug}/"),
                                    });
                                }
                            }
                        }
                        let mut rec = create_agent_record(
                            nm.clone(),
                            Some(sanitize_single_line_data(role, MAX_ROLE_CHARS)).filter(|s| !s.is_empty()),
                            core_mission.clone(),
                            standing_rules.clone(),
                            working_folder.as_deref().map(canonical_folder_str),
                            mb.clone(),
                            Some(harness.clone()),
                            now.clone(),
                        )?;
                        rec.agent_id = mint_agent_id();
                        rec.team_id = Some(prop.target_team_id.clone());
                        rec.owns_summary = sanitize_single_line_data(owns_summary, MAX_OWNS_SUMMARY_CHARS);
                        rec.canvas_stage = canvas_stage
                            .as_deref()
                            .map(|s| sanitize_single_line_data(s, MAX_CANVAS_STAGE_CHARS))
                            .filter(|s| !s.is_empty());
                        let new_id = rec.agent_id.clone();
                        next_store.teams[tidx].delegate_agent_ids.push(new_id.clone());
                        if let Some(mgr) = reports_to {
                            next_store.teams[tidx].reports_to.insert(new_id, mgr.clone());
                        }
                        if let Some(slug) = mb {
                            created_mailboxes.push((slug, nm));
                        }
                        next_store.agents.push(rec);
                    }
                    TeamEditOp::UpdateAgent {
                        agent_id,
                        role,
                        core_mission,
                        standing_rules,
                        owns_summary,
                        default_provider,
                        canvas_stage,
                        reports_to,
                    } => {
                        let a = next_store
                            .agents
                            .iter_mut()
                            .find(|x| x.agent_id == *agent_id)
                            .ok_or_else(|| FeatureError::NotFound {
                                message: format!("agent '{agent_id}' not found"),
                            })?;
                        let mut touched_instructions = false;
                        if let Some(r) = role {
                            a.role = Some(sanitize_single_line_data(r, MAX_ROLE_CHARS)).filter(|s| !s.is_empty());
                            touched_instructions = true;
                        }
                        if let Some(m) = core_mission {
                            a.core_mission = m.clone();
                            touched_instructions = true;
                        }
                        if let Some(sr) = standing_rules {
                            a.additional_instructions = sr.clone();
                            touched_instructions = true;
                        }
                        if touched_instructions {
                            a.instructions_revision += 1;
                        }
                        if let Some(os) = owns_summary {
                            a.owns_summary = sanitize_single_line_data(os, MAX_OWNS_SUMMARY_CHARS);
                        }
                        if let Some(dp) = default_provider {
                            a.default_provider = Some(dp.clone());
                        }
                        if let Some(st) = canvas_stage {
                            a.canvas_stage = Some(sanitize_single_line_data(st, MAX_CANVAS_STAGE_CHARS));
                        }
                        if let Some(mgr) = reports_to {
                            next_store.teams[tidx].reports_to.insert(agent_id.clone(), mgr.clone());
                        }
                        a.updated_at = now.clone();
                    }
                    TeamEditOp::RetireAgent { agent_id, .. } => {
                        if let Some(a) = next_store.agents.iter_mut().find(|x| x.agent_id == *agent_id) {
                            a.status = AgentStatus::Retired;
                            a.updated_at = now.clone();
                        }
                    }
                    TeamEditOp::UpdateTeam {
                        name,
                        description,
                        supervisor_agent_id,
                    } => {
                        if let Some(n) = name {
                            next_store.teams[tidx].name = sanitize_single_line_data(n, MAX_TEAM_NAME_CHARS);
                        }
                        if let Some(d) = description {
                            next_store.teams[tidx].description = d.trim().to_owned();
                        }
                        if let Some(sup) = supervisor_agent_id {
                            next_store.teams[tidx].supervisor_agent_id = Some(sup.clone());
                        }
                    }
                    TeamEditOp::UpdateWorkflow { workflow_edges } => {
                        let mut marked = Vec::with_capacity(workflow_edges.len());
                        for mut e in workflow_edges.clone() {
                            if e.edge_id.trim().is_empty() {
                                e.edge_id = mint_edge_id();
                            }
                            e.label = sanitize_single_line_data(&e.label, MAX_EDGE_LABEL_CHARS);
                            e.agent_proposed = true;
                            marked.push(e);
                        }
                        next_store.teams[tidx].workflow_edges = marked;
                    }
                    TeamEditOp::LinkConsultant {
                        target_kind,
                        target_id,
                        note,
                        chip_code,
                    } => {
                        let clean_note = sanitize_single_line_data(note, MAX_LINK_NOTE_CHARS);
                        let cc = match chip_code.as_deref().filter(|s| !s.trim().is_empty()) {
                            Some(raw) => Some(normalize_chip_code(raw)?),
                            None => None,
                        };
                        let link = if target_kind == "team" {
                            ConsultantLink::TeamConsultant {
                                link_id: mint_link_id(),
                                target_team_id: target_id.clone(),
                                note: clean_note,
                                chip_code: cc,
                                is_review_gate: false,
                                mounted_gate_ids: Vec::new(),
                                approved_at: now.clone(),
                                approved_by: "owner".to_owned(),
                            }
                        } else {
                            ConsultantLink::AgentConsultant {
                                link_id: mint_link_id(),
                                target_agent_id: target_id.clone(),
                                note: clean_note,
                                chip_code: cc,
                                is_review_gate: false,
                                mounted_gate_ids: Vec::new(),
                                approved_at: now.clone(),
                                approved_by: "owner".to_owned(),
                            }
                        };
                        next_store.teams[tidx].consultant_links.push(link);
                    }
                    TeamEditOp::UnlinkConsultant { link_id } => {
                        next_store.teams[tidx].consultant_links.retain(|l| l.link_id() != link_id);
                    }
                }
            }
            next_store.teams[tidx].updated_at = now.clone();
            validate_acyclic_reporting(&next_store.teams)?;
            next_store.proposals[pidx].status = ProposalStatus::Approved;
            next_store.proposals[pidx].decided_at = Some(now.clone());

            *store = next_store;
            state
                .team_requests
                .lock()
                .unwrap()
                .record_approval(&prop.requester_agent_id);
            Ok(json!({
                "proposal": store.proposals[pidx],
                "team": store.teams[tidx],
                "applied": true,
            }))
        })?
    };

    if !created_mailboxes.is_empty() {
        if let Some(f) = state.mail_folder_rw() {
            for (slug, display_name) in &created_mailboxes {
                let _ = std::fs::create_dir_all(f.join(format!("to-{slug}")));
                mail::readme_add(f, slug, display_name);
            }
        }
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::tests::test_state;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn test_host_with_teams(tag: &str, flag_on: bool) -> (std::path::PathBuf, Arc<HostState>) {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "teams-adapter-test-{tag}-{}-{seq}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let state_dir = root.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let mut flags = wire::DevFlags::default_on_with(&[]);
        flags.set_prototype(wire::devflags::AGENT_TEAMS_PREVIEW, flag_on);
        let state = test_state(&state_dir, flags);
        (root, state)
    }

    #[tokio::test]
    async fn teams_spin_up_atomic_and_proposal_digest_and_edit_on_canvas_closure() {
        let (root, state) = test_host_with_teams("spinup", true);
        let proj_id = {
            let mut w = state.workspace.lock().unwrap();
            let id = "proj_test_teams".to_owned();
            w.store.projects.push(wire::Project {
                id: id.clone(),
                name: "Test Project".to_owned(),
                folders: vec![root.to_string_lossy().into_owned()],
                chats: Vec::new(),
                private: false,
                ports: Vec::new(),
                review: Vec::new(),
            });
            id
        };

        // 1. Atomic spin-up of 3 agents + 2 workflow edges (zero harness processes started!).
        let spin = handle_teams_spin_up(
            &state,
            &json!({
                "project_id": proj_id,
                "name": "Core Product",
                "strict_comms": true,
                "members": [
                    {"slot_id": "lead", "name": "Core Lead", "role": "Lead", "is_supervisor": true, "mailbox": "core-lead", "harness": "claude", "canvas_stage": "brief"},
                    {"slot_id": "dev", "name": "Backend Dev", "role": "Backend", "mailbox": "backend-dev", "harness": "claude", "canvas_stage": "build", "reports_to_slot": "lead"},
                    {"slot_id": "rev", "name": "Reviewer", "role": "Reviewer", "is_independent_reviewer": true, "mailbox": "core-rev", "harness": "claude", "canvas_stage": "gate", "reports_to_slot": "lead"}
                ],
                "edges": [
                    {"from_slot": "lead", "to_slot": "dev", "kind": "handoff", "label": "brief"},
                    {"from_slot": "dev", "to_slot": "rev", "kind": "handoff", "label": "review", "gate_kind": "independent_review"}
                ]
            }),
        )
        .await
        .expect("spin-up must succeed");

        let team_id = spin["team"]["team_id"].as_str().unwrap().to_owned();
        let lead_id = spin["team"]["supervisor_agent_id"].as_str().unwrap().to_owned();
        let dev_id = spin["created_agents"][1]["agent_id"].as_str().unwrap().to_owned();
        let rev_id = spin["created_agents"][2]["agent_id"].as_str().unwrap().to_owned();

        // Rollback compat: HostState.mail.mailboxes has zero malformed chat="" rows!
        assert!(state.mail.lock().unwrap().mailboxes.is_empty());

        // 2. Subordinate proposal from Core Lead updating Backend Dev succeeds & pins digest.
        let prop = submit_team_edit_proposal(
            &state,
            &lead_id,
            &team_id,
            "Tighten backend standing rules",
            vec![TeamEditOp::UpdateAgent {
                agent_id: dev_id.clone(),
                role: None,
                core_mission: None,
                standing_rules: Some("Always run unit tests.".into()),
                owns_summary: None,
                default_provider: None,
                canvas_stage: None,
                reports_to: None,
            }],
        )
        .expect("valid subordinate proposal must submit");

        // Approve without viewing rule diff is refused.
        assert!(handle_teams_proposal_decide(
            &state,
            &json!({
                "proposal_id": prop.proposal_id,
                "decision": "approve",
                "expected_digest": prop.proposal_digest,
                "viewed_rule_ops": false
            }),
        )
        .await
        .is_err());

        // Approve with wrong digest is refused.
        assert!(handle_teams_proposal_decide(
            &state,
            &json!({
                "proposal_id": prop.proposal_id,
                "decision": "approve",
                "expected_digest": "0000",
                "viewed_rule_ops": true
            }),
        )
        .await
        .is_err());

        // Approve with matching digest + viewed_rule_ops succeeds & bumps instructions_revision.
        let applied = handle_teams_proposal_decide(
            &state,
            &json!({
                "proposal_id": prop.proposal_id,
                "decision": "approve",
                "expected_digest": prop.proposal_digest,
                "viewed_rule_ops": true
            }),
        )
        .await
        .expect("approve with digest + viewed_rule_ops must apply");
        assert_eq!(applied["applied"], true);

        // Retiring independent reviewer from lead is hard-blocked before any card.
        assert!(submit_team_edit_proposal(
            &state,
            &lead_id,
            &team_id,
            "remove reviewer",
            vec![TeamEditOp::RetireAgent {
                agent_id: rev_id,
                reason: "done".into(),
            }],
        )
        .is_err());

        // Re-parent without confirmed: true must be refused.
        assert!(handle_teams_reparent(
            &state,
            &json!({
                "team_id": team_id,
                "agent_id": dev_id,
                "reports_to": lead_id,
                "confirmed": false
            }),
        )
        .await
        .is_err());

        // Re-parent referencing an agent outside team_id must be refused.
        assert!(handle_teams_reparent(
            &state,
            &json!({
                "team_id": team_id,
                "agent_id": "agt_outside_team",
                "reports_to": lead_id,
                "confirmed": true
            }),
        )
        .await
        .is_err());

        // Project with no configured folders must fail closed on working_folder.
        {
            let mut w = state.workspace.lock().unwrap();
            w.store.projects.push(wire::Project {
                id: "proj_empty_folders".to_owned(),
                name: "Empty Project".to_owned(),
                folders: Vec::new(),
                chats: Vec::new(),
                private: false,
                ports: Vec::new(),
                review: Vec::new(),
            });
        }
        assert!(verify_folder_in_project(&state, "proj_empty_folders", "/tmp").is_err());

        // Unknown harness in proposal must be rejected.
        assert!(submit_team_edit_proposal(
            &state,
            &lead_id,
            &team_id,
            "bad harness",
            vec![TeamEditOp::SpinUpAgent {
                name: "Unknown Harness".into(),
                role: "Dev".into(),
                core_mission: String::new(),
                standing_rules: String::new(),
                owns_summary: String::new(),
                harness: "totally-fake-harness".into(),
                mailbox: None,
                reports_to: Some(lead_id.clone()),
                canvas_stage: None,
                working_folder: None,
                inherit_requester_denies: true,
            }],
        )
        .is_err());

        // Edit on Canvas closes the agent's proposal so it cannot be approved later!
        let prop2 = submit_team_edit_proposal(
            &state,
            &lead_id,
            &team_id,
            "Add perf tester",
            vec![TeamEditOp::SpinUpAgent {
                name: "Perf Tester".into(),
                role: "Perf".into(),
                core_mission: "Run benchmarks".into(),
                standing_rules: "Stay out of swap".into(),
                owns_summary: "Benchmarks".into(),
                harness: "codex".into(),
                mailbox: Some("perf-tester".into()),
                reports_to: Some(lead_id.clone()),
                canvas_stage: Some("build".into()),
                working_folder: None,
                inherit_requester_denies: true,
            }],
        )
        .unwrap();
        let eoc = handle_teams_proposal_decide(
            &state,
            &json!({
                "proposal_id": prop2.proposal_id,
                "decision": "edit_on_canvas",
            }),
        )
        .await
        .unwrap();
        assert_eq!(eoc["proposal"]["status"], "superseded_by_owner_edit");
        assert!(handle_teams_proposal_decide(
            &state,
            &json!({
                "proposal_id": prop2.proposal_id,
                "decision": "approve",
                "expected_digest": prop2.proposal_digest,
                "viewed_rule_ops": true
            }),
        )
        .await
        .is_err());

        // Cycle rejection on reparent: setting lead -> dev (while dev -> lead) must fail.
        assert!(handle_teams_reparent(
            &state,
            &json!({
                "team_id": team_id,
                "agent_id": lead_id,
                "reports_to": dev_id,
                "confirmed": true
            }),
        )
        .await
        .is_err());

        // Blueprint save & delete round-trip.
        let bp = handle_teams_blueprint_save(
            &state,
            &json!({
                "name": "Custom Squad",
                "description": "Two-role squad",
                "strict_comms": true,
                "roles": [
                    {"slot_id": "lead", "default_name": "Lead", "role": "Lead", "is_supervisor": true},
                    {"slot_id": "eng", "default_name": "Engineer", "role": "Engineer", "reports_to_slot": "lead"}
                ],
                "edges": [
                    {"from_slot": "lead", "to_slot": "eng", "kind": "handoff", "label": "assign"}
                ]
            }),
        )
        .await
        .expect("blueprint save must succeed");
        let bp_id = bp["blueprint"]["blueprint_id"].as_str().unwrap().to_owned();
        handle_teams_blueprint_delete(&state, &json!({"blueprint_id": bp_id}))
            .await
            .expect("custom blueprint delete must succeed");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn canvas_snapshot_omits_private_projects_and_teams_under_privacy_mode() {
        let (root, state) = test_host_with_teams("privacy", true);
        {
            let mut w = state.workspace.lock().unwrap();
            w.store.projects.push(wire::Project {
                id: "proj_priv".to_owned(),
                name: "Secret Client".to_owned(),
                folders: vec![root.to_string_lossy().into_owned()],
                chats: Vec::new(),
                private: true,
                ports: Vec::new(),
                review: Vec::new(),
            });
            w.store.set_safe_share("win-1", true, 1);
        }
        handle_teams_spin_up(
            &state,
            &json!({
                "project_id": "proj_priv",
                "name": "Secret Squad",
                "members": [{"name": "Covert Agent", "role": "Dev", "is_supervisor": true}]
            }),
        )
        .await
        .unwrap();

        let snap = handle_canvas_snapshot(&state, &json!({"window": "win-1"})).await.unwrap();
        assert_eq!(snap["privacy_mode_active"], true);
        assert!(snap["teams"].as_array().unwrap().is_empty());
        assert!(snap["agents"].as_array().unwrap().is_empty());

        // A separate normal window with safe_share=false MUST NOT be poisoned by stale/other win-1!
        {
            let mut w = state.workspace.lock().unwrap();
            w.store.set_safe_share("win-normal", false, 2);
        }
        let snap_normal = handle_canvas_snapshot(&state, &json!({"window": "win-normal"})).await.unwrap();
        assert_eq!(snap_normal["privacy_mode_active"], false);
        assert_eq!(snap_normal["teams"].as_array().unwrap().len(), 1);

        // An unknown/omitted window when no live window is connected in open_windows is false,
        // and fails closed to true when a live connected window has safe_share=true.
        let snap_no_live = handle_canvas_snapshot(&state, &json!({"window": "unknown-win"})).await.unwrap();
        assert_eq!(snap_no_live["privacy_mode_active"], false);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn feature_rpc_fails_closed_when_flag_is_off() {
        let (root, state) = test_host_with_teams("flagoff", false);
        let req = FeatureRpcRequest {
            flag: wire::devflags::AGENT_TEAMS_PREVIEW.to_owned(),
            method: "canvas_snapshot".to_owned(),
            params: json!({}),
        };
        let err = crate::features::dispatch_call(&state, &req).await;
        assert!(err.is_err(), "agent-teams-preview RPC must fail closed when flag is OFF");
        let _ = std::fs::remove_dir_all(&root);
    }
}
