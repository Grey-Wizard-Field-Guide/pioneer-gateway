//! The Session viewer's reads of the memory (group 1). The pane asks; this passes
//! the ask to the Memory Service (the Datalake Service) this instance captures to, and passes its answers
//! back as the memory gave them. Read only: GETs, and the memory's express (which asks no model).
//!
//! - **Which memory:** `PIONEER_CHAT_VIEWER_STORE` when its env file names one, else this instance's store
//!  (`memory_store.store`). Test names production's (the viewer is read only, so on test it
//!   reads production's memory and the owner judges it on his real chats; test still captures into the test
//!   store). A dev host names the dev store the way the checks do (`PIONEER_CHAT_MEMORY=on`,
//!   `DT_SERVICE=http://127.0.0.1:8112`, with `--no-memory`, so it captures nothing). An instance that names
//!   none answers so, and the pane says the chat is not in the memory, and why.
//! - **A chat's id in the memory** is the one its sends use: a harness chat's store id; a Claude or Codex
//!   chat's id as the memory client reads it from the agent's own file (the client's own `_session_id`).
//! - **Nothing is worked out here** (the owner's boundary): no cover, no fill, no token count. The
//!   only changes to an answer are the pyramid's blocks laid out from the record's own counts (one read,
//!   [`blocks_of`]), and adding each read block's own text from the memory (`GET /block`).
//! - **The store is never hammered:** the same ask on its way or answered in the last 2 s is answered once
//!   ([`Reads`]); a busy memory (503) is waited on and asked again a few times, then the pane says it is busy.
//! - **Changes:** the memory's event stream (`GET /events`), opened once the first pane has asked. Today it
//!   carries job events; a finished job naming a session is told to the pages ([`changed_session`], the one
//!  place the the memory service's own blocks event will plug in once it exists). The pane also reads again when it
//!   is opened, when it moves to another chat and when it is focused; nothing asks on a timer.

use std::{collections::HashMap, sync::Arc, time::Duration};

use serde_json::{Value, json};
use wire::{HostToPage, MemoryChanged, MemoryRequest, Shape};

use crate::server::HostState;

fn client() -> Option<reqwest::Client> {
    static C: std::sync::OnceLock<Option<reqwest::Client>> = std::sync::OnceLock::new();
    C.get_or_init(|| reqwest::Client::builder().timeout(Duration::from_secs(120)).build().ok()).clone()
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// What the viewer is told when the memory stays busy: it is busy, never that the chat has no data.
pub const BUSY: &str = "the memory is busy, try again";

/// How many times one read is sent while the memory answers busy, before the viewer is told [`BUSY`].
const BUSY_TRIES: u32 = 4;

/// One read of the memory: `Ok(None)` when it says there is no such session (404).
async fn get(store: &str, path: &str) -> Result<Option<Value>, String> {
    let c = client().ok_or("no HTTP client")?;
    let url = format!("{store}{path}");
    send(|| c.get(&url)).await
}

async fn post(store: &str, path: &str, body: &Value) -> Result<Option<Value>, String> {
    let c = client().ok_or("no HTTP client")?;
    let (url, body) = (format!("{store}{path}"), body.to_string());
    send(|| c.post(&url).header("content-type", "application/json").body(body.clone())).await
}

/// Sends a read and reads its answer. The memory gates its table-scanning routes (a few at once, a queue,
/// then `503` with `Retry-After`): a busy answer waits what it asks (at most 5 s) and sends again, up to
/// [`BUSY_TRIES`] times, then says [`BUSY`].
async fn send(make: impl Fn() -> reqwest::RequestBuilder) -> Result<Option<Value>, String> {
    let (status, v) = answer(make).await?;
    if status == 404 {
        return Ok(None);
    }
    let v = v.ok_or_else(|| "the memory's answer isn't JSON".to_owned())?;
    if (200..300).contains(&status) { Ok(Some(v)) } else { Err(v["message"].as_str().or(v["error"].as_str()).unwrap_or("the memory refused").to_owned()) }
}

/// A read's status and its JSON (`None`: not JSON), the busy answers waited out as [`send`] says.
async fn answer(make: impl Fn() -> reqwest::RequestBuilder) -> Result<(u16, Option<Value>), String> {
    let mut tries = 0;
    loop {
        tries += 1;
        let r = make().send().await.map_err(|e| format!("the memory didn't answer: {e}"))?;
        let status = r.status().as_u16();
        if status == 503 {
            if tries >= BUSY_TRIES {
                return Err(BUSY.to_owned());
            }
            let wait = r.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(1.0);
            tokio::time::sleep(Duration::from_secs_f64(wait.clamp(0.0, 5.0))).await;
            continue;
        }
        let body = r.bytes().await.map_err(|e| e.to_string())?;
        return Ok((status, serde_json::from_slice(&body).ok()));
    }
}

/// The memory's beat of one of a session's messages (`GET /sessions/:session/beat?seq=N`).
#[derive(Clone, Copy, Debug, PartialEq)]
enum BeatOf {
    /// The beat holding it.
    Beat(u64),
    /// No beat holds it, it falls in a gap between beats: the beat before the gap, as the memory names it
    /// (`beat_before`; none when the message comes before the first beat).
    NotCovered { before: Option<u64> },
    /// Anything else: not narrated that far, no run, or a memory without the route.
    Unknown,
}

async fn beat_of(store: &str, session: &str, seq: u64) -> BeatOf {
    let Some(c) = client() else { return BeatOf::Unknown };
    let url = format!("{store}/sessions/{}/beat?seq={seq}", enc(session));
    match answer(|| c.get(&url)).await {
        Ok((200, Some(v))) => v["beat"].as_u64().map(BeatOf::Beat).unwrap_or(BeatOf::Unknown),
        Ok((404, Some(v))) if v["error"] == "not_covered" => BeatOf::NotCovered { before: v["beat_before"].as_u64() },
        _ => BeatOf::Unknown,
    }
}

/// Where a fork leaves its parent, in the parent's beats, from the memory's beat of its branch point:
/// `(beat, false)` the beat holding it; `(beat, true)` in a gap, the beat before it. `None`: the memory can't say
/// (not narrated that far, before the first beat, or a memory without the route), and the line says no point.
fn fork_point(at: BeatOf) -> Option<(u64, bool)> {
    match at {
        BeatOf::Beat(beat) => Some((beat, false)),
        BeatOf::NotCovered { before } => before.map(|b| (b, true)),
        BeatOf::Unknown => None,
    }
}

/// The memory's record of a session (`GET /sessions/<id>`), or `None`.
async fn record(store: &str, session: &str) -> Result<Option<Value>, String> {
    get(store, &format!("/sessions/{}", enc(session))).await
}

/// Ids already read from a chat's file, by chat (the client's reading of a file never changes).
fn known_ids() -> &'static std::sync::Mutex<HashMap<String, String>> {
    static K: std::sync::OnceLock<std::sync::Mutex<HashMap<String, String>>> = std::sync::OnceLock::new();
    K.get_or_init(Default::default)
}

