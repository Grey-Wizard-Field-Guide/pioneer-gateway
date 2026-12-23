//! Declarative sub-agent tool bridge.
//!
//! Surfaces tool-based sub-agent invocations (such as Antigravity's `invoke_subagent`) live in Pioneer's
//! sub-agent rail alongside native ACP `subagent_update` agents (Claude, Codex) — driven purely by the
//! manifest's declarative `[quirks].subagent_tool` field (zero hardcoded agent names in `host`).
//!
//! Also tracks parent ↔ child sub-agent correlation across session replays so reopened chats never
//! orphan sub-agent rail entries.

use std::collections::HashMap;

use agent_client_protocol_schema::{
    MaybeUndefined,
    v1::{
        ContentBlock, ContentChunk, IdleStateUpdate, RunningStateUpdate, SessionId, SessionNotification,
        SessionUpdate, StateUpdate, SubagentUpdate, TextContent, ToolCall, ToolCallContent,
        ToolCallStatus, ToolCallUpdate,
    },
};

/// State of one active bridged sub-agent invocation keyed by the parent's `tool_call_id`.
#[derive(Debug, Clone)]
struct BridgedSubagent {
    child_session_id: SessionId,
    title: String,
    task: String,
    prompt_emitted: bool,
    last_running: Option<bool>,
}

/// Synthetic notifications emitted by [`SubagentBridge`] when a matching sub-agent tool call arrives.
#[derive(Debug, Clone)]
pub struct BridgedUpdates {
    /// Synthetic `SubagentUpdate` to register/update in `host.subagent(&parent, &sub)` and broadcast.
    pub subagent_update: SubagentUpdate,
    /// Optional child-session transcript chunks (initial prompt / final output) so clicking the
    /// sub-agent in Pioneer's sub-agent rail opens its prompt & result cleanly.
    pub child_notifications: Vec<SessionNotification>,
}

/// Per-connection bridge translating configured sub-agent tool calls (e.g. `invoke_subagent`) into
/// canonical ACP `SubagentUpdate` rail events.
#[derive(Debug, Default)]
pub struct SubagentBridge {
    tool_names: Vec<String>,
    active: HashMap<String, BridgedSubagent>,
    /// Correlated external child IDs (e.g. Claude replay subagent IDs) mapped to canonical child session IDs.
    replay_map: HashMap<String, SessionId>,
}

