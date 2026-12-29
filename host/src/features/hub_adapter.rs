//! In-process Pioneer Hub mount & RPC adapter for `pioneer-hub-preview`.
//!
//! Enforces embedded security and operational invariants:
//! - **Fail-closed flag gate:** Returns `404` before any lazy store open or lock acquisition
//!   when `pioneer-hub-preview` is OFF; drops the mounted `HubState` (releasing `.hub.lock` +
//!   dir-fd lock) immediately when toggled OFF.
//! - **Loopback + exact browser same-origin / opaque-preview guards:** Rejects non-loopback
//!   peers (`403`), returns `405` on `OPTIONS`, emits zero `Access-Control-*` and zero `Set-Cookie`,
//!   blocks `Origin: null` / cross-origin / non-`same-origin` `Sec-Fetch-Site` browser requests (`403`),
//!   while keeping originless loopback CLI parity with standalone `:8491`.
//! - **Dynamic-scheme path-locked CSP + framing:** Emits path-locked `script-src` and
//!   `connect-src` for `/features/pioneer-hub-preview/hub/` with `X-Frame-Options: SAMEORIGIN` and
//!   `frame-ancestors 'self'` BEFORE `asset_cache`, while preserving route-specific sandbox CSP
//!   headers from `figures.rs` untouched.
//! - **Dual-lock + pre-lock `:8491` guard + zero redirects:** Defaults
//!   to `<state_dir>/hub`, refuses `~/.local/share/pioneer-hub` if a live standalone `:8491` Hub is
//!   running, fails closed cleanly on `.hub.lock` / dir-fd lock conflict, and handles both
//!   `/features/pioneer-hub-preview/hub` and `/features/pioneer-hub-preview/hub/` with zero redirects.
//! - **Folder picker hardening:** Refuses symlinks (target and `projects/`), `/`, `$HOME`,
//!   secret roots (`~/.ssh`, `~/.aws`, `~/.gnupg`, Pioneer secrets, `<state_dir>`), agent-writable
//!   folders (project/session/mail dirs), non-user-owned dirs, and world-writable dirs.

use std::{
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::any,
};
use feat_hub::{
    FLAG, HubProjectBrief, HubSettings, HubStatusKind, HubStatusSnapshot, MOUNT_PREFIX,
    SETTINGS_KEY, sanitize_settings,
};
use feature_slots::{FeatureError, FeatureRpcRequest, FeatureRpcResponse};
use pioneer_hub_server::{
    HubState, embedded_router,
    error::ServerError,
    http::SystemClock,
    live::LiveProbeConfig,
    projection::PROJECTION_SCHEMA_VERSION,
};
use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::features::{
    feature_store_lock, feature_store_path, load_feature_map_unlocked,
    write_feature_map_atomic_unlocked,
};
use crate::server::{HostState, PeerLoopback};

const CONFLICT_MESSAGE: &str =
    "Another Pioneer Hub is using this folder. Stop it or choose a different folder.";
const STANDALONE_HUB_PORT: u16 = 8491;

/// Mounted in-process Pioneer Hub instance (dropping it releases `.hub.lock` and Unix dir-fd lock).
struct MountedHub {
    data_dir: PathBuf,
    hub_state: HubState,
    router: Router,
}

/// Per-`HostState` holder for the lazily mounted embedded Pioneer Hub instance.
pub(crate) struct HubMountSlot {
    page_dir: PathBuf,
    listen_port: u16,
    inner: Mutex<Option<Arc<MountedHub>>>,
    /// Optional override for the pre-lock `:8491` probe in unit tests.
    #[cfg(test)]
    standalone_probe_override: Mutex<Option<bool>>,
}

impl HubMountSlot {
    pub(crate) fn new(page_dir: PathBuf, listen_port: u16) -> Self {
        Self {
            page_dir,
            listen_port,
            inner: Mutex::new(None),
            #[cfg(test)]
            standalone_probe_override: Mutex::new(None),
        }
    }

    /// Release any mounted Hub instance (dropping `.hub.lock` + dir-fd lock immediately).
    pub(crate) fn unmount(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            *guard = None;
        }
    }

    fn current(&self) -> Option<Arc<MountedHub>> {
        self.inner.lock().ok().and_then(|g| g.clone())
    }

    #[cfg(test)]
    pub(crate) fn set_standalone_probe_override(&self, active: Option<bool>) {
        if let Ok(mut guard) = self.standalone_probe_override.lock() {
            *guard = active;
        }
    }
}

/// Register the fail-closed in-process Pioneer Hub routes (zero redirects for bare & trailing slash).
pub(crate) fn routes() -> Router<Arc<HostState>> {
    Router::new()
        .route(MOUNT_PREFIX, any(handle_hub_root))
        .route(&format!("{MOUNT_PREFIX}/"), any(handle_hub_root))
        .route(&format!("{MOUNT_PREFIX}/{{*rest}}"), any(handle_hub_subpath))
}

/// Called when `prototype.pioneer-hub-preview` changes via Settings.
pub(crate) fn on_flag_changed(state: &HostState) {
    if !state.flag_on(FLAG) {
        state.hub_mount.unmount();
    }
}

/// Handle `host/feature_rpc` and `/api/features/pioneer-hub-preview/{method}` calls.
pub(crate) async fn dispatch(
    state: &Arc<HostState>,
    req: &FeatureRpcRequest,
) -> Result<FeatureRpcResponse, FeatureError> {
    match req.method.as_str() {
        "manifest" => Ok(FeatureRpcResponse {
            result: serde_json::to_value(feat_hub::MANIFEST).unwrap_or(Value::Null),
            intents: Vec::new(),
        }),
        "status" => {
            let snap = if state.any_live_window_safe_share() {
                HubStatusSnapshot {
                    kind: HubStatusKind::Off,
                    data_dir_display: String::new(),
                    using_default_dir: true,
                    projects_count: 0,
                    projects: Vec::new(),
                    message: Some("Hidden while Privacy Mode is active.".to_owned()),
                    settings: HubSettings::default(),
                }
            } else {
                compute_status(state, true).await
            };
            Ok(FeatureRpcResponse {
                result: serde_json::to_value(snap).unwrap_or(Value::Null),
                intents: Vec::new(),
            })
        }
        "settings" => {
            if req.params.is_null() {
                let settings = load_hub_settings(&state.state_dir);
                return Ok(FeatureRpcResponse {
                    result: serde_json::to_value(settings).unwrap_or(Value::Null),
                    intents: Vec::new(),
                });
            }
            let parsed: HubSettings =
                serde_json::from_value(req.params.clone()).map_err(|e| {
                    FeatureError::InvalidInput {
                        message: format!("Invalid Pioneer Hub settings: {e}"),
                    }
                })?;
            let mut clean =
                sanitize_settings(parsed).map_err(|message| FeatureError::InvalidInput { message })?;

            if let Some(ref raw_dir) = clean.data_dir {
                let validated = validate_custom_hub_dir(state, raw_dir).await.map_err(|message| {
                    FeatureError::InvalidInput { message }
                })?;
                clean.data_dir = Some(validated.display().to_string());
            }

            let prev = load_hub_settings(&state.state_dir);
            save_hub_settings(&state.state_dir, &clean)?;

            // If the configured folder changed, release the old lock before opening the new folder.
            if prev.data_dir != clean.data_dir {
                state.hub_mount.unmount();
            }

            let snap = compute_status(state, true).await;
            Ok(FeatureRpcResponse {
                result: serde_json::to_value(snap).unwrap_or(Value::Null),
                intents: Vec::new(),
            })
        }
        other => Err(FeatureError::InvalidInput {
            message: format!("unknown pioneer-hub-preview method '{other}'"),
        }),
    }
}

