//! ACP v2 adapter (`agent-client-protocol 5.8.0`, `unstable_protocol_v2`).
//!
//! Translates between ACP v2 wire types (`codex-acp 2.14+`, `claude-agent-acp 0.117+`) and Pioneer's
//! canonical internal stream:
//! - Extracts `ObservedCapabilities` from `v2::InitializeResponse`.
//! - Translates `v2::UpdateSessionNotification` (including ID-based message upserts, chunks, tool calls,
//!   sub-agents, config options, usage, `ReplayComplete`, and async `StateUpdate`) into Pioneer's canonical
//!   `v1::SessionNotification` stream + async turn-completion signals (`Idle(stop_reason)`).
//! - Translates `v2::RequestPermissionRequest` (`ToolCall` & `Command` subjects, with `#1979` `rawInput`
//!   guarding) <-> `v1::RequestPermissionRequest` / `v2::RequestPermissionResponse`.
//! - Provides a real `probe_initialize_v2` handshake using `Client.v2()` (verified live against
//!   `@agentclientprotocol/codex-acp@2.14.1` and `@agentclientprotocol/claude-agent-acp@0.117.1`).

use std::collections::{HashMap, HashSet, VecDeque};

use agent_client_protocol::{
    AcpAgent, AcpAgentConfig, Agent, Client,
    v2::{ConnectionTo, schema as v2s},
};
use agent_client_protocol_schema::{MaybeUndefined, ProtocolVersion, v1 as v1s};
use wire::ObservedCapabilities;

/// Maximum streamed output bytes tracked per active v2 terminal for snapshot deduplication.
const MAX_TRACKED_STREAM_BYTES: usize = 256 * 1024;
/// Upper bound on unmapped `pending_by_term` entries per connection.
const MAX_PENDING_TERMINALS: usize = 256;
/// Upper bound on `recently_exited` terminal markers per connection.
const MAX_RECENTLY_EXITED: usize = 512;

/// Translate canonical v1 prompt `ContentBlock`s into ACP v2 `ContentBlock`s, preserving text,
/// images, and resource links cleanly for both normal turns and mid-turn `SteerRoute::Prompt`.
pub fn translate_prompt_blocks(blocks: &[v1s::ContentBlock]) -> Vec<v2s::ContentBlock> {
    blocks
        .iter()
        .filter_map(|b| serde_json::to_value(b).ok().and_then(|v| serde_json::from_value(v).ok()))
        .collect()
}

