//! Gateway proxy HTTP client and shared single-stream SSE hub for `round-table-2d`.
//!
//! Every request uses `POST` with `Content-Type: application/json` against
//! `/api/features/round-table-2d/service/...` so Pioneer Gateway enforces loopback-only peers,
//! same-origin auth, live feature flag gating, allowlisted paths, and `spike-service` identity.
//! Multiple open panes in one browser page share a single `fetch` + `ReadableStreamDefaultReader`
//! SSE connection controlled by an `AbortController`.

use feat_roundtable::{
    RoundTableSettings,
    doc::FloorPlan,
    map_model,
    nav_types::{Commit, Found, Project, Summary},
    proxy_policy::percent_encode_query_value,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub const PROXY_BASE: &str = "/api/features/round-table-2d/service";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl ApiError {
    pub fn is_offline(&self) -> bool {
        self.status == 503 || self.code == "SERVICE_OFFLINE"
    }

    pub fn is_unrecognised(&self) -> bool {
        self.status == 502 && self.code == "SERVICE_NOT_RECOGNISED"
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub fn is_disabled(&self) -> bool {
        self.status == 404 && self.code == "FEATURE_DISABLED"
    }

    pub fn is_too_many_streams(&self) -> bool {
        self.status == 429 || self.code == "TOO_MANY_STREAMS"
    }

    pub fn display_line(&self) -> String {
        if self.message.is_empty() {
            format!("HTTP {} ({})", self.status, self.code)
        } else {
            self.message.clone()
        }
    }
}

/// Async millisecond sleep implemented via `window.setTimeout` on `wasm32`.
pub async fn sleep_ms(ms: u32) {
    #[cfg(target_arch = "wasm32")]
    {
        use wasm_bindgen::{JsCast, closure::Closure};
        let promise = js_sys::Promise::new(&mut |resolve, _reject| {
            let cb = Closure::once_into_js(move || {
                let _ = resolve.call0(&wasm_bindgen::JsValue::NULL);
            });
            if let Some(w) = web_sys::window() {
                let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(
                    cb.as_ref().unchecked_ref(),
                    ms as i32,
                );
            }
        });
        let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = ms;
    }
}

#[cfg(target_arch = "wasm32")]
async fn fetch_json_request(
    method: &str,
    url: &str,
    body: Option<&str>,
) -> Result<String, ApiError> {
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    let window = web_sys::window().ok_or_else(|| ApiError {
        status: 0,
        code: "NO_WINDOW".into(),
        message: "browser window unavailable".into(),
    })?;
    let init = web_sys::RequestInit::new();
    init.set_method(method);
    let headers = web_sys::Headers::new().map_err(|_| ApiError {
        status: 0,
        code: "HEADERS_ERR".into(),
        message: "cannot build request headers".into(),
    })?;
    let _ = headers.set("Accept", "application/json");
    if let Some(payload) = body {
        let _ = headers.set("Content-Type", "application/json");
        init.set_body(&JsValue::from_str(payload));
    }
    init.set_headers(&headers);

    let req = web_sys::Request::new_with_str_and_init(url, &init).map_err(|_| ApiError {
        status: 0,
        code: "REQUEST_ERR".into(),
        message: "cannot construct request".into(),
    })?;
    let resp_val = JsFuture::from(window.fetch_with_request(&req))
        .await
        .map_err(|_| ApiError {
            status: 503,
            code: "SERVICE_OFFLINE".into(),
            message: "cannot reach Pioneer Gateway".into(),
        })?;
    let resp: web_sys::Response = resp_val.dyn_into().map_err(|_| ApiError {
        status: 0,
        code: "RESPONSE_ERR".into(),
        message: "unexpected fetch response".into(),
    })?;
    let status = resp.status();
    let text = match resp.text() {
        Ok(p) => JsFuture::from(p)
            .await
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default(),
        Err(_) => String::new(),
    };
    if resp.ok() {
        return Ok(text);
    }
    let parsed = serde_json::from_str::<Value>(&text).ok();
    let code = parsed
        .as_ref()
        .and_then(|v| v["code"].as_str().or_else(|| v["error"].as_str()))
        .unwrap_or("HTTP_ERROR")
        .to_owned();
    let message = parsed
        .as_ref()
        .and_then(|v| v["message"].as_str().or_else(|| v["error"].as_str()))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("HTTP {status}"));
    Err(ApiError {
        status,
        code,
        message,
    })
}

#[cfg(not(target_arch = "wasm32"))]
async fn fetch_json_request(
    _method: &str,
    _url: &str,
    _body: Option<&str>,
) -> Result<String, ApiError> {
    Err(ApiError {
        status: 503,
        code: "SERVICE_OFFLINE".into(),
        message: "browser fetch unavailable on native target".into(),
    })
}

pub async fn fetch_settings() -> Result<RoundTableSettings, ApiError> {
    let text = fetch_json_request(
        "POST",
        "/api/features/round-table-2d/settings",
        Some("null"),
    )
    .await?;
    let val: Value = serde_json::from_str(&text).map_err(|e| ApiError {
        status: 500,
        code: "PARSE_ERROR".into(),
        message: e.to_string(),
    })?;
    Ok(feat_roundtable::decode_settings_from_disk(
        val.get("result")
            .and_then(|r| r.get("values"))
            .cloned(),
    ))
}

pub async fn read_text(subpath_and_query: &str) -> Result<String, ApiError> {
    let clean = subpath_and_query.trim_start_matches('/');
    let url = format!("{PROXY_BASE}/read/{clean}");
    fetch_json_request("POST", &url, Some("{}")).await
}

pub async fn read_json<T: DeserializeOwned>(subpath_and_query: &str) -> Result<T, ApiError> {
    let text = read_text(subpath_and_query).await?;
    serde_json::from_str(&text).map_err(|e| ApiError {
        status: 502,
        code: "PARSE_ERROR".into(),
        message: e.to_string(),
    })
}

pub async fn write_post_text(subpath: &str, body: &Value) -> Result<String, ApiError> {
    let clean = subpath.trim_start_matches('/');
    let url = format!("{PROXY_BASE}/write/post/{clean}");
    let encoded = serde_json::to_string(body).unwrap_or_else(|_| "{}".to_owned());
    fetch_json_request("POST", &url, Some(&encoded)).await
}

pub async fn write_delete_text(subpath: &str, body: &Value) -> Result<String, ApiError> {
    let clean = subpath.trim_start_matches('/');
    let url = format!("{PROXY_BASE}/write/delete/{clean}");
    let encoded = serde_json::to_string(body).unwrap_or_else(|_| "{}".to_owned());
    fetch_json_request("POST", &url, Some(&encoded)).await
}

pub async fn fetch_projects() -> Result<Vec<Summary>, ApiError> {
    read_json("api/projects").await
}

pub async fn fetch_project(slug: &str) -> Result<Project, ApiError> {
    read_json(&format!("api/projects/{slug}")).await
}

pub async fn fetch_commits(slug: &str, repo: &str) -> Result<Vec<Commit>, ApiError> {
    read_json(&format!("api/projects/{slug}/repos/{repo}/commits")).await
}

pub async fn fetch_room(
    slug: &str,
    repo: &str,
    commit: Option<&str>,
) -> Result<FloorPlan, ApiError> {
    let path = match commit {
        Some(sha) if !sha.is_empty() => {
            format!("api/projects/{slug}/repos/{repo}/room?at={sha}")
        }
        _ => format!("api/projects/{slug}/repos/{repo}/room"),
    };
    read_json(&path).await
}

pub async fn place_desk(
    slug: &str,
    repo: &str,
    piece: &str,
    x: f32,
    z: f32,
    yaw: f32,
) -> Result<FloorPlan, ApiError> {
    let text = write_post_text(
        &format!("api/projects/{slug}/repos/{repo}/room/desks"),
        &json!({ "piece": piece, "x": x, "z": z, "yaw": yaw }),
    )
    .await?;
    serde_json::from_str(&text).map_err(|e| ApiError {
        status: 502,
        code: "PARSE_ERROR".into(),
        message: e.to_string(),
    })
}

pub async fn let_go_desk(slug: &str, repo: &str, piece: &str) -> Result<FloorPlan, ApiError> {
    let text = write_delete_text(
        &format!("api/projects/{slug}/repos/{repo}/room/desks"),
        &json!({ "piece": piece }),
    )
    .await?;
    serde_json::from_str(&text).map_err(|e| ApiError {
        status: 502,
        code: "PARSE_ERROR".into(),
        message: e.to_string(),
    })
}

pub async fn search_project(slug: &str, query: &str) -> Result<Found, ApiError> {
    let encoded = percent_encode_query_value(query);
    read_json(&format!("api/projects/{slug}/search?q={encoded}")).await
}

pub async fn trigger_generate(slug: &str, repo: &str) -> Result<String, ApiError> {
    write_post_text(&format!("api/projects/{slug}/repos/{repo}/generate"), &json!({})).await
}

pub async fn trigger_commit_maps(slug: &str, repo: &str, sha: &str) -> Result<String, ApiError> {
    write_post_text(
        &format!("api/projects/{slug}/repos/{repo}/commits/{sha}/maps"),
        &json!({}),
    )
    .await
}

pub async fn trigger_flush(slug: &str) -> Result<String, ApiError> {
    write_post_text(&format!("api/projects/{slug}/flush"), &json!({})).await
}

/// Fetch a composed map JSON file (and up to 3 levels of child maps opened by its nodes) through
/// the Gateway read proxy.
pub async fn fetch_composed_map(name: &str) -> Result<String, ApiError> {
    let root = read_text(&format!("maps/{name}")).await?;
    let mut bundle = root.clone();
    let folder = |n: &str| {
        n.rsplit_once('/')
            .map(|(d, _)| format!("{d}/"))
            .unwrap_or_default()
    };
    let mut queue: Vec<(String, String, String)> = vec![(String::new(), folder(name), root)];
    let mut depth = 0;
    while !queue.is_empty() && depth < 3 {
        let mut next = Vec::new();
        for (prefix, dir, text) in queue {
            let Ok(checked) = map_model::parse(&text) else {
                continue;
            };
            for n in checked.map.nodes {
                let Some(file) = n.opens.clone() else {
                    continue;
                };
                let id = if prefix.is_empty() {
                    n.id.clone()
                } else {
                    format!("{prefix}/{}", n.id)
                };
                let path = format!("{dir}{file}");
                if let Ok(child) = read_text(&format!("maps/{path}")).await {
                    bundle.push(map_model::PART);
                    bundle.push_str(&format!(
                        "{id}{}{}{}{child}",
                        map_model::FIELD,
                        n.label(),
                        map_model::FIELD
                    ));
                    next.push((id, folder(&path), child));
                }
            }
        }
        queue = next;
        depth += 1;
    }
    Ok(bundle)
}

// ---- Shared single SSE stream per browser page ----------------------------------------------

#[derive(Clone, Debug)]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub enum SseMsg {
    Event { name: String, data: String },
    Error(ApiError),
    Connected,
}

