//! Gateway proxy routes for Settings › Memory Backup & Restore + Storage Health (`memory-backup-ui`).
//!
//! Enforces:
//! - Server-side fail-closed `memory-backup-ui` feature flag (`404 FEATURE_DISABLED` when OFF).
//! - Loopback peer + same-origin / Bearer `<settings-key>` auth on every route.
//! - Fixed 4-route / 4-key allowlist with zero wildcard pass-through and zero HTTP restore route.
//! - Interactive Allow confirmation gate (`confirm.rs`) for `backup.destination` changes and
//!   retention decreases, including inside-project-folder warnings and `.pioneer-backup.json` checks.
//! - Direct call-time reading of Datalake's `settings-key` (never cached to disk, never logged,
//!   never returned to browser, sent strictly over loopback with proxies & redirects disabled).

use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Router,
    body::Bytes,
    extract::{Path as UrlPath, Query, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};

use crate::{
    confirm::{Held, Origin},
    memory::{DatalakeSecret, is_loopback_http_url},
    server::{HostState, PeerLoopback},
};

/// Exact 4-key allowlist for `GET/PUT /api/memory/backup/settings/{key}`.
pub const ALLOWED_BACKUP_KEYS: &[&str] = &[
    "backup.destination",
    "backup.schedule",
    "backup.retention_daily",
    "backup.retention_weekly",
];

const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const UPSTREAM_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const UPSTREAM_MAX_BYTES: usize = 256 * 1024;
const STORAGE_HEALTH_CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_DESTINATION_LEN: usize = 4096;
const SAFE_STORAGE_HEALTH_ERROR: &str = "Storage health check reported an internal error.";

pub const MARKER_FILE: &str = ".pioneer-backup.json";

/// Mount the 4 fixed Memory Backup & Storage Health proxy routes (zero HTTP restore route).
pub fn routes() -> Router<Arc<HostState>> {
    Router::new()
        .route("/api/memory/backup/status", get(get_backup_status))
        .route("/api/memory/backup/run", post(post_backup_run))
        .route(
            "/api/memory/backup/settings/{key}",
            get(get_backup_setting).put(put_backup_setting),
        )
        .route("/api/memory/storage-health", get(get_storage_health))
}

fn no_store_json(status: StatusCode, body: Value) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body.to_string(),
    )
        .into_response()
}

fn json_err(status: StatusCode, code: &str, message: &str) -> Response {
    no_store_json(
        status,
        json!({
            "error": code,
            "message": message,
        }),
    )
}

fn has_json_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            ct.split(';')
                .next()
                .map(str::trim)
                .is_some_and(|mime| mime.eq_ignore_ascii_case("application/json"))
        })
}

fn is_same_origin_browser_fetch_get(headers: &HeaderMap) -> bool {
    if headers.get(header::ORIGIN).is_some() || headers.get(header::AUTHORIZATION).is_some() {
        return false;
    }
    let sfs_ok = headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("same-origin"));
    let sfd_ok = headers
        .get("sec-fetch-dest")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("empty"));
    sfs_ok && sfd_ok
}

fn run_guards(
    state: &HostState,
    peer_loopback: bool,
    uri: &Uri,
    headers: &HeaderMap,
    require_json_ct: bool,
) -> Result<String, Response> {
    if !peer_loopback {
        return Err(json_err(
            StatusCode::FORBIDDEN,
            "LOOPBACK_ONLY",
            "Memory backup endpoints are available only from local loopback connections.",
        ));
    }
    let auth_ok = match state
        .guard
        .check_settings_auth_for_peer(uri, headers, peer_loopback)
    {
        Ok(()) => Ok(()),
        // Same-origin browser `fetch()` GETs omit `Origin` per Fetch spec while sending
        // `Sec-Fetch-Site: same-origin` + `Sec-Fetch-Dest: empty`. Browsers enforce those headers
        // against cross-site pages; a local non-browser process can forge them (same boundary as
        // the `Origin` branch), so this fallback applies to read-only GET routes only.
        // Writes (`require_json_ct == true`, POST/PUT) strictly require `Origin` or Bearer token.
        Err(_) if !require_json_ct && is_same_origin_browser_fetch_get(headers) => Ok(()),
        Err((code, kind, message)) => Err(json_err(code, kind, &message)),
    };
    auth_ok?;
    if state.require_flag(wire::devflags::MEMORY_BACKUP_UI).is_err() {
        return Err(json_err(
            StatusCode::NOT_FOUND,
            "FEATURE_DISABLED",
            "Memory backup UI is disabled.",
        ));
    }
    if require_json_ct && !has_json_content_type(headers) {
        return Err(json_err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "UNSUPPORTED_MEDIA_TYPE",
            "Content-Type must be application/json.",
        ));
    }
    let Some(store) = state.memory_store.store.clone() else {
        return Err(json_err(
            StatusCode::SERVICE_UNAVAILABLE,
            "STORE_NOT_CONFIGURED",
            "Memory store is not configured on this instance.",
        ));
    };
    if !is_loopback_http_url(&store) {
        return Err(json_err(
            StatusCode::BAD_GATEWAY,
            "NON_LOOPBACK_STORE",
            "Memory backup proxy only forwards to a local loopback Memory store.",
        ));
    }
    Ok(store.trim_end_matches('/').to_owned())
}

fn build_upstream_client() -> Result<reqwest::Client, Response> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(UPSTREAM_CONNECT_TIMEOUT)
        .timeout(UPSTREAM_REQUEST_TIMEOUT)
        .build()
        .map_err(|_| {
            json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "HTTP_CLIENT_ERROR",
                "Could not initialize upstream HTTP client.",
            )
        })
}

fn attach_bearer(
    req: reqwest::RequestBuilder,
    store_url: &str,
    secret: Option<&DatalakeSecret>,
) -> reqwest::RequestBuilder {
    match secret.filter(|_| is_loopback_http_url(store_url)) {
        Some(s) => req.header(header::AUTHORIZATION, format!("Bearer {}", s.as_str())),
        None => req,
    }
}

async fn read_body_capped(mut resp: reqwest::Response) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|_| "upstream stream read failed".to_owned())?
    {
        if out.len().saturating_add(chunk.len()) > UPSTREAM_MAX_BYTES {
            return Err("upstream response exceeded size cap".to_owned());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Validate whether `key` is in the strict 4-key backup settings allowlist.
pub fn is_allowed_backup_key(key: &str) -> bool {
    ALLOWED_BACKUP_KEYS.contains(&key)
}

/// Return true if `s` contains ASCII control characters (including NUL and ESC) or Unicode BiDi overrides.
pub fn has_unsafe_control_or_bidi(s: &str) -> bool {
    s.chars().any(|c| {
        let u = c as u32;
        u <= 0x1F
            || u == 0x7F
            || matches!(
                u,
                0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069
            )
    })
}

/// Validate a candidate `backup.destination` string before holding it for confirmation.
pub fn validate_destination_path(path: &str) -> Result<String, String> {
    if path.is_empty() {
        return Err("Backup destination path cannot be empty (use null to clear).".into());
    }
    if path.len() > MAX_DESTINATION_LEN {
        return Err("Backup destination path is too long.".into());
    }
    if has_unsafe_control_or_bidi(path) {
        return Err("Backup destination path contains disallowed control or directional characters.".into());
    }
    if !path.starts_with('/') {
        return Err("Backup destination must be an absolute path starting with '/'.".into());
    }
    let p = Path::new(path);
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("Backup destination must not contain '..' path traversal segments.".into());
    }
    let normalized = if path.len() > 1 {
        path.trim_end_matches('/').to_owned()
    } else {
        "/".to_owned()
    };
    if normalized == "/" {
        return Err("Backup destination cannot be the filesystem root '/'.".into());
    }
    Ok(normalized)
}

/// Maximum bytes read from `.pioneer-backup.json` when inspecting an existing backup folder.
const MAX_MARKER_BYTES: u64 = 4096;

/// Result of inspecting an existing destination directory for a `.pioneer-backup.json` marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkerStatus {
    NotYetCreated,
    EmptyDir,
    ClaimedByStore,
    DifferentStore,
    NonEmptyWithoutMarker,
    NotADirectory,
}

