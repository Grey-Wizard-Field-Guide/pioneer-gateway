//! Kernel-isolated strict-Team communication (`mail_send` + `<state_dir>/team-mail/`) and
//! supervisor `crew_request` / `propose_team_edit` MCP handlers for `agent-teams-preview`.
//!
//! Security invariants enforced here:
//! - Strict-Team sandbox isolation (`session_in_strict_comms_team`) stays active even if the
//!   `agent-teams-preview` feature flag is later turned OFF.
//! - Strict-Team mail and held records live strictly under `<state_dir>/team-mail/{pending,done,held}/`
//!   and NEVER enter `HostState.mail.held` or the shared mailbox folder, so older rollback binaries
//!   can never read or auto-deliver held strict-Team messages.
//! - `mail_send` and `crew_request` always derive sender/requester identity from the server-bound
//!   `/mcp/<key>` session (`asker(key)`), never trusting caller-supplied `from:` or `requester_agent_id`.
//! - Multi-level anti-spam caps (3/session, 5/agent, 15/Gateway, 60s denied cooldown, 3-refusal pause)
//!   throttle `crew_request`, and a per-minute sliding-window cap throttles `mail_send`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use feat_roll::teams::{
    ConsultantLink, MAX_LINK_NOTE_CHARS, ProposalStatus, TeamEditOp, TeamRecord,
    normalize_chip_code, sanitize_single_line_data,
};
use feat_roll::{AgentRecord, RollStore};
use feature_slots::FeatureError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wire::mail::MailHeader;

use crate::features::roll_adapter::load_roll_store;
use crate::features::teams_adapter::{private_project_ids, submit_team_edit_proposal};
use crate::mail;
use crate::server::HostState;

/// Maximum body size for `mail_send` (64 KiB).
pub const MAX_TEAM_MAIL_BODY_BYTES: usize = 64 * 1024;

/// Maximum `mail_send` calls per sender session per sliding 60-second window.
pub const MAX_MAIL_SEND_PER_MINUTE: usize = 30;
pub const MAIL_SEND_WINDOW_MS: u64 = 60_000;
/// Maximum undecided held strict-Team mail files stored in `<state_dir>/team-mail/held/`.
pub const MAX_HELD_TEAM_MAIL_FILES: usize = 100;
/// Maximum undecided held strict-Team mail files attributable to any single sender.
pub const MAX_HELD_PER_SENDER: usize = 15;

/// Multi-level anti-spam caps for `crew_request` / `propose_team_edit` / `propose_roster_edit`.
pub const MAX_PENDING_PER_SESSION: usize = 3;
pub const MAX_PENDING_PER_AGENT: usize = 5;
pub const MAX_PENDING_GLOBAL: usize = 15;
pub const MAX_PROPOSALS_PER_HOUR: usize = 12;
pub const PROPOSAL_HOUR_WINDOW_MS: u64 = 3_600_000;
pub const DENIED_COOLDOWN_MS: u64 = 60_000;
pub const MAX_REFUSALS_BEFORE_PAUSE: u32 = 3;

/// Per-Gateway in-memory rate-limit & refusal-pause tracker for `crew_request`,
/// `propose_subordinate_edit`, `propose_roster_edit`, and `mail_send`.
#[derive(Debug, Default)]
pub struct TeamRequestTracker {
    /// Pending proposal IDs keyed by submitting session_id.
    by_session: HashMap<String, Vec<String>>,
    /// Last refusal timestamp (ms) per agent_id.
    last_refusal_ms: HashMap<String, u64>,
    /// Consecutive owner refusals per agent_id.
    refusal_count: HashMap<String, u32>,
    /// Sliding 1-hour submission attempts per agent_id (including validation refusals per D5).
    hourly_attempts: HashMap<String, Vec<u64>>,
    /// Sliding 60s timestamps of `mail_send` calls per sender session_id.
    mail_send_timestamps: HashMap<String, Vec<u64>>,
}

impl TeamRequestTracker {
    /// Enforce and record a sliding 1-hour proposal submission attempt (`<= 12/hr`).
    /// Validation refusals MUST count toward this cap so probing IDs/slugs is rate-limited (`D5`).
    pub fn check_and_record_hourly_attempt(
        &mut self,
        agent_id: &str,
        now_ms: u64,
    ) -> Result<(), String> {
        let cutoff = now_ms.saturating_sub(PROPOSAL_HOUR_WINDOW_MS);
        let stamps = self.hourly_attempts.entry(agent_id.to_owned()).or_default();
        stamps.retain(|&ts| ts > cutoff);
        if stamps.len() >= MAX_PROPOSALS_PER_HOUR {
            return Err(format!(
                "proposal hourly rate limit reached ({MAX_PROPOSALS_PER_HOUR} per hour); try again later"
            ));
        }
        stamps.push(now_ms);
        Ok(())
    }

    /// Enforce session, agent, global, cooldown, and 3-refusal-pause caps across legacy team
    /// proposals, hierarchy proposals, and unified roster proposals per identity.
    pub fn check_can_submit_all(
        &mut self,
        session_id: &str,
        agent_id: &str,
        pending_proposals: &[feat_roll::teams::TeamEditProposal],
        pending_hierarchy: &[feat_roll::hierarchy::HierarchyProposal],
        pending_roster: &[feat_roll::roster_proposal::RosterProposal],
        now_ms: u64,
    ) -> Result<(), String> {
        let mut active_ids: std::collections::HashSet<&str> = pending_proposals
            .iter()
            .filter(|p| p.status == ProposalStatus::Pending)
            .map(|p| p.proposal_id.as_str())
            .collect();
        for p in pending_hierarchy
            .iter()
            .filter(|p| p.status == ProposalStatus::Pending)
        {
            active_ids.insert(p.proposal_id.as_str());
        }
        for p in pending_roster
            .iter()
            .filter(|p| p.status == ProposalStatus::Pending)
        {
            active_ids.insert(p.proposal_id.as_str());
        }

        for ids in self.by_session.values_mut() {
            ids.retain(|id| active_ids.contains(id.as_str()));
        }

        if let Some(&count) = self.refusal_count.get(agent_id) {
            if count >= MAX_REFUSALS_BEFORE_PAUSE {
                return Err(format!(
                    "proposals paused for this agent after {count} owner refusals; owner must reset pause"
                ));
            }
        }
        if let Some(&last_ms) = self.last_refusal_ms.get(agent_id) {
            let elapsed = now_ms.saturating_sub(last_ms);
            if elapsed < DENIED_COOLDOWN_MS {
                let wait_s = (DENIED_COOLDOWN_MS - elapsed).div_ceil(1000);
                return Err(format!(
                    "proposals are on cooldown after a recent refusal (try again in {wait_s}s)"
                ));
            }
        }

        if active_ids.len() >= MAX_PENDING_GLOBAL {
            return Err(format!(
                "Gateway pending proposal cap reached ({MAX_PENDING_GLOBAL}); wait for the owner to review pending proposals"
            ));
        }

        let agent_pending = pending_proposals
            .iter()
            .filter(|p| p.status == ProposalStatus::Pending && p.requester_agent_id == agent_id)
            .count()
            + pending_hierarchy
                .iter()
                .filter(|p| p.status == ProposalStatus::Pending && p.requester_agent_id == agent_id)
                .count()
            + pending_roster
                .iter()
                .filter(|p| p.status == ProposalStatus::Pending && p.requester_agent_id == agent_id)
                .count();
        if agent_pending >= MAX_PENDING_PER_AGENT {
            return Err(format!(
                "agent pending proposal cap reached ({MAX_PENDING_PER_AGENT}); wait for owner review"
            ));
        }

        let sess_pending = self.by_session.get(session_id).map(|v| v.len()).unwrap_or(0);
        if sess_pending >= MAX_PENDING_PER_SESSION {
            return Err(format!(
                "session pending proposal cap reached ({MAX_PENDING_PER_SESSION}); wait for owner review"
            ));
        }

        Ok(())
    }

    /// Enforce session, agent, global, cooldown, and 3-refusal-pause caps across both legacy
    /// team proposals and hierarchy proposals per identity across Operations + Team Management.
    pub fn check_can_submit_combined(
        &mut self,
        session_id: &str,
        agent_id: &str,
        pending_proposals: &[feat_roll::teams::TeamEditProposal],
        pending_hierarchy: &[feat_roll::hierarchy::HierarchyProposal],
        now_ms: u64,
    ) -> Result<(), String> {
        self.check_can_submit_all(
            session_id,
            agent_id,
            pending_proposals,
            pending_hierarchy,
            &[],
            now_ms,
        )
    }

    /// Enforce session, agent, global, cooldown, and 3-refusal-pause caps before queueing a proposal.
    pub fn check_can_submit(
        &mut self,
        session_id: &str,
        agent_id: &str,
        pending_proposals: &[feat_roll::teams::TeamEditProposal],
        now_ms: u64,
    ) -> Result<(), String> {
        self.check_can_submit_combined(session_id, agent_id, pending_proposals, &[], now_ms)
    }

    /// Record a newly submitted pending proposal against the submitting session.
    pub fn record_submitted(&mut self, session_id: &str, proposal_id: &str) {
        self.by_session
            .entry(session_id.to_owned())
            .or_default()
            .push(proposal_id.to_owned());
    }

    /// Record an owner refusal for `agent_id`, triggering cooldown and (at 3) pause.
    pub fn record_refusal(&mut self, agent_id: &str, now_ms: u64) {
        self.last_refusal_ms.insert(agent_id.to_owned(), now_ms);
        let c = self.refusal_count.entry(agent_id.to_owned()).or_insert(0);
        *c = c.saturating_add(1);
    }

