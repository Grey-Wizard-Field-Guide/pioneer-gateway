//! An agent's sign-in and live ACP capabilities probed over ACP before any chat (`ask_sign_ins`,
//! At Gateway startup and on "Check agent harness".
//!
//! Process cost: one short start per ready external agent, stopped immediately once it answers
//! (at most [`LIMIT`]). Zero LLM prompts are sent. Speaks ACP v2 (`protocolVersion: 2`) when
//! declared in the agent's TOML manifest (falling back cleanly to ACP v1 for v1-only agents and
//! stand-in test harnesses), and captures `ObservedCapabilities` for `<state>/agent-capabilities.json`.

use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use wire::ObservedCapabilities;

/// How long an ask may take in all, start to answer.
pub const LIMIT: Duration = Duration::from_secs(30);

/// How long to wait for a follow-up `auth/status_update` notification when `auth/status`
/// returns a non-definitive state (such as `"unknown"`), before falling back to `session/new`.
const AUTH_STATUS_UPDATE_GRACE: Duration = Duration::from_secs(3);

/// What the agent said of its sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    SignedIn,
    SignedOut,
    CantTell,
}

/// What an ask found: its sign-in answer, auth methods, probe method, optional capped RPC error detail, and live ACP capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub answer: Answer,
    pub methods: Vec<String>,
    pub by: &'static str,
    pub detail: Option<String>,
    pub capabilities: Option<ObservedCapabilities>,
}

const MAX_DETAIL_CHARS: usize = 160;

/// Cap and sanitize a JSON-RPC `error.message` for startup diagnostics (single-line, bounded).
fn sanitize_error_detail(msg: Option<&str>) -> Option<String> {
    let cleaned: String = msg?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() {
        return None;
    }
    let mut chars = cleaned.chars();
    let capped: String = chars.by_ref().take(MAX_DETAIL_CHARS).collect();
    if chars.next().is_some() {
        Some(format!("{capped}…"))
    } else {
        Some(capped)
    }
}

fn parse_rpc_error(err: &Value) -> (i64, Option<String>) {
    let code = err.get("code").and_then(Value::as_i64).unwrap_or(0);
    let detail = sanitize_error_detail(err.get("message").and_then(Value::as_str));
    (code, detail)
}

/// Parse an ACP `auth/status` response or `auth/status_update` params object.
fn parse_auth_status_payload(v: &Value) -> (Answer, Option<String>) {
    match v.get("state").and_then(Value::as_str) {
        Some("authenticated" | "not_required") => (Answer::SignedIn, None),
        Some("unauthenticated") => (Answer::SignedOut, sanitize_error_detail(v.get("message").and_then(Value::as_str))),
        _ => (Answer::CantTell, None),
    }
}

/// Extract a definitive (`SignedIn` / `SignedOut`) answer from an `auth/status_update` notification.
fn parse_auth_status_update_notification(v: &Value) -> Option<(Answer, Option<String>)> {
    if v.get("method").and_then(Value::as_str) != Some("auth/status_update") {
        return None;
    }
    let params = v.get("params")?;
    let parsed = parse_auth_status_payload(params);
    (parsed.0 != Answer::CantTell).then_some(parsed)
}

/// Ask with default v1 protocol (backwards-compatible wrapper).
pub fn ask(argv: &[String], env: &[(String, String)], scratch: &Path) -> Asked {
    ask_with(argv, env, scratch, crate::acp_core::AcpProtocol::V1, false, false, None, None)
}

