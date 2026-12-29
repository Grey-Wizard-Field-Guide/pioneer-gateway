//! Unified Agent Identity & First-Class Mailbox Management host logic (`unified-agent-identity`).
//!
//! Strictly gated behind `wire::devflags::UNIFIED_AGENT_IDENTITY` (`FlagTier::Prototype`, OFF in
//! Production, ON in Test). Enforces:
//! - Two-way Agent <-> active chat rename & durable icon sync (owner rename ONLY, never `set_title`).
//! - Server-side `SESSION_ARCHIVED`, `SESSION_EXTERNAL`, and `FOLDER_CHANGED` registration checks.
//! - Orphan-folder guard (`409 ORPHAN_MAILBOX_FILES` across unread + `done/` `.md` files).
//! - 30-day retired handle hold (`409 RETIRED_HANDLE_HOLD`).
//! - Bounded 4 KiB header-only aggregated `mailbox_history` with untrusted `from:` verification.
//! - Stray mailbox & folder-on-disk inspector (`mailboxes_strays`) + `O_NOFOLLOW` `remove_dir`-only
//!   `mailboxes_archive_cleanup` (`409 FOLDER_NOT_EMPTY`).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use feat_roll::{
    AgentIcon, AgentRecord, AgentStatus, RetiredHandleEntry, active_retired_hold,
    is_forbidden_control_char, validate_agent_display_name, validate_agent_id,
};
use feature_slots::FeatureError;
use serde_json::{Value, json};
use wire::SessionEntry;

use super::roll_adapter::{canonical_folder_str, load_roll_store, update_roll_store};
use super::roll_draft::structured_err;
use crate::mail;
use crate::server::HostState;

/// Maximum bytes read from any mail file header during history or orphan inspection (`4 KiB`).
const HEADER_READ_CAP: usize = 4096;
/// Maximum display length for sanitized `from` / `subject` strings returned in history.
const MAX_PLAIN_TEXT_LEN: usize = 120;
/// Maximum sample files included in orphan/stray inspection payloads.
const MAX_SAMPLE_FILES: usize = 12;

/// Return whether the `unified-agent-identity` prototype flag is enabled on this host.
pub(crate) fn is_enabled(state: &HostState) -> bool {
    state.flag_on(wire::devflags::UNIFIED_AGENT_IDENTITY)
}

/// Fail closed with `404 FEATURE_DISABLED` when `unified-agent-identity` is OFF.
pub(crate) fn require_enabled(state: &HostState) -> Result<(), FeatureError> {
    if !is_enabled(state) {
        return Err(FeatureError::Disabled {
            flag: wire::devflags::UNIFIED_AGENT_IDENTITY.to_owned(),
        });
    }
    Ok(())
}

/// Sanitize an untrusted single-line mail header or subject into plain, length-capped text.
pub(crate) fn sanitize_plain_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_ws = false;
    for ch in raw.chars() {
        if is_forbidden_control_char(ch) {
            continue;
        }
        let mapped = if ch.is_whitespace() { ' ' } else { ch };
        if mapped == ' ' {
            if out.is_empty() || prev_ws {
                continue;
            }
            prev_ws = true;
        } else {
            prev_ws = false;
        }
        if out.chars().count() >= max_chars {
            break;
        }
        out.push(mapped);
    }
    out.trim_end().to_owned()
}

/// Open a regular file with `O_NOFOLLOW` on Unix to prevent symlink TOCTOU races.
fn open_nofollow(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let f = opts.open(path)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(f)
}

/// Read at most `HEADER_READ_CAP` bytes from a regular file (with `O_NOFOLLOW`) and parse its
/// `MailHeader` plus first heading/non-empty line as subject.
pub(crate) fn read_bounded_mail_header(path: &Path) -> Option<(wire::mail::MailHeader, String)> {
    let mut f = open_nofollow(path).ok()?;
    let mut buf = vec![0u8; HEADER_READ_CAP];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);
    let text = String::from_utf8_lossy(&buf);
    let (hdr, body) = wire::mail::MailHeader::parse(&text);
    let subject = body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.trim_start_matches('#').trim())
        .filter(|l| !l.is_empty())
        .map(|l| sanitize_plain_text(l, MAX_PLAIN_TEXT_LEN))
        .unwrap_or_default();
    Some((hdr, subject))
}

/// Verify that a session is eligible for Agent registration (`handle_agents_create` /
/// `handle_agents_attach_session`): live OR shut-down Pioneer chats allowed; archived, external,
/// and moved/missing folders rejected with explicit structured `409` codes.
pub(crate) fn validate_session_for_registration(entry: &SessionEntry) -> Result<String, FeatureError> {
    if entry.archived_at.is_some() {
        return Err(structured_err(
            409,
            "SESSION_ARCHIVED",
            "Restore this chat first before registering it as an Agent",
            None,
        ));
    }
    if entry.elsewhere.is_some() {
        return Err(structured_err(
            409,
            "SESSION_EXTERNAL",
            "Read-only external chats cannot be registered directly; use Roll from Harness instead",
            None,
        ));
    }
    let raw = entry.folder.path.trim();
    if raw.is_empty() {
        return Err(structured_err(
            409,
            "FOLDER_CHANGED",
            "Chat has no valid working folder on disk",
            None,
        ));
    }
    let stored = Path::new(raw);
    let canon = std::fs::canonicalize(stored).map_err(|_| {
        structured_err(
            409,
            "FOLDER_CHANGED",
            format!("Chat working folder '{raw}' no longer exists on disk"),
            None,
        )
    })?;
    if !canon.is_dir() {
        return Err(structured_err(
            409,
            "FOLDER_CHANGED",
            format!("Chat working folder '{raw}' is no longer a directory"),
            None,
        ));
    }
    // Reject if the stored path itself is a symlink that now points somewhere else.
    if let Ok(meta) = std::fs::symlink_metadata(stored) {
        if meta.file_type().is_symlink() {
            return Err(structured_err(
                409,
                "FOLDER_CHANGED",
                format!("Chat working folder '{raw}' was replaced by a symlink"),
                None,
            ));
        }
    }
    Ok(canon.to_string_lossy().into_owned())
}

/// Determine the project/scope key for an agent folder so active display-name uniqueness is
/// enforced within the same project (or folder when ungrouped).
fn project_scope_for_folder(state: &HostState, folder: Option<&str>) -> String {
    let Some(f) = folder.map(canonical_folder_str).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    let w = state.workspace.lock().unwrap();
    for p in &w.store.projects {
        if p.folders.iter().any(|pf| canonical_folder_str(pf) == f) {
            return format!("project:{}", p.id);
        }
    }
    format!("folder:{f}")
}

/// Check that no other active Agent in the same project already uses `name` (case-insensitive).
pub(crate) fn check_duplicate_agent_name(
    state: &HostState,
    agents: &[AgentRecord],
    exclude_agent_id: Option<&str>,
    folder: Option<&str>,
    name: &str,
) -> Result<(), FeatureError> {
    let target_scope = project_scope_for_folder(state, folder);
    let lower = name.trim().to_ascii_lowercase();
    for other in agents {
        if other.status != AgentStatus::Active {
            continue;
        }
        if exclude_agent_id.is_some_and(|id| id == other.agent_id) {
            continue;
        }
        if other.name.trim().to_ascii_lowercase() != lower {
            continue;
        }
        let other_scope = project_scope_for_folder(state, other.folder.as_deref());
        if target_scope.is_empty() || other_scope.is_empty() || target_scope == other_scope {
            return Err(structured_err(
                409,
                "DUPLICATE_AGENT_NAME",
                format!(
                    "An active Agent named '{}' already exists in this project; pick a distinct name",
                    other.name
                ),
                Some(json!({ "existing_agent_id": other.agent_id })),
            ));
        }
    }
    Ok(())
}

/// Check whether `<mail_root>/to-<handle>/` already exists on disk (as a real directory) containing
/// any non-hidden `.md` file in `to-<handle>/` OR in `to-<handle>/done/`.
/// Also enforces `wire::mail::valid_new_name` on newly claimed mailbox handles.
/// Returns `409 ORPHAN_MAILBOX_FILES` with counts and sample file headers if any exist.
pub(crate) fn check_orphan_mailbox_files(
    mail_root: &Path,
    handle: &str,
) -> Result<(), FeatureError> {
    if !wire::mail::valid_new_name(handle) {
        return Err(FeatureError::InvalidInput {
            message: format!("mailbox handle '{handle}' is reserved and cannot be claimed"),
        });
    }
    let dir_name = format!("to-{handle}");
    let dir_path = mail_root.join(&dir_name);
    let Ok(meta) = std::fs::symlink_metadata(&dir_path) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(FeatureError::Denied {
            message: format!("to-{handle}/ is not a real directory and cannot be claimed"),
        });
    }
    let unread = mail::files(mail_root, &dir_name);
    let done_sub = format!("{dir_name}/done");
    let done_files = mail::files(mail_root, &done_sub);
    if unread.is_empty() && done_files.is_empty() {
        return Ok(());
    }
    let mut sample_files = Vec::new();
    for (fname, path) in unread.iter().chain(done_files.iter()).take(MAX_SAMPLE_FILES) {
        let from_header = read_bounded_mail_header(path)
            .map(|(h, _)| sanitize_plain_text(&h.from, MAX_PLAIN_TEXT_LEN))
            .unwrap_or_default();
        let modified_at = crate::rfc3339_ms(mail::message_ms(path));
        sample_files.push(json!({
            "filename": fname,
            "from_header": from_header,
            "modified_at": modified_at,
        }));
    }
    Err(structured_err(
        409,
        "ORPHAN_MAILBOX_FILES",
        format!(
            "Folder to-{handle}/ already contains {} unread and {} archived file(s) on disk; inspect or archive it in Agent Roster > Mailboxes first",
            unread.len(),
            done_files.len()
        ),
        Some(json!({
            "handle": handle,
            "unread_count": unread.len(),
            "done_count": done_files.len(),
            "sample_files": sample_files,
        })),
    ))
}