    /// Clear refusal counter on owner approval so cooperative agents don't stay near pause.
    pub fn record_approval(&mut self, agent_id: &str) {
        self.refusal_count.remove(agent_id);
        self.last_refusal_ms.remove(agent_id);
    }

    /// Owner-triggered pause reset for a paused agent.
    pub fn reset_agent_pause(&mut self, agent_id: &str) {
        self.refusal_count.remove(agent_id);
        self.last_refusal_ms.remove(agent_id);
    }

    /// Enforce per-minute sliding-window rate cap on `mail_send` calls per sender session.
    pub fn check_and_record_mail_send(&mut self, session_id: &str, now_ms: u64) -> Result<(), String> {
        let cutoff = now_ms.saturating_sub(MAIL_SEND_WINDOW_MS);
        let stamps = self.mail_send_timestamps.entry(session_id.to_owned()).or_default();
        stamps.retain(|&ts| ts > cutoff);
        if stamps.len() >= MAX_MAIL_SEND_PER_MINUTE {
            return Err(format!(
                "mail_send rate limit exceeded ({MAX_MAIL_SEND_PER_MINUTE} messages per minute per session)"
            ));
        }
        stamps.push(now_ms);
        Ok(())
    }
}

/// Held strict-Team mail record stored strictly under `<state_dir>/team-mail/held/<id>.json`.
/// Never written into `HostState.mail.held` or the shared mailbox folder for rollback safety.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TeamHeldRecord {
    pub id: String,
    pub gate: String,
    pub sender_chat_id: String,
    #[serde(default)]
    pub sender_agent_id: Option<String>,
    pub sender_mailbox: String,
    pub recipient_mailbox: String,
    #[serde(default)]
    pub recipient_agent_id: Option<String>,
    #[serde(default)]
    pub recipient_chat_id: Option<String>,
    #[serde(default)]
    pub sender_team_id: Option<String>,
    #[serde(default)]
    pub recipient_team_id: Option<String>,
    #[serde(default)]
    pub msg_type: String,
    #[serde(default)]
    pub subject: String,
    pub body: String,
    pub reason: String,
    pub created_at: String,
    #[serde(default)]
    pub decision: String,
    #[serde(default)]
    pub decided_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TeamMailRoute {
    /// Neither sender nor recipient belongs to a `strict_comms: true` Team.
    LegacyMailbox,
    /// Strict-Team message authorized by same-Team membership or owner-approved ConsultantLink.
    StrictAllow,
    /// Strict-Team message blocked at the Team boundary and held in `<state_dir>/team-mail/held/`.
    StrictHold { reason: String },
}

/// Fail-closed store reader for strict-Team checks: returns `Ok(None)` if no store file exists
/// yet on a fresh install, `Ok(Some(store))` if readable, or `Err` if a file exists but is corrupt.
fn load_roll_store_strict(state_dir: &Path) -> Result<Option<RollStore>, ()> {
    let path = crate::features::feature_store_path(state_dir, feat_roll::FLAG);
    if !path.exists() {
        return Ok(None);
    }
    match load_roll_store(state_dir) {
        Ok(s) => Ok(Some(s)),
        Err(e) => {
            eprintln!("teams_comms: failed to read roll store ({e}); failing closed on strict-Team isolation");
            Err(())
        }
    }
}

/// Flag-independent check: returns true if `agent_id` belongs to a Team with `strict_comms == true`.
/// Fails closed (`true`) if an existing roll store cannot be read/parsed.
pub(crate) fn agent_in_strict_comms_team(state_dir: &Path, agent_id: &str) -> bool {
    match load_roll_store_strict(state_dir) {
        Ok(Some(store)) => agent_in_strict_team_store(&store, agent_id),
        Ok(None) => false,
        Err(()) => true,
    }
}

fn agent_in_strict_team_store(store: &RollStore, agent_id: &str) -> bool {
    let Some(agent) = store.agents.iter().find(|a| a.agent_id == agent_id) else {
        return false;
    };
    let Some(tid) = agent.team_id.as_deref() else {
        return false;
    };
    store
        .teams
        .iter()
        .find(|t| t.team_id == tid)
        .is_some_and(|t| t.strict_comms)
}

/// Flag-independent check: returns true if `session_id` belongs to an agent in a `strict_comms: true` Team.
/// Enforced even when `agent-teams-preview` is turned OFF so confined sessions never regain
/// Landlock access to the shared mailbox folder. Fails closed if an existing store cannot be parsed.
pub(crate) fn session_in_strict_comms_team(state_dir: &Path, session_id: &str) -> bool {
    if session_id.trim().is_empty() {
        return false;
    }
    let store = match load_roll_store_strict(state_dir) {
        Ok(Some(s)) => s,
        Ok(None) => return false,
        Err(()) => return true,
    };
    for a in &store.agents {
        let matches = a.active_session_id.as_deref() == Some(session_id)
            || a.sessions.iter().any(|s| s.session_id == session_id);
        if matches && agent_in_strict_team_store(&store, &a.agent_id) {
            return true;
        }
    }
    false
}

/// Resolve the Registered Agent owning `session_id` together with its live session role
/// (`"operations"` or `"team_management"`). Strictly matches only the current `active_session_id`
/// or current `team_mgmt_session_id` so old rolled sessions immediately lose proposal authority.
pub(crate) fn resolve_agent_for_session_with_role(
    state: &HostState,
    session_id: &str,
) -> Option<(AgentRecord, &'static str)> {
    let store = load_roll_store(&state.state_dir).ok()?;
    if let Some(a) = store
        .agents
        .iter()
        .find(|a| a.team_mgmt_session_id.as_deref() == Some(session_id))
    {
        return Some((a.clone(), "team_management"));
    }
    if let Some(a) = store
        .agents
        .iter()
        .find(|a| a.active_session_id.as_deref() == Some(session_id))
    {
        return Some((a.clone(), "operations"));
    }
    None
}

/// Resolve the Registered Agent owning `session_id` (server-bound via `/mcp/<key>`).
pub(crate) fn resolve_agent_for_session(state: &HostState, session_id: &str) -> Option<AgentRecord> {
    if let Some((a, _)) = resolve_agent_for_session_with_role(state, session_id) {
        return Some(a);
    }
    let store = load_roll_store(&state.state_dir).ok()?;
    let owner_id = state
        .mail
        .lock()
        .unwrap()
        .of_chat(session_id)
        .and_then(|m| m.owner_agent_id.clone());
    if let Some(aid) = owner_id {
        if let Some(a) = store.agents.iter().find(|a| a.agent_id == aid) {
            return Some(a.clone());
        }
    }
    None
}

fn team_has_link_to(
    team: &TeamRecord,
    target_agent: Option<&AgentRecord>,
    target_team: Option<&TeamRecord>,
) -> bool {
    team.consultant_links.iter().any(|link| match link {
        ConsultantLink::AgentConsultant { target_agent_id, .. } => {
            target_agent.is_some_and(|a| a.agent_id == *target_agent_id)
        }
        ConsultantLink::TeamConsultant { target_team_id, .. } => {
            target_team.is_some_and(|t| t.team_id == *target_team_id)
        }
    })
}

/// Evaluate whether `sender_agent` may mail `recipient_agent` under Team communication rules.
pub(crate) fn check_team_mail_route(
    store: &RollStore,
    sender_agent: Option<&AgentRecord>,
    recipient_agent: Option<&AgentRecord>,
) -> TeamMailRoute {
    let sender_team = sender_agent
        .and_then(|a| a.team_id.as_deref())
        .and_then(|tid| store.teams.iter().find(|t| t.team_id == tid));
    let recip_team = recipient_agent
        .and_then(|a| a.team_id.as_deref())
        .and_then(|tid| store.teams.iter().find(|t| t.team_id == tid));

    let sender_strict = sender_team.is_some_and(|t| t.strict_comms);
    let recip_strict = recip_team.is_some_and(|t| t.strict_comms);
    if !sender_strict && !recip_strict {
        return TeamMailRoute::LegacyMailbox;
    }

    // Same Team: always allowed.
    if let (Some(st), Some(rt)) = (sender_team, recip_team) {
        if st.team_id == rt.team_id {
            return TeamMailRoute::StrictAllow;
        }
    }

    // Cross-Team or outside-Team: allowed ONLY via an owner-approved ConsultantLink in either direction.
    let forward_ok = sender_team.is_some_and(|st| team_has_link_to(st, recipient_agent, recip_team));
    let reverse_ok = recip_team.is_some_and(|rt| team_has_link_to(rt, sender_agent, sender_team));
    if forward_ok || reverse_ok {
        return TeamMailRoute::StrictAllow;
    }

    TeamMailRoute::StrictHold {
        reason: "Recipient is outside your Team's approved communication boundary; held for owner approval."
            .to_owned(),
    }
}

fn team_mail_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("team-mail")
}

fn ensure_owner_dir(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|e| format!("failed to create {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Create a brand-new file exclusively without following symlinks (`O_CREAT | O_EXCL | O_NOFOLLOW`).
fn create_new_nofollow(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut f = opts.open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

fn write_atomic_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

    if let Some(parent) = path.parent() {
        ensure_owner_dir(parent)?;
    }
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp.{}.{seq}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id()
    );
    let tmp = path.with_file_name(tmp_name);
    create_new_nofollow(&tmp, bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("rename {}: {e}", path.display())
    })
}

