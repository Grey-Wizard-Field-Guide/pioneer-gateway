//! True `O(delta)` incremental live capture into Datalake (`host/src/memory_capture/live.rs`).
//!
//! Posts directly to Datalake's `/intake/asset` and `/intake/session` HTTP endpoints:
//! - Seeks `<state>/transcripts/<key>.jsonl` directly to `cursor.byte_offset` (`O(delta)`).
//! - Uploads binary assets idempotently via `POST /intake/asset?kind=<kind>` fail-closed BEFORE
//!   posting `/intake/session`.
//! - Chunks outgoing `/intake/session` deltas to `<= MAX_DELTA_BYTES` (1 MiB) to stay safely under
//!   Axum's default 2 MiB limit, committing cursor state atomically after each accepted chunk.
//! - Reconciles `409 Conflict { service_cursor }` and file truncations (rewinds) with a bounded
//!   single-retry pass (`from = service_cursor.count` on prefix match, else `from = 0` truncate-reset).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::normalize::{AssetUpload, NormalizedMsg, h0, normalize_lines_with_roles, step_hash};
use crate::memory::Kept;
use crate::transcript::Transcripts;

/// Maximum serialized JSON byte budget for one `POST /intake/session` request body (1 MiB),
/// staying safely below Datalake's default Axum 2 MiB body limit.
pub const MAX_DELTA_BYTES: usize = 1_048_576;

/// Persisted incremental capture cursor stored atomically at `<state>/memory/cursors/<safe_id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveCursor {
    #[serde(default = "default_version")]
    pub version: u32,
    pub session_id: String,
    pub store_id: String,
    #[serde(default)]
    pub external_id: String,
    pub byte_offset: u64,
    pub last_transcript_seq: u64,
    pub sent_msg_count: usize,
    pub chain_hash: String,
    #[serde(default)]
    pub created: String,
}

fn default_version() -> u32 {
    1
}

impl LiveCursor {
    pub fn fresh(session_id: &str, store_id: &str, external_id: &str) -> Self {
        Self {
            version: 1,
            session_id: session_id.to_owned(),
            store_id: store_id.to_owned(),
            external_id: external_id.to_owned(),
            byte_offset: 0,
            last_transcript_seq: 0,
            sent_msg_count: 0,
            chain_hash: h0(),
            created: String::new(),
        }
    }
}

/// Metadata describing one transcript to capture incrementally into Datalake.
#[derive(Debug, Clone)]
pub struct CaptureMeta {
    pub store_id: String,
    pub transcript_key: String,
    pub session_id: String,
    pub external_id: String,
    pub source: String,
    pub title: String,
    pub project: String,
    pub kind: String,
    pub parent: String,
    pub is_subagent: bool,
    pub forked_from: String,
    /// `false` for active/streaming turns (commit only up to last `turn_end`),
    /// `true` ONLY for immutable/quiescent transcripts (rewind branches, terminal sub-agents,
    /// closed/idle parent catch-up in sweep).
    pub flush_eof: bool,
    /// `memory-structured-roles` flag: when true, emit
    /// `("mail", "mail")`, `("system", "task_notification")`, and `("system", "system_notice")`
    /// with two-sided `merge = false`. When false, exact legacy `("user", "message")` behavior.
    pub structured_roles: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureOutcome {
    UpToDate,
    Sent { messages: usize, chunks: usize, count: usize },
}

fn safe_name(id: &str) -> String {
    id.chars()
        .map(|c| if c.is_ascii_alphanumeric() || "-_.:".contains(c) { c } else { '_' })
        .collect()
}

/// Path to the persisted incremental cursor for `store_id`.
pub fn cursor_path(state_dir: &Path, store_id: &str) -> PathBuf {
    state_dir.join("memory").join("cursors").join(format!("{}.json", safe_name(store_id)))
}

pub fn load_cursor(state_dir: &Path, session_id: &str, store_id: &str, external_id: &str) -> LiveCursor {
    let p = cursor_path(state_dir, store_id);
    if let Ok(text) = std::fs::read_to_string(&p) {
        if let Ok(mut cur) = serde_json::from_str::<LiveCursor>(&text) {
            if cur.chain_hash.is_empty() {
                cur.chain_hash = h0();
            }
            if !external_id.is_empty() {
                cur.external_id = external_id.to_owned();
            }
            return cur;
        }
    }
    LiveCursor::fresh(session_id, store_id, external_id)
}

pub fn save_cursor(state_dir: &Path, cur: &LiveCursor) -> Result<(), String> {
    let p = cursor_path(state_dir, &cur.store_id);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create cursor dir: {e}"))?;
    }
    let tmp = p.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(cur).map_err(|e| format!("serialize cursor: {e}"))?;
    std::fs::write(&tmp, text + "\n").map_err(|e| format!("write cursor tmp: {e}"))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("rename cursor: {e}"))?;
    Ok(())
}

/// Stat-first `O(1)` check: does `transcript_key` have uncaptured bytes beyond its persisted cursor?
pub fn needs_catchup(state_dir: &Path, transcripts: &Transcripts, store_id: &str, transcript_key: &str) -> bool {
    let len = transcripts.file_len(transcript_key);
    if len == 0 {
        return false;
    }
    let p = cursor_path(state_dir, store_id);
    match std::fs::read_to_string(&p)
        .ok()
        .and_then(|t| serde_json::from_str::<LiveCursor>(&t).ok())
    {
        Some(cur) => len != cur.byte_offset,
        None => true,
    }
}

fn http_client() -> Result<reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(120))
                .build()
                .map_err(|e| format!("build http client: {e}"))
        })
        .clone()
}

/// Upload every distinct asset in `assets` idempotently via `POST <store>/intake/asset?kind=<kind>`.
/// Fail-closed: returns `Err` on the first failed upload so `/intake/session` is never posted with
/// missing asset references.
async fn upload_assets(client: &reqwest::Client, store_url: &str, assets: &[&AssetUpload]) -> Result<(), String> {
    let base = store_url.trim_end_matches('/');
    let mut uploaded: HashSet<&str> = HashSet::new();
    for a in assets {
        if !uploaded.insert(a.sha256.as_str()) {
            continue;
        }
        let url = format!("{base}/intake/asset?kind={}", url_encode(&a.kind));
        let resp = client
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, &a.mime)
            .body(a.bytes.clone())
            .send()
            .await
            .map_err(|e| format!("asset upload ({}): {e}", a.sha256))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("asset upload ({}) HTTP {}: {}", a.sha256, status.as_u16(), body.trim()));
        }
    }
    Ok(())
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// One chunked delta batch ready to serialize and POST to `/intake/session`.
struct DeltaChunk {
    from: usize,
    messages: Vec<Value>,
    assets: Vec<AssetUpload>,
    after_hash: String,
    after_count: usize,
    end_offset: u64,
    last_transcript_seq: u64,
}

