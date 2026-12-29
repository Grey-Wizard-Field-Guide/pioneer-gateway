//! Host orchestration for `Roll from Harness` (`harness_conversations_list`,
//! `agents_draft_from_harness`, and `agents_roll_from_harness`).
//!
//! Strictly reuses Pioneer's existing read-only `MachineIndex` (`crate::machine`),
//! `machine::read_only`, `is_kernel_excluded_secret_root_with_state`, and `roll_draft.rs`
//! summarizer pipeline with zero duplicate harness parsers and zero writes to external
//! harness directories.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
};

use agent_client_protocol_schema::v1::{ContentBlock, SessionId, SessionUpdate};
use feat_roll::{
    AgentRecord, AgentSessionRef, AgentStatus, AiDraftedFields, HarnessOrigin,
    RosterActivityEntry, build_roll_init_prompt, clamp_token_max, compute_instruction_hashes,
    draft::{
        DraftScope, build_draft_messages, constant_time_eq, sanitize_and_parse_draft,
    },
    mint_agent_id, sha256_hex, validate_agent_fields, validate_handoff_size,
    validate_no_forbidden_controls,
};
use feature_slots::FeatureError;
use serde::Deserialize;
use serde_json::{Value, json};
use wire::{AgentId, HistoryEvent, HostToPage, ProjectOp, SessionEntry};

use crate::{
    agents::AgentConnection,
    mail::{self, Mailbox},
    net_guard::build_pinned_client,
    server::HostState,
};

use super::{
    roll_adapter::{
        cleanup_failed_roll_session, generate_random_nonce_hex, load_roll_store, update_roll_store,
    },
    roll_draft::{
        DraftInFlightGuard, SUMMARIZER_CONNECT_TIMEOUT, SUMMARIZER_MAX_RESPONSE_BYTES,
        SUMMARIZER_TIMEOUT, SummarizerResolveError, build_standalone_status_json,
        check_draft_cooldown_with_code, classify_transcript_events, read_body_capped,
        record_draft_cooldown, resolve_summarizer_with_env, structured_err,
    },
};

/// Upper bounds enforced strictly inside `spawn_blocking` immediately after `machine::read_only`
/// so multi-tens-of-MB external JSONL logs never OOM or stall the async runtime.
const MAX_READ_ONLY_EVENTS: usize = 256;
const MAX_READ_ONLY_TEXT_BYTES: usize = 256 * 1024;
const MAX_SINGLE_EVENT_BYTES: usize = 16 * 1024;
const MAX_ACTIVITY_LOG_ENTRIES: usize = 200;

/// Host-owned record of an outbound summarizer draft sent for an external harness conversation.
/// Never supplied by or trusted from the client.
#[derive(Debug, Clone)]
struct HarnessDraftAudit {
    draft_digest: String,
    audit_line: String,
}

static HARNESS_DRAFT_AUDITS: OnceLock<Mutex<HashMap<(String, String), Vec<HarnessDraftAudit>>>> =
    OnceLock::new();

fn harness_draft_audits() -> &'static Mutex<HashMap<(String, String), Vec<HarnessDraftAudit>>> {
    HARNESS_DRAFT_AUDITS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn record_host_draft_audit(
    state_dir: &Path,
    source: &str,
    external_id: &str,
    draft_digest: &str,
    audit_line: &str,
) {
    {
        let mut map = harness_draft_audits().lock().unwrap_or_else(|e| e.into_inner());
        let list = map
            .entry((source.to_owned(), external_id.to_owned()))
            .or_default();
        list.push(HarnessDraftAudit {
            draft_digest: draft_digest.to_owned(),
            audit_line: audit_line.to_owned(),
        });
        if list.len() > 16 {
            let drain = list.len() - 16;
            list.drain(..drain);
        }
    }
    let now = crate::now_rfc3339();
    let _ = update_roll_store(state_dir, |store| {
        store.activity_log.push(RosterActivityEntry {
            at: now,
            kind: "harness_draft_audit".into(),
            message: audit_line.to_owned(),
            source: Some(source.to_owned()),
            external_id: Some(external_id.to_owned()),
            draft_digest: Some(draft_digest.to_owned()),
        });
        if store.activity_log.len() > MAX_ACTIVITY_LOG_ENTRIES {
            let drop_n = store.activity_log.len() - MAX_ACTIVITY_LOG_ENTRIES;
            store.activity_log.drain(..drop_n);
        }
        Ok(())
    });
}

fn has_matching_host_draft_audit(
    store: &feat_roll::RollStore,
    source: &str,
    external_id: &str,
    draft_digest: &str,
) -> bool {
    if let Ok(map) = harness_draft_audits().lock() {
        if let Some(entries) = map.get(&(source.to_owned(), external_id.to_owned())) {
            if entries.iter().any(|e| e.draft_digest == draft_digest) {
                return true;
            }
        }
    }
    store.activity_log.iter().any(|e| {
        e.kind == "harness_draft_audit"
            && e.source.as_deref() == Some(source)
            && e.external_id.as_deref() == Some(external_id)
            && e.draft_digest.as_deref() == Some(draft_digest)
    })
}