#[cfg(target_arch = "wasm32")]
mod shared_sse {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    type Callback = Rc<dyn Fn(SseMsg)>;

    struct Hub {
        next_id: u64,
        subs: HashMap<u64, Callback>,
        running: bool,
        generation: u64,
        abort: Option<web_sys::AbortController>,
    }

    impl Hub {
        fn new() -> Self {
            Self {
                next_id: 1,
                subs: HashMap::new(),
                running: false,
                generation: 0,
                abort: None,
            }
        }
    }

    thread_local! {
        static HUB: RefCell<Hub> = RefCell::new(Hub::new());
    }

    pub fn subscribe(cb: Callback) -> u64 {
        let (id, should_start, gen_id) = HUB.with(|cell| {
            let mut h = cell.borrow_mut();
            let id = h.next_id;
            h.next_id += 1;
            h.subs.insert(id, cb);
            if !h.running {
                h.running = true;
                h.generation = h.generation.wrapping_add(1);
                (id, true, h.generation)
            } else {
                (id, false, h.generation)
            }
        });
        if should_start {
            wasm_bindgen_futures::spawn_local(run_loop(gen_id));
        }
        id
    }

    pub fn unsubscribe(id: u64) {
        HUB.with(|cell| {
            let mut h = cell.borrow_mut();
            h.subs.remove(&id);
            if h.subs.is_empty() {
                h.running = false;
                h.generation = h.generation.wrapping_add(1);
                if let Some(ctrl) = h.abort.take() {
                    ctrl.abort();
                }
            }
        });
    }