/// A Claude or Codex file's id in the memory, read exclusively via memory's public `dt id` command
/// (`crate:memory:m2`; embedded Python fallback retired by).
pub(crate) async fn file_id(mem: &crate::memory::Memory, host: &str, path: &std::path::Path) -> Result<String, String> {
    crate::memory::m2::takes(mem).await?;
    crate::memory::m2::file_id(mem, host, path).await
}

/// What the viewer says of a Claude or Codex chat whose own file is not found and that the memory it reads doesn't hold
/// either.
pub const NOT_HELD: &str = "this memory doesn't hold this conversation";

/// A chat's id in the memory: `Err` says why there is none. A Claude or Codex chat whose own file is not found (in the
/// folder it ran in) is looked up in the memory `store` by its agent's session id ([`by_uuid`]).
pub(crate) async fn chat_id(state: &Arc<HostState>, store: &str, chat: &str) -> Result<String, String> {
    if let Some(id) = known_ids().lock().unwrap().get(chat) {
        return Ok(id.clone());
    }
    let entry = state.sessions.read().await.iter().find(|e| e.session_id.0.as_ref() == chat).cloned().ok_or("not a chat of this Editor")?;
    let keeps_a_file = matches!(crate::memory::capture_of_kind(true, entry.kind), Some(crate::agent::Capture::OwnFiles { .. }));
    let id = match state.name_for(&entry).await {
        Ok(crate::memory::NameFor::Session(id)) => id,
        Ok(crate::memory::NameFor::File { host, path }) => file_id(&state.memory_store, &host, &path).await?,
        Err(_) if keeps_a_file => by_uuid(store, entry.agent_session_id().0.as_ref()).await?.ok_or(NOT_HELD)?,
        Err(why) => return Err(why),
    };
    known_ids().lock().unwrap().insert(chat.to_owned(), id.clone());
    Ok(id)
}

/// A conversation's id in the memory by its agent's own session id (`GET /sessions?q=<uuid>`): the session (not a
/// sub-agent's) whose id ends with it (Claude's `<project folder>__<uuid>`, Codex's `…-<uuid>`). `None`: not held.
async fn by_uuid(store: &str, uuid: &str) -> Result<Option<String>, String> {
    if uuid.is_empty() {
        return Ok(None);
    }
    eprintln!("memory read: a session by its id {uuid}");
    let got = get(store, &format!("/sessions?q={}", enc(uuid))).await?;
    Ok(got.as_ref().and_then(|v| pick_by_uuid(v, uuid)))
}