/// Ask the agent started as `argv` with `env` (in `scratch`) whether it is signed in AND capture
/// its live ACP `initialize` capabilities (speaking ACP v2 when configured, falling back to v1).
#[allow(clippy::too_many_arguments)]
pub fn ask_with(
    argv: &[String],
    env: &[(String, String)],
    scratch: &Path,
    protocol: crate::acp_core::AcpProtocol,
    steer_by_prompt: bool,
    has_subagent_bridge: bool,
    system_prompt_meta: Option<&str>,
    hand_env: Option<&str>,
) -> Asked {
    let cant = |by, detail: Option<String>| Asked { answer: Answer::CantTell, methods: vec![], by, detail, capabilities: None };
    let stand_in = std::env::var_os("PIONEER_CHAT_STAND_IN").is_some();
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
    let (prepared_argv, prepared_env) =
        crate::acp_core::prepare_adapter_launch(argv.to_vec(), env.to_vec(), &home, hand_env, stand_in);
    let Some((program, args)) = prepared_argv.split_first() else { return cant("no command", None) };
    let _ = std::fs::create_dir_all(scratch);
    use std::os::unix::process::CommandExt;
    let (nice_prog, nice_args) = super::wrap_with_nice(program, args.to_vec(), super::AGENT_CHILD_NICE_INCREMENT);
    // In a group of its own, so the whole agent (an adapter run by npx starts more than one process) is stopped.
    let mut cmd = Command::new(&nice_prog);
    cmd.process_group(0)
        .args(&nice_args)
        .envs(prepared_env.iter().cloned())
        .current_dir(scratch)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    crate::sandbox::strip_secret_env_std(&mut cmd);
    let child = cmd.spawn();
    let Ok(mut child) = child else { return cant("its start failed", None) };
    let (mut stdin, stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let (tx, rx) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if tx.send(v).is_err() {
                    break;
                }
            }
        }
    });
    let deadline = Instant::now() + LIMIT;
    let send = |v: Value| writeln!(stdin, "{v}").and_then(|_| stdin.flush()).is_ok();
    let want_v2 = !stand_in && matches!(protocol, crate::acp_core::AcpProtocol::V2);
    let asked = ask_over_channel(
        send,
        &rx,
        scratch,
        want_v2,
        steer_by_prompt,
        has_subagent_bridge,
        system_prompt_meta,
        deadline,
        AUTH_STATUS_UPDATE_GRACE,
    );
    let _ = super::kill_process_group(child.id());
    let _ = child.kill();
    let _ = child.wait();
    asked
}