/// Extract live `ObservedCapabilities` from an ACP v2 `initialize` response.
pub fn observed_capabilities(
    resp: &v2s::InitializeResponse,
    steer_by_prompt: bool,
    has_subagent_bridge: bool,
) -> ObservedCapabilities {
    let caps = &resp.capabilities;
    let sess = caps.session.as_ref();
    let prompt = sess.and_then(|s| s.prompt.as_ref());
    let mcp = sess.and_then(|s| s.mcp.as_ref());
    let meta = resp.meta.as_ref();

    let steering_meta = meta
        .and_then(|m| m.get("steering"))
        .and_then(|s| s.get("supported"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let subagents_advertised = has_subagent_bridge
        || meta
            .and_then(|m| m.get("sessionRead"))
            .and_then(|sr| sr.get("subagents"))
            .is_some();

    ObservedCapabilities {
        protocol_version: 2,
        server_name: resp.info.name.clone(),
        server_version: resp.info.version.clone(),
        observed_at: crate::capabilities::now_rfc3339_utc(),
        load_session: sess.is_some(),
        resume_session: sess.is_some(),
        fork_session: sess.is_some_and(|s| s.fork.is_some()),
        list_sessions: sess.is_some(),
        close_session: sess.is_some(),
        delete_session: sess.is_some_and(|s| s.delete.is_some()),
        additional_directories: sess.is_some_and(|s| s.additional_directories.is_some()),
        session_options: sess.is_some_and(|s| s.options.is_some()),
        session_title: sess.is_some_and(|s| s.title.is_some()),
        prompt_image: prompt.is_some_and(|p| p.image.is_some()),
        prompt_audio: prompt.is_some_and(|p| p.audio.is_some()),
        prompt_embedded_context: prompt.is_some_and(|p| p.embedded_context.is_some()),
        system_prompt: sess.is_some_and(|s| s.system_prompt.is_some()),
        steering: steer_by_prompt || steering_meta,
        mcp_http: mcp.is_some_and(|m| m.http.is_some()),
        mcp_stdio: mcp.is_some_and(|m| m.stdio.is_some()),
        mcp_sse: false,
        mcp_acp: mcp.is_some_and(|m| m.acp.is_some() || m.meta.as_ref().is_some_and(|x| x.contains_key("acp"))),
        subagents: subagents_advertised,
        auth_status: caps.auth.as_ref().is_some_and(|a| a.status.is_some()),
        auth_logout: caps.auth.is_some(),
        quota: caps.quota.is_some(),
        providers: caps.providers.is_some(),
        auth_methods: resp.auth_methods.iter().map(|m| m.name().to_owned()).collect(),
    }
}

/// Lifecycle signals produced by ACP v2 session notifications that don't map 1:1 to a v1 content chunk.
#[derive(Debug, Clone)]
pub enum V2LifecycleEvent {
    /// Foreground turn entered `Running` / `RequiresAction`.
    Active,
    /// Foreground turn transitioned to `Idle`, completing an async v2 `session/prompt`.
    Idle { stop_reason: v1s::StopReason },
    /// Replay following `session/resume` finished (`replay_complete`).
    ReplayComplete,
}

/// Per-terminal streamed output tracker used to avoid duplicating text when an adapter sends
/// both incremental `terminal_output_chunk` events and a final `terminal_update.output` snapshot.
#[derive(Debug, Default)]
struct StreamTrack {
    buf: String,
    total_bytes: usize,
    truncated: bool,
}

impl StreamTrack {
    fn record_chunk(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.total_bytes = self.total_bytes.saturating_add(text.len());
        if !self.truncated {
            if self.buf.len().saturating_add(text.len()) <= MAX_TRACKED_STREAM_BYTES {
                self.buf.push_str(text);
            } else {
                self.truncated = true;
                self.buf.clear();
            }
        }
    }

    /// Compute the non-duplicated output payload (and which single v1 `_meta` key to emit) for
    /// a `terminal_update.output` snapshot. Never emits when chunks already exceeded the 256 KiB
    /// cap or when `snapshot.len() <= total_bytes`, preventing duplicate text in `chat/src/model.rs`.
    fn diff_snapshot<'a>(&mut self, snapshot: &'a str) -> Option<(&'static str, &'a str)> {
        if snapshot.is_empty() {
            return None;
        }
        if self.total_bytes == 0 {
            self.record_chunk(snapshot);
            return Some(("terminal_output", snapshot));
        }
        if !self.truncated && snapshot.starts_with(&self.buf) && snapshot.len() > self.buf.len() {
            let tail = &snapshot[self.buf.len()..];
            self.record_chunk(tail);
            return Some(("terminal_output_delta", tail));
        }
        None
    }
}

#[derive(Debug, Default)]
struct PendingTerminal {
    saw_info: bool,
    stream: StreamTrack,
    buffered_output: String,
    buffered_is_snapshot: bool,
    exit: Option<(Option<i64>, Option<String>)>,
}

/// Per-connection bridge translating ACP v2 display terminals (`terminal_update`,
/// `terminal_output_chunk`) and v2 `tool_call_update`s into Pioneer's canonical v1 stream.
///
/// Correlates opaque `terminalId`s to their owning `toolCallId`s (including across replay and
/// when `terminal_update` arrives immediately before `tool_call_update`), deduplicates terminal
/// snapshots against streamed chunks, and keeps all internal maps strictly bounded.
#[derive(Debug, Default)]
pub struct V2TerminalBridge {
    term_to_tool: HashMap<(String, String), String>,
    pending_by_term: HashMap<(String, String), PendingTerminal>,
    pending_order: VecDeque<(String, String)>,
    streamed: HashMap<(String, String), StreamTrack>,
    recently_exited: HashSet<(String, String)>,
    recently_exited_order: VecDeque<(String, String)>,
}

impl V2TerminalBridge {
    fn mark_exited(&mut self, key: (String, String)) {
        if self.recently_exited.insert(key.clone()) {
            self.recently_exited_order.push_back(key);
            while self.recently_exited_order.len() > MAX_RECENTLY_EXITED {
                if let Some(old) = self.recently_exited_order.pop_front() {
                    self.recently_exited.remove(&old);
                }
            }
        }
    }

    fn pending_entry(&mut self, key: (String, String)) -> &mut PendingTerminal {
        if !self.pending_by_term.contains_key(&key) {
            self.pending_order.push_back(key.clone());
            while self.pending_by_term.len() >= MAX_PENDING_TERMINALS {
                let Some(old) = self.pending_order.pop_front() else { break };
                self.pending_by_term.remove(&old);
            }
        }
        self.pending_by_term.entry(key).or_default()
    }

    /// Translate one ACP v2 `UpdateSessionNotification` using this connection's terminal state.
    pub fn translate_update(
        &mut self,
        n: &v2s::UpdateSessionNotification,
    ) -> (Vec<v1s::SessionNotification>, Option<V2LifecycleEvent>) {
        let sid_str = n.session_id.0.to_string();
        let sid = v1s::SessionId::new(sid_str.clone());
        let mut out = Vec::new();
        let mut lifecycle = None;

        match &n.update {
            v2s::SessionUpdate::StateUpdate(st) => match st {
                v2s::StateUpdate::Running(_) | v2s::StateUpdate::RequiresAction(_) => {
                    lifecycle = Some(V2LifecycleEvent::Active);
                }
                v2s::StateUpdate::Idle(idle) => {
                    let reason = idle
                        .stop_reason
                        .as_ref()
                        .and_then(|r| serde_json::to_value(r).ok())
                        .and_then(|v| serde_json::from_value::<v1s::StopReason>(v).ok())
                        .unwrap_or(v1s::StopReason::EndTurn);
                    lifecycle = Some(V2LifecycleEvent::Idle { stop_reason: reason });
                }
                _ => {}
            },
            v2s::SessionUpdate::ReplayComplete(_) => {
                lifecycle = Some(V2LifecycleEvent::ReplayComplete);
            }
            // ID-based message upserts (v2 `user_message` / `agent_message` / `agent_thought`) emit
            // their content blocks as canonical chunks carrying the v2 `messageId`.
            v2s::SessionUpdate::UserMessage(msg) => {
                if let MaybeUndefined::Value(blocks) = &msg.content {
                    for b in blocks {
                        if let Some(cb) = convert_json::<v1s::ContentBlock>(b) {
                            let mut chunk = v1s::ContentChunk::new(cb);
                            chunk.message_id = Some(msg.message_id.0.to_string().into());
                            out.push(v1s::SessionNotification::new(
                                sid.clone(),
                                v1s::SessionUpdate::UserMessageChunk(chunk),
                            ));
                        }
                    }
                }
            }
            v2s::SessionUpdate::AgentMessage(msg) => {
                if let MaybeUndefined::Value(blocks) = &msg.content {
                    for b in blocks {
                        if let Some(cb) = convert_json::<v1s::ContentBlock>(b) {
                            let mut chunk = v1s::ContentChunk::new(cb);
                            chunk.message_id = Some(msg.message_id.0.to_string().into());
                            out.push(v1s::SessionNotification::new(
                                sid.clone(),
                                v1s::SessionUpdate::AgentMessageChunk(chunk),
                            ));
                        }
                    }
                }
            }
            v2s::SessionUpdate::AgentThought(msg) => {
                if let MaybeUndefined::Value(blocks) = &msg.content {
                    for b in blocks {
                        if let Some(cb) = convert_json::<v1s::ContentBlock>(b) {
                            let mut chunk = v1s::ContentChunk::new(cb);
                            chunk.message_id = Some(msg.message_id.0.to_string().into());
                            out.push(v1s::SessionNotification::new(
                                sid.clone(),
                                v1s::SessionUpdate::AgentThoughtChunk(chunk),
                            ));
                        }
                    }
                }
            }
            v2s::SessionUpdate::ConfigOptionUpdate(cfg) => {
                let v1_opts = translate_config_options(&cfg.config_options);
                out.push(v1s::SessionNotification::new(
                    sid.clone(),
                    v1s::SessionUpdate::ConfigOptionUpdate(v1s::ConfigOptionUpdate::new(v1_opts)),
                ));
            }
            v2s::SessionUpdate::ToolCallUpdate(tc) => {
                let mut v1_tc = translate_v2_tool_call_update(tc);
                let tc_id = tc.tool_call_id.0.to_string();
                let is_terminal_status = matches!(
                    tc.status,
                    MaybeUndefined::Value(
                        v2s::ToolCallStatus::Completed
                            | v2s::ToolCallStatus::Failed
                            | v2s::ToolCallStatus::Cancelled
                    )
                );
                if let MaybeUndefined::Value(items) = &tc.content {
                    for item in items {
                        if let v2s::ToolCallContent::Terminal(t) = item {
                            let tid = t.terminal_id.0.to_string();
                            let key = (sid_str.clone(), tid.clone());
                            if let Some(pending) = self.pending_by_term.remove(&key) {
                                let meta = v1_tc.meta.get_or_insert_with(serde_json::Map::new);
                                if pending.saw_info {
                                    meta.entry("terminal_info".to_owned())
                                        .or_insert_with(|| serde_json::json!({ "terminal_id": tid }));
                                }
                                if !pending.buffered_output.is_empty() {
                                    let out_key = if pending.buffered_is_snapshot {
                                        "terminal_output"
                                    } else {
                                        "terminal_output_delta"
                                    };
                                    // Guarantee never emitting both output keys in the same `_meta`.
                                    meta.remove("terminal_output");
                                    meta.remove("terminal_output_delta");
                                    meta.insert(
                                        out_key.to_owned(),
                                        serde_json::json!({ "terminal_id": tid, "data": pending.buffered_output }),
                                    );
                                }
                                if let Some((exit_code, signal)) = pending.exit {
                                    meta.insert(
                                        "terminal_exit".to_owned(),
                                        serde_json::json!({
                                            "terminal_id": tid,
                                            "exit_code": exit_code,
                                            "signal": signal,
                                        }),
                                    );
                                    self.streamed.remove(&key);
                                    self.term_to_tool.remove(&key);
                                    self.mark_exited(key);
                                } else {
                                    self.streamed.insert(key.clone(), pending.stream);
                                    if !self.recently_exited.contains(&key) {
                                        self.term_to_tool.insert(key, tc_id.clone());
                                    }
                                }
                            } else if self.recently_exited.contains(&key) {
                                // Already exited before this terminal-status ToolCallUpdate arrived:
                                // consume marker and do NOT re-insert a dead terminal into `term_to_tool`.
                                if is_terminal_status {
                                    self.recently_exited.remove(&key);
                                }
                            } else {
                                // Keep mapping active (including when status == Completed without
                                // prior exit, so delayed background `terminal_update(exitStatus)` correlates).
                                self.term_to_tool.insert(key, tc_id.clone());
                            }
                        }
                    }
                }
                out.push(v1s::SessionNotification::new(
                    sid,
                    v1s::SessionUpdate::ToolCallUpdate(v1_tc),
                ));
            }
            v2s::SessionUpdate::TerminalUpdate(tu) => {
                let tid = tu.terminal_id.0.to_string();
                let key = (sid_str.clone(), tid.clone());
                let output_text = match &tu.output {
                    MaybeUndefined::Value(o) => Some(decode_terminal_bytes(&o.data)),
                    _ => None,
                };
                let exit_info = match &tu.exit_status {
                    MaybeUndefined::Value(es) => Some((es.exit_code, es.signal.clone())),
                    _ => None,
                };

                if let Some(tc_id) = self.term_to_tool.get(&key).cloned() {
                    let mut meta = serde_json::Map::new();
                    if let Some(snap) = output_text.as_deref() {
                        if let Some((out_key, payload)) = self.streamed.entry(key.clone()).or_default().diff_snapshot(snap) {
                            meta.insert(
                                out_key.to_owned(),
                                serde_json::json!({ "terminal_id": tid, "data": payload }),
                            );
                        }
                    }
                    if let Some((exit_code, signal)) = exit_info {
                        meta.insert(
                            "terminal_exit".to_owned(),
                            serde_json::json!({
                                "terminal_id": tid,
                                "exit_code": exit_code,
                                "signal": signal,
                            }),
                        );
                        self.term_to_tool.remove(&key);
                        self.streamed.remove(&key);
                        self.mark_exited(key);
                    }
                    if !meta.is_empty() {
                        let mut upd = v1s::ToolCallUpdate::new(
                            v1s::ToolCallId::new(tc_id),
                            v1s::ToolCallUpdateFields::new(),
                        );
                        upd.meta = Some(meta);
                        out.push(v1s::SessionNotification::new(
                            sid,
                            v1s::SessionUpdate::ToolCallUpdate(upd),
                        ));
                    }
                } else if exit_info.is_some() && !self.pending_by_term.contains_key(&key) {
                    // Standalone exit for an unmapped terminal (e.g. post-reconnect/restart exit of
                    // a previously running background command): fall back to `tool_call_id = terminal_id`.
                    let (exit_code, signal) = exit_info.unwrap();
                    let mut meta = serde_json::Map::new();
                    if let Some(snap) = output_text.as_deref() {
                        if let Some((out_key, payload)) = self.streamed.entry(key.clone()).or_default().diff_snapshot(snap) {
                            meta.insert(
                                out_key.to_owned(),
                                serde_json::json!({ "terminal_id": tid, "data": payload }),
                            );
                        }
                    }
                    meta.insert(
                        "terminal_exit".to_owned(),
                        serde_json::json!({
                            "terminal_id": tid,
                            "exit_code": exit_code,
                            "signal": signal,
                        }),
                    );
                    self.streamed.remove(&key);
                    self.mark_exited(key);
                    let mut upd = v1s::ToolCallUpdate::new(
                        v1s::ToolCallId::new(tid),
                        v1s::ToolCallUpdateFields::new(),
                    );
                    upd.meta = Some(meta);
                    out.push(v1s::SessionNotification::new(
                        sid,
                        v1s::SessionUpdate::ToolCallUpdate(upd),
                    ));
                } else {
                    // Command start (or ultra-fast exit) arriving right before its `tool_call_update`:
                    // buffer until `tool_call_update` binds `terminal_id -> tool_call_id`.
                    let pending = self.pending_entry(key);
                    pending.saw_info = true;
                    if let Some(snap) = output_text.as_deref() {
                        if let Some((out_key, payload)) = pending.stream.diff_snapshot(snap) {
                            if out_key == "terminal_output" && pending.buffered_output.is_empty() {
                                pending.buffered_output.push_str(payload);
                                pending.buffered_is_snapshot = true;
                            } else {
                                pending.buffered_output.push_str(payload);
                                pending.buffered_is_snapshot = false;
                            }
                        }
                    }
                    if let Some(ex) = exit_info {
                        pending.exit = Some(ex);
                    }
                }
            }
            v2s::SessionUpdate::TerminalOutputChunk(ch) => {
                let tid = ch.terminal_id.0.to_string();
                let key = (sid_str.clone(), tid.clone());
                let text = decode_terminal_bytes(&ch.data);
                if !text.is_empty() {
                    if let Some(tc_id) = self.term_to_tool.get(&key).cloned() {
                        self.streamed.entry(key).or_default().record_chunk(&text);
                        let mut meta = serde_json::Map::new();
                        meta.insert(
                            "terminal_output_delta".to_owned(),
                            serde_json::json!({ "terminal_id": tid, "data": text }),
                        );
                        let mut upd = v1s::ToolCallUpdate::new(
                            v1s::ToolCallId::new(tc_id),
                            v1s::ToolCallUpdateFields::new(),
                        );
                        upd.meta = Some(meta);
                        out.push(v1s::SessionNotification::new(
                            sid,
                            v1s::SessionUpdate::ToolCallUpdate(upd),
                        ));
                    } else if let Some(pending) = self.pending_by_term.get_mut(&key) {
                        pending.stream.record_chunk(&text);
                        pending.buffered_output.push_str(&text);
                        pending.buffered_is_snapshot = false;
                    } else {
                        // Post-reconnect chunk for an already-running terminal (`terminal_id == tool_call_id` fallback).
                        self.streamed.entry(key).or_default().record_chunk(&text);
                        let mut meta = serde_json::Map::new();
                        meta.insert(
                            "terminal_output_delta".to_owned(),
                            serde_json::json!({ "terminal_id": tid, "data": text }),
                        );
                        let mut upd = v1s::ToolCallUpdate::new(
                            v1s::ToolCallId::new(tid),
                            v1s::ToolCallUpdateFields::new(),
                        );
                        upd.meta = Some(meta);
                        out.push(v1s::SessionNotification::new(
                            sid,
                            v1s::SessionUpdate::ToolCallUpdate(upd),
                        ));
                    }
                }
            }
            // Wire-compatible notifications (`user_message_chunk`, `agent_message_chunk`, `agent_thought_chunk`,
            // `plan`, `session_info_update`, `usage_update`, `subagent_update`, `available_commands_update`).
            _ => {
                if let Some(v1_notif) = convert_json::<v1s::SessionNotification>(n) {
                    out.push(v1_notif);
                }
            }
        }

        (out, lifecycle)
    }
}

fn decode_terminal_bytes(b64: &str) -> String {
    use base64::Engine as _;
    match base64::engine::general_purpose::STANDARD.decode(b64) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).replace("\r\n", "\n"),
        Err(_) => b64.replace("\r\n", "\n"),
    }
}