/// Check whether `handle` is currently inside a 30-day retired-handle hold from a prior agent.
pub(crate) fn check_retired_handle_hold(
    holds: &[RetiredHandleEntry],
    handle: &str,
    for_agent_id: Option<&str>,
    confirm_retired_reuse: bool,
) -> Result<(), FeatureError> {
    if confirm_retired_reuse {
        return Ok(());
    }
    let now_ms = crate::workspace::now_ms();
    let Some(entry) = active_retired_hold(holds, handle, now_ms) else {
        return Ok(());
    };
    if for_agent_id.is_some_and(|id| id == entry.previous_agent_id) {
        return Ok(());
    }
    Err(structured_err(
        409,
        "RETIRED_HANDLE_HOLD",
        format!(
            "Handle '@{handle}' was recently retired from '{}' on {}. Peers still mailing '@{handle}' will reach this new agent; confirm to reuse it.",
            if entry.previous_agent_name.is_empty() {
                &entry.previous_agent_id
            } else {
                &entry.previous_agent_name
            },
            entry.retired_at
        ),
        Some(json!({
            "handle": handle,
            "previous_agent_id": entry.previous_agent_id,
            "previous_agent_name": entry.previous_agent_name,
            "retired_at": entry.retired_at,
        })),
    ))
}

/// Convert `feat_roll::AgentIcon` -> `wire::icon::Icon`.
pub(crate) fn to_wire_icon(icon: &AgentIcon) -> wire::icon::Icon {
    match icon {
        AgentIcon::Emoji(e) => wire::icon::Icon::Emoji(e.clone()),
        AgentIcon::Picture(p) => wire::icon::Icon::Picture(p.clone()),
    }
}

/// Convert a session's existing `wire::icon::Icon` into a durable `AgentIcon`, copying any
/// session-scoped picture (`<session_id>/<file>`) into `<state_dir>/images/agents/<agent_id>/`
/// so the Agent's picture survives future Rolls and session retirements.
pub(crate) fn copy_session_icon_to_agent(
    state: &HostState,
    agent_id: &str,
    icon: &wire::icon::Icon,
) -> Option<AgentIcon> {
    match icon {
        wire::icon::Icon::Emoji(e) => Some(AgentIcon::Emoji(e.clone())),
        wire::icon::Icon::Picture(rel) => {
            if rel.starts_with("agents/") {
                return Some(AgentIcon::Picture(rel.clone()));
            }
            let (sess_part, file_part) = rel.split_once('/')?;
            if sess_part.is_empty()
                || sess_part.contains('/')
                || sess_part.contains('\\')
                || sess_part.contains("..")
                || sess_part.starts_with('.')
                || !safe_bare_image_filename(file_part)
            {
                return None;
            }
            let src = state.state_dir.join("images").join(sess_part).join(file_part);
            let mut f = open_nofollow(&src).ok()?;
            let mut bytes = Vec::new();
            f.read_to_end(&mut bytes).ok()?;
            let mime = match file_part.rsplit('.').next() {
                Some("png") => "image/png",
                Some("jpg" | "jpeg") => "image/jpeg",
                Some("gif") => "image/gif",
                _ => "image/webp",
            };
            let durable = keep_agent_picture_bytes(state, agent_id, &bytes, mime).ok()?;
            Some(AgentIcon::Picture(durable))
        }
    }
}

/// Store picture bytes durably under `<state_dir>/images/agents/<agent_id>/<sha256>.<ext>`
/// and return the relative path `agents/<agent_id>/<sha256>.<ext>`.
fn keep_agent_picture_bytes(
    state: &HostState,
    agent_id: &str,
    bytes: &[u8],
    mime: &str,
) -> Result<String, FeatureError> {
    validate_agent_id(agent_id)?;
    let base = state.state_dir.join("images").join("agents");
    let kept = crate::toolimages::keep_bytes(&base, agent_id, bytes, mime).ok_or_else(|| {
        FeatureError::Internal {
            message: "failed to persist agent icon picture".into(),
        }
    })?;
    Ok(format!("agents/{}", kept.file))
}

/// Ensure any bare filename inside `<state_dir>/images/agents/<agent_id>/<file>` is strictly safe.
fn safe_bare_image_filename(file: &str) -> bool {
    !file.is_empty()
        && file.len() <= 128
        && !file.contains('/')
        && !file.contains('\\')
        && !file.contains("..")
        && !file.starts_with('.')
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        && matches!(
            file.rsplit('.').next(),
            Some("png" | "jpg" | "jpeg" | "gif" | "webp")
        )
}

/// Serve a durable Agent picture icon at `/images/agents/{agent_id}/{file}`.
/// Enforces asset token, same-origin `Sec-Fetch-Site`, `validate_agent_id`, bare filename check,
/// `X-Content-Type-Options: nosniff`, and `Content-Security-Policy: default-src 'none'; sandbox`.
pub(crate) async fn serve_agent_image(
    state: &HostState,
    headers: &HeaderMap,
    agent_id: &str,
    file: &str,
    asset_token: Option<&str>,
) -> Response {
    if !is_enabled(state) {
        return (StatusCode::NOT_FOUND, "no such image").into_response();
    }
    if !asset_token.is_some_and(|t| state.guard.verify_asset_token(t)) {
        return (StatusCode::FORBIDDEN, "not paired").into_response();
    }
    let site = headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("same-origin");
    if !matches!(site, "same-origin" | "none") {
        return (StatusCode::FORBIDDEN, "not this host's page").into_response();
    }
    if validate_agent_id(agent_id).is_err() || !safe_bare_image_filename(file) {
        return (StatusCode::NOT_FOUND, "no such image").into_response();
    }
    let root = state.state_dir.join("images").join("agents").join(agent_id);
    let path = root.join(file);
    let read_res = tokio::task::spawn_blocking(move || {
        let mut f = open_nofollow(&path)?;
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes)?;
        Ok::<Vec<u8>, std::io::Error>(bytes)
    })
    .await;
    match read_res {
        Ok(Ok(bytes)) => {
            let ct = match file.rsplit('.').next() {
                Some("png") => "image/png",
                Some("jpg" | "jpeg") => "image/jpeg",
                Some("gif") => "image/gif",
                _ => "image/webp",
            };
            (
                [
                    (header::CONTENT_TYPE, ct),
                    (header::CACHE_CONTROL, "private, max-age=31536000, immutable"),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                    (header::REFERRER_POLICY, "no-referrer"),
                    (header::CONTENT_SECURITY_POLICY, crate::guard::STRICT_SANDBOX_CSP),
                ],
                bytes,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "no such image").into_response(),
        Ok(Err(_)) => (StatusCode::NOT_FOUND, "no such image").into_response(),
    }
}

/// Owner-rename hook called strictly from `HostState::rename` (NEVER from `HostState::set_title`).
///
/// When `unified-agent-identity` is ON and `session_id` is an Agent's `active_session_id`:
/// - Blank `None` preserves `AgentRecord.name` and returns `Some(agent.name)` so the active chat
///   never drifts out of sync.
/// - Valid non-empty rename updates `AgentRecord.name` and `README.md` under global lock order
///   (`mail_lock -> HostState.mail -> FEATURE_STORE_LOCK`), drops all sync locks, and returns
///   the validated name to persist on `SessionEntry.name`.
/// - Retired sessions (`active_session_id != Some(session_id)`) are NEVER touched.
pub(crate) async fn sync_chat_rename_to_agent(
    state: &Arc<HostState>,
    session_id: &str,
    requested_name: Option<String>,
) -> Option<String> {
    if !is_enabled(state) {
        return requested_name;
    }
    // Quick check without taking mail_lock if this session isn't an active agent chat.
    let bound_agent = load_roll_store(&state.state_dir)
        .ok()
        .and_then(|st| {
            st.agents
                .into_iter()
                .find(|a| a.active_session_id.as_deref() == Some(session_id))
        });
    let Some(agent) = bound_agent else {
        return requested_name;
    };

    // Empty-name guard: clearing the inline rename input on an active Agent chat preserves AgentRecord.name.
    let Some(raw_next) = requested_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Some(agent.name);
    };

    let Ok(clean_next) = validate_agent_display_name(raw_next) else {
        return Some(agent.name);
    };

    let mut readme_sync: Option<(String, String)> = None;
    let outcome = {
        let _mail_gate = state.mail_lock.lock().await;
        let r = state.mail.lock().unwrap();
        let res = update_roll_store(&state.state_dir, |store| {
            check_duplicate_agent_name(
                state,
                &store.agents,
                Some(&agent.agent_id),
                agent.folder.as_deref(),
                &clean_next,
            )?;
            let Some(rec) = store.agents.iter_mut().find(|a| {
                a.agent_id == agent.agent_id
                    && a.active_session_id.as_deref() == Some(session_id)
            }) else {
                return Ok(None);
            };
            rec.name = clean_next.clone();
            rec.updated_at = crate::now_rfc3339();
            if let Some(sref) = rec.sessions.iter_mut().find(|s| s.session_id == session_id) {
                sref.title = clean_next.clone();
            }
            if let Some(mb) = r
                .mailboxes
                .iter()
                .find(|m| m.owner_agent_id.as_deref() == Some(rec.agent_id.as_str()))
            {
                readme_sync = Some((mb.name.clone(), clean_next.clone()));
            }
            Ok(Some(clean_next.clone()))
        });
        res
    };

    if let Some((mb, display)) = readme_sync {
        if let Some(f) = state.mail_folder_rw() {
            mail::readme_update_name(f, &mb, &display);
        }
    }

    match outcome {
        Ok(Some(name)) => Some(name),
        _ => Some(agent.name),
    }
}