fn check_held_caps(state: &HostState, sender_mailbox: &str) -> Result<(), String> {
    let existing = list_held_team_mail(state, false);
    if existing.len() >= MAX_HELD_TEAM_MAIL_FILES {
        return Err(format!(
            "held strict-Team mail queue is full ({MAX_HELD_TEAM_MAIL_FILES}); wait for owner review"
        ));
    }
    let per_sender = existing
        .iter()
        .filter(|r| r.sender_mailbox == sender_mailbox)
        .count();
    if per_sender >= MAX_HELD_PER_SENDER {
        return Err(format!(
            "per-sender held strict-Team mail cap reached ({MAX_HELD_PER_SENDER}); wait for owner review"
        ));
    }
    Ok(())
}

fn slug_for_file(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if (ch == '-' || ch == '_' || ch == ' ') && !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 36 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "message".to_owned()
    } else {
        trimmed
    }
}

fn format_team_mail_markdown(
    from: &str,
    to: &str,
    msg_type: &str,
    re: &str,
    needs_reply: &str,
    touches: &str,
    subject: &str,
    body: &str,
) -> String {
    let mut out = format!(
        "from: {from}\nto: {to}\ntype: {msg_type}\nre: {re}\nneeds-reply: {needs_reply}\ntouches: {touches}\n\n"
    );
    if !subject.is_empty() {
        out.push_str(&format!("# {subject}\n\n"));
    }
    out.push_str(body);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// MCP handler for `mail_send`.
/// Always derives sender identity from the server-bound `/mcp/<key>` session.
pub(crate) async fn handle_mcp_mail_send(
    state: &Arc<HostState>,
    sender_chat_id: &str,
    args: &Value,
) -> Result<(String, Value), String> {
    let to_raw = args["to"].as_str().unwrap_or("").trim();
    if to_raw.is_empty() || !wire::mail::valid_name(to_raw) {
        return Err("mail_send requires a valid recipient mailbox slug in `to` (lowercase letters, digits, hyphens)".into());
    }
    let body = args["body"].as_str().unwrap_or("");
    if body.trim().is_empty() {
        return Err("mail_send requires a non-empty `body`".into());
    }
    if body.len() > MAX_TEAM_MAIL_BODY_BYTES {
        return Err(format!("mail_send body exceeds {MAX_TEAM_MAIL_BODY_BYTES} bytes"));
    }
    state
        .team_requests
        .lock()
        .unwrap()
        .check_and_record_mail_send(sender_chat_id, crate::now_ms())?;

    let msg_type = sanitize_single_line_data(args["type"].as_str().unwrap_or("info"), 40);
    let re = sanitize_single_line_data(args["re"].as_str().unwrap_or("-"), 160);
    let needs_reply_raw = match &args["needs_reply"] {
        Value::Bool(true) => "yes",
        Value::Bool(false) => "no",
        Value::String(s) if !s.trim().is_empty() => s.as_str(),
        _ => "no",
    };
    let needs_reply = sanitize_single_line_data(needs_reply_raw, 20);
    let touches = sanitize_single_line_data(args["touches"].as_str().unwrap_or("-"), 160);
    let subject = sanitize_single_line_data(args["subject"].as_str().unwrap_or(""), 160);

    let store = load_roll_store(&state.state_dir).unwrap_or_default();
    let sender_agent = resolve_agent_for_session(state, sender_chat_id);
    // Never derive `from:` from display-name slug (prevents impersonating another mailbox name).
    let sender_mailbox = sender_agent
        .as_ref()
        .and_then(|a| a.mailbox.clone())
        .or_else(|| state.mail.lock().unwrap().of_chat(sender_chat_id).map(|m| m.name.clone()))
        .ok_or_else(|| {
            "this session has no assigned mailbox; give this chat a mailbox from its mail icon before calling mail_send".to_owned()
        })?;

    let holder_rec = state.mail.lock().unwrap().holder(to_raw).cloned();
    let holder_owner_id = holder_rec.as_ref().and_then(|m| m.owner_agent_id.clone());
    let recipient_agent = store.agents.iter().find(|a| {
        a.mailbox.as_deref() == Some(to_raw)
            || holder_owner_id.as_deref() == Some(a.agent_id.as_str())
    });
    let recipient_chat_id = recipient_agent
        .and_then(|a| a.active_session_id.clone())
        .or_else(|| holder_rec.as_ref().map(|m| m.chat.clone()));

    // Privacy Mode guard runs BEFORE paused check and strict-Team routing so a non-private caller
    // can never probe whether a Private Project mailbox exists, is paused, or belongs to a strict Team.
    if state.any_live_window_safe_share() && to_raw != sender_mailbox {
        let projects = state.workspace.lock().unwrap().store.projects.clone();
        let sessions = state.sessions.read().await.clone();
        let visible = holder_rec
            .as_ref()
            .is_some_and(|m| mailbox_visible_under_privacy(&store, &projects, &sessions, m));
        if !visible {
            return Err(format!(
                "recipient mailbox '{to_raw}' is not registered and has no existing mailbox folder"
            ));
        }
    }

    if let Some(ref m) = holder_rec {
        if m.paused {
            return Err(format!("recipient mailbox '{}' is paused", m.name));
        }
    }

    match check_team_mail_route(&store, sender_agent.as_ref(), recipient_agent) {
        TeamMailRoute::StrictHold { reason } => {
            check_held_caps(state, &sender_mailbox)?;
            let held_id = format!("tmh_{}_{}", crate::now_ms(), mail::file_safe(&format!("{sender_mailbox}-{to_raw}")));
            let rec = TeamHeldRecord {
                id: held_id.clone(),
                gate: "team_comms".to_owned(),
                sender_chat_id: sender_chat_id.to_owned(),
                sender_agent_id: sender_agent.as_ref().map(|a| a.agent_id.clone()),
                sender_mailbox: sender_mailbox.clone(),
                recipient_mailbox: to_raw.to_owned(),
                recipient_agent_id: recipient_agent.map(|a| a.agent_id.clone()),
                recipient_chat_id,
                sender_team_id: sender_agent.as_ref().and_then(|a| a.team_id.clone()),
                recipient_team_id: recipient_agent.and_then(|a| a.team_id.clone()),
                msg_type,
                subject,
                body: body.to_owned(),
                reason: reason.clone(),
                created_at: crate::now_rfc3339(),
                decision: String::new(),
                decided_at: String::new(),
            };
            let path = team_mail_dir(&state.state_dir)
                .join("held")
                .join(format!("{held_id}.json"));
            let bytes = serde_json::to_vec_pretty(&rec).map_err(|e| format!("serialize held mail: {e}"))?;
            write_atomic_file(&path, &bytes)?;
            Ok((
                format!("Message to @{to_raw} was held for owner approval ({held_id}): {reason}"),
                json!({
                    "status": "held",
                    "held_id": held_id,
                    "from": sender_mailbox,
                    "to": to_raw,
                    "reason": reason,
                }),
            ))
        }
        TeamMailRoute::StrictAllow => {
            let stamp = mail::stamp_now();
            let slug = slug_for_file(if subject.is_empty() { &msg_type } else { &subject });
            let filename = format!("{stamp}-{sender_mailbox}-{slug}.md");
            let pending_dir = team_mail_dir(&state.state_dir).join("pending");
            let done_dir = team_mail_dir(&state.state_dir).join("done");
            ensure_owner_dir(&pending_dir)?;
            ensure_owner_dir(&done_dir)?;
            let pending_path = pending_dir.join(&filename);
            let content = format_team_mail_markdown(
                &sender_mailbox,
                to_raw,
                &msg_type,
                &re,
                &needs_reply,
                &touches,
                &subject,
                body,
            );
            write_atomic_file(&pending_path, content.as_bytes())?;

            let header = MailHeader {
                from: sender_mailbox.clone(),
                to: to_raw.to_owned(),
                kind: msg_type,
                re,
                needs_reply,
                touches,
            };
            let mut delivered = false;
            if let Some(ref target_chat) = recipient_chat_id {
                let done_path = done_dir.join(&filename);
                delivered = state
                    .deliver_team_mail_message(
                        target_chat,
                        to_raw,
                        &filename,
                        &pending_path,
                        header,
                        body.to_owned(),
                        Some(sender_chat_id.to_owned()),
                    )
                    .await;
                if delivered {
                    let _ = std::fs::rename(&pending_path, &done_path);
                }
            }
            let status = if delivered { "delivered" } else { "queued" };
            Ok((
                format!("Team message {status} from @{sender_mailbox} to @{to_raw} ({filename})."),
                json!({
                    "status": status,
                    "file": filename,
                    "from": sender_mailbox,
                    "to": to_raw,
                }),
            ))
        }
        TeamMailRoute::LegacyMailbox => {
            let Some(mail_root) = state.mail_folder_rw().map(Path::to_path_buf) else {
                return Err("mail folder is not writable on this instance".into());
            };
            // Route aliases to the holder's canonical mailbox name so sending to a renamed alias
            // never recreates dead legacy `to-<alias>/` directories on disk.
            let target_mailbox = holder_rec
                .as_ref()
                .map(|m| m.name.as_str())
                .unwrap_or(to_raw);
            let to_dir = mail_root.join(format!("to-{target_mailbox}"));
            let known_registered = recipient_agent.is_some() || holder_rec.is_some();
            let existing_real_dir = std::fs::symlink_metadata(&to_dir)
                .map(|m| m.is_dir() && !m.file_type().is_symlink())
                .unwrap_or(false);
            if !known_registered && !existing_real_dir {
                return Err(format!(
                    "recipient mailbox '{to_raw}' is not registered and has no existing mailbox folder"
                ));
            }
            if !existing_real_dir {
                if let Ok(meta) = std::fs::symlink_metadata(&to_dir) {
                    if meta.file_type().is_symlink() || !meta.is_dir() {
                        return Err(format!("refusing to write through non-directory mailbox path to-{target_mailbox}/"));
                    }
                }
                std::fs::create_dir_all(&to_dir)
                    .map_err(|e| format!("could not create mailbox folder to-{target_mailbox}: {e}"))?;
            }
            let stamp = mail::stamp_now();
            let slug = slug_for_file(if subject.is_empty() { &msg_type } else { &subject });
            let content = format_team_mail_markdown(
                &sender_mailbox,
                target_mailbox,
                &msg_type,
                &re,
                &needs_reply,
                &touches,
                &subject,
                body,
            );
            // Re-verify target folder is a real non-symlink directory and create the file
            // exclusively with O_CREAT | O_EXCL | O_NOFOLLOW so a planted symlink can never be overwritten.
            let dir_ok = std::fs::symlink_metadata(&to_dir)
                .map(|m| m.is_dir() && !m.file_type().is_symlink())
                .unwrap_or(false);
            if !dir_ok {
                return Err(format!("refusing to write through non-directory mailbox path to-{target_mailbox}/"));
            }
            let mut written: Option<(String, PathBuf)> = None;
            for n in 1..=64u32 {
                let candidate = if n == 1 {
                    format!("{stamp}-{sender_mailbox}-{slug}.md")
                } else {
                    format!("{stamp}-{sender_mailbox}-{slug}-{n}.md")
                };
                let dest = to_dir.join(&candidate);
                match create_new_nofollow(&dest, content.as_bytes()) {
                    Ok(()) => {
                        written = Some((candidate, dest));
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => {
                        return Err(format!("failed to create mail {}: {e}", dest.display()));
                    }
                }
            }
            let (filename, dest_path) = written.ok_or_else(|| {
                format!("could not allocate a free mail filename in to-{target_mailbox}/")
            })?;
            // Notify the Gateway's mail delivery path immediately (idempotent with the OS watcher).
            let me = state.clone();
            tokio::spawn(async move {
                me.mail_arrived(dest_path).await;
            });
            Ok((
                format!("Message sent from @{sender_mailbox} to @{target_mailbox} ({filename})."),
                json!({
                    "status": "sent",
                    "file": filename,
                    "from": sender_mailbox,
                    "to": target_mailbox,
                }),
            ))
        }
    }
}

/// Fail-closed check for whether `m` may be disclosed or addressed when Privacy Mode is active.
/// Hides any mailbox linked to a Private Project (via agent, chat, session folder, team project,
/// or alias origin folder) and hides unresolvable mailboxes whose origin cannot be verified non-private.
fn mailbox_visible_under_privacy(
    store: &RollStore,
    projects: &[wire::Project],
    sessions: &[wire::SessionEntry],
    m: &mail::Mailbox,
) -> bool {
    let priv_proj_ids: std::collections::HashSet<&str> = projects
        .iter()
        .filter(|p| p.private)
        .map(|p| p.id.as_str())
        .collect();
    let folder_is_priv = |raw: &str| -> bool {
        let t = raw.trim();
        !t.is_empty() && crate::perms::folder_is_private(Path::new(t), projects)
    };
    let chat_is_priv = |chat_id: &str| -> bool {
        if chat_id.is_empty() {
            return false;
        }
        if projects.iter().any(|p| p.private && p.has(chat_id)) {
            return true;
        }
        sessions
            .iter()
            .find(|s| s.session_id.0.as_ref() == chat_id)
            .is_some_and(|s| folder_is_priv(&s.folder.path))
    };
    let agent_is_priv = |a: &AgentRecord| -> bool {
        if a.folder.as_deref().is_some_and(folder_is_priv) {
            return true;
        }
        if a.active_session_id.as_deref().is_some_and(chat_is_priv) {
            return true;
        }
        if a.team_mgmt_session_id.as_deref().is_some_and(chat_is_priv) {
            return true;
        }
        if a.sessions
            .iter()
            .any(|sr| chat_is_priv(&sr.session_id) || folder_is_priv(&sr.folder))
        {
            return true;
        }
        a.team_id
            .as_deref()
            .and_then(|tid| store.teams.iter().find(|t| t.team_id == tid))
            .is_some_and(|t| priv_proj_ids.contains(t.project_id.as_str()))
    };

    let owner_agent = m
        .owner_agent_id
        .as_deref()
        .and_then(|aid| store.agents.iter().find(|a| a.agent_id == aid))
        .or_else(|| {
            (!m.chat.is_empty()).then(|| {
                store.agents.iter().find(|a| {
                    a.active_session_id.as_deref() == Some(m.chat.as_str())
                        || a.team_mgmt_session_id.as_deref() == Some(m.chat.as_str())
                })
            })?
        });
    let owner_sess = (!m.chat.is_empty())
        .then(|| sessions.iter().find(|s| s.session_id.0.as_ref() == m.chat.as_str()))
        .flatten();

    if owner_agent.is_some_and(agent_is_priv) {
        return false;
    }
    if !m.chat.is_empty() && chat_is_priv(&m.chat) {
        return false;
    }
    if owner_sess.is_some_and(|s| folder_is_priv(&s.folder.path)) {
        return false;
    }
    if m.alias_origin_folder.values().any(|f| folder_is_priv(f)) {
        return false;
    }
    let in_public_project = !m.chat.is_empty() && projects.iter().any(|p| !p.private && p.has(&m.chat));
    let primary_origin_verified_non_private = m
        .alias_origin_folder
        .get(&m.name)
        .map(|f| f.trim())
        .filter(|f| !f.is_empty())
        .is_some_and(|f| !folder_is_priv(f));
    owner_agent.is_some() || owner_sess.is_some() || in_public_project || primary_origin_verified_non_private
}

/// Read-only MCP handler for `mail_list`.
/// Returns this session's assigned mailbox (if any) and available recipient mailbox slugs,
/// without leaking filesystem paths, session IDs, raw files, private-project mailboxes under
/// Privacy Mode, or mailboxes outside a strict-Team caller's approved communication boundary.
pub(crate) async fn handle_mcp_mail_list(
    state: &Arc<HostState>,
    caller_chat_id: &str,
) -> Result<(String, Value), String> {
    let store = load_roll_store(&state.state_dir).unwrap_or_default();
    let caller_agent = resolve_agent_for_session(state, caller_chat_id);
    let your_mailbox = caller_agent
        .as_ref()
        .and_then(|a| a.mailbox.clone())
        .or_else(|| state.mail.lock().unwrap().of_chat(caller_chat_id).map(|m| m.name.clone()));

    let priv_on = state.any_live_window_safe_share();
    let projects = if priv_on {
        state.workspace.lock().unwrap().store.projects.clone()
    } else {
        Vec::new()
    };
    let sessions = if priv_on {
        state.sessions.read().await.clone()
    } else {
        Vec::new()
    };

    let mut raw_mailboxes = state.mail.lock().unwrap().mailboxes.clone();
    raw_mailboxes.sort_by(|a, b| a.name.cmp(&b.name));

    let mut entries: Vec<Value> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for m in &raw_mailboxes {
        if m.paused {
            continue;
        }
        if priv_on && !mailbox_visible_under_privacy(&store, &projects, &sessions, m) {
            continue;
        }
        let recip_agent = store.agents.iter().find(|a| {
            a.mailbox.as_deref() == Some(m.name.as_str())
                || m.owner_agent_id.as_deref() == Some(a.agent_id.as_str())
        });
        if matches!(
            check_team_mail_route(&store, caller_agent.as_ref(), recip_agent),
            TeamMailRoute::StrictHold { .. }
        ) {
            continue;
        }
        let mut aliases: Vec<String> = m
            .aliases
            .iter()
            .filter(|al| wire::mail::valid_name(al))
            .cloned()
            .collect();
        aliases.sort();
        aliases.dedup();
        names.push(m.name.clone());
        entries.push(json!({
            "name": m.name,
            "aliases": aliases,
        }));
    }

    let own_line = match &your_mailbox {
        Some(mb) => format!("Your mailbox: {mb}"),
        None => "Your mailbox: (none; give this chat a mailbox from its mail icon before calling mail_send)".to_owned(),
    };
    let list_line = if names.is_empty() {
        "Available mailboxes: (none)".to_owned()
    } else {
        format!("Available mailboxes: {}", names.join(", "))
    };
    Ok((
        format!("{own_line}. {list_line}."),
        json!({
            "your_mailbox": your_mailbox,
            "mailboxes": entries,
        }),
    ))
}

/// Drain any authorized strict-Team messages queued in `<state_dir>/team-mail/pending/` for
/// `agent_id` once that agent acquires an active live session (via Roll or Attach), delivering
/// each message into `session_id` and filing it into `<state_dir>/team-mail/done/`.
pub(crate) async fn drain_pending_team_mail(
    state: &Arc<HostState>,
    agent_id: &str,
    session_id: &str,
) -> usize {
    let Ok(store) = load_roll_store(&state.state_dir) else {
        return 0;
    };
    let Some(agent) = store.agents.iter().find(|a| a.agent_id == agent_id) else {
        return 0;
    };
    let mut target_slugs: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    if let Some(ref mb) = agent.mailbox {
        target_slugs.insert(mb.clone());
    }
    {
        let r = state.mail.lock().unwrap();
        for m in &r.mailboxes {
            if m.owner_agent_id.as_deref() == Some(agent_id) || m.chat == session_id {
                target_slugs.insert(m.name.clone());
                for al in &m.aliases {
                    target_slugs.insert(al.clone());
                }
            }
        }
    }
    if target_slugs.is_empty() {
        return 0;
    }

    let pending_dir = team_mail_dir(&state.state_dir).join("pending");
    let done_dir = team_mail_dir(&state.state_dir).join("done");
    let Ok(rd) = std::fs::read_dir(&pending_dir) else {
        return 0;
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("md"))
        .collect();
    files.sort();

    let mut delivered_count = 0usize;
    for path in files {
        let Some((header, words)) = mail::read_message(&path) else {
            continue;
        };
        let to_mb = header.to.trim().to_owned();
        if !target_slugs.contains(&to_mb) {
            continue;
        }
        let Some(filename) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        let delivered = state
            .deliver_team_mail_message(
                session_id,
                &to_mb,
                &filename,
                &path,
                header,
                words,
                None,
            )
            .await;
        if delivered {
            let _ = ensure_owner_dir(&done_dir);
            let _ = std::fs::rename(&path, done_dir.join(&filename));
            delivered_count += 1;
        }
    }
    delivered_count
}

/// List undecided held strict-Team messages from `<state_dir>/team-mail/held/`.
pub(crate) fn list_held_team_mail(state: &HostState, privacy_on: bool) -> Vec<TeamHeldRecord> {
    let held_dir = team_mail_dir(&state.state_dir).join("held");
    let Ok(rd) = std::fs::read_dir(&held_dir) else {
        return Vec::new();
    };
    let store = load_roll_store(&state.state_dir).unwrap_or_default();
    let priv_ids = if privacy_on {
        private_project_ids(state)
    } else {
        Default::default()
    };
    let hidden_teams: std::collections::BTreeSet<String> = if privacy_on {
        store
            .teams
            .iter()
            .filter(|t| priv_ids.contains(&t.project_id))
            .map(|t| t.team_id.clone())
            .collect()
    } else {
        Default::default()
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&p) else {
            continue;
        };
        let Ok(rec) = serde_json::from_str::<TeamHeldRecord>(&raw) else {
            continue;
        };
        if !rec.decision.is_empty() {
            continue;
        }
        if privacy_on
            && (rec.sender_team_id.as_deref().is_some_and(|tid| hidden_teams.contains(tid))
                || rec.recipient_team_id.as_deref().is_some_and(|tid| hidden_teams.contains(tid)))
        {
            continue;
        }
        out.push(rec);
    }
    out.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    out
}

/// Owner decision (`approve` or `refuse`) on a held strict-Team message.
pub(crate) async fn decide_held_team_mail(
    state: &Arc<HostState>,
    held_id: &str,
    decision: &str,
) -> Result<Value, FeatureError> {
    if !held_id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) {
        return Err(FeatureError::InvalidInput {
            message: "invalid held_id".into(),
        });
    }
    if decision != "approve" && decision != "refuse" {
        return Err(FeatureError::InvalidInput {
            message: "decision must be 'approve' or 'refuse'".into(),
        });
    }
    let path = team_mail_dir(&state.state_dir)
        .join("held")
        .join(format!("{held_id}.json"));
    let raw = std::fs::read_to_string(&path).map_err(|_| FeatureError::NotFound {
        message: format!("held team message '{held_id}' not found"),
    })?;
    let mut rec: TeamHeldRecord =
        serde_json::from_str(&raw).map_err(|e| FeatureError::Internal {
            message: format!("corrupt held team mail record: {e}"),
        })?;
    if !rec.decision.is_empty() {
        return Err(FeatureError::Conflict {
            code: Some("HELD_ALREADY_DECIDED".into()),
            message: format!("held message '{held_id}' is already decided ({})", rec.decision),
        });
    }
    rec.decision = decision.to_owned();
    rec.decided_at = crate::now_rfc3339();
    let bytes = serde_json::to_vec_pretty(&rec).map_err(|e| FeatureError::Internal {
        message: format!("serialize held mail: {e}"),
    })?;
    write_atomic_file(&path, &bytes).map_err(|message| FeatureError::Internal { message })?;

    let mut delivered = false;
    if decision == "approve" {
        let stamp = mail::stamp_now();
        let slug = slug_for_file(if rec.subject.is_empty() { "approved" } else { &rec.subject });
        let filename = format!("{stamp}-{}-{slug}.md", rec.sender_mailbox);
        let pending_dir = team_mail_dir(&state.state_dir).join("pending");
        let done_dir = team_mail_dir(&state.state_dir).join("done");
        let _ = ensure_owner_dir(&pending_dir);
        let _ = ensure_owner_dir(&done_dir);
        let pending_path = pending_dir.join(&filename);
        let content = format_team_mail_markdown(
            &rec.sender_mailbox,
            &rec.recipient_mailbox,
            &rec.msg_type,
            "-",
            "no",
            "-",
            &rec.subject,
            &rec.body,
        );
        let _ = write_atomic_file(&pending_path, content.as_bytes());
        // Always re-resolve the recipient's current active session (post-Roll safe; never trust stale held chat_id).
        let current_target_chat = load_roll_store(&state.state_dir)
            .ok()
            .and_then(|s| {
                if let Some(ref aid) = rec.recipient_agent_id {
                    s.agents
                        .iter()
                        .find(|a| a.agent_id == *aid)
                        .and_then(|a| a.active_session_id.clone())
                } else {
                    s.agents
                        .iter()
                        .find(|a| a.mailbox.as_deref() == Some(rec.recipient_mailbox.as_str()))
                        .and_then(|a| a.active_session_id.clone())
                }
            })
            .or_else(|| {
                state
                    .mail
                    .lock()
                    .unwrap()
                    .holder(&rec.recipient_mailbox)
                    .map(|m| m.chat.clone())
            });
        if let Some(ref target_chat) = current_target_chat {
            let header = MailHeader {
                from: rec.sender_mailbox.clone(),
                to: rec.recipient_mailbox.clone(),
                kind: rec.msg_type.clone(),
                re: "-".to_owned(),
                needs_reply: "no".to_owned(),
                touches: "-".to_owned(),
            };
            delivered = state
                .deliver_team_mail_message(
                    target_chat,
                    &rec.recipient_mailbox,
                    &filename,
                    &pending_path,
                    header,
                    rec.body.clone(),
                    Some(rec.sender_chat_id.clone()),
                )
                .await;
            if delivered {
                let _ = std::fs::rename(&pending_path, done_dir.join(&filename));
            }
        }
    }

    Ok(json!({
        "held_id": held_id,
        "decision": decision,
        "delivered": delivered,
    }))
}