/// The session [`by_uuid`] picks from the memory's answer.
fn pick_by_uuid(v: &Value, uuid: &str) -> Option<String> {
    v["sessions"].as_array()?.iter().filter(|r| r["is_subagent"].as_bool() != Some(true)).filter_map(|r| r["session"].as_str()).find(|s| s.ends_with(uuid)).map(str::to_owned)
}

/// The env file's setting naming the store the viewer reads (read only), when it is not the one captured to.
pub const VIEWER_STORE: &str = "PIONEER_CHAT_VIEWER_STORE";

/// The store the viewer reads: `PIONEER_CHAT_VIEWER_STORE`, else the one this instance captures to.
pub fn viewer_store(capture: Option<&str>) -> Option<String> {
    std::env::var(VIEWER_STORE)
        .ok()
        .map(|v| v.trim().trim_end_matches('/').to_owned())
        .filter(|v| !v.is_empty())
        .or_else(|| capture.map(str::to_owned))
}

/// Why a chat the viewer looked for is not in the memory it reads: not captured there yet, and, when this
/// instance captures elsewhere (or not at all), that too.
pub fn not_in_why(viewer: &str, capture: Option<&str>) -> String {
    let name = crate::memory::store_name(Some(viewer));
    match capture {
        Some(c) if c == viewer => format!("not captured yet: {name} has no record of it"),
        Some(c) => format!(
            "not captured yet: {name} has no record of it. This Editor captures into {}; the viewer reads {name}",
            crate::memory::store_name(Some(c))
        ),
        None => format!("not captured: {name} has no record of it, and this Editor captures nothing"),
    }
}

/// How long an answer stands for the same ask (see [`Reads`]).
const SAME_ASK: Duration = Duration::from_secs(2);

type Answer = futures::future::Shared<futures::future::BoxFuture<'static, Result<Value, String>>>;

/// The guard between the panes and the memory: the viewer can never hammer the store (a pane caught
/// in a loop asked production's memory ~9,500 times in 8 minutes and it grew to 32 GB).
///
/// The rule: asks are the same when their `MemoryRequest` is equal. A same ask while one is on its way waits
/// for that one's answer (one read of the memory, however many pages ask); a same ask within [`SAME_ASK`]
/// (2 s) of that answer gets it again without reading; after that it reads again. A change the memory
/// reports ([`changed_session`]) forgets every answer, so the redraw it causes reads afresh. An error
/// stands the same 2 s, so a failing memory is not asked in a loop either.
struct Reads {
    window: Duration,
    asks: std::sync::Mutex<HashMap<String, (Answer, Arc<std::sync::OnceLock<std::time::Instant>>)>>,
}

impl Reads {
    fn new(window: Duration) -> Self {
        Reads { window, asks: Default::default() }
    }

    /// The answer to `key`: the one on its way, or the one given within the window, else `read()`'s.
    fn answer<F>(&self, key: String, read: impl FnOnce() -> F) -> Answer
    where
        F: std::future::Future<Output = Result<Value, String>> + Send + 'static,
    {
        use futures::FutureExt;
        let mut asks = self.asks.lock().unwrap();
        let now = std::time::Instant::now();
        let standing = |done: &std::sync::OnceLock<std::time::Instant>| done.get().is_none_or(|t| now.duration_since(*t) < self.window);
        asks.retain(|_, (_, done)| standing(done));
        if let Some((a, _)) = asks.get(&key) {
            return a.clone();
        }
        let done = Arc::new(std::sync::OnceLock::new());
        let d = done.clone();
        let fut = read();
        let a: Answer = async move {
            let out = fut.await;
            let _ = d.set(std::time::Instant::now());
            out
        }
        .boxed()
        .shared();
        asks.insert(key, (a.clone(), done));
        a
    }

    fn forget(&self) {
        self.asks.lock().unwrap().clear();
    }
}

fn reads() -> &'static Reads {
    static R: std::sync::OnceLock<Reads> = std::sync::OnceLock::new();
    R.get_or_init(|| Reads::new(SAME_ASK))
}

/// The pane's ask, answered with the the memory service's own JSON, through the guard ([`Reads`]).
pub async fn request(state: &Arc<HostState>, request: MemoryRequest) -> Result<Value, String> {
    let key = serde_json::to_string(&request).unwrap_or_default();
    let state = state.clone();
    reads().answer(key, move || async move { ask_memory(&state, request).await }).await
}