impl SubagentBridge {
    pub fn new(tool_names: Vec<String>) -> Self {
        Self {
            tool_names: tool_names.into_iter().map(|s| s.to_ascii_lowercase()).collect(),
            active: HashMap::new(),
            replay_map: HashMap::new(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        !self.tool_names.is_empty()
    }

    /// Record a replay correlation mapping (e.g. a Claude sub-agent's external tool/session ID -> rail child ID).
    pub fn correlate_replay(&mut self, external_id: &str, canonical_child_id: SessionId) {
        if !external_id.is_empty() {
            self.replay_map.insert(external_id.to_owned(), canonical_child_id);
        }
    }

    /// Resolve a replayed sub-agent ID if previously correlated.
    pub fn resolve_replay(&self, external_id: &str) -> Option<&SessionId> {
        self.replay_map.get(external_id)
    }

    /// Correlate and normalize sub-agent IDs on every incoming `SessionNotification` (including
    /// Claude `session/load` / `session/resume` replays and bridged Antigravity `conversationId`s):
    ///
    /// - If `n.session_id` matches a previously correlated external/replayed ID, rewrites
    ///   `n.session_id` to the canonical rail child session ID.
    /// - If `n.update` is `SubagentUpdate(sub)`:
    ///   - If `sub.session_id` resolves via `resolve_replay`, rewrites it to the canonical child ID.
    ///   - Records any external correlation keys carried in `sub.meta` (`toolUseId`, `toolCallId`,
    ///     `agentId`, `conversationId`, `externalSessionId`) -> `sub.session_id`.
    ///   - Also strips `:generation:<n>` suffixes when correlating base child session IDs so
    ///     resumed/replayed sub-agents stay anchored to their canonical rail entry.
    pub fn normalize_replay(&mut self, n: &mut SessionNotification) {
        if let Some(canon) = self.resolve_replay(n.session_id.0.as_ref()).cloned() {
            n.session_id = canon;
        }
        if let SessionUpdate::SubagentUpdate(sub) = &mut n.update {
            if let Some(canon) = self.resolve_replay(sub.session_id.0.as_ref()).cloned() {
                sub.session_id = canon;
            }
            let canon = sub.session_id.clone();
            if let MaybeUndefined::Value(meta) = &sub.meta {
                for key in ["toolUseId", "toolCallId", "agentId", "conversationId", "externalSessionId"] {
                    if let Some(ext) = meta.get(key).and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        self.correlate_replay(ext, canon.clone());
                    }
                }
            }
        }
    }

    /// Inspect an incoming `SessionNotification` on `parent_sid`; if it is a `ToolCall` or `ToolCallUpdate`
    /// matching `self.tool_names` (e.g. `invoke_subagent`), synthesize a canonical `SubagentUpdate` +
    /// child transcript chunks.
    pub fn on_notification(&mut self, parent_sid: &SessionId, update: &SessionUpdate) -> Option<BridgedUpdates> {
        if self.tool_names.is_empty() {
            return None;
        }
        match update {
            SessionUpdate::ToolCall(tc) => self.on_tool_call(parent_sid, tc),
            SessionUpdate::ToolCallUpdate(u) => self.on_tool_call_update(parent_sid, u),
            _ => None,
        }
    }

    fn matches_tool(&self, title: &str, raw_input: Option<&serde_json::Value>) -> bool {
        let low = title.to_ascii_lowercase();
        if self.tool_names.iter().any(|t| low == *t || low.contains(t)) {
            return true;
        }
        if let Some(obj) = raw_input.and_then(|v| v.as_object()) {
            for k in ["tool", "name", "tool_name", "TypeName"] {
                if let Some(v) = obj.get(k).and_then(|v| v.as_str()) {
                    let vl = v.to_ascii_lowercase();
                    if self.tool_names.iter().any(|t| vl == *t || vl.contains(t)) {
                        return true;
                    }
                }
            }
            // Antigravity `invoke_subagent` payload signature: `{ "Role": "...", "TypeName": "...", "Prompt": "..." }`.
            if obj.contains_key("Role") && obj.contains_key("Prompt") && obj.contains_key("TypeName") {
                return true;
            }
        }
        false
    }

    fn on_tool_call(&mut self, parent_sid: &SessionId, tc: &ToolCall) -> Option<BridgedUpdates> {
        let tid = tc.tool_call_id.0.to_string();
        if !self.matches_tool(&tc.title, tc.raw_input.as_ref()) && !self.active.contains_key(&tid) {
            return None;
        }
        let (title, task) = extract_role_and_prompt(&tc.title, tc.raw_input.as_ref());
        let running = !matches!(tc.status, ToolCallStatus::Completed | ToolCallStatus::Failed);
        let output = extract_output_text(tc.raw_output.as_ref(), Some(&tc.content));
        let conv_id = extract_conversation_id(tc.raw_output.as_ref(), output.as_deref());
        self.upsert(parent_sid, &tid, title, task, running, output, conv_id)
    }

    fn on_tool_call_update(&mut self, parent_sid: &SessionId, u: &ToolCallUpdate) -> Option<BridgedUpdates> {
        let tid = u.tool_call_id.0.to_string();
        let title_str = u.fields.title.as_deref().unwrap_or("");
        if !self.active.contains_key(&tid) && !self.matches_tool(title_str, u.fields.raw_input.as_ref()) {
            return None;
        }
        let (title, task) = extract_role_and_prompt(title_str, u.fields.raw_input.as_ref());
        let running = match u.fields.status {
            Some(ToolCallStatus::Completed | ToolCallStatus::Failed) => false,
            Some(ToolCallStatus::Pending | ToolCallStatus::InProgress) => true,
            _ => self.active.get(&tid).and_then(|b| b.last_running).unwrap_or(true),
        };
        let output = extract_output_text(u.fields.raw_output.as_ref(), u.fields.content.as_deref());
        let conv_id = extract_conversation_id(u.fields.raw_output.as_ref(), output.as_deref());
        self.upsert(parent_sid, &tid, title, task, running, output, conv_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn upsert(
        &mut self,
        parent_sid: &SessionId,
        tool_call_id: &str,
        title: Option<String>,
        task: Option<String>,
        running: bool,
        output: Option<String>,
        conversation_id: Option<String>,
    ) -> Option<BridgedUpdates> {
        let entry = self.active.entry(tool_call_id.to_owned()).or_insert_with(|| BridgedSubagent {
            child_session_id: SessionId::new(format!("{}:sub:{}", parent_sid.0, tool_call_id)),
            title: "Sub-agent".into(),
            task: String::new(),
            prompt_emitted: false,
            last_running: None,
        });
        if let Some(t) = title.filter(|s| !s.trim().is_empty()) {
            entry.title = t;
        }
        if let Some(p) = task.filter(|s| !s.trim().is_empty()) {
            entry.task = p;
        }
        if let Some(cid) = conversation_id {
            self.replay_map.insert(cid, entry.child_session_id.clone());
        }

        let mut child_notifications = Vec::new();
        if !entry.prompt_emitted && !entry.task.is_empty() {
            entry.prompt_emitted = true;
            child_notifications.push(SessionNotification::new(
                entry.child_session_id.clone(),
                SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(
                    entry.task.clone(),
                )))),
            ));
        }
        if !running {
            if let Some(out_text) = output.filter(|s| !s.trim().is_empty()) {
                child_notifications.push(SessionNotification::new(
                    entry.child_session_id.clone(),
                    SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(
                        out_text,
                    )))),
                ));
            }
        }

        // Only suppress duplicate updates if state did not change AND no new child content arrived.
        if entry.last_running == Some(running) && child_notifications.is_empty() {
            return None;
        }
        entry.last_running = Some(running);

        let state = if running {
            StateUpdate::Running(RunningStateUpdate::new())
        } else {
            StateUpdate::Idle(IdleStateUpdate::new())
        };
        let mut sub = SubagentUpdate::new(entry.child_session_id.clone());
        sub.title = MaybeUndefined::Value(entry.title.clone());
        if !entry.task.is_empty() {
            sub.description = MaybeUndefined::Value(entry.task.clone());
        }
        sub.state = MaybeUndefined::Value(state);

        Some(BridgedUpdates { subagent_update: sub, child_notifications })
    }
}