impl MarkerStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            MarkerStatus::NotYetCreated => "not_yet_created",
            MarkerStatus::EmptyDir => "empty_dir",
            MarkerStatus::ClaimedByStore => "claimed_by_store",
            MarkerStatus::DifferentStore => "different_store",
            MarkerStatus::NonEmptyWithoutMarker => "non_empty_without_marker",
            MarkerStatus::NotADirectory => "not_a_directory",
        }
    }

    /// Fixed-sentence guidance for the interactive Allow confirmation dialog.
    /// Never echoes file contents from disk.
    pub fn warning_note(&self) -> Option<String> {
        match self {
            MarkerStatus::NotYetCreated | MarkerStatus::EmptyDir => None,
            MarkerStatus::ClaimedByStore => {
                Some("Note: this folder already holds Pioneer backups.".into())
            }
            MarkerStatus::DifferentStore => Some(
                "Warning: this folder belongs to a different Pioneer Memory store; Datalake will reject backing up into it."
                    .into(),
            ),
            MarkerStatus::NonEmptyWithoutMarker => Some(format!(
                "Warning: folder already contains files without a {MARKER_FILE} marker; Datalake requires a new, empty, or previously claimed backup folder."
            )),
            MarkerStatus::NotADirectory => {
                Some("Warning: this path points to an existing file, not a folder.".into())
            }
        }
    }
}

/// Read a regular, non-symlink marker file up to `MAX_MARKER_BYTES`.
fn read_marker_file_safely(marker_path: &Path) -> Option<String> {
    use std::io::Read;

    let lmeta = std::fs::symlink_metadata(marker_path).ok()?;
    if lmeta.file_type().is_symlink() || !lmeta.file_type().is_file() {
        return None;
    }

    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(marker_path).ok()?;
    let fmeta = file.metadata().ok()?;
    if !fmeta.file_type().is_file() {
        return None;
    }

    let mut buf = Vec::new();
    file.take(MAX_MARKER_BYTES + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 > MAX_MARKER_BYTES {
        return None;
    }
    String::from_utf8(buf).ok()
}

/// Inspect `dest` on disk for an existing `.pioneer-backup.json` marker.
///
/// Compares `store_id` only against a Datalake-reported `store_id` (never against `store_url`),
/// and refuses symlinks or oversized files so untrusted paths cannot be probed via marker reads.
pub fn check_destination_marker(
    dest: &Path,
    store_url: &str,
    store_id: Option<&str>,
) -> MarkerStatus {
    let meta = match std::fs::symlink_metadata(dest) {
        Ok(m) => m,
        Err(_) => return MarkerStatus::NotYetCreated,
    };
    if !meta.is_dir() {
        return MarkerStatus::NotADirectory;
    }
    let marker_path = dest.join(MARKER_FILE);
    if let Ok(mmeta) = std::fs::symlink_metadata(&marker_path) {
        if mmeta.file_type().is_symlink() || !mmeta.file_type().is_file() {
            return MarkerStatus::NonEmptyWithoutMarker;
        }
        if let Some(raw) = read_marker_file_safely(&marker_path) {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                let marker_store_id = val
                    .get("store_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let (Some(expected_id), Some(found_id)) = (
                    store_id.map(str::trim).filter(|s| !s.is_empty()),
                    marker_store_id,
                ) {
                    if found_id != expected_id {
                        return MarkerStatus::DifferentStore;
                    }
                    return MarkerStatus::ClaimedByStore;
                }

                let marker_store_url = val
                    .get("store_url")
                    .or_else(|| val.get("store"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(other_url) = marker_store_url {
                    let norm_other = other_url.trim_end_matches('/');
                    let norm_cur = store_url.trim_end_matches('/');
                    if norm_other != norm_cur {
                        return MarkerStatus::DifferentStore;
                    }
                }
            }
        }
        return MarkerStatus::ClaimedByStore;
    }
    match std::fs::read_dir(dest) {
        Ok(mut rd) => {
            if rd.next().is_some() {
                MarkerStatus::NonEmptyWithoutMarker
            } else {
                MarkerStatus::EmptyDir
            }
        }
        Err(_) => MarkerStatus::NonEmptyWithoutMarker,
    }
}

/// Collect configured project folder roots known to this Gateway instance.
fn configured_project_roots(state: &HostState) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut push = |p: &str| {
        if !p.is_empty() {
            let pb = PathBuf::from(p);
            if !roots.contains(&pb) {
                roots.push(pb);
            }
        }
    };
    for f in state.folders.lock().unwrap().snapshot().folders {
        push(&f.path);
    }
    if let Ok(ws) = state.workspace.lock() {
        for proj in &ws.store.projects {
            for f in &proj.folders {
                push(f);
            }
        }
    }
    if let Ok(perms) = state.perms.lock() {
        for p in &perms.state().projects {
            push(p);
        }
    }
    roots
}

/// Check whether `dest` is equal to or nested inside any configured project folder.
pub fn find_enclosing_project_folder(dest: &Path, project_roots: &[PathBuf]) -> Option<PathBuf> {
    let resolved_dest = crate::sandbox::model::resolve_path_strict(dest);
    for root in project_roots {
        if root.as_os_str().is_empty() {
            continue;
        }
        let resolved_root = crate::sandbox::model::resolve_path_strict(root);
        if resolved_root == Path::new("/") {
            continue;
        }
        if resolved_dest == resolved_root || resolved_dest.starts_with(&resolved_root) {
            return Some(resolved_root);
        }
    }
    None
}

/// Validate a value for one of the 4 allowed backup keys before forwarding or holding.
pub fn validate_backup_setting_value(key: &str, value: &Value) -> Result<Value, String> {
    match key {
        "backup.destination" => match value {
            Value::Null => Ok(Value::Null),
            Value::String(s) => validate_destination_path(s).map(Value::String),
            _ => Err("backup.destination must be an absolute path string or null.".into()),
        },
        "backup.schedule" => match value.as_str() {
            Some("off") => Ok(Value::String("off".into())),
            Some("daily") => Ok(Value::String("daily".into())),
            _ => Err("backup.schedule must be \"off\" or \"daily\".".into()),
        },
        "backup.retention_daily" => {
            let n = value
                .as_u64()
                .filter(|_| !value.is_f64() || value.as_i64().is_some())
                .ok_or_else(|| "backup.retention_daily must be an integer between 1 and 30.".to_owned())?;
            if (1..=30).contains(&n) {
                Ok(json!(n))
            } else {
                Err("backup.retention_daily must be between 1 and 30.".into())
            }
        }
        "backup.retention_weekly" => {
            let n = value
                .as_u64()
                .filter(|_| !value.is_f64() || value.as_i64().is_some())
                .ok_or_else(|| "backup.retention_weekly must be an integer between 0 and 12.".to_owned())?;
            if n <= 12 {
                Ok(json!(n))
            } else {
                Err("backup.retention_weekly must be between 0 and 12.".into())
            }
        }
        _ => Err(format!("Setting '{key}' is not in the backup settings allowlist.")),
    }
}

/// Extract and sanitize ONLY `storage_health` from Datalake `GET /health` JSON.
pub fn extract_storage_health(raw_health: &Value) -> wire::StorageHealthResponse {
    let Some(sh_val) = raw_health.get("storage_health").filter(|v| !v.is_null()) else {
        return wire::StorageHealthResponse {
            available: false,
            storage_health: None,
        };
    };
    let Ok(mut sh) = serde_json::from_value::<wire::StorageHealth>(sh_val.clone()) else {
        return wire::StorageHealthResponse {
            available: false,
            storage_health: None,
        };
    };
    if sh.error.as_deref().is_some_and(|e| !e.trim().is_empty()) {
        sh.error = Some(SAFE_STORAGE_HEALTH_ERROR.to_owned());
    } else {
        sh.error = None;
    }
    wire::StorageHealthResponse {
        available: true,
        storage_health: Some(sh),
    }
}

/// Clear the short-TTL cached `storage_health` response (e.g. after `POST /cleanup/run` or `POST /backup/run`).
pub fn invalidate_storage_health_cache(state: &HostState) {
    if let Ok(mut guard) = state.storage_health_cache.lock() {
        *guard = None;
    }
}

/// `GET /api/memory/backup/status` -> Datalake `GET /backup/status`.
async fn get_backup_status(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let store = match run_guards(&state, peer_loopback, &uri, &headers, false) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let client = match build_upstream_client() {
        Ok(c) => c,
        Err(r) => return r,
    };
    let secret = state.datalake_settings_key();
    let url = format!("{store}/backup/status");
    let resp = match attach_bearer(client.get(&url), &store, secret.as_ref())
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => {
            return json_err(
                StatusCode::BAD_GATEWAY,
                "DATALAKE_UNREACHABLE",
                "Could not reach local Memory service.",
            );
        }
    };
    let status = resp.status();
    let bytes = match read_body_capped(resp).await {
        Ok(b) => b,
        Err(_) => {
            return json_err(
                StatusCode::BAD_GATEWAY,
                "UPSTREAM_ERROR",
                "Memory service returned an unreadable backup status response.",
            );
        }
    };
    if status == StatusCode::NOT_FOUND {
        return json_err(
            StatusCode::NOT_FOUND,
            "NOT_SUPPORTED",
            "Memory service does not support backup status yet.",
        );
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(val) => {
            if status.is_success() {
                if let Ok(parsed) = serde_json::from_value::<wire::MemoryBackupStatus>(val.clone()) {
                    return no_store_json(
                        StatusCode::OK,
                        serde_json::to_value(parsed).unwrap_or(val),
                    );
                }
                return json_err(
                    StatusCode::BAD_GATEWAY,
                    "INVALID_UPSTREAM_BODY",
                    "Memory service returned an unexpected backup status payload.",
                );
            }
            no_store_json(
                StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                sanitize_upstream_error(val, status),
            )
        }
        Err(_) => json_err(
            StatusCode::BAD_GATEWAY,
            "INVALID_UPSTREAM_JSON",
            "Memory service returned invalid JSON.",
        ),
    }
}