async fn handle_hub_root(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    req: Request<Body>,
) -> Response {
    handle_hub_request(state, peer_loopback, req, "/".to_owned()).await
}

async fn handle_hub_subpath(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    axum::extract::Path(rest): axum::extract::Path<String>,
    req: Request<Body>,
) -> Response {
    let inner_path = format!("/{}", rest.trim_start_matches('/'));
    handle_hub_request(state, peer_loopback, req, inner_path).await
}

async fn handle_hub_request(
    state: Arc<HostState>,
    peer_loopback: bool,
    req: Request<Body>,
    inner_path: String,
) -> Response {
    // 1. Fail-closed flag & Privacy Mode check BEFORE any lazy open or lock acquisition.
    if !state.flag_on(FLAG) || state.any_live_window_safe_share() {
        return StatusCode::NOT_FOUND.into_response();
    }

    // 2. Loopback-only in embedded mode (even when Remote/Reachable is enabled), and refuse
    //    proxy-forwarded requests carrying `Forwarded`, `X-Forwarded-For`, or `X-Forwarded-Host`
    //    so a same-machine proxy that rewrites `Host` to `127.0.0.1` cannot bypass the boundary.
    if !peer_loopback
        || req.headers().contains_key("forwarded")
        || req.headers().contains_key("x-forwarded-for")
        || req.headers().contains_key("x-forwarded-host")
    {
        return forbidden_json("Pioneer Hub is only available from this machine.");
    }

    // 3. No CORS preflight in embedded mode (OPTIONS -> 405, zero Access-Control-*).
    if req.method() == Method::OPTIONS {
        return no_cors_headers(StatusCode::METHOD_NOT_ALLOWED.into_response());
    }

    // 4. Exact browser same-origin & opaque-preview enforcement; originless loopback CLI
    //    requests retain parity with standalone :8491 (Holistic Security policy).
    let authority = match enforce_browser_boundary(
        &state,
        req.method(),
        req.uri(),
        req.headers(),
        &inner_path,
        peer_loopback,
    ) {
        Ok(auth) => auth,
        Err((status, msg)) => return no_cors_headers(json_err(status, msg)),
    };

    // 5. Lazily mount HubState + embedded_router (acquiring dual-lock on demand).
    let mounted = match ensure_mounted(&state).await {
        Ok(m) => m,
        Err(MountError::InUseElsewhere(msg)) => {
            return with_hub_security_headers(
                json_err(StatusCode::CONFLICT, &msg),
                &authority,
            );
        }
        Err(MountError::InvalidDir(msg) | MountError::Other(msg)) => {
            return with_hub_security_headers(
                json_err(StatusCode::SERVICE_UNAVAILABLE, &msg),
                &authority,
            );
        }
    };

    // 6. Build a fresh inner Request with the rewritten URI + original method, headers, and body
    //    (clearing outer Axum route `UrlParams` / `MatchedPath` extensions so parameterized inner
    //    routes like `/api/docs/{id}` extract exactly their own path params, with zero redirects).
    let pq = match req.uri().query() {
        Some(q) if !q.is_empty() => format!("{inner_path}?{q}"),
        _ => inner_path,
    };
    let Ok(new_uri) = pq.parse::<Uri>() else {
        return with_hub_security_headers(
            json_err(StatusCode::BAD_REQUEST, "invalid request path"),
            &authority,
        );
    };
    let (parts, body) = req.into_parts();
    let mut inner_builder = Request::builder().method(parts.method).uri(new_uri);
    if let Some(hdrs) = inner_builder.headers_mut() {
        *hdrs = parts.headers;
    }
    let Ok(inner_req) = inner_builder.body(body) else {
        return with_hub_security_headers(
            json_err(StatusCode::INTERNAL_SERVER_ERROR, "failed to construct inner request"),
            &authority,
        );
    };

    // 7. Dispatch in-process to `pioneer_hub_server::embedded_router`.
    let resp = match mounted.router.clone().oneshot(inner_req).await {
        Ok(r) => r,
        Err(infallible) => match infallible {},
    };

    with_hub_security_headers(resp, &authority)
}

/// Validate browser request boundaries and return validated authority for CSP.
fn enforce_browser_boundary(
    state: &HostState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    inner_path: &str,
    peer_loopback: bool,
) -> Result<String, (StatusCode, &'static str)> {
    let is_api = inner_path == "/api" || inner_path.starts_with("/api/");
    let is_read = matches!(*method, Method::GET | Method::HEAD);

    let has_origin = headers.contains_key(header::ORIGIN);
    let has_sec_fetch = headers.contains_key("sec-fetch-site")
        || headers.contains_key("sec-fetch-mode")
        || headers.contains_key("sec-fetch-dest")
        || headers.contains_key("sec-fetch-user");
    let is_browser = has_origin || has_sec_fetch;

    let authority = resolve_validated_authority(state, uri, headers, peer_loopback)?;

    if !is_browser {
        // Non-browser loopback CLI / local agent request: preserve :8491 parity.
        return Ok(authority);
    }

    // Validate Origin whenever present (rejects `Origin: null`, multiple Origins, cross-origin/port).
    let mut origin_matched = false;
    let origins: Vec<&HeaderValue> = headers.get_all(header::ORIGIN).iter().collect();
    if origins.len() > 1 {
        return Err((StatusCode::BAD_REQUEST, "multiple Origin headers refused"));
    }
    if let Some(raw_origin) = origins.first() {
        let Ok(origin_str) = raw_origin.to_str() else {
            return Err((StatusCode::FORBIDDEN, "invalid Origin header"));
        };
        let trimmed = origin_str.trim();
        if trimmed.eq_ignore_ascii_case("null") || trimmed.is_empty() {
            return Err((StatusCode::FORBIDDEN, "opaque origin refused"));
        }
        let expected_http = format!("http://{authority}");
        let expected_https = format!("https://{authority}");
        let scheme = detect_request_scheme(uri, headers);
        let matches_exact = if scheme == "https" {
            trimmed.eq_ignore_ascii_case(&expected_https)
        } else {
            trimmed.eq_ignore_ascii_case(&expected_http)
        };
        if !matches_exact || !state.guard.own_origin_for_peer(trimmed, peer_loopback) {
            return Err((StatusCode::FORBIDDEN, "cross-origin request refused"));
        }
        origin_matched = true;
    }

    // Validate Sec-Fetch-Site whenever present (and require `same-origin` on all browser `/api/*`
    // requests and all browser mutations).
    let sfs_vals: Vec<&HeaderValue> = headers.get_all("sec-fetch-site").iter().collect();
    if sfs_vals.len() > 1 {
        return Err((StatusCode::FORBIDDEN, "multiple Sec-Fetch-Site headers refused"));
    }
    let sfs = match sfs_vals.first() {
        Some(v) => Some(
            v.to_str()
                .map_err(|_| (StatusCode::FORBIDDEN, "invalid Sec-Fetch-Site header"))?
                .trim()
                .to_ascii_lowercase(),
        ),
        None => None,
    };

    if is_api {
        // Browser `/api/*` reads and writes MUST have `Sec-Fetch-Site: same-origin` (rejecting
        // cross-site, same-site, none, and missing Sec-Fetch-Site on browser requests).
        if sfs.as_deref() != Some("same-origin") {
            return Err((StatusCode::FORBIDDEN, "cross-site or non-same-origin API request refused"));
        }
        if !is_read && !origin_matched {
            return Err((StatusCode::FORBIDDEN, "mutating browser request requires matching Origin"));
        }
    } else {
        // Static Hub HTML/JS/WASM/CSS assets: allow same-origin iframe/subresource loads and
        // direct top-level navigation (`none` on GET/HEAD), strictly refuse cross-site / same-site
        // and refuse any non-GET/HEAD mutation without exact Origin + same-origin.
        if !is_read {
            if !origin_matched || sfs.as_deref() != Some("same-origin") {
                return Err((StatusCode::FORBIDDEN, "mutating request refused"));
            }
        } else if let Some(ref site) = sfs
            && site != "same-origin"
            && site != "none"
        {
            return Err((StatusCode::FORBIDDEN, "cross-site resource load refused"));
        }
    }

    Ok(authority)
}