    pub fn reconnect() {
        let gen_id = HUB.with(|cell| {
            let mut h = cell.borrow_mut();
            if h.subs.is_empty() {
                return None;
            }
            if let Some(ctrl) = h.abort.take() {
                ctrl.abort();
            }
            h.running = true;
            h.generation = h.generation.wrapping_add(1);
            Some(h.generation)
        });
        if let Some(g) = gen_id {
            wasm_bindgen_futures::spawn_local(run_loop(g));
        }
    }

    fn broadcast(msg: SseMsg) {
        let listeners: Vec<Callback> =
            HUB.with(|cell| cell.borrow().subs.values().cloned().collect());
        for cb in listeners {
            cb(msg.clone());
        }
    }

    fn still_active(gen_id: u64) -> bool {
        HUB.with(|cell| {
            let h = cell.borrow();
            h.running && h.generation == gen_id && !h.subs.is_empty()
        })
    }

    async fn run_loop(gen_id: u64) {
        let mut backoff_ms: u32 = 2000;
        while still_active(gen_id) {
            let ctrl = match web_sys::AbortController::new() {
                Ok(c) => c,
                Err(_) => return,
            };
            let signal = ctrl.signal();
            HUB.with(|cell| {
                let mut h = cell.borrow_mut();
                if h.generation == gen_id {
                    h.abort = Some(ctrl);
                }
            });

            let result = stream_once(gen_id, &signal).await;
            if !still_active(gen_id) {
                break;
            }
            match result {
                Ok(()) => {
                    // Clean EOF (e.g. 45s idle timeout or service restart): reconnect gently.
                    backoff_ms = 2000;
                    sleep_ms(1500).await;
                }
                Err(err) => {
                    let stop = err.is_disabled()
                        || err.is_unrecognised()
                        || err.is_too_many_streams();
                    broadcast(SseMsg::Error(err));
                    if stop {
                        HUB.with(|cell| {
                            let mut h = cell.borrow_mut();
                            if h.generation == gen_id {
                                h.running = false;
                            }
                        });
                        break;
                    }
                    sleep_ms(backoff_ms).await;
                    backoff_ms = (backoff_ms * 2).min(10_000);
                }
            }
        }
    }