/// `POST /api/memory/backup/run` -> Datalake `POST /backup/run` with body `{}` ONLY.
async fn post_backup_run(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let store = match run_guards(&state, peer_loopback, &uri, &headers, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    // Strictly reject any caller-supplied destination override or non-empty body.
    if !body.is_empty() {
        let Ok(parsed) = serde_json::from_slice::<Value>(&body) else {
            return json_err(
                StatusCode::BAD_REQUEST,
                "INVALID_REQUEST",
                "Request body must be an empty JSON object {}.",
            );
        };
        let Some(obj) = parsed.as_object() else {
            return json_err(
                StatusCode::BAD_REQUEST,
                "INVALID_REQUEST",
                "Request body must be an empty JSON object {}.",
            );
        };
        if !obj.is_empty() {
            return json_err(
                StatusCode::BAD_REQUEST,
                "INVALID_REQUEST",
                "Ad-hoc backup options or destination overrides are not allowed; body must be {}.",
            );
        }
    }

    let client = match build_upstream_client() {
        Ok(c) => c,
        Err(r) => return r,
    };
    let secret = state.datalake_settings_key();
    let url = format!("{store}/backup/run");
    let resp = match attach_bearer(
        client
            .post(&url)
            .header(header::CONTENT_TYPE, "application/json"),
        &store,
        secret.as_ref(),
    )
    .body("{}")
    .send()
    .await
    {
        Ok(r) => r,
        Err(_) => {
            return json_err(
                StatusCode::BAD_GATEWAY,
                "DATALAKE_UNREACHABLE",
                "Could not reach local Memory service.",
            );
        }
    };
    invalidate_storage_health_cache(&state);
    let status = resp.status();
    let bytes = match read_body_capped(resp).await {
        Ok(b) => b,
        Err(_) => {
            return json_err(
                StatusCode::BAD_GATEWAY,
                "UPSTREAM_ERROR",
                "Memory service returned an unreadable response.",
            );
        }
    };
    let parsed = serde_json::from_slice::<Value>(&bytes).unwrap_or_else(|_| json!({}));
    if status.is_success() {
        return no_store_json(
            StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::ACCEPTED),
            parsed,
        );
    }
    let out_status = match status.as_u16() {
        400 => StatusCode::BAD_REQUEST,
        409 => StatusCode::CONFLICT,
        429 => StatusCode::TOO_MANY_REQUESTS,
        404 => StatusCode::NOT_FOUND,
        503 => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_GATEWAY,
    };
    no_store_json(out_status, normalize_backup_run_error(parsed, out_status))
}

fn normalize_backup_run_error(val: Value, status: StatusCode) -> Value {
    let code = val
        .get("code")
        .or_else(|| val.get("error"))
        .and_then(Value::as_str)
        .unwrap_or(match status {
            StatusCode::CONFLICT => "already_running",
            StatusCode::TOO_MANY_REQUESTS => "cooldown",
            StatusCode::BAD_REQUEST => "bad_request",
            _ => "upstream_error",
        })
        .to_owned();
    let retry_after_seconds = val
        .get("retry_after_seconds")
        .or_else(|| val.get("retry_after_s"))
        .or_else(|| val.pointer("/detail/retry_after_seconds"))
        .or_else(|| val.pointer("/detail/retry_after_s"))
        .and_then(Value::as_u64);
    let message = val
        .get("message")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| match status {
            StatusCode::CONFLICT => "A backup is already running.".into(),
            StatusCode::TOO_MANY_REQUESTS => match retry_after_seconds {
                Some(s) => format!("Please wait {s}s before starting another backup."),
                None => "Please wait before starting another backup.".into(),
            },
            StatusCode::BAD_REQUEST => "Backup destination is not configured or invalid.".into(),
            _ => "Memory service could not start backup.".into(),
        });
    let mut obj = json!({
        "error": code,
        "code": code,
        "message": message,
    });
    if let Some(s) = retry_after_seconds {
        obj["retry_after_seconds"] = json!(s);
    }
    obj
}

fn sanitize_upstream_error(val: Value, status: StatusCode) -> Value {
    let code = val
        .get("error")
        .or_else(|| val.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("upstream_error");
    let message = val
        .get("message")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            "Memory service rejected authentication."
        } else {
            "Memory service request failed."
        });
    json!({
        "error": code,
        "message": message,
    })
}