#[allow(clippy::too_many_arguments)]
fn ask_over_channel<F>(
    mut send: F,
    rx: &mpsc::Receiver<Value>,
    scratch: &Path,
    want_v2: bool,
    steer_by_prompt: bool,
    has_subagent_bridge: bool,
    system_prompt_meta: Option<&str>,
    deadline: Instant,
    auth_update_grace: Duration,
) -> Asked
where
    F: FnMut(Value) -> bool,
{
    let cant = |by, detail: Option<String>| Asked {
        answer: Answer::CantTell,
        methods: vec![],
        by,
        detail,
        capabilities: None,
    };
    let mut latest_auth_update: Option<(Answer, Option<String>)> = None;
    let answer = |id: u64, latest: &mut Option<(Answer, Option<String>)>| -> Option<Result<Value, (i64, Option<String>)>> {
        loop {
            let left = deadline.checked_duration_since(Instant::now())?;
            let v = rx.recv_timeout(left).ok()?;
            if let Some(update) = parse_auth_status_update_notification(&v) {
                *latest = Some(update);
            }
            if v.get("id").and_then(Value::as_u64) == Some(id) && v.get("method").is_none() {
                return Some(match v.get("error") {
                    Some(e) => Err(parse_rpc_error(e)),
                    None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                });
            }
        }
    };

    let init_req = if want_v2 {
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": 2,
            "info": {"name": "agent-chat-host", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {}
        }})
    } else {
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": 1,
            "clientCapabilities": {},
            "clientInfo": {"name": "agent-chat-host", "version": env!("CARGO_PKG_VERSION")}
        }})
    };
    if !send(init_req) {
        return cant("its start failed", None);
    }
    let init = match answer(1, &mut latest_auth_update) {
        Some(Ok(v)) => v,
        Some(Err((code, msg))) => {
            return cant(
                "initialize",
                Some(format!("code {code}{}", msg.map(|m| format!(": {m}")).unwrap_or_default())),
            );
        }
        None => return cant("initialize", None),
    };

    let negotiated_ver = init.get("protocolVersion").and_then(Value::as_u64).unwrap_or(1);
    let capabilities = if negotiated_ver >= 2 {
        serde_json::from_value::<agent_client_protocol_schema::v2::InitializeResponse>(init.clone())
            .ok()
            .map(|r| crate::acp_core::v2::observed_capabilities(&r, steer_by_prompt, has_subagent_bridge))
    } else {
        serde_json::from_value::<agent_client_protocol_schema::v1::InitializeResponse>(init.clone())
            .ok()
            .map(|r| crate::acp_core::v1::observed_capabilities(&r, steer_by_prompt, has_subagent_bridge, system_prompt_meta))
    };

    let methods: Vec<String> = init["authMethods"]
        .as_array()
        .map(|a| a.iter().filter_map(|m| m["name"].as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    let status = init.pointer("/agentCapabilities/auth/status").is_some_and(|s| !s.is_null())
        || init.pointer("/capabilities/auth/status").is_some_and(|s| !s.is_null());

    let probe_session_new = |send: &mut F, req_id: u64, latest: &mut Option<(Answer, Option<String>)>| {
        let new_params = if negotiated_ver >= 2 {
            json!({"cwd": scratch.display().to_string()})
        } else {
            json!({"cwd": scratch.display().to_string(), "mcpServers": []})
        };
        if !send(json!({"jsonrpc": "2.0", "id": req_id, "method": "session/new", "params": new_params})) {
            return ("session/new", Answer::CantTell, None);
        }
        let (a, d) = match answer(req_id, latest) {
            Some(Ok(_)) => (Answer::SignedIn, None),
            Some(Err((code, msg))) if code == i64::from(crate::agents::AUTH_REQUIRED) => (
                Answer::SignedOut,
                Some(format!("code {code}{}", msg.map(|m| format!(": {m}")).unwrap_or_default())),
            ),
            Some(Err((code, msg))) => (
                Answer::CantTell,
                Some(format!("code {code}{}", msg.map(|m| format!(": {m}")).unwrap_or_default())),
            ),
            None => (Answer::CantTell, None),
        };
        ("session/new", a, d)
    };

    let (by, ans, detail) = if status {
        if !send(json!({"jsonrpc": "2.0", "id": 2, "method": "auth/status", "params": {}})) {
            ("auth/status", Answer::CantTell, None)
        } else {
            match answer(2, &mut latest_auth_update) {
                Some(Ok(r)) => {
                    let (a, d) = parse_auth_status_payload(&r);
                    if a != Answer::CantTell {
                        ("auth/status", a, d)
                    } else if let Some((ua, ud)) = latest_auth_update.take() {
                        ("auth/status_update", ua, ud)
                    } else {
                        // Non-definitive `auth/status` (e.g., `"unknown"`): wait briefly for a
                        // pushed `auth/status_update` notification before falling back to `session/new`.
                        let grace_end = (Instant::now() + auth_update_grace).min(deadline);
                        let mut from_update = None;
                        while let Some(left) = grace_end.checked_duration_since(Instant::now()) {
                            match rx.recv_timeout(left) {
                                Ok(v) => {
                                    if let Some(u) = parse_auth_status_update_notification(&v) {
                                        from_update = Some(u);
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        if let Some((ua, ud)) = from_update {
                            ("auth/status_update", ua, ud)
                        } else {
                            probe_session_new(&mut send, 3, &mut latest_auth_update)
                        }
                    }
                }
                Some(Err(_)) => probe_session_new(&mut send, 3, &mut latest_auth_update),
                None => ("auth/status", Answer::CantTell, None),
            }
        }
    } else {
        probe_session_new(&mut send, 2, &mut latest_auth_update)
    };

    Asked {
        answer: ans,
        methods,
        by,
        detail,
        capabilities,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpc_error_detail_is_preserved_and_capped() {
        let (code, msg) = parse_rpc_error(&json!({"code": -32000, "message": "Authentication\n  required"}));
        assert_eq!(code, -32000);
        assert_eq!(msg.as_deref(), Some("Authentication required"));

        let long = "x".repeat(300);
        let (_, capped) = parse_rpc_error(&json!({"code": -32000, "message": long}));
        let capped = capped.unwrap();
        assert!(capped.ends_with('…'));
        assert!(capped.chars().count() <= MAX_DETAIL_CHARS + 1);

        assert_eq!(parse_rpc_error(&json!({"code": -32000, "message": "   "})), (-32000, None));
    }

    fn init_with_auth_status() -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "protocolVersion": 2,
                "capabilities": { "auth": { "status": {} } },
                "authMethods": [{ "id": "oauth", "name": "Sign in" }]
            }
        })
    }

    #[test]
    fn auth_status_unknown_resolves_signed_in_from_auth_status_update() {
        let (tx, rx) = mpsc::channel::<Value>();
        let tx_send = tx.clone();
        let asked = ask_over_channel(
            move |req| {
                match req.get("method").and_then(Value::as_str) {
                    Some("initialize") => {
                        let _ = tx_send.send(init_with_auth_status());
                    }
                    Some("auth/status") => {
                        let _ = tx_send.send(json!({"jsonrpc": "2.0", "id": 2, "result": {"state": "unknown"}}));
                        let delayed = tx_send.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_millis(20));
                            let _ = delayed.send(json!({
                                "jsonrpc": "2.0",
                                "method": "auth/status_update",
                                "params": {"state": "authenticated"}
                            }));
                        });
                    }
                    other => panic!("unexpected request after auth/status_update: {other:?}"),
                }
                true
            },
            &rx,
            Path::new("/tmp"),
            true,
            false,
            false,
            None,
            Instant::now() + Duration::from_secs(5),
            Duration::from_millis(250),
        );
        assert_eq!(asked.answer, Answer::SignedIn);
        assert_eq!(asked.by, "auth/status_update");
        assert_eq!(asked.methods, vec!["Sign in"]);
    }

    #[test]
    fn auth_status_unknown_resolves_signed_out_from_auth_status_update_including_early_arrival() {
        // Case 1: pushed after `auth/status` returns `unknown`.
        let (tx, rx) = mpsc::channel::<Value>();
        let tx_send = tx.clone();
        let asked = ask_over_channel(
            move |req| {
                match req.get("method").and_then(Value::as_str) {
                    Some("initialize") => {
                        let _ = tx_send.send(init_with_auth_status());
                    }
                    Some("auth/status") => {
                        let _ = tx_send.send(json!({"jsonrpc": "2.0", "id": 2, "result": {"state": "unknown"}}));
                        let delayed = tx_send.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_millis(20));
                            let _ = delayed.send(json!({
                                "jsonrpc": "2.0",
                                "method": "auth/status_update",
                                "params": {"state": "unauthenticated", "message": "Session expired"}
                            }));
                        });
                    }
                    other => panic!("unexpected request: {other:?}"),
                }
                true
            },
            &rx,
            Path::new("/tmp"),
            true,
            false,
            false,
            None,
            Instant::now() + Duration::from_secs(5),
            Duration::from_millis(250),
        );
        assert_eq!(asked.answer, Answer::SignedOut);
        assert_eq!(asked.by, "auth/status_update");
        assert_eq!(asked.detail.as_deref(), Some("Session expired"));

        // Case 2: pushed BEFORE `auth/status` response arrives (must not be dropped while waiting for id: 2).
        let (tx2, rx2) = mpsc::channel::<Value>();
        let tx2_send = tx2.clone();
        let asked2 = ask_over_channel(
            move |req| {
                match req.get("method").and_then(Value::as_str) {
                    Some("initialize") => {
                        let _ = tx2_send.send(init_with_auth_status());
                    }
                    Some("auth/status") => {
                        let _ = tx2_send.send(json!({
                            "jsonrpc": "2.0",
                            "method": "auth/status_update",
                            "params": {"state": "unauthenticated", "message": "Login needed"}
                        }));
                        let _ = tx2_send.send(json!({"jsonrpc": "2.0", "id": 2, "result": {"state": "unknown"}}));
                    }
                    other => panic!("unexpected request: {other:?}"),
                }
                true
            },
            &rx2,
            Path::new("/tmp"),
            true,
            false,
            false,
            None,
            Instant::now() + Duration::from_secs(5),
            Duration::from_millis(100),
        );
        assert_eq!(asked2.answer, Answer::SignedOut);
        assert_eq!(asked2.by, "auth/status_update");
        assert_eq!(asked2.detail.as_deref(), Some("Login needed"));
    }

    #[test]
    fn auth_status_unknown_or_rpc_error_without_update_falls_back_to_session_new() {
        // Case 1: `auth/status` -> `unknown`, no update within grace -> `session/new` Ok -> SignedIn.
        let (tx, rx) = mpsc::channel::<Value>();
        let tx_send = tx.clone();
        let asked_ok = ask_over_channel(
            move |req| {
                match req.get("method").and_then(Value::as_str) {
                    Some("initialize") => {
                        let _ = tx_send.send(init_with_auth_status());
                    }
                    Some("auth/status") => {
                        let _ = tx_send.send(json!({"jsonrpc": "2.0", "id": 2, "result": {"state": "unknown"}}));
                    }
                    Some("session/new") => {
                        assert_eq!(req.get("id").and_then(Value::as_u64), Some(3));
                        assert!(req.pointer("/params/mcpServers").is_none(), "v2 session/new omits mcpServers");
                        let _ = tx_send.send(json!({"jsonrpc": "2.0", "id": 3, "result": {"sessionId": "s1"}}));
                    }
                    other => panic!("unexpected request: {other:?}"),
                }
                true
            },
            &rx,
            Path::new("/tmp"),
            true,
            false,
            false,
            None,
            Instant::now() + Duration::from_secs(5),
            Duration::from_millis(60),
        );
        assert_eq!(asked_ok.answer, Answer::SignedIn);
        assert_eq!(asked_ok.by, "session/new");

        // Case 2: `auth/status` -> `unknown`, no update within grace -> `session/new` -32000 -> SignedOut.
        let (tx2, rx2) = mpsc::channel::<Value>();
        let tx2_send = tx2.clone();
        let asked_out = ask_over_channel(
            move |req| {
                match req.get("method").and_then(Value::as_str) {
                    Some("initialize") => {
                        let _ = tx2_send.send(init_with_auth_status());
                    }
                    Some("auth/status") => {
                        let _ = tx2_send.send(json!({"jsonrpc": "2.0", "id": 2, "result": {"state": "unknown"}}));
                    }
                    Some("session/new") => {
                        assert_eq!(req.get("id").and_then(Value::as_u64), Some(3));
                        let _ = tx2_send.send(json!({
                            "jsonrpc": "2.0",
                            "id": 3,
                            "error": {"code": -32000, "message": "Authentication required"}
                        }));
                    }
                    other => panic!("unexpected request: {other:?}"),
                }
                true
            },
            &rx2,
            Path::new("/tmp"),
            true,
            false,
            false,
            None,
            Instant::now() + Duration::from_secs(5),
            Duration::from_millis(60),
        );
        assert_eq!(asked_out.answer, Answer::SignedOut);
        assert_eq!(asked_out.by, "session/new");
        assert!(asked_out.detail.as_deref().is_some_and(|d| d.contains("-32000")));

        // Case 3: `auth/status` returns RPC error (-32601) -> immediate fallback to `session/new`.
        let (tx3, rx3) = mpsc::channel::<Value>();
        let tx3_send = tx3.clone();
        let asked_err = ask_over_channel(
            move |req| {
                match req.get("method").and_then(Value::as_str) {
                    Some("initialize") => {
                        let _ = tx3_send.send(init_with_auth_status());
                    }
                    Some("auth/status") => {
                        let _ = tx3_send.send(json!({
                            "jsonrpc": "2.0",
                            "id": 2,
                            "error": {"code": -32601, "message": "Method not found"}
                        }));
                    }
                    Some("session/new") => {
                        assert_eq!(req.get("id").and_then(Value::as_u64), Some(3));
                        let _ = tx3_send.send(json!({"jsonrpc": "2.0", "id": 3, "result": {"sessionId": "s2"}}));
                    }
                    other => panic!("unexpected request: {other:?}"),
                }
                true
            },
            &rx3,
            Path::new("/tmp"),
            true,
            false,
            false,
            None,
            Instant::now() + Duration::from_secs(5),
            Duration::from_millis(60),
        );
        assert_eq!(asked_err.answer, Answer::SignedIn);
        assert_eq!(asked_err.by, "session/new");
    }
}