/// Partition `msgs` starting at `start_seq` and `start_hash` into sequential batches whose
/// serialized JSON body fits within `max_bytes` (`MAX_DELTA_BYTES = 1 MiB`).
fn build_chunks(
    meta: &CaptureMeta,
    created: &str,
    start_seq: usize,
    start_hash: &str,
    msgs: &[NormalizedMsg],
    final_committed_offset: u64,
    final_transcript_seq: u64,
    max_bytes: usize,
) -> Vec<DeltaChunk> {
    if msgs.is_empty() {
        return Vec::new();
    }
    // Conservative fixed envelope overhead estimate (metadata + cursor + brackets).
    let envelope_overhead = 512
        + meta.store_id.len()
        + meta.external_id.len()
        + meta.source.len()
        + meta.title.len()
        + meta.project.len()
        + meta.kind.len()
        + meta.parent.len()
        + meta.forked_from.len()
        + created.len();

    let mut chunks = Vec::new();
    let mut cur_from = start_seq;
    let mut cur_hash = start_hash.to_owned();
    let mut cur_msgs: Vec<Value> = Vec::new();
    let mut cur_assets: Vec<AssetUpload> = Vec::new();
    let mut cur_bytes: usize = envelope_overhead;
    let mut cur_end_offset = 0u64;
    let mut cur_last_seq = 0u64;

    for (idx, m) in msgs.iter().enumerate() {
        let seq = start_seq + idx;
        let msg_json = json!({
            "seq": seq as i64,
            "role": m.role,
            "kind": m.kind,
            "text": m.text,
            "ts": m.ts,
        });
        let msg_bytes = serde_json::to_string(&msg_json).map(|s| s.len() + 1).unwrap_or(m.text.len() + 64);

        if !cur_msgs.is_empty() && cur_bytes + msg_bytes > max_bytes {
            let count = cur_from + cur_msgs.len();
            chunks.push(DeltaChunk {
                from: cur_from,
                messages: std::mem::take(&mut cur_msgs),
                assets: std::mem::take(&mut cur_assets),
                after_hash: cur_hash.clone(),
                after_count: count,
                end_offset: cur_end_offset,
                last_transcript_seq: cur_last_seq,
            });
            cur_from = seq;
            cur_bytes = envelope_overhead;
        }

        cur_hash = step_hash(&cur_hash, &m.role, &m.kind, &m.text);
        cur_msgs.push(msg_json);
        cur_assets.extend(m.assets.iter().cloned());
        cur_bytes += msg_bytes;
        cur_end_offset = m.end_offset;
        cur_last_seq = m.transcript_seq;
    }

    if !cur_msgs.is_empty() {
        let count = cur_from + cur_msgs.len();
        chunks.push(DeltaChunk {
            from: cur_from,
            messages: cur_msgs,
            assets: cur_assets,
            after_hash: cur_hash,
            after_count: count,
            end_offset: final_committed_offset,
            last_transcript_seq: final_transcript_seq,
        });
    }

    chunks
}

#[derive(Debug, Deserialize)]
struct ServiceCursor {
    count: usize,
    hash: String,
}

enum PostChunkResult {
    Accepted,
    Conflict(ServiceCursor),
}

async fn post_chunk(
    client: &reqwest::Client,
    store_url: &str,
    meta: &CaptureMeta,
    created: &str,
    cursor_count: usize,
    cursor_hash: &str,
    chunk: &DeltaChunk,
) -> Result<PostChunkResult, String> {
    // Fail-closed: upload every referenced asset BEFORE posting `/intake/session`.
    if !chunk.assets.is_empty() {
        let refs: Vec<&AssetUpload> = chunk.assets.iter().collect();
        upload_assets(client, store_url, &refs).await?;
    }
    let body = json!({
        "writer": crate::memory::PIONEER_LABEL,
        "session": meta.store_id,
        "external_id": meta.external_id,
        "source": meta.source,
        "title": meta.title,
        "project": meta.project,
        "created": created,
        "is_subagent": meta.is_subagent,
        "kind": meta.kind,
        "parent": meta.parent,
        "forked_from": meta.forked_from,
        "cursor": {
            "count": cursor_count,
            "hash": cursor_hash,
        },
        "from": chunk.from,
        "messages": chunk.messages,
        "after": chunk.after_hash,
    });
    let url = format!("{}/intake/session", store_url.trim_end_matches('/'));
    let payload = serde_json::to_string(&body).map_err(|e| format!("serialize /intake/session body: {e}"))?;
    let resp = client
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(payload)
        .send()
        .await
        .map_err(|e| format!("POST /intake/session ({}): {e}", meta.store_id))?;
    let status = resp.status();
    if status.is_success() {
        return Ok(PostChunkResult::Accepted);
    }
    let text = resp.text().await.unwrap_or_default();
    if status.as_u16() == 409 {
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("parse 409 body: {e} ({text})"))?;
        let sc = v
            .get("detail")
            .and_then(|d| d.get("service_cursor"))
            .or_else(|| v.get("service_cursor"))
            .and_then(|c| serde_json::from_value::<ServiceCursor>(c.clone()).ok())
            .ok_or_else(|| format!("409 Conflict missing service_cursor: {v}"))?;
        return Ok(PostChunkResult::Conflict(sc));
    }
    Err(format!("POST /intake/session ({}) HTTP {}: {}", meta.store_id, status.as_u16(), text.trim()))
}

/// Capture newly appended turns of `meta.transcript_key` incrementally (`O(delta)`) into Datalake.
///
/// Caller MUST hold `HostState::send_lock(&memory_capture::lock_key(&lock_target))`.
pub async fn capture_transcript(
    store_url: &str,
    state_dir: &Path,
    transcripts: &Transcripts,
    meta: &CaptureMeta,
) -> Result<CaptureOutcome, String> {
    capture_transcript_with_budget(store_url, state_dir, transcripts, meta, MAX_DELTA_BYTES).await
}