/// Bidirectional strict-Team arrival gate for ordinary mailbox files (`to-<strict-mailbox>/`).
/// If the recipient chat belongs to a `strict_comms: true` Team and the sender is outside the
/// Team without an owner-approved ConsultantLink, writes a held record under
/// `<state_dir>/team-mail/held/` and returns `Ok(Some(held_id))` so `mailserve` withholds delivery
/// without touching `HostState.mail.held`.
pub(crate) fn hold_incoming_legacy_mail_if_strict(
    state: &HostState,
    sender_chat: Option<&str>,
    recipient_mailbox: &str,
    recipient_chat: &str,
    header: &MailHeader,
    body: &str,
) -> Result<Option<String>, String> {
    if !session_in_strict_comms_team(&state.state_dir, recipient_chat) {
        return Ok(None);
    }
    let store = load_roll_store(&state.state_dir).unwrap_or_default();
    let recip_agent = resolve_agent_for_session(state, recipient_chat);
    let sender_agent = sender_chat.and_then(|sc| resolve_agent_for_session(state, sc));
    // A confined strict-Team member cannot write the shared mail folder; any file arriving in the
    // shared mail folder claiming a strict-Team sender is therefore forged/unexpected and MUST be held.
    let claimed_strict_sender = sender_agent
        .as_ref()
        .is_some_and(|a| agent_in_strict_team_store(&store, &a.agent_id));
    let route = if claimed_strict_sender {
        TeamMailRoute::StrictHold {
            reason: "Shared mailbox file claims a strict-Team sender; strict-Team members communicate via mail_send only."
                .to_owned(),
        }
    } else {
        check_team_mail_route(&store, sender_agent.as_ref(), recip_agent.as_ref())
    };
    match route {
        TeamMailRoute::LegacyMailbox | TeamMailRoute::StrictAllow => Ok(None),
        TeamMailRoute::StrictHold { reason } => {
            let from_clean = if header.from.trim().is_empty() {
                "unknown".to_owned()
            } else {
                header.from.trim().to_owned()
            };
            check_held_caps(state, &from_clean)?;
            let held_id = format!(
                "tmh_{}_{}",
                crate::now_ms(),
                mail::file_safe(&format!("{from_clean}-{recipient_mailbox}"))
            );
            let rec = TeamHeldRecord {
                id: held_id.clone(),
                gate: "team_comms".to_owned(),
                sender_chat_id: sender_chat.unwrap_or("").to_owned(),
                sender_agent_id: sender_agent.as_ref().map(|a| a.agent_id.clone()),
                sender_mailbox: from_clean,
                recipient_mailbox: recipient_mailbox.to_owned(),
                recipient_agent_id: recip_agent.as_ref().map(|a| a.agent_id.clone()),
                recipient_chat_id: Some(recipient_chat.to_owned()),
                sender_team_id: sender_agent.as_ref().and_then(|a| a.team_id.clone()),
                recipient_team_id: recip_agent.as_ref().and_then(|a| a.team_id.clone()),
                msg_type: header.kind.clone(),
                subject: header.re.clone(),
                body: body.chars().take(MAX_TEAM_MAIL_BODY_BYTES).collect(),
                reason,
                created_at: crate::now_rfc3339(),
                decision: String::new(),
                decided_at: String::new(),
            };
            let path = team_mail_dir(&state.state_dir)
                .join("held")
                .join(format!("{held_id}.json"));
            let bytes = serde_json::to_vec_pretty(&rec)
                .map_err(|e| format!("serialize held incoming strict-Team mail: {e}"))?;
            write_atomic_file(&path, &bytes)?;
            Ok(Some(held_id))
        }
    }
}