async fn ask_memory(state: &Arc<HostState>, request: MemoryRequest) -> Result<Value, String> {
    let capture = state.memory_store.store.clone();
    let Some(store) = viewer_store(capture.as_deref()) else {
        return Ok(json!({ "store": null, "why": "this Editor reads no memory" }));
    };
    let name = crate::memory::store_name(Some(&store));
    let why_not = not_in_why(&store, capture.as_deref());
    listen(state, &store);
    match request {
        MemoryRequest::Chat { chat } => {
            let id = match chat_id(state, &store, &chat).await {
                Ok(id) => id,
                Err(why) => return Ok(json!({ "store": name, "memory": null, "why": why, "session": null })),
            };
            eprintln!("memory read: the record of {id}");
            let rec = record(&store, &id).await?;
            let why = if rec.is_none() { Value::String(why_not) } else { Value::Null };
            Ok(json!({ "store": name, "memory": id, "session": rec, "why": why }))
        }
        MemoryRequest::Pyramid { session } => {
            eprintln!("memory read: the blocks of {session}");
            let Some(rec) = record(&store, &session).await? else {
                return Ok(json!({ "store": name, "session": null, "ranks": [], "why": why_not }));
            };
            let ranks = blocks_of(&rec);
            // A fork the memory holds: its parent's names, read once with the record, so the fork line says the
            // parent by name, never by its id in the memory.
            let origin = rec["origin"].as_str().filter(|o| !o.is_empty()).map(str::to_owned);
            let parent = match &origin {
                Some(origin) => record(&store, origin).await.ok().flatten().map(|p| names_of(&p)).unwrap_or(Value::Null),
                None => Value::Null,
            };
            // The fork point in the parent's beats, the units the pyramid and READ use.
            let at = match (&origin, rec["branch_point"].as_u64()) {
                (Some(origin), Some(seq)) => fork_point(beat_of(&store, origin, seq).await),
                _ => None,
            };
            let fork_at = at.map(|(beat, after)| json!({ "beat": beat, "after": after })).unwrap_or(Value::Null);
            Ok(json!({ "store": name, "session": rec, "ranks": ranks, "parent": parent, "fork_at": fork_at }))
        }
        MemoryRequest::Express { session, budget, shape, start, end, build_rank } => {
            eprintln!("memory read: express {session} at {budget}, {}{}{}", shape.mode(),
                match (shape, build_rank) {
                    (Shape::RankTarget, Some(r)) => format!(" r{r}"),
                    _ => String::new(),
                },
                match (start, end) {
                    (None, None) => String::new(),
                    (s, e) => format!(", beats {}-{}", s.unwrap_or(0), e.map(|e| e.to_string()).unwrap_or_default()),
                });
            let body = express_body(&session, budget, shape, start, end, build_rank);
            let Some(mut v) = post(&store, "/express", &body).await? else {
                return Ok(json!({ "store": name, "express": null }));
            };
            let ids: Vec<String> = v["cover"].as_array().map(|c| c.iter().filter_map(|b| b["id"].as_str().map(str::to_owned)).collect()).unwrap_or_default();
            // A memory that sends the whole read's text and each block's `start` in it: each block's
            // text is its slice, no second call per block. An older memory: one `GET /block` per block, as before.
            if let Some(parts) = parts_from_text(&v) {
                v["parts"] = Value::Array(parts);
                return Ok(json!({ "store": name, "express": v }));
            }
            let reads = ids.iter().map(|id| {
                let path = format!("/block?id={}", enc(id));
                let store = store.clone();
                async move { get(&store, &path).await }
            });
            let parts: Vec<Value> = ids
                .iter()
                .zip(futures::future::join_all(reads).await)
                .map(|(id, got)| json!({ "id": id, "text": got.ok().flatten().map(|b| b["text"].clone()).unwrap_or(Value::Null) }))
                .collect();
            v["parts"] = Value::Array(parts);
            Ok(json!({ "store": name, "express": v }))
        }
    }
}

/// A session's blocks, rank by rank, from its record alone (one read,; the per-rank tile reads are
/// gone): the record's latest run names each rank and how many blocks it holds, and blocks are aligned, so
/// block `seq` at rank `R` covers beats `seq*R ..= seq*R + R - 1`, the last one cut at the session's last beat
/// (partial). Checked against the tiles of every narrated session in the dev store (9,470 sessions, 1,152
/// rank rows): identical. A block missing in the middle is not in the record; the read stops at the
/// last saved piece before it, and the pane draws nothing past where the read stops.
fn blocks_of(rec: &Value) -> Vec<Value> {
    let beats = rec["beats"].as_u64().unwrap_or(0);
    let run = &rec["runs"][0];
    let Some(ranks) = run["ranks"].as_array() else { return vec![] };
    ranks
        .iter()
        .filter_map(|r| Some((r["rank"].as_u64().filter(|r| *r > 0)?, r["count"].as_u64().unwrap_or(0))))
        .map(|(r, count)| {
            let tiles: Vec<Value> = (0..count)
                .map(|seq| (seq, seq * r))
                .take_while(|(_, lo)| *lo < beats)
                .map(|(seq, lo)| json!({ "id": format!("r{r}:{seq}"), "rank": r, "seq": seq, "lo": lo, "hi": (lo + r - 1).min(beats - 1) }))
                .collect();
            json!({ "rank": r, "tiles": tiles })
        })
        .collect()
}

