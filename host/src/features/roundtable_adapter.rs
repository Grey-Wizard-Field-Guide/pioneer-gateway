//! Fail-closed loopback proxy adapter for the `round-table-2d` prototype feature.
//!
//! Exposes strictly `POST`-only verb-separated endpoints under `/api/features/round-table-2d/service/`
//! gated by loopback peer identity, same-origin/settings-key auth, live prototype flag, `application/json`
//! content-type, reserved-port rejection, decode-once path/query allowlist, schema-validated write
//! payloads, `Server: spike-service*` target identity verification, bounded timeouts/payloads, and
//! bounded cancellable SSE streaming.

use std::{
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::post,
};
use feat_roundtable::proxy_policy::{
    ProxyMethod, ProxyPolicyError, is_recognised_server_header, validate_proxy_request,
    validate_service_port,
};
use serde_json::json;
use tokio::sync::{Semaphore, mpsc, watch};

use crate::server::{HostState, PeerLoopback};

const MAX_INCOMING_BODY_BYTES: usize = 1024 * 1024; // 1 MiB
const MAX_UPSTREAM_JSON_BYTES: usize = 10 * 1024 * 1024; // 10 MiB
const MAX_SSE_EVENT_BYTES: usize = 1024 * 1024; // 1 MiB per SSE frame
const MAX_CONCURRENT_SSE: usize = 4;
const JSON_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(5);
const PREFLIGHT_CACHE_TTL: Duration = Duration::from_secs(30);
const SSE_IDLE_TIMEOUT: Duration = Duration::from_secs(45);

const READ_PREFIX: &str = "/api/features/round-table-2d/service/read/";
const WRITE_POST_PREFIX: &str = "/api/features/round-table-2d/service/write/post/";
const WRITE_DELETE_PREFIX: &str = "/api/features/round-table-2d/service/write/delete/";

static HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static SSE_PERMITS: OnceLock<Arc<Semaphore>> = OnceLock::new();
static SSE_GENERATION: OnceLock<watch::Sender<u64>> = OnceLock::new();
static VERIFIED_TARGET: OnceLock<Mutex<Option<(u16, Instant)>>> = OnceLock::new();

fn client() -> &'static reqwest::Client {
    HTTP_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .build()
            .expect("roundtable proxy reqwest client")
    })
}

fn sse_permits() -> &'static Arc<Semaphore> {
    SSE_PERMITS.get_or_init(|| Arc::new(Semaphore::new(MAX_CONCURRENT_SSE)))
}

fn sse_generation() -> &'static watch::Sender<u64> {
    SSE_GENERATION.get_or_init(|| {
        let (tx, _rx) = watch::channel(1u64);
        tx
    })
}

fn verified_target_cache() -> &'static Mutex<Option<(u16, Instant)>> {
    VERIFIED_TARGET.get_or_init(|| Mutex::new(None))
}

/// Immediately cancel active SSE streams and invalidate the cached target-identity preflight.
/// Called when `prototype.round-table-2d` toggles or `round-table-2d` settings (`service_port`) change.
pub(crate) fn on_settings_or_flag_changed() {
    if let Ok(mut guard) = verified_target_cache().lock() {
        *guard = None;
    }
    let tx = sse_generation();
    let next = tx.borrow().wrapping_add(1);
    let _ = tx.send(next);
}

/// Sub-router registering the four `POST`-only proxy routes for `round-table-2d`.
pub(crate) fn routes() -> Router<Arc<HostState>> {
    Router::new()
        .route(
            "/api/features/round-table-2d/service/read/{*subpath}",
            post(proxy_read),
        )
        .route(
            "/api/features/round-table-2d/service/events",
            post(proxy_events),
        )
        .route(
            "/api/features/round-table-2d/service/write/post/{*subpath}",
            post(proxy_write_post),
        )
        .route(
            "/api/features/round-table-2d/service/write/delete/{*subpath}",
            post(proxy_write_delete),
        )
}

fn json_err(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    let body = json!({
        "error": code,
        "code": code,
        "message": message.into(),
    });
    let mut r = (status, axum::Json(body)).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
    r
}

fn policy_err_response(err: ProxyPolicyError) -> Response {
    let status = StatusCode::from_u16(err.status).unwrap_or(StatusCode::BAD_REQUEST);
    json_err(status, err.code, err.message)
}