    async fn stream_once(gen_id: u64, signal: &web_sys::AbortSignal) -> Result<(), ApiError> {
        let window = web_sys::window().ok_or_else(|| ApiError {
            status: 0,
            code: "NO_WINDOW".into(),
            message: "browser window unavailable".into(),
        })?;
        let init = web_sys::RequestInit::new();
        init.set_method("POST");
        init.set_signal(Some(signal));
        init.set_body(&JsValue::from_str("{}"));
        let headers = web_sys::Headers::new().map_err(|_| ApiError {
            status: 0,
            code: "HEADERS_ERR".into(),
            message: "cannot build SSE headers".into(),
        })?;
        let _ = headers.set("Content-Type", "application/json");
        let _ = headers.set("Accept", "text/event-stream");
        init.set_headers(&headers);

        let url = format!("{PROXY_BASE}/events");
        let req = web_sys::Request::new_with_str_and_init(&url, &init).map_err(|_| ApiError {
            status: 0,
            code: "REQUEST_ERR".into(),
            message: "cannot build SSE request".into(),
        })?;
        let resp_val = JsFuture::from(window.fetch_with_request(&req))
            .await
            .map_err(|_| ApiError {
                status: 503,
                code: "SERVICE_OFFLINE".into(),
                message: "map event stream unavailable".into(),
            })?;
        let resp: web_sys::Response = resp_val.dyn_into().map_err(|_| ApiError {
            status: 503,
            code: "SERVICE_OFFLINE".into(),
            message: "unexpected SSE response".into(),
        })?;
        if !resp.ok() {
            let status = resp.status();
            let text = match resp.text() {
                Ok(p) => JsFuture::from(p)
                    .await
                    .ok()
                    .and_then(|v| v.as_string())
                    .unwrap_or_default(),
                Err(_) => String::new(),
            };
            let parsed = serde_json::from_str::<Value>(&text).ok();
            let code = parsed
                .as_ref()
                .and_then(|v| v["code"].as_str().or_else(|| v["error"].as_str()))
                .unwrap_or("HTTP_ERROR")
                .to_owned();
            let message = parsed
                .as_ref()
                .and_then(|v| v["message"].as_str().or_else(|| v["error"].as_str()))
                .map(str::to_owned)
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(ApiError {
                status,
                code,
                message,
            });
        }

        broadcast(SseMsg::Connected);
        let Some(body) = resp.body() else {
            return Ok(());
        };
        let reader_val = body.get_reader();
        let reader: web_sys::ReadableStreamDefaultReader =
            reader_val.dyn_into().map_err(|_| ApiError {
                status: 502,
                code: "STREAM_ERR".into(),
                message: "cannot open stream reader".into(),
            })?;

        let mut buf: Vec<u8> = Vec::new();
        while still_active(gen_id) {
            let chunk_val = match JsFuture::from(reader.read()).await {
                Ok(v) => v,
                Err(_) => break,
            };
            let done = js_sys::Reflect::get(&chunk_val, &JsValue::from_str("done"))
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            if let Ok(val) = js_sys::Reflect::get(&chunk_val, &JsValue::from_str("value"))
                && !val.is_undefined()
                && !val.is_null()
            {
                let arr = js_sys::Uint8Array::new(&val);
                let mut tmp = vec![0u8; arr.length() as usize];
                arr.copy_to(&mut tmp);
                buf.extend_from_slice(&tmp);
                drain_sse_frames(&mut buf, |name, data| {
                    broadcast(SseMsg::Event { name, data });
                });
            }
            if done {
                break;
            }
        }
        let _ = reader.cancel();
        Ok(())
    }
}

