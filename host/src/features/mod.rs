//! Host-side feature slot dispatcher (`feature-slots` adapter).
//!
//! Enforces fail-closed feature flag gating (`HostState::require_flag` -> JSON-RPC `-32004` /
//! HTTP `404`), serializes all `state/features/<flag>.json` read/modify/write cycles under a
//! dedicated mutex with atomic temp-file + `fs::rename` persistence, constructs narrow read-only
//! [`feature_slots::HostDoors`] snapshots, and routes isolated prototype handlers cleanly.

pub mod hierarchy_adapter;
pub mod hub_adapter;
pub mod roll_adapter;
pub mod roll_draft;
pub mod roll_harness;
pub mod roster_proposal_adapter;
pub mod roundtable_adapter;
pub mod teams_adapter;
pub mod teams_comms;
pub(crate) mod unified_identity;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use agent_client_protocol_schema::v1::Error as AcpError;
use axum::{
    extract::{Path as UrlPath, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use feature_slots::{
    FeatureError, FeatureHandler, FeatureIntent, FeatureRpcRequest, FeatureRpcResponse,
    FeatureSnapshot, HostDoors, SessionRef,
};
use serde_json::{Value, json};

use crate::server::{HostState, PeerLoopback};

/// Maximum size of a single persisted feature data key/value store on disk (2 MiB so 50+ agents
/// with rich standing rules and pedigrees fit comfortably while still bounded).
const MAX_FEATURE_STORE_BYTES: usize = 2 * 1024 * 1024;

/// Dedicated host mutex serializing all `state/features/<flag>.json` read/modify/write cycles.
///
/// Lock-order invariant: always acquire `HostState.mail` BEFORE `FEATURE_STORE_LOCK` (and
/// `ROLLING_AGENTS` strictly innermost); never acquire `HostState.mail` while holding
/// `FEATURE_STORE_LOCK`.
static FEATURE_STORE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn feature_store_lock() -> &'static Mutex<()> {
    FEATURE_STORE_LOCK.get_or_init(|| Mutex::new(()))
}

/// Narrow read-only door implementation handed to feature handlers.
struct ScopedHostDoors {
    snapshot: FeatureSnapshot,
    state_dir: PathBuf,
    allowed_flag: String,
}

impl ScopedHostDoors {
    fn store_path(&self, flag: &str) -> Result<PathBuf, FeatureError> {
        if flag != self.allowed_flag || !valid_slug(flag) {
            return Err(FeatureError::Denied {
                message: format!("feature '{}' cannot access data for '{flag}'", self.allowed_flag),
            });
        }
        Ok(feature_store_path(&self.state_dir, flag))
    }
}

impl HostDoors for ScopedHostDoors {
    fn snapshot(&self) -> FeatureSnapshot {
        self.snapshot.clone()
    }

    fn read_feature_data(&self, flag: &str, key: &str) -> Result<Option<Value>, FeatureError> {
        if !valid_data_key(key) {
            return Err(FeatureError::InvalidInput {
                message: format!("invalid feature data key '{key}'"),
            });
        }
        let path = self.store_path(flag)?;
        let _guard = feature_store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let map = match load_feature_map_unlocked(&path) {
            Ok(m) => m,
            Err(e) if handler_for(flag).is_some_and(|h| h.manifest().corrupt_store_fallback) => {
                eprintln!("features: {flag} settings unreadable ({e}); falling back to defaults");
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        Ok(map.get(key).cloned())
    }
}

static SLOT_DIAGNOSTICS: feat_slot_diagnostics::SlotDiagnosticsFeature =
    feat_slot_diagnostics::SlotDiagnosticsFeature;
static ROLL_FEATURE: feat_roll::RollFeature = feat_roll::RollFeature;
static HUB_FEATURE: feat_hub::HubFeature = feat_hub::HubFeature;

fn handler_for(flag: &str) -> Option<&'static dyn FeatureHandler> {
    match flag {
        wire::devflags::PROTOTYPE_SLOT_DIAGNOSTICS => Some(&SLOT_DIAGNOSTICS),
        wire::devflags::ROLL_AGENT_PREVIEW => Some(&ROLL_FEATURE),
        wire::devflags::WORKSPACE_ZOOM => Some(feat_zoom::handler()),
        wire::devflags::ROUND_TABLE_2D => Some(feat_roundtable::handler()),
        wire::devflags::PIONEER_HUB_PREVIEW => Some(&HUB_FEATURE),
        _ => None,
    }
}

/// Feature-owned HTTP sub-routes merged into the Gateway router.
pub(crate) fn feature_routes() -> axum::Router<Arc<HostState>> {
    roundtable_adapter::routes().merge(hub_adapter::routes())
}

/// Notify feature adapters whenever live prototype flags change.
pub(crate) fn on_prototype_flags_changed(state: &HostState, keys: &[String]) {
    if keys
        .iter()
        .any(|k| k == "prototype.round-table-2d")
    {
        roundtable_adapter::on_settings_or_flag_changed();
    }
    if keys
        .iter()
        .any(|k| k == "prototype.pioneer-hub-preview")
    {
        hub_adapter::on_flag_changed(state);
    }
}

/// Build an immutable, read-only [`FeatureSnapshot`] for feature handlers.
async fn build_snapshot(state: &HostState) -> FeatureSnapshot {
    let sessions: Vec<SessionRef> = state
        .sessions
        .read()
        .await
        .iter()
        .filter(|e| e.archived_at.is_none())
        .map(|e| SessionRef {
            session_id: e.session_id.0.to_string(),
            folder: e.folder.path.clone(),
            agent: e.agent.0.clone(),
            active: e.state != wire::SessionState::Idle,
        })
        .collect();
    let settings_rev = state.settings.lock().unwrap().rev();
    FeatureSnapshot {
        active_session: sessions.first().map(|s| s.session_id.clone()),
        active_folder: sessions.first().map(|s| s.folder.clone()),
        sessions,
        settings_rev,
    }
}

/// Execute one feature RPC call with fail-closed flag gating and isolated intent application.
pub async fn dispatch_call(
    state: &Arc<HostState>,
    req: &FeatureRpcRequest,
) -> Result<FeatureRpcResponse, FeatureError> {
    // 1. Fail closed before touching any handler or snapshot when the flag is OFF.
    state.require_flag(&req.flag)?;

    // 2. Host-coordinated prototype adapters (strictly gated by require_flag above).
    if req.flag == wire::devflags::ROLL_AGENT_PREVIEW {
        return roll_adapter::dispatch(state, req).await;
    }
    if req.flag == wire::devflags::AGENT_TEAMS_PREVIEW {
        return teams_adapter::dispatch(state, req).await;
    }
    if req.flag == wire::devflags::PIONEER_HUB_PREVIEW {
        return hub_adapter::dispatch(state, req).await;
    }

    let handler = handler_for(&req.flag).ok_or_else(|| FeatureError::UnknownFeature {
        flag: req.flag.clone(),
    })?;
    let snapshot = build_snapshot(state).await;
    let doors = ScopedHostDoors {
        snapshot,
        state_dir: state.state_dir.clone(),
        allowed_flag: req.flag.clone(),
    };
    let resp = handler.handle_rpc(&doors, req)?;
    apply_intents(&state.state_dir, &req.flag, &resp.intents)?;
    if req.flag == wire::devflags::ROUND_TABLE_2D && req.method == "settings" && !req.params.is_null() {
        roundtable_adapter::on_settings_or_flag_changed();
    }
    Ok(resp)
}

/// WebSocket `host/feature_rpc` entry point returning JSON-RPC `Result<Value, AcpError>`.
/// Disabled flags return JSON-RPC error code `-32004` (`FEATURE_DISABLED`).
pub async fn dispatch_rpc(state: &Arc<HostState>, call: &wire::FeatureRpcCall) -> Result<Value, AcpError> {
    let req = FeatureRpcRequest {
        flag: call.flag.clone(),
        method: call.method.clone(),
        params: call.params.clone(),
    };
    match dispatch_call(state, &req).await {
        Ok(resp) => Ok(serde_json::to_value(resp).unwrap_or(Value::Null)),
        Err(err) => Err(AcpError::new(err.json_rpc_code(), err.to_string())),
    }
}

/// HTTP `GET /api/features/{flag}/{method}` entry point (fail-closed `404` when OFF).
pub(crate) async fn http_feature_get(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: Uri,
    headers: HeaderMap,
    UrlPath((flag, method)): UrlPath<(String, String)>,
) -> Response {
    http_feature_inner(state, peer_loopback, uri, headers, flag, method, Value::Null).await
}

/// HTTP `POST /api/features/{flag}/{method}` entry point (fail-closed `404` when OFF).
pub(crate) async fn http_feature_post(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: Uri,
    headers: HeaderMap,
    UrlPath((flag, method)): UrlPath<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    http_feature_with_body(state, peer_loopback, uri, headers, flag, method, body).await
}

/// HTTP `PUT /api/features/{flag}/{method}` entry point (used by `PUT /api/features/{flag}/settings`).
pub(crate) async fn http_feature_put(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: Uri,
    headers: HeaderMap,
    UrlPath((flag, method)): UrlPath<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    http_feature_with_body(state, peer_loopback, uri, headers, flag, method, body).await
}

async fn http_feature_with_body(
    state: Arc<HostState>,
    peer_loopback: bool,
    uri: Uri,
    headers: HeaderMap,
    flag: String,
    method: String,
    body: axum::body::Bytes,
) -> Response {
    let params = if body.is_empty() {
        Value::Null
    } else {
        match serde_json::from_slice::<Value>(&body) {
            Ok(v) => v,
            Err(_) => {
                return feature_json(
                    StatusCode::BAD_REQUEST,
                    json!({ "error": "invalid_input", "message": "request body must be valid JSON" }),
                );
            }
        }
    };
    http_feature_inner(state, peer_loopback, uri, headers, flag, method, params).await
}

async fn http_feature_inner(
    state: Arc<HostState>,
    peer_loopback: bool,
    uri: Uri,
    headers: HeaderMap,
    flag: String,
    method: String,
    params: Value,
) -> Response {
    if let Err((code, kind, message)) = state.guard.check_settings_auth_for_peer(&uri, &headers, peer_loopback) {
        return feature_json(code, json!({ "error": kind, "message": message }));
    }
    let req = FeatureRpcRequest { flag, method, params };
    match dispatch_call(&state, &req).await {
        Ok(resp) => feature_json(StatusCode::OK, serde_json::to_value(resp).unwrap_or(Value::Null)),
        Err(err) => {
            let status = StatusCode::from_u16(err.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            let code = match &err {
                FeatureError::Conflict { code, .. } | FeatureError::RateLimited { code, .. } => code.clone(),
                FeatureError::Structured { code, .. } => Some(code.clone()),
                _ => None,
            };
            let mut payload = json!({ "error": err, "message": err.to_string() });
            if let Some(c) = code {
                payload["code"] = json!(c);
            }
            if let FeatureError::Structured { detail_json: Some(raw), code, .. } = &err {
                if let Ok(detail_val) = serde_json::from_str::<Value>(raw) {
                    if code == "SUMMARIZER_CHANGED" {
                        payload["summarizer_status"] = detail_val.clone();
                    }
                    payload["detail"] = detail_val;
                }
            }
            feature_json(status, payload)
        }
    }
}

fn feature_json(status: StatusCode, body: Value) -> Response {
    let mut r = (status, axum::Json(body)).into_response();
    r.headers_mut().insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
    r
}

fn apply_intents(state_dir: &Path, flag: &str, intents: &[FeatureIntent]) -> Result<(), FeatureError> {
    if !intents.iter().any(|i| {
        matches!(
            i,
            FeatureIntent::SetFeatureData { .. } | FeatureIntent::ClearFeatureData { .. }
        )
    }) {
        return Ok(());
    }
    let store_path = feature_store_path(state_dir, flag);
    let _guard = feature_store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut map = match load_feature_map_unlocked(&store_path) {
        Ok(m) => m,
        Err(_) if handler_for(flag).is_some_and(|h| h.manifest().corrupt_store_fallback) => {
            BTreeMap::new()
        }
        Err(e) => return Err(e),
    };
    let mut dirty = false;
    for intent in intents {
        match intent {
            FeatureIntent::Notify { .. } | FeatureIntent::EmitEvent { .. } => {}
            FeatureIntent::SetFeatureData { key, value } => {
                if !valid_data_key(key) {
                    return Err(FeatureError::InvalidInput {
                        message: format!("invalid feature data key '{key}'"),
                    });
                }
                map.insert(key.clone(), value.clone());
                dirty = true;
            }
            FeatureIntent::ClearFeatureData { key } => {
                if !valid_data_key(key) {
                    return Err(FeatureError::InvalidInput {
                        message: format!("invalid feature data key '{key}'"),
                    });
                }
                if map.remove(key).is_some() {
                    dirty = true;
                }
            }
        }
    }
    if dirty {
        write_feature_map_atomic_unlocked(&store_path, &map)?;
    }
    Ok(())
}

pub(crate) fn feature_store_path(state_dir: &Path, flag: &str) -> PathBuf {
    state_dir.join("features").join(format!("{flag}.json"))
}

/// Preserve an unreadable or schema-corrupt feature store file aside as `<flag>.json.bad-<sha8>`
/// (deduplicated by content hash so repeated reads never spam backup files).
pub(crate) fn preserve_corrupt_feature_store_unlocked(path: &Path) {
    use sha2::{Digest, Sha256};
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let digest = Sha256::digest(&bytes);
    let hex8: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
    let backup = path.with_extension(format!("json.bad-{hex8}"));
    if !backup.exists() {
        let _ = std::fs::write(&backup, &bytes);
    }
}

pub(crate) fn load_feature_map_unlocked(path: &Path) -> Result<BTreeMap<String, Value>, FeatureError> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => {
            return Err(FeatureError::Internal {
                message: format!("read feature data: {e}"),
            });
        }
    };
    serde_json::from_str(&raw).map_err(|e| {
        preserve_corrupt_feature_store_unlocked(path);
        FeatureError::Internal {
            message: format!("parse feature data (preserved copy aside): {e}"),
        }
    })
}

/// Atomically persist `map` to `path` via temp-file + `sync_all` (`fsync`) + `std::fs::rename`
/// (caller MUST hold [`feature_store_lock`]).
pub(crate) fn write_feature_map_atomic_unlocked(
    path: &Path,
    map: &BTreeMap<String, Value>,
) -> Result<(), FeatureError> {
    use std::io::Write as _;
    let encoded = serde_json::to_string_pretty(map).map_err(|e| FeatureError::Internal {
        message: format!("serialize feature data: {e}"),
    })?;
    if encoded.len() > MAX_FEATURE_STORE_BYTES {
        return Err(FeatureError::InvalidInput {
            message: format!("feature data exceeds {MAX_FEATURE_STORE_BYTES} byte limit"),
        });
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp.{}.{seq}", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(encoded.as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(FeatureError::Internal {
            message: format!("write feature data tmp: {e}"),
        });
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        FeatureError::Internal {
            message: format!("rename feature data tmp: {e}"),
        }
    })
}