fn has_json_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|ct| {
            let media = ct.split(';').next().unwrap_or("").trim();
            media.eq_ignore_ascii_case("application/json")
        })
        .unwrap_or(false)
}

fn parse_url_port(raw: &str) -> Option<u16> {
    let after_scheme = raw
        .strip_prefix("http://")
        .or_else(|| raw.strip_prefix("https://"))?;
    let authority = after_scheme.split('/').next()?;
    let host_port = authority.rsplit('@').next()?;
    let port_str = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split_once("]:")?.1
    } else {
        host_port.rsplit_once(':')?.1
    };
    port_str.parse::<u16>().ok()
}

fn extra_forbidden_ports(state: &HostState) -> Vec<u16> {
    let mut ports = vec![
        state.guard.port,
        state.infra_ports.gateway,
        state.infra_ports.datalake,
        state.infra_ports.memory_builder,
        state.infra_ports.seaweedfs_s3,
        state.infra_ports.seaweedfs_catalog,
        state.infra_ports.seaweedfs_admin,
        state.infra_ports.models,
    ];
    if let Some(store_url) = state.memory_store.store.as_deref()
        && let Some(p) = parse_url_port(store_url)
    {
        ports.push(p);
    }
    ports.retain(|&p| p != 0);
    ports.sort_unstable();
    ports.dedup();
    ports
}

fn load_roundtable_settings(state: &HostState) -> feat_roundtable::RoundTableSettings {
    let path = super::feature_store_path(&state.state_dir, wire::devflags::ROUND_TABLE_2D);
    let _guard = super::feature_store_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let stored = match super::load_feature_map_unlocked(&path) {
        Ok(map) => map.get(feat_roundtable::SETTINGS_KEY).cloned(),
        Err(e) => {
            eprintln!("features: round-table-2d settings unreadable ({e}); falling back to defaults");
            None
        }
    };
    feat_roundtable::decode_settings_from_disk(stored)
}

struct VerifiedGate {
    port: u16,
    allow_writes: bool,
}

fn run_common_guards(
    state: &HostState,
    peer_loopback: bool,
    uri: &Uri,
    headers: &HeaderMap,
) -> Result<VerifiedGate, Response> {
    // 1. Loopback peer strictly required (even when gateway.reachable is on).
    if !peer_loopback {
        return Err(json_err(
            StatusCode::FORBIDDEN,
            "LOOPBACK_ONLY",
            "2D Map Debugger proxy is available only from local loopback connections",
        ));
    }

    // 2. Same-origin / Bearer settings-key auth.
    if let Err((code, kind, message)) = state
        .guard
        .check_settings_auth_for_peer(uri, headers, peer_loopback)
    {
        return Err(json_err(code, kind, message));
    }

    // 3. Fail-closed prototype flag check.
    if state.require_flag(wire::devflags::ROUND_TABLE_2D).is_err() {
        return Err(json_err(
            StatusCode::NOT_FOUND,
            "FEATURE_DISABLED",
            "prototype 'round-table-2d' is off",
        ));
    }

    // 4. Strict Content-Type: application/json (forces CORS preflight / blocks simple forms).
    if !has_json_content_type(headers) {
        return Err(json_err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "UNSUPPORTED_MEDIA_TYPE",
            "Content-Type must be application/json",
        ));
    }

    // 5. Settings & reserved-port guard.
    let settings = load_roundtable_settings(state);
    let forbidden = extra_forbidden_ports(state);
    let port = validate_service_port(settings.service_port, &forbidden)
        .map_err(policy_err_response)?;

    Ok(VerifiedGate {
        port,
        allow_writes: settings.allow_writes,
    })
}

fn check_server_identity(headers: &reqwest::header::HeaderMap) -> Result<(), Response> {
    let srv = headers
        .get(reqwest::header::SERVER)
        .and_then(|v| v.to_str().ok());
    if is_recognised_server_header(srv) {
        Ok(())
    } else {
        Err(json_err(
            StatusCode::BAD_GATEWAY,
            "SERVICE_NOT_RECOGNISED",
            "local service on this port is not the map debugger service",
        ))
    }
}