pub async fn capture_transcript_with_budget(
    store_url: &str,
    state_dir: &Path,
    transcripts: &Transcripts,
    meta: &CaptureMeta,
    max_delta_bytes: usize,
) -> Result<CaptureOutcome, String> {
    let client = http_client()?;
    let kept = Kept::under(state_dir);
    let mut cur = load_cursor(state_dir, &meta.session_id, &meta.store_id, &meta.external_id);

    let (lines, _file_len, was_truncated) = transcripts
        .read_from_offset(&meta.transcript_key, cur.byte_offset)
        .map_err(|e| format!("read transcript {}: {e}", meta.transcript_key))?;

    if was_truncated {
        // Transcript shrank (e.g., rewound in place): reconcile cleanly from offset 0 against
        // Datalake's live cursor so `delete_from` trims the truncated tail.
        let service_cursor = fetch_service_cursor(&client, store_url, &meta.store_id)
            .await
            .unwrap_or(ServiceCursor { count: cur.sent_msg_count, hash: cur.chain_hash.clone() });
        return reconcile_from_zero(
            &client,
            store_url,
            state_dir,
            transcripts,
            &kept,
            meta,
            &mut cur,
            service_cursor,
            max_delta_bytes,
        )
        .await;
    }

    if lines.is_empty() {
        return Ok(CaptureOutcome::UpToDate);
    }

    let slice = normalize_lines_with_roles(&lines, &meta.session_id, &kept, meta.flush_eof, meta.structured_roles);
    if slice.committed_offset == 0 {
        // No complete turn boundary yet (active streaming turn with `flush_eof == false`).
        return Ok(CaptureOutcome::UpToDate);
    }
    if cur.created.is_empty() {
        if let Some(ts) = &slice.first_live_ts {
            cur.created = ts.clone();
        }
    }
    if slice.messages.is_empty() {
        // Only bookkeeping / non-message lines past a completed boundary: advance byte_offset cleanly.
        cur.byte_offset = slice.committed_offset;
        cur.last_transcript_seq = slice.last_transcript_seq;
        save_cursor(state_dir, &cur)?;
        return Ok(CaptureOutcome::UpToDate);
    }

    let chunks = build_chunks(
        meta,
        &cur.created,
        cur.sent_msg_count,
        &cur.chain_hash,
        &slice.messages,
        slice.committed_offset,
        slice.last_transcript_seq,
        max_delta_bytes,
    );

    let mut sent_messages = 0usize;
    let mut sent_chunks = 0usize;
    for chunk in &chunks {
        match post_chunk(&client, store_url, meta, &cur.created, cur.sent_msg_count, &cur.chain_hash, chunk).await? {
            PostChunkResult::Accepted => {
                cur.sent_msg_count = chunk.after_count;
                cur.chain_hash = chunk.after_hash.clone();
                cur.byte_offset = chunk.end_offset;
                cur.last_transcript_seq = chunk.last_transcript_seq;
                save_cursor(state_dir, &cur)?;
                sent_messages += chunk.messages.len();
                sent_chunks += 1;
            }
            PostChunkResult::Conflict(service_cursor) => {
                // Bounded single-retry conflict reconciliation from offset 0.
                return reconcile_from_zero(
                    &client,
                    store_url,
                    state_dir,
                    transcripts,
                    &kept,
                    meta,
                    &mut cur,
                    service_cursor,
                    max_delta_bytes,
                )
                .await;
            }
        }
    }

    Ok(CaptureOutcome::Sent { messages: sent_messages, chunks: sent_chunks, count: cur.sent_msg_count })
}

async fn fetch_service_cursor(client: &reqwest::Client, store_url: &str, store_id: &str) -> Result<ServiceCursor, String> {
    let url = format!("{}/sessions/{}/cursor", store_url.trim_end_matches('/'), url_encode(store_id));
    let resp = client.get(&url).send().await.map_err(|e| e.to_string())?;
    if resp.status().as_u16() == 404 {
        return Ok(ServiceCursor { count: 0, hash: h0() });
    }
    if !resp.status().is_success() {
        return Err(format!("GET cursor HTTP {}", resp.status().as_u16()));
    }
    let text = resp.text().await.map_err(|e| e.to_string())?;
    serde_json::from_str::<ServiceCursor>(&text).map_err(|e| format!("parse cursor json: {e}"))
}