fn translate_v2_tool_call_status(st: &v2s::ToolCallStatus) -> v1s::ToolCallStatus {
    match st {
        v2s::ToolCallStatus::Pending => v1s::ToolCallStatus::Pending,
        v2s::ToolCallStatus::InProgress | v2s::ToolCallStatus::Paused => v1s::ToolCallStatus::InProgress,
        v2s::ToolCallStatus::Completed => v1s::ToolCallStatus::Completed,
        v2s::ToolCallStatus::Failed | v2s::ToolCallStatus::Cancelled => v1s::ToolCallStatus::Failed,
        // Per ACP v2 schema: clients treat any unrecognized status as still in progress.
        _ => v1s::ToolCallStatus::InProgress,
    }
}

fn translate_v2_tool_call_update(tc: &v2s::ToolCallUpdate) -> v1s::ToolCallUpdate {
    let mut fields = v1s::ToolCallUpdateFields::new();
    if let MaybeUndefined::Value(t) = &tc.title {
        fields.title = Some(t.clone());
    }
    if let MaybeUndefined::Value(name) = &tc.name {
        fields.name = Some(name.clone());
    }
    if let MaybeUndefined::Value(k) = &tc.kind {
        fields.kind = Some(convert_json::<v1s::ToolKind>(k).unwrap_or(v1s::ToolKind::Other));
    }
    if let MaybeUndefined::Value(s) = &tc.status {
        fields.status = Some(translate_v2_tool_call_status(s));
    }
    if let MaybeUndefined::Value(items) = &tc.content {
        let converted: Vec<v1s::ToolCallContent> = items
            .iter()
            .filter_map(|item| match item {
                v2s::ToolCallContent::Terminal(t) => Some(v1s::ToolCallContent::Terminal(
                    v1s::Terminal::new(v1s::TerminalId::new(t.terminal_id.0.clone())),
                )),
                other => convert_json::<v1s::ToolCallContent>(other),
            })
            .collect();
        fields.content = Some(converted);
    }
    if let MaybeUndefined::Value(locs) = &tc.locations {
        let converted: Vec<v1s::ToolCallLocation> = locs.iter().filter_map(convert_json).collect();
        fields.locations = Some(converted);
    }
    if let MaybeUndefined::Value(ri) = &tc.raw_input {
        fields.raw_input = Some(ri.clone());
    }
    if let MaybeUndefined::Value(ro) = &tc.raw_output {
        fields.raw_output = Some(ro.clone());
    }
    let mut upd = v1s::ToolCallUpdate::new(v1s::ToolCallId::new(tc.tool_call_id.0.clone()), fields);
    if let MaybeUndefined::Value(m) = &tc.meta {
        upd.meta = Some(m.clone());
    }
    upd
}