async fn ensure_write_target_verified(port: u16) -> Result<(), Response> {
    {
        let guard = verified_target_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((cached_port, ts)) = *guard
            && cached_port == port
            && ts.elapsed() < PREFLIGHT_CACHE_TTL
        {
            return Ok(());
        }
    }
    let url = format!("http://127.0.0.1:{port}/api/projects");
    let resp = tokio::time::timeout(
        PREFLIGHT_TIMEOUT,
        client()
            .get(&url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send(),
    )
    .await
    .map_err(|_| {
        json_err(
            StatusCode::SERVICE_UNAVAILABLE,
            "SERVICE_OFFLINE",
            format!("map service on 127.0.0.1:{port} timed out during verification"),
        )
    })?
    .map_err(|_| {
        json_err(
            StatusCode::SERVICE_UNAVAILABLE,
            "SERVICE_OFFLINE",
            format!("map service on 127.0.0.1:{port} is not running"),
        )
    })?;
    check_server_identity(resp.headers())?;
    drop(resp);

    let mut guard = verified_target_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *guard = Some((port, Instant::now()));
    Ok(())
}

fn map_upstream_error(port: u16, err: reqwest::Error) -> Response {
    if err.is_timeout() {
        json_err(
            StatusCode::GATEWAY_TIMEOUT,
            "UPSTREAM_TIMEOUT",
            format!("map service on 127.0.0.1:{port} timed out"),
        )
    } else {
        json_err(
            StatusCode::SERVICE_UNAVAILABLE,
            "SERVICE_OFFLINE",
            format!("map service on 127.0.0.1:{port} is not running"),
        )
    }
}

fn sanitised_response_content_type(headers: &reqwest::header::HeaderMap) -> &'static str {
    let ct = headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ct.starts_with("text/plain") {
        "text/plain; charset=utf-8"
    } else {
        "application/json; charset=utf-8"
    }
}

async fn execute_proxy_json(
    state: Arc<HostState>,
    peer_loopback: bool,
    uri: Uri,
    headers: HeaderMap,
    method: ProxyMethod,
    prefix: &str,
    body: Bytes,
) -> Response {
    let gate = match run_common_guards(&state, peer_loopback, &uri, &headers) {
        Ok(g) => g,
        Err(resp) => return resp,
    };

    if body.len() > MAX_INCOMING_BODY_BYTES {
        return json_err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "PAYLOAD_TOO_LARGE",
            "request body exceeds 1 MiB limit",
        );
    }

    let Some(raw_subpath) = uri.path().strip_prefix(prefix) else {
        return json_err(
            StatusCode::NOT_FOUND,
            "ROUTE_NOT_ALLOWED",
            "invalid proxy route prefix",
        );
    };

    let validated = match validate_proxy_request(method, raw_subpath, uri.query(), &body) {
        Ok(v) => v,
        Err(e) => return policy_err_response(e),
    };

    if validated.requires_allow_writes && !gate.allow_writes {
        return json_err(
            StatusCode::FORBIDDEN,
            "WRITES_DISABLED_IN_SETTINGS",
            "map rebuild and flush writes are turned off in Settings -> Prototypes -> 2D Map Debugger & Round Table",
        );
    }

    if method != ProxyMethod::Read
        && let Err(resp) = ensure_write_target_verified(gate.port).await
    {
        return resp;
    }

    let url = format!("http://127.0.0.1:{}{}", gate.port, validated.path_and_query);
    let req_builder = match method {
        ProxyMethod::Read => client()
            .get(&url)
            .header(reqwest::header::ACCEPT, "application/json"),
        ProxyMethod::WritePost => client()
            .post(&url)
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(validated.outbound_body.unwrap_or_else(|| "{}".to_owned())),
        ProxyMethod::WriteDelete => client()
            .delete(&url)
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(validated.outbound_body.unwrap_or_else(|| "{}".to_owned())),
    };

    let send_fut = async {
        let mut resp = req_builder
            .send()
            .await
            .map_err(|e| map_upstream_error(gate.port, e))?;
        check_server_identity(resp.headers())?;
        let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let ct = sanitised_response_content_type(resp.headers());

        let mut buf: Vec<u8> = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| map_upstream_error(gate.port, e))?
        {
            if buf.len().saturating_add(chunk.len()) > MAX_UPSTREAM_JSON_BYTES {
                return Err(json_err(
                    StatusCode::BAD_GATEWAY,
                    "UPSTREAM_TOO_LARGE",
                    "upstream response exceeded 10 MiB limit",
                ));
            }
            buf.extend_from_slice(&chunk);
        }
        Ok((status, ct, buf))
    };

    let (status, ct, buf) = match tokio::time::timeout(JSON_REQUEST_TIMEOUT, send_fut).await {
        Ok(Ok(res)) => res,
        Ok(Err(resp)) => return resp,
        Err(_) => {
            return json_err(
                StatusCode::GATEWAY_TIMEOUT,
                "UPSTREAM_TIMEOUT",
                format!("map service on 127.0.0.1:{} timed out", gate.port),
            );
        }
    };

    (
        status,
        [
            (header::CONTENT_TYPE, ct),
            (header::CACHE_CONTROL, "no-store"),
        ],
        buf,
    )
        .into_response()
}