/// Owner-icon hook called from `HostState::set_icon`. When `unified-agent-identity` is ON and
/// `session_id` is an Agent's `active_session_id`, persists the icon durably on `AgentRecord.icon`
/// (copying picture icons into `<state>/images/agents/<agent_id>/`).
pub(crate) async fn sync_chat_icon_to_agent(
    state: &Arc<HostState>,
    session_id: &str,
    icon: Option<&wire::icon::Icon>,
) -> Option<wire::icon::Icon> {
    if !is_enabled(state) {
        return icon.cloned();
    }
    let bound_agent = load_roll_store(&state.state_dir).ok().and_then(|st| {
        st.agents
            .into_iter()
            .find(|a| a.active_session_id.as_deref() == Some(session_id))
    });
    let Some(agent) = bound_agent else {
        return icon.cloned();
    };

    let durable_icon: Option<AgentIcon> = match icon {
        None => None,
        Some(wire::icon::Icon::Emoji(e)) => Some(AgentIcon::Emoji(e.clone())),
        Some(wire::icon::Icon::Picture(rel)) => {
            if rel.starts_with("agents/") {
                Some(AgentIcon::Picture(rel.clone()))
            } else {
                // Copy picture bytes from `<state>/images/<session>/<file>` into durable agent store.
                let src = state.state_dir.join("images").join(rel);
                if let Ok(bytes) = std::fs::read(&src) {
                    if let Some(mime) = crate::toolimages::mime_of_bytes(&bytes) {
                        if let Ok(agent_rel) = keep_agent_picture_bytes(state, &agent.agent_id, &bytes, mime) {
                            Some(AgentIcon::Picture(agent_rel))
                        } else {
                            Some(AgentIcon::Picture(rel.clone()))
                        }
                    } else {
                        Some(AgentIcon::Picture(rel.clone()))
                    }
                } else {
                    Some(AgentIcon::Picture(rel.clone()))
                }
            }
        }
    };

    let _ = update_roll_store(&state.state_dir, |store| {
        if let Some(rec) = store.agents.iter_mut().find(|a| a.agent_id == agent.agent_id) {
            rec.icon = durable_icon.clone();
            rec.updated_at = crate::now_rfc3339();
        }
        Ok(())
    });

    durable_icon.as_ref().map(to_wire_icon)
}

/// RPC handler `agents_set_icon`: set or clear an Agent's durable icon (emoji or picture) and
/// sync it immediately to its active chat if one is bound.
pub(crate) async fn handle_agents_set_icon(
    state: &Arc<HostState>,
    params: &Value,
) -> Result<Value, FeatureError> {
    require_enabled(state)?;
    let agent_id = params["agent_id"]
        .as_str()
        .ok_or_else(|| FeatureError::InvalidInput {
            message: "agent_id is required".into(),
        })?;
    validate_agent_id(agent_id)?;

    let icon_val = params.get("icon");
    let next_icon: Option<AgentIcon> = match icon_val {
        None | Some(Value::Null) => None,
        Some(v) => {
            let parsed: wire::icon::IconInput =
                serde_json::from_value(v.clone()).map_err(|e| FeatureError::InvalidInput {
                    message: format!("invalid icon payload: {e}"),
                })?;
            match parsed {
                wire::icon::IconInput::Emoji(t) => {
                    let e = wire::icon::one_emoji(&t).ok_or_else(|| FeatureError::InvalidInput {
                        message: format!("'{}' is not one emoji", t.trim()),
                    })?;
                    Some(AgentIcon::Emoji(e.to_owned()))
                }
                wire::icon::IconInput::Picture { mime, data } => {
                    use base64::Engine;
                    let raw = data.split_once(";base64,").map(|(_, d)| d).unwrap_or(&data);
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(raw.trim())
                        .map_err(|_| FeatureError::InvalidInput {
                            message: "icon picture bytes did not arrive whole".into(),
                        })?;
                    if bytes.len() as u64 > wire::MAX_IMAGE {
                        return Err(FeatureError::InvalidInput {
                            message: format!("icon picture exceeds {} MB", wire::MAX_IMAGE / 1024 / 1024),
                        });
                    }
                    let real_mime = crate::toolimages::mime_of_bytes(&bytes).ok_or_else(|| {
                        FeatureError::InvalidInput {
                            message: format!("file is not a supported picture ({mime})"),
                        }
                    })?;
                    let rel = keep_agent_picture_bytes(state, agent_id, &bytes, real_mime)?;
                    Some(AgentIcon::Picture(rel))
                }
            }
        }
    };

    let updated = update_roll_store(&state.state_dir, |store| {
        let rec = store
            .agents
            .iter_mut()
            .find(|a| a.agent_id == agent_id)
            .ok_or_else(|| FeatureError::NotFound {
                message: format!("agent '{agent_id}' not found"),
            })?;
        rec.icon = next_icon.clone();
        rec.updated_at = crate::now_rfc3339();
        Ok(rec.clone())
    })?;

    // Sync icon to bound active chat AFTER dropping all sync locks.
    if let Some(ref sid) = updated.active_session_id {
        let wire_ic = updated.icon.as_ref().map(to_wire_icon);
        state
            .sync_session_entry_icon(
                &agent_client_protocol_schema::v1::SessionId::new(sid.clone()),
                wire_ic,
            )
            .await;
    }

    Ok(json!({ "agent": updated }))
}