/// Bounded single-retry reconciliation against `service_cursor`:
/// - Reads `<transcript_key>.jsonl` once from byte 0 up to the `flush_eof` boundary.
/// - Computes `h_0..h_M` over all normalized messages.
/// - If `service_cursor.count <= M && h[service_cursor.count] == service_cursor.hash`:
///   resumes chunked `<= 1 MiB` posting from `from = service_cursor.count`.
/// - Else (diverged prefix / rewind):
///   sends a truncate-reset first chunk (`cursor = service_cursor`, `from = 0`), then appends any
///   remaining `<= 1 MiB` chunks sequentially from the updated cursor.
/// - Never retries a second `409 Conflict` (prevents infinite loops).
#[allow(clippy::too_many_arguments)]
async fn reconcile_from_zero(
    client: &reqwest::Client,
    store_url: &str,
    state_dir: &Path,
    transcripts: &Transcripts,
    kept: &Kept,
    meta: &CaptureMeta,
    cur: &mut LiveCursor,
    service_cursor: ServiceCursor,
    max_delta_bytes: usize,
) -> Result<CaptureOutcome, String> {
    let (all_lines, _, _) = transcripts
        .read_from_offset(&meta.transcript_key, 0)
        .map_err(|e| format!("reconcile read {}: {e}", meta.transcript_key))?;
    let slice = normalize_lines_with_roles(&all_lines, &meta.session_id, kept, meta.flush_eof, meta.structured_roles);

    let created = slice
        .first_live_ts
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| cur.created.clone());
    cur.created = created.clone();

    // Build full chain h_0..h_M.
    let mut chain = Vec::with_capacity(slice.messages.len() + 1);
    chain.push(h0());
    for m in &slice.messages {
        let next = step_hash(chain.last().unwrap(), &m.role, &m.kind, &m.text);
        chain.push(next);
    }

    let prefix_matches = service_cursor.count <= slice.messages.len()
        && chain[service_cursor.count] == service_cursor.hash;

    if prefix_matches && service_cursor.count == slice.messages.len() {
        // Service is already caught up to the exact same messages & hash!
        cur.sent_msg_count = service_cursor.count;
        cur.chain_hash = service_cursor.hash;
        cur.byte_offset = slice.committed_offset;
        cur.last_transcript_seq = slice.last_transcript_seq;
        save_cursor(state_dir, cur)?;
        return Ok(CaptureOutcome::UpToDate);
    }

    let (start_from, start_hash, to_send) = if prefix_matches {
        (service_cursor.count, service_cursor.hash.clone(), &slice.messages[service_cursor.count..])
    } else {
        (0usize, h0(), &slice.messages[..])
    };

    // Handle truncating all the way down to 0 messages cleanly if the rewound transcript is now empty.
    if to_send.is_empty() && !prefix_matches {
        let empty_chunk = DeltaChunk {
            from: 0,
            messages: Vec::new(),
            assets: Vec::new(),
            after_hash: h0(),
            after_count: 0,
            end_offset: slice.committed_offset,
            last_transcript_seq: slice.last_transcript_seq,
        };
        match post_chunk(
            client,
            store_url,
            meta,
            &created,
            service_cursor.count,
            &service_cursor.hash,
            &empty_chunk,
        )
        .await?
        {
            PostChunkResult::Accepted => {
                cur.sent_msg_count = 0;
                cur.chain_hash = h0();
                cur.byte_offset = slice.committed_offset;
                cur.last_transcript_seq = slice.last_transcript_seq;
                save_cursor(state_dir, cur)?;
                return Ok(CaptureOutcome::Sent { messages: 0, chunks: 1, count: 0 });
            }
            PostChunkResult::Conflict(sc) => {
                return Err(format!("POST /intake/session ({}) repeated 409 Conflict during reconciliation (service holds {})", meta.store_id, sc.count));
            }
        }
    }

    let chunks = build_chunks(
        meta,
        &created,
        start_from,
        &start_hash,
        to_send,
        slice.committed_offset,
        slice.last_transcript_seq,
        max_delta_bytes,
    );

    let mut cur_count = service_cursor.count;
    let mut cur_hash = service_cursor.hash;
    let mut sent_messages = 0usize;
    let mut sent_chunks = 0usize;

    for chunk in &chunks {
        match post_chunk(client, store_url, meta, &created, cur_count, &cur_hash, chunk).await? {
            PostChunkResult::Accepted => {
                cur_count = chunk.after_count;
                cur_hash = chunk.after_hash.clone();
                cur.sent_msg_count = cur_count;
                cur.chain_hash = cur_hash.clone();
                cur.byte_offset = chunk.end_offset;
                cur.last_transcript_seq = chunk.last_transcript_seq;
                save_cursor(state_dir, cur)?;
                sent_messages += chunk.messages.len();
                sent_chunks += 1;
            }
            PostChunkResult::Conflict(sc) => {
                return Err(format!(
                    "POST /intake/session ({}) repeated 409 Conflict during reconciliation (service holds {})",
                    meta.store_id, sc.count
                ));
            }
        }
    }

    Ok(CaptureOutcome::Sent { messages: sent_messages, chunks: sent_chunks, count: cur.sent_msg_count })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use agent_client_protocol_schema::v1::{
        ContentBlock, ContentChunk, SessionId, SessionNotification, SessionUpdate, StopReason,
        TextContent, ToolCall, ToolCallId, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
    };
    use axum::{
        Router,
        body::Bytes,
        extract::{Path as AxumPath, Query, State},
        http::StatusCode,
        response::IntoResponse,
        routing::{get, post},
    };

    #[derive(Default)]
    struct MockSessionState {
        messages: Vec<Value>,
        hash: String,
        last_external_id: String,
        last_source: String,
        last_writer: String,
    }

    #[derive(Default)]
    struct MockStoreState {
        sessions: HashMap<String, MockSessionState>,
        session_posts: Vec<Value>,
        asset_posts: Vec<(String, Vec<u8>)>,
        fail_assets: bool,
        always_409: bool,
    }

    async fn mock_intake_asset(
        State(st): State<Arc<Mutex<MockStoreState>>>,
        Query(q): Query<HashMap<String, String>>,
        body: Bytes,
    ) -> impl IntoResponse {
        let mut s = st.lock().unwrap();
        if s.fail_assets {
            return (StatusCode::INTERNAL_SERVER_ERROR, "asset store down".to_owned());
        }
        let kind = q.get("kind").cloned().unwrap_or_default();
        let sha = super::super::normalize::sha256_hex(&body);
        s.asset_posts.push((kind, body.to_vec()));
        (StatusCode::OK, json!({ "sha256": sha }).to_string())
    }

    async fn mock_get_cursor(
        State(st): State<Arc<Mutex<MockStoreState>>>,
        AxumPath(id): AxumPath<String>,
    ) -> impl IntoResponse {
        let s = st.lock().unwrap();
        match s.sessions.get(&id) {
            Some(sess) => (
                StatusCode::OK,
                json!({ "count": sess.messages.len(), "hash": sess.hash }).to_string(),
            ),
            None => (StatusCode::NOT_FOUND, "not found".to_owned()),
        }
    }

    async fn mock_intake_session(
        State(st): State<Arc<Mutex<MockStoreState>>>,
        body: Bytes,
    ) -> impl IntoResponse {
        // Mirror Datalake's real Axum 2 MiB default body cap.
        if body.len() > 2 * 1024 * 1024 {
            return (StatusCode::PAYLOAD_TOO_LARGE, "payload exceeds 2 MiB".to_owned());
        }
        let v: Value = match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => return (StatusCode::BAD_REQUEST, format!("bad json: {e}")),
        };
        let mut s = st.lock().unwrap();
        s.session_posts.push(v.clone());

        let id = v["session"].as_str().unwrap_or("").to_owned();
        let cursor_count = v["cursor"]["count"].as_u64().unwrap_or(0) as usize;
        let cursor_hash = v["cursor"]["hash"].as_str().unwrap_or("").to_owned();
        let from = v["from"].as_u64().unwrap_or(0) as usize;
        let after = v["after"].as_str().unwrap_or("").to_owned();
        let msgs = v["messages"].as_array().cloned().unwrap_or_default();

        let always_409 = s.always_409;
        let sess = s.sessions.entry(id.clone()).or_insert_with(|| MockSessionState {
            messages: Vec::new(),
            hash: h0(),
            ..Default::default()
        });

        if always_409 || sess.messages.len() != cursor_count || sess.hash != cursor_hash {
            return (
                StatusCode::CONFLICT,
                json!({
                    "error": "cursor_mismatch",
                    "detail": {
                        "service_cursor": {
                            "count": sess.messages.len(),
                            "hash": sess.hash,
                        }
                    }
                })
                .to_string(),
            );
        }

        // Apply delta (truncate to `from`, append `msgs`, verify hash chain matches `after`).
        if from > sess.messages.len() {
            return (StatusCode::BAD_REQUEST, "from > len".to_owned());
        }
        sess.messages.truncate(from);
        let mut running_hash = h0();
        for m in &sess.messages {
            running_hash = step_hash(
                &running_hash,
                m["role"].as_str().unwrap_or(""),
                m["kind"].as_str().unwrap_or(""),
                m["text"].as_str().unwrap_or(""),
            );
        }
        for m in &msgs {
            running_hash = step_hash(
                &running_hash,
                m["role"].as_str().unwrap_or(""),
                m["kind"].as_str().unwrap_or(""),
                m["text"].as_str().unwrap_or(""),
            );
            sess.messages.push(m.clone());
        }
        if running_hash != after {
            return (StatusCode::BAD_REQUEST, format!("hash mismatch: {running_hash} != {after}"));
        }
        sess.hash = running_hash;
        sess.last_external_id = v["external_id"].as_str().unwrap_or("").to_owned();
        sess.last_source = v["source"].as_str().unwrap_or("").to_owned();
        sess.last_writer = v["writer"].as_str().unwrap_or("").to_owned();
        (StatusCode::OK, json!({ "ok": true, "count": sess.messages.len() }).to_string())
    }

    async fn start_mock_store() -> (String, Arc<Mutex<MockStoreState>>) {
        let state = Arc::new(Mutex::new(MockStoreState::default()));
        let app = Router::new()
            .route("/intake/asset", post(mock_intake_asset))
            .route("/intake/session", post(mock_intake_session))
            .route("/sessions/{id}/cursor", get(mock_get_cursor))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), state)
    }

    fn temp_state_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pioneer-memcap-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn user_notif(sid: &str, text: &str) -> SessionNotification {
        SessionNotification::new(
            SessionId::new(sid),
            SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(text)))),
        )
    }

    fn agent_notif(sid: &str, text: &str) -> SessionNotification {
        SessionNotification::new(
            SessionId::new(sid),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(text)))),
        )
    }

    fn thought_notif(sid: &str, text: &str) -> SessionNotification {
        SessionNotification::new(
            SessionId::new(sid),
            SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(text)))),
        )
    }

    fn base_meta(sid: &str) -> CaptureMeta {
        CaptureMeta {
            store_id: sid.to_owned(),
            transcript_key: sid.to_owned(),
            session_id: sid.to_owned(),
            external_id: "ext-wire-123".to_owned(),
            source: "pioneer".to_owned(),
            title: "Test Chat".to_owned(),
            project: "/tmp/proj".to_owned(),
            kind: "conversation".to_owned(),
            parent: String::new(),
            is_subagent: false,
            forked_from: String::new(),
            flush_eof: false,
            structured_roles: false,
        }
    }

    #[tokio::test]
    async fn incremental_multiturn_capture_honest_timestamps_and_canonical_contract() {
        let (store_url, store) = start_mock_store().await;
        let state = temp_state_dir("multiturn");
        let tr = Transcripts::new(state.join("transcripts"));
        let sid = "pio_11111111-2222-4333-8444-555555555555";
        let meta = base_meta(sid);

        // Turn 1: user, thinking, tool_call, tool result, assistant response, turn_end.
        tr.update_at(&user_notif(sid, "hello world"), Some("2026-12-14T10:00:00Z".into()));
        tr.record_at(&thought_notif(sid, "pondering..."), Some("2026-12-14T10:00:01Z".into()));
        let mut tc = ToolCall::new(ToolCallId::new("tc-1"), "Run ls");
        tc.raw_input = Some(json!({ "command": "ls" }));
        tr.record_at(&SessionNotification::new(SessionId::new(sid), SessionUpdate::ToolCall(tc)), Some("2026-12-14T10:00:02Z".into()));
        let mut tuf = ToolCallUpdateFields::new();
        tuf.status = Some(ToolCallStatus::Completed);
        tuf.raw_output = Some(json!({ "stdout": "README.md\n" }));
        tr.record_at(
            &SessionNotification::new(SessionId::new(sid), SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(ToolCallId::new("tc-1"), tuf))),
            Some("2026-12-14T10:00:03Z".into()),
        );
        tr.record_at(&agent_notif(sid, "Found README.md"), Some("2026-12-14T10:00:04Z".into()));
        tr.turn_end(sid, StopReason::EndTurn);

        assert!(needs_catchup(&state, &tr, sid, sid));
        let out1 = capture_transcript(&store_url, &state, &tr, &meta).await.unwrap();
        assert_eq!(out1, CaptureOutcome::Sent { messages: 5, chunks: 1, count: 5 });
        assert!(!needs_catchup(&state, &tr, sid, sid));

        // Second call with no new bytes -> O(1) UpToDate, zero new HTTP posts.
        let out_noop = capture_transcript(&store_url, &state, &tr, &meta).await.unwrap();
        assert_eq!(out_noop, CaptureOutcome::UpToDate);
        assert_eq!(store.lock().unwrap().session_posts.len(), 1);

        // Verify canonical (role, kind) pairs (specifically ("tool", "result")), external_id, writer, and timestamps.
        {
            let st = store.lock().unwrap();
            let sess = st.sessions.get(sid).unwrap();
            assert_eq!(sess.last_external_id, "ext-wire-123");
            assert_eq!(sess.last_source, "pioneer");
            assert_eq!(sess.last_writer, "pioneer");
            let pairs: Vec<(&str, &str)> = sess
                .messages
                .iter()
                .map(|m| (m["role"].as_str().unwrap(), m["kind"].as_str().unwrap()))
                .collect();
            assert_eq!(
                pairs,
                vec![
                    ("user", "message"),
                    ("assistant", "thinking"),
                    ("assistant", "tool_call"),
                    ("tool", "result"),
                    ("assistant", "response"),
                ]
            );
            assert_eq!(sess.messages[0]["ts"].as_str(), Some("2026-12-14T10:00:00Z"));
            assert_eq!(sess.messages[4]["ts"].as_str(), Some("2026-12-14T10:00:04Z"));
        }

        // Turn 2: append only Turn 2 -> verify incremental delta sends ONLY Turn 2 (from=5, 2 messages).
        tr.update_at(&user_notif(sid, "second turn"), Some("2026-12-14T10:05:00Z".into()));
        tr.record_at(&agent_notif(sid, "second reply"), Some("2026-12-14T10:05:01Z".into()));
        tr.turn_end(sid, StopReason::EndTurn);

        let out2 = capture_transcript(&store_url, &state, &tr, &meta).await.unwrap();
        assert_eq!(out2, CaptureOutcome::Sent { messages: 2, chunks: 1, count: 7 });
        {
            let st = store.lock().unwrap();
            assert_eq!(st.session_posts.len(), 2);
            assert_eq!(st.session_posts[1]["from"].as_u64(), Some(5));
            assert_eq!(st.session_posts[1]["messages"].as_array().unwrap().len(), 2);
            assert_eq!(st.sessions.get(sid).unwrap().messages.len(), 7);
        }

        let _ = std::fs::remove_dir_all(&state);
    }

    #[tokio::test]
    async fn undated_replay_keeps_empty_ts_and_live_turn_keeps_real_utc_ts() {
        let (store_url, store) = start_mock_store().await;
        let state = temp_state_dir("replay-ts");
        let tr = Transcripts::new(state.join("transcripts"));
        let sid = "pio_22222222-2222-4333-8444-555555555555";
        let meta = base_meta(sid);

        // Undated replay lines (at = None, no synthetic agentChat.at).
        tr.record_at(&user_notif(sid, "old prompt"), None);
        tr.record_at(&agent_notif(sid, "old answer"), None);
        tr.turn_end(sid, StopReason::EndTurn);
        // Subsequent live turn with real UTC timestamp.
        tr.update_at(&user_notif(sid, "live prompt"), Some("2026-12-14T12:00:00Z".into()));
        tr.record_at(&agent_notif(sid, "live answer"), Some("2026-12-14T12:00:02Z".into()));
        tr.turn_end(sid, StopReason::EndTurn);

        let out = capture_transcript(&store_url, &state, &tr, &meta).await.unwrap();
        assert_eq!(out, CaptureOutcome::Sent { messages: 4, chunks: 1, count: 4 });
        let st = store.lock().unwrap();
        let msgs = &st.sessions.get(sid).unwrap().messages;
        assert_eq!(msgs[0]["ts"].as_str(), Some(""));
        assert_eq!(msgs[1]["ts"].as_str(), Some(""));
        assert_eq!(msgs[2]["ts"].as_str(), Some("2026-12-14T12:00:00Z"));
        assert_eq!(msgs[3]["ts"].as_str(), Some("2026-12-14T12:00:02Z"));

        let _ = std::fs::remove_dir_all(&state);
    }

    #[tokio::test]
    async fn asset_extraction_is_fail_closed_and_emits_zero_base64_in_session_text() {
        let (store_url, store) = start_mock_store().await;
        let state = temp_state_dir("assets");
        std::fs::create_dir_all(state.join("images")).unwrap();
        let shot_bytes = b"\x89PNG\r\n\x1a\nFAKE_SCREENSHOT_BYTES".to_vec();
        std::fs::write(state.join("images").join("shot.png"), &shot_bytes).unwrap();
        let expected_sha = super::super::normalize::sha256_hex(&shot_bytes);

        let tr = Transcripts::new(state.join("transcripts"));
        let sid = "pio_33333333-2222-4333-8444-555555555555";
        let meta = base_meta(sid);

        tr.update_at(&user_notif(sid, "take a screenshot"), Some("2026-12-14T11:00:00Z".into()));
        let mut tuf = ToolCallUpdateFields::new();
        tuf.status = Some(ToolCallStatus::Completed);
        // Lifted tool image on disk (`_agentChat.file`), NOT restored into base64!
        tuf.raw_output = Some(json!({
            "type": "image",
            "mimeType": "image/png",
            wire::shows::OUT_KEY: { "file": "shot.png" }
        }));
        tr.record_at(
            &SessionNotification::new(SessionId::new(sid), SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(ToolCallId::new("tc-img"), tuf))),
            Some("2026-12-14T11:00:01Z".into()),
        );
        tr.turn_end(sid, StopReason::EndTurn);

        // 1. Fail-closed: asset upload fails -> /intake/session NOT called, cursor NOT written.
        store.lock().unwrap().fail_assets = true;
        let err = capture_transcript(&store_url, &state, &tr, &meta).await.unwrap_err();
        assert!(err.contains("500"), "unexpected err: {err}");
        assert_eq!(store.lock().unwrap().session_posts.len(), 0);
        assert!(!cursor_path(&state, sid).exists());

        // 2. Asset store recovers -> asset uploaded, text carries [image sha256:<hex>] and zero base64.
        store.lock().unwrap().fail_assets = false;
        let out = capture_transcript(&store_url, &state, &tr, &meta).await.unwrap();
        assert_eq!(out, CaptureOutcome::Sent { messages: 2, chunks: 1, count: 2 });
        let st = store.lock().unwrap();
        assert_eq!(st.asset_posts.len(), 1);
        assert_eq!(st.asset_posts[0].0, "image");
        assert_eq!(st.asset_posts[0].1, shot_bytes);
        let tool_text = st.sessions.get(sid).unwrap().messages[1]["text"].as_str().unwrap();
        assert!(tool_text.contains(&format!("[image sha256:{expected_sha}]")), "got: {tool_text}");
        assert!(!tool_text.contains("data:image"), "base64 leaked into tool text");

        let _ = std::fs::remove_dir_all(&state);
    }

    #[tokio::test]
    async fn chunking_respects_budget_and_enforces_single_message_ceiling() {
        let (store_url, store) = start_mock_store().await;
        let state = temp_state_dir("chunking");
        let tr = Transcripts::new(state.join("transcripts"));
        let sid = "pio_44444444-2222-4333-8444-555555555555";
        let meta = base_meta(sid);

        // Part A: 6 distinct messages with a tight 600-byte chunk budget -> multiple sequential chunks.
        for i in 0..3 {
            tr.update_at(&user_notif(sid, &format!("user-{i}-{}", "x".repeat(120))), Some("2026-12-14T11:00:00Z".into()));
            tr.record_at(&agent_notif(sid, &format!("reply-{i}-{}", "y".repeat(120))), Some("2026-12-14T11:00:01Z".into()));
        }
        tr.turn_end(sid, StopReason::EndTurn);

        let out = capture_transcript_with_budget(&store_url, &state, &tr, &meta, 600).await.unwrap();
        match out {
            CaptureOutcome::Sent { messages, chunks, count } => {
                assert_eq!(messages, 6);
                assert_eq!(count, 6);
                assert!(chunks >= 2, "expected multiple chunks under 600B budget, got {chunks}");
            }
            other => panic!("expected Sent, got {other:?}"),
        }

        // Part B: single giant messages (plain ASCII, 2x-escaped quotes, and 6x-escaped control
        // bytes) are deterministically capped by JSON-serialized byte length (<= 950 KB) and
        // accepted cleanly under Axum's 2 MiB `/intake/session` body cap (zero HTTP 413).
        let giant_plain = "A".repeat(1_600_000);
        let giant_quotes = "\"".repeat(1_200_000);
        let giant_ctrls = "\x01".repeat(400_000);
        for (idx, payload) in [giant_plain, giant_quotes, giant_ctrls].into_iter().enumerate() {
            tr.update_at(&user_notif(sid, &payload), Some("2026-12-14T11:05:00Z".into()));
            tr.turn_end(sid, StopReason::EndTurn);
            let out_g = capture_transcript(&store_url, &state, &tr, &meta).await.unwrap();
            assert_eq!(out_g, CaptureOutcome::Sent { messages: 1, chunks: 1, count: 7 + idx });
            let st = store.lock().unwrap();
            let last_text = st.sessions.get(sid).unwrap().messages.last().unwrap()["text"].as_str().unwrap();
            assert!(
                serde_json::to_string(last_text).unwrap().len() <= super::super::normalize::MAX_SINGLE_MSG_JSON_BYTES,
                "escaped JSON len exceeded ceiling on case {idx}"
            );
            assert!(last_text.contains("[truncated"));
        }

        let _ = std::fs::remove_dir_all(&state);
    }

    #[tokio::test]
    async fn conflict_409_matching_prefix_resume_diverged_rewind_reset_and_bounded_retry() {
        let (store_url, store) = start_mock_store().await;
        let state = temp_state_dir("reconcile");
        let tr = Transcripts::new(state.join("transcripts"));
        let sid = "pio_55555555-2222-4333-8444-555555555555";
        let meta = base_meta(sid);

        // Turn 1 captured cleanly.
        tr.update_at(&user_notif(sid, "turn 1"), Some("2026-12-14T12:00:00Z".into()));
        tr.record_at(&agent_notif(sid, "reply 1"), Some("2026-12-14T12:00:01Z".into()));
        tr.turn_end(sid, StopReason::EndTurn);
        capture_transcript(&store_url, &state, &tr, &meta).await.unwrap();

        // Turn 2 appended, then delete local cursor file to force a 409 Conflict with matching prefix!
        tr.update_at(&user_notif(sid, "turn 2"), Some("2026-12-14T12:01:00Z".into()));
        tr.record_at(&agent_notif(sid, "reply 2"), Some("2026-12-14T12:01:01Z".into()));
        tr.turn_end(sid, StopReason::EndTurn);
        std::fs::remove_file(cursor_path(&state, sid)).unwrap();

        let res_resume = capture_transcript(&store_url, &state, &tr, &meta).await.unwrap();
        // Should resume from service_cursor.count = 2 and send ONLY the 2 new messages!
        assert_eq!(res_resume, CaptureOutcome::Sent { messages: 2, chunks: 1, count: 4 });
        assert_eq!(store.lock().unwrap().sessions.get(sid).unwrap().messages.len(), 4);

        // Rewind: truncate transcript to shorter diverged content -> client detects truncation,
        // sends truncate-reset (`from = 0`) with server's cursor, and server converges cleanly!
        std::fs::remove_file(tr.path(sid)).unwrap();
        tr.update_at(&user_notif(sid, "rewound turn 1"), Some("2026-12-14T12:02:00Z".into()));
        tr.record_at(&agent_notif(sid, "rewound reply 1"), Some("2026-12-14T12:02:01Z".into()));
        tr.turn_end(sid, StopReason::EndTurn);

        let res_rewind = capture_transcript(&store_url, &state, &tr, &meta).await.unwrap();
        assert_eq!(res_rewind, CaptureOutcome::Sent { messages: 2, chunks: 1, count: 2 });
        {
            let st = store.lock().unwrap();
            let msgs = &st.sessions.get(sid).unwrap().messages;
            assert_eq!(msgs.len(), 2);
            assert_eq!(msgs[0]["text"].as_str(), Some("rewound turn 1"));
        }

        // Permanent 409 -> bounded single retry, returns Err instead of looping forever.
        store.lock().unwrap().always_409 = true;
        tr.update_at(&user_notif(sid, "turn 3"), Some("2026-12-14T12:03:00Z".into()));
        tr.turn_end(sid, StopReason::EndTurn);
        let posts_before = store.lock().unwrap().session_posts.len();
        let err = capture_transcript(&store_url, &state, &tr, &meta).await.unwrap_err();
        assert!(err.contains("repeated 409"), "expected bounded 409 err, got: {err}");
        let posts_after = store.lock().unwrap().session_posts.len();
        assert_eq!(posts_after - posts_before, 2, "must attempt at most 1 initial + 1 reconciliation post");

        let _ = std::fs::remove_dir_all(&state);
    }

    #[tokio::test]
    async fn flush_eof_holds_streaming_turn_and_flushes_quiescent_transcript() {
        let (store_url, store) = start_mock_store().await;
        let state = temp_state_dir("flusheof");
        let tr = Transcripts::new(state.join("transcripts"));
        let sid = "pio_66666666-2222-4333-8444-555555555555";
        let mut meta = base_meta(sid);

        // Streaming turn with NO turn_end yet.
        tr.update_at(&user_notif(sid, "still streaming"), Some("2026-12-14T12:10:00Z".into()));
        tr.record_at(&agent_notif(sid, "partial output..."), Some("2026-12-14T12:10:01Z".into()));

        // flush_eof = false: hold back until turn_end, zero HTTP calls.
        meta.flush_eof = false;
        assert_eq!(capture_transcript(&store_url, &state, &tr, &meta).await.unwrap(), CaptureOutcome::UpToDate);
        assert_eq!(store.lock().unwrap().session_posts.len(), 0);

        // flush_eof = true (e.g. terminal sub-agent, rewind branch, or idle catch-up): flushes cleanly!
        meta.flush_eof = true;
        assert_eq!(
            capture_transcript(&store_url, &state, &tr, &meta).await.unwrap(),
            CaptureOutcome::Sent { messages: 2, chunks: 1, count: 2 }
        );
        assert_eq!(store.lock().unwrap().session_posts.len(), 1);

        let _ = std::fs::remove_dir_all(&state);
    }

    /// Flipping `memory-structured-roles` ON for an existing `pio_*` session whose earlier
    /// mail/task-notification rows were stored as `("user", "message")` works cleanly on
    /// incremental append AND cleanly truncate-resets via `reconcile_from_zero` on `409` conflict.
    #[tokio::test]
    async fn reconcile_from_zero_converges_cleanly_across_structured_roles_flip() {
        let (store_url, store) = start_mock_store().await;
        let state = temp_state_dir("roles_flip");
        let tr = Transcripts::new(state.join("transcripts"));
        let sid = "pio_77777777-2222-4333-8444-555555555555";

        let mail_text = "Mail for worker-alpha, from lead-alpha (Demo)\n\nfrom: lead-alpha\nto: worker-alpha\n\nShip it.\n\nFile: /data/home/user/agent-mailbox/to-worker-alpha/20260101-1200-go.md";
        let mut mail_chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(mail_text)));
        let mail_meta = wire::mail::MailMeta {
            mailbox: "worker-alpha".into(),
            file: "20260101-1200-go.md".into(),
            path: "/data/home/user/agent-mailbox/to-worker-alpha/20260101-1200-go.md".into(),
            project: Some("Demo".into()),
            header: wire::mail::MailHeader {
                from: "lead-alpha".into(),
                to: "worker-alpha".into(),
                kind: "request".into(),
                re: "-".into(),
                needs_reply: "no".into(),
                touches: "demo-app".into(),
            },
            words: "Ship it.".into(),
            sender_chat: None,
        };
        let mut m_map = serde_json::Map::new();
        m_map.insert("agentChatMail".into(), serde_json::to_value(mail_meta).unwrap());
        mail_chunk.meta = Some(m_map);
        let mail_notif = SessionNotification::new(SessionId::new(sid), SessionUpdate::UserMessageChunk(mail_chunk));

        // Turn 1 captured with structured_roles = false -> stored as ("user", "message").
        tr.update_at(&mail_notif, Some("2026-12-15T20:00:00Z".into()));
        tr.record_at(&agent_notif(sid, "on it"), Some("2026-12-15T20:00:01Z".into()));
        tr.turn_end(sid, StopReason::EndTurn);

        let mut meta = base_meta(sid);
        meta.structured_roles = false;
        assert_eq!(
            capture_transcript(&store_url, &state, &tr, &meta).await.unwrap(),
            CaptureOutcome::Sent { messages: 2, chunks: 1, count: 2 }
        );
        assert_eq!(store.lock().unwrap().sessions.get(sid).unwrap().messages[0]["role"].as_str(), Some("user"));

        // Flip structured_roles = true, append Turn 2 with a <task-notification> + human reply,
        // and drop local cursor to force 409 Conflict -> reconcile_from_zero truncate-resets cleanly!
        meta.structured_roles = true;
        tr.update_at(&user_notif(sid, "<task-notification>done</task-notification>"), Some("2026-12-15T20:01:00Z".into()));
        tr.update_at(&user_notif(sid, "looks good"), Some("2026-12-15T20:01:01Z".into()));
        tr.record_at(&agent_notif(sid, "verified"), Some("2026-12-15T20:01:02Z".into()));
        tr.turn_end(sid, StopReason::EndTurn);
        std::fs::remove_file(cursor_path(&state, sid)).unwrap();

        let res = capture_transcript(&store_url, &state, &tr, &meta).await.unwrap();
        assert_eq!(res, CaptureOutcome::Sent { messages: 5, chunks: 1, count: 5 });
        {
            let st = store.lock().unwrap();
            let sess = st.sessions.get(sid).unwrap();
            let pairs: Vec<(&str, &str)> = sess
                .messages
                .iter()
                .map(|m| (m["role"].as_str().unwrap(), m["kind"].as_str().unwrap()))
                .collect();
            assert_eq!(
                pairs,
                vec![
                    ("mail", "mail"),
                    ("assistant", "response"),
                    ("system", "task_notification"),
                    ("user", "message"),
                    ("assistant", "response"),
                ]
            );
        }

        // Subsequent capture with no new bytes is a clean O(1) UpToDate with matching chain hash.
        assert_eq!(capture_transcript(&store_url, &state, &tr, &meta).await.unwrap(), CaptureOutcome::UpToDate);

        let _ = std::fs::remove_dir_all(&state);
    }

    /// Tier 0 replacement for Playwright `store_parity` (upgraded for `uniform-memory-capture`):
    /// verifies that parent + linked subagent child chats captured via `capture_transcript` carry
    /// identical canonical roles (`user`/`assistant`/`tool`), uploaded image assets (zero inline base64),
    /// and exact `parent`/`is_subagent`/`kind`/`source` fields across harness and external agents.
    #[tokio::test]
    async fn uniform_store_parity_parent_and_subagent_child_contract() {
        let (store_url, store) = start_mock_store().await;
        let state = temp_state_dir("parity");
        let tr = Transcripts::new(state.join("transcripts"));
        let parent_sid = "pio_77777777-2222-4333-8444-555555555555";
        let child_sid = format!("{parent_sid}:sub:exp-1");

        // Parent turn with pasted PNG image + tool call + assistant answer.
        let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let img_notif = SessionNotification::new(
            SessionId::new(parent_sid),
            SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::Image(
                agent_client_protocol_schema::v1::ImageContent::new(png_b64, "image/png"),
            ))),
        );
        tr.update_at(&user_notif(parent_sid, "ask the explorer"), Some("2026-12-15T12:00:00Z".into()));
        tr.update_at(&img_notif, Some("2026-12-15T12:00:00Z".into()));
        let mut tc = ToolCall::new(ToolCallId::new("tc-exp"), "Agent");
        tc.raw_input = Some(json!({ "description": "explore", "prompt": "read README.md" }));
        tr.record_at(&SessionNotification::new(SessionId::new(parent_sid), SessionUpdate::ToolCall(tc)), Some("2026-12-15T12:00:01Z".into()));
        let mut tuf = ToolCallUpdateFields::new();
        tuf.status = Some(ToolCallStatus::Completed);
        tuf.raw_output = Some(json!({ "text": "A small folder." }));
        tr.record_at(
            &SessionNotification::new(SessionId::new(parent_sid), SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(ToolCallId::new("tc-exp"), tuf))),
            Some("2026-12-15T12:00:02Z".into()),
        );
        tr.record_at(&agent_notif(parent_sid, "The explorer says a small folder."), Some("2026-12-15T12:00:03Z".into()));
        tr.turn_end(parent_sid, StopReason::EndTurn);

        let parent_meta = base_meta(parent_sid);
        let out_parent = capture_transcript(&store_url, &state, &tr, &parent_meta).await.unwrap();
        assert!(matches!(out_parent, CaptureOutcome::Sent { messages, .. } if messages >= 4), "{out_parent:?}");

        // Linked subagent child turn.
        tr.update_at(&user_notif(&child_sid, "read README.md"), Some("2026-12-15T12:00:01Z".into()));
        tr.record_at(&agent_notif(&child_sid, "A small folder."), Some("2026-12-15T12:00:02Z".into()));
        tr.turn_end(&child_sid, StopReason::EndTurn);

        let mut child_meta = base_meta(&child_sid);
        child_meta.kind = "subagent".into();
        child_meta.parent = parent_sid.into();
        child_meta.is_subagent = true;
        child_meta.flush_eof = true;
        let out_child = capture_transcript(&store_url, &state, &tr, &child_meta).await.unwrap();
        assert_eq!(out_child, CaptureOutcome::Sent { messages: 2, chunks: 1, count: 2 });

        let st = store.lock().unwrap();
        // Image uploaded as asset, never leaked as raw base64 in session text.
        assert_eq!(st.asset_posts.len(), 1, "pasted image must upload as 1 asset");
        let p_sess = st.sessions.get(parent_sid).expect("parent stored");
        let p_roles: Vec<&str> = p_sess.messages.iter().filter_map(|m| m["role"].as_str()).collect();
        assert!(p_roles.contains(&"user") && p_roles.contains(&"assistant"), "roles: {p_roles:?}");
        assert!(p_sess.messages.iter().all(|m| !m.to_string().contains(png_b64)), "raw base64 leaked into session messages");

        // Subagent child linked to parent with is_subagent=true and kind=subagent.
        let child_post = st.session_posts.iter().find(|p| p["session"] == child_sid).expect("child post");
        assert_eq!(child_post["parent"], parent_sid);
        assert_eq!(child_post["is_subagent"], true);
        assert_eq!(child_post["kind"], "subagent");

        // Uniform source labels cover all registered agent kinds cleanly.
        for id in ["claude", "codex", "antigravity", "harness/builder"] {
            if let Some(def) = crate::agent::by_id(id) {
                assert!(!crate::memory_capture::live_source_label(def).is_empty(), "{id}");
            }
        }

        let _ = std::fs::remove_dir_all(&state);
    }
}