async fn proxy_read(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    execute_proxy_json(
        state,
        peer_loopback,
        uri,
        headers,
        ProxyMethod::Read,
        READ_PREFIX,
        body,
    )
    .await
}

async fn proxy_write_post(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    execute_proxy_json(
        state,
        peer_loopback,
        uri,
        headers,
        ProxyMethod::WritePost,
        WRITE_POST_PREFIX,
        body,
    )
    .await
}

async fn proxy_write_delete(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    execute_proxy_json(
        state,
        peer_loopback,
        uri,
        headers,
        ProxyMethod::WriteDelete,
        WRITE_DELETE_PREFIX,
        body,
    )
    .await
}

async fn proxy_events(
    State(state): State<Arc<HostState>>,
    axum::Extension(PeerLoopback(peer_loopback)): axum::Extension<PeerLoopback>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let gate = match run_common_guards(&state, peer_loopback, &uri, &headers) {
        Ok(g) => g,
        Err(resp) => return resp,
    };

    if body.len() > MAX_INCOMING_BODY_BYTES {
        return json_err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "PAYLOAD_TOO_LARGE",
            "request body exceeds 1 MiB limit",
        );
    }

    if uri.query().is_some_and(|q| !q.is_empty()) {
        return json_err(
            StatusCode::BAD_REQUEST,
            "INVALID_QUERY",
            "events endpoint does not accept query parameters",
        );
    }

    let permit = match Arc::clone(sse_permits()).try_acquire_owned() {
        Ok(p) => p,
        Err(_) => {
            return json_err(
                StatusCode::TOO_MANY_REQUESTS,
                "TOO_MANY_STREAMS",
                "maximum concurrent map event streams reached",
            );
        }
    };

    let mut gen_rx = sse_generation().subscribe();
    let _ = *gen_rx.borrow_and_update();

    let url = format!("http://127.0.0.1:{}/api/events", gate.port);
    let mut resp = match tokio::time::timeout(
        Duration::from_secs(10),
        client()
            .get(&url)
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .send(),
    )
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return map_upstream_error(gate.port, e),
        Err(_) => {
            return json_err(
                StatusCode::SERVICE_UNAVAILABLE,
                "SERVICE_OFFLINE",
                format!("map service on 127.0.0.1:{} timed out", gate.port),
            );
        }
    };

    if let Err(err_resp) = check_server_identity(resp.headers()) {
        return err_resp;
    }

    if !resp.status().is_success() {
        return json_err(
            StatusCode::BAD_GATEWAY,
            "UPSTREAM_ERROR",
            format!("map service event stream returned {}", resp.status()),
        );
    }

    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
    tokio::spawn(async move {
        let _permit = permit;
        let mut frame_bytes: usize = 0;
        let mut last_byte: u8 = 0;
        loop {
            tokio::select! {
                _ = gen_rx.changed() => break,
                _ = tx.closed() => break,
                next = tokio::time::timeout(SSE_IDLE_TIMEOUT, resp.chunk()) => {
                    match next {
                        Ok(Ok(Some(chunk))) => {
                            // Track max bytes in a single SSE event frame (between blank lines).
                            let mut oversized = false;
                            for &b in chunk.iter() {
                                if b == b'\n' && last_byte == b'\n' {
                                    frame_bytes = 0;
                                } else {
                                    frame_bytes = frame_bytes.saturating_add(1);
                                    if frame_bytes > MAX_SSE_EVENT_BYTES {
                                        oversized = true;
                                        break;
                                    }
                                }
                                last_byte = b;
                            }
                            if oversized {
                                break;
                            }
                            if tx.send(Ok(chunk)).await.is_err() {
                                break;
                            }
                        }
                        Ok(Ok(None)) | Ok(Err(_)) | Err(_) => break,
                    }
                }
            }
        }
    });

    let stream = futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });

    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/event-stream; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{HostConfig, router};
    use axum::{Router as AxumRouter, routing::any};
    use serde_json::Value;
    use std::net::SocketAddr;

    async fn spawn_gateway(
        state_dir: &std::path::Path,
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
            registry: crate::registry::AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir: state_dir.to_path_buf(),
            checkout: std::path::PathBuf::new(),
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
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        (addr, state, handle)
    }

    async fn spawn_mock_upstream(
        server_hdr: &'static str,
    ) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let app = AxumRouter::new().fallback(any(move |uri: Uri, body: Bytes| async move {
            let p = uri.path().to_owned();
            if p == "/api/events" {
                let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);
                tokio::spawn(async move {
                    let _ = tx
                        .send(Ok(Bytes::from_static(
                            b"event: projects\ndata: [{\"slug\":\"demo\",\"name\":\"Demo\",\"folders\":[]}]\n\n",
                        )))
                        .await;
                    tokio::time::sleep(Duration::from_secs(30)).await;
                });
                let stream = futures::stream::unfold(rx, |mut rx| async move {
                    rx.recv().await.map(|x| (x, rx))
                });
                return (
                    StatusCode::OK,
                    [
                        (header::SERVER, server_hdr),
                        (header::CONTENT_TYPE, "text/event-stream"),
                    ],
                    Body::from_stream(stream),
                )
                    .into_response();
            }
            let payload = json!({
                "path": p,
                "query": uri.query(),
                "body": String::from_utf8_lossy(&body),
            });
            (
                StatusCode::OK,
                [
                    (header::SERVER, server_hdr),
                    (header::CONTENT_TYPE, "application/json"),
                ],
                payload.to_string(),
            )
                .into_response()
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (addr, handle)
    }

    #[tokio::test]
    async fn proxy_enforces_flag_off_content_type_allowlist_writes_and_server_identity() {
        let root = std::env::temp_dir().join(format!(
            "rt-proxy-test-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let state_dir = root.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();

        let (gw_addr, state, gw_handle) =
            spawn_gateway(&state_dir, wire::DevFlags::default_on_with(&[])).await;
        let (good_addr, good_handle) = spawn_mock_upstream("spike-service Python/3.12").await;
        let (bad_addr, bad_handle) = spawn_mock_upstream("not-spike/1.0").await;

        let base = format!("http://{gw_addr}");
        let cli = reqwest::Client::builder().no_proxy().build().unwrap();
        let secret = state.guard.secret.clone();

        // 1. Flag OFF -> 404 FEATURE_DISABLED.
        let r_off = cli
            .post(format!(
                "{base}/api/features/round-table-2d/service/read/api/projects"
            ))
            .header("Authorization", format!("Bearer {secret}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(r_off.status(), StatusCode::NOT_FOUND);

        // Enable round-table-2d flag via settings.
        let key = format!("prototype.{}", wire::devflags::ROUND_TABLE_2D);
        {
            let mut s = state.settings.lock().unwrap();
            s.write(
                &[(key.clone(), Some(Value::Bool(true)))],
                "editor",
                None,
                crate::settings::Writer::Editor,
            )
            .unwrap();
        }
        state.settings_changed(std::slice::from_ref(&key)).await;

        // Point service_port to good mock upstream.
        let put_port = cli
            .put(format!("{base}/api/features/round-table-2d/settings"))
            .header("Authorization", format!("Bearer {secret}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({ "service_port": good_addr.port() }).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(put_port.status(), StatusCode::OK);

        // 2. Non-JSON Content-Type -> 415.
        let r_ct = cli
            .post(format!(
                "{base}/api/features/round-table-2d/service/read/api/projects"
            ))
            .header("Authorization", format!("Bearer {secret}"))
            .header(header::CONTENT_TYPE, "text/plain")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(r_ct.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

        // 3. Valid read -> 200 with spike-service response.
        let r_ok = cli
            .post(format!(
                "{base}/api/features/round-table-2d/service/read/api/projects"
            ))
            .header("Authorization", format!("Bearer {secret}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(r_ok.status(), StatusCode::OK);
        let v: Value = serde_json::from_str(&r_ok.text().await.unwrap()).unwrap();
        assert_eq!(v["path"], "/api/projects");

        // 4. Desk placement succeeds even when allow_writes == false.
        let r_desk = cli
            .post(format!(
                "{base}/api/features/round-table-2d/service/write/post/api/projects/demo/repos/core/room/desks"
            ))
            .header("Authorization", format!("Bearer {secret}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"piece":"system:core/api:a","x":2.5,"z":3.0,"yaw":90.0}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(r_desk.status(), StatusCode::OK);

        // 5. Generate blocked with 403 WRITES_DISABLED_IN_SETTINGS while allow_writes == false.
        let r_gen_blocked = cli
            .post(format!(
                "{base}/api/features/round-table-2d/service/write/post/api/projects/demo/repos/core/generate"
            ))
            .header("Authorization", format!("Bearer {secret}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(r_gen_blocked.status(), StatusCode::FORBIDDEN);
        let gb: Value = serde_json::from_str(&r_gen_blocked.text().await.unwrap()).unwrap();
        assert_eq!(gb["code"], "WRITES_DISABLED_IN_SETTINGS");

        // 6. /run is 404 even after enabling allow_writes.
        let _ = cli
            .put(format!("{base}/api/features/round-table-2d/settings"))
            .header("Authorization", format!("Bearer {secret}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({ "allow_writes": true }).to_string())
            .send()
            .await
            .unwrap();
        let r_run = cli
            .post(format!(
                "{base}/api/features/round-table-2d/service/write/post/api/projects/demo/repos/core/run"
            ))
            .header("Authorization", format!("Bearer {secret}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(r_run.status(), StatusCode::NOT_FOUND);

        // 7. Generate succeeds once allow_writes == true and forwards empty {}.
        let r_gen_ok = cli
            .post(format!(
                "{base}/api/features/round-table-2d/service/write/post/api/projects/demo/repos/core/generate"
            ))
            .header("Authorization", format!("Bearer {secret}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"should_be":"ignored"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(r_gen_ok.status(), StatusCode::OK);
        let gv: Value = serde_json::from_str(&r_gen_ok.text().await.unwrap()).unwrap();
        assert_eq!(gv["body"], "{}");

        // 8. Unrecognised upstream Server header -> 502 SERVICE_NOT_RECOGNISED.
        let _ = cli
            .put(format!("{base}/api/features/round-table-2d/settings"))
            .header("Authorization", format!("Bearer {secret}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({ "service_port": bad_addr.port() }).to_string())
            .send()
            .await
            .unwrap();
        let r_bad = cli
            .post(format!(
                "{base}/api/features/round-table-2d/service/read/api/projects"
            ))
            .header("Authorization", format!("Bearer {secret}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(r_bad.status(), StatusCode::BAD_GATEWAY);
        let bv: Value = serde_json::from_str(&r_bad.text().await.unwrap()).unwrap();
        assert_eq!(bv["code"], "SERVICE_NOT_RECOGNISED");

        // 9. SSE stream delivers events and terminates promptly on Flag ON -> OFF.
        let _ = cli
            .put(format!("{base}/api/features/round-table-2d/settings"))
            .header("Authorization", format!("Bearer {secret}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({ "service_port": good_addr.port() }).to_string())
            .send()
            .await
            .unwrap();
        let mut sse = cli
            .post(format!("{base}/api/features/round-table-2d/service/events"))
            .header("Authorization", format!("Bearer {secret}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(sse.status(), StatusCode::OK);
        let first = sse.chunk().await.unwrap().unwrap();
        assert!(
            std::str::from_utf8(&first)
                .unwrap()
                .contains("event: projects")
        );

        // Toggle flag OFF -> SSE stream closes immediately.
        {
            let mut s = state.settings.lock().unwrap();
            s.write(
                &[(key.clone(), Some(Value::Bool(false)))],
                "editor",
                None,
                crate::settings::Writer::Editor,
            )
            .unwrap();
        }
        state.settings_changed(std::slice::from_ref(&key)).await;
        let ended = tokio::time::timeout(Duration::from_secs(2), sse.chunk())
            .await
            .expect("SSE stream must close promptly on Flag OFF");
        assert!(ended.unwrap().is_none());

        gw_handle.abort();
        good_handle.abort();
        bad_handle.abort();
        let _ = std::fs::remove_dir_all(&root);
    }
}