fn resolve_validated_authority(
    state: &HostState,
    uri: &Uri,
    headers: &HeaderMap,
    peer_loopback: bool,
) -> Result<String, (StatusCode, &'static str)> {
    let raw_host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| uri.authority().map(|a| a.as_str()));
    match raw_host {
        Some(h) if !h.trim().is_empty() => {
            let trimmed = h.trim();
            // Reject whitespace / CSP-breaking characters defensively.
            if trimmed
                .bytes()
                .any(|b| b.is_ascii_control() || b.is_ascii_whitespace() || matches!(b, b';' | b',' | b'\'' | b'"'))
            {
                return Err((StatusCode::BAD_REQUEST, "invalid host header"));
            }
            let Some(canon) = crate::guard::host_entry(trimmed) else {
                return Err((StatusCode::BAD_REQUEST, "invalid host header"));
            };
            // Hub routes are strictly loopback-only even when a same-machine front
            // proxy (Tailscale / allowed_hosts) forwards over a loopback TCP socket.
            if !crate::guard::is_loopback_host_entry(&canon) {
                return Err((StatusCode::FORBIDDEN, "Pioneer Hub requires a local loopback address"));
            }
            if !state.guard.names_this_host_for_peer(&canon, peer_loopback) {
                return Err((StatusCode::FORBIDDEN, "host header refused"));
            }
            Ok(canon)
        }
        _ => Ok(format!("127.0.0.1:{}", state.hub_mount.listen_port)),
    }
}

fn detect_request_scheme(uri: &Uri, headers: &HeaderMap) -> &'static str {
    if uri.scheme_str().is_some_and(|s| s.eq_ignore_ascii_case("https")) {
        return "https";
    }
    if headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|o| o.to_ascii_lowercase().starts_with("https://"))
    {
        return "https";
    }
    "http"
}