/// Stateless convenience wrapper around [`V2TerminalBridge::translate_update`].
pub fn translate_update(
    n: &v2s::UpdateSessionNotification,
) -> (Vec<v1s::SessionNotification>, Option<V2LifecycleEvent>) {
    V2TerminalBridge::default().translate_update(n)
}

/// Translate ACP v2 `SessionConfigOption` list (`configId`, `groupId`) into canonical v1
/// `SessionConfigOption` list (`id`, `group`).
pub fn translate_config_options(opts: &[v2s::SessionConfigOption]) -> Vec<v1s::SessionConfigOption> {
    opts.iter().filter_map(translate_config_option).collect()
}

pub fn translate_config_option(opt: &v2s::SessionConfigOption) -> Option<v1s::SessionConfigOption> {
    let mut val = serde_json::to_value(opt).ok()?;
    if let Some(obj) = val.as_object_mut() {
        if let Some(cid) = obj.remove("configId") {
            obj.insert("id".into(), cid);
        }
        // Grouped select options rename `groupId` -> `group` between v2 and v1.
        if let Some(arr) = obj.get_mut("options").and_then(|v| v.as_array_mut()) {
            for item in arr {
                if let Some(gobj) = item.as_object_mut() {
                    if let Some(gid) = gobj.remove("groupId") {
                        gobj.insert("group".into(), gid);
                    }
                }
            }
        }
    }
    serde_json::from_value(val).ok()
}

/// Translate canonical v1 `SessionConfigOptionValue` into ACP v2 `SessionConfigOptionValue`.
///
/// v1 leaves `ValueId` untagged (`{"value": "..."}`) whereas v2 requires an explicit
/// `"type": "id"` tag, so map each variant explicitly instead of relying on raw JSON conversion.
pub fn translate_config_option_value(val: &v1s::SessionConfigOptionValue) -> Option<v2s::SessionConfigOptionValue> {
    match val {
        v1s::SessionConfigOptionValue::ValueId { value } => Some(v2s::SessionConfigOptionValue::id(value.0.clone())),
        v1s::SessionConfigOptionValue::Boolean { value } => Some(v2s::SessionConfigOptionValue::boolean(*value)),
        _ => convert_json(val),
    }
}