/// A record's names, as the memory holds them (the names the viewer shows a session by), and nothing else.
fn names_of(rec: &Value) -> Value {
    json!({ "given_title": rec["given_title"], "title": rec["title"], "memory_title": rec["memory_title"] })
}

/// The `POST /express` body, in the the memory service's own words: `mode`, and `build_rank` for rank target only
/// (the other modes ignore it, the memory's mail). Passed on as asked; nothing worked out.
fn express_body(session: &str, budget: u32, shape: Shape, start: Option<u32>, end: Option<u32>, build_rank: Option<u32>) -> Value {
    let mut body = json!({ "session": session, "budget": budget, "mode": shape.mode() });
    if let Some(s) = start {
        body["start"] = json!(s);
    }
    if let Some(e) = end {
        body["end"] = json!(e);
    }
    if let (Shape::RankTarget, Some(r)) = (shape, build_rank) {
        body["build_rank"] = json!(r);
    }
    body
}

/// Each block's text cut from the read's whole text by the `start` each cover entry carries, up to the next
/// one's (trimmed of the joins between blocks); `None` when the memory sent no text or a block has no `start`.
pub(crate) fn parts_from_text(v: &Value) -> Option<Vec<Value>> {
    let text = v["text"].as_str()?;
    let cover = v["cover"].as_array()?;
    // `start` counts characters (the the memory service's own strings), not bytes: map each to its byte position.
    let chars: Vec<usize> = cover.iter().map(|c| c["start"].as_u64().map(|s| s as usize)).collect::<Option<_>>()?;
    let mut at: Vec<usize> = text.char_indices().map(|(b, _)| b).collect();
    at.push(text.len());
    let starts: Vec<usize> = chars.iter().map(|&c| at.get(c).copied()).collect::<Option<_>>()?;
    let mut out = Vec::with_capacity(cover.len());
    for (i, c) in cover.iter().enumerate() {
        let (a, b) = (starts[i], starts.get(i + 1).copied().unwrap_or(text.len()));
        let piece = text.get(a..b.max(a))?;
        out.push(json!({ "id": c["id"], "text": piece.trim() }));
    }
    Some(out)
}