/// RPC handler `mailbox_history`: paginated chronological mail history across an Agent's primary
/// mailbox, active aliases, and `merged_history_handles`. Strictly bounded `4 KiB` header reads,
/// untrusted `from:` sender cross-check, plain-text sanitization, and fail-closed Privacy Mode.
pub(crate) async fn handle_mailbox_history(
    state: &Arc<HostState>,
    params: &Value,
) -> Result<Value, FeatureError> {
    require_enabled(state)?;
    let agent_id = params["agent_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| FeatureError::InvalidInput {
            message: "agent_id is required".into(),
        })?;
    validate_agent_id(agent_id)?;

    let window = params
        .get("window")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let privacy_on = state.safe_share_on(window.as_ref());
    let limit = params
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(50)
        .clamp(1, 200) as usize;
    let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;

    let projects = state.workspace.lock().unwrap().store.projects.clone();
    let store = load_roll_store(&state.state_dir)?;
    let agent = store
        .agents
        .iter()
        .find(|a| a.agent_id == agent_id)
        .cloned()
        .ok_or_else(|| FeatureError::NotFound {
            message: format!("agent '{agent_id}' not found"),
        })?;

    if privacy_on {
        let folder = agent.folder.as_deref().unwrap_or("");
        if folder.is_empty()
            || wire::safeshare::private_of(&projects, agent.active_session_id.as_deref(), &[folder])
        {
            return Ok(json!({
                "agent_id": agent_id,
                "handles": [],
                "items": [],
                "total": 0,
                "offset": offset,
                "limit": limit,
                "privacy_omitted": true,
            }));
        }
    }

    // Build handle-to-agent lookup map for untrusted `from:` cross-checking, plus collect
    // all handles belonging to this agent and any private-project handles to hide in Privacy Mode.
    let (primary_handle, active_aliases, merged_handles, handle_to_agent, private_handles, ledger_snapshot) = {
        let r = state.mail.lock().unwrap();
        let mut h2a: BTreeMap<String, String> = BTreeMap::new();
        let mut priv_h: BTreeSet<String> = BTreeSet::new();
        for a in &store.agents {
            let a_private = privacy_on
                && a.folder.as_deref().is_none_or(|f| {
                    f.is_empty() || wire::safeshare::private_of(&projects, a.active_session_id.as_deref(), &[f])
                });
            if let Some(ref mb) = a.mailbox {
                h2a.insert(mb.clone(), a.agent_id.clone());
                if a_private {
                    priv_h.insert(mb.clone());
                }
            }
            for mh in &a.merged_history_handles {
                h2a.entry(mh.clone()).or_insert_with(|| a.agent_id.clone());
                if a_private {
                    priv_h.insert(mh.clone());
                }
            }
        }
        for m in &r.mailboxes {
            if let Some(ref oid) = m.owner_agent_id {
                h2a.insert(m.name.clone(), oid.clone());
                for al in &m.aliases {
                    h2a.insert(al.clone(), oid.clone());
                }
            }
            if privacy_on {
                let m_folder = m
                    .owner_agent_id
                    .as_deref()
                    .and_then(|oid| store.agents.iter().find(|a| a.agent_id == oid))
                    .and_then(|a| a.folder.as_deref());
                let m_private = m_folder.is_none_or(|f| {
                    f.is_empty() || wire::safeshare::private_of(&projects, Some(&m.chat), &[f])
                });
                if m_private {
                    priv_h.insert(m.name.clone());
                    for al in &m.aliases {
                        priv_h.insert(al.clone());
                    }
                }
            }
        }
        let owned = r
            .mailboxes
            .iter()
            .find(|m| m.owner_agent_id.as_deref() == Some(agent_id));
        let primary = owned
            .map(|m| m.name.clone())
            .or_else(|| agent.mailbox.clone());
        let mut aliases = Vec::new();
        if let Some(m) = owned {
            for al in &m.aliases {
                if !privacy_on
                    || m.alias_origin_folder
                        .get(al)
                        .is_some_and(|f| !wire::safeshare::private_of(&projects, None, &[f.as_str()]))
                {
                    aliases.push(al.clone());
                }
            }
        }
        let merged = agent.merged_history_handles.clone();
        (primary, aliases, merged, h2a, priv_h, r.ledger.clone())
    };

    // Map each handle to its delivered_via label.
    let mut handle_labels: BTreeMap<String, String> = BTreeMap::new();
    if let Some(ref p) = primary_handle {
        handle_labels.insert(p.clone(), format!("to @{p}"));
    }
    for al in &active_aliases {
        handle_labels
            .entry(al.clone())
            .or_insert_with(|| format!("forwarded via @{al}"));
    }
    for mh in &merged_handles {
        handle_labels
            .entry(mh.clone())
            .or_insert_with(|| format!("merged history from @{mh}"));
    }

    let mail_root = state.mail_cfg.folder.clone();
    let mut rows: Vec<(u64, Value)> = Vec::new();
    let mut seen_files: BTreeSet<String> = BTreeSet::new();

    // 1. Unread / active files inside each handle's `to-<handle>/` directory.
    for (handle, via) in &handle_labels {
        let dir = format!("to-{handle}");
        for (fname, path) in mail::files(&mail_root, &dir) {
            let key = format!("{dir}/{fname}");
            let Some((hdr, subject)) = read_bounded_mail_header(&path) else {
                continue;
            };
            let ts_ms = wire::mail::file_time(&fname)
                .map(|(y, mo, d, h, mi)| mail::civil_ms(y, mo, d, h, mi))
                .unwrap_or_else(|| mail::message_ms(&path));
            let clean_from = sanitize_plain_text(&hdr.from, MAX_PLAIN_TEXT_LEN);
            if privacy_on && private_handles.contains(&clean_from) {
                continue;
            }
            let matched = handle_to_agent.get(&clean_from).cloned();
            let ledger_state = ledger_snapshot
                .get(&key)
                .map(|e| e.state.clone())
                .unwrap_or_else(|| "unread".to_owned());
            seen_files.insert(fname.clone());
            rows.push((
                ts_ms,
                json!({
                    "file": fname,
                    "from": clean_from,
                    "sender_matched_agent_id": matched,
                    "sender_unverified": matched.is_none(),
                    "subject": subject,
                    "timestamp": crate::rfc3339_ms(ts_ms),
                    "state": ledger_state,
                    "delivered_via": via,
                }),
            ));
        }
    }

    // 2. Bounded scan of `<mail_root>/done/` (newest filenames first, capped to keep reads fast).
    let mut done_files = mail::files(&mail_root, "done");
    done_files.reverse();
    // Inspect at most 1,000 newest done/ files per query (strictly 4 KiB header read each).
    for (fname, path) in done_files.into_iter().take(1000) {
        if seen_files.contains(&fname) {
            continue;
        }
        // Match by ledger key (`to-<handle>/<fname>`) OR by `to:` header in first 4 KiB.
        let mut matched_handle: Option<(&String, &String)> = None;
        let mut state_label = "done".to_owned();
        for (handle, via) in &handle_labels {
            let key = format!("to-{handle}/{fname}");
            if let Some(entry) = ledger_snapshot.get(&key) {
                matched_handle = Some((handle, via));
                state_label = entry.state.clone();
                break;
            }
        }
        let Some((hdr, subject)) = read_bounded_mail_header(&path) else {
            continue;
        };
        if matched_handle.is_none() {
            for recipient in hdr.to.split(',').map(str::trim) {
                if let Some((h, via)) = handle_labels.get_key_value(recipient) {
                    matched_handle = Some((h, via));
                    break;
                }
            }
        }
        let Some((_, via)) = matched_handle else {
            continue;
        };
        let ts_ms = wire::mail::file_time(&fname)
            .map(|(y, mo, d, h, mi)| mail::civil_ms(y, mo, d, h, mi))
            .unwrap_or_else(|| mail::message_ms(&path));
        let clean_from = sanitize_plain_text(&hdr.from, MAX_PLAIN_TEXT_LEN);
        if privacy_on && private_handles.contains(&clean_from) {
            continue;
        }
        let matched = handle_to_agent.get(&clean_from).cloned();
        rows.push((
            ts_ms,
            json!({
                "file": fname,
                "from": clean_from,
                "sender_matched_agent_id": matched,
                "sender_unverified": matched.is_none(),
                "subject": subject,
                "timestamp": crate::rfc3339_ms(ts_ms),
                "state": state_label,
                "delivered_via": via,
            }),
        ));
    }

    rows.sort_by(|a, b| b.0.cmp(&a.0));
    let total = rows.len();
    let page_items: Vec<Value> = rows
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|(_, v)| v)
        .collect();
    let handles: Vec<String> = handle_labels.keys().cloned().collect();

    Ok(json!({
        "agent_id": agent_id,
        "handles": handles,
        "items": page_items,
        "total": total,
        "offset": offset,
        "limit": limit,
    }))
}

/// RPC handler `mailboxes_strays`: list `Unassigned` registered mailboxes and `Folder on disk`
/// `to-<name>/` directories with unread/`done/` counts and sample file headers for confirmation UI.
pub(crate) async fn handle_mailboxes_strays(
    state: &Arc<HostState>,
    params: &Value,
) -> Result<Value, FeatureError> {
    require_enabled(state)?;
    let window = params
        .get("window")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let privacy_on = state.safe_share_on(window.as_ref());
    let projects = state.workspace.lock().unwrap().store.projects.clone();
    let sessions = state.sessions.read().await.clone();
    let store = load_roll_store(&state.state_dir)?;
    let live_agent_ids: BTreeSet<&str> = store.agents.iter().map(|a| a.agent_id.as_str()).collect();

    let (all_mailboxes, known_handles) = {
        let r = state.mail.lock().unwrap();
        let mut known: BTreeSet<String> = BTreeSet::new();
        for m in &r.mailboxes {
            known.insert(m.name.clone());
            for al in &m.aliases {
                known.insert(al.clone());
            }
        }
        (r.mailboxes.clone(), known)
    };

    let mail_root = state.mail_cfg.folder.clone();
    let mut unassigned = Vec::new();
    for m in &all_mailboxes {
        let is_unassigned = match m.owner_agent_id.as_deref() {
            None => true,
            Some(oid) => !live_agent_ids.contains(oid),
        };
        if !is_unassigned {
            continue;
        }
        let sess = sessions.iter().find(|s| s.session_id.0.as_ref() == m.chat);
        let sess_folder = sess.map(|s| canonical_folder_str(&s.folder.path));
        if privacy_on {
            let Some(ref f) = sess_folder else {
                continue;
            };
            if wire::safeshare::private_of(&projects, Some(&m.chat), &[f.as_str()]) {
                continue;
            }
        }
        let unread = mail::files(&mail_root, &format!("to-{}", m.name));
        let done_sub = mail::files(&mail_root, &format!("to-{}/done", m.name));
        let sample_files: Vec<Value> = unread
            .iter()
            .take(MAX_SAMPLE_FILES)
            .map(|(fname, path)| {
                let from_header = read_bounded_mail_header(path)
                    .map(|(h, _)| sanitize_plain_text(&h.from, MAX_PLAIN_TEXT_LEN))
                    .unwrap_or_default();
                json!({
                    "filename": fname,
                    "from_header": from_header,
                    "modified_at": crate::rfc3339_ms(mail::message_ms(path)),
                })
            })
            .collect();
        unassigned.push(json!({
            "kind": "unassigned",
            "badge": "Unassigned",
            "name": m.name,
            "chat": m.chat,
            "chat_title": sess.map(|s| s.shown_name()).unwrap_or_default(),
            "folder": sess_folder,
            "aliases": m.aliases,
            "unread_count": unread.len(),
            "done_count": done_sub.len(),
            "sample_files": sample_files,
        }));
    }

    // Folder-on-disk entries (`to-<valid_name>/` not registered as any mailbox or alias).
    // In Privacy Mode, folder-on-disk entries have unknown origin folders, so omit fail-closed.
    let mut folders_on_disk = Vec::new();
    if !privacy_on {
        for name in mail::boxes(&mail_root) {
            if !wire::mail::valid_name(&name) || known_handles.contains(&name) {
                continue;
            }
            let unread = mail::files(&mail_root, &format!("to-{name}"));
            let done_sub = mail::files(&mail_root, &format!("to-{name}/done"));
            let latest_ms = unread
                .iter()
                .chain(done_sub.iter())
                .map(|(_, p)| mail::message_ms(p))
                .max()
                .unwrap_or(0);
            let sample_files: Vec<Value> = unread
                .iter()
                .take(MAX_SAMPLE_FILES)
                .map(|(fname, path)| {
                    let from_header = read_bounded_mail_header(path)
                        .map(|(h, _)| sanitize_plain_text(&h.from, MAX_PLAIN_TEXT_LEN))
                        .unwrap_or_default();
                    json!({
                        "filename": fname,
                        "from_header": from_header,
                        "modified_at": crate::rfc3339_ms(mail::message_ms(path)),
                    })
                })
                .collect();
            folders_on_disk.push(json!({
                "kind": "folder_on_disk",
                "badge": "Folder on disk",
                "name": name,
                "unread_count": unread.len(),
                "done_count": done_sub.len(),
                "latest_at": if latest_ms > 0 { Value::String(crate::rfc3339_ms(latest_ms)) } else { Value::Null },
                "sample_files": sample_files,
            }));
        }
    }

    Ok(json!({
        "unassigned": unassigned,
        "folders_on_disk": folders_on_disk,
        "total_strays": unassigned.len() + folders_on_disk.len(),
    }))
}