/// Apply scheme-relative path-locked CSP, `X-Frame-Options: SAMEORIGIN`, nosniff, no-referrer,
/// no-store, and strip any `Access-Control-*` / `Set-Cookie` headers. Preserves route-specific
/// sandbox CSP headers (e.g. `figures.rs` uploaded SVG/PNG) untouched.
fn with_hub_security_headers(mut res: Response, authority: &str) -> Response {
    res = no_cors_headers(res);
    let headers = res.headers_mut();

    // Preserve route-specific sandbox CSP (e.g. `figures.rs` assets) untouched.
    // Scheme-less `{authority}/...` follows the page's own scheme (`http` or `https`).
    if !headers.contains_key(header::CONTENT_SECURITY_POLICY) {
        let csp = format!(
            "default-src 'self'; script-src {authority}{MOUNT_PREFIX}/ 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src {authority}{MOUNT_PREFIX}/; frame-ancestors 'self'; object-src 'none'; base-uri 'self'"
        );
        if let Ok(val) = HeaderValue::from_str(&csp) {
            headers.insert(header::CONTENT_SECURITY_POLICY, val);
        }
    }

    if !headers.contains_key(header::X_FRAME_OPTIONS) {
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("SAMEORIGIN"));
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

fn no_cors_headers(mut res: Response) -> Response {
    let headers = res.headers_mut();
    let cors_keys: Vec<_> = headers
        .keys()
        .filter(|k| {
            let name = k.as_str();
            name.starts_with("access-control-") || name == "set-cookie"
        })
        .cloned()
        .collect();
    for k in cors_keys {
        headers.remove(k);
    }
    res
}

fn forbidden_json(msg: &str) -> Response {
    no_cors_headers(json_err(StatusCode::FORBIDDEN, msg))
}

fn json_err(status: StatusCode, msg: &str) -> Response {
    let mut r = (status, axum::Json(json!({ "error": msg }))).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

enum MountError {
    InUseElsewhere(String),
    InvalidDir(String),
    Other(String),
}

async fn ensure_mounted(state: &Arc<HostState>) -> Result<Arc<MountedHub>, MountError> {
    let settings = load_hub_settings(&state.state_dir);
    let (target_dir, using_default) = resolve_effective_hub_dir(state, &settings).await?;

    // Fast path: already mounted on the exact target_dir.
    if let Some(existing) = state.hub_mount.current() {
        if existing.data_dir == target_dir {
            return Ok(existing);
        }
        // Directory changed: drop old handle to release its dual-lock before opening new folder.
        state.hub_mount.unmount();
    }

    // Pre-lock `:8491` transition guard: refuse opening `~/.local/share/pioneer-hub` if an older
    // standalone Hub is currently responding on `:8491`.
    if !using_default && is_default_standalone_hub_dir(&target_dir) && standalone_hub_running(state).await {
        return Err(MountError::InUseElsewhere(CONFLICT_MESSAGE.to_owned()));
    }

    // Resolve sibling `<release>/hub-ui/` directory (NEVER inside `page_dir`); fallbacks to
    // dev checkouts are strictly restricted to `--dev` mode so a sealed release never serves
    // unsealed development files.
    let Some(static_dir) =
        resolve_hub_ui_dir(&state.hub_mount.page_dir, &state.checkout, state.dev_mode)
    else {
        return Err(MountError::Other(
            "Pioneer Hub interface files are missing from this release.".to_owned(),
        ));
    };
    let port = state.hub_mount.listen_port;
    let instance_label = crate::about::instance()
        .map(|i| format!("gateway-{i}"))
        .unwrap_or_else(|| "gateway-embedded".to_owned());

    let live_cfg = LiveProbeConfig {
        pioneer_chat_dir: resolve_pioneer_chat_root(&state.state_dir),
        pioneer_memory_dir: PathBuf::new(),
        pioneer_config_path: PathBuf::new(),
        editor_instances_dir: PathBuf::new(),
        messaging_dir: state.mail_cfg.folder.clone(),
    };

    // Brief retry if an in-flight request is finishing dropping our own previous Arc<MountedHub>.
    let mut last_err: Option<ServerError> = None;
    for attempt in 0..5 {
        let dir_clone = target_dir.clone();
        let inst_clone = instance_label.clone();
        let probe_cfg = live_cfg.clone();
        let open_res = tokio::task::spawn_blocking(move || {
            let exclusive = HubState::recover_workflow(&dir_clone, true)?;
            let (mut hub_state, _reports) = HubState::open_with_lock(
                &dir_clone,
                exclusive,
                PROJECTION_SCHEMA_VERSION,
                probe_cfg,
                Arc::new(SystemClock),
            )?;
            // Mount read-only Priorities & Workflow views (`None` key file: every keyed action
            // fails closed because no admin/approver key file is loaded in Part 1).
            let _ = hub_state.enable_ranking(None);
            hub_state.enable_workflow(None)?;
            let _ = hub_state.update_lock_owner(port, inst_clone);
            Ok::<HubState, ServerError>(hub_state)
        })
        .await
        .map_err(|e| MountError::Other(format!("Could not start Pioneer Hub ({e}).")))?;

        match open_res {
            Ok(hub_state) => {
                let router = embedded_router(hub_state.clone(), Some(static_dir.clone()));
                let mounted = Arc::new(MountedHub {
                    data_dir: target_dir,
                    hub_state,
                    router,
                });
                if let Ok(mut guard) = state.hub_mount.inner.lock() {
                    if let Some(prev) = guard.as_ref()
                        && prev.data_dir == mounted.data_dir
                    {
                        return Ok(prev.clone());
                    }
                    *guard = Some(mounted.clone());
                }
                return Ok(mounted);
            }
            Err(ServerError::Locked { .. }) if attempt < 4 => {
                // Retry briefly in case a just-dropped in-flight Arc<MountedHub> is releasing its lock.
                last_err = Some(ServerError::Locked {
                    owner_summary: String::new(),
                });
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            Err(err) => {
                last_err = Some(err);
                break;
            }
        }
    }

    match last_err {
        Some(ServerError::Locked { .. }) => {
            Err(MountError::InUseElsewhere(CONFLICT_MESSAGE.to_owned()))
        }
        Some(err) => Err(MountError::Other(format!(
            "Pioneer Hub could not open its folder ({err})."
        ))),
        None => Err(MountError::Other("Pioneer Hub could not start.".to_owned())),
    }
}

async fn compute_status(state: &Arc<HostState>, try_mount: bool) -> HubStatusSnapshot {
    let settings = load_hub_settings(&state.state_dir);
    let using_default = settings.data_dir.is_none();
    let display = match settings.data_dir.as_deref() {
        Some(custom) => custom.to_owned(),
        None => "Default Hub folder (separate for this environment)".to_owned(),
    };

    if !state.flag_on(FLAG) {
        return HubStatusSnapshot {
            kind: HubStatusKind::Off,
            data_dir_display: display,
            using_default_dir: using_default,
            projects_count: 0,
            projects: Vec::new(),
            message: Some("Turn on Pioneer Hub in Settings > Prototypes to use it.".to_owned()),
            settings,
        };
    }

    if !try_mount {
        if let Some(m) = state.hub_mount.current() {
            let projects = m
                .hub_state
                .project_briefs()
                .into_iter()
                .map(|(id, name)| HubProjectBrief { id, name })
                .collect::<Vec<_>>();
            return HubStatusSnapshot {
                kind: HubStatusKind::Ready,
                data_dir_display: display,
                using_default_dir: using_default,
                projects_count: projects.len(),
                projects,
                message: None,
                settings,
            };
        }
    }

    match ensure_mounted(state).await {
        Ok(m) => {
            let projects = m
                .hub_state
                .project_briefs()
                .into_iter()
                .map(|(id, name)| HubProjectBrief { id, name })
                .collect::<Vec<_>>();
            HubStatusSnapshot {
                kind: HubStatusKind::Ready,
                data_dir_display: display,
                using_default_dir: using_default,
                projects_count: projects.len(),
                projects,
                message: None,
                settings,
            }
        }
        Err(MountError::InUseElsewhere(msg)) => HubStatusSnapshot {
            kind: HubStatusKind::InUseElsewhere,
            data_dir_display: display,
            using_default_dir: using_default,
            projects_count: 0,
            projects: Vec::new(),
            message: Some(msg),
            settings,
        },
        Err(MountError::InvalidDir(msg) | MountError::Other(msg)) => HubStatusSnapshot {
            kind: HubStatusKind::Error,
            data_dir_display: display,
            using_default_dir: using_default,
            projects_count: 0,
            projects: Vec::new(),
            message: Some(msg),
            settings,
        },
    }
}

async fn resolve_effective_hub_dir(
    state: &HostState,
    settings: &HubSettings,
) -> Result<(PathBuf, bool), MountError> {
    match settings.data_dir.as_deref() {
        None => {
            let dir = state.state_dir.join("hub");
            if let Ok(meta) = fs::symlink_metadata(&dir)
                && meta.file_type().is_symlink()
            {
                return Err(MountError::InvalidDir(
                    "Default Hub folder cannot be a symbolic link.".to_owned(),
                ));
            }
            Ok((dir, true))
        }
        Some(raw) => {
            let validated = validate_custom_hub_dir(state, raw)
                .await
                .map_err(MountError::InvalidDir)?;
            Ok((validated, false))
        }
    }
}

/// Hardened folder picker validation:
/// refuses symlinks (target and `projects/`), `/`, `$HOME`, secret roots, standard temp roots
/// (`/tmp`, `/var/tmp`, `$TMPDIR`, `/dev/shm`), non-user-owned dirs, group/world-writable dirs
/// (`mode & 0o022 != 0`), and any folder overlapping an agent-writable place (registered projects,
/// active sessions, mailbox, saved runtime write Folder Exceptions, or default `SessionAccessModel`
/// writable roots).
pub(crate) async fn validate_custom_hub_dir(
    state: &HostState,
    raw: &str,
) -> Result<PathBuf, String> {
    let mut temp_roots = crate::sandbox::standard_temp_roots();
    for extra_tmp in ["/dev/shm", "/run/shm"] {
        let p = PathBuf::from(extra_tmp);
        if p.exists() {
            temp_roots.push(fs::canonicalize(&p).unwrap_or(p));
        }
    }
    validate_custom_hub_dir_with(state, raw, &temp_roots).await
}

async fn validate_custom_hub_dir_with(
    state: &HostState,
    raw: &str,
    temp_roots: &[PathBuf],
) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Choose a folder path or leave blank to use the default.".to_owned());
    }
    if trimmed.contains('\0') {
        return Err("Folder path is not valid.".to_owned());
    }

    let home = home_dir();
    let expanded = if let Some(rest) = trimmed.strip_prefix("~/") {
        home.join(rest)
    } else if trimmed == "~" {
        home.clone()
    } else {
        PathBuf::from(trimmed)
    };

    if !expanded.is_absolute() {
        return Err("Please enter a full folder path.".to_owned());
    }

    // Refuse symlink at the target path itself before canonicalizing.
    if let Ok(meta) = fs::symlink_metadata(&expanded) {
        if meta.file_type().is_symlink() {
            return Err("Symbolic links cannot be used as a Pioneer Hub data folder.".to_owned());
        }
        if !meta.is_dir() {
            return Err("That path is a file, not a folder.".to_owned());
        }
    }

    // Resolve strictly via existing ancestor canonicalization (allows creating a leaf folder).
    let canon = resolve_path_strict(&expanded)?;

    if canon == Path::new("/") || canon == home {
        return Err("Choose a dedicated folder rather than your home or root folder.".to_owned());
    }

    // Refuse standard temp roots outright (`/tmp`, `/var/tmp`, `$TMPDIR`, `/dev/shm`).
    for tr in temp_roots {
        if tr.as_os_str().is_empty() || tr == Path::new("/") {
            continue;
        }
        if canon.starts_with(tr) || tr.starts_with(&canon) {
            return Err(
                "Temporary folders cannot be used for Pioneer Hub data.".to_owned(),
            );
        }
    }

    // Refuse secret roots (`~/.ssh`, `~/.aws`, `~/.gnupg`, Pioneer secrets, `<state_dir>`).
    let extra_secret = [state.state_dir.clone()];
    if crate::sandbox::is_kernel_excluded_secret_root_with_state(&canon, &home, &extra_secret)
        .is_some()
        || crate::sandbox::is_kernel_excluded_secret_root(&canon, &home).is_some()
    {
        return Err("Protected folders cannot be used for Pioneer Hub data.".to_owned());
    }

    // Refuse symlinks on `<dir>/projects` if already present.
    let projects_sub = canon.join("projects");
    if let Ok(meta) = fs::symlink_metadata(&projects_sub)
        && meta.file_type().is_symlink()
    {
        return Err("The projects subfolder cannot be a symbolic link.".to_owned());
    }

    // Refuse non-owner, group-writable, or world-writable directories (`mode & 0o022 != 0`).
    #[cfg(unix)]
    check_unix_dir_ownership_and_mode(&canon)?;

    // Refuse any folder inside or containing an agent-writable folder (registered projects, active
    // session folders, shared mailbox, saved runtime write Folder Exceptions, or default sandbox
    // model writable roots such as `~/.cache`, `~/.local/state`, `~/.cargo`).
    let mut agent_writable_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(mail_canon) = fs::canonicalize(&state.mail_cfg.folder) {
        agent_writable_dirs.push(mail_canon);
    } else if !state.mail_cfg.folder.as_os_str().is_empty() {
        agent_writable_dirs.push(state.mail_cfg.folder.clone());
    }
    if let Ok(ws) = state.workspace.lock() {
        for p in &ws.store.projects {
            for f in &p.folders {
                let pb = PathBuf::from(f);
                agent_writable_dirs.push(fs::canonicalize(&pb).unwrap_or(pb));
            }
        }
    }
    for s in state.sessions.read().await.iter() {
        if !s.folder.path.is_empty() {
            let pb = PathBuf::from(&s.folder.path);
            agent_writable_dirs.push(fs::canonicalize(&pb).unwrap_or(pb));
        }
    }
    let saved_grants: Vec<wire::perms::DiskGrant> = state
        .perms
        .lock()
        .map(|p| p.state().disk_grants.clone())
        .unwrap_or_default();
    for g in &saved_grants {
        if g.access.write && !g.path.is_empty() {
            let pb = PathBuf::from(&g.path);
            agent_writable_dirs.push(fs::canonicalize(&pb).unwrap_or(pb));
        }
    }
    // Refuse `~/.cache` (and `$XDG_CACHE_HOME`) wholesale because `SessionAccessModel` enumerates
    // non-symlink children of the cache root as agent-writable runtime caches.
    agent_writable_dirs.push(crate::sandbox::resolve_path_strict(&home.join(".cache")));
    if let Ok(xc) = std::env::var("XDG_CACHE_HOME") {
        let p = PathBuf::from(xc.trim());
        if p.is_absolute() {
            agent_writable_dirs.push(crate::sandbox::resolve_path_strict(&p));
        }
    }
    // Ask the authoritative `SessionAccessModel` what a default agent session can write so
    // runtime caches (`~/.local/state/mise`, `~/.cargo`, etc.) are automatically refused.
    let probe_project = state.state_dir.join(".hub-probe-nonexistent-project");
    let mail_opt = (!state.mail_cfg.folder.as_os_str().is_empty()).then_some(state.mail_cfg.folder.as_path());
    let default_model = crate::sandbox::SessionAccessModel::for_session(
        &probe_project,
        &[],
        &[],
        &[],
        mail_opt,
        &saved_grants,
        &[],
        &home,
    );
    for rule in &default_model.rules {
        if !rule.access.write || rule.path == probe_project {
            continue;
        }
        // Skip temp roots if the caller explicitly passed an empty `temp_roots` slice (unit tests).
        if rule.is_temp_root && temp_roots.is_empty() {
            continue;
        }
        agent_writable_dirs.push(rule.path.clone());
    }

    for aw in &agent_writable_dirs {
        if aw.as_os_str().is_empty() || aw == Path::new("/") {
            continue;
        }
        if canon.starts_with(aw) || aw.starts_with(&canon) {
            return Err(
                "Choose a separate folder that agents cannot write to.".to_owned(),
            );
        }
    }

    Ok(canon)
}

fn resolve_path_strict(path: &Path) -> Result<PathBuf, String> {
    if path.exists() {
        let meta = fs::symlink_metadata(path)
            .map_err(|_| "Could not inspect that folder.".to_owned())?;
        if meta.file_type().is_symlink() {
            return Err("Symbolic links cannot be used as a Pioneer Hub data folder.".to_owned());
        }
        return fs::canonicalize(path)
            .map_err(|_| "Could not resolve that folder path.".to_owned());
    }
    // Walk up to nearest existing ancestor; reject any `..` or symlink component along the tail.
    let mut tail = Vec::new();
    let mut cur = path;
    while !cur.exists() {
        let name = cur
            .file_name()
            .ok_or_else(|| "Folder path is not valid.".to_owned())?;
        if name == ".." || name == "." {
            return Err("Folder path cannot contain relative segments.".to_owned());
        }
        tail.push(name.to_os_string());
        cur = cur
            .parent()
            .ok_or_else(|| "Folder path has no valid parent.".to_owned())?;
    }
    let meta =
        fs::symlink_metadata(cur).map_err(|_| "Could not inspect parent folder.".to_owned())?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err("Parent path must be a regular folder, not a symbolic link.".to_owned());
    }
    let mut out = fs::canonicalize(cur)
        .map_err(|_| "Could not resolve parent folder path.".to_owned())?;
    for seg in tail.into_iter().rev() {
        out.push(seg);
    }
    Ok(out)
}