/// The one place the memory's events become "this session changed". Today: a job event that finished and
/// names its session. The the memory service's own blocks event (`blocks`: `{session, rank, why}`, asked of the memory
/// session, not there yet) plugs in here.
pub fn changed_session(event: &str, data: &Value) -> Option<String> {
    match event {
        "job" if data["status"].as_str() == Some("done") => data["session"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
        _ => None,
    }
}

/// Follow the memory's event stream, once, from the first ask on: each change it names goes to the pages.
fn listen(state: &Arc<HostState>, store: &str) {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if STARTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let (to_page, store) = (state.to_page.clone(), store.to_owned());
    tokio::spawn(async move {
        let mut wait = 2u64;
        loop {
            match follow(&store, &to_page).await {
                Ok(()) => wait = 2,
                Err(e) => eprintln!("memory: its event stream: {e}; again in {wait} s"),
            }
            tokio::time::sleep(Duration::from_secs(wait)).await;
            wait = (wait * 2).min(120);
        }
    });
}

async fn follow(store: &str, to_page: &tokio::sync::broadcast::Sender<HostToPage>) -> Result<(), String> {
    let c = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).build().map_err(|e| e.to_string())?;
    let mut r = c.get(format!("{store}/events")).send().await.map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("answered {}", r.status()));
    }
    eprintln!("memory: following its events at {store}/events");
    let mut buf = String::new();
    let (mut event, mut data) = (String::new(), String::new());
    while let Some(chunk) = r.chunk().await.map_err(|e| e.to_string())? {
        buf.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(nl) = buf.find('\n') {
            let line = buf[..nl].trim_end_matches('\r').to_owned();
            buf.drain(..=nl);
            if line.is_empty() {
                if let Some(session) = serde_json::from_str::<Value>(&data).ok().and_then(|v| changed_session(if event.is_empty() { "message" } else { &event }, &v)) {
                    reads().forget();
                    let _ = to_page.send(HostToPage::MemoryChanged(MemoryChanged { session }));
                }
                event.clear();
                data.clear();
            } else if let Some(v) = line.strip_prefix("event:") {
                event = v.trim().to_owned();
            } else if let Some(v) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(v.trim_start());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    /// A chat whose own file is not found is looked up by its agent's session id: the memory's session (never a
    /// sub-agent's) whose id ends with it; none: not held.
    #[test]
    fn a_chat_is_found_in_the_memory_by_its_session_id() {
        let u = "12345678-0000-495c-82a3-000000000001";
        let v = json!({ "total": 3, "sessions": [
            { "session": format!("-p__{u}__agent-a1"), "is_subagent": true },
            { "session": format!("-p__{u}"), "is_subagent": false },
            { "session": "-p__other", "is_subagent": false, "title": u } ] });
        assert_eq!(super::pick_by_uuid(&v, u).as_deref(), Some(format!("-p__{u}").as_str()));
        let codex = json!({ "sessions": [{ "session": format!("2026__11__13__rollout-2026-11-13T11-44-29-{u}") }] });
        assert_eq!(super::pick_by_uuid(&codex, u), Some(format!("2026__11__13__rollout-2026-11-13T11-44-29-{u}")));
        assert_eq!(super::pick_by_uuid(&json!({ "sessions": [{ "session": "-p__other", "title": u }] }), u), None);
        assert_eq!(super::pick_by_uuid(&json!({ "total": 0, "sessions": [] }), u), None);
    }

    #[test]
    fn rank_target_asks_with_its_building_rank_and_the_others_without() {
        use wire::Shape;
        let b = super::express_body("s", 8000, Shape::RankTarget, Some(64), Some(300), Some(64));
        assert_eq!(b, json!({ "session": "s", "budget": 8000, "mode": "rank_target", "build_rank": 64, "start": 64, "end": 300 }));
        let u = super::express_body("s", 3000, Shape::Uniform, None, None, Some(64));
        assert_eq!(u, json!({ "session": "s", "budget": 3000, "mode": "uniform" }));
        let r = super::express_body("s", 3000, Shape::Recent, None, Some(9), None);
        assert_eq!(r, json!({ "session": "s", "budget": 3000, "mode": "recent", "end": 9 }));
    }

    #[test]
    fn a_finished_job_naming_its_session_is_a_change_and_nothing_else_is() {
        let ev = |status: &str, session: &str| json!({ "job": "job:1", "stage": "narrate", "status": status, "session": session });
        assert_eq!(super::changed_session("job", &ev("done", "s1")).as_deref(), Some("s1"));
        assert_eq!(super::changed_session("job", &ev("running", "s1")), None);
        assert_eq!(super::changed_session("job", &ev("done", "")), None);
        assert_eq!(super::changed_session("lagged", &json!(3)), None);
    }

    /// Lock-In #4: `dtview:file_id` uses `dt id` exclusively (zero Python
    /// fallback) and returns a clear `Err(why)` when `dt` is missing or exits with status 2.
    #[tokio::test]
    async fn file_id_returns_err_when_dt_missing_or_exit_2() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("pioneer-dtview-no-py-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let sample = base.join("chat.jsonl");
        std::fs::write(&sample, "{}\n").unwrap();

        // Missing dt binary.
        let mem_missing = crate::memory::Memory {
            store: Some("http://127.0.0.1:9".into()),
            dt: base.join("does-not-exist-dt"),
            ..Default::default()
        };
        let err = super::file_id(&mem_missing, "codex", &sample).await.expect_err("missing dt must err");
        assert!(!err.is_empty(), "expected clear error for missing dt");

        // Stub dt exiting 2 (no `dt id` / `dt name` subcommand).
        let stub = base.join("dt-exit2");
        std::fs::write(&stub, "#!/bin/sh\necho 'usage: dt' >&2\nexit 2\n").unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mem_exit2 = crate::memory::Memory {
            store: Some("http://127.0.0.1:9".into()),
            dt: stub,
            ..Default::default()
        };
        let err2 = super::file_id(&mem_exit2, "codex", &sample).await.expect_err("exit-2 dt must err");
        assert!(!err2.is_empty(), "expected clear error for exit-2 dt");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn not_in_the_memory_always_says_why() {
        let (prod, test) = ("http://127.0.0.1:8701", "http://127.0.0.1:8711");
        let same = super::not_in_why(prod, Some(prod));
        assert!(same.starts_with("not captured yet: 127.0.0.1:8701"), "{same}");
        let other = super::not_in_why(prod, Some(test));
        assert!(other.contains("captures into 127.0.0.1:8711") && other.contains("the viewer reads 127.0.0.1:8701"), "{other}");
        let none = super::not_in_why(prod, None);
        assert!(none.contains("captures nothing"), "{none}");
    }

    #[test]
    fn block_texts_are_cut_from_the_read_by_character_starts() {
        let v = serde_json::json!({ "text": "é one\n\ntwo ü\n\nthree", "cover": [{ "id": "a", "start": 0 }, { "id": "b", "start": 7 }, { "id": "c", "start": 14 }] });
        let p = super::parts_from_text(&v).unwrap();
        assert_eq!(p.iter().map(|x| x["text"].as_str().unwrap().to_owned()).collect::<Vec<_>>(), vec!["é one", "two ü", "three"]);
        assert!(super::parts_from_text(&serde_json::json!({ "cover": [{ "id": "a" }] })).is_none());
    }

    /// The fork point from the memory's beat of a message: the beat holding it; in a gap, the beat before the
    /// gap ("after"); nothing when the memory can't say (not narrated, no route, or before the first beat).
    #[test]
    fn the_fork_point_is_the_parents_beat_of_its_branch_point() {
        use super::{fork_point, BeatOf};
        assert_eq!(fork_point(BeatOf::Beat(1128)), Some((1128, false)));
        assert_eq!(fork_point(BeatOf::NotCovered { before: Some(8) }), Some((8, true)));
        assert_eq!(fork_point(BeatOf::NotCovered { before: None }), None, "before the first beat");
        assert_eq!(fork_point(BeatOf::Unknown), None, "not narrated, or a memory without the route");
    }

    /// The memory's answers, read as the fork point reads them: a beat, a gap (with the beat before it, or none
    /// before the first beat), and anything else unknown. The answers as the test store gave them.
    #[tokio::test]
    async fn the_beat_route_is_read_by_its_answer() {
        use axum::{extract::Query, routing::get, Json, Router};
        use super::{beat_of, BeatOf};
        let app = Router::new().route("/sessions/{s}/beat", get(|Query(q): Query<std::collections::HashMap<String, String>>| async move {
            let seq: u64 = q["seq"].parse().unwrap();
            let gap = |b: serde_json::Value| (axum::http::StatusCode::NOT_FOUND, Json(b));
            match seq {
                10370 => (axum::http::StatusCode::OK, Json(json!({ "session": "p", "run": "r", "seq": seq, "beat": 1128, "first_seq": 10354, "last_seq": 10382 }))),
                322 => gap(json!({ "error": "not_covered", "message": "no beat covers message 322", "beat_before": 8, "beat_before_last_seq": 321, "beat_after": 9, "beat_after_first_seq": 324 })),
                0 => gap(json!({ "error": "not_covered", "message": "no beat covers message 0", "beat_after": 0, "beat_after_first_seq": 2 })),
                _ => gap(json!({ "error": "not_narrated", "message": "not narrated yet" })),
            }
        }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let store = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        assert_eq!(beat_of(&store, "p", 10370).await, BeatOf::Beat(1128));
        assert_eq!(beat_of(&store, "p", 322).await, BeatOf::NotCovered { before: Some(8) });
        assert_eq!(beat_of(&store, "p", 0).await, BeatOf::NotCovered { before: None });
        assert_eq!(beat_of(&store, "p", 99999).await, BeatOf::Unknown);
        // A memory without the route (production's,: its page answers, not JSON).
        assert_eq!(beat_of(&format!("{store}/nothing"), "p", 10370).await, BeatOf::Unknown);
    }

    #[test]
    fn a_parents_names_are_its_titles_and_nothing_else() {
        let rec = json!({ "session": "proj__12ab", "given_title": "Pioneer UX Datalake and Memory", "title": "Pioneer UX Datalake and Memory", "memory_title": "Code view", "beats": 1368, "runs": [] });
        assert_eq!(super::names_of(&rec), json!({ "given_title": "Pioneer UX Datalake and Memory", "title": "Pioneer UX Datalake and Memory", "memory_title": "Code view" }));
    }

    #[test]
    fn the_pyramid_is_drawn_from_the_record_alone() {
        // The dev store's middle check session (179 beats): its tiles, as GET /tiles gave them.
        let rec = json!({ "beats": 179, "runs": [{ "beats": 179, "ranks": [{ "rank": 4, "count": 45 }, { "rank": 16, "count": 12 }, { "rank": 64, "count": 3 }] }] });
        let b = super::blocks_of(&rec);
        let spans = |i: usize| b[i]["tiles"].as_array().unwrap().iter().map(|t| (t["seq"].as_u64().unwrap(), t["lo"].as_u64().unwrap(), t["hi"].as_u64().unwrap())).collect::<Vec<_>>();
        assert_eq!(b.iter().map(|r| r["rank"].as_u64().unwrap()).collect::<Vec<_>>(), vec![4, 16, 64]);
        assert_eq!(spans(0).len(), 45);
        assert_eq!(&spans(0)[..2], &[(0, 0, 3), (1, 4, 7)]);
        assert_eq!(spans(0)[44], (44, 176, 178));
        assert_eq!(spans(1)[11], (11, 176, 178));
        assert_eq!(spans(2), vec![(0, 0, 63), (1, 64, 127), (2, 128, 178)]);
        // Every block has its own key.
        let ids: std::collections::HashSet<_> = b.iter().flat_map(|r| r["tiles"].as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap().to_owned())).collect();
        assert_eq!(ids.len(), 45 + 12 + 3);
        // No run, no rank 0 row, nothing past the last beat.
        assert!(super::blocks_of(&json!({ "beats": 0, "runs": [] })).is_empty());
        let r = super::blocks_of(&json!({ "beats": 5, "runs": [{ "ranks": [{ "rank": 0, "count": 5 }, { "rank": 4, "count": 9 }] }] }));
        assert_eq!(r.len(), 1);
        assert_eq!(r[0]["tiles"].as_array().unwrap().len(), 2);
        assert_eq!(r[0]["tiles"][1]["hi"], 4);
    }

    /// The guard: the same ask on its way or answered within the window reads the memory once; another ask,
    /// a change the memory reports, or the window passing reads again.
    #[tokio::test]
    async fn the_same_ask_reads_the_memory_once() {
        use std::sync::{Arc, atomic::{AtomicU32, Ordering::SeqCst}};
        let guard = super::Reads::new(std::time::Duration::from_millis(300));
        let n = Arc::new(AtomicU32::new(0));
        let ask = |key: &str| {
            let n = n.clone();
            guard.answer(key.to_owned(), move || async move {
                n.fetch_add(1, SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                Ok(json!({ "n": 1 }))
            })
        };
        // A loop's worth of the same ask, all on their way at once: one read.
        let all = futures::future::join_all((0..200).map(|_| ask("blocks of p"))).await;
        assert!(all.iter().all(|a| a.is_ok()));
        assert_eq!(n.load(SeqCst), 1);
        // Asked again right after: the same answer, no read.
        ask("blocks of p").await.unwrap();
        assert_eq!(n.load(SeqCst), 1);
        // Another ask reads.
        ask("blocks of f").await.unwrap();
        assert_eq!(n.load(SeqCst), 2);
        // A change the memory reports forgets the answers.
        guard.forget();
        ask("blocks of p").await.unwrap();
        assert_eq!(n.load(SeqCst), 3);
        // After the window, it reads again.
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        ask("blocks of p").await.unwrap();
        assert_eq!(n.load(SeqCst), 4);
    }

    /// A memory answering `n_busy` times 503 busy (Retry-After: 0), then the session's record; how many
    /// requests it was sent.
    async fn busy_memory(n_busy: u32) -> (String, std::sync::Arc<std::sync::atomic::AtomicU32>) {
        use std::sync::{Arc, atomic::{AtomicU32, Ordering::SeqCst}};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let n = Arc::new(AtomicU32::new(0));
        let seen = n.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = l.accept().await else { return };
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let k = seen.fetch_add(1, SeqCst) + 1;
                let out = if k <= n_busy {
                    let b = r#"{"error":"busy"}"#;
                    format!("HTTP/1.1 503 Service Unavailable\r\nretry-after: 0\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{b}", b.len())
                } else {
                    let b = r#"{"session":"s","beats":3}"#;
                    format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{b}", b.len())
                };
                let _ = sock.write_all(out.as_bytes()).await;
            }
        });
        (format!("http://{addr}"), n)
    }

    #[tokio::test]
    async fn a_busy_memory_is_asked_again_and_then_said_busy_never_empty() {
        use std::sync::atomic::Ordering::SeqCst;
        let (store, n) = busy_memory(2).await;
        let got = super::record(&store, "s").await.unwrap();
        assert_eq!(got.unwrap()["beats"], 3);
        assert_eq!(n.load(SeqCst), 3);
        let (store, n) = busy_memory(u32::MAX).await;
        assert_eq!(super::record(&store, "s").await, Err(super::BUSY.to_owned()));
        assert_eq!(n.load(SeqCst), super::BUSY_TRIES);
    }

    #[test]
    fn ids_are_sent_whole_in_a_path() {
        assert_eq!(super::enc("-mnt-a__b/c d"), "-mnt-a__b%2Fc%20d");
    }

    #[test]
    fn claude_and_codex_memory_id_mapping_and_missing_session() {
        // Tier 0 replacement for Playwright `dtmap` group: Claude (`<project>__<uuid>`) and Codex
        // (`YYYY__MM__DD__rollout-...-<uuid>`) session IDs resolve unambiguously; uncaptured IDs return None.
        let claude_uuid = "11111111-0000-4000-8000-000000000001";
        let codex_uuid = "22222222-0000-4000-8000-000000000002";
        let missing_uuid = "deadbeef-0000-4000-8000-000000000000";
        let payload = serde_json::json!({
            "sessions": [
                { "session": format!("-data-home-user-Projects-Proto__{claude_uuid}") },
                { "session": format!("2026__11__13__rollout-2026-11-13T11-44-29-{codex_uuid}") }
            ]
        });
        assert_eq!(
            super::pick_by_uuid(&payload, claude_uuid),
            Some(format!("-data-home-user-Projects-Proto__{claude_uuid}"))
        );
        assert_eq!(
            super::pick_by_uuid(&payload, codex_uuid),
            Some(format!("2026__11__13__rollout-2026-11-13T11-44-29-{codex_uuid}"))
        );
        assert_eq!(super::pick_by_uuid(&payload, missing_uuid), None);
    }
}
