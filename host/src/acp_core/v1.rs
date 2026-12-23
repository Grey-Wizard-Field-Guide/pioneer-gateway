//! ACP v1 adapter helpers (`agy acp`, `opencode`, and stand-in agents).
//!
//! Normalizes `v1::InitializeResponse` into Pioneer's `ObservedCapabilities` for `<state>/agent-capabilities.json`
//! and applies `#1979` `rawInput` guarding on v1 permission requests.

use agent_client_protocol_schema::v1::{InitializeResponse, RequestPermissionRequest};
use wire::ObservedCapabilities;

/// Extract live `ObservedCapabilities` from an ACP v1 `initialize` response.
pub fn observed_capabilities(
    resp: &InitializeResponse,
    steer_by_prompt: bool,
    has_subagent_bridge: bool,
    system_prompt_meta_key: Option<&str>,
) -> ObservedCapabilities {
    let caps = &resp.agent_capabilities;
    let sess = &caps.session_capabilities;
    let prompt = &caps.prompt_capabilities;
    let mcp = &caps.mcp_capabilities;
    let meta = resp.meta.as_ref();
    let caps_meta = caps.meta.as_ref();

    let steering_meta = meta
        .and_then(|m| m.get("steering"))
        .and_then(|s| s.get("supported"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let has_system_prompt = sess.meta.as_ref().is_some_and(|m| m.contains_key("systemPrompt"))
        || system_prompt_meta_key.is_some_and(|k| {
            caps_meta
                .and_then(|m| m.get(k))
                .and_then(|a| a.get("systemPrompt"))
                .is_some()
        });
    let auth_status = caps_meta.is_some_and(|m| m.contains_key("authStatus"));
    let subagents_advertised = has_subagent_bridge
        || meta
            .and_then(|m| m.get("sessionRead"))
            .and_then(|sr| sr.get("subagents"))
            .is_some();

    ObservedCapabilities {
        protocol_version: 1,
        server_name: resp.agent_info.as_ref().map(|i| i.name.clone()).unwrap_or_default(),
        server_version: resp.agent_info.as_ref().map(|i| i.version.clone()).unwrap_or_default(),
        observed_at: crate::capabilities::now_rfc3339_utc(),
        load_session: caps.load_session,
        resume_session: sess.resume.is_some(),
        fork_session: sess.fork.is_some(),
        list_sessions: sess.list.is_some(),
        close_session: sess.close.is_some(),
        delete_session: sess.meta.as_ref().is_some_and(|m| m.contains_key("delete")),
        additional_directories: sess.meta.as_ref().is_some_and(|m| m.contains_key("additionalDirectories")),
        session_options: sess.meta.as_ref().is_some_and(|m| m.contains_key("options")),
        session_title: sess.meta.as_ref().is_some_and(|m| m.contains_key("title")),
        prompt_image: prompt.image,
        prompt_audio: prompt.audio,
        prompt_embedded_context: prompt.embedded_context,
        system_prompt: has_system_prompt,
        steering: steer_by_prompt || steering_meta,
        mcp_http: mcp.http,
        mcp_stdio: true,
        mcp_sse: mcp.sse,
        mcp_acp: mcp.meta.as_ref().is_some_and(|m| m.contains_key("acp")),
        subagents: subagents_advertised,
        auth_status,
        auth_logout: caps.meta.as_ref().is_some_and(|m| m.contains_key("auth")),
        quota: caps_meta.is_some_and(|m| m.contains_key("quota")),
        providers: caps_meta.is_some_and(|m| m.contains_key("providers")),
        auth_methods: resp.auth_methods.iter().map(|m| m.name().to_owned()).collect(),
    }
}

/// Guard a typed v1 `RequestPermissionRequest` against non-object `rawInput` (`#1979`) and stamp
/// `_meta._pioneerRawInputGuarded` so downstream policy knows the payload was rewritten.
pub fn guard_permission_request(mut req: RequestPermissionRequest) -> RequestPermissionRequest {
    let title = req.tool_call.fields.title.clone().unwrap_or_default();
    if req.tool_call.fields.raw_input.as_ref().is_some_and(|v| !v.is_object()) {
        req.tool_call.fields.raw_input = super::guard_raw_input_value(req.tool_call.fields.raw_input.take(), &title);
        req.meta
            .get_or_insert_with(Default::default)
            .insert(super::RAW_INPUT_GUARDED_META.to_owned(), serde_json::Value::Bool(true));
    }
    req
}

/// Returns `true` if `req` was intercepted pre-deserialization because it carried a non-object `rawInput`.
pub fn was_raw_input_guarded(req: &RequestPermissionRequest) -> bool {
    req.meta
        .as_ref()
        .and_then(|m| m.get(super::RAW_INPUT_GUARDED_META))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// Fail-closed check for `#1979`: returns `Some(reason)` when a command/edit/delete/move/other tool
/// call lacks an inspectable JSON object `rawInput` (including when `DefaultOnError` silently dropped
/// a malformed `rawInput` to `None`) AND carries no explicit `locations` or recognized MCP scope.
///
/// Such requests MUST require manual approval and MUST NEVER auto-allow (not even under `Accept all`).
pub fn raw_input_missing_fail_closed(
    req: &RequestPermissionRequest,
    scope: Option<&wire::Scope>,
) -> Option<String> {
    use agent_client_protocol_schema::v1::ToolKind;
    let f = &req.tool_call.fields;
    let has_object_input = f.raw_input.as_ref().is_some_and(|v| v.is_object());
    if has_object_input {
        return None;
    }
    let has_locations = f.locations.as_ref().is_some_and(|l| !l.is_empty());
    let is_recognized_mcp = matches!(scope, Some(wire::Scope::McpTool { .. } | wire::Scope::McpServer { .. }));
    if is_recognized_mcp {
        return None;
    }
    match f.kind {
        Some(ToolKind::Execute) => {
            Some("Tool call payload could not be verified (missing or stripped command rawInput) — manual approval required".into())
        }
        Some(ToolKind::Edit | ToolKind::Delete | ToolKind::Move) if !has_locations => {
            Some("Tool call payload could not be verified (missing file target / rawInput) — manual approval required".into())
        }
        None | Some(ToolKind::Other) if !has_locations => {
            Some("Tool call payload could not be verified (missing or malformed rawInput) — manual approval required".into())
        }
        _ => None,
    }
}