fn lookup_host_draft_audit(
    store: &feat_roll::RollStore,
    source: &str,
    external_id: &str,
    draft_digest: Option<&str>,
) -> Option<String> {
    if let Ok(map) = harness_draft_audits().lock() {
        if let Some(entries) = map.get(&(source.to_owned(), external_id.to_owned())) {
            if let Some(digest) = draft_digest.filter(|d| !d.trim().is_empty()) {
                if let Some(hit) = entries.iter().rev().find(|e| e.draft_digest == digest) {
                    return Some(hit.audit_line.clone());
                }
            }
            if let Some(last) = entries.last() {
                return Some(last.audit_line.clone());
            }
        }
    }
    if let Some(digest) = draft_digest.filter(|d| !d.trim().is_empty()) {
        if let Some(hit) = store.activity_log.iter().rev().find(|e| {
            e.kind == "harness_draft_audit"
                && e.source.as_deref() == Some(source)
                && e.external_id.as_deref() == Some(external_id)
                && e.draft_digest.as_deref() == Some(digest)
        }) {
            return Some(hit.message.clone());
        }
    }
    store
        .activity_log
        .iter()
        .rev()
        .find(|e| {
            e.kind == "harness_draft_audit"
                && e.source.as_deref() == Some(source)
                && e.external_id.as_deref() == Some(external_id)
        })
        .map(|e| e.message.clone())
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn is_secret_root_path(state_dir: &Path, path: &Path) -> bool {
    let home = home_dir();
    let extra = [state_dir.to_path_buf()];
    crate::sandbox::is_kernel_excluded_secret_root_with_state(path, &home, &extra).is_some()
        || crate::sandbox::is_kernel_excluded_secret_root(path, &home).is_some()
}

/// Pioneer's own session IDs (`here` set: primary ID, agent session ID, and branch agent session IDs).
fn collect_here_ids(sessions: &[SessionEntry]) -> HashSet<String> {
    sessions
        .iter()
        .flat_map(|e| {
            std::iter::once(e.session_id.0.to_string())
                .chain(e.agent_session.iter().map(|s| s.0.to_string()))
                .chain(e.branches.iter().map(|b| b.agent_session.0.to_string()))
        })
        .collect()
}

fn places_for_canonical_path(canon: &Path) -> Vec<String> {
    let s = canon.display().to_string();
    let mut at = vec![s.clone()];
    if let Some(root) = crate::branches::root_of(canon).map(|r| r.display().to_string()) {
        if root != s {
            at.push(root);
        }
    }
    at
}

fn is_ancestor_of_private_project(projects: &[wire::Project], canon_folder: &str) -> bool {
    projects.iter().filter(|p| p.private).any(|p| {
        p.folders
            .iter()
            .any(|pf| wire::folder_within(pf, canon_folder))
    })
}

/// Cap assembled read-only events immediately inside `spawn_blocking` so large external logs
/// cannot allocate unbounded memory before returning to the async runtime.
fn cap_read_only_events(events: Vec<HistoryEvent>) -> Vec<HistoryEvent> {
    if events.is_empty() {
        return events;
    }
    let truncate_event = |mut ev: HistoryEvent| -> (HistoryEvent, usize) {
        let mut bytes = 0usize;
        if let Some(ref mut notif) = ev.update {
            let chunk_text = match &mut notif.update {
                SessionUpdate::UserMessageChunk(c) | SessionUpdate::AgentMessageChunk(c) => {
                    match &mut c.content {
                        ContentBlock::Text(t) => Some(&mut t.text),
                        _ => None,
                    }
                }
                _ => None,
            };
            if let Some(txt) = chunk_text {
                if txt.len() > MAX_SINGLE_EVENT_BYTES {
                    let mut end = MAX_SINGLE_EVENT_BYTES;
                    while end > 0 && !txt.is_char_boundary(end) {
                        end -= 1;
                    }
                    txt.truncate(end);
                }
                bytes = txt.len();
            }
        }
        (ev, bytes)
    };

    // Keep opening 3 events + newest tail events within both event-count and byte caps.
    let head_keep = events.len().min(3);
    let mut kept_head: Vec<HistoryEvent> = Vec::with_capacity(head_keep);
    let mut total_bytes = 0usize;
    for ev in events.iter().take(head_keep).cloned() {
        let (ev, b) = truncate_event(ev);
        if total_bytes + b > MAX_READ_ONLY_TEXT_BYTES && !kept_head.is_empty() {
            break;
        }
        total_bytes += b;
        kept_head.push(ev);
    }

    let mut tail_rev: Vec<HistoryEvent> = Vec::new();
    let max_tail = MAX_READ_ONLY_EVENTS.saturating_sub(kept_head.len());
    for ev in events.into_iter().skip(head_keep).rev() {
        if tail_rev.len() >= max_tail {
            break;
        }
        let (ev, b) = truncate_event(ev);
        if total_bytes + b > MAX_READ_ONLY_TEXT_BYTES && !tail_rev.is_empty() {
            break;
        }
        total_bytes += b;
        tail_rev.push(ev);
    }
    tail_rev.reverse();
    kept_head.extend(tail_rev);
    kept_head
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct HarnessListParams {
    #[serde(default)]
    window: Option<String>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    offset: Option<usize>,
}

/// `POST /api/features/roll-agent-preview/harness_conversations_list`
pub async fn handle_harness_conversations_list(
    state: &Arc<HostState>,
    params: &Value,
) -> Result<Value, FeatureError> {
    let req: HarnessListParams = if params.is_null() {
        HarnessListParams::default()
    } else {
        serde_json::from_value(params.clone()).map_err(|e| FeatureError::InvalidInput {
            message: format!("invalid harness_conversations_list params: {e}"),
        })?
    };

    let privacy_on = state.safe_share_on(req.window.as_ref());
    let masker = privacy_on.then(|| state.safe_share_masker());
    let projects = state.workspace.lock().unwrap().store.projects.clone();
    let sessions = state.sessions.read().await.clone();
    let here = collect_here_ids(&sessions);
    let store = load_roll_store(&state.state_dir)?;

    let rolled_keys: HashSet<(String, String)> = store
        .agents
        .iter()
        .filter_map(|a| {
            a.imported_from
                .as_ref()
                .map(|imp| (imp.source.clone(), imp.external_id.clone()))
        })
        .collect();

    let machine = state.machine.clone();
    let state_dir = state.state_dir.clone();
    let query_lc = req
        .query
        .as_deref()
        .map(|q| q.trim().to_ascii_lowercase())
        .filter(|q| !q.is_empty());
    let kind_lc = req
        .kind
        .as_deref()
        .map(|k| k.trim().to_ascii_lowercase())
        .filter(|k| !k.is_empty());
    let offset = req.offset.unwrap_or(0);
    let limit = req.limit.unwrap_or(50).min(200);

    let (rows, total) = tokio::task::spawn_blocking(move || {
        let found: Vec<crate::machine::Found> = {
            let mut m = machine.lock().unwrap();
            m.refresh(false);
            m.all().to_vec()
        };

        let mut filtered: Vec<Value> = Vec::new();
        for f in found {
            if f.terminal.is_some() || here.contains(&f.id) {
                continue;
            }
            let canon = f
                .cwd
                .canonicalize()
                .unwrap_or_else(|_| crate::sandbox::resolve_path_strict(&f.cwd));
            if is_secret_root_path(&state_dir, &canon) {
                continue;
            }
            let places = places_for_canonical_path(&canon);
            let place_refs: Vec<&str> = places.iter().map(String::as_str).collect();
            let in_private = wire::safeshare::private_of(&projects, None, &place_refs);
            if privacy_on && in_private {
                continue;
            }
            if let Some(ref k) = kind_lc {
                let kind_match = f.kind.key().eq_ignore_ascii_case(k)
                    || f.source.eq_ignore_ascii_case(k);
                if !kind_match {
                    continue;
                }
            }

            let row_info = crate::machine::row(&f);
            let raw_folder = canon.display().to_string();
            let raw_display = row_info.folder.display.clone();
            let title = match masker.as_ref() {
                Some(mk) => mk.mask(&f.title).into_owned(),
                None => f.title.clone(),
            };
            let folder_path = match masker.as_ref() {
                Some(mk) => mk.mask_path(&raw_folder, false),
                None => raw_folder.clone(),
            };
            let folder_display = match masker.as_ref() {
                Some(mk) => mk.mask_path(&raw_display, false),
                None => raw_display,
            };
            let running_note = row_info.note.map(|n| match masker.as_ref() {
                Some(mk) => mk.mask(&n).into_owned(),
                None => n,
            });

            if let Some(ref q) = query_lc {
                let matches_title = title.to_ascii_lowercase().contains(q);
                let matches_folder = folder_display.to_ascii_lowercase().contains(q);
                let matches_source = f.source.to_ascii_lowercase().contains(q);
                if !matches_title && !matches_folder && !matches_source {
                    continue;
                }
            }

            let matching_project_id = projects
                .iter()
                .find(|p| {
                    (!privacy_on || !p.private)
                        && place_refs.iter().any(|pl| p.holds(pl))
                })
                .map(|p| p.id.clone());
            let already_rolled = rolled_keys.contains(&(f.source.to_owned(), f.id.clone()));

            filtered.push(json!({
                "source": f.source,
                "external_id": f.id,
                "kind": f.kind,
                "title": title,
                "folder_path": folder_path,
                "folder_display": folder_display,
                "updated_at": row_info.updated_at,
                "open_elsewhere": f.open_elsewhere,
                "running_note": running_note,
                "matching_project_id": matching_project_id,
                "already_rolled": already_rolled,
                "in_private_project": if privacy_on { false } else { in_private },
            }));
        }

        let total = filtered.len();
        let page: Vec<Value> = filtered.into_iter().skip(offset).take(limit).collect();
        (page, total)
    })
    .await
    .map_err(|e| FeatureError::Internal {
        message: format!("harness conversation scan failed: {e}"),
    })?;

    Ok(json!({
        "rows": rows,
        "total": total,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DraftFromHarnessParams {
    #[serde(default)]
    window: Option<String>,
    source: String,
    external_id: String,
    field: String,
    #[serde(default)]
    target_project_id: Option<String>,
    destination_fingerprint: String,
    #[serde(default)]
    scope: Option<String>,
}

fn parse_harness_draft_field(field: &str) -> Result<DraftScope, FeatureError> {
    match field.trim() {
        "role" => Ok(DraftScope::Role),
        "mission" => Ok(DraftScope::CoreMission),
        "standing_rules" => Ok(DraftScope::AdditionalInstructions),
        other => Err(FeatureError::InvalidInput {
            message: format!(
                "invalid field '{other}' (expected 'role', 'mission', or 'standing_rules')"
            ),
        }),
    }
}

/// `POST /api/features/roll-agent-preview/agents_draft_from_harness`
pub async fn handle_agents_draft_from_harness(
    state: &Arc<HostState>,
    params: &Value,
) -> Result<Value, FeatureError> {
    handle_agents_draft_from_harness_with_env(state, params, &|k| std::env::var(k).ok()).await
}

pub(crate) async fn handle_agents_draft_from_harness_with_env(
    state: &Arc<HostState>,
    params: &Value,
    env_lookup: &(dyn Fn(&str) -> Option<String> + Sync),
) -> Result<Value, FeatureError> {
    let req: DraftFromHarnessParams =
        serde_json::from_value(params.clone()).map_err(|e| FeatureError::InvalidInput {
            message: format!("invalid agents_draft_from_harness params: {e}"),
        })?;

    let field_name = req.field.trim().to_owned();
    let draft_scope = parse_harness_draft_field(&field_name)?;
    if let Some(ref sc) = req.scope {
        let sc_trim = sc.trim();
        if !sc_trim.is_empty() && sc_trim != field_name && sc_trim != draft_scope.as_str() {
            return Err(FeatureError::InvalidInput {
                message: format!("scope '{sc_trim}' does not match field '{field_name}'"),
            });
        }
    }
    let source = req.source.trim().to_owned();
    let external_id = req.external_id.trim().to_owned();
    if source.is_empty() || external_id.is_empty() {
        return Err(FeatureError::InvalidInput {
            message: "source and external_id are required".into(),
        });
    }

    let _in_flight = DraftInFlightGuard::acquire()?;

    // Pre-send check 1: live summarizer fingerprint BEFORE reading or sending anything.
    let resolved_res = resolve_summarizer_with_env(state, env_lookup).await;
    let resolved = match resolved_res {
        Ok(r) => {
            if !constant_time_eq(&r.destination_fingerprint, req.destination_fingerprint.trim()) {
                let fresh = build_standalone_status_json(state, &Ok(r));
                return Err(structured_err(
                    409,
                    "SUMMARIZER_CHANGED",
                    "Summarizer model or destination changed since this dialog opened. Review and click Draft again.",
                    Some(fresh),
                ));
            }
            r
        }
        Err(SummarizerResolveError::DatalakeUnreachable) => {
            return Err(structured_err(
                503,
                "datalake_unreachable",
                "Could not reach the local Memory/Datalake service to read summarizer settings.",
                None,
            ));
        }
        Err(e @ (SummarizerResolveError::Unconfigured | SummarizerResolveError::InvalidOrMissingKey)) => {
            if !req.destination_fingerprint.trim().is_empty() {
                let fresh = build_standalone_status_json(state, &Err(e));
                return Err(structured_err(
                    409,
                    "SUMMARIZER_CHANGED",
                    "Summarizer configuration changed since this dialog opened.",
                    Some(fresh),
                ));
            }
            return Err(structured_err(
                400,
                "summarizer_unconfigured_or_missing_key",
                "No summarizer model is configured. Configure one by running pioneer -> Settings -> Model services.",
                None,
            ));
        }
    };

    // Pre-send check 2: reject any conversation in Pioneer's `here` set (404).
    let sessions = state.sessions.read().await.clone();
    let here = collect_here_ids(&sessions);
    if here.contains(&external_id) {
        return Err(FeatureError::NotFound {
            message: "external harness conversation not found".into(),
        });
    }

    let privacy_on = state.safe_share_on(req.window.as_ref());
    let projects = state.workspace.lock().unwrap().store.projects.clone();

    // Pre-send check 3: MachineIndex lookup inside `spawn_blocking`.
    let machine = state.machine.clone();
    let state_dir = state.state_dir.clone();
    let src_lookup = source.clone();
    let ext_lookup = external_id.clone();
    let projects_lookup = projects.clone();
    let found_checked: Result<(crate::machine::Found, PathBuf), FeatureError> =
        tokio::task::spawn_blocking(move || {
            let found = {
                let mut m = machine.lock().unwrap();
                m.refresh(false);
                m.get(&src_lookup, &ext_lookup)
            }
            .filter(|f| f.terminal.is_none())
            .ok_or_else(|| FeatureError::NotFound {
                message: "external harness conversation not found".into(),
            })?;

            let canon = found
                .cwd
                .canonicalize()
                .unwrap_or_else(|_| crate::sandbox::resolve_path_strict(&found.cwd));
            if is_secret_root_path(&state_dir, &canon) {
                return Err(structured_err(
                    403,
                    "FORBIDDEN_SECRET_ROOT",
                    "Cannot read conversations from a protected system or secret directory.",
                    None,
                ));
            }
            let places = places_for_canonical_path(&canon);
            let place_refs: Vec<&str> = places.iter().map(String::as_str).collect();
            if privacy_on && wire::safeshare::private_of(&projects_lookup, None, &place_refs) {
                return Err(FeatureError::NotFound {
                    message: "external harness conversation not found".into(),
                });
            }
            Ok((found, canon))
        })
        .await
        .map_err(|e| FeatureError::Internal {
            message: format!("harness lookup failed: {e}"),
        })?;
    let (found, canon_cwd) = found_checked?;

    // Optional target_project_id Privacy Mode check (if supplied).
    if privacy_on {
        if let Some(ref pid) = req.target_project_id {
            if projects.iter().any(|p| p.id == *pid && p.private) {
                return Err(FeatureError::Denied {
                    message: "cannot target a private project while Privacy Mode is ON".into(),
                });
            }
        }
    }

    // Pre-send check 4: per-field cooldown keyed on "{source}:{external_id}:{field}" -> 429 RATE_LIMITED.
    let cooldown_key = format!("{source}:{external_id}:{field_name}");
    check_draft_cooldown_with_code(&cooldown_key, "RATE_LIMITED")?;

    // Bounded read-only transcript assembly strictly inside `spawn_blocking` using ONLY `found`.
    let guard = state.registry.guard.clone();
    let talks = state.talks.clone();
    let machine_scratch = state.machine.clone();
    let found_for_read = found.clone();
    let bounded_events = tokio::task::spawn_blocking(move || {
        let scratch = machine_scratch.lock().unwrap().scratch().to_path_buf();
        let mut raw = crate::machine::read_only(&guard, &found_for_read, &scratch, &talks);
        if raw.is_empty() {
            if let Some(ref path) = found_for_read.path {
                let mut place = crate::mirror::Place {
                    path: path.clone(),
                    offset: 0,
                    here: false,
                    open_turn: false,
                };
                let sid = SessionId::new(found_for_read.id.clone());
                let evs = crate::mirror::read_new(&guard, found_for_read.kind, &mut place);
                let mut seq = 1u64;
                for ev in evs {
                    match ev {
                        crate::mirror::Ev::Update(upd, _) => {
                            raw.push(HistoryEvent {
                                seq,
                                update: Some(
                                    agent_client_protocol_schema::v1::SessionNotification::new(
                                        sid.clone(),
                                        upd,
                                    ),
                                ),
                                turn_end: None,
                            });
                            seq += 1;
                        }
                        crate::mirror::Ev::TurnEnd(_) => {
                            raw.push(HistoryEvent {
                                seq,
                                update: None,
                                turn_end: Some(agent_client_protocol_schema::v1::StopReason::EndTurn),
                            });
                            seq += 1;
                        }
                    }
                }
            }
        }
        cap_read_only_events(raw)
    })
    .await
    .map_err(|e| FeatureError::Internal {
        message: format!("failed to read external harness transcript: {e}"),
    })?;

    let turns = classify_transcript_events(&bounded_events, &found.id, -1);
    let nonce_hex = generate_random_nonce_hex()?;
    let (system_prompt, user_message, sent_bytes) =
        build_draft_messages(draft_scope, &turns, &nonce_hex).map_err(|_| {
            structured_err(
                400,
                "EMPTY_SESSION",
                "No readable conversation messages to draft from in this external thread.",
                None,
            )
        })?;

    // Record per-field cooldown before dialing out.
    record_draft_cooldown(&cooldown_key);
    let kb = ((sent_bytes + 512) / 1024).max(1);

    let client = build_pinned_client(
        &resolved.parsed_url.host,
        &resolved.addrs,
        SUMMARIZER_TIMEOUT,
        SUMMARIZER_CONNECT_TIMEOUT,
        None,
    )
    .map_err(|_| {
        structured_err(
            502,
            "summarizer_offline_or_timeout",
            "Could not connect to the configured summarizer model.",
            None,
        )
    })?;

    let payload = json!({
        "model": resolved.model,
        "stream": false,
        "messages": [
            { "role": "system", "content": system_prompt },
            { "role": "user", "content": user_message },
        ],
        "temperature": 0.2,
        "max_tokens": draft_scope.max_tokens(),
        "reasoning_effort": "low",
    });

    let mut req_builder = client
        .post(resolved.parsed_url.url.clone())
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(payload.to_string());
    if let Some(ref key) = resolved.api_key {
        req_builder = req_builder.header(reqwest::header::AUTHORIZATION, format!("Bearer {key}"));
    }

    let audit_line = format!(
        "Draft sent ~{kb} KB to {} for {} conversation",
        resolved.destination_label, found.source
    );

    let resp = match req_builder.send().await {
        Ok(r) => r,
        Err(err) => {
            if !err.is_connect() {
                let fail_line = format!(
                    "Draft sent ~{kb} KB to {} for {} conversation; no reply",
                    resolved.destination_label, found.source
                );
                let digest = sha256_hex(
                    format!("{source}\0{external_id}\0{field_name}\0{fail_line}").as_bytes(),
                );
                record_host_draft_audit(&state.state_dir, &source, &external_id, &digest, &fail_line);
            }
            return Err(structured_err(
                502,
                "summarizer_offline_or_timeout",
                "The summarizer model did not respond within 30 seconds or is offline.",
                None,
            ));
        }
    };

    if !resp.status().is_success() {
        let digest = sha256_hex(
            format!("{source}\0{external_id}\0{field_name}\0{audit_line}").as_bytes(),
        );
        record_host_draft_audit(&state.state_dir, &source, &external_id, &digest, &audit_line);
        return Err(structured_err(
            502,
            "summarizer_offline_or_timeout",
            format!(
                "The summarizer model returned HTTP {}; check that the service is running and try again.",
                resp.status().as_u16()
            ),
            None,
        ));
    }

    let bytes = read_body_capped(resp, SUMMARIZER_MAX_RESPONSE_BYTES)
        .await
        .map_err(|_| {
            structured_err(
                502,
                "invalid_model_output",
                "The summarizer returned a response larger than 128 KB or malformed output.",
                None,
            )
        })?;

    let body: Value = serde_json::from_slice(&bytes).map_err(|_| {
        structured_err(
            502,
            "invalid_model_output",
            "The summarizer returned unreadable JSON output. You can retry or edit fields manually.",
            None,
        )
    })?;

    let raw_content = body
        .pointer("/choices/0/message/content")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            structured_err(
                502,
                "invalid_model_output",
                "The summarizer response did not include a message draft. You can retry or edit fields manually.",
                None,
            )
        })?;

    let draft = sanitize_and_parse_draft(raw_content, draft_scope).map_err(|_| {
        structured_err(
            502,
            "invalid_model_output",
            "The summarizer returned unusable draft fields (invalid format or exceeded length limits). You can retry or edit fields manually.",
            None,
        )
    })?;

    let value = match draft_scope {
        DraftScope::Role => draft.role.unwrap_or_default(),
        DraftScope::CoreMission => draft.core_mission.unwrap_or_default(),
        DraftScope::AdditionalInstructions => draft.additional_instructions.unwrap_or_default(),
        DraftScope::All => String::new(),
    };

    let draft_digest = sha256_hex(
        format!("{source}\0{external_id}\0{field_name}\0{value}\0{audit_line}").as_bytes(),
    );
    record_host_draft_audit(
        &state.state_dir,
        &source,
        &external_id,
        &draft_digest,
        &audit_line,
    );

    let masker = privacy_on.then(|| state.safe_share_masker());
    let raw_folder_path = canon_cwd.display().to_string();
    let meta_title = match masker.as_ref() {
        Some(mk) => mk.mask(&found.title).into_owned(),
        None => found.title.clone(),
    };
    let meta_folder_path = match masker.as_ref() {
        Some(mk) => mk.mask_path(&raw_folder_path, false),
        None => raw_folder_path,
    };

    Ok(json!({
        "field": field_name,
        "value": value,
        "ai_drafted_fields": [field_name],
        "draft_digest": draft_digest,
        "source_meta": {
            "source": found.source,
            "kind": found.kind,
            "title": meta_title,
            "folder_path": meta_folder_path,
            "updated_at": crate::rfc3339(found.updated),
        },
        "summarizer_used": true,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RollFromHarnessParams {
    #[serde(default)]
    window: Option<String>,
    source: String,
    external_id: String,
    target_project_id: String,
    working_folder: String,
    #[serde(default)]
    confirm_add_folder: bool,
    #[serde(default)]
    confirm_cross_project: bool,
    #[serde(default)]
    confirm_duplicate_import: bool,
    target_agent_kind: String,
    #[serde(default)]
    target_model: Option<String>,
    name: String,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    mission: String,
    #[serde(default)]
    standing_rules: String,
    #[serde(default)]
    handoff_summary: String,
    #[serde(default)]
    ai_drafted_fields: Option<Value>,
    #[serde(default)]
    draft_digest: Option<String>,
    #[serde(default)]
    mailbox: Option<String>,
}

fn parse_ai_drafted_fields(val: Option<&Value>) -> Result<Option<AiDraftedFields>, FeatureError> {
    let Some(v) = val else { return Ok(None) };
    if v.is_null() {
        return Ok(None);
    }
    if let Some(arr) = v.as_array() {
        let mut out = AiDraftedFields::default();
        for item in arr {
            let s = item.as_str().ok_or_else(|| FeatureError::InvalidInput {
                message: "ai_drafted_fields entries must be strings".into(),
            })?;
            match s {
                "role" => out.role = true,
                "mission" | "core_mission" => out.core_mission = true,
                "standing_rules" | "additional_instructions" => out.additional_instructions = true,
                other => {
                    return Err(FeatureError::InvalidInput {
                        message: format!("unknown ai_drafted_fields entry '{other}'"),
                    });
                }
            }
        }
        return Ok(out.any().then_some(out));
    }
    let parsed: AiDraftedFields =
        serde_json::from_value(v.clone()).map_err(|e| FeatureError::InvalidInput {
            message: format!("invalid ai_drafted_fields: {e}"),
        })?;
    Ok(parsed.any().then_some(parsed))
}

fn resolve_target_agent_spec(
    state: &HostState,
    target_agent_kind: &str,
) -> Result<crate::registry::AgentSpec, FeatureError> {
    let trimmed = target_agent_kind.trim();
    if trimmed.is_empty() {
        return Err(FeatureError::InvalidInput {
            message: "target_agent_kind is required".into(),
        });
    }
    if let Ok(spec) = state.spec_of(&AgentId(trimmed.to_owned())) {
        return Ok(spec);
    }
    let entries = state.registry.entries();
    if let Some(found) = entries
        .into_iter()
        .find(|e| e.kind.key().eq_ignore_ascii_case(trimmed))
    {
        if let Ok(spec) = state.spec_of(&found.id) {
            return Ok(spec);
        }
    }
    Err(FeatureError::InvalidInput {
        message: format!("target harness '{trimmed}' is not registered or enabled"),
    })
}

pub(crate) type HarnessLaunchFuture = Pin<Box<dyn Future<Output = Result<String, FeatureError>> + Send>>;
pub(crate) type HarnessInitSendFuture = Pin<Box<dyn Future<Output = bool> + Send>>;

/// `POST /api/features/roll-agent-preview/agents_roll_from_harness`
pub async fn handle_agents_roll_from_harness(
    state: &Arc<HostState>,
    params: &Value,
) -> Result<Value, FeatureError> {
    execute_roll_from_harness_with_hooks(
        state,
        params,
        |st, provider_id, folder_path, target_model| {
            let st = st.clone();
            let provider_id = provider_id.to_owned();
            let folder_path = folder_path.to_path_buf();
            let target_model = target_model.map(str::to_owned);
            Box::pin(async move {
                let agent_id = AgentId(provider_id);
                let spec = st.spec_of(&agent_id).map_err(|why| FeatureError::InvalidInput {
                    message: format!("target harness '{}': {why}", agent_id.0),
                })?;
                if spec.entry.availability != wire::Availability::Ready {
                    return Err(FeatureError::InvalidInput {
                        message: format!("{} is not ready yet", spec.entry.label),
                    });
                }
                let folder = crate::folder(&folder_path);
                let alias = st
                    .flag_on(wire::devflags::UNIFORM_MEMORY_CAPTURE)
                    .then(|| crate::agents::Alias {
                        chat: crate::memory_capture::mint_pio_session_id(),
                        rewind: None,
                        is_new: true,
                    });
                // Phase 2: start fresh session ONLY — ZERO prompt sent yet!
                let (conn, mut entry) =
                    AgentConnection::start(&spec, &folder, st.clone(), crate::agents::Open::New, alias)
                        .await
                        .map_err(|e| FeatureError::Internal { message: e.0 })?;
                entry.ran_in = st.ran_in_now(&entry.agent);
                st.remember_folder(&folder).await;
                let new_sid = entry.session_id.0.to_string();
                st.transcripts.begin(&new_sid);
                st.add_session(entry, conn).await;
                if crate::memory_capture::is_pio_session(&new_sid) {
                    st.flush_sessions_now().await;
                }
                if let Some(model_id) = target_model {
                    let req = agent_client_protocol_schema::v1::SetSessionConfigOptionRequest::new(
                        SessionId::new(new_sid.clone()),
                        "model",
                        model_id.as_str(),
                    );
                    if let Err(e) = st.set_config_option_offline(req).await {
                        cleanup_failed_roll_session(&st, &SessionId::new(new_sid)).await;
                        return Err(FeatureError::InvalidInput {
                            message: format!("failed to apply target model '{model_id}': {e}"),
                        });
                    }
                }
                Ok(new_sid)
            })
        },
        |st, sid, prompt, meta| {
            let st = st.clone();
            let sid = sid.clone();
            Box::pin(async move { st.send_system_prompt(&sid, prompt, meta).await })
        },
        || {},
    )
    .await
}

pub(crate) async fn execute_roll_from_harness_with_hooks<F, S, B>(
    state: &Arc<HostState>,
    params: &Value,
    launcher: F,
    init_sender: S,
    before_phase3_commit: B,
) -> Result<Value, FeatureError>
where
    F: FnOnce(&Arc<HostState>, &str, &Path, Option<&str>) -> HarnessLaunchFuture,
    S: FnOnce(&Arc<HostState>, &SessionId, String, serde_json::Map<String, Value>) -> HarnessInitSendFuture,
    B: FnOnce(),
{
    let req: RollFromHarnessParams =
        serde_json::from_value(params.clone()).map_err(|e| FeatureError::InvalidInput {
            message: format!("invalid agents_roll_from_harness params: {e}"),
        })?;

    let source = req.source.trim().to_owned();
    let external_id = req.external_id.trim().to_owned();
    if source.is_empty() || external_id.is_empty() {
        return Err(FeatureError::InvalidInput {
            message: "source and external_id are required".into(),
        });
    }

    let clean_role = req
        .role
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    validate_agent_fields(
        &req.name,
        clean_role.as_deref(),
        &req.mission,
        &req.standing_rules,
    )?;
    validate_no_forbidden_controls("handoff_summary", &req.handoff_summary)?;
    let ai_drafted_hint = parse_ai_drafted_fields(req.ai_drafted_fields.as_ref())?;

    let requested_mailbox = req
        .mailbox
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    if let Some(ref mb) = requested_mailbox {
        if !wire::mail::valid_name(mb) {
            return Err(FeatureError::InvalidInput {
                message: "mailbox name must be lowercase letters, digits, and '-' (up to 40 chars)"
                    .into(),
            });
        }
    }

    let requested_model = req
        .target_model
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    // =========================================================================
    // Phase 1: Full Validation (BEFORE starting any session; ZERO locks across `.await`)
    // =========================================================================
    let privacy_on = state.safe_share_on(req.window.as_ref());

    // 1a. Reject Pioneer's own `here` conversations (404).
    let sessions = state.sessions.read().await.clone();
    let here = collect_here_ids(&sessions);
    if here.contains(&external_id) {
        return Err(FeatureError::NotFound {
            message: "external harness conversation not found".into(),
        });
    }

    // 1b. MachineIndex lookup + working_folder canonicalization strictly inside `spawn_blocking`.
    // Check Privacy Mode hiding on the source conversation BEFORE validating `working_folder`
    // so private sources return a uniform `404` without echoing raw paths.
    let projects_snap = state.workspace.lock().unwrap().store.projects.clone();
    let machine = state.machine.clone();
    let state_dir_for_scan = state.state_dir.clone();
    let src_lookup = source.clone();
    let ext_lookup = external_id.clone();
    let wf_raw = req.working_folder.trim().to_owned();
    let (found, wf_canon, wf_places) = tokio::task::spawn_blocking(move || {
        let found = {
            let mut m = machine.lock().unwrap();
            m.refresh(false);
            m.get(&src_lookup, &ext_lookup)
        }
        .filter(|f| f.terminal.is_none())
        .ok_or_else(|| FeatureError::NotFound {
            message: "external harness conversation not found".into(),
        })?;

        let found_canon = found
            .cwd
            .canonicalize()
            .unwrap_or_else(|_| crate::sandbox::resolve_path_strict(&found.cwd));
        if is_secret_root_path(&state_dir_for_scan, &found_canon) {
            return Err(structured_err(
                403,
                "FORBIDDEN_SECRET_ROOT",
                "Cannot import a conversation from a protected system or secret directory.",
                None,
            ));
        }
        let found_places = places_for_canonical_path(&found_canon);
        let found_place_refs: Vec<&str> = found_places.iter().map(String::as_str).collect();
        if privacy_on && wire::safeshare::private_of(&projects_snap, None, &found_place_refs) {
            return Err(FeatureError::NotFound {
                message: "external harness conversation not found".into(),
            });
        }

        if wf_raw.is_empty() {
            return Err(FeatureError::InvalidInput {
                message: "working_folder is required".into(),
            });
        }
        let wf_canon = Path::new(&wf_raw).canonicalize().map_err(|_| {
            FeatureError::InvalidInput {
                message: if privacy_on {
                    "working_folder does not exist".into()
                } else {
                    format!("working_folder does not exist: {wf_raw}")
                },
            }
        })?;
        if !wf_canon.is_dir() {
            return Err(FeatureError::InvalidInput {
                message: if privacy_on {
                    "working_folder is not a directory".into()
                } else {
                    format!("working_folder is not a directory: {}", wf_canon.display())
                },
            });
        }
        if is_secret_root_path(&state_dir_for_scan, &wf_canon) {
            return Err(structured_err(
                403,
                "FORBIDDEN_SECRET_ROOT",
                "Working folder targets a protected system or secret directory.",
                None,
            ));
        }
        let wf_places = places_for_canonical_path(&wf_canon);
        Ok((found, wf_canon, wf_places))
    })
    .await
    .map_err(|e| FeatureError::Internal {
        message: format!("harness validation failed: {e}"),
    })??;
    let wf_canon_str = wf_canon.display().to_string();

    // 1c. Duplicate import check, draft_digest verification, and handoff Token Max check.
    let store_snap = load_roll_store(&state.state_dir)?;
    if let Some(ref raw_digest) = req.draft_digest {
        let trimmed = raw_digest.trim();
        if !trimmed.is_empty()
            && !has_matching_host_draft_audit(&store_snap, &source, &external_id, trimmed)
        {
            return Err(FeatureError::Conflict {
                code: Some("DRAFT_DIGEST_MISMATCH".into()),
                message: "The submitted draft digest does not match any host-recorded draft for this conversation.".into(),
            });
        }
    }
    let clamped_token_max = clamp_token_max(store_snap.settings.token_max as i64);
    validate_handoff_size(&req.handoff_summary, clamped_token_max)?;
    let already_rolled = store_snap.agents.iter().any(|a| {
        a.imported_from
            .as_ref()
            .is_some_and(|imp| imp.source == source && imp.external_id == external_id)
    });
    if already_rolled && !req.confirm_duplicate_import {
        return Err(FeatureError::Conflict {
            code: Some("ALREADY_ROLLED".into()),
            message: "This external conversation has already been rolled into an Agent; confirm duplicate import to create another.".into(),
        });
    }

    // 1d. Target harness readiness and allowed model validation.
    let spec = resolve_target_agent_spec(state, &req.target_agent_kind)?;
    if spec.entry.availability != wire::Availability::Ready {
        return Err(FeatureError::InvalidInput {
            message: format!("{} is not ready or available", spec.entry.label),
        });
    }
    if let Some(ref model_id) = requested_model {
        let allowed = state.allowed_models_for(&spec.entry.id);
        if !allowed.iter().any(|m| m.id == *model_id) {
            return Err(FeatureError::InvalidInput {
                message: format!(
                    "model '{model_id}' is not in the allowed model list for '{}'",
                    spec.entry.id.0
                ),
            });
        }
    }

    // 1e. Target project & folder boundary checks (private, ancestor-of-private, cross-project, unheld).
    let (already_held_by_target, _target_is_private) = {
        let w = state.workspace.lock().unwrap();
        let projects = &w.store.projects;

        let target_project = projects
            .iter()
            .find(|p| p.id == req.target_project_id)
            .ok_or_else(|| FeatureError::NotFound {
                message: format!("target project '{}' not found", req.target_project_id),
            })?;
        if w.store.deleted.iter().any(|d| d == &req.target_project_id) {
            return Err(FeatureError::NotFound {
                message: format!("target project '{}' was deleted", req.target_project_id),
            });
        }
        if privacy_on && target_project.private {
            return Err(FeatureError::Denied {
                message: "cannot roll into a private project while Privacy Mode is ON".into(),
            });
        }

        let wf_place_refs: Vec<&str> = wf_places.iter().map(String::as_str).collect();
        let wf_in_private = wire::safeshare::private_of(projects, None, &wf_place_refs);
        if privacy_on && wf_in_private {
            return Err(FeatureError::Denied {
                message: "cannot use a private folder while Privacy Mode is ON".into(),
            });
        }

        let already_held = wf_place_refs.iter().any(|pl| target_project.holds(pl));
        let ancestor_of_private = is_ancestor_of_private_project(projects, &wf_canon_str);

        if !target_project.private {
            if wf_in_private || ancestor_of_private {
                return Err(structured_err(
                    403,
                    "PRIVATE_FOLDER_BOUNDARY",
                    "Cannot attach a private folder or an ancestor of a private project's folder to a public Project.",
                    None,
                ));
            }
            let other_public_holder = projects.iter().any(|p| {
                !p.private
                    && p.id != target_project.id
                    && wf_place_refs.iter().any(|pl| p.holds(pl))
            });
            if other_public_holder && !req.confirm_cross_project {
                return Err(FeatureError::Conflict {
                    code: Some("CROSS_PROJECT_CONFIRM_REQUIRED".into()),
                    message: "This folder already belongs to another Project; confirm cross-project attachment to continue.".into(),
                });
            }
        } else {
            let other_holder = projects.iter().any(|p| {
                p.id != target_project.id && wf_place_refs.iter().any(|pl| p.holds(pl))
            });
            if other_holder && !req.confirm_cross_project {
                return Err(FeatureError::Conflict {
                    code: Some("CROSS_PROJECT_CONFIRM_REQUIRED".into()),
                    message: "This folder already belongs to another Project; confirm cross-project attachment to continue.".into(),
                });
            }
        }

        if !already_held && !req.confirm_add_folder {
            return Err(FeatureError::Conflict {
                code: Some("FOLDER_CONFIRM_REQUIRED".into()),
                message: "Confirm adding this folder to the target Project before rolling.".into(),
            });
        }

        (already_held, target_project.private)
    };

    // 1f. Fresh-mailbox-only pre-check (never hijack any already-held legacy or Agent mailbox).
    if let Some(ref mb) = requested_mailbox {
        let taken_in_mail = state.mail.lock().unwrap().holder(mb).is_some();
        let taken_in_store = store_snap
            .agents
            .iter()
            .any(|a| a.mailbox.as_deref() == Some(mb.as_str()));
        if taken_in_mail || taken_in_store {
            return Err(FeatureError::Conflict {
                code: Some("MAILBOX_TAKEN".into()),
                message: format!(
                    "mailbox '{mb}' is already in use; choose a fresh mailbox name or absorb an existing mailbox via Merge mailboxes"
                ),
            });
        }
    }

    // =========================================================================
    // Phase 2: Async Session Start ONLY (ZERO std mutexes held; ZERO prompt sent yet!)
    // =========================================================================
    let new_sid = launcher(
        state,
        &spec.entry.id.0,
        &wf_canon,
        requested_model.as_deref(),
    )
    .await?;
    let new_sid_typed = SessionId::new(new_sid.clone());
    state.rename(&new_sid_typed, Some(req.name.trim().to_owned())).await;

    // Test hook allowing deterministic race injection between Phase 2 and Phase 3.
    before_phase3_commit();

    // =========================================================================
    // Phase 3: Locked Commit, Deterministic Rollback & Post-Commit Seed
    // Global lock order: mail_lock -> HostState.mail -> FEATURE_STORE_LOCK -> ROLLING_AGENTS
    // ZERO `.await` while holding `HostState.mail`!
    // =========================================================================
    let now = crate::now_rfc3339();
    let now_ms = crate::workspace::now_ms();
    let (rh, mh, uh) = compute_instruction_hashes(
        clean_role.as_deref(),
        &req.mission,
        &req.standing_rules,
    );
    let project_first = state.flag_on(wire::devflags::PROJECT_FIRST_WORKSPACES);

    let commit_res: Result<(AgentRecord, Option<String>, Option<HostToPage>, bool), FeatureError> = {
        let _mail_gate = state.mail_lock.lock().await;
        let mut r = state.mail.lock().unwrap();

        // Re-check mailbox availability under `mail_lock -> HostState.mail` (catches Phase 1->3 race!).
        if let Some(ref mb) = requested_mailbox {
            if r.holder(mb).is_some() {
                Err(FeatureError::Conflict {
                    code: Some("MAILBOX_TAKEN".into()),
                    message: format!("mailbox '{mb}' was taken before commit completed"),
                })
            } else {
                Ok(())
            }
        } else {
            Ok(())
        }
        .and_then(|()| {
            // Re-verify target project existence AND private/ancestor folder boundary right before
            // mutating RollStore/Mail/Workspace (closes Phase 1 -> Phase 3 workspace race).
            {
                let w = state.workspace.lock().unwrap();
                let projects = &w.store.projects;
                let target_project = projects
                    .iter()
                    .find(|p| p.id == req.target_project_id)
                    .ok_or_else(|| FeatureError::NotFound {
                        message: format!("target project '{}' no longer exists", req.target_project_id),
                    })?;
                let wf_place_refs: Vec<&str> = wf_places.iter().map(String::as_str).collect();
                let wf_in_private = wire::safeshare::private_of(projects, None, &wf_place_refs);
                let ancestor_of_private = is_ancestor_of_private_project(projects, &wf_canon_str);
                if privacy_on && (target_project.private || wf_in_private) {
                    return Err(FeatureError::Denied {
                        message: "cannot commit roll into a private project or folder while Privacy Mode is ON".into(),
                    });
                }
                if !target_project.private && (wf_in_private || ancestor_of_private) {
                    return Err(structured_err(
                        403,
                        "PRIVATE_FOLDER_BOUNDARY",
                        "Cannot attach a private folder or an ancestor of a private project's folder to a public Project.",
                        None,
                    ));
                }
            }

            let (created_agent, host_audit_line) = update_roll_store(&state.state_dir, |store| {
                if !req.confirm_duplicate_import
                    && store.agents.iter().any(|a| {
                        a.imported_from.as_ref().is_some_and(|imp| {
                            imp.source == source && imp.external_id == external_id
                        })
                    })
                {
                    return Err(FeatureError::Conflict {
                        code: Some("ALREADY_ROLLED".into()),
                        message: "This external conversation has already been rolled into an Agent.".into(),
                    });
                }
                if let Some(ref mb) = requested_mailbox {
                    if store
                        .agents
                        .iter()
                        .any(|a| a.mailbox.as_deref() == Some(mb.as_str()))
                    {
                        return Err(FeatureError::Conflict {
                            code: Some("MAILBOX_TAKEN".into()),
                            message: format!("mailbox '{mb}' is already assigned to another agent"),
                        });
                    }
                }
                let audit_line = lookup_host_draft_audit(
                    store,
                    &source,
                    &external_id,
                    req.draft_digest.as_deref(),
                );
                let rec = AgentRecord {
                    agent_id: mint_agent_id(),
                    name: req.name.trim().to_owned(),
                    icon: None,
                    role: clean_role.clone(),
                    core_mission: req.mission.clone(),
                    additional_instructions: req.standing_rules.clone(),
                    instructions_revision: 1,
                    last_rolled_role_hash: rh.clone(),
                    last_rolled_mission_hash: mh.clone(),
                    last_rolled_rules_hash: uh.clone(),
                    ai_drafted_fields: ai_drafted_hint,
                    folder: Some(wf_canon_str.clone()),
                    mailbox: requested_mailbox.clone(),
                    merged_history_handles: Vec::new(),
                    default_provider: Some(spec.entry.id.0.clone()),
                    status: AgentStatus::Active,
                    active_session_id: Some(new_sid.clone()),
                    team_mgmt_session_id: None,
                    reports_to: feat_roll::ReportsTo::Unplaced,
                    sessions: vec![AgentSessionRef {
                        session_id: new_sid.clone(),
                        folder: wf_canon_str.clone(),
                        memory_id: None,
                        provider: spec.entry.id.0.clone(),
                        title: req.name.trim().to_owned(),
                        attached_at: now.clone(),
                        rolled_from_session_id: None,
                        session_role: Some("operations".into()),
                    }],
                    imported_from: Some(HarnessOrigin {
                        source: found.source.to_owned(),
                        external_id: found.id.clone(),
                        imported_at: now.clone(),
                    }),
                    is_supervisor: false,
                    is_independent_reviewer: false,
                    team_id: None,
                    owns_summary: String::new(),
                    consult_me_for: String::new(),
                    canvas_stage: None,
                    created_at: now.clone(),
                    updated_at: now.clone(),
                };
                store.agents.push(rec.clone());
                Ok((rec, audit_line))
            })?;

            // Create fresh owned mailbox atomically inside the same locked commit.
            let mut mail_dirty = false;
            if let Some(ref mb) = created_agent.mailbox {
                let m = Mailbox {
                    name: mb.clone(),
                    chat: new_sid.clone(),
                    aliases: Vec::new(),
                    since: crate::rfc3339_ms(now_ms),
                    since_ms: now_ms,
                    alias_since_ms: BTreeMap::new(),
                    alias_origin_folder: BTreeMap::new(),
                    owner_agent_id: Some(created_agent.agent_id.clone()),
                    paused: false,
                };
                r.save_mailbox(&m);
                r.mailboxes.push(m);
                mail_dirty = true;
            }

            // Commit `ProjectOp::AddFolder` (if confirmed) and `ProjectOp::AddChat` cleanly.
            let projects_msg = {
                let mut w = state.workspace.lock().unwrap();
                let mut changed = false;
                if !already_held_by_target && req.confirm_add_folder {
                    let add_folder = ProjectOp::AddFolder {
                        id: req.target_project_id.clone(),
                        path: wf_canon_str.clone(),
                    };
                    changed |= w.store.apply_for(&add_folder, &|_| Vec::new(), project_first);
                }
                let add_chat = ProjectOp::AddChat {
                    id: req.target_project_id.clone(),
                    session_id: new_sid.clone(),
                    folder: wf_canon_str.clone(),
                };
                let places_clone = wf_places.clone();
                changed |= w.store.apply_for(&add_chat, &|_| places_clone.clone(), project_first);
                if changed {
                    w.save();
                }
                changed.then(|| {
                    HostToPage::Projects(wire::Projects {
                        projects: w.store.projects.clone(),
                    })
                })
            };

            Ok((created_agent, host_audit_line, projects_msg, mail_dirty))
        })
    };

    // Deterministic rollback on ANY Phase 3 failure: zero prompt was ever sent!
    let (created_agent, host_audit_line, projects_msg, mail_dirty) = match commit_res {
        Ok(ok) => ok,
        Err(err) => {
            cleanup_failed_roll_session(state, &new_sid_typed).await;
            return Err(err);
        }
    };

    // Post-commit notifications (all locks dropped).
    if let Some(msg) = projects_msg {
        let _ = state.to_page.send(msg);
    }
    if mail_dirty {
        if let Some(mb) = created_agent.mailbox.as_deref() {
            if let Some(f) = state.mail_folder_rw() {
                let _ = std::fs::create_dir_all(f.join(format!("to-{mb}")));
                mail::readme_add(f, mb, &created_agent.name);
            }
        }
        state.mail_changed();
    }

    // Copy the host's own recorded draft-time audit entry into the new Agent's first chat.
    let audit_line_copied = if let Some(ref line) = host_audit_line {
        state.record_display_notice(
            &new_sid_typed,
            format!("{line}\n"),
            wire::system_notice_meta("draft_audit", "gateway"),
        );
        true
    } else {
        false
    };

    // ONLY AFTER commit: inject Roll #1 Handoff Seed with fresh 128-bit random nonce!
    let nonce_hex = generate_random_nonce_hex()?;
    let init_prompt = build_roll_init_prompt(
        created_agent.role.as_deref(),
        &created_agent.core_mission,
        &created_agent.additional_instructions,
        &req.handoff_summary,
        &nonce_hex,
    );
    let mut init_meta = serde_json::Map::new();
    init_meta.insert(
        "agentChat".into(),
        json!({
            "rollInit": true,
            "agentId": created_agent.agent_id,
            "importedFrom": created_agent.imported_from,
            "aiDraftedFields": created_agent.ai_drafted_fields,
        }),
    );
    let init_prompt_sent = init_sender(state, &new_sid_typed, init_prompt, init_meta).await;

    Ok(json!({
        "agent": created_agent,
        "new_session_id": new_sid,
        "mailbox": created_agent.mailbox,
        "imported_from": created_agent.imported_from,
        "audit_line_copied": audit_line_copied,
        "audit_line": host_audit_line,
        "init_prompt_sent": init_prompt_sent,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::roll_adapter::canonical_folder_str;
    use crate::features::tests::test_state;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn make_session(sid: &str, folder: &Path, provider: &str) -> SessionEntry {
        serde_json::from_value(json!({
            "session_id": sid,
            "agent": provider,
            "kind": "codex",
            "folder": crate::folder(folder),
            "title": format!("Session {sid}"),
            "state": wire::SessionState::Idle,
            "updated_at": crate::now_rfc3339(),
        }))
        .unwrap()
    }

    fn make_found(
        source: &'static str,
        id: &str,
        kind: wire::AgentKind,
        title: &str,
        cwd: PathBuf,
        path: Option<PathBuf>,
        terminal: Option<&'static str>,
    ) -> crate::machine::Found {
        crate::machine::Found {
            id: id.to_owned(),
            kind,
            source,
            title: title.to_owned(),
            cwd,
            updated: 1_766_000_000,
            resumable: true,
            note: None,
            open_elsewhere: false,
            elsewhere: None,
            path,
            terminal,
            ran_in: None,
        }
    }

    async fn spawn_http_mock<F>(handler: F) -> (u16, tokio::task::JoinHandle<()>)
    where
        F: Fn(String, String) -> (u16, Vec<(String, String)>, Vec<u8>) + Send + Sync + 'static,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handler = Arc::new(handler);
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let h = handler.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let mut header_end = None;
                    let mut content_len = 0usize;
                    loop {
                        let Ok(n) = sock.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                header_end = Some(pos + 4);
                                let hdr_str = String::from_utf8_lossy(&buf[..pos]);
                                for line in hdr_str.lines() {
                                    if let Some(rest) = line
                                        .to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                    {
                                        content_len = rest.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                        if let Some(he) = header_end {
                            if buf.len() >= he + content_len {
                                break;
                            }
                        }
                    }
                    let req_head = header_end
                        .map(|he| String::from_utf8_lossy(&buf[..he]).to_string())
                        .unwrap_or_default();
                    let req_body = header_end
                        .map(|he| String::from_utf8_lossy(&buf[he..]).to_string())
                        .unwrap_or_default();
                    let (status, extra_headers, resp_body) = h(req_head, req_body);
                    let mut resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n",
                        resp_body.len()
                    );
                    for (k, v) in extra_headers {
                        resp.push_str(&format!("{k}: {v}\r\n"));
                    }
                    resp.push_str("\r\n");
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.write_all(&resp_body).await;
                });
            }
        });
        (port, task)
    }

    #[tokio::test]
    async fn harness_conversations_list_omits_here_secret_roots_private_and_flags_already_rolled() {
        let root = std::env::temp_dir().join(format!(
            "roll-harness-list-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let state_dir = root.join("state");
        let work_pub = root.join("work/pub-repo");
        let work_priv = root.join("work/priv-repo");
        let secret_dir = state_dir.join("nested-secret");
        std::fs::create_dir_all(&secret_dir).unwrap();
        std::fs::create_dir_all(&work_pub).unwrap();
        std::fs::create_dir_all(&work_priv).unwrap();

        let mut flags = wire::DevFlags::default_on_with(&[]);
        flags.set_prototype(feat_roll::FLAG, true);
        let state = test_state(&state_dir, flags);

        {
            let mut w = state.workspace.lock().unwrap();
            w.store.projects.push(wire::Project {
                id: "proj-pub".into(),
                name: "Public".into(),
                folders: vec![canonical_folder_str(&work_pub.display().to_string())],
                private: false,
                ..Default::default()
            });
            w.store.projects.push(wire::Project {
                id: "proj-priv".into(),
                name: "Secret".into(),
                folders: vec![canonical_folder_str(&work_priv.display().to_string())],
                private: true,
                ..Default::default()
            });
            w.store.windows.insert(
                "w-priv".into(),
                crate::workspace::WindowEntry {
                    tabs: vec![],
                    active: String::new(),
                    used: 1,
                    seen: 1,
                    safe_share: true,
                },
            );
        }
        state
            .sessions
            .write()
            .await
            .push(make_session("ext-here", &work_pub, "codex"));

        // Seed an already-rolled agent matching ("claude-code", "ext-rolled").
        update_roll_store(&state_dir, |store| {
            let mut rec = feat_roll::create_agent_record(
                "Rolled Bot".into(),
                None,
                String::new(),
                String::new(),
                Some(canonical_folder_str(&work_pub.display().to_string())),
                None,
                Some("codex".into()),
                crate::now_rfc3339(),
            )?;
            rec.imported_from = Some(HarnessOrigin {
                source: "claude-code".into(),
                external_id: "ext-rolled".into(),
                imported_at: crate::now_rfc3339(),
            });
            store.agents.push(rec);
            Ok(())
        })
        .unwrap();

        let claude_kind = wire::AgentKind::of("claude");
        state.machine.lock().unwrap().set_found_for_test(vec![
            make_found("claude-code", "ext-here", claude_kind, "Already in Pioneer", work_pub.clone(), None, None),
            make_found("claude-code", "ext-secret", claude_kind, "In state dir", secret_dir.clone(), None, None),
            make_found("claude-code", "ext-priv", claude_kind, "Private Secret Thread", work_priv.clone(), None, None),
            make_found("claude-code", "ext-rolled", claude_kind, "Previously Rolled", work_pub.clone(), None, None),
            make_found("claude-code", "ext-fresh", claude_kind, "Fresh Public Thread", work_pub.clone(), None, None),
            make_found("claude-code", "ext-term", claude_kind, "Non-interactive run", work_pub.clone(), None, Some("terminal")),
        ]);

        // Privacy Mode OFF: omits here, secret_root, terminal -> leaves 3 rows (priv, rolled, fresh).
        let off = handle_harness_conversations_list(&state, &json!({}))
            .await
            .unwrap();
        assert_eq!(off["total"], 3);
        let rows = off["rows"].as_array().unwrap();
        assert!(rows.iter().any(|r| r["external_id"] == "ext-priv" && r["in_private_project"] == true));
        assert!(rows.iter().any(|r| r["external_id"] == "ext-rolled" && r["already_rolled"] == true));
        assert!(rows.iter().any(|r| r["external_id"] == "ext-fresh" && r["already_rolled"] == false && r["matching_project_id"] == "proj-pub"));
        assert!(!rows.iter().any(|r| r["external_id"] == "ext-here"));
        assert!(!rows.iter().any(|r| r["external_id"] == "ext-secret"));
        assert!(!rows.iter().any(|r| r["external_id"] == "ext-term"));

        // Privacy Mode ON (`window: "w-priv"`): filters out private BEFORE counting -> total == 2!
        let on = handle_harness_conversations_list(&state, &json!({ "window": "w-priv" }))
            .await
            .unwrap();
        assert_eq!(on["total"], 2);
        let on_rows = on["rows"].as_array().unwrap();
        assert!(!on_rows.iter().any(|r| r["external_id"] == "ext-priv"));
        for r in on_rows {
            let ext = r["external_id"].as_str().unwrap();
            assert!(!r["title"].as_str().unwrap().contains(ext));
            assert!(!r["folder_display"].as_str().unwrap().contains(ext));
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn agents_draft_from_harness_enforces_fingerprint_here_secret_per_field_cooldown_bounds_and_audit() {
        let _serial = super::super::roll_draft::draft_test_lock().lock().await;
        let root = std::env::temp_dir().join(format!(
            "roll-harness-draft-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let state_dir = root.join("state");
        let work_pub = root.join("work/pub-repo");
        let ext_dir = root.join("external-claude");
        let secret_dir = state_dir.join("secret-sub");
        std::fs::create_dir_all(&secret_dir).unwrap();
        std::fs::create_dir_all(&work_pub).unwrap();
        std::fs::create_dir_all(&ext_dir).unwrap();

        // Write a large external JSONL transcript (> 1 MB) to verify spawn_blocking bounding + read-only mtime.
        let jsonl_path = ext_dir.join("ext-1.jsonl");
        let mut big = String::new();
        let cwd_str = work_pub.display().to_string();
        big.push_str(&format!(
            "{{\"type\":\"user\",\"cwd\":{cwd_str:?},\"message\":{{\"content\":\"You are the release engineer. Always run tests before tagging.\"}}}}\n"
        ));
        let filler = "x".repeat(4_000);
        for i in 0..300 {
            big.push_str(&format!(
                "{{\"type\":\"assistant\",\"cwd\":{cwd_str:?},\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Step {i}: {filler}\"}}]}}}}\n"
            ));
        }
        big.push_str(&format!(
            "{{\"type\":\"user\",\"cwd\":{cwd_str:?},\"message\":{{\"content\":\"Never force push main.\"}}}}\n"
        ));
        std::fs::write(&jsonl_path, &big).unwrap();
        let dir_mtime_before = std::fs::metadata(&ext_dir).unwrap().modified().unwrap();
        let file_mtime_before = std::fs::metadata(&jsonl_path).unwrap().modified().unwrap();

        // Mock summarizer returning exact field JSON based on requested schema in system prompt.
        let sent_sizes = Arc::new(Mutex::new(Vec::<usize>::new()));
        let ss_clone = sent_sizes.clone();
        let (sum_port, sum_task) = spawn_http_mock(move |_head, body| {
            ss_clone.lock().unwrap().push(body.len());
            let content = if body.contains(r#"\"role\": string"#) {
                r#"{"role":"Release Engineer"}"#
            } else if body.contains(r#"\"core_mission\": string"#) {
                r#"{"core_mission":"Keep every release clean and tested."}"#
            } else {
                r#"{"additional_instructions":"Always run tests before tagging.\nNever force push main."}"#
            };
            let out = json!({
                "choices": [{ "message": { "content": content } }]
            })
            .to_string()
            .into_bytes();
            (200, vec![("Content-Type".into(), "application/json".into())], out)
        })
        .await;

        let sum_url = format!("http://127.0.0.1:{sum_port}/v1/chat/completions");
        let dl_payload = json!({
            "list": 2,
            "rev": 1,
            "settings": {
                "models.summarizer": {
                    "value": {
                        "protocol": "chat",
                        "url": sum_url,
                        "model": "qwen3.5:4b",
                        "key_env": "",
                    }
                }
            }
        })
        .to_string();
        let (dl_port, dl_task) = spawn_http_mock(move |_head, _body| {
            (
                200,
                vec![("Content-Type".into(), "application/json".into())],
                dl_payload.clone().into_bytes(),
            )
        })
        .await;

        let mut flags = wire::DevFlags::default_on_with(&[]);
        flags.set_prototype(feat_roll::FLAG, true);
        let mut raw_state = Arc::try_unwrap(test_state(&state_dir, flags))
            .ok()
            .expect("unique Arc");
        let dl_url = format!("http://127.0.0.1:{dl_port}");
        raw_state.memory_store = crate::memory::Memory::starting(Some(&dl_url));
        let state = Arc::new(raw_state);

        state
            .sessions
            .write()
            .await
            .push(make_session("ext-here", &work_pub, "codex"));

        let claude_kind = wire::AgentKind::of("claude");
        state.machine.lock().unwrap().set_found_for_test(vec![
            make_found("claude-code", "ext-1", claude_kind, "Release Thread", work_pub.clone(), Some(jsonl_path.clone()), None),
            make_found("claude-code", "ext-here", claude_kind, "Pioneer Own", work_pub.clone(), Some(jsonl_path.clone()), None),
            make_found("claude-code", "ext-sec", claude_kind, "Secret Root", secret_dir.clone(), Some(jsonl_path.clone()), None),
        ]);

        // Fetch standalone summarizer status (no session_id needed for Roll from Harness).
        let status = super::super::roll_draft::handle_summarizer_status_with_env(
            &state,
            &json!({}),
            &|_| None,
        )
        .await
        .unwrap();
        assert_eq!(status["available"], true);
        let fp = status["destination_fingerprint"].as_str().unwrap().to_owned();

        // 1. Fingerprint mismatch -> 409 SUMMARIZER_CHANGED
        let err = handle_agents_draft_from_harness_with_env(
            &state,
            &json!({
                "source": "claude-code",
                "external_id": "ext-1",
                "field": "role",
                "destination_fingerprint": "deadbeef",
            }),
            &|_| None,
        )
        .await
        .unwrap_err();
        assert_eq!(err.http_status(), 409);
        assert!(err.to_string().contains("SUMMARIZER_CHANGED"));

        // 2. Invalid field -> 400
        let err = handle_agents_draft_from_harness_with_env(
            &state,
            &json!({
                "source": "claude-code",
                "external_id": "ext-1",
                "field": "all",
                "destination_fingerprint": fp,
            }),
            &|_| None,
        )
        .await
        .unwrap_err();
        assert_eq!(err.http_status(), 400);

        // 3. `here` ID -> 404
        let err = handle_agents_draft_from_harness_with_env(
            &state,
            &json!({
                "source": "claude-code",
                "external_id": "ext-here",
                "field": "role",
                "destination_fingerprint": fp,
            }),
            &|_| None,
        )
        .await
        .unwrap_err();
        assert_eq!(err.http_status(), 404);

        // 4. Secret root -> 403 FORBIDDEN_SECRET_ROOT
        let err = handle_agents_draft_from_harness_with_env(
            &state,
            &json!({
                "source": "claude-code",
                "external_id": "ext-sec",
                "field": "role",
                "destination_fingerprint": fp,
            }),
            &|_| None,
        )
        .await
        .unwrap_err();
        assert_eq!(err.http_status(), 403);
        assert!(err.to_string().contains("FORBIDDEN_SECRET_ROOT"));

        // 5. Per-field cooldown keyed on "{source}:{external_id}:{field}":
        //    Sequential `role` -> `mission` -> `standing_rules` within 2s ALL SUCCEED!
        super::super::roll_draft::clear_draft_cooldowns_for_test();
        let d_role = handle_agents_draft_from_harness_with_env(
            &state,
            &json!({
                "source": "claude-code",
                "external_id": "ext-1",
                "field": "role",
                "destination_fingerprint": fp,
            }),
            &|_| None,
        )
        .await
        .unwrap();
        assert_eq!(d_role["field"], "role");
        assert_eq!(d_role["value"], "Release Engineer");
        assert_eq!(d_role["ai_drafted_fields"], json!(["role"]));
        assert_eq!(d_role["summarizer_used"], true);

        let d_mission = handle_agents_draft_from_harness_with_env(
            &state,
            &json!({
                "source": "claude-code",
                "external_id": "ext-1",
                "field": "mission",
                "destination_fingerprint": fp,
            }),
            &|_| None,
        )
        .await
        .unwrap();
        assert_eq!(d_mission["field"], "mission");
        assert_eq!(d_mission["value"], "Keep every release clean and tested.");

        let d_rules = handle_agents_draft_from_harness_with_env(
            &state,
            &json!({
                "source": "claude-code",
                "external_id": "ext-1",
                "field": "standing_rules",
                "destination_fingerprint": fp,
            }),
            &|_| None,
        )
        .await
        .unwrap();
        assert_eq!(d_rules["field"], "standing_rules");
        assert!(d_rules["value"].as_str().unwrap().contains("Never force push main."));

        // Immediate duplicate `role` -> `role` hits 429 RATE_LIMITED!
        let dup_err = handle_agents_draft_from_harness_with_env(
            &state,
            &json!({
                "source": "claude-code",
                "external_id": "ext-1",
                "field": "role",
                "destination_fingerprint": fp,
            }),
            &|_| None,
        )
        .await
        .unwrap_err();
        assert_eq!(dup_err.http_status(), 429);
        assert!(dup_err.to_string().contains("RATE_LIMITED"));

        // Verify bounded payload (far below the >1.2 MB raw JSONL!) and durable audit log.
        for sz in sent_sizes.lock().unwrap().iter() {
            assert!(*sz < 32_768, "payload to summarizer must stay tightly bounded (got {sz})");
        }
        let store = load_roll_store(&state_dir).unwrap();
        assert!(
            store.activity_log.iter().any(|e| {
                e.kind == "harness_draft_audit"
                    && e.source.as_deref() == Some("claude-code")
                    && e.external_id.as_deref() == Some("ext-1")
                    && e.message.starts_with("Draft sent ~")
                    && e.message.contains("for claude-code conversation")
            }),
            "expected durable host-owned draft audit in RollStore.activity_log"
        );

        // External harness directory & file mtimes strictly unchanged!
        assert_eq!(std::fs::metadata(&ext_dir).unwrap().modified().unwrap(), dir_mtime_before);
        assert_eq!(std::fs::metadata(&jsonl_path).unwrap().modified().unwrap(), file_mtime_before);

        sum_task.abort();
        dl_task.abort();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn agents_roll_from_harness_enforces_boundaries_models_race_rollback_and_host_audit() {
        let root = std::env::temp_dir().join(format!(
            "roll-harness-exec-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let state_dir = root.join("state");
        let work_parent = root.join("work");
        let work_pub_a = work_parent.join("pub-a");
        let work_pub_b = work_parent.join("pub-b");
        let work_unheld = work_parent.join("unheld");
        let work_priv_parent = root.join("priv-parent");
        let work_priv_a = work_priv_parent.join("priv-a");
        let work_priv_b = root.join("priv-b");
        let ext_dir = root.join("ext-harness-dir");
        for d in [
            &state_dir,
            &work_pub_a,
            &work_pub_b,
            &work_unheld,
            &work_priv_a,
            &work_priv_b,
            &ext_dir,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        let ext_mtime_before = std::fs::metadata(&ext_dir).unwrap().modified().unwrap();

        let mut flags = wire::DevFlags::default_on_with(&[]);
        flags.set_prototype(feat_roll::FLAG, true);
        let mut raw_state = Arc::try_unwrap(test_state(&state_dir, flags))
            .ok()
            .expect("unique Arc");
        // Seed a ready registry harness ("codex") with allowed models.
        let mut reg = crate::registry::AgentRegistry::starting(&root, &state_dir, false, &wire::DevFlags::none());
        if let Some(spec) = reg.specs.iter_mut().find(|s| s.entry.id.0 == "codex") {
            spec.entry.availability = wire::Availability::Ready;
        }
        raw_state.registry = reg;
        let state = Arc::new(raw_state);
        state.set_agent_models_for_test(
            AgentId("codex".into()),
            vec![wire::ModeInfo {
                id: "gpt-5.3-codex".into(),
                name: "GPT-5.3 Codex".into(),
                description: None,
            }],
        );

        let pub_a_s = canonical_folder_str(&work_pub_a.display().to_string());
        let pub_b_s = canonical_folder_str(&work_pub_b.display().to_string());
        let unheld_s = canonical_folder_str(&work_unheld.display().to_string());
        let priv_parent_s = canonical_folder_str(&work_priv_parent.display().to_string());
        let priv_a_s = canonical_folder_str(&work_priv_a.display().to_string());
        let priv_b_s = canonical_folder_str(&work_priv_b.display().to_string());

        {
            let mut w = state.workspace.lock().unwrap();
            w.store.projects.push(wire::Project {
                id: "proj-pub-a".into(),
                name: "Pub A".into(),
                folders: vec![pub_a_s.clone()],
                private: false,
                ..Default::default()
            });
            w.store.projects.push(wire::Project {
                id: "proj-pub-b".into(),
                name: "Pub B".into(),
                folders: vec![pub_b_s.clone()],
                private: false,
                ..Default::default()
            });
            w.store.projects.push(wire::Project {
                id: "proj-priv-a".into(),
                name: "Priv A".into(),
                folders: vec![priv_a_s.clone()],
                private: true,
                ..Default::default()
            });
            w.store.projects.push(wire::Project {
                id: "proj-priv-b".into(),
                name: "Priv B".into(),
                folders: vec![priv_b_s.clone()],
                private: true,
                ..Default::default()
            });
        }

        let claude_kind = wire::AgentKind::of("claude");
        state.machine.lock().unwrap().set_found_for_test(vec![
            make_found("claude-code", "ext-ok", claude_kind, "Build Helper", work_pub_a.clone(), None, None),
        ]);

        // Record a host-owned draft audit entry for ("claude-code", "ext-ok").
        record_host_draft_audit(
            &state_dir,
            "claude-code",
            "ext-ok",
            "digest-123",
            "Draft sent ~4 KB to This computer (127.0.0.1:11434, qwen3.5:4b) for claude-code conversation",
        );

        let dummy_launcher = |st: &Arc<HostState>, prov: &str, folder: &Path, _model: Option<&str>| -> HarnessLaunchFuture {
            let st = st.clone();
            let prov = prov.to_owned();
            let folder = folder.to_path_buf();
            Box::pin(async move {
                let sid = format!("s-rolled-{}", crate::now_ms());
                st.sessions.write().await.push(make_session(&sid, &folder, &prov));
                st.transcripts.begin(&sid);
                Ok(sid)
            })
        };

        // 1. Caller-supplied `audit_line` is strictly rejected (deny_unknown_fields -> 400).
        let err = execute_roll_from_harness_with_hooks(
            &state,
            &json!({
                "source": "claude-code",
                "external_id": "ext-ok",
                "target_project_id": "proj-pub-a",
                "working_folder": pub_a_s,
                "target_agent_kind": "codex",
                "name": "Build Agent",
                "audit_line": "Forged client audit line",
            }),
            dummy_launcher,
            |_st, _sid, _p, _m| Box::pin(async { true }),
            || {},
        )
        .await
        .unwrap_err();
        assert_eq!(err.http_status(), 400);

        // 2. Invalid `target_model` not in AgentRegistry allowed models -> 400.
        let err = execute_roll_from_harness_with_hooks(
            &state,
            &json!({
                "source": "claude-code",
                "external_id": "ext-ok",
                "target_project_id": "proj-pub-a",
                "working_folder": pub_a_s,
                "target_agent_kind": "codex",
                "target_model": "not-an-allowed-model",
                "name": "Build Agent",
            }),
            dummy_launcher,
            |_st, _sid, _p, _m| Box::pin(async { true }),
            || {},
        )
        .await
        .unwrap_err();
        assert_eq!(err.http_status(), 400);

        // 3. 403 PRIVATE_FOLDER_BOUNDARY: public target + private folder AND public target + ancestor of private folder!
        for bad_folder in [&priv_a_s, &priv_parent_s] {
            let err = execute_roll_from_harness_with_hooks(
                &state,
                &json!({
                    "source": "claude-code",
                    "external_id": "ext-ok",
                    "target_project_id": "proj-pub-a",
                    "working_folder": bad_folder,
                    "confirm_add_folder": true,
                    "confirm_cross_project": true,
                    "target_agent_kind": "codex",
                    "name": "Boundary Test",
                }),
                dummy_launcher,
                |_st, _sid, _p, _m| Box::pin(async { true }),
                || {},
            )
            .await
            .unwrap_err();
            assert_eq!(err.http_status(), 403, "expected 403 for {bad_folder}");
            assert!(err.to_string().contains("PRIVATE_FOLDER_BOUNDARY"));
        }

        // 4. 409 CROSS_PROJECT_CONFIRM_REQUIRED: public target + other public folder AND private target + other private folder!
        for (target_pid, other_folder) in [("proj-pub-a", &pub_b_s), ("proj-priv-a", &priv_b_s)] {
            let err = execute_roll_from_harness_with_hooks(
                &state,
                &json!({
                    "source": "claude-code",
                    "external_id": "ext-ok",
                    "target_project_id": target_pid,
                    "working_folder": other_folder,
                    "confirm_add_folder": true,
                    "target_agent_kind": "codex",
                    "name": "Cross Project Test",
                }),
                dummy_launcher,
                |_st, _sid, _p, _m| Box::pin(async { true }),
                || {},
            )
            .await
            .unwrap_err();
            assert_eq!(err.http_status(), 409);
            assert!(err.to_string().contains("CROSS_PROJECT_CONFIRM_REQUIRED"));
        }

        // 5. 409 FOLDER_CONFIRM_REQUIRED when working_folder is unheld by target project.
        let err = execute_roll_from_harness_with_hooks(
            &state,
            &json!({
                "source": "claude-code",
                "external_id": "ext-ok",
                "target_project_id": "proj-pub-a",
                "working_folder": unheld_s,
                "target_agent_kind": "codex",
                "name": "Unheld Folder Test",
            }),
            dummy_launcher,
            |_st, _sid, _p, _m| Box::pin(async { true }),
            || {},
        )
        .await
        .unwrap_err();
        assert_eq!(err.http_status(), 409);
        assert!(err.to_string().contains("FOLDER_CONFIRM_REQUIRED"));

        // 6. Phase 1 -> Phase 3 `409 MAILBOX_TAKEN` race:
        //    Inject competing mailbox claim AFTER Phase 2 session launch and BEFORE Phase 3 commit!
        //    Assert: 409 MAILBOX_TAKEN, zero orphan session left behind, zero AgentRecord created,
        //    AND ZERO prompt sent to the session (`prompt_calls == 0`)!
        let prompt_calls = Arc::new(AtomicUsize::new(0));
        let pc_race = prompt_calls.clone();
        let st_race = state.clone();
        let sessions_before = state.sessions.read().await.len();
        let race_err = execute_roll_from_harness_with_hooks(
            &state,
            &json!({
                "source": "claude-code",
                "external_id": "ext-ok",
                "target_project_id": "proj-pub-a",
                "working_folder": pub_a_s,
                "target_agent_kind": "codex",
                "target_model": "gpt-5.3-codex",
                "name": "Raced Agent",
                "mailbox": "raced-box",
            }),
            dummy_launcher,
            move |_st, _sid, _p, _m| {
                pc_race.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { true })
            },
            move || {
                let mut r = st_race.mail.lock().unwrap();
                r.mailboxes.push(Mailbox {
                    name: "raced-box".into(),
                    chat: "s-competitor".into(),
                    aliases: vec![],
                    since: crate::now_rfc3339(),
                    since_ms: crate::workspace::now_ms(),
                    alias_since_ms: BTreeMap::new(),
                    alias_origin_folder: BTreeMap::new(),
                    owner_agent_id: None,
                    paused: false,
                });
            },
        )
        .await
        .unwrap_err();
        assert_eq!(race_err.http_status(), 409);
        assert!(race_err.to_string().contains("MAILBOX_TAKEN"));
        assert_eq!(
            prompt_calls.load(Ordering::SeqCst),
            0,
            "ZERO prompt may be sent before Phase 3 commit succeeds"
        );
        assert_eq!(
            state.sessions.read().await.len(),
            sessions_before,
            "cleanup_failed_roll_session must leave zero orphan sessions"
        );
        assert!(
            load_roll_store(&state_dir).unwrap().agents.is_empty(),
            "zero partial AgentRecord on Phase 3 rollback"
        );

        // 7. Full happy path with valid `target_model`, fresh mailbox, and host-owned audit copy!
        let pc_ok = prompt_calls.clone();
        let captured_prompt = Arc::new(Mutex::new(String::new()));
        let cp_clone = captured_prompt.clone();
        let ok = execute_roll_from_harness_with_hooks(
            &state,
            &json!({
                "source": "claude-code",
                "external_id": "ext-ok",
                "target_project_id": "proj-pub-a",
                "working_folder": unheld_s,
                "confirm_add_folder": true,
                "target_agent_kind": "codex",
                "target_model": "gpt-5.3-codex",
                "name": "Build Agent",
                "role": "Release Engineer",
                "mission": "Ship clean builds",
                "standing_rules": "Always run tests.",
                "handoff_summary": "Continuing work on slice 3.",
                "ai_drafted_fields": ["role", "mission"],
                "draft_digest": "digest-123",
                "mailbox": "fresh-build-box",
            }),
            dummy_launcher,
            move |_st, _sid, prompt, _meta| {
                pc_ok.fetch_add(1, Ordering::SeqCst);
                *cp_clone.lock().unwrap() = prompt;
                Box::pin(async { true })
            },
            || {},
        )
        .await
        .unwrap();

        assert_eq!(prompt_calls.load(Ordering::SeqCst), 1);
        assert_eq!(ok["audit_line_copied"], true);
        assert_eq!(ok["init_prompt_sent"], true);
        assert_eq!(ok["mailbox"], "fresh-build-box");
        let new_sid = ok["new_session_id"].as_str().unwrap();
        assert!(captured_prompt.lock().unwrap().contains("Release Engineer"));
        assert!(captured_prompt.lock().unwrap().contains("Continuing work on slice 3."));
        // Verify host-owned draft audit line was written as display notice in the new session!
        let events = state.transcripts.read_messages(new_sid);
        assert!(
            events.iter().any(|ev| {
                ev.update.as_ref().is_some_and(|u| match &u.update {
                    SessionUpdate::UserMessageChunk(c) => match &c.content {
                        ContentBlock::Text(t) => t.text.contains("Draft sent ~4 KB to This computer"),
                        _ => false,
                    },
                    _ => false,
                })
            }),
            "host-owned draft audit entry must be copied into the new Agent's first chat"
        );
        // Verify ProjectOp::AddFolder + AddChat committed.
        {
            let w = state.workspace.lock().unwrap();
            let p = w.store.projects.iter().find(|p| p.id == "proj-pub-a").unwrap();
            assert!(p.holds(&unheld_s));
            assert!(p.has(new_sid));
        }

        // 8. Second roll of same `(source, external_id)` without `confirm_duplicate_import` -> 409 ALREADY_ROLLED!
        let dup = execute_roll_from_harness_with_hooks(
            &state,
            &json!({
                "source": "claude-code",
                "external_id": "ext-ok",
                "target_project_id": "proj-pub-a",
                "working_folder": pub_a_s,
                "target_agent_kind": "codex",
                "name": "Duplicate Attempt",
            }),
            dummy_launcher,
            |_st, _sid, _p, _m| Box::pin(async { true }),
            || {},
        )
        .await
        .unwrap_err();
        assert_eq!(dup.http_status(), 409);
        assert!(dup.to_string().contains("ALREADY_ROLLED"));

        // External harness directory mtime strictly unchanged!
        assert_eq!(std::fs::metadata(&ext_dir).unwrap().modified().unwrap(), ext_mtime_before);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn agents_roll_from_harness_enforces_draft_digest_mismatch_phase3_boundary_race_and_privacy_404() {
        let root = std::env::temp_dir().join(format!(
            "roll-harness-delta-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let state_dir = root.join("state");
        let work_pub = root.join("work/pub");
        let work_raced = root.join("work/raced-dir");
        let work_priv = root.join("work/priv");
        for d in [&state_dir, &work_pub, &work_raced, &work_priv] {
            std::fs::create_dir_all(d).unwrap();
        }

        let mut flags = wire::DevFlags::default_on_with(&[]);
        flags.set_prototype(feat_roll::FLAG, true);
        let mut raw_state = Arc::try_unwrap(test_state(&state_dir, flags))
            .ok()
            .expect("unique Arc");
        let mut reg = crate::registry::AgentRegistry::starting(
            &root,
            &state_dir,
            false,
            &wire::DevFlags::none(),
        );
        if let Some(spec) = reg.specs.iter_mut().find(|s| s.entry.id.0 == "codex") {
            spec.entry.availability = wire::Availability::Ready;
        }
        raw_state.registry = reg;
        let state = Arc::new(raw_state);

        let pub_s = canonical_folder_str(&work_pub.display().to_string());
        let raced_s = canonical_folder_str(&work_raced.display().to_string());
        let priv_s = canonical_folder_str(&work_priv.display().to_string());
        {
            let mut w = state.workspace.lock().unwrap();
            w.store.projects.push(wire::Project {
                id: "proj-pub".into(),
                name: "Public".into(),
                folders: vec![pub_s.clone()],
                private: false,
                ..Default::default()
            });
            w.store.projects.push(wire::Project {
                id: "proj-priv".into(),
                name: "Secret".into(),
                folders: vec![priv_s.clone()],
                private: true,
                ..Default::default()
            });
            w.store.windows.insert(
                "w-priv".into(),
                crate::workspace::WindowEntry {
                    tabs: vec![],
                    active: String::new(),
                    used: 1,
                    seen: 1,
                    safe_share: true,
                },
            );
        }

        let claude_kind = wire::AgentKind::of("claude");
        state.machine.lock().unwrap().set_found_for_test(vec![
            make_found("claude-code", "ext-pub", claude_kind, "Pub Thread", work_pub.clone(), None, None),
            make_found("claude-code", "ext-priv", claude_kind, "Priv Thread", work_priv.clone(), None, None),
        ]);

        let dummy_launcher = |st: &Arc<HostState>, prov: &str, folder: &Path, _model: Option<&str>| -> HarnessLaunchFuture {
            let st = st.clone();
            let prov = prov.to_owned();
            let folder = folder.to_path_buf();
            Box::pin(async move {
                let sid = format!("s-raced-{}", crate::now_ms());
                st.sessions.write().await.push(make_session(&sid, &folder, &prov));
                st.transcripts.begin(&sid);
                Ok(sid)
            })
        };

        // 1. Stale/unknown `draft_digest` -> 409 DRAFT_DIGEST_MISMATCH before launching anything.
        let digest_err = execute_roll_from_harness_with_hooks(
            &state,
            &json!({
                "source": "claude-code",
                "external_id": "ext-pub",
                "target_project_id": "proj-pub",
                "working_folder": pub_s,
                "target_agent_kind": "codex",
                "name": "Digest Check",
                "draft_digest": "stale-or-foreign-digest",
            }),
            dummy_launcher,
            |_st, _sid, _p, _m| Box::pin(async { true }),
            || {},
        )
        .await
        .unwrap_err();
        assert_eq!(digest_err.http_status(), 409);
        assert!(digest_err.to_string().contains("DRAFT_DIGEST_MISMATCH"));

        // 2. Under Privacy Mode, private source returns uniform 404 BEFORE working_folder errors
        //    (never echoing nonexistent path).
        let priv_err = execute_roll_from_harness_with_hooks(
            &state,
            &json!({
                "window": "w-priv",
                "source": "claude-code",
                "external_id": "ext-priv",
                "target_project_id": "proj-pub",
                "working_folder": "/work/nonexistent-secret-probe",
                "target_agent_kind": "codex",
                "name": "Privacy Probe",
            }),
            dummy_launcher,
            |_st, _sid, _p, _m| Box::pin(async { true }),
            || {},
        )
        .await
        .unwrap_err();
        assert_eq!(priv_err.http_status(), 404);
        assert!(!priv_err.to_string().contains("nonexistent-secret-probe"));

        // 3. Phase 1 -> Phase 3 private-folder boundary race:
        //    `work_raced` is public during Phase 1, then added to `proj-priv` before Phase 3 commit!
        //    Phase 3 re-check MUST fail with 403 PRIVATE_FOLDER_BOUNDARY, tear down the session,
        //    send ZERO prompts, and leave zero partial Agent/Mailbox/Project state!
        let prompt_calls = Arc::new(AtomicUsize::new(0));
        let pc = prompt_calls.clone();
        let st_race = state.clone();
        let raced_s_clone = raced_s.clone();
        let sessions_before = state.sessions.read().await.len();
        let race_err = execute_roll_from_harness_with_hooks(
            &state,
            &json!({
                "source": "claude-code",
                "external_id": "ext-pub",
                "target_project_id": "proj-pub",
                "working_folder": raced_s,
                "confirm_add_folder": true,
                "target_agent_kind": "codex",
                "name": "Boundary Race Agent",
                "mailbox": "boundary-race-box",
            }),
            dummy_launcher,
            move |_st, _sid, _p, _m| {
                pc.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { true })
            },
            move || {
                let mut w = st_race.workspace.lock().unwrap();
                let priv_proj = w
                    .store
                    .projects
                    .iter_mut()
                    .find(|p| p.id == "proj-priv")
                    .unwrap();
                priv_proj.folders.push(raced_s_clone.clone());
            },
        )
        .await
        .unwrap_err();
        assert_eq!(race_err.http_status(), 403);
        assert!(race_err.to_string().contains("PRIVATE_FOLDER_BOUNDARY"));
        assert_eq!(prompt_calls.load(Ordering::SeqCst), 0);
        assert_eq!(state.sessions.read().await.len(), sessions_before);
        assert!(load_roll_store(&state_dir).unwrap().agents.is_empty());
        assert!(state.mail.lock().unwrap().holder("boundary-race-box").is_none());

        let _ = std::fs::remove_dir_all(&root);
    }
}