/// Parse complete SSE frames delimited by `\n\n` (normalizing `\r\n`) from `buf`.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn drain_sse_frames(buf: &mut Vec<u8>, mut emit: impl FnMut(String, String)) {
    // Normalize \r\n into \n in place if present.
    if buf.contains(&b'\r') {
        let mut clean = Vec::with_capacity(buf.len());
        let mut i = 0;
        while i < buf.len() {
            if buf[i] == b'\r' && i + 1 < buf.len() && buf[i + 1] == b'\n' {
                clean.push(b'\n');
                i += 2;
            } else {
                clean.push(buf[i]);
                i += 1;
            }
        }
        *buf = clean;
    }
    while let Some(pos) = buf.windows(2).position(|w| w == b"\n\n") {
        let frame_bytes: Vec<u8> = buf.drain(..pos + 2).collect();
        let text = String::from_utf8_lossy(&frame_bytes[..pos]);
        let mut event_name = "message".to_owned();
        let mut data_lines: Vec<&str> = Vec::new();
        for line in text.lines() {
            if line.starts_with(':') || line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix("event:") {
                event_name = rest.trim().to_owned();
            } else if let Some(rest) = line.strip_prefix("data:") {
                data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
            }
        }
        if !data_lines.is_empty() {
            emit(event_name, data_lines.join("\n"));
        }
    }
}

pub fn subscribe_sse(cb: std::rc::Rc<dyn Fn(SseMsg)>) -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        shared_sse::subscribe(cb)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = cb;
        0
    }
}

pub fn unsubscribe_sse(id: u64) {
    #[cfg(target_arch = "wasm32")]
    shared_sse::unsubscribe(id);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = id;
    }
}

pub fn reconnect_sse() {
    #[cfg(target_arch = "wasm32")]
    shared_sse::reconnect();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drain_sse_frames_parses_split_and_crlf_frames() {
        let mut buf = b"event: projects\r\ndata: [{\"slug\":\"a\"}]\r\n\r\nevent: room\ndata: {\"project\":\"a\"".to_vec();
        let mut out = Vec::new();
        drain_sse_frames(&mut buf, |n, d| out.push((n, d)));
        assert_eq!(out, vec![("projects".into(), "[{\"slug\":\"a\"}]".into())]);
        buf.extend_from_slice(b",\"repo\":\"r\"}\n\n");
        drain_sse_frames(&mut buf, |n, d| out.push((n, d)));
        assert_eq!(out.len(), 2);
        assert_eq!(out[1], ("room".into(), "{\"project\":\"a\",\"repo\":\"r\"}".into()));
    }
}