/// Translate canonical v1 `McpServer` list into ACP v2 `McpServer` list, resolving relative stdio
/// commands against `$PATH` because ACP v2 requires `AbsolutePath` for stdio servers.
pub fn translate_mcp_servers(servers: &[v1s::McpServer]) -> Vec<v2s::McpServer> {
    let mut out = Vec::new();
    for s in servers {
        match s {
            v1s::McpServer::Http(h) => {
                let mut vh = v2s::McpServerHttp::new(h.name.clone(), h.url.clone());
                vh.headers = h
                    .headers
                    .iter()
                    .map(|hdr| v2s::HttpHeader::new(hdr.name.clone(), hdr.value.clone()))
                    .collect();
                out.push(v2s::McpServer::Http(vh));
            }
            v1s::McpServer::Stdio(st) => {
                let abs = if st.command.is_absolute() {
                    Some(st.command.clone())
                } else {
                    resolve_on_path(&st.command)
                };
                if let Some(abs_cmd) = abs {
                    let ap = v2s::AbsolutePath::from(abs_cmd);
                    let mut vs = v2s::McpServerStdio::new(st.name.clone(), ap);
                    vs.args = st.args.clone();
                    vs.env = st
                        .env
                        .iter()
                        .map(|e| v2s::EnvVariable::new(e.name.clone(), e.value.clone()))
                        .collect();
                    out.push(v2s::McpServer::Stdio(vs));
                }
            }
            _ => {}
        }
    }
    out
}

fn resolve_on_path(cmd: &std::path::Path) -> Option<std::path::PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(cmd);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// Translate canonical v1 `SystemPrompt` into ACP v2 `SystemPrompt`.
pub fn translate_system_prompt(sp: &v1s::SystemPrompt) -> Option<v2s::SystemPrompt> {
    let blocks: Vec<v2s::ContentBlock> = sp.content.iter().filter_map(convert_json).collect();
    if blocks.is_empty() {
        return None;
    }
    let mode = match sp.mode {
        v1s::SystemPromptMode::Override => v2s::SystemPromptMode::Override,
        _ => v2s::SystemPromptMode::Append,
    };
    Some(v2s::SystemPrompt::new(blocks).mode(mode))
}

/// Build a canonical v1 `AgentCapabilities` mirror from an ACP v2 `InitializeResponse` so shared
/// `Opening`, `workspace_mcp_servers`, `Reported::of`, and `SessionEntry.prompt_caps` work identically
/// across both v1 and v2 connections.
pub fn v1_caps_from_v2(resp: &v2s::InitializeResponse) -> v1s::AgentCapabilities {
    let caps = &resp.capabilities;
    let sess = caps.session.as_ref();
    let prompt = sess.and_then(|s| s.prompt.as_ref());
    let mcp = sess.and_then(|s| s.mcp.as_ref());

    let mut prompt_caps = v1s::PromptCapabilities::new();
    prompt_caps.image = prompt.is_some_and(|p| p.image.is_some());
    prompt_caps.audio = prompt.is_some_and(|p| p.audio.is_some());
    prompt_caps.embedded_context = prompt.is_some_and(|p| p.embedded_context.is_some());

    let mut mcp_caps = v1s::McpCapabilities::new();
    mcp_caps.http = mcp.is_some_and(|m| m.http.is_some());

    let mut sess_caps = v1s::SessionCapabilities::new();
    if sess.is_some() {
        sess_caps.resume = Some(v1s::SessionResumeCapabilities::new());
        sess_caps.list = Some(v1s::SessionListCapabilities::new());
        sess_caps.close = Some(v1s::SessionCloseCapabilities::new());
    }
    if sess.is_some_and(|s| s.fork.is_some()) {
        sess_caps.fork = Some(v1s::SessionForkCapabilities::new());
    }
    if sess.is_some_and(|s| s.system_prompt.is_some()) {
        sess_caps.system_prompt = Some(v1s::SessionSystemPromptCapabilities::new());
    }

    let mut out = v1s::AgentCapabilities::new();
    out.load_session = sess.is_some();
    out.prompt_capabilities = prompt_caps;
    out.mcp_capabilities = mcp_caps;
    out.session_capabilities = sess_caps;
    out
}

/// Translate an ACP v2 `RequestPermissionRequest` into Pioneer's canonical v1 `RequestPermissionRequest`
/// (preserving command/tool-call context and applying the `#1979` `rawInput` `DefaultOnError` guard).
pub fn translate_permission_request(req: &v2s::RequestPermissionRequest) -> v1s::RequestPermissionRequest {
    let sid = v1s::SessionId::new(req.session_id.0.clone());
    let options: Vec<v1s::PermissionOption> = req
        .options
        .iter()
        .map(|o| {
            let kind = convert_json::<v1s::PermissionOptionKind>(&o.kind).unwrap_or(v1s::PermissionOptionKind::AllowOnce);
            v1s::PermissionOption::new(o.option_id.0.clone(), o.name.clone(), kind)
        })
        .collect();

    let mut raw_input_rewritten = false;
    let tool_call = match &req.subject {
        Some(v2s::RequestPermissionSubject::ToolCall(tc_sub)) => {
            let mut tc = convert_json::<v1s::ToolCallUpdate>(&tc_sub.tool_call).unwrap_or_else(|| {
                let mut f = v1s::ToolCallUpdateFields::new();
                f.title = Some(req.title.clone());
                v1s::ToolCallUpdate::new(v1s::ToolCallId::new(format!("v2-perm-{}", req.title)), f)
            });
            if tc.fields.title.is_none() {
                tc.fields.title = Some(req.title.clone());
            }
            if tc.fields.raw_input.as_ref().is_some_and(|v| !v.is_object()) {
                tc.fields.raw_input = super::guard_raw_input_value(tc.fields.raw_input.take(), &req.title);
                raw_input_rewritten = true;
            }
            tc
        }
        Some(v2s::RequestPermissionSubject::Command(cmd_sub)) => {
            let id = cmd_sub
                .tool_call_id
                .as_ref()
                .map(|id| v1s::ToolCallId::new(id.0.clone()))
                .unwrap_or_else(|| v1s::ToolCallId::new("v2-cmd-perm"));
            let mut fields = v1s::ToolCallUpdateFields::new();
            fields.title = Some(if req.title.is_empty() { cmd_sub.command.clone() } else { req.title.clone() });
            fields.kind = Some(v1s::ToolKind::Execute);
            fields.raw_input = Some(serde_json::json!({
                "CommandLine": cmd_sub.command,
                "Cwd": cmd_sub.cwd.0.as_path().display().to_string(),
            }));
            v1s::ToolCallUpdate::new(id, fields)
        }
        _ => {
            let mut fields = v1s::ToolCallUpdateFields::new();
            fields.title = Some(req.title.clone());
            fields.raw_input = super::guard_raw_input_value(
                req.description.as_ref().map(|d| serde_json::Value::String(d.clone())),
                &req.title,
            );
            raw_input_rewritten = true;
            v1s::ToolCallUpdate::new(v1s::ToolCallId::new("v2-perm"), fields)
        }
    };

    let mut out = v1s::RequestPermissionRequest::new(sid, tool_call, options);
    let mut meta_map = req
        .meta
        .as_ref()
        .and_then(|m| convert_json::<serde_json::Map<String, serde_json::Value>>(m))
        .unwrap_or_default();
    if raw_input_rewritten {
        meta_map.insert(super::RAW_INPUT_GUARDED_META.to_owned(), serde_json::Value::Bool(true));
    }
    if !meta_map.is_empty() {
        out = out.meta(meta_map);
    }
    out
}