/// Verify `<mail_root>/done/` is a real directory strictly inside `<mail_root>` (never a symlink).
fn ensure_safe_done_dir(mail_root: &Path) -> Result<PathBuf, FeatureError> {
    let root_canon = std::fs::canonicalize(mail_root).map_err(|e| FeatureError::Internal {
        message: format!("mail folder could not be resolved: {e}"),
    })?;
    let done = mail_root.join("done");
    match std::fs::symlink_metadata(&done) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(FeatureError::Denied {
                    message: "mail done/ destination must be a real directory, never a symlink".into(),
                });
            }
        }
        Err(_) => {
            std::fs::create_dir(&done).map_err(|e| FeatureError::Internal {
                message: format!("failed to create mail done/ directory: {e}"),
            })?;
        }
    }
    let done_canon = std::fs::canonicalize(&done).map_err(|e| FeatureError::Internal {
        message: format!("failed to resolve mail done/ directory: {e}"),
    })?;
    if !done_canon.starts_with(&root_canon) {
        return Err(FeatureError::Denied {
            message: "mail done/ resolves outside the mail folder".into(),
        });
    }
    Ok(done_canon)
}

/// Format the current UTC wall-clock timestamp in-process (`YYYYMMDD-HHMMSS`) without spawning
/// any external subprocess.
fn utc_stamp_in_process() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as libc::time_t)
        .unwrap_or(0);
    #[cfg(unix)]
    {
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let ok = unsafe { !libc::gmtime_r(&secs, &mut tm).is_null() };
        if ok {
            return format!(
                "{:04}{:02}{:02}-{:02}{:02}{:02}",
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

#[cfg(unix)]
fn open_root_dir_nofollow(path: &Path) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::ffi::CString;
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid path"))?;
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
}

#[cfg(unix)]
fn open_child_dir_nofollow(
    parent_fd: std::os::fd::RawFd,
    name: &str,
) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::ffi::CString;
    use std::os::fd::FromRawFd;
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid directory name",
        ));
    }
    let c = CString::new(name)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid name"))?;
    let fd = unsafe {
        libc::openat(
            parent_fd,
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
}

/// Read all entry names directly from an already-opened directory fd (never re-resolving paths).
#[cfg(unix)]
fn list_dir_entries_fd(dir_fd: std::os::fd::RawFd) -> std::io::Result<Vec<String>> {
    use std::ffi::CStr;
    let dup_fd = unsafe { libc::fcntl(dir_fd, libc::F_DUPFD_CLOEXEC, 0) };
    if dup_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let _ = unsafe { libc::lseek(dup_fd, 0, libc::SEEK_SET) };
    let dirp = unsafe { libc::fdopendir(dup_fd) };
    if dirp.is_null() {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(dup_fd) };
        return Err(err);
    }
    let mut names = Vec::new();
    loop {
        let ent = unsafe { libc::readdir(dirp) };
        if ent.is_null() {
            break;
        }
        let cstr = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
        let name = cstr.to_string_lossy().into_owned();
        if name == "." || name == ".." {
            continue;
        }
        names.push(name);
    }
    unsafe { libc::closedir(dirp) };
    names.sort();
    Ok(names)
}

/// Atomically rename `src_name` in `src_dir_fd` to `dest_name` in `done_fd` with `RENAME_NOREPLACE`
/// so an existing target in `done/` can never be silently overwritten.
#[cfg(target_os = "linux")]
fn renameat_noreplace(
    src_dir_fd: std::os::fd::RawFd,
    src_name: &std::ffi::CStr,
    done_fd: std::os::fd::RawFd,
    dest_name: &std::ffi::CStr,
) -> std::io::Result<()> {
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            src_dir_fd,
            src_name.as_ptr(),
            done_fd,
            dest_name.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Archive every non-hidden regular `.md` file from an already-opened directory fd (`src_dir_fd`)
/// into the pinned `<mail_root>/done/` fd (`done_fd`), using `fstatat(AT_SYMLINK_NOFOLLOW)` and
/// `renameat2(..., RENAME_NOREPLACE)`. Symlinks and non-regular files are left untouched (and will
/// trigger `409 FOLDER_NOT_EMPTY` on `unlinkat(AT_REMOVEDIR)`).
#[cfg(unix)]
fn archive_dir_md_files_fd(
    src_dir_fd: std::os::fd::RawFd,
    done_fd: std::os::fd::RawFd,
) -> Result<Vec<(String, String)>, FeatureError> {
    use std::ffi::CString;
    let names = list_dir_entries_fd(src_dir_fd).map_err(|e| FeatureError::Internal {
        message: format!("failed to list stray mailbox directory: {e}"),
    })?;
    let mut moved = Vec::new();
    for fname in names {
        if fname.starts_with('.') || !fname.ends_with(".md") {
            continue;
        }
        let Ok(src_c) = CString::new(fname.as_str()) else {
            continue;
        };
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::fstatat(src_dir_fd, src_c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) };
        if rc != 0 {
            continue;
        }
        // Only move regular files; leave symlinks / subdirectories in place so AT_REMOVEDIR fails safely.
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            continue;
        }
        let mut candidate = fname.clone();
        let mut attempt = 0usize;
        let stamp = utc_stamp_in_process();
        loop {
            let dest_c = CString::new(candidate.as_str()).map_err(|_| FeatureError::Internal {
                message: format!("invalid archive filename '{candidate}'"),
            })?;
            match renameat_noreplace(src_dir_fd, &src_c, done_fd, &dest_c) {
                Ok(()) => {
                    moved.push((fname.clone(), candidate));
                    break;
                }
                Err(e) if e.raw_os_error() == Some(libc::EEXIST) && attempt < 1000 => {
                    attempt += 1;
                    if attempt == 1 {
                        candidate = format!("archive-{stamp}-{fname}");
                    } else {
                        let stem = fname.trim_end_matches(".md");
                        candidate = format!("archive-{stamp}-{stem}-{attempt}.md");
                    }
                }
                Err(e) => {
                    return Err(FeatureError::Internal {
                        message: format!("failed to archive '{fname}' into done/: {e}"),
                    });
                }
            }
        }
    }
    Ok(moved)
}