/// Fetch one allowed backup setting from Datalake (`GET {store}/settings/{key}`).
async fn fetch_datalake_setting(
    store: &str,
    key: &str,
    secret: Option<&DatalakeSecret>,
) -> Result<(Value, Option<u64>), (StatusCode, String, String)> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(UPSTREAM_CONNECT_TIMEOUT)
        .timeout(UPSTREAM_REQUEST_TIMEOUT)
        .build()
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "HTTP_CLIENT_ERROR".into(),
                "Could not initialize upstream HTTP client.".into(),
            )
        })?;
    let url = format!("{store}/settings/{key}");
    let resp = attach_bearer(client.get(&url), store, secret)
        .send()
        .await
        .map_err(|_| {
            (
                StatusCode::BAD_GATEWAY,
                "DATALAKE_UNREACHABLE".into(),
                "Could not reach local Memory service.".into(),
            )
        })?;
    let status = resp.status();
    let bytes = read_body_capped(resp).await.map_err(|_| {
        (
            StatusCode::BAD_GATEWAY,
            "UPSTREAM_ERROR".into(),
            "Memory service returned an unreadable response.".into(),
        )
    })?;
    let val: Value = serde_json::from_slice(&bytes).map_err(|_| {
        (
            StatusCode::BAD_GATEWAY,
            "INVALID_UPSTREAM_JSON".into(),
            "Memory service returned invalid JSON.".into(),
        )
    })?;
    if !status.is_success() {
        let code = val
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("upstream_error")
            .to_owned();
        let msg = val
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Memory service rejected setting read.")
            .to_owned();
        return Err((
            StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
            code,
            msg,
        ));
    }
    let rev = val.get("rev").and_then(Value::as_u64);
    Ok((val, rev))
}

/// Forward a validated backup setting write to Datalake (`PUT {store}/settings/{key}`).
async fn forward_datalake_setting_put(
    store: &str,
    key: &str,
    value: &Value,
    base_rev: Option<u64>,
    secret: Option<&DatalakeSecret>,
) -> Result<(StatusCode, Value), (StatusCode, String, String)> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(UPSTREAM_CONNECT_TIMEOUT)
        .timeout(UPSTREAM_REQUEST_TIMEOUT)
        .build()
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "HTTP_CLIENT_ERROR".into(),
                "Could not initialize upstream HTTP client.".into(),
            )
        })?;
    let resolved_rev = match base_rev {
        Some(r) => Some(r),
        None => fetch_datalake_setting(store, key, secret)
            .await
            .ok()
            .and_then(|(_, r)| r),
    };
    let mut payload = json!({ "value": value, "by": "editor" });
    if let Some(r) = resolved_rev {
        payload["base_rev"] = json!(r);
    }
    let url = format!("{store}/settings/{key}");
    let resp = attach_bearer(
        client
            .put(&url)
            .header(header::CONTENT_TYPE, "application/json"),
        store,
        secret,
    )
    .body(payload.to_string())
    .send()
    .await
    .map_err(|_| {
        (
            StatusCode::BAD_GATEWAY,
            "DATALAKE_UNREACHABLE".into(),
            "Could not reach local Memory service.".into(),
        )
    })?;
    let status = resp.status();
    let bytes = read_body_capped(resp).await.map_err(|_| {
        (
            StatusCode::BAD_GATEWAY,
            "UPSTREAM_ERROR".into(),
            "Memory service returned an unreadable response.".into(),
        )
    })?;
    let val = serde_json::from_slice::<Value>(&bytes).unwrap_or_else(|_| json!({}));
    if !status.is_success() {
        let code = val
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("upstream_error")
            .to_owned();
        let msg = val
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Memory service rejected setting write.")
            .to_owned();
        return Err((
            StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
            code,
            msg,
        ));
    }
    Ok((StatusCode::OK, val))
}

/// `GET /api/memory/backup/settings/{key}` -> Datalake `GET /settings/{key}` (4-key allowlist).
async fn get_backup_setting(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: Uri,
    headers: HeaderMap,
    UrlPath(key): UrlPath<String>,
) -> Response {
    let store = match run_guards(&state, peer_loopback, &uri, &headers, false) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if !is_allowed_backup_key(&key) {
        return json_err(
            StatusCode::BAD_REQUEST,
            "KEY_NOT_ALLOWED",
            "Only backup.destination, backup.schedule, backup.retention_daily, and backup.retention_weekly are allowed.",
        );
    }
    let secret = state.datalake_settings_key();
    match fetch_datalake_setting(&store, &key, secret.as_ref()).await {
        Ok((val, _)) => no_store_json(StatusCode::OK, val),
        Err((code, kind, msg)) => json_err(code, &kind, &msg),
    }
}

/// `PUT /api/memory/backup/settings/{key}` -> strict 4-key allowlist + `confirm.rs` gate for
/// `backup.destination` changes and retention decreases.
async fn put_backup_setting(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: Uri,
    headers: HeaderMap,
    UrlPath(key): UrlPath<String>,
    body: Bytes,
) -> Response {
    let store = match run_guards(&state, peer_loopback, &uri, &headers, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if !is_allowed_backup_key(&key) {
        return json_err(
            StatusCode::BAD_REQUEST,
            "KEY_NOT_ALLOWED",
            "Only backup.destination, backup.schedule, backup.retention_daily, and backup.retention_weekly are allowed.",
        );
    }
    let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(&body) else {
        return json_err(
            StatusCode::BAD_REQUEST,
            "INVALID_JSON",
            "Body must be a JSON object containing \"value\".",
        );
    };
    let Some(raw_value) = obj.get("value") else {
        return json_err(
            StatusCode::BAD_REQUEST,
            "MISSING_VALUE",
            "Body must include \"value\".",
        );
    };
    let validated = match validate_backup_setting_value(&key, raw_value) {
        Ok(v) => v,
        Err(msg) => return json_err(StatusCode::BAD_REQUEST, "INVALID_VALUE", &msg),
    };
    let base_rev = obj.get("base_rev").and_then(Value::as_u64);
    let secret = state.datalake_settings_key();
    let origin = if headers.get(header::ORIGIN).is_some() {
        Origin::Settings
    } else {
        Origin::Connection
    };

    // Fetch current value from Datalake so we know old value for confirmation diffs and retention decrease checks.
    let current_fetched = fetch_datalake_setting(&store, &key, secret.as_ref())
        .await
        .ok()
        .map(|(v, _)| v.get("value").cloned().unwrap_or(Value::Null));
    let current_val = current_fetched.clone().unwrap_or(Value::Null);

    if key == "backup.destination" {
        let mut warnings: Vec<String> = Vec::new();
        let store_id = fetch_datalake_store_id(&store, secret.as_ref()).await;

        if let Some(dest_str) = validated.as_str() {
            let dest_path = Path::new(dest_str);
            let projects = configured_project_roots(&state);
            if let Some(proj) = find_enclosing_project_folder(dest_path, &projects) {
                let note = format!(
                    "Warning: this destination is inside project folder {} — unencrypted Memory snapshots would be stored inside a project/repository tree.",
                    crate::home_relative(&proj)
                );
                warnings.push(note);
            }
            let marker_status = check_destination_marker(dest_path, &store, store_id.as_deref());
            if let Some(note) = marker_status.warning_note() {
                warnings.push(note);
            }
        }

        let from = match &current_fetched {
            Some(v) => v
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| "not set".into()),
            None => "unknown".into(),
        };
        let to = validated
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| "not set (cleared)".into());
        let what = if warnings.is_empty() {
            "Memory backup destination: where full unencrypted Memory snapshots (credentials excluded) are saved".to_owned()
        } else {
            format!(
                "Memory backup destination: where full unencrypted Memory snapshots (credentials excluded) are saved. {}",
                warnings.join(" ")
            )
        };
        let held = Held::MemoryBackupSetting {
            key: key.clone(),
            value: validated,
            old: current_fetched.unwrap_or_else(|| json!("__unknown__")),
        };
        let pending_id = state
            .confirms
            .lock()
            .unwrap()
            .hold(held, what, from, to, origin, None);
        eprintln!("confirm: {pending_id} held ({key})");
        state.pending_changed();

        return no_store_json(
            StatusCode::ACCEPTED,
            json!({
                "held": true,
                "pending_id": pending_id,
                "key": key,
            }),
        );
    }

    // Decreasing retention requires interactive Allow confirmation because older snapshots may be pruned.
    // If the current retention could not be read from Datalake, fail closed and hold for confirmation.
    if matches!(key.as_str(), "backup.retention_daily" | "backup.retention_weekly") {
        let old_known = current_fetched.as_ref().and_then(Value::as_u64);
        let new_n = validated.as_u64().unwrap_or(0);
        let needs_confirm = match old_known {
            Some(old_n) => new_n < old_n,
            None => true,
        };
        if needs_confirm {
            let label = if key == "backup.retention_daily" {
                "Memory backup daily retention (reducing this may prune older daily snapshots)"
            } else {
                "Memory backup weekly retention (reducing this may prune older weekly snapshots)"
            };
            let (from, held_old) = match old_known {
                Some(n) => (n.to_string(), json!(n)),
                None => ("unknown".to_owned(), json!("__unknown__")),
            };
            let held = Held::MemoryBackupSetting {
                key: key.clone(),
                value: validated,
                old: held_old,
            };
            let pending_id = state.confirms.lock().unwrap().hold(
                held,
                label.to_owned(),
                from,
                new_n.to_string(),
                origin,
                None,
            );
            eprintln!("confirm: {pending_id} held ({key})");
            state.pending_changed();
            return no_store_json(
                StatusCode::ACCEPTED,
                json!({
                    "held": true,
                    "pending_id": pending_id,
                    "key": key,
                }),
            );
        }
    }

    let _ = current_val;
    match forward_datalake_setting_put(&store, &key, &validated, base_rev, secret.as_ref()).await {
        Ok((status, val)) => no_store_json(status, val),
        Err((code, kind, msg)) => json_err(code, &kind, &msg),
    }
}