#[cfg(unix)]
fn check_unix_dir_ownership_and_mode(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;

    let mut cur = path;
    while !cur.exists() {
        let Some(parent) = cur.parent() else {
            return Err("Folder path has no accessible parent.".to_owned());
        };
        cur = parent;
    }
    let meta = fs::metadata(cur).map_err(|_| "Could not check folder permissions.".to_owned())?;
    let my_uid = unsafe { libc::geteuid() };
    if meta.uid() != my_uid {
        return Err("Choose a folder owned by your user account.".to_owned());
    }
    if (meta.mode() & 0o022) != 0 {
        return Err(
            "Group-writable or world-writable folders cannot be used for Pioneer Hub data."
                .to_owned(),
        );
    }
    Ok(())
}

fn is_default_standalone_hub_dir(canon_target: &Path) -> bool {
    let default_standalone = home_dir().join(".local/share/pioneer-hub");
    let canon_standalone = fs::canonicalize(&default_standalone).unwrap_or(default_standalone);
    canon_target == canon_standalone
}

async fn standalone_hub_running(_state: &HostState) -> bool {
    #[cfg(test)]
    if let Ok(guard) = _state.hub_mount.standalone_probe_override.lock()
        && let Some(v) = *guard
    {
        return v;
    }

    let addr = SocketAddr::from(([127, 0, 0, 1], STANDALONE_HUB_PORT));
    let Ok(Ok(mut stream)) =
        tokio::time::timeout(Duration::from_millis(200), tokio::net::TcpStream::connect(addr)).await
    else {
        return false;
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let req = b"GET /health HTTP/1.1\r\nHost: 127.0.0.1:8491\r\nConnection: close\r\n\r\n";
    if tokio::time::timeout(Duration::from_millis(200), stream.write_all(req))
        .await
        .is_err()
    {
        return false;
    }
    let mut buf = [0u8; 256];
    matches!(
        tokio::time::timeout(Duration::from_millis(200), stream.read(&mut buf)).await,
        Ok(Ok(n)) if n > 0 && std::str::from_utf8(&buf[..n]).is_ok_and(|s| s.starts_with("HTTP/1."))
    )
}

/// Resolve the root data directory (`<root>`) from a Gateway `state_dir`.
/// For instance layouts `<root>/<env>/state` (e.g. `.../prod/state`), returns `<root>` so
/// `probe_service_release` finds `<root>/prod/current`; otherwise returns `state_dir.parent()`.
fn resolve_pioneer_chat_root(state_dir: &Path) -> PathBuf {
    let Some(parent) = state_dir.parent() else {
        return PathBuf::new();
    };
    if state_dir.file_name().and_then(|s| s.to_str()) == Some("state")
        && let Some(grandparent) = parent.parent()
        && !grandparent.as_os_str().is_empty()
    {
        return grandparent.to_path_buf();
    }
    parent.to_path_buf()
}

/// Resolve the embedded Hub UI static bundle directory.
/// Strictly checks sibling `<release>/hub-ui` (NEVER inside `<release>/page`) first.
/// Development fallbacks (`checkout` / `CARGO_MANIFEST_DIR`) are NEVER used when running from a
/// sealed release layout (detected by sibling `SHA256SUMS`, even when started with `--dev`, as
/// Production and Test run) or when `dev_mode == false`.
fn resolve_hub_ui_dir(page_dir: &Path, checkout: &Path, dev_mode: bool) -> Option<PathBuf> {
    if let Some(parent) = page_dir.parent() {
        let sibling = parent.join("hub-ui");
        if sibling.join("index.html").is_file() {
            return Some(sibling);
        }
        // A sealed release folder (marked by `SHA256SUMS`) NEVER falls back to unsealed
        // development/checkout directories even when `--dev` is passed on Prod/Test.
        if parent.join("SHA256SUMS").is_file() {
            return None;
        }
    }
    if !dev_mode {
        return None;
    }
    if !checkout.as_os_str().is_empty() {
        let dev = checkout.join("crates/pioneer-hub-ui/dist");
        if dev.join("index.html").is_file() {
            return Some(dev);
        }
    }
    let manifest_fallback = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(|p| p.join("crates/pioneer-hub-ui/dist"));
    if let Some(dir) = manifest_fallback
        && dir.join("index.html").is_file()
    {
        return Some(dir);
    }
    None
}

fn load_hub_settings(state_dir: &Path) -> HubSettings {
    let path = feature_store_path(state_dir, FLAG);
    let _guard = feature_store_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    load_feature_map_unlocked(&path)
        .ok()
        .and_then(|map| map.get(SETTINGS_KEY).cloned())
        .and_then(|v| serde_json::from_value::<HubSettings>(v).ok())
        .and_then(|s| sanitize_settings(s).ok())
        .unwrap_or_default()
}

fn save_hub_settings(state_dir: &Path, settings: &HubSettings) -> Result<(), FeatureError> {
    let path = feature_store_path(state_dir, FLAG);
    let _guard = feature_store_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut map = load_feature_map_unlocked(&path).unwrap_or_default();
    let val = serde_json::to_value(settings).map_err(|e| FeatureError::Internal {
        message: format!("serialize hub settings: {e}"),
    })?;
    map.insert(SETTINGS_KEY.to_owned(), val);
    write_feature_map_atomic_unlocked(&path, &map)
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::tests::test_state;
    use crate::server::{HostConfig, HostState, router};
    use std::net::SocketAddr;

    async fn spawn_hub_test_server(
        root: &Path,
        flags: &[&str],
    ) -> (SocketAddr, Arc<HostState>, tokio::task::JoinHandle<()>) {
        let state_dir = root.join("state");
        let page_dir = root.join("page");
        let hub_ui = root.join("hub-ui");
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&page_dir).unwrap();
        fs::create_dir_all(&hub_ui).unwrap();
        fs::write(
            hub_ui.join("index.html"),
            "<!doctype html><html><body><script type=\"module\" src=\"./boot.js\"></script></body></html>",
        )
        .unwrap();
        fs::write(hub_ui.join("boot.js"), "console.log('boot');\n").unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cfg = HostConfig {
            addr,
            allowed_hosts: Vec::new(),
            config_home: root.to_path_buf(),
            allowed_hosts_override: false,
            page_dir: page_dir.clone(),
            registry: crate::registry::AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir,
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: root.to_path_buf(),
            mail: crate::mail::MailConfig {
                folder: root.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: Some("test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: root.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::parse(flags.iter().copied()).0,
        };
        let state = HostState::new(&cfg);
        let app = router(state.clone(), page_dir);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        (addr, state, handle)
    }

    #[tokio::test]
    async fn flag_off_returns_404_and_acquires_zero_lock() {
        let root = std::env::temp_dir().join(format!(
            "hub-adapter-off-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let (addr, state, handle) = spawn_hub_test_server(&root, &[]).await;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();

        let resp = client
            .get(format!("http://{addr}{MOUNT_PREFIX}/api/projects"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert!(
            !state.state_dir.join("hub/.hub.lock").exists(),
            "flag OFF must never open store or create .hub.lock"
        );

        handle.abort();
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn embedded_mount_enforces_csp_origin_options_zero_cors_and_zero_redirects() {
        let root = std::env::temp_dir().join(format!(
            "hub-adapter-sec-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let (addr, state, handle) = spawn_hub_test_server(&root, &[FLAG]).await;
        let base = format!("http://{addr}");
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();

        // 1. Bare prefix AND trailing slash both return 200 (zero redirects) with path-locked CSP
        //    and X-Frame-Options: SAMEORIGIN, zero Access-Control-*, zero Set-Cookie.
        for path in [MOUNT_PREFIX.to_owned(), format!("{MOUNT_PREFIX}/")] {
            let r = client
                .get(format!("{base}{path}"))
                .header("Sec-Fetch-Site", "same-origin")
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::OK, "path {path} must not redirect");
            let csp = r
                .headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .unwrap()
                .to_str()
                .unwrap();
            assert!(
                csp.contains(&format!("script-src {addr}{MOUNT_PREFIX}/ 'wasm-unsafe-eval'")),
                "unexpected CSP: {csp}"
            );
            assert!(csp.contains(&format!("connect-src {addr}{MOUNT_PREFIX}/")));
            assert!(csp.contains("frame-ancestors 'self'"));
            assert_eq!(
                r.headers()
                    .get(header::X_FRAME_OPTIONS)
                    .unwrap()
                    .to_str()
                    .unwrap(),
                "SAMEORIGIN"
            );
            assert!(r.headers().get(header::SET_COOKIE).is_none());
            for (k, _) in r.headers() {
                assert!(
                    !k.as_str().starts_with("access-control-"),
                    "unexpected CORS header: {k}"
                );
            }
        }

        // 2. OPTIONS returns 405 with zero Access-Control-* headers.
        let opt = client
            .request(Method::OPTIONS, format!("{base}{MOUNT_PREFIX}/api/projects"))
            .header("Origin", &base)
            .header("Sec-Fetch-Site", "same-origin")
            .send()
            .await
            .unwrap();
        assert_eq!(opt.status(), StatusCode::METHOD_NOT_ALLOWED);
        for (k, _) in opt.headers() {
            assert!(!k.as_str().starts_with("access-control-"));
        }

        // 3. Opaque origin (`Origin: null` from /files/*) & cross-site Sec-Fetch-Site are refused (403).
        let opaque_get = client
            .get(format!("{base}{MOUNT_PREFIX}/api/projects"))
            .header("Origin", "null")
            .header("Sec-Fetch-Site", "cross-site")
            .send()
            .await
            .unwrap();
        assert_eq!(opaque_get.status(), StatusCode::FORBIDDEN);

        let cross_site_get = client
            .get(format!("{base}{MOUNT_PREFIX}/api/projects"))
            .header("Sec-Fetch-Site", "cross-site")
            .send()
            .await
            .unwrap();
        assert_eq!(cross_site_get.status(), StatusCode::FORBIDDEN);

        let same_site_get = client
            .get(format!("{base}{MOUNT_PREFIX}/api/projects"))
            .header("Sec-Fetch-Site", "same-site")
            .send()
            .await
            .unwrap();
        assert_eq!(same_site_get.status(), StatusCode::FORBIDDEN);

        let cross_port_post = client
            .post(format!("{base}{MOUNT_PREFIX}/api/projects"))
            .header("Origin", "http://127.0.0.1:8491")
            .header("Sec-Fetch-Site", "same-origin")
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(cross_port_post.status(), StatusCode::FORBIDDEN);

        let browser_post_missing_origin = client
            .post(format!("{base}{MOUNT_PREFIX}/api/projects"))
            .header("Sec-Fetch-Site", "same-origin")
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(browser_post_missing_origin.status(), StatusCode::FORBIDDEN);

        // 4. Valid same-origin browser GET succeeds (200) even when browser omits Origin on GET.
        let browser_ok = client
            .get(format!("{base}{MOUNT_PREFIX}/api/projects"))
            .header("Sec-Fetch-Site", "same-origin")
            .send()
            .await
            .unwrap();
        assert_eq!(browser_ok.status(), StatusCode::OK);

        // 5. Originless loopback CLI GET succeeds (200) — :8491 parity per Holistic Security policy.
        let cli_ok = client
            .get(format!("{base}{MOUNT_PREFIX}/api/projects"))
            .send()
            .await
            .unwrap();
        assert_eq!(cli_ok.status(), StatusCode::OK);

        // 5b. Non-loopback Host header (e.g. same-machine front proxy in allowed_hosts)
        //     and proxy-forwarded headers (`X-Forwarded-For`, `Forwarded`, `X-Forwarded-Host`)
        //     are strictly refused (403) even over a loopback TCP peer and without browser headers.
        let non_loopback_host = client
            .get(format!("{base}{MOUNT_PREFIX}/api/projects"))
            .header(header::HOST, format!("proxy.example.ts.net:{}", addr.port()))
            .send()
            .await
            .unwrap();
        assert_eq!(non_loopback_host.status(), StatusCode::FORBIDDEN);
        let proxied_loopback = client
            .get(format!("{base}{MOUNT_PREFIX}/api/projects"))
            .header("X-Forwarded-For", "100.64.0.9")
            .send()
            .await
            .unwrap();
        assert_eq!(proxied_loopback.status(), StatusCode::FORBIDDEN);

        // 6. Toggling flag OFF unmounts immediately (releasing .hub.lock so another lock succeeds)
        //    and returns 404.
        {
            let mut flags = state.dev_flags.write().unwrap();
            flags.set_prototype(FLAG, false);
        }
        on_flag_changed(&state);
        let after_off = client
            .get(format!("{base}{MOUNT_PREFIX}/api/projects"))
            .send()
            .await
            .unwrap();
        assert_eq!(after_off.status(), StatusCode::NOT_FOUND);
        let relock = pioneer_hub_server::HubLockGuard::acquire(state.state_dir.join("hub"), None);
        assert!(relock.is_ok(), "unmount on flag OFF must release .hub.lock");
        drop(relock);

        handle.abort();
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn lock_conflict_and_prelock_8491_guard_fail_closed_cleanly() {
        let root = std::env::temp_dir().join(format!(
            "hub-adapter-lock-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let state_dir = root.join("state");
        fs::create_dir_all(&state_dir).unwrap();
        let state = test_state(&state_dir, wire::DevFlags::parse([FLAG]).0);
        // Non-dev release AND sealed release layout (`SHA256SUMS` present, even with
        // `dev_mode = true`, matching Prod/Test `--dev`) both require sibling `<release>/hub-ui/index.html`
        // and NEVER fall back to unsealed dev checkouts.
        let missing_ui_snap = compute_status(&state, true).await;
        assert_eq!(missing_ui_snap.kind, HubStatusKind::Error);
        assert!(
            resolve_hub_ui_dir(&state.hub_mount.page_dir, &state.checkout, false).is_none(),
            "non-dev mode must never fall back to dev checkout when sibling hub-ui is missing"
        );
        let release_root = state.hub_mount.page_dir.parent().unwrap();
        fs::write(release_root.join("SHA256SUMS"), "0000  ./page/index.html\n").unwrap();
        assert!(
            resolve_hub_ui_dir(&state.hub_mount.page_dir, &state.checkout, true).is_none(),
            "sealed release layout with SHA256SUMS must return None even when dev_mode == true"
        );

        // Provision sibling `hub-ui/index.html` matching a sealed release.
        let sibling_hub_ui = state.hub_mount.page_dir.parent().unwrap().join("hub-ui");
        fs::create_dir_all(&sibling_hub_ui).unwrap();
        fs::write(sibling_hub_ui.join("index.html"), "<!doctype html><html></html>").unwrap();

        // Hold an external lock on `<state_dir>/hub`.
        let external_lock =
            pioneer_hub_server::HubLockGuard::acquire(state_dir.join("hub"), None).unwrap();

        let snap = compute_status(&state, true).await;
        assert_eq!(snap.kind, HubStatusKind::InUseElsewhere);
        assert_eq!(snap.message.as_deref(), Some(CONFLICT_MESSAGE));

        // Release external lock -> status transitions cleanly to Ready.
        drop(external_lock);
        let snap2 = compute_status(&state, true).await;
        assert_eq!(snap2.kind, HubStatusKind::Ready);

        // Pre-lock `:8491` standalone transition guard blocks opening default standalone Hub dir
        // when a live standalone server is responding on `:8491`.
        state.hub_mount.unmount();
        state.hub_mount.set_standalone_probe_override(Some(true));
        let default_standalone = home_dir().join(".local/share/pioneer-hub");
        assert!(is_default_standalone_hub_dir(
            &fs::canonicalize(&default_standalone).unwrap_or(default_standalone)
        ));
        assert!(standalone_hub_running(&state).await);
        state.hub_mount.set_standalone_probe_override(None);

        state.hub_mount.unmount();
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn folder_picker_rejects_secret_roots_symlinks_world_writable_and_agent_dirs() {
        let root = std::env::temp_dir().join(format!(
            "hub-adapter-picker-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let state_dir = root.join("state");
        let mail_dir = root.join("mail");
        let valid_dir = root.join("custom-hub");
        let link_dir = root.join("link-hub");
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&mail_dir).unwrap();
        fs::create_dir_all(&valid_dir).unwrap();

        let state = test_state(&state_dir, wire::DevFlags::parse([FLAG]).0);

        // Secret roots & root/home refused.
        assert!(validate_custom_hub_dir(&state, "/").await.is_err());
        let ssh = home_dir().join(".ssh");
        assert!(validate_custom_hub_dir(&state, &ssh.display().to_string()).await.is_err());
        assert!(
            validate_custom_hub_dir(&state, &state_dir.display().to_string())
                .await
                .is_err()
        );

        // Agent mail folder refused (both exact and nested).
        assert!(
            validate_custom_hub_dir(&state, &mail_dir.display().to_string())
                .await
                .is_err()
        );
        assert!(
            validate_custom_hub_dir(&state, &mail_dir.join("sub").display().to_string())
                .await
                .is_err()
        );

        // Standard temp roots (`/tmp/...`) are refused outright by `validate_custom_hub_dir`.
        assert!(
            validate_custom_hub_dir(&state, &valid_dir.display().to_string())
                .await
                .is_err(),
            "folder under /tmp must be refused"
        );

        // Default agent-writable runtime caches (e.g. `~/.cache`) are refused via SessionAccessModel.
        let user_cache = home_dir().join(".cache/pioneer-hub-f4-probe");
        assert!(
            validate_custom_hub_dir(&state, &user_cache.display().to_string())
                .await
                .is_err(),
            "default agent-writable cache dir must be refused"
        );

        // Symlink, group-writable (0o770), world-writable (0o777), and saved runtime write DiskGrant refused.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::os::unix::fs::symlink(&valid_dir, &link_dir).unwrap();
            assert!(
                validate_custom_hub_dir_with(&state, &link_dir.display().to_string(), &[])
                    .await
                    .is_err()
            );

            // Group-writable directory refused (`mode & 0o022 != 0`).
            let gw = root.join("group-writable");
            fs::create_dir_all(&gw).unwrap();
            fs::set_permissions(&gw, fs::Permissions::from_mode(0o770)).unwrap();
            assert!(
                validate_custom_hub_dir_with(&state, &gw.display().to_string(), &[])
                    .await
                    .is_err(),
                "group-writable dir must be refused"
            );

            // World-writable directory refused.
            let ww = root.join("world-writable");
            fs::create_dir_all(&ww).unwrap();
            fs::set_permissions(&ww, fs::Permissions::from_mode(0o777)).unwrap();
            assert!(
                validate_custom_hub_dir_with(&state, &ww.display().to_string(), &[])
                    .await
                    .is_err()
            );
            fs::set_permissions(&ww, fs::Permissions::from_mode(0o700)).unwrap();

            // Clean dedicated folder owned by user passes when outside temp roots & agent grants.
            fs::set_permissions(&valid_dir, fs::Permissions::from_mode(0o700)).unwrap();
            let ok =
                validate_custom_hub_dir_with(&state, &valid_dir.display().to_string(), &[]).await;
            assert!(ok.is_ok(), "valid dir rejected: {ok:?}");

            // Once a runtime write DiskGrant covers `valid_dir`, it is immediately refused!
            {
                let mut perms = state.perms.lock().unwrap();
                let _ = perms.apply(&wire::perms::PermissionsOp::AddDiskGrant {
                    path: valid_dir.display().to_string(),
                    access: wire::perms::DiskAccess::READ_WRITE,
                    scope: wire::perms::GrantScope::Global,
                });
            }
            assert!(
                validate_custom_hub_dir_with(&state, &valid_dir.display().to_string(), &[])
                    .await
                    .is_err(),
                "folder covered by runtime write DiskGrant must be refused"
            );
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn embedded_hub_first_open_starts_empty_with_zero_projects() {
        let root = std::env::temp_dir().join(format!(
            "pioneer-hub-empty-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let _ = fs::remove_dir_all(&root);
        let (addr, _state, handle) = spawn_hub_test_server(&root, &[FLAG]).await;
        let client = reqwest::Client::new();
        let resp = client
            .get(format!("http://{addr}{MOUNT_PREFIX}/api/projects"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let text = resp.text().await.unwrap();
        let body: Value = serde_json::from_str(&text).unwrap();
        let projects = body["data"]
            .as_array()
            .or_else(|| body["projects"].as_array())
            .unwrap();
        assert!(
            projects.is_empty(),
            "first open of embedded Hub must have 0 projects, got: {body}"
        );

        // Privacy Mode fails closed on embedded Hub routes (including /api/live) so Private
        // Project mailbox names and open counts cannot leak while Privacy Mode is active.
        {
            let mut w = _state.workspace.lock().unwrap();
            w.store.set_safe_share("win-privacy", true, 1);
        }
        _state.set_test_open_window("win-privacy", true);
        let priv_resp = client
            .get(format!("http://{addr}{MOUNT_PREFIX}/api/live"))
            .send()
            .await
            .unwrap();
        assert_eq!(priv_resp.status(), StatusCode::NOT_FOUND);
        let priv_status = dispatch(
            &_state,
            &FeatureRpcRequest {
                flag: FLAG.to_owned(),
                method: "status".to_owned(),
                params: Value::Null,
            },
        )
        .await
        .unwrap();
        assert_eq!(priv_status.result["kind"], "off");
        assert_eq!(priv_status.result["data_dir_display"], "");
        assert_eq!(priv_status.result["projects_count"], 0);
        _state.set_test_open_window("win-privacy", false);

        // Service probe root resolves <root>/<env>/state -> <root>.
        assert_eq!(
            resolve_pioneer_chat_root(Path::new("/data/pioneer-chat/prod/state")),
            PathBuf::from("/data/pioneer-chat")
        );
        assert_eq!(
            resolve_pioneer_chat_root(Path::new("/tmp/scratch-state")),
            PathBuf::from("/tmp")
        );

        handle.abort();
        let _ = fs::remove_dir_all(&root);
    }
}