/// Translate Pioneer's canonical v1 `RequestPermissionResponse` back into an ACP v2 `RequestPermissionResponse`.
pub fn translate_permission_response(resp: &v1s::RequestPermissionResponse) -> v2s::RequestPermissionResponse {
    let outcome = match &resp.outcome {
        v1s::RequestPermissionOutcome::Selected(sel) => {
            v2s::RequestPermissionOutcome::Selected(v2s::SelectedPermissionOutcome::new(sel.option_id.0.clone()))
        }
        _ => v2s::RequestPermissionOutcome::Cancelled(v2s::CancelledPermissionOutcome::new()),
    };
    v2s::RequestPermissionResponse::new(outcome)
}

/// Run a live ACP v2 `initialize` handshake against `argv` + `env` using `agent-client-protocol 5.8.0`'s
/// `Client.v2()` (`unstable_protocol_v2`) and return the observed capabilities.
pub async fn probe_initialize_v2(
    argv: &[String],
    env: &[(String, String)],
    steer_by_prompt: bool,
    has_subagent_bridge: bool,
) -> Result<ObservedCapabilities, String> {
    if argv.is_empty() {
        return Err("empty agent argv".into());
    }
    let mut cfg = AcpAgentConfig::new(&argv[0]).args(&argv[1..]);
    for (k, v) in env {
        cfg = cfg.env(k, v);
    }
    let process = AcpAgent::new(cfg);
    let mut observed: Option<ObservedCapabilities> = None;
    let out_slot = std::sync::Arc::new(std::sync::Mutex::new(None::<ObservedCapabilities>));
    let out_c = out_slot.clone();

    Client
        .v2()
        .name("agent-chat-host-probe")
        .connect_with(process, async move |cx: ConnectionTo<Agent>| {
            let req = v2s::InitializeRequest::new(
                ProtocolVersion::V2,
                v2s::Implementation::new("agent-chat-host", env!("CARGO_PKG_VERSION")),
            );
            let resp = cx.send_request(req).block_task().await?;
            let caps = observed_capabilities(&resp, steer_by_prompt, has_subagent_bridge);
            *out_c.lock().unwrap() = Some(caps);
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())?;

    if let Some(c) = out_slot.lock().unwrap().take() {
        observed = Some(c);
    }
    observed.ok_or_else(|| "ACP v2 initialize returned no capabilities".into())
}

fn convert_json<T: serde::de::DeserializeOwned>(val: &impl serde::Serialize) -> Option<T> {
    serde_json::to_value(val).ok().and_then(|v| serde_json::from_value(v).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2_initialize_response_parses_real_codex_and_claude_shapes() {
        // Exact wire payload captured live from @agentclientprotocol/codex-acp@2.14.1
        let codex_json = r#"{
            "protocolVersion": 2,
            "info": {"name": "@agentclientprotocol/codex-acp", "title": "Codex", "version": "2.14.1"},
            "capabilities": {
                "auth": {"status": {}},
                "providers": {},
                "quota": {},
                "session": {
                    "prompt": {"embeddedContext": {}, "image": {}},
                    "mcp": {"stdio": {}, "http": {}, "acp": {}},
                    "delete": {}, "additionalDirectories": {}, "fork": {}, "options": {}, "title": {}, "systemPrompt": {}
                }
            },
            "authMethods": [
                {"methodId": "api-key", "type": "agent", "name": "API Key"},
                {"methodId": "chat-gpt", "type": "agent", "name": "ChatGPT"}
            ],
            "_meta": {"steering": {"supported": true}, "sessionRead": {"supported": true}}
        }"#;
        let resp: v2s::InitializeResponse = serde_json::from_str(codex_json).unwrap();
        let caps = observed_capabilities(&resp, false, false);
        assert_eq!(caps.protocol_version, 2);
        assert_eq!(caps.server_version, "2.14.1");
        assert!(caps.fork_session && caps.mcp_http && caps.mcp_stdio && caps.mcp_acp && caps.prompt_image && caps.steering && caps.quota);
        assert_eq!(caps.auth_methods, vec!["API Key", "ChatGPT"]);

        // Exact wire payload captured live from @agentclientprotocol/claude-agent-acp@0.117.1
        let claude_json = r#"{
            "_meta": {"sessionRead": {"supported": true, "subagents": {}}},
            "protocolVersion": 2,
            "info": {"name": "@agentclientprotocol/claude-agent-acp", "title": "Claude Agent", "version": "0.117.1"},
            "capabilities": {
                "session": {
                    "prompt": {"image": {}, "embeddedContext": {}},
                    "mcp": {"stdio": {}, "http": {}, "acp": {}},
                    "delete": {}, "fork": {}, "additionalDirectories": {},
                    "systemPrompt": {"mode": {"override": {}}}, "status": {}, "options": {}, "title": {}
                },
                "providers": {}, "auth": {"status": {}}, "quota": {}
            },
            "authMethods": []
        }"#;
        let resp_c: v2s::InitializeResponse = serde_json::from_str(claude_json).unwrap();
        let caps_c = observed_capabilities(&resp_c, false, false);
        assert_eq!(caps_c.protocol_version, 2);
        assert_eq!(caps_c.server_version, "0.117.1");
        assert!(caps_c.subagents && caps_c.fork_session && caps_c.mcp_http && caps_c.mcp_stdio && caps_c.mcp_acp && caps_c.auth_status);

        let v1_mirror = v1_caps_from_v2(&resp);
        assert!(v1_mirror.mcp_capabilities.http);
        assert!(v1_mirror.prompt_capabilities.image);
        assert!(v1_mirror.session_capabilities.fork.is_some());
        assert!(v1_mirror.session_capabilities.resume.is_some());
        assert!(v1_mirror.session_capabilities.system_prompt.is_some());
    }

    #[test]
    fn v2_config_options_translate_config_id_to_v1_id() {
        let opt_json = r#"{
            "configId": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": "gpt-5.4",
            "options": [
                {"value": "gpt-5.4", "name": "GPT-5.4"},
                {"value": "gpt-5.3", "name": "GPT-5.3"}
            ]
        }"#;
        let v2_opt: v2s::SessionConfigOption = serde_json::from_str(opt_json).unwrap();
        let v1_opts = translate_config_options(&[v2_opt]);
        assert_eq!(v1_opts.len(), 1);
        assert_eq!(v1_opts[0].id.0.as_ref(), "model");
        assert_eq!(v1_opts[0].name, "Model");
    }

    #[test]
    fn v2_command_permission_translates_with_command_line_and_response_maps_back() {
        let req_json = r#"{
            "sessionId": "s-v2",
            "title": "Run shell command",
            "subject": {
                "type": "command",
                "command": "git status",
                "cwd": "/tmp/proj",
                "toolCallId": "tc-9"
            },
            "options": [
                {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "reject_once", "name": "Deny", "kind": "reject_once"}
            ]
        }"#;
        let v2_req: v2s::RequestPermissionRequest = serde_json::from_str(req_json).unwrap();
        let v1_req = translate_permission_request(&v2_req);
        assert_eq!(v1_req.session_id.0.as_ref(), "s-v2");
        assert_eq!(v1_req.tool_call.tool_call_id.0.as_ref(), "tc-9");
        assert_eq!(
            v1_req.tool_call.fields.raw_input.as_ref().and_then(|v| v.get("CommandLine")).and_then(|v| v.as_str()),
            Some("git status")
        );

        let v1_resp = v1s::RequestPermissionResponse::new(v1s::RequestPermissionOutcome::Selected(
            v1s::SelectedPermissionOutcome::new("allow_once"),
        ));
        let v2_resp = translate_permission_response(&v1_resp);
        assert!(matches!(
            v2_resp.outcome,
            v2s::RequestPermissionOutcome::Selected(ref s) if s.option_id.0.as_ref() == "allow_once"
        ));
    }

    #[test]
    fn v2_state_update_and_replay_complete_translate_cleanly() {
        let idle_json = r#"{
            "sessionId": "s-v2",
            "update": {"sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn"}
        }"#;
        let notif: v2s::UpdateSessionNotification = serde_json::from_str(idle_json).unwrap();
        let (out, life) = translate_update(&notif);
        assert!(out.is_empty());
        assert!(matches!(life, Some(V2LifecycleEvent::Idle { stop_reason: v1s::StopReason::EndTurn })));

        let replay_json = r#"{
            "sessionId": "s-v2",
            "update": {"sessionUpdate": "replay_complete"}
        }"#;
        let rnotif: v2s::UpdateSessionNotification = serde_json::from_str(replay_json).unwrap();
        let (_, rlife) = translate_update(&rnotif);
        assert!(matches!(rlife, Some(V2LifecycleEvent::ReplayComplete)));
    }

    fn v2_notif(v: serde_json::Value) -> v2s::UpdateSessionNotification {
        serde_json::from_value(v).unwrap()
    }

    fn b64(s: &str) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(s.as_bytes())
    }

    #[test]
    fn v2_terminal_bridge_translates_foreground_sequence_with_distinct_terminal_id() {
        let mut bridge = V2TerminalBridge::default();

        // 1. terminal_update arrives BEFORE tool_call_update (exact adapter emission order)
        let (out1, _) = bridge.translate_update(&v2_notif(serde_json::json!({
            "sessionId": "s1",
            "update": { "sessionUpdate": "terminal_update", "terminalId": "term_42", "command": "ls -la" }
        })));
        assert!(out1.is_empty(), "start terminal_update buffers until tool_call_update binds it");

        // 2. tool_call_update binds terminalId "term_42" -> toolCallId "tc_1" and flushes terminal_info
        let (out2, _) = bridge.translate_update(&v2_notif(serde_json::json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc_1",
                "title": "ls -la",
                "kind": "execute",
                "status": "in_progress",
                "content": [{ "type": "terminal", "terminalId": "term_42" }]
            }
        })));
        assert_eq!(out2.len(), 1);
        let v1s::SessionUpdate::ToolCallUpdate(u2) = &out2[0].update else { panic!("expected ToolCallUpdate") };
        assert_eq!(u2.tool_call_id.0.as_ref(), "tc_1");
        assert_eq!(
            u2.meta.as_ref().and_then(|m| m.get("terminal_info")).and_then(|v| v.get("terminal_id")).and_then(|v| v.as_str()),
            Some("term_42")
        );

        // 3. terminal_output_chunk streams decoded UTF-8 with CRLF normalized to LF
        let (out3, _) = bridge.translate_update(&v2_notif(serde_json::json!({
            "sessionId": "s1",
            "update": { "sessionUpdate": "terminal_output_chunk", "terminalId": "term_42", "data": b64("file1\r\n") }
        })));
        assert_eq!(out3.len(), 1);
        let v1s::SessionUpdate::ToolCallUpdate(u3) = &out3[0].update else { panic!("expected ToolCallUpdate") };
        assert_eq!(u3.tool_call_id.0.as_ref(), "tc_1");
        assert_eq!(
            u3.meta.as_ref().and_then(|m| m.get("terminal_output_delta")).and_then(|v| v.get("data")).and_then(|v| v.as_str()),
            Some("file1\n")
        );

        // 4. terminal_update(exitStatus + full snapshot) arrives BEFORE tool_call_update(completed)
        // Snapshot begins with "file1\n" -> emits ONLY the unstreamed suffix "file2\n" (and NEVER both output keys!).
        let (out4, _) = bridge.translate_update(&v2_notif(serde_json::json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "terminal_update",
                "terminalId": "term_42",
                "output": { "data": b64("file1\r\nfile2\r\n") },
                "exitStatus": { "exitCode": 0 }
            }
        })));
        assert_eq!(out4.len(), 1);
        let v1s::SessionUpdate::ToolCallUpdate(u4) = &out4[0].update else { panic!("expected ToolCallUpdate") };
        assert_eq!(u4.tool_call_id.0.as_ref(), "tc_1");
        let m4 = u4.meta.as_ref().unwrap();
        assert!(!(m4.contains_key("terminal_output") && m4.contains_key("terminal_output_delta")));
        assert_eq!(m4.get("terminal_output_delta").and_then(|v| v.get("data")).and_then(|v| v.as_str()), Some("file2\n"));
        assert_eq!(crate::compat::terminal_exit(Some(m4)), Some(Some(0)));

        // 5. Follow-up tool_call_update(completed) with terminal content MUST NOT re-insert dead terminal into term_to_tool
        let (out5, _) = bridge.translate_update(&v2_notif(serde_json::json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc_1",
                "status": "completed",
                "content": [{ "type": "terminal", "terminalId": "term_42" }]
            }
        })));
        assert_eq!(out5.len(), 1);
        assert!(bridge.term_to_tool.is_empty(), "exited terminal must not be re-inserted into term_to_tool");
    }

    #[test]
    fn v2_terminal_bridge_handles_ultrafast_exit_before_tool_call_and_background_handoff() {
        let mut bridge = V2TerminalBridge::default();

        // Case A: ultra-fast command sends start + exit BEFORE tool_call_update arrives.
        let (o1, _) = bridge.translate_update(&v2_notif(serde_json::json!({
            "sessionId": "s1",
            "update": { "sessionUpdate": "terminal_update", "terminalId": "t_fast", "command": "true" }
        })));
        assert!(o1.is_empty());
        let (o2, _) = bridge.translate_update(&v2_notif(serde_json::json!({
            "sessionId": "s1",
            "update": { "sessionUpdate": "terminal_update", "terminalId": "t_fast", "output": { "data": b64("ok\r\n") }, "exitStatus": { "exitCode": 0 } }
        })));
        assert!(o2.is_empty());
        let (o3, _) = bridge.translate_update(&v2_notif(serde_json::json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc_fast",
                "status": "completed",
                "content": [{ "type": "terminal", "terminalId": "t_fast" }]
            }
        })));
        assert_eq!(o3.len(), 1);
        let v1s::SessionUpdate::ToolCallUpdate(u3) = &o3[0].update else { panic!("expected ToolCallUpdate") };
        let m3 = u3.meta.as_ref().unwrap();
        assert_eq!(crate::compat::terminal_exit(Some(m3)), Some(Some(0)));
        assert!(!(m3.contains_key("terminal_output") && m3.contains_key("terminal_output_delta")));

        // Case B: background handoff (`completed` WITHOUT prior exit) stays mapped for delayed exitStatus!
        bridge.translate_update(&v2_notif(serde_json::json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc_bg",
                "status": "completed",
                "content": [{ "type": "terminal", "terminalId": "t_bg" }]
            }
        })));
        assert_eq!(bridge.term_to_tool.get(&("s1".into(), "t_bg".into())).map(String::as_str), Some("tc_bg"));
        let (o_bg_end, _) = bridge.translate_update(&v2_notif(serde_json::json!({
            "sessionId": "s1",
            "update": { "sessionUpdate": "terminal_update", "terminalId": "t_bg", "exitStatus": {} }
        })));
        assert_eq!(o_bg_end.len(), 1);
        let v1s::SessionUpdate::ToolCallUpdate(u_bg) = &o_bg_end[0].update else { panic!("expected ToolCallUpdate") };
        assert_eq!(u_bg.tool_call_id.0.as_ref(), "tc_bg");
        assert_eq!(crate::compat::terminal_exit(u_bg.meta.as_ref()), Some(None));
        assert!(bridge.term_to_tool.is_empty());
    }

    #[test]
    fn v2_terminal_bridge_never_duplicates_snapshot_past_256k_cap_and_maps_all_statuses() {
        let mut bridge = V2TerminalBridge::default();
        bridge.translate_update(&v2_notif(serde_json::json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc_big",
                "status": "in_progress",
                "content": [{ "type": "terminal", "terminalId": "t_big" }]
            }
        })));

        // Stream 300 KiB in chunks (exceeding 256 KiB cap -> sets truncated = true).
        let chunk = "x".repeat(100_000);
        for _ in 0..3 {
            let (co, _) = bridge.translate_update(&v2_notif(serde_json::json!({
                "sessionId": "s1",
                "update": { "sessionUpdate": "terminal_output_chunk", "terminalId": "t_big", "data": b64(&chunk) }
            })));
            assert_eq!(co.len(), 1);
        }

        // Final exit snapshot carrying full 300 KiB (or tail) MUST NOT re-emit output keys!
        let snap = "x".repeat(300_000);
        let (eo, _) = bridge.translate_update(&v2_notif(serde_json::json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "terminal_update",
                "terminalId": "t_big",
                "output": { "data": b64(&snap) },
                "exitStatus": { "exitCode": 0 }
            }
        })));
        assert_eq!(eo.len(), 1);
        let v1s::SessionUpdate::ToolCallUpdate(eu) = &eo[0].update else { panic!("expected ToolCallUpdate") };
        let em = eu.meta.as_ref().unwrap();
        assert!(!em.contains_key("terminal_output"), "snapshot past 256 KiB cap must not duplicate output");
        assert!(!em.contains_key("terminal_output_delta"), "snapshot past 256 KiB cap must not duplicate delta");
        assert_eq!(crate::compat::terminal_exit(Some(em)), Some(Some(0)));

        // Verify Cancelled -> Failed, Paused -> InProgress, Other(_) -> InProgress (never dropped!).
        for (raw_status, expected) in [
            ("cancelled", v1s::ToolCallStatus::Failed),
            ("paused", v1s::ToolCallStatus::InProgress),
            ("custom_future_state", v1s::ToolCallStatus::InProgress),
        ] {
            let (so, _) = bridge.translate_update(&v2_notif(serde_json::json!({
                "sessionId": "s1",
                "update": { "sessionUpdate": "tool_call_update", "toolCallId": "tc_st", "status": raw_status }
            })));
            assert_eq!(so.len(), 1, "status {raw_status} must not be dropped");
            let v1s::SessionUpdate::ToolCallUpdate(su) = &so[0].update else { panic!("expected ToolCallUpdate") };
            assert_eq!(su.fields.status, Some(expected), "wrong mapping for {raw_status}");
        }
    }

    #[test]
    fn v2_translate_config_option_value_tags_select_ids_and_booleans() {
        let v1_id = v1s::SessionConfigOptionValue::value_id("claude-sonnet-4-5");
        let v2_id = translate_config_option_value(&v1_id).expect("ValueId must translate to ACP v2 Id");
        let id_json = serde_json::to_value(&v2_id).unwrap();
        assert_eq!(id_json, serde_json::json!({ "type": "id", "value": "claude-sonnet-4-5" }));

        let v1_bool = v1s::SessionConfigOptionValue::Boolean { value: true };
        let v2_bool = translate_config_option_value(&v1_bool).expect("Boolean must translate to ACP v2 Boolean");
        let bool_json = serde_json::to_value(&v2_bool).unwrap();
        assert_eq!(bool_json, serde_json::json!({ "type": "boolean", "value": true }));
    }

    #[test]
    fn v2_translate_prompt_blocks_preserves_text_and_images_for_steering() {
        let blocks = vec![
            v1s::ContentBlock::from("steer mid-turn"),
            v1s::ContentBlock::Image(v1s::ImageContent::new("AQID", "image/png")),
        ];
        let v2 = translate_prompt_blocks(&blocks);
        assert_eq!(v2.len(), 2, "text and image blocks must both translate cleanly");
        let vals: Vec<serde_json::Value> = v2.iter().map(|b| serde_json::to_value(b).unwrap()).collect();
        assert_eq!(vals[0]["type"], "text");
        assert_eq!(vals[0]["text"], "steer mid-turn");
        assert_eq!(vals[1]["type"], "image");
        assert_eq!(vals[1]["mimeType"], "image/png");
        assert_eq!(vals[1]["data"], "AQID");
    }
}