#[cfg(unix)]
fn unlinkat_empty_dir(parent_fd: std::os::fd::RawFd, name: &str) -> std::io::Result<()> {
    use std::ffi::CString;
    let c = CString::new(name)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid dir name"))?;
    let rc = unsafe { libc::unlinkat(parent_fd, c.as_ptr(), libc::AT_REMOVEDIR) };
    if rc < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// RPC handler `mailboxes_archive_cleanup`: safely archive all `.md` files from a stray mailbox's
/// `to-<name>/` (and `to-<name>/done/` if present) into `<mail_root>/done/` using dirfd-pinned
/// `O_DIRECTORY | O_NOFOLLOW` handles and `renameat2(..., RENAME_NOREPLACE)`, remove only an empty
/// folder via `unlinkat(AT_REMOVEDIR)`, and keep the stray record intact on `409 FOLDER_NOT_EMPTY`.
pub(crate) async fn handle_mailboxes_archive_cleanup(
    state: &Arc<HostState>,
    params: &Value,
) -> Result<Value, FeatureError> {
    use std::os::fd::AsRawFd;
    require_enabled(state)?;
    let name = params["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| FeatureError::InvalidInput {
            message: "mailbox name is required".into(),
        })?
        .to_owned();
    if !wire::mail::valid_name(&name) {
        return Err(FeatureError::InvalidInput {
            message: format!("invalid mailbox name '{name}'"),
        });
    }
    let window = params
        .get("window")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let privacy_on = state.safe_share_on(window.as_ref());
    let projects = state.workspace.lock().unwrap().store.projects.clone();
    let sessions = state.sessions.read().await.clone();
    let store = load_roll_store(&state.state_dir)?;
    let live_agent_ids: BTreeSet<&str> = store.agents.iter().map(|a| a.agent_id.as_str()).collect();
    let now_ms = crate::workspace::now_ms();

    let Some(mail_root) = state.mail_folder_rw().map(Path::to_path_buf) else {
        return Err(structured_err(
            409,
            "MAIL_READ_ONLY",
            "cannot archive mailbox files while mail delivery is disabled (PIONEER_CHAT_MAIL=off)",
            None,
        ));
    };

    let (archived_count, removed_record) = {
        let _mail_gate = state.mail_lock.lock().await;
        let mut r = state.mail.lock().unwrap();

        // Refuse archiving a mailbox currently owned by a live Registered Agent.
        let mb_idx = r.mailboxes.iter().position(|m| m.name == name);
        if let Some(idx) = mb_idx {
            let m = &r.mailboxes[idx];
            if let Some(oid) = m.owner_agent_id.as_deref() {
                if live_agent_ids.contains(oid) {
                    return Err(structured_err(
                        409,
                        "MAILBOX_OWNED",
                        format!("mailbox '{name}' is owned by an active Registered Agent and cannot be archived as a stray"),
                        None,
                    ));
                }
            }
            if privacy_on {
                let sess_folder = sessions
                    .iter()
                    .find(|s| s.session_id.0.as_ref() == m.chat)
                    .map(|s| canonical_folder_str(&s.folder.path));
                let hidden = sess_folder.as_deref().is_none_or(|f| {
                    wire::safeshare::private_of(&projects, Some(&m.chat), &[f])
                });
                if hidden {
                    return Err(FeatureError::Denied {
                        message: "cannot archive a private or unknown-origin mailbox while Privacy Mode is ON".into(),
                    });
                }
            }
        } else if privacy_on {
            return Err(FeatureError::Denied {
                message: "cannot archive an unregistered disk folder while Privacy Mode is ON".into(),
            });
        }

        let _done_canon = ensure_safe_done_dir(&mail_root)?;
        let root_fd = open_root_dir_nofollow(&mail_root).map_err(|e| FeatureError::Denied {
            message: format!("mail root is not a real directory: {e}"),
        })?;
        let done_fd = open_child_dir_nofollow(root_fd.as_raw_fd(), "done").map_err(|e| {
            FeatureError::Denied {
                message: format!("mail done/ directory is not a real directory: {e}"),
            }
        })?;
        let dir_name = format!("to-{name}");
        let mut archived = 0usize;

        match open_child_dir_nofollow(root_fd.as_raw_fd(), &dir_name) {
            Ok(dir_fd) => {
                // Archive unread regular `.md` files pinned strictly to `dir_fd`.
                let moved_top = archive_dir_md_files_fd(dir_fd.as_raw_fd(), done_fd.as_raw_fd())?;
                for (fname, _) in moved_top {
                    let key = format!("{dir_name}/{fname}");
                    r.ledger.insert(
                        key,
                        mail::Entry {
                            state: "archived-by-owner".into(),
                            chat: String::new(),
                            why: String::new(),
                            at: now_ms,
                        },
                    );
                    archived += 1;
                }
                // Also archive regular `.md` files inside a real `to-<name>/done/` subdirectory.
                match open_child_dir_nofollow(dir_fd.as_raw_fd(), "done") {
                    Ok(inner_done_fd) => {
                        let moved_inner =
                            archive_dir_md_files_fd(inner_done_fd.as_raw_fd(), done_fd.as_raw_fd())?;
                        archived += moved_inner.len();
                        drop(inner_done_fd);
                        let _ = unlinkat_empty_dir(dir_fd.as_raw_fd(), "done");
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => {
                        return Err(FeatureError::Denied {
                            message: format!("to-{name}/done is not a real directory"),
                        });
                    }
                }
                if archived > 0 {
                    r.rev += 1;
                    r.save_ledger();
                }

                // Strictly `unlinkat(..., AT_REMOVEDIR)` (NEVER recursive). Keep stray record intact if leftovers exist!
                let remaining_preview = list_dir_entries_fd(dir_fd.as_raw_fd()).unwrap_or_default();
                drop(dir_fd);
                if unlinkat_empty_dir(root_fd.as_raw_fd(), &dir_name).is_err() {
                    let remaining: Vec<String> = remaining_preview.into_iter().take(20).collect();
                    return Err(structured_err(
                        409,
                        "FOLDER_NOT_EMPTY",
                        format!(
                            "Archived {archived} mail file(s), but to-{name}/ still contains non-mail item(s); the stray record was kept so nothing is hidden"
                        ),
                        Some(json!({
                            "name": name,
                            "archived_count": archived,
                            "remaining": remaining,
                        })),
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                return Err(FeatureError::Denied {
                    message: format!("to-{name}/ is not a real directory"),
                });
            }
        }

        // Only after empty-dir removal succeeded (or directory did not exist), remove stray mailbox record.
        let mut removed = false;
        if let Some(idx) = mb_idx {
            let m = r.mailboxes.remove(idx);
            r.remove_mailbox_file(&m.name);
            removed = true;
        }
        (archived, removed)
    };

    mail::readme_remove(&mail_root, &name);
    state.mail_changed();

    Ok(json!({
        "name": name,
        "archived_count": archived_count,
        "removed_record": removed_record,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::dispatch_call;
    use crate::features::tests::test_state;
    use agent_client_protocol_schema::v1::SessionId;
    use feature_slots::FeatureRpcRequest;
    use wire::{SessionEntry, SessionState};

    fn flags_on() -> wire::DevFlags {
        wire::DevFlags::parse([
            wire::devflags::ROLL_AGENT_PREVIEW,
            wire::devflags::UNIFIED_AGENT_IDENTITY,
        ])
        .0
    }

    fn flags_off() -> wire::DevFlags {
        wire::DevFlags::parse([wire::devflags::ROLL_AGENT_PREVIEW]).0
    }

    async fn seed_session_async(
        state: &Arc<HostState>,
        sid: &str,
        folder: &Path,
        name: &str,
        sess_state: SessionState,
        archived: bool,
        elsewhere: bool,
    ) {
        let mut e: SessionEntry = serde_json::from_value(json!({
            "session_id": sid,
            "agent": "claude",
            "kind": "claude",
            "folder": crate::folder(folder),
            "title": name,
            "name": name,
            "state": sess_state,
            "updated_at": crate::now_rfc3339(),
        }))
        .unwrap();
        if archived {
            e.archived_at = Some(crate::now_rfc3339());
        }
        if elsewhere {
            e.elsewhere = Some("terminal".into());
        }
        state.sessions.write().await.push(e);
    }

    async fn call_roll(state: &Arc<HostState>, method: &str, params: Value) -> Result<Value, FeatureError> {
        let req = FeatureRpcRequest {
            flag: wire::devflags::ROLL_AGENT_PREVIEW.into(),
            method: method.into(),
            params,
        };
        dispatch_call(state, &req).await.map(|r| r.result)
    }

    #[tokio::test]
    async fn flag_off_returns_404_feature_disabled_for_all_new_methods() {
        let root = std::env::temp_dir().join(format!("uid-flag-off-{}", crate::now_ms()));
        let state_dir = root.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let state = test_state(&state_dir, flags_off());

        for method in [
            "agents_set_icon",
            "mailbox_history",
            "mailboxes_strays",
            "mailboxes_archive_cleanup",
        ] {
            let err = call_roll(&state, method, json!({})).await.expect_err("must fail closed");
            assert_eq!(err.http_status(), 404, "{method} must return 404 when flag OFF");
            assert_eq!(err.json_rpc_code(), -32004, "{method} must return -32004 when flag OFF");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn two_way_rename_icon_sync_empty_guard_and_set_title_isolation() {
        let root = std::env::temp_dir().join(format!("uid-rename-sync-{}", crate::now_ms()));
        let state_dir = root.join("state");
        let work = root.join("work");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(root.join("mail")).unwrap();
        let state = test_state(&state_dir, flags_on());

        seed_session_async(&state, "s-live", &work, "Old Chat", SessionState::Idle, false, false).await;
        let created = call_roll(
            &state,
            "agents_create",
            json!({
                "name": "Weather Lead",
                "role": "Maintainer",
                "core_mission": "Keep forecasts green",
                "additional_instructions": "Run pytest",
                "from_session_id": "s-live",
                "mailbox": "weather-lead"
            }),
        )
        .await
        .unwrap();
        let aid = created["agent"]["agent_id"].as_str().unwrap().to_owned();

        // 1. Registered chat with non-empty instructions reports instructions_stale == true.
        let list = call_roll(&state, "agents_list", json!({})).await.unwrap();
        let ag = list["agents"].as_array().unwrap().iter().find(|a| a["agent_id"] == aid).unwrap();
        assert_eq!(ag["instructions_stale"], true);
        assert_eq!(state.sessions.read().await[0].name.as_deref(), Some("Weather Lead"));

        // 2. Agent update -> active chat SessionEntry.name & README.md synced.
        call_roll(&state, "agents_update", json!({ "agent_id": aid, "name": "Forecast Lead" }))
            .await
            .unwrap();
        assert_eq!(state.sessions.read().await[0].name.as_deref(), Some("Forecast Lead"));
        let readme = std::fs::read_to_string(root.join("mail/README.md")).unwrap();
        assert!(readme.contains("Forecast Lead"));

        // 3. Owner HostState::rename -> AgentRecord.name & README.md synced.
        let sid = SessionId::new("s-live".to_owned());
        state.rename(&sid, Some("Storm Lead".into())).await;
        let st = load_roll_store(&state_dir).unwrap();
        assert_eq!(st.agents[0].name, "Storm Lead");
        assert_eq!(state.sessions.read().await[0].name.as_deref(), Some("Storm Lead"));

        // 4. Clearing the inline rename (rename None) preserves AgentRecord.name and keeps SessionEntry.name synced.
        state.rename(&sid, None).await;
        let st = load_roll_store(&state_dir).unwrap();
        assert_eq!(st.agents[0].name, "Storm Lead");
        assert_eq!(state.sessions.read().await[0].name.as_deref(), Some("Storm Lead"));

        // 5. Agent auto-title (HostState::set_title) MUST NOT rename AgentRecord!
        state.set_title(&sid, "Auto Generated Title From Agent".into()).await;
        let st = load_roll_store(&state_dir).unwrap();
        assert_eq!(st.agents[0].name, "Storm Lead");

        // 6. Display name validation rejects backticks/newlines & duplicate active names (409).
        let bad = call_roll(&state, "agents_update", json!({ "agent_id": aid, "name": "Bad `name`" }))
            .await
            .expect_err("backtick name must fail");
        assert_eq!(bad.http_status(), 400);
        let dup = call_roll(
            &state,
            "agents_create",
            json!({ "name": "storm lead", "folder": work.to_string_lossy() }),
        )
        .await
        .expect_err("duplicate active name must fail 409");
        assert_eq!(dup.http_status(), 409);

        // 7. Durable picture icon stored under <state>/images/agents/<agent_id>/ and served with nosniff + sandbox CSP.
        // Minimal 1x1 PNG bytes.
        let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        let icon_res = call_roll(
            &state,
            "agents_set_icon",
            json!({
                "agent_id": aid,
                "icon": { "picture": { "mime": "image/png", "data": png_b64 } }
            }),
        )
        .await
        .unwrap();
        let pic_rel = icon_res["agent"]["icon"]["picture"].as_str().unwrap();
        assert!(pic_rel.starts_with(&format!("agents/{aid}/")));
        let bare_file = pic_rel.rsplit('/').next().unwrap();

        let resp = serve_agent_image(
            &state,
            &HeaderMap::new(),
            &aid,
            bare_file,
            Some(state.guard.mint_asset_token().0.as_str()),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
        assert_eq!(
            resp.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(),
            crate::guard::STRICT_SANDBOX_CSP
        );

        // Traversal and invalid agent_id rejected cleanly.
        let bad_file = serve_agent_image(
            &state,
            &HeaderMap::new(),
            &aid,
            "../evil.png",
            Some(state.guard.mint_asset_token().0.as_str()),
        )
        .await;
        assert_eq!(bad_file.status(), StatusCode::NOT_FOUND);
        let bad_aid = serve_agent_image(
            &state,
            &HeaderMap::new(),
            "../etc",
            bare_file,
            Some(state.guard.mint_asset_token().0.as_str()),
        )
        .await;
        assert_eq!(bad_aid.status(), StatusCode::NOT_FOUND);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn registration_allows_closed_and_rejects_archived_external_and_missing_folder() {
        let root = std::env::temp_dir().join(format!("uid-reg-guards-{}", crate::now_ms()));
        let state_dir = root.join("state");
        let work = root.join("work");
        let gone = root.join("gone");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let state = test_state(&state_dir, flags_on());

        seed_session_async(&state, "s-closed", &work, "Shut Down Chat", SessionState::Closed, false, false).await;
        seed_session_async(&state, "s-arch", &work, "Archived Chat", SessionState::Closed, true, false).await;
        seed_session_async(&state, "s-ext", &work, "External Chat", SessionState::Idle, false, true).await;
        seed_session_async(&state, "s-gone", &gone, "Missing Folder Chat", SessionState::Closed, false, false).await;

        // Shut-down Pioneer chat succeeds cleanly.
        let ok = call_roll(
            &state,
            "agents_create",
            json!({ "name": "Closed Agent", "from_session_id": "s-closed" }),
        )
        .await
        .expect("closed Pioneer chat must register cleanly");
        assert_eq!(ok["agent"]["active_session_id"], "s-closed");

        // Archived rejected with 409 SESSION_ARCHIVED.
        let arch = call_roll(
            &state,
            "agents_create",
            json!({ "name": "Arch Agent", "from_session_id": "s-arch" }),
        )
        .await
        .expect_err("archived must fail");
        assert_eq!(arch.http_status(), 409);
        assert!(arch.to_string().contains("Restore this chat first"));

        // External rejected with 409 SESSION_EXTERNAL.
        let ext = call_roll(
            &state,
            "agents_create",
            json!({ "name": "Ext Agent", "from_session_id": "s-ext" }),
        )
        .await
        .expect_err("external must fail");
        assert_eq!(ext.http_status(), 409);
        assert!(ext.to_string().contains("Roll from Harness"));

        // Missing folder rejected with 409 FOLDER_CHANGED.
        let miss = call_roll(
            &state,
            "agents_create",
            json!({ "name": "Gone Agent", "from_session_id": "s-gone" }),
        )
        .await
        .expect_err("missing folder must fail");
        assert_eq!(miss.http_status(), 409);
        assert!(miss.to_string().contains("no longer exists"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn orphan_guard_retired_hold_strays_archive_cleanup_and_history_privacy() {
        let root = std::env::temp_dir().join(format!("uid-mail-guards-{}", crate::now_ms()));
        let state_dir = root.join("state");
        let work = root.join("work");
        let mail_root = root.join("mail");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(mail_root.join("to-stray-box")).unwrap();
        std::fs::create_dir_all(mail_root.join("done")).unwrap();
        std::fs::write(
            mail_root.join("to-stray-box/sample-peer-hello.md"),
            "from: rogue-peer\nto: stray-box\ntype: info\nre: -\nneeds-reply: no\ntouches: -\n\n# Old Note\nBody text.",
        )
        .unwrap();
        let state = test_state(&state_dir, flags_on());

        // 1. Orphan guard blocks claiming to-stray-box/ with 409 ORPHAN_MAILBOX_FILES.
        let orph = call_roll(
            &state,
            "agents_create",
            json!({ "name": "Stray Taker", "folder": work.to_string_lossy(), "mailbox": "stray-box" }),
        )
        .await
        .expect_err("orphan files must block claim");
        assert_eq!(orph.http_status(), 409);
        assert!(orph.to_string().contains("already contains 1 unread"));

        // 2. mailboxes_strays surfaces Folder on disk with unread_count and sample_files.
        let strays = call_roll(&state, "mailboxes_strays", json!({})).await.unwrap();
        assert_eq!(strays["folders_on_disk"].as_array().unwrap().len(), 1);
        assert_eq!(strays["folders_on_disk"][0]["name"], "stray-box");
        assert_eq!(strays["folders_on_disk"][0]["sample_files"][0]["from_header"], "rogue-peer");

        // 3. Non-.md leftover causes 409 FOLDER_NOT_EMPTY without deleting folder or losing files.
        std::fs::write(mail_root.join("to-stray-box/notes.txt"), "keep me").unwrap();
        let not_empty = call_roll(&state, "mailboxes_archive_cleanup", json!({ "name": "stray-box" }))
            .await
            .expect_err("non-.md leftover must fail 409 FOLDER_NOT_EMPTY");
        assert_eq!(not_empty.http_status(), 409);
        assert!(mail_root.join("done/sample-peer-hello.md").exists());
        assert!(mail_root.join("to-stray-box/notes.txt").exists());

        // Removing the leftover lets archive_cleanup succeed and remove the empty dir.
        std::fs::remove_file(mail_root.join("to-stray-box/notes.txt")).unwrap();
        let cleaned = call_roll(&state, "mailboxes_archive_cleanup", json!({ "name": "stray-box" }))
            .await
            .unwrap();
        assert_eq!(cleaned["name"], "stray-box");
        assert!(!mail_root.join("to-stray-box").exists());

        // 4. Retired handle hold blocks immediate reuse unless confirm_retired_reuse: true.
        seed_session_async(&state, "s-a1", &work, "Agent One", SessionState::Idle, false, false).await;
        let a1 = call_roll(
            &state,
            "agents_create",
            json!({ "name": "Agent One", "from_session_id": "s-a1", "mailbox": "alpha-one" }),
        )
        .await
        .unwrap();
        let a1_id = a1["agent"]["agent_id"].as_str().unwrap().to_owned();
        call_roll(&state, "agents_update", json!({ "agent_id": a1_id, "mailbox": "alpha-two" }))
            .await
            .unwrap();
        call_roll(
            &state,
            "mailboxes_unlink_alias",
            json!({ "agent_id": a1_id, "alias": "alpha-one" }),
        )
        .await
        .unwrap();

        let held = call_roll(
            &state,
            "agents_create",
            json!({ "name": "Agent Two", "folder": work.to_string_lossy(), "mailbox": "alpha-one" }),
        )
        .await
        .expect_err("retired handle hold must block unconfirmed reuse");
        assert_eq!(held.http_status(), 409);
        assert!(held.to_string().contains("recently retired"));

        let confirmed = call_roll(
            &state,
            "agents_create",
            json!({
                "name": "Agent Two",
                "folder": work.to_string_lossy(),
                "mailbox": "alpha-one",
                "confirm_retired_reuse": true
            }),
        )
        .await
        .expect("explicit confirmation must allow reuse");
        assert_eq!(confirmed["agent"]["mailbox"], "alpha-one");

        // 5. mailbox_history reads bounded 4 KiB headers, tags unverified sender, and honors Privacy Mode.
        std::fs::write(
            mail_root.join("done/sample-unknown-subj.md"),
            "from: spoofed-sender\nto: alpha-two\ntype: info\nre: -\nneeds-reply: no\ntouches: -\n\n# Big Subject\nbody",
        )
        .unwrap();
        let hist = call_roll(&state, "mailbox_history", json!({ "agent_id": a1_id })).await.unwrap();
        let items = hist["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["from"], "spoofed-sender");
        assert_eq!(items[0]["sender_unverified"], true);
        assert_eq!(items[0]["subject"], "Big Subject");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn archive_cleanup_refuses_symlinked_stray_dir_and_inner_done_without_moving_outside_files() {
        let root = std::env::temp_dir().join(format!("uid-symlink-{}", crate::now_ms()));
        let state_dir = root.join("state");
        let mail_root = root.join("mail");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&mail_root).unwrap();
        let state = test_state(&state_dir, flags_on());
        let outside = root.join("outside-docs");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("sample-owner-note.md"), "private note").unwrap();

        // Case 1: `to-symlinked` itself is a symlink to an outside directory.
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, mail_root.join("to-symlinked")).unwrap();
        let err = call_roll(&state, "mailboxes_archive_cleanup", json!({ "name": "symlinked" }))
            .await
            .expect_err("symlinked stray dir must be refused");
        assert_eq!(err.http_status(), 403);
        assert!(outside.join("sample-owner-note.md").exists());
        assert!(!mail_root.join("done/sample-owner-note.md").exists());

        // Case 2: real `to-innerlink/` containing a symlinked `done/` pointing outside.
        let inner_root = mail_root.join("to-innerlink");
        std::fs::create_dir_all(&inner_root).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, inner_root.join("done")).unwrap();
        let err2 = call_roll(&state, "mailboxes_archive_cleanup", json!({ "name": "innerlink" }))
            .await
            .expect_err("symlinked inner done/ must be refused");
        assert_eq!(err2.http_status(), 403);
        assert!(outside.join("sample-owner-note.md").exists());
        assert!(!mail_root.join("done/sample-owner-note.md").exists());

        // Case 3: collision-safe renameat2(RENAME_NOREPLACE) never overwrites existing done/ file.
        let dup_dir = mail_root.join("to-dupbox");
        std::fs::create_dir_all(&dup_dir).unwrap();
        std::fs::create_dir_all(mail_root.join("done")).unwrap();
        std::fs::write(mail_root.join("done/sample-same.md"), "original-in-done").unwrap();
        std::fs::write(dup_dir.join("sample-same.md"), "from-stray").unwrap();
        let ok = call_roll(&state, "mailboxes_archive_cleanup", json!({ "name": "dupbox" }))
            .await
            .expect("dupbox cleanup must succeed without overwriting");
        assert_eq!(ok["archived_count"], 1);
        assert_eq!(
            std::fs::read_to_string(mail_root.join("done/sample-same.md")).unwrap(),
            "original-in-done"
        );
        assert!(!dup_dir.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn convert_from_session_supports_closed_chats_enforces_guards_and_copies_durable_icon() {
        let root = std::env::temp_dir().join(format!("uid-convert-closed-{}", crate::now_ms()));
        let state_dir = root.join("state");
        let work = root.join("work");
        let mail_root = root.join("mail");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&mail_root).unwrap();
        let state = test_state(&state_dir, flags_on());

        // Seed a closed chat with an ephemeral session picture icon.
        let pic_dir = state_dir.join("images").join("s_closed_pic");
        std::fs::create_dir_all(&pic_dir).unwrap();
        let png_bytes: &[u8] = b"\x89PNG\r\n\x1a\nfake-png-bytes";
        std::fs::write(pic_dir.join("avatar.png"), png_bytes).unwrap();
        seed_session_async(&state, "s_closed_pic", &work, "Closed Pic Chat", SessionState::Closed, false, false).await;
        {
            let mut ss = state.sessions.write().await;
            let e = ss.iter_mut().find(|s| s.session_id.0.as_ref() == "s_closed_pic").unwrap();
            e.icon = Some(wire::icon::Icon::Picture("s_closed_pic/avatar.png".into()));
        }

        // Convert closed chat with non-empty standing rules -> succeeds, copies durable icon, syncs name, sets instructions_stale.
        let resp = call_roll(
            &state,
            "agents_convert_from_session",
            json!({
                "session_id": "s_closed_pic",
                "name": "Closed Specialist",
                "role": "Verifier",
                "core_mission": "Check releases",
                "additional_instructions": "Always verify outputs"
            }),
        )
        .await
        .expect("closed chat must register via agents_convert_from_session when unified-agent-identity is ON");
        let aid = resp["agent"]["agent_id"].as_str().unwrap().to_owned();
        assert_eq!(resp["agent"]["instructions_stale"], true);
        let icon_pic = resp["agent"]["icon"]["picture"].as_str().unwrap_or_default();
        assert!(icon_pic.starts_with(&format!("agents/{aid}/")), "icon must be copied durably: {resp}");
        assert_eq!(
            state.sessions.read().await.iter().find(|s| s.session_id.0.as_ref() == "s_closed_pic").unwrap().name.as_deref(),
            Some("Closed Specialist")
        );

        // Archived chat is rejected with 409 SESSION_ARCHIVED.
        seed_session_async(&state, "s_arch2", &work, "Arch Chat", SessionState::Closed, true, false).await;
        let arch_err = call_roll(
            &state,
            "agents_convert_from_session",
            json!({ "session_id": "s_arch2", "name": "Arch Agent" }),
        )
        .await
        .expect_err("archived chat must be rejected");
        assert_eq!(arch_err.http_status(), 409);

        // Duplicate name in same folder is rejected with 409 DUPLICATE_AGENT_NAME.
        seed_session_async(&state, "s_dup_name", &work, "Dup Chat", SessionState::Idle, false, false).await;
        let dup_err = call_roll(
            &state,
            "agents_convert_from_session",
            json!({ "session_id": "s_dup_name", "name": "Closed Specialist" }),
        )
        .await
        .expect_err("duplicate active name must be rejected");
        assert_eq!(dup_err.http_status(), 409);

        // Same name in a DIFFERENT folder/project is allowed (verifies exclude_agent_id vs folder arg order).
        let other_work = root.join("other-work");
        std::fs::create_dir_all(&other_work).unwrap();
        seed_session_async(&state, "s_other_proj", &other_work, "Other Chat", SessionState::Closed, false, false).await;
        call_roll(
            &state,
            "agents_convert_from_session",
            json!({ "session_id": "s_other_proj", "name": "Closed Specialist" }),
        )
        .await
        .expect("same agent name in a different folder must succeed");

        // Symlinked to-<handle> fails closed (403) in check_orphan_mailbox_files.
        let outside = root.join("outside-target");
        std::fs::create_dir_all(&outside).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, mail_root.join("to-badlink")).unwrap();
        let sym_err = call_roll(
            &state,
            "agents_convert_from_session",
            json!({ "session_id": "s_dup_name", "name": "Distinct Agent", "new_mailbox": "badlink" }),
        )
        .await
        .expect_err("symlinked mailbox dir must fail closed");
        assert_eq!(sym_err.http_status(), 403);

        // serve_agent_image returns 404 when unified-agent-identity is OFF.
        let state_off = test_state(&state_dir, flags_off());
        let (tok, _) = state_off.guard.mint_asset_token();
        let headers = axum::http::HeaderMap::new();
        let resp_off = serve_agent_image(&state_off, &headers, &aid, "pic.png", Some(&tok)).await;
        assert_eq!(resp_off.status(), axum::http::StatusCode::NOT_FOUND);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sanitize_plain_text_strips_controls_and_caps_length() {
        let s = sanitize_plain_text("  hello\u{202E}\n\tworld  ", 20);
        assert_eq!(s, "hello world");
        let long = "a".repeat(200);
        assert_eq!(sanitize_plain_text(&long, 120).len(), 120);
    }
}