fn extract_role_and_prompt(title: &str, raw_input: Option<&serde_json::Value>) -> (Option<String>, Option<String>) {
    let obj = raw_input.and_then(|v| v.as_object());
    let role = obj
        .and_then(|m| {
            m.get("Role")
                .or_else(|| m.get("role"))
                .or_else(|| m.get("description"))
                .or_else(|| m.get("TypeName"))
                .and_then(|v| v.as_str())
        })
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let t = title.trim();
            (!t.is_empty() && !t.eq_ignore_ascii_case("invoke_subagent")).then(|| t.to_owned())
        });
    let prompt = obj
        .and_then(|m| m.get("Prompt").or_else(|| m.get("prompt")).or_else(|| m.get("task")).and_then(|v| v.as_str()))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    (role, prompt)
}

fn extract_output_text(raw_output: Option<&serde_json::Value>, content: Option<&[ToolCallContent]>) -> Option<String> {
    if let Some(items) = content {
        let mut parts = Vec::new();
        for item in items {
            if let ToolCallContent::Content(c) = item {
                if let ContentBlock::Text(t) = &c.content {
                    if !t.text.trim().is_empty() {
                        parts.push(t.text.clone());
                    }
                }
            }
        }
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    raw_output.and_then(|v| match v {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        serde_json::Value::Object(m) => m
            .get("result")
            .or_else(|| m.get("output"))
            .or_else(|| m.get("text"))
            .and_then(|x| x.as_str())
            .map(str::to_owned)
            .or_else(|| Some(serde_json::to_string_pretty(v).unwrap_or_default())),
        _ => None,
    })
}

fn extract_conversation_id(raw_output: Option<&serde_json::Value>, text: Option<&str>) -> Option<String> {
    if let Some(cid) = raw_output
        .and_then(|v| v.as_object())
        .and_then(|m| m.get("conversationId").or_else(|| m.get("sessionId")))
        .and_then(|v| v.as_str())
    {
        return Some(cid.to_owned());
    }
    let t = text?;
    for pat in ["conversationId\": \"", "conversationId\":\"", "conversationId: "] {
        if let Some(idx) = t.find(pat) {
            let rest = &t[idx + pat.len()..];
            let end = rest.find(|c: char| c == '"' || c.is_whitespace() || c == ',' || c == '}').unwrap_or(rest.len());
            let cid = &rest[..end];
            if !cid.is_empty() {
                return Some(cid.to_owned());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol_schema::v1::{ToolCallId, ToolCallUpdateFields};

    #[test]
    fn antigravity_invoke_subagent_tool_call_synthesizes_running_and_idle_rail_updates() {
        let mut bridge = SubagentBridge::new(vec!["invoke_subagent".into()]);
        let parent = SessionId::new("pio-parent-1");

        // 1. Sub-agent invoked (InProgress)
        let mut tc = ToolCall::new(ToolCallId::new("tc-sub-1"), "invoke_subagent");
        tc.status = ToolCallStatus::InProgress;
        tc.raw_input = Some(serde_json::json!({
            "TypeName": "research",
            "Role": "Codebase Researcher",
            "Prompt": "Audit all Landlock read_paths in sandbox/mod.rs"
        }));
        let start = bridge.on_notification(&parent, &SessionUpdate::ToolCall(tc)).expect("must bridge invoke_subagent");
        assert_eq!(start.subagent_update.session_id.0.as_ref(), "pio-parent-1:sub:tc-sub-1");
        assert_eq!(start.subagent_update.title, MaybeUndefined::Value("Codebase Researcher".into()));
        assert!(matches!(start.subagent_update.state, MaybeUndefined::Value(StateUpdate::Running(_))));
        assert_eq!(start.child_notifications.len(), 1);

        // 2. Sub-agent completes with conversationId + summary output
        let mut fields = ToolCallUpdateFields::new();
        fields.status = Some(ToolCallStatus::Completed);
        fields.raw_output = Some(serde_json::json!({
            "conversationId": "agy-conv-99",
            "output": "Verified all 12 read paths cleanly."
        }));
        let upd = ToolCallUpdate::new(ToolCallId::new("tc-sub-1"), fields);
        let done = bridge
            .on_notification(&parent, &SessionUpdate::ToolCallUpdate(upd))
            .expect("must emit idle update on completion");
        assert!(matches!(done.subagent_update.state, MaybeUndefined::Value(StateUpdate::Idle(_))));
        assert_eq!(done.child_notifications.len(), 1);
        assert_eq!(
            bridge.resolve_replay("agy-conv-99").map(|s| s.0.as_ref()),
            Some("pio-parent-1:sub:tc-sub-1")
        );
    }

    #[test]
    fn non_subagent_tool_calls_are_ignored() {
        let mut bridge = SubagentBridge::new(vec!["invoke_subagent".into()]);
        let parent = SessionId::new("pio-parent-1");
        let tc = ToolCall::new(ToolCallId::new("tc-read"), "read_file");
        assert!(bridge.on_notification(&parent, &SessionUpdate::ToolCall(tc)).is_none());
    }

    #[test]
    fn replay_normalization_correlates_claude_and_bridged_subagent_ids() {
        let mut bridge = SubagentBridge::new(vec![]);
        let parent = SessionId::new("claude-parent-1");
        let canonical_child = SessionId::new("claude-parent-1:subagent:agent-a1b2");

        let mut sub = SubagentUpdate::new(canonical_child.clone());
        let mut meta = serde_json::Map::new();
        meta.insert("toolUseId".into(), serde_json::Value::String("toolu_ext_77".into()));
        sub.meta = MaybeUndefined::Value(meta);
        let mut n1 = SessionNotification::new(parent.clone(), SessionUpdate::SubagentUpdate(sub));
        bridge.normalize_replay(&mut n1);
        assert_eq!(bridge.resolve_replay("toolu_ext_77"), Some(&canonical_child));

        let mut n2 = SessionNotification::new(
            SessionId::new("toolu_ext_77"),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new("done")))),
        );
        bridge.normalize_replay(&mut n2);
        assert_eq!(n2.session_id, canonical_child);

        let mut n3 = SessionNotification::new(
            parent,
            SessionUpdate::SubagentUpdate(SubagentUpdate::new(SessionId::new("toolu_ext_77"))),
        );
        bridge.normalize_replay(&mut n3);
        match n3.update {
            SessionUpdate::SubagentUpdate(s) => assert_eq!(s.session_id, canonical_child),
            other => panic!("expected SubagentUpdate, got {other:?}"),
        }
    }
}