/// MCP handler for `crew_request` (including `propose_team_edit`, `add_consultant`,
/// `add_team_consultant`, `request_new_crew`, `add_delegate`).
/// Strictly derives requester identity from `/mcp/<key>` and enforces multi-level anti-spam caps.
pub(crate) async fn handle_mcp_crew_request(
    state: &Arc<HostState>,
    sender_chat_id: &str,
    args: &Value,
) -> Result<(String, Value), String> {
    if !state.flag_on(wire::devflags::AGENT_TEAMS_PREVIEW) {
        return Err("crew_request requires the agent-teams-preview prototype flag to be enabled".into());
    }
    if state.any_live_window_safe_share() {
        return Err("crew_request is unavailable while Privacy Mode is active".into());
    }
    let Some(requester) = resolve_agent_for_session(state, sender_chat_id) else {
        return Err("crew_request can only be called by a Registered Agent session".into());
    };
    let action = args["action"].as_str().unwrap_or("").trim();
    if action.is_empty() {
        return Err("crew_request requires an `action` (propose_team_edit, add_consultant, add_team_consultant, request_new_crew, add_delegate)".into());
    }
    let target_team_id = args["target_team_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| requester.team_id.clone())
        .ok_or_else(|| "target_team_id is required".to_owned())?;

    let summary = args["summary"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Proposed team update")
        .to_owned();

    // Enforce multi-level anti-spam, hourly rate cap (counting validation refusals per D5),
    // and refusal-pause caps before validating/persisting.
    let store = load_roll_store(&state.state_dir).unwrap_or_default();
    let now_ms = crate::now_ms();
    {
        let mut tracker = state.team_requests.lock().unwrap();
        tracker.check_and_record_hourly_attempt(&requester.agent_id, now_ms)?;
        tracker.check_can_submit_all(
            sender_chat_id,
            &requester.agent_id,
            &store.proposals,
            &store.hierarchy_proposals,
            &store.roster_proposals,
            now_ms,
        )?;
    }

    let ops: Vec<TeamEditOp> = match action {
        "propose_team_edit" => {
            serde_json::from_value::<Vec<TeamEditOp>>(args["ops"].clone())
                .map_err(|e| format!("invalid ops array for propose_team_edit: {e}"))?
        }
        "add_consultant" | "add_team_consultant" => {
            let target_kind = if action == "add_team_consultant" {
                "team".to_owned()
            } else {
                "agent".to_owned()
            };
            let target_id = args["target_id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("{action} requires target_id"))?
                .to_owned();
            let note = sanitize_single_line_data(args["note"].as_str().unwrap_or(""), MAX_LINK_NOTE_CHARS);
            let chip_code = match args["chip_code"].as_str().filter(|s| !s.trim().is_empty()) {
                Some(raw) => Some(normalize_chip_code(raw).map_err(|e| e.to_string())?),
                None => None,
            };
            vec![TeamEditOp::LinkConsultant {
                target_kind,
                target_id,
                note,
                chip_code,
            }]
        }
        "request_new_crew" | "add_delegate" => {
            let name = args["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("{action} requires name"))?
                .to_owned();
            let role = args["role"].as_str().unwrap_or("").trim().to_owned();
            let core_mission = args["core_mission"].as_str().unwrap_or("").to_owned();
            let standing_rules = args["standing_rules"].as_str().unwrap_or("").to_owned();
            let owns_summary = args["owns_summary"].as_str().unwrap_or("").to_owned();
            let harness = args["harness"].as_str().unwrap_or("claude").trim().to_owned();
            let mailbox = args["mailbox"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let reports_to = args["reports_to"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| Some(requester.agent_id.clone()));
            let canvas_stage = args["canvas_stage"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let working_folder = args["working_folder"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            vec![TeamEditOp::SpinUpAgent {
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
                inherit_requester_denies: true,
            }]
        }
        other => {
            return Err(format!("unknown crew_request action '{other}'"));
        }
    };

    let prop = submit_team_edit_proposal(state, &requester.agent_id, &target_team_id, &summary, ops)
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
        .record_submitted(sender_chat_id, &prop.proposal_id);

    Ok((
        format!(
            "Proposal {} submitted for owner approval on Team {} (digest {}). No changes have been applied yet.",
            prop.proposal_id, prop.target_team_id, prop.proposal_digest
        ),
        json!({
            "status": "pending_owner_approval",
            "proposal_id": prop.proposal_id,
            "proposal_digest": prop.proposal_digest,
            "target_team_id": prop.target_team_id,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::roll_adapter::update_roll_store;
    use crate::features::tests::test_state;
    use feat_roll::create_agent_record;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COMMS_SEQ: AtomicU64 = AtomicU64::new(1);

    fn make_comms_host(tag: &str, flag_on: bool) -> (PathBuf, Arc<HostState>) {
        let seq = COMMS_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "teams-comms-test-{tag}-{}-{seq}-{}",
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

    fn seed_two_teams(state: &HostState) -> (String, String, String, String, String) {
        {
            let mut w = state.workspace.lock().unwrap();
            if !w.store.projects.iter().any(|p| p.id == "proj_1") {
                w.store.projects.push(wire::Project {
                    id: "proj_1".into(),
                    name: "Core Project".into(),
                    folders: Vec::new(),
                    private: false,
                    ..Default::default()
                });
            }
        }
        let now = crate::now_rfc3339();
        let mut lead_a = create_agent_record(
            "Lead A".into(),
            Some("Lead".into()),
            "Mission A".into(),
            String::new(),
            None,
            Some("lead-a".into()),
            Some("claude".into()),
            now.clone(),
        )
        .unwrap();
        lead_a.agent_id = "agt_lead_a".into();
        lead_a.team_id = Some("team_a".into());
        lead_a.active_session_id = Some("sess_lead_a".into());

        let mut dev_a = create_agent_record(
            "Dev A".into(),
            Some("Dev".into()),
            "Build A".into(),
            String::new(),
            None,
            Some("dev-a".into()),
            Some("claude".into()),
            now.clone(),
        )
        .unwrap();
        dev_a.agent_id = "agt_dev_a".into();
        dev_a.team_id = Some("team_a".into());
        dev_a.active_session_id = Some("sess_dev_a".into());

        let mut sec_b = create_agent_record(
            "Sec B".into(),
            Some("Security".into()),
            "Audit".into(),
            String::new(),
            None,
            Some("sec-b".into()),
            Some("claude".into()),
            now.clone(),
        )
        .unwrap();
        sec_b.agent_id = "agt_sec_b".into();
        sec_b.team_id = Some("team_b".into());
        sec_b.active_session_id = Some("sess_sec_b".into());

        let team_a = TeamRecord {
            team_id: "team_a".into(),
            project_id: "proj_1".into(),
            name: "Core Product".into(),
            description: String::new(),
            parent_agent_id: None,
            supervisor_agent_id: Some("agt_lead_a".into()),
            delegate_agent_ids: vec!["agt_dev_a".into()],
            reports_to: [("agt_dev_a".into(), "agt_lead_a".into())].into_iter().collect(),
            consultant_links: Vec::new(),
            workflow_edges: Vec::new(),
            strict_comms: true,
            allow_review_removal_proposals: false,
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        let team_b = TeamRecord {
            team_id: "team_b".into(),
            project_id: "proj_1".into(),
            name: "Security Team".into(),
            description: String::new(),
            parent_agent_id: None,
            supervisor_agent_id: Some("agt_sec_b".into()),
            delegate_agent_ids: Vec::new(),
            reports_to: Default::default(),
            consultant_links: Vec::new(),
            workflow_edges: Vec::new(),
            strict_comms: false,
            allow_review_removal_proposals: false,
            created_at: now.clone(),
            updated_at: now,
        };

        update_roll_store(&state.state_dir, |s| {
            s.agents.push(lead_a);
            s.agents.push(dev_a);
            s.agents.push(sec_b);
            s.teams.push(team_a);
            s.teams.push(team_b);
            Ok(())
        })
        .unwrap();

        (
            "sess_lead_a".into(),
            "sess_dev_a".into(),
            "sess_sec_b".into(),
            "team_a".into(),
            "team_b".into(),
        )
    }

    #[tokio::test]
    async fn strict_team_mail_holds_unlinked_outside_recipient_isolated_from_legacy_held() {
        let (root, state) = make_comms_host("strictmail", true);
        let (sess_lead_a, _sess_dev_a, _sess_sec_b, _team_a, _team_b) = seed_two_teams(&state);

        // 1. Flag-independent sandbox isolation check: strict team stays strict even when flag is OFF.
        assert!(session_in_strict_comms_team(&state.state_dir, "sess_lead_a"));
        assert!(!session_in_strict_comms_team(&state.state_dir, "sess_sec_b"));
        assert!(!session_in_strict_comms_team(&state.state_dir, "sess_unrelated"));

        // 2. Same-Team mail (lead-a -> dev-a) queues in <state_dir>/team-mail/pending/ while dev-a has no live session.
        let (_, res_same) = handle_mcp_mail_send(
            &state,
            &sess_lead_a,
            &json!({
                "to": "dev-a",
                "subject": "Build brief",
                "body": "Please implement feature X."
            }),
        )
        .await
        .expect("same-team mail must succeed");
        assert_eq!(res_same["from"], "lead-a");
        assert_eq!(res_same["status"], "queued");

        // 2b. Once dev-a's session is live, drain_pending_team_mail delivers queued message and files it into done/.
        let dev_entry: wire::SessionEntry = serde_json::from_value(json!({
            "session_id": "sess_dev_a",
            "agent": "claude",
            "kind": "claude",
            "folder": crate::folder(&root),
            "title": "Dev A",
            "state": wire::SessionState::Idle,
            "updated_at": crate::now_rfc3339(),
        }))
        .unwrap();
        state.sessions.write().await.push(dev_entry);
        let drained = drain_pending_team_mail(&state, "agt_dev_a", "sess_dev_a").await;
        assert_eq!(drained, 1, "queued strict-Team message must drain on session attach/Roll");
        let pending_left = std::fs::read_dir(team_mail_dir(&state.state_dir).join("pending"))
            .unwrap()
            .flatten()
            .count();
        assert_eq!(pending_left, 0, "drained message must leave team-mail/pending/");
        let done_count = std::fs::read_dir(team_mail_dir(&state.state_dir).join("done"))
            .unwrap()
            .flatten()
            .count();
        assert_eq!(done_count, 1, "drained message must move to team-mail/done/");

        // 2c. Bidirectional strict-Team arrival gate holds unlinked outside mail in <state_dir>/team-mail/held/
        //     without touching HostState.mail.held.
        let incoming_hdr = MailHeader {
            from: "sec-b".into(),
            to: "lead-a".into(),
            kind: "request".into(),
            re: "incoming outside".into(),
            needs_reply: "no".into(),
            touches: "-".into(),
        };
        let held_in = hold_incoming_legacy_mail_if_strict(
            &state,
            Some("sess_sec_b"),
            "lead-a",
            "sess_lead_a",
            &incoming_hdr,
            "Unsolicited outside mail",
        )
        .expect("incoming strict gate must succeed");
        assert!(held_in.is_some(), "unlinked outside mail to strict team must be held");
        assert!(state.mail.lock().unwrap().held.is_empty(), "must never touch HostState.mail.held");
        let _ = decide_held_team_mail(&state, held_in.as_deref().unwrap(), "refuse").await;

        // 2c-bis. Forged shared-folder file claiming a strict-Team teammate (`dev-a` -> `lead-a`) MUST also be held!
        let forged_hdr = MailHeader {
            from: "dev-a".into(),
            to: "lead-a".into(),
            kind: "request".into(),
            re: "forged teammate".into(),
            needs_reply: "no".into(),
            touches: "-".into(),
        };
        let held_forged = hold_incoming_legacy_mail_if_strict(
            &state,
            Some("sess_dev_a"),
            "lead-a",
            "sess_lead_a",
            &forged_hdr,
            "Spoofed shared-folder mail",
        )
        .expect("forged strict-sender arrival gate must succeed");
        assert!(held_forged.is_some(), "shared-folder file claiming strict-Team sender must be held");
        let _ = decide_held_team_mail(&state, held_forged.as_deref().unwrap(), "refuse").await;

        // 2c-ter. Symlink overwrite defense on legacy mail_send: planting a symlink at the predicted
        // filename must NEVER overwrite the target canary file!
        #[cfg(unix)]
        {
            let to_sec_b = state.mail_cfg.folder.join("to-sec-b");
            std::fs::create_dir_all(&to_sec_b).unwrap();
            let canary = root.join("canary.txt");
            std::fs::write(&canary, b"DO-NOT-OVERWRITE").unwrap();
            let predicted = to_sec_b.join(format!("{}-sec-b-trap.md", mail::stamp_now()));
            std::os::unix::fs::symlink(&canary, &predicted).unwrap();
            let (_, res_sym) = handle_mcp_mail_send(
                &state,
                "sess_sec_b",
                &json!({
                    "to": "sec-b",
                    "subject": "trap",
                    "body": "should land in -2.md"
                }),
            )
            .await
            .expect("legacy mail_send must avoid symlink collision safely");
            assert_eq!(std::fs::read_to_string(&canary).unwrap(), "DO-NOT-OVERWRITE");
            assert!(
                res_sym["file"].as_str().unwrap().ends_with("-2.md")
                    || res_sym["file"].as_str().unwrap() != predicted.file_name().unwrap().to_str().unwrap()
            );
        }

        // 2d. Legacy mail_send to an unregistered nonexistent mailbox must be refused (no arbitrary dir creation).
        let ghost = handle_mcp_mail_send(
            &state,
            "sess_sec_b",
            &json!({
                "to": "nonexistent-ghost-box",
                "body": "Hello nobody"
            }),
        )
        .await;
        assert!(ghost.is_err(), "legacy mail_send must refuse unregistered nonexistent mailbox");
        assert!(!state.mail_cfg.folder.join("to-nonexistent-ghost-box").exists());

        // 2e. Per-minute mail_send rate limit enforces MAX_MAIL_SEND_PER_MINUTE cleanly.
        {
            let mut tr = state.team_requests.lock().unwrap();
            for _ in 0..MAX_MAIL_SEND_PER_MINUTE {
                assert!(tr.check_and_record_mail_send("sess_rate_test", 100_000).is_ok());
            }
            assert!(tr.check_and_record_mail_send("sess_rate_test", 100_001).is_err());
        }

        // 3. Cross-Team mail without ConsultantLink (lead-a -> sec-b) is HELD in <state_dir>/team-mail/held/
        //    and NEVER added to HostState.mail.held (0.1.1 rollback safety!).
        let (_, res_held) = handle_mcp_mail_send(
            &state,
            &sess_lead_a,
            &json!({
                "to": "sec-b",
                "subject": "Unapproved ping",
                "body": "Can you check this?"
            }),
        )
        .await
        .expect("unlinked cross-team mail must return held status cleanly");
        assert_eq!(res_held["status"], "held");
        assert!(state.mail.lock().unwrap().held.is_empty(), "strict-Team held mail must NEVER touch HostState.mail.held");
        let held_list = list_held_team_mail(&state, false);
        assert_eq!(held_list.len(), 1);
        assert_eq!(held_list[0].gate, "team_comms");

        // 4. Owner refuses held message cleanly.
        let dec = decide_held_team_mail(&state, &held_list[0].id, "refuse")
            .await
            .expect("owner refuse must succeed");
        assert_eq!(dec["decision"], "refuse");
        assert!(list_held_team_mail(&state, false).is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn crew_request_anti_spam_caps_and_3_refusal_pause() {
        let (root, state) = make_comms_host("antispam", true);
        let (sess_lead_a, _sess_dev_a, _sess_sec_b, team_a, _team_b) = seed_two_teams(&state);

        // Submit 3 proposals from the same session -> succeeds.
        for i in 1..=3 {
            let (_, v) = handle_mcp_crew_request(
                &state,
                &sess_lead_a,
                &json!({
                    "action": "request_new_crew",
                    "target_team_id": team_a,
                    "summary": format!("Add helper {i}"),
                    "name": format!("Helper {i}"),
                    "role": "Helper",
                    "harness": "claude"
                }),
            )
            .await
            .expect("within per-session cap");
            assert_eq!(v["status"], "pending_owner_approval");
        }

        // 4th proposal from the same session hits MAX_PENDING_PER_SESSION (3)!
        let err = handle_mcp_crew_request(
            &state,
            &sess_lead_a,
            &json!({
                "action": "request_new_crew",
                "target_team_id": team_a,
                "summary": "Add helper 4",
                "name": "Helper 4",
                "role": "Helper",
                "harness": "claude"
            }),
        )
        .await;
        assert!(err.is_err(), "4th pending proposal from same session must be throttled");

        // Simulate 3 refusals -> agent is paused until owner resets!
        {
            let mut tr = state.team_requests.lock().unwrap();
            tr.record_refusal("agt_lead_a", 1000);
            tr.record_refusal("agt_lead_a", 2000);
            tr.record_refusal("agt_lead_a", 3000);
            let check = tr.check_can_submit("other_sess", "agt_lead_a", &[], 1_000_000);
            assert!(check.is_err(), "agent must be paused after 3 refusals");
            tr.reset_agent_pause("agt_lead_a");
            assert!(tr.check_can_submit("other_sess", "agt_lead_a", &[], 1_000_000).is_ok());
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn fresh_install_mail_send_and_mail_list_work_without_teams_flag_and_respect_privacy_mode() {
        let (root, state) = make_comms_host("freshmail", false);
        let pub_dir = root.join("public-proj");
        let priv_dir = root.join("private-proj");
        std::fs::create_dir_all(&pub_dir).unwrap();
        std::fs::create_dir_all(&priv_dir).unwrap();

        {
            let mut w = state.workspace.lock().unwrap();
            w.store.projects.push(wire::Project {
                id: "proj_pub".into(),
                name: "Public".into(),
                folders: vec![pub_dir.display().to_string()],
                chats: vec!["sess_docs_1".into(), "sess_docs_2".into()],
                private: false,
                ports: Vec::new(),
                review: Vec::new(),
            });
            w.store.projects.push(wire::Project {
                id: "proj_priv".into(),
                name: "Secret".into(),
                folders: vec![priv_dir.display().to_string()],
                chats: vec!["sess_secret".into()],
                private: true,
                ports: Vec::new(),
                review: Vec::new(),
            });
        }
        for (sid, dir) in [
            ("sess_docs_1", &pub_dir),
            ("sess_docs_2", &pub_dir),
            ("sess_secret", &priv_dir),
        ] {
            let entry: wire::SessionEntry = serde_json::from_value(json!({
                "session_id": sid,
                "agent": "claude",
                "kind": "claude",
                "folder": crate::folder(dir),
                "title": sid,
                "state": wire::SessionState::Idle,
                "updated_at": crate::now_rfc3339(),
            }))
            .unwrap();
            state.sessions.write().await.push(entry);
        }

        // Unassigned chat gets clear fresh-install error pointing to the mail icon.
        let err = handle_mcp_mail_send(
            &state,
            "sess_unassigned",
            &json!({ "to": "docs-2", "body": "hi" }),
        )
        .await
        .expect_err("unassigned chat must fail cleanly");
        assert!(
            err.contains("give this chat a mailbox from its mail icon before calling mail_send"),
            "{err}"
        );

        // Assign legacy chat mailboxes (no Agent Roster, no AGENT_TEAMS_PREVIEW).
        let mk_box = |name: &str, chat: &str, aliases: Vec<&str>, owner_agent_id: Option<&str>, paused: bool| mail::Mailbox {
            name: name.into(),
            chat: chat.into(),
            aliases: aliases.into_iter().map(str::to_owned).collect(),
            since: String::new(),
            since_ms: 0,
            alias_since_ms: Default::default(),
            alias_origin_folder: Default::default(),
            owner_agent_id: owner_agent_id.map(str::to_owned),
            paused,
        };
        {
            let mut r = state.mail.lock().unwrap();
            r.mailboxes.push(mk_box("docs-1", "sess_docs_1", vec!["docs-old"], None, false));
            r.mailboxes.push(mk_box("docs-2", "sess_docs_2", vec![], None, false));
            r.mailboxes.push(mk_box("secret-box", "sess_secret", vec![], None, false));
            r.mailboxes.push(mk_box("orphan-box", "sess_missing", vec![], None, false));
            r.mailboxes.push(mk_box("paused-box", "sess_paused", vec![], None, true));
        }

        // Fresh-install mail_send works with default needs_reply ("no") and Gateway-bound `from:`.
        let (_, sent) = handle_mcp_mail_send(
            &state,
            "sess_docs_1",
            &json!({ "to": "docs-2", "body": "Hello from fresh install!" }),
        )
        .await
        .expect("fresh-install legacy mail_send must succeed");
        assert_eq!(sent["status"], "sent");
        assert_eq!(sent["from"], "docs-1");
        assert_eq!(sent["to"], "docs-2");
        let written_file = state
            .mail_cfg
            .folder
            .join("to-docs-2")
            .join(sent["file"].as_str().unwrap());
        let raw = std::fs::read_to_string(&written_file).unwrap();
        assert!(raw.contains("from: docs-1\n") && raw.contains("to: docs-2\n") && raw.contains("needs-reply: no\n"), "{raw}");

        // Boolean `needs_reply: true` is accepted cleanly as "yes".
        let (_, sent_bool) = handle_mcp_mail_send(
            &state,
            "sess_docs_1",
            &json!({ "to": "docs-2", "body": "Need reply", "needs_reply": true }),
        )
        .await
        .expect("boolean needs_reply must succeed");
        let raw_bool = std::fs::read_to_string(
            state
                .mail_cfg
                .folder
                .join("to-docs-2")
                .join(sent_bool["file"].as_str().unwrap()),
        )
        .unwrap();
        assert!(raw_bool.contains("needs-reply: yes\n"), "{raw_bool}");

        // Alias routing: sending to `docs-old` (alias of `docs-1`) writes into canonical `to-docs-1/`
        // and never recreates a dead `to-docs-old/` folder.
        let (_, sent_alias) = handle_mcp_mail_send(
            &state,
            "sess_docs_2",
            &json!({ "to": "docs-old", "body": "Sent via alias" }),
        )
        .await
        .expect("alias mail_send must route to canonical mailbox");
        assert_eq!(sent_alias["to"], "docs-1");
        assert!(
            state
                .mail_cfg
                .folder
                .join("to-docs-1")
                .join(sent_alias["file"].as_str().unwrap())
                .is_file()
        );
        assert!(
            !state.mail_cfg.folder.join("to-docs-old").exists(),
            "alias send must not recreate legacy to-docs-old/ directory"
        );

        // Paused recipient is refused cleanly (in normal mode).
        let paused_err = handle_mcp_mail_send(
            &state,
            "sess_docs_1",
            &json!({ "to": "paused-box", "body": "hello paused" }),
        )
        .await
        .expect_err("paused mailbox must be refused");
        assert!(paused_err.contains("recipient mailbox 'paused-box' is paused"), "{paused_err}");

        // Normal mode `mail_list`: lists active mailboxes (omitting paused) with zero paths or session IDs.
        let (list_txt, list_val) = handle_mcp_mail_list(&state, "sess_docs_1")
            .await
            .expect("mail_list must succeed");
        assert_eq!(list_val["your_mailbox"], "docs-1");
        let listed_names: Vec<&str> = list_val["mailboxes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(listed_names, vec!["docs-1", "docs-2", "orphan-box", "secret-box"]);
        let serialized = format!("{list_txt}\n{list_val}");
        assert!(!serialized.contains("sess_docs_1") && !serialized.contains(&pub_dir.display().to_string()), "must never leak session IDs or paths: {serialized}");

        // Turn Privacy Mode ON for a live window: `mail_list` MUST hide `secret-box` and unresolvable `orphan-box`,
        // and `mail_send` from public chat to `secret-box` MUST fail with the generic not-registered error!
        {
            let mut w = state.workspace.lock().unwrap();
            w.store.set_safe_share("win-1", true, 1);
        }
        state.set_test_open_window("win-1", true);
        let (_, priv_list) = handle_mcp_mail_list(&state, "sess_docs_1")
            .await
            .expect("mail_list under Privacy Mode must succeed");
        let priv_names: Vec<&str> = priv_list["mailboxes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(priv_names, vec!["docs-1", "docs-2"]);

        let priv_send_err = handle_mcp_mail_send(
            &state,
            "sess_docs_1",
            &json!({ "to": "secret-box", "body": "probe" }),
        )
        .await
        .expect_err("non-private mail_send to private mailbox under Privacy Mode must be refused");
        assert!(priv_send_err.contains("is not registered and has no existing mailbox folder"), "{priv_send_err}");

        // Paused private/unresolvable mailbox under Privacy Mode MUST also return the generic
        // not-registered error (never leaking "is paused" before the Privacy Mode guard!).
        let priv_paused_err = handle_mcp_mail_send(
            &state,
            "sess_docs_1",
            &json!({ "to": "paused-box", "body": "probe paused" }),
        )
        .await
        .expect_err("unresolvable paused mailbox under Privacy Mode must not leak paused status");
        assert!(
            priv_paused_err.contains("is not registered and has no existing mailbox folder")
                && !priv_paused_err.contains("is paused"),
            "{priv_paused_err}"
        );

        // Negative-control sandbox check: agent sessions pass `mailbox_dir = None`, which denies
        // raw filesystem writes into the mail folder (whereas passing `Some(mail_dir)` would allow it).
        // Placed under `target/` rather than `/tmp` since `/tmp` is a standard OS temp RW root.
        let home_fake = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!("pioneer-mb-sb-neg-{}-{}", std::process::id(), crate::now_ms()));
        let mb_fake = home_fake.join("agent-mailbox");
        let proj_fake = home_fake.join("proj");
        std::fs::create_dir_all(&mb_fake).unwrap();
        std::fs::create_dir_all(&proj_fake).unwrap();
        let prof_no_mb = crate::sandbox::SandboxProfile::for_session(&proj_fake, &[], &[], &[], None, &[], &[], &home_fake);
        let prof_with_mb = crate::sandbox::SandboxProfile::for_session(&proj_fake, &[], &[], &[], Some(&mb_fake), &[], &[], &home_fake);
        assert!(!prof_no_mb.allows_write(&mb_fake.join("to-docs-2/forged.md")), "gateway-owned mailbox must not be writable by agent sandbox");
        assert!(prof_with_mb.allows_write(&mb_fake.join("to-docs-2/forged.md")), "negative control: passing mailbox_dir would have allowed raw writes");
        let _ = std::fs::remove_dir_all(&home_fake);

        // Strict-Team caller calling `mail_list` sees ONLY same-team / approved-consultant mailboxes!
        let _ = std::fs::remove_dir_all(&root);
        let (root2, state2) = make_comms_host("strictlist", true);
        let (sess_lead_a, _sess_dev_a, _sess_sec_b, _team_a, _team_b) = seed_two_teams(&state2);
        {
            let mut r = state2.mail.lock().unwrap();
            for (mb, sid, aid) in [
                ("lead-a", "sess_lead_a", "agt_lead_a"),
                ("dev-a", "sess_dev_a", "agt_dev_a"),
                ("sec-b", "sess_sec_b", "agt_sec_b"),
            ] {
                r.mailboxes.push(mk_box(mb, sid, vec![], Some(aid), false));
            }
        }
        let (_, strict_list) = handle_mcp_mail_list(&state2, &sess_lead_a)
            .await
            .expect("strict-team mail_list must succeed");
        let strict_names: Vec<&str> = strict_list["mailboxes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(strict_names, vec!["dev-a", "lead-a"], "unlinked outside mailbox sec-b must be hidden from strict-team caller");
        let _ = std::fs::remove_dir_all(&root2);
    }
}