/// Best-effort read of `store_id` from Datalake `GET /backup/status` for marker comparison.
async fn fetch_datalake_store_id(store: &str, secret: Option<&DatalakeSecret>) -> Option<String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(UPSTREAM_CONNECT_TIMEOUT)
        .timeout(UPSTREAM_REQUEST_TIMEOUT)
        .build()
        .ok()?;
    let url = format!("{store}/backup/status");
    let resp = attach_bearer(client.get(&url), store, secret)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = read_body_capped(resp).await.ok()?;
    let val = serde_json::from_slice::<Value>(&bytes).ok()?;
    val.get("store_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Apply a confirmed `Held::MemoryBackupSetting` after the user clicks Allow in the Editor.
pub async fn apply_confirmed_setting(
    state: &HostState,
    key: &str,
    value: &Value,
    old: &Value,
) -> Result<(), String> {
    if state.require_flag(wire::devflags::MEMORY_BACKUP_UI).is_err() {
        return Err("Memory backup UI is disabled.".into());
    }
    if !is_allowed_backup_key(key) {
        return Err(format!("Setting '{key}' is not allowed."));
    }
    let validated = validate_backup_setting_value(key, value)?;
    let Some(store) = state.memory_store.store.clone() else {
        return Err("Memory store is not configured on this instance.".into());
    };
    if !is_loopback_http_url(&store) {
        return Err("Memory backup proxy only forwards to a local loopback Memory store.".into());
    }
    let store = store.trim_end_matches('/');
    let secret = state.datalake_settings_key();
    let mut base_rev = None;
    if old != &json!("__unknown__") {
        let (cur_body, cur_rev) = fetch_datalake_setting(store, key, secret.as_ref())
            .await
            .map_err(|(_, _, msg)| msg)?;
        let cur_val = cur_body.get("value").cloned().unwrap_or(Value::Null);
        if &cur_val != old {
            return Err(
                "Setting changed while confirmation was pending; please review and retry.".into(),
            );
        }
        base_rev = cur_rev;
    }
    forward_datalake_setting_put(store, key, &validated, base_rev, secret.as_ref())
        .await
        .map(|_| ())
        .map_err(|(_, _, msg)| msg)
}

/// `GET /api/memory/storage-health` -> Datalake `GET /health` (`storage_health` ONLY, short-TTL cached).
async fn get_storage_health(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: Uri,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let store = match run_guards(&state, peer_loopback, &uri, &headers, false) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let force_refresh = q
        .get("refresh")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    if !force_refresh {
        if let Ok(guard) = state.storage_health_cache.lock() {
            if let Some((at, cached)) = guard.as_ref() {
                if at.elapsed() < STORAGE_HEALTH_CACHE_TTL {
                    return no_store_json(
                        StatusCode::OK,
                        serde_json::to_value(cached).unwrap_or_else(|_| json!({ "available": false, "storage_health": null })),
                    );
                }
            }
        }
    }

    let client = match build_upstream_client() {
        Ok(c) => c,
        Err(r) => return r,
    };
    let url = format!("{store}/health");
    let resp = match client.get(&url).send().await {
        Ok(r) => r,
        Err(_) => {
            return json_err(
                StatusCode::BAD_GATEWAY,
                "DATALAKE_UNREACHABLE",
                "Could not reach local Memory service.",
            );
        }
    };
    if !resp.status().is_success() {
        return json_err(
            StatusCode::BAD_GATEWAY,
            "UPSTREAM_ERROR",
            "Memory service health endpoint returned an error.",
        );
    }
    let bytes = match read_body_capped(resp).await {
        Ok(b) => b,
        Err(_) => {
            return json_err(
                StatusCode::BAD_GATEWAY,
                "UPSTREAM_ERROR",
                "Memory service health response could not be read.",
            );
        }
    };
    let Ok(parsed) = serde_json::from_slice::<Value>(&bytes) else {
        return json_err(
            StatusCode::BAD_GATEWAY,
            "INVALID_UPSTREAM_JSON",
            "Memory service health response was not valid JSON.",
        );
    };
    let out = extract_storage_health(&parsed);
    if let Ok(mut guard) = state.storage_health_cache.lock() {
        *guard = Some((Instant::now(), out.clone()));
    }
    no_store_json(
        StatusCode::OK,
        serde_json::to_value(out).unwrap_or_else(|_| json!({ "available": false, "storage_health": null })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get, post};
    use std::net::SocketAddr;
    use std::sync::Mutex;

    async fn spawn_test_gateway(
        dir: &Path,
        store: Option<String>,
        key_file: Option<PathBuf>,
        flag_on: bool,
    ) -> (SocketAddr, Arc<HostState>, String, tokio::task::JoinHandle<()>) {
        let mut flags = wire::DevFlags::default_on_with(&[]);
        flags.set_known(wire::devflags::MEMORY_BACKUP_UI, flag_on, &[]);
        let mut mem = crate::memory::Memory::default();
        mem.store = store;
        mem.datalake_settings_key_file = key_file;
        let state_dir = dir.join("state");
        let page_dir = dir.join("page");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&page_dir).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cfg = crate::server::HostConfig {
            addr,
            allowed_hosts: vec![],
            config_home: dir.join("home"),
            allowed_hosts_override: false,
            page_dir: page_dir.clone(),
            registry: crate::registry::AgentRegistry::default(),
            recent_folders: vec![],
            recent_file: None,
            state_dir: state_dir.clone(),
            checkout: PathBuf::new(),
            memory: true,
            memory_store: mem,
            root: dir.to_path_buf(),
            mail: crate::mail::MailConfig {
                folder: dir.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: Some("test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: dir.join("data/services"),
            labs_dir: None,
            native_ws_token: false,
            stack: Default::default(),
            dictation: Default::default(),
            dev: false,
            dev_flags: flags,
        };
        let state = HostState::new(&cfg);
        state.guard.write_key(&state_dir);
        let secret = std::fs::read_to_string(state_dir.join("settings-key"))
            .unwrap()
            .trim()
            .to_owned();
        let app = crate::server::router(state.clone(), page_dir);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        (addr, state, secret, handle)
    }

    async fn call_gw(
        client: &reqwest::Client,
        addr: SocketAddr,
        method: &str,
        path: &str,
        secret: &str,
        body: Option<&str>,
    ) -> (u16, Value) {
        let url = format!("http://{addr}{path}");
        let m = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        let mut req = client
            .request(m, &url)
            .header("authorization", format!("Bearer {secret}"));
        if let Some(b) = body {
            req = req
                .header("content-type", "application/json")
                .body(b.to_owned());
        }
        let resp = req.send().await.unwrap();
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        let val = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
        (status, val)
    }

    #[tokio::test]
    async fn flag_off_returns_404_feature_disabled_on_all_four_routes() {
        let dir = std::env::temp_dir().join(format!(
            "pioneer-mb-flag-off-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (addr, _state, secret, gw) =
            spawn_test_gateway(&dir, Some("http://127.0.0.1:18701".into()), None, false).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        let checks: [(&str, &str, Option<&str>); 5] = [
            ("GET", "/api/memory/backup/status", None),
            ("POST", "/api/memory/backup/run", Some("{}")),
            ("GET", "/api/memory/backup/settings/backup.schedule", None),
            (
                "PUT",
                "/api/memory/backup/settings/backup.schedule",
                Some(r#"{"value":"daily"}"#),
            ),
            ("GET", "/api/memory/storage-health", None),
        ];

        for (method, path, body) in checks {
            let (st, val) = call_gw(&client, addr, method, path, &secret, body).await;
            assert_eq!(st, 404, "{method} {path} flag OFF must 404: {val}");
            assert_eq!(val["error"], "FEATURE_DISABLED");
        }

        // Verify zero HTTP restore route exists (ServeDir fallback returns 404 or 405 Method Not Allowed).
        let (st, _) = call_gw(&client, addr, "POST", "/api/memory/backup/restore", &secret, Some("{}")).await;
        assert!(
            st == 404 || st == 405,
            "POST /api/memory/backup/restore must not exist, got {st}"
        );

        gw.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn strict_allowlist_and_body_validation_and_bearer_forwarding_and_confirm_gate() {
        let dir = std::env::temp_dir().join(format!(
            "pioneer-mb-proxy-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let dl_secret = "dl-secret-token-never-leak-98765";
        let key_file = dir.join("datalake-settings-key");
        std::fs::write(&key_file, format!("{dl_secret}\n")).unwrap();

        #[derive(Clone, Default)]
        struct MockDl {
            seen: Arc<Mutex<Vec<(String, String, Option<String>, String)>>>,
            settings: Arc<Mutex<HashMap<String, Value>>>,
            run_mode: Arc<Mutex<String>>,
        }

        let dl = MockDl::default();
        dl.settings
            .lock()
            .unwrap()
            .insert("backup.destination".into(), Value::Null);
        dl.settings
            .lock()
            .unwrap()
            .insert("backup.schedule".into(), json!("off"));
        dl.settings
            .lock()
            .unwrap()
            .insert("backup.retention_daily".into(), json!(7));
        dl.settings
            .lock()
            .unwrap()
            .insert("backup.retention_weekly".into(), json!(4));

        let dl_status = dl.clone();
        let dl_run = dl.clone();
        let dl_get_s = dl.clone();
        let dl_put_s = dl.clone();
        let dl_clean = dl.clone();
        let dl_health = dl.clone();

        let mock_app = Router::new()
            .route(
                "/backup/status",
                get(move |headers: HeaderMap| {
                    let dl = dl_status.clone();
                    async move {
                        let auth = headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        dl.seen
                            .lock()
                            .unwrap()
                            .push(("GET".into(), "/backup/status".into(), auth, String::new()));
                        let dest = dl
                            .settings
                            .lock()
                            .unwrap()
                            .get("backup.destination")
                            .cloned()
                            .unwrap_or(Value::Null);
                        (
                            StatusCode::OK,
                            axum::Json(json!({
                                "running": false,
                                "destination": dest,
                                "destination_reachable": true,
                                "destination_free_gib": 142.5,
                                "permissions_enforced": false,
                                "schedule": "daily",
                                "retention": { "daily": 7, "weekly": 4 },
                                "snapshots": [{ "id": "2026-12-25", "size_bytes": 1024, "verified": true, "pinned": false }]
                            })),
                        )
                    }
                }),
            )
            .route(
                "/backup/run",
                post(move |headers: HeaderMap, body: Bytes| {
                    let dl = dl_run.clone();
                    async move {
                        let auth = headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        let b = String::from_utf8_lossy(&body).into_owned();
                        dl.seen
                            .lock()
                            .unwrap()
                            .push(("POST".into(), "/backup/run".into(), auth, b));
                        match dl.run_mode.lock().unwrap().as_str() {
                            "409" => (
                                StatusCode::CONFLICT,
                                axum::Json(json!({ "code": "already_running", "message": "Backup already running" })),
                            ),
                            "429" => (
                                StatusCode::TOO_MANY_REQUESTS,
                                axum::Json(json!({ "code": "cooldown", "retry_after_seconds": 25, "message": "Cooldown active" })),
                            ),
                            _ => (
                                StatusCode::ACCEPTED,
                                axum::Json(json!({ "ok": true, "running": true })),
                            ),
                        }
                    }
                }),
            )
            .route(
                "/settings/{key}",
                get(move |headers: HeaderMap, UrlPath(key): UrlPath<String>| {
                    let dl = dl_get_s.clone();
                    async move {
                        let auth = headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        dl.seen
                            .lock()
                            .unwrap()
                            .push(("GET".into(), format!("/settings/{key}"), auth, String::new()));
                        let val = dl
                            .settings
                            .lock()
                            .unwrap()
                            .get(&key)
                            .cloned()
                            .unwrap_or(Value::Null);
                        (
                            StatusCode::OK,
                            axum::Json(json!({ "key": key, "value": val, "rev": 3 })),
                        )
                    }
                })
                .put(move |headers: HeaderMap, UrlPath(key): UrlPath<String>, body: Bytes| {
                    let dl = dl_put_s.clone();
                    async move {
                        let auth = headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        let b = String::from_utf8_lossy(&body).into_owned();
                        dl.seen
                            .lock()
                            .unwrap()
                            .push(("PUT".into(), format!("/settings/{key}"), auth, b.clone()));
                        let v: Value = serde_json::from_str(&b).unwrap_or(Value::Null);
                        let by_ok = v
                            .get("by")
                            .and_then(Value::as_str)
                            .is_some_and(|s| matches!(s, "menu" | "editor" | "gateway"));
                        if !by_ok {
                            return (
                                StatusCode::BAD_REQUEST,
                                axum::Json(json!({ "error": "bad_value", "message": "missing or invalid 'by'" })),
                            );
                        }
                        let new_val = v.get("value").cloned().unwrap_or(Value::Null);
                        dl.settings.lock().unwrap().insert(key.clone(), new_val.clone());
                        (
                            StatusCode::OK,
                            axum::Json(json!({ "key": key, "value": new_val, "rev": 4 })),
                        )
                    }
                }),
            )
            .route(
                "/cleanup/run",
                post(move |headers: HeaderMap, body: Bytes| {
                    let dl = dl_clean.clone();
                    async move {
                        let auth = headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        let b = String::from_utf8_lossy(&body).into_owned();
                        dl.seen
                            .lock()
                            .unwrap()
                            .push(("POST".into(), "/cleanup/run".into(), auth, b));
                        (
                            StatusCode::ACCEPTED,
                            axum::Json(json!({ "ok": true, "kind": "cleanup", "status": "running" })),
                        )
                    }
                }),
            )
            .route(
                "/health",
                get(move || {
                    let _ = &dl_health;
                    async move {
                        (
                            StatusCode::OK,
                            axum::Json(json!({
                                "ok": true,
                                "internal_secret_field": "must-not-forward",
                                "storage_health": {
                                    "status": "warning",
                                    "total_bytes": 5000000000u64,
                                    "live_bytes": 1000000000u64,
                                    "bloat_ratio": 5.0,
                                    "table_count": 16,
                                    "local_free_gib": 42.1,
                                    "warnings": [{ "code": "storage_bloat_ratio", "severity": "warning", "message": "Bloat ratio 5.0x" }],
                                    "error": "raw stack trace /home/internal/secret"
                                }
                            })),
                        )
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dl_addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });
        let store_url = format!("http://{dl_addr}");

        let (gw_addr, state, gw_secret, gw) =
            spawn_test_gateway(&dir, Some(store_url.clone()), Some(key_file), true).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // Register a project folder so we can test the inside-project-folder warning!
        let proj_dir = dir.join("my-project");
        std::fs::create_dir_all(&proj_dir).unwrap();
        state.folders.lock().unwrap().touch(&crate::folder(&proj_dir));

        // 1. Disallowed setting key is rejected with 400 and never reaches Datalake.
        let (st, val) = call_gw(
            &client,
            gw_addr,
            "PUT",
            "/api/memory/backup/settings/distiller.url",
            &gw_secret,
            Some(r#"{"value":"http://evil"}"#),
        )
        .await;
        assert_eq!(st, 400);
        assert_eq!(val["error"], "KEY_NOT_ALLOWED");

        // 2. POST /backup/run rejects caller-supplied destination override with 400.
        let (st, val) = call_gw(
            &client,
            gw_addr,
            "POST",
            "/api/memory/backup/run",
            &gw_secret,
            Some(r#"{"destination":"/tmp/evil"}"#),
        )
        .await;
        assert_eq!(st, 400);
        assert_eq!(val["error"], "INVALID_REQUEST");

        // 3. GET /backup/status sends Bearer <datalake-settings-key> and never leaks it in response.
        let (st, val) = call_gw(&client, gw_addr, "GET", "/api/memory/backup/status", &gw_secret, None).await;
        assert_eq!(st, 200);
        assert!(!val.to_string().contains(dl_secret));
        assert_eq!(val["permissions_enforced"], json!(false));

        // 4. POST /backup/run with `{}` sends Bearer <datalake-settings-key> and forwards 202 / 409 / 429 cleanly.
        let (st, _) = call_gw(&client, gw_addr, "POST", "/api/memory/backup/run", &gw_secret, Some("{}")).await;
        assert_eq!(st, 202);

        *dl.run_mode.lock().unwrap() = "409".into();
        let (st, val) = call_gw(&client, gw_addr, "POST", "/api/memory/backup/run", &gw_secret, Some("{}")).await;
        assert_eq!(st, 409);
        assert_eq!(val["code"], "already_running");

        *dl.run_mode.lock().unwrap() = "429".into();
        let (st, val) = call_gw(&client, gw_addr, "POST", "/api/memory/backup/run", &gw_secret, Some("{}")).await;
        assert_eq!(st, 429);
        assert_eq!(val["code"], "cooldown");
        assert_eq!(val["retry_after_seconds"], 25);

        // 5. PUT backup.destination inside project folder is HELD in confirm.rs (NOT written to Datalake!).
        //    The 202 response must return ONLY held/pending_id/key (no disk-probing fields); warnings live
        //    solely inside the rendered interactive Allow dialog.
        let inside_dest = proj_dir.join("backups");
        let (st, val) = call_gw(
            &client,
            gw_addr,
            "PUT",
            "/api/memory/backup/settings/backup.destination",
            &gw_secret,
            Some(&json!({ "value": inside_dest.display().to_string() }).to_string()),
        )
        .await;
        assert_eq!(st, 202);
        assert_eq!(val["held"], true);
        assert!(val.get("marker_status").is_none());
        assert!(val.get("marker_warning").is_none());
        assert!(val.get("inside_project_warning").is_none());
        // Datalake must NOT have received PUT /settings/backup.destination yet!
        assert!(
            !dl.seen
                .lock()
                .unwrap()
                .iter()
                .any(|(m, p, _, _)| m == "PUT" && p == "/settings/backup.destination"),
            "unconfirmed backup.destination write must never reach Datalake"
        );

        // Verify confirm.rs pending dialog carries the inside-project warning and one-time token.
        let pending_view = state.confirms.lock().unwrap().view(1, true);
        assert_eq!(pending_view.items.len(), 1);
        assert!(pending_view.items[0].what.contains("project folder"));
        let pending_id = pending_view.items[0].id.clone();
        let token = pending_view.items[0].token.clone().unwrap();

        // Approve the pending change -> NOW Datalake receives PUT /settings/backup.destination with Bearer!
        let taken = state
            .confirms
            .lock()
            .unwrap()
            .take(&pending_id, &token)
            .unwrap();
        state.apply_held(taken.held).await.unwrap();
        assert_eq!(
            dl.settings.lock().unwrap().get("backup.destination"),
            Some(&json!(inside_dest.display().to_string()))
        );

        // 6. PUT backup.schedule forwards directly with Bearer <datalake-settings-key>.
        let (st, val) = call_gw(
            &client,
            gw_addr,
            "PUT",
            "/api/memory/backup/settings/backup.schedule",
            &gw_secret,
            Some(r#"{"value":"daily"}"#),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(val["value"], "daily");
        assert!(!val.to_string().contains(dl_secret));

        // 7. Existing POST /cleanup/run via handle_memory_action attaches Bearer <datalake-settings-key>.
        let clean_res = state
            .handle_memory_action(wire::MemoryAction::RunCleanup)
            .await
            .unwrap();
        assert!(clean_res.ok);

        // 8. GET /api/memory/storage-health extracts ONLY storage_health and redacts internal error.
        let (st, val) = call_gw(&client, gw_addr, "GET", "/api/memory/storage-health", &gw_secret, None).await;
        assert_eq!(st, 200);
        assert_eq!(val["available"], true);
        assert!(val.get("internal_secret_field").is_none());
        assert_eq!(val["storage_health"]["error"], SAFE_STORAGE_HEALTH_ERROR);
        assert!(!val.to_string().contains("raw stack trace"));

        // 9. Browser same-origin GET fetch (no Origin, Sec-Fetch-Site: same-origin + Sec-Fetch-Dest: empty)
        //    is accepted on read-only GET, while cross-site GET is 403 and unauthenticated POST is 401.
        let sfs_get = client
            .get(format!("http://{gw_addr}/api/memory/storage-health"))
            .header("sec-fetch-site", "same-origin")
            .header("sec-fetch-dest", "empty")
            .send()
            .await
            .unwrap();
        assert_eq!(sfs_get.status().as_u16(), 200);

        let cross_get = client
            .get(format!("http://{gw_addr}/api/memory/storage-health"))
            .header("sec-fetch-site", "cross-site")
            .header("sec-fetch-dest", "empty")
            .send()
            .await
            .unwrap();
        assert_eq!(cross_get.status().as_u16(), 403);

        let unauth_post = client
            .post(format!("http://{gw_addr}/api/memory/backup/run"))
            .header("sec-fetch-site", "same-origin")
            .header("sec-fetch-dest", "empty")
            .header("content-type", "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(unauth_post.status().as_u16(), 401);

        // Verify Bearer <dl_secret> was sent on status, run, settings PUT, and cleanup/run!
        let expected_auth = Some(format!("Bearer {dl_secret}"));
        let seen = dl.seen.lock().unwrap();
        for (method, path) in [
            ("GET", "/backup/status"),
            ("POST", "/backup/run"),
            ("PUT", "/settings/backup.destination"),
            ("PUT", "/settings/backup.schedule"),
            ("POST", "/cleanup/run"),
        ] {
            assert!(
                seen.iter()
                    .any(|(m, p, a, _)| m == method && p == path && a == &expected_auth),
                "expected Bearer auth on {method} {path}; seen: {seen:?}"
            );
        }

        gw.abort();
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn marker_check_detects_empty_claimed_different_store_symlink_and_non_empty_dirs() {
        let dir = std::env::temp_dir().join(format!(
            "pioneer-mb-marker-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let missing = dir.join("missing");
        assert_eq!(
            check_destination_marker(&missing, "http://127.0.0.1:8701", None),
            MarkerStatus::NotYetCreated
        );

        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(
            check_destination_marker(&empty, "http://127.0.0.1:8701", None),
            MarkerStatus::EmptyDir
        );

        // Real Datalake marker format (`store_id` bucket/id) MUST NOT falsely report DifferentStore
        // when compared against a store URL (`http://127.0.0.1:8111`) with no Datalake store_id.
        let real_marker = dir.join("real-marker");
        std::fs::create_dir_all(&real_marker).unwrap();
        std::fs::write(
            real_marker.join(MARKER_FILE),
            r#"{"format_version":1,"store_id":"pioneer-memory-test"}"#,
        )
        .unwrap();
        assert_eq!(
            check_destination_marker(&real_marker, "http://127.0.0.1:8111", None),
            MarkerStatus::ClaimedByStore
        );
        assert_eq!(
            check_destination_marker(
                &real_marker,
                "http://127.0.0.1:8111",
                Some("pioneer-memory-test")
            ),
            MarkerStatus::ClaimedByStore
        );
        assert_eq!(
            check_destination_marker(
                &real_marker,
                "http://127.0.0.1:8111",
                Some("pioneer-memory-prod")
            ),
            MarkerStatus::DifferentStore
        );
        // Fixed-sentence warning must NEVER echo marker contents.
        assert!(
            !MarkerStatus::DifferentStore
                .warning_note()
                .unwrap()
                .contains("pioneer-memory-test")
        );

        // Legacy URL marker still compares URL-to-URL cleanly.
        let claimed = dir.join("claimed");
        std::fs::create_dir_all(&claimed).unwrap();
        std::fs::write(
            claimed.join(MARKER_FILE),
            r#"{"store_url":"http://127.0.0.1:8701"}"#,
        )
        .unwrap();
        assert_eq!(
            check_destination_marker(&claimed, "http://127.0.0.1:8701", None),
            MarkerStatus::ClaimedByStore
        );
        assert_eq!(
            check_destination_marker(&claimed, "http://127.0.0.1:8111", None),
            MarkerStatus::DifferentStore
        );

        // Symlinked marker file must be refused and never followed.
        #[cfg(unix)]
        {
            let target_secret = dir.join("outside.json");
            std::fs::write(&target_secret, r#"{"store_url":"secret-value"}"#).unwrap();
            let sym_dir = dir.join("symlink-marker");
            std::fs::create_dir_all(&sym_dir).unwrap();
            std::os::unix::fs::symlink(&target_secret, sym_dir.join(MARKER_FILE)).unwrap();
            assert_eq!(
                check_destination_marker(&sym_dir, "http://127.0.0.1:8701", None),
                MarkerStatus::NonEmptyWithoutMarker
            );
        }

        let dirty = dir.join("dirty");
        std::fs::create_dir_all(&dirty).unwrap();
        std::fs::write(dirty.join("random.txt"), "hello").unwrap();
        assert_eq!(
            check_destination_marker(&dirty, "http://127.0.0.1:8701", None),
            MarkerStatus::NonEmptyWithoutMarker
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn datalake_settings_key_is_blocked_by_os_sandbox_protection() {
        // Place synthetic home outside `/tmp` (since `/tmp` is a standard temp root in SandboxProfile).
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!(
                "pioneer-mb-sandbox-{}-{}",
                std::process::id(),
                crate::now_ms()
            ));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("home");
        let project = home.join("projects/app");
        let dl_state = home.join(".pioneer/data/datalake");
        let dl_key = dl_state.join("settings-key");
        let dl_nested_key = dl_state.join("state/settings-key");
        let custom_key = project.join("settings-key");
        std::fs::create_dir_all(dl_nested_key.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(&dl_key, "secret-dl-key\n").unwrap();
        std::fs::write(&dl_nested_key, "secret-dl-nested-key\n").unwrap();
        std::fs::write(&custom_key, "secret-custom-key\n").unwrap();

        assert!(
            crate::sandbox::model::is_kernel_excluded_secret_root(&dl_key, &home).is_some(),
            "~/.pioneer/data/datalake/settings-key must be kernel-excluded"
        );
        assert!(
            crate::sandbox::model::is_kernel_excluded_secret_root(&dl_nested_key, &home).is_some(),
            "~/.pioneer/data/datalake/state/settings-key must be kernel-excluded"
        );
        assert!(
            crate::sandbox::model::is_kernel_excluded_secret_root(&custom_key, &home).is_some(),
            "any settings-key file must be kernel-excluded"
        );
        assert!(
            crate::sandbox::model::is_sensitive_file_carveout(&dl_key, &home).is_some(),
            "settings-key must also be in sensitive file carve-out"
        );

        let sneaky_grant = wire::perms::DiskGrant {
            id: "g-dl".into(),
            path: dl_state.display().to_string(),
            access: wire::perms::DiskAccess::READ_WRITE,
            scope: wire::perms::GrantScope::Global,
            created_at: "now".into(),
            missing: false,
        };
        let model = crate::sandbox::model::SessionAccessModel::for_session(
            &project,
            &[],
            &[],
            &[],
            None,
            &[sneaky_grant],
            &[],
            &home,
        );
        let prof = model.to_sandbox_profile();
        assert!(
            !prof.allows_read(&dl_key),
            "SandboxProfile must NEVER allow reading ~/.pioneer/data/datalake/settings-key"
        );
        assert!(
            !prof.allows_read(&dl_nested_key),
            "SandboxProfile must NEVER allow reading ~/.pioneer/data/datalake/state/settings-key"
        );
        assert!(
            matches!(
                model.evaluate_read(&dl_key, true),
                crate::sandbox::model::PathDecision::HardBlock { .. }
            ),
            "evaluate_read on datalake settings-key must return HardBlock"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