/// Read-modify-write a single feature store key under [`feature_store_lock`] with atomic rename.
pub(crate) fn update_feature_key_atomic<T, R>(
    state_dir: &Path,
    flag: &str,
    key: &str,
    f: impl FnOnce(Option<Value>) -> Result<(Option<Value>, R), FeatureError>,
) -> Result<R, FeatureError>
where
    T: Sized,
{
    let path = feature_store_path(state_dir, flag);
    let _guard = feature_store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut map = load_feature_map_unlocked(&path)?;
    let prev = map.get(key).cloned();
    let (next, out) = f(prev)?;
    if let Some(val) = next {
        map.insert(key.to_owned(), val);
        write_feature_map_atomic_unlocked(&path, &map)?;
    }
    Ok(out)
}

fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_data_key(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !s.contains("..")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::registry::AgentRegistry;
    use crate::server::{HostConfig, HostState, router};
    use std::net::SocketAddr;

    pub(crate) fn test_state(state_dir: &Path, dev_flags: wire::DevFlags) -> Arc<HostState> {
        let base = state_dir.parent().unwrap().to_path_buf();
        let cfg = HostConfig {
            addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir: base.join("page"),
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir: state_dir.to_path_buf(),
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: true,
                why_not: None,
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags,
        };
        HostState::new(&cfg)
    }

    async fn spawn_test_server(
        state_dir: &Path,
        dev_flags: wire::DevFlags,
    ) -> (SocketAddr, Arc<HostState>, tokio::task::JoinHandle<()>) {
        let page_dir = state_dir.parent().unwrap().join("page");
        let _ = std::fs::create_dir_all(&page_dir);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = state_dir.parent().unwrap().to_path_buf();
        let cfg = HostConfig {
            addr,
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir: page_dir.clone(),
            registry: AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir: state_dir.to_path_buf(),
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: Some("test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags,
        };
        let state = HostState::new(&cfg);
        let app = router(state.clone(), page_dir);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
        });
        (addr, state, handle)
    }

    #[tokio::test]
    async fn require_flag_fails_closed_and_live_rwlock_toggles_propagate_without_restart() {
        let root = std::env::temp_dir().join(format!("proto-slot-live-{}-{}", std::process::id(), crate::now_ms()));
        let state_dir = root.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();

        let state = test_state(&state_dir, wire::DevFlags::default_on_with(&[]));
        let flag = wire::devflags::WORKSPACE_ZOOM;

        // Clean boot: prototype flag is OFF and fails closed with -32004 / 404.
        assert!(!state.flag_on(flag));
        let err = state.require_flag(flag).unwrap_err();
        assert_eq!(err.json_rpc_code(), -32004);
        assert_eq!(err.http_status(), 404);

        let rpc_call = wire::FeatureRpcCall {
            flag: flag.into(),
            method: "settings".into(),
            params: Value::Null,
        };
        let rpc_err = dispatch_rpc(&state, &rpc_call).await.unwrap_err();
        assert_eq!(i32::from(rpc_err.code), -32004);

        // Subscribe to host broadcasts before toggling ON via settings.
        let mut rx = state.to_page.subscribe();
        let key = format!("prototype.{flag}");
        {
            let mut s = state.settings.lock().unwrap();
            s.write(&[(key.clone(), Some(Value::Bool(true)))], "editor", None, crate::settings::Writer::Editor)
                .unwrap();
        }
        state.settings_changed(std::slice::from_ref(&key)).await;

        // Live RwLock flipped immediately without restart and broadcast updated host/registry.
        assert!(state.flag_on(flag));
        assert!(state.require_flag(flag).is_ok());
        let ok = dispatch_rpc(&state, &rpc_call).await.unwrap();
        assert_eq!(ok["result"]["flag"], flag);
        assert_eq!(ok["result"]["values"]["default_behavior"], "auto_fit");

        let mut saw_registry_on = false;
        while let Ok(msg) = rx.try_recv() {
            if let wire::HostToPage::Registry(reg) = msg {
                assert!(reg.prototype_catalog.iter().any(|p| p.name == flag));
                if reg.dev_flags.on(flag) {
                    saw_registry_on = true;
                }
            }
        }
        assert!(saw_registry_on, "toggling a prototype must broadcast updated host/registry immediately");

        // Restarting with explicit PIONEER_CHAT_DEV_FLAGS="" STILL overlays persisted prototype.* from settings.json.
        let restarted = test_state(&state_dir, wire::DevFlags::none());
        assert!(restarted.flag_on(flag), "persisted prototype.* must survive restart even when startup dev_flags is empty");

        // Toggling OFF returns to fail-closed -32004 immediately and persists OFF across restart.
        {
            let mut s = restarted.settings.lock().unwrap();
            s.write(&[(key.clone(), Some(Value::Bool(false)))], "editor", None, crate::settings::Writer::Editor)
                .unwrap();
        }
        restarted.settings_changed(std::slice::from_ref(&key)).await;
        assert!(!restarted.flag_on(flag));
        assert_eq!(i32::from(dispatch_rpc(&restarted, &rpc_call).await.unwrap_err().code), -32004);

        let restarted_off = test_state(&state_dir, wire::DevFlags::default_on_with(&[]));
        assert!(!restarted_off.flag_on(flag));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn prototype_settings_reject_graduated_unknown_and_cross_origin_http_writes() {
        let root = std::env::temp_dir().join(format!("proto-slot-http-{}-{}", std::process::id(), crate::now_ms()));
        let state_dir = root.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();

        let (addr, state, handle) = spawn_test_server(&state_dir, wire::DevFlags::default_on_with(&[])).await;
        let flag = wire::devflags::WORKSPACE_ZOOM;
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();
        let secret = state.guard.secret.clone();

        // 1. Cross-origin / cross-site HTTP toggle writes are refused (403).
        let evil = client
            .put(format!("{base}/settings/prototype.{flag}"))
            .header("Origin", "https://evil.example")
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({ "value": true, "base_rev": 0 }).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(evil.status(), StatusCode::FORBIDDEN);

        let cross_site = client
            .put(format!("{base}/settings/prototype.{flag}"))
            .header("Origin", &base)
            .header("Sec-Fetch-Site", "cross-site")
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({ "value": true, "base_rev": 0 }).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(cross_site.status(), StatusCode::FORBIDDEN);

        // 2. Unauthenticated non-origin write (no Bearer settings-key) is refused (401).
        let unauth = client
            .put(format!("{base}/settings/prototype.{flag}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({ "value": true, "base_rev": 0 }).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // 3. Graduated flags and unknown names are strictly rejected under `prototype.*` (404).
        for bad in [
            wire::devflags::TOPBAR_TWO_STRIP,
            wire::devflags::ROLL_AGENT_PREVIEW,
            wire::devflags::MEMORY_BACKUP_UI,
            wire::devflags::PROJECT_FIRST_WORKSPACES,
            "nonexistent-proto",
        ] {
            let r = client
                .put(format!("{base}/settings/prototype.{bad}"))
                .header("Origin", &base)
                .header("Sec-Fetch-Site", "same-origin")
                .header(header::CONTENT_TYPE, "application/json")
                .body(json!({ "value": true, "base_rev": 0 }).to_string())
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::NOT_FOUND, "prototype.{bad} must be refused");
        }

        // 4. Prototype HTTP settings route fails closed (404) while OFF.
        let off = client
            .get(format!("{base}/api/features/{flag}/settings"))
            .header("Authorization", format!("Bearer {secret}"))
            .send()
            .await
            .unwrap();
        assert_eq!(off.status(), StatusCode::NOT_FOUND);

        // 5. Valid same-origin toggle ON enables HTTP settings GET + PUT immediately (200).
        let on = client
            .put(format!("{base}/settings/prototype.{flag}"))
            .header("Origin", &base)
            .header("Sec-Fetch-Site", "same-origin")
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({ "value": true, "base_rev": 0 }).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(on.status(), StatusCode::OK);
        let on_body: Value = serde_json::from_str(&on.text().await.unwrap()).unwrap();
        let rev = on_body["rev"].as_u64().unwrap();

        let live = client
            .get(format!("{base}/api/features/{flag}/settings"))
            .header("Origin", &base)
            .header("Sec-Fetch-Site", "same-origin")
            .send()
            .await
            .unwrap();
        assert_eq!(live.status(), StatusCode::OK);
        let body: Value = serde_json::from_str(&live.text().await.unwrap()).unwrap();
        assert_eq!(body["result"]["flag"], flag);
        assert_eq!(body["result"]["values"]["default_behavior"], "auto_fit");

        let put_s = client
            .put(format!("{base}/api/features/{flag}/settings"))
            .header("Origin", &base)
            .header("Sec-Fetch-Site", "same-origin")
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({ "default_behavior": "manual_only", "default_text_zoom_pct": 125 }).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(put_s.status(), StatusCode::OK);
        let put_body: Value = serde_json::from_str(&put_s.text().await.unwrap()).unwrap();
        assert_eq!(put_body["result"]["values"]["default_behavior"], "manual_only");
        assert_eq!(put_body["result"]["values"]["default_text_zoom_pct"], 125);

        // 6. Toggle OFF fails closed (404) again immediately.
        let back_off = client
            .put(format!("{base}/settings/prototype.{flag}"))
            .header("Origin", &base)
            .header("Sec-Fetch-Site", "same-origin")
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({ "value": false, "base_rev": rev }).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(back_off.status(), StatusCode::OK);

        let closed = client
            .get(format!("{base}/api/features/{flag}/settings"))
            .header("Authorization", format!("Bearer {secret}"))
            .send()
            .await
            .unwrap();
        assert_eq!(closed.status(), StatusCode::NOT_FOUND);

        handle.abort();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn atomic_feature_store_writes_serialize_concurrent_updates_cleanly() {
        let root = std::env::temp_dir().join(format!("proto-atomic-{}-{}", std::process::id(), crate::now_ms()));
        let state_dir = root.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();

        let handles: Vec<_> = (0..8)
            .map(|i| {
                let sd = state_dir.clone();
                std::thread::spawn(move || {
                    for j in 0..10 {
                        let key = format!("k_{i}_{j}");
                        apply_intents(
                            &sd,
                            "roll-agent-preview",
                            &[FeatureIntent::SetFeatureData { key, value: json!(i * 100 + j) }],
                        )
                        .unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let path = feature_store_path(&state_dir, "roll-agent-preview");
        let _g = feature_store_lock().lock().unwrap();
        let map = load_feature_map_unlocked(&path).unwrap();
        assert_eq!(map.len(), 80, "all 80 concurrent key writes must survive without clobbering");
        // No leftover .tmp files in state/features/
        let leftovers: Vec<_> = std::fs::read_dir(state_dir.join("features"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prototype_catalog_and_zoom_manifest_agree_field_for_field_and_conflicts_exist() {
        let catalog = wire::devflags::prototype_catalog();
        let names: std::collections::HashSet<&str> =
            catalog.iter().map(|p| p.name.as_str()).collect();
        for p in &catalog {
            for conflict in &p.conflicts_with {
                assert!(
                    names.contains(conflict.as_str()),
                    "prototype '{}' names non-existent conflict '{}'",
                    p.name,
                    conflict
                );
            }
        }
        let z_cat = catalog
            .iter()
            .find(|p| p.name == wire::devflags::WORKSPACE_ZOOM)
            .expect("workspace-zoom must be in prototype_catalog");
        let z_man = &feat_zoom::ZOOM_MANIFEST;
        assert_eq!(z_cat.name, z_man.flag);
        assert_eq!(z_cat.label, z_man.label);
        assert_eq!(z_cat.summary, z_man.summary);
        assert_eq!(z_cat.owner_story, z_man.owner_story);
        assert_eq!(z_man.tier, feature_slots::FeatureTier::Prototype);
        assert!(z_cat.conflicts_with.is_empty() && z_man.conflicts_with.is_empty());
        assert_eq!(z_cat.surface.len(), z_man.surfaces.len());
        assert_eq!(z_man.settings.len(), 3);
        let z_keys: Vec<&str> = z_man.settings.iter().map(|s| s.key).collect();
        assert_eq!(
            z_keys,
            vec!["default_behavior", "mode_100pct", "default_text_zoom_pct"]
        );
        assert!(handler_for(wire::devflags::WORKSPACE_ZOOM).is_some());

        let rt_cat = catalog
            .iter()
            .find(|p| p.name == wire::devflags::ROUND_TABLE_2D)
            .expect("round-table-2d must be in prototype_catalog");
        let rt_man = &feat_roundtable::ROUND_TABLE_MANIFEST;
        assert_eq!(rt_cat.name, rt_man.flag);
        assert_eq!(rt_cat.label, rt_man.label);
        assert_eq!(rt_cat.summary, rt_man.summary);
        assert_eq!(rt_cat.owner_story, rt_man.owner_story);
        assert_eq!(rt_man.tier, feature_slots::FeatureTier::Prototype);
        assert!(rt_cat.conflicts_with.is_empty() && rt_man.conflicts_with.is_empty());
        assert_eq!(rt_cat.surface.len(), rt_man.surfaces.len());
        assert_eq!(rt_man.settings.len(), 3);
        assert!(handler_for(wire::devflags::ROUND_TABLE_2D).is_some());
    }

    #[tokio::test]
    async fn workspace_zoom_settings_rpc_404_off_400_bad_and_corrupt_disk_fallback() {
        let root = std::env::temp_dir().join(format!(
            "proto-zoom-rpc-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let state_dir = root.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();

        let state = test_state(&state_dir, wire::DevFlags::default_on_with(&[]));
        let req_get = FeatureRpcRequest {
            flag: wire::devflags::WORKSPACE_ZOOM.into(),
            method: "settings".into(),
            params: Value::Null,
        };
        // Flag OFF -> fail-closed 404 FEATURE_DISABLED.
        let off_err = dispatch_call(&state, &req_get).await.unwrap_err();
        assert_eq!(off_err.http_status(), 404);
        assert_eq!(off_err.json_rpc_code(), feature_slots::FEATURE_DISABLED_CODE);

        // Turn Flag ON -> GET returns defaults (3 settings, no retired keys).
        state
            .dev_flags
            .write()
            .unwrap()
            .set_prototype(wire::devflags::WORKSPACE_ZOOM, true);
        let got = dispatch_call(&state, &req_get).await.unwrap();
        assert_eq!(got.result["values"]["default_behavior"], "auto_fit");
        assert_eq!(got.result["values"]["mode_100pct"], "single_pane");
        assert_eq!(got.result["values"]["default_text_zoom_pct"], 100);
        assert!(got.result["values"].get("show_hover_callout").is_none());
        assert!(got.result["values"].get("min_zoom_floor_pct").is_none());

        // Bad PUTs -> 400 (unknown key, retired show_hover_callout / min_zoom_floor_pct, invalid values).
        for bad in [
            json!({ "unknown_field": 1 }),
            json!({ "show_hover_callout": true }),
            json!({ "min_zoom_floor_pct": 40 }),
            json!({ "min_zoom_floor_pct": 50 }),
            json!({ "default_text_zoom_pct": 80 }),
            json!({ "default_text_zoom_pct": "125" }),
            json!({ "default_behavior": "invalid" }),
            json!({ "mode_100pct": "invalid" }),
        ] {
            let err = dispatch_call(
                &state,
                &FeatureRpcRequest {
                    flag: wire::devflags::WORKSPACE_ZOOM.into(),
                    method: "settings".into(),
                    params: bad,
                },
            )
            .await
            .unwrap_err();
            assert_eq!(err.http_status(), 400);
        }

        // Valid PUT persists atomically.
        let put = dispatch_call(
            &state,
            &FeatureRpcRequest {
                flag: wire::devflags::WORKSPACE_ZOOM.into(),
                method: "settings".into(),
                params: json!({
                    "default_behavior": "manual_only",
                    "default_text_zoom_pct": 125,
                }),
            },
        )
        .await
        .unwrap();
        assert_eq!(put.result["values"]["default_text_zoom_pct"], 125);

        let re_get = dispatch_call(&state, &req_get).await.unwrap();
        assert_eq!(re_get.result["values"]["default_behavior"], "manual_only");
        assert_eq!(re_get.result["values"]["default_text_zoom_pct"], 125);
        assert!(re_get.result["values"].get("show_hover_callout").is_none());
        assert!(re_get.result["values"].get("min_zoom_floor_pct").is_none());

        // Legacy disk JSON containing retired `show_hover_callout` & `min_zoom_floor_pct` migrates cleanly.
        let path = feature_store_path(&state_dir, wire::devflags::WORKSPACE_ZOOM);
        std::fs::write(
            &path,
            r#"{"settings":{"default_behavior":"manual_only","min_zoom_floor_pct":60,"show_hover_callout":false,"mode_100pct":"all_panes_scrollbars"}}"#,
        )
        .unwrap();
        let migrated = dispatch_call(&state, &req_get).await.unwrap();
        assert_eq!(migrated.result["values"]["default_behavior"], "manual_only");
        assert_eq!(migrated.result["values"]["mode_100pct"], "all_panes_scrollbars");
        assert_eq!(migrated.result["values"]["default_text_zoom_pct"], 100);
        assert_eq!(migrated.result["corrupt_fallback"], false);

        // Corrupt JSON on disk falls back cleanly to defaults.
        std::fs::write(&path, "{ corrupt json").unwrap();
        let fallback = dispatch_call(&state, &req_get).await.unwrap();
        assert_eq!(fallback.result["values"]["default_behavior"], "auto_fit");
        assert_eq!(fallback.result["values"]["mode_100pct"], "single_pane");
        assert_eq!(fallback.result["values"]["default_text_zoom_pct"], 100);

        let _ = std::fs::remove_dir_all(&root);
    }
}
