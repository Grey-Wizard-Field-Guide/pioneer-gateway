//! Uniform ACP Core (`agent-client-protocol 5.8.0`, dual `v1.rs` + `v2.rs`).
//!
//! Isolates wire-protocol differences (ACP v1 vs draft ACP v2) behind Pioneer's internal seam:
//! - `v1.rs`: ACP v1 protocol helpers, capability extraction, and `#1979` `rawInput` `DefaultOnError` guard
//!   (used by `agy acp`, `opencode`, and stand-in test agents).
//! - `v2.rs`: ACP v2 protocol adapter (`unstable_protocol_v2`), async `state_update` turn completion,
//!   ID-based notification translation, `session/resume` + `replay_complete`, and permission translation
//!   (used by `@agentclientprotocol/claude-agent-acp@0.117.1` and `@agentclientprotocol/codex-acp@2.14.1`).
//! - `subagent_bridge.rs`: Declarative sub-agent tool bridge (`subagent_tool = "invoke_subagent"`) surfacing
//!   Antigravity sub-agents live in Pioneer's sub-agent rail + Claude replay sub-agent correlation.

pub mod client;
pub mod subagent_bridge;
pub mod v1;
pub mod v2;

pub use client::{AcpClient, OpenedSession, PermissionResponder, V2ActiveTurn, V2TurnState};

use std::path::{Path, PathBuf};

/// Which ACP protocol version to speak with an agent (configured declaratively in its TOML manifest).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AcpProtocol {
    /// Always use ACP v1 (`agy acp`, `opencode`, stand-in agents).
    V1,
    /// Use ACP v2 (`claude-agent-acp 0.117+`, `codex-acp 2.14+`), falling back to v1 if stand-in or v1-only.
    V2,
    /// Negotiate: try v2 when supported, fall back cleanly to v1.
    #[default]
    Auto,
}

impl AcpProtocol {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "v1" | "1" => Self::V1,
            "v2" | "2" => Self::V2,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::V1 => "v1",
            Self::V2 => "v2",
            Self::Auto => "auto",
        }
    }
}

/// Meta key stamped onto `session/request_permission` params when a non-object `rawInput` was
/// intercepted pre-deserialization (`#1979`), signalling `BoundaryTriager` to fail closed (never auto-allow).
pub const RAW_INPUT_GUARDED_META: &str = "_pioneerRawInputGuarded";

/// Guard against ACP schema `#1979` (`rawInput` `DefaultOnError` silently dropping malformed/non-object
/// command payloads before Pioneer's `BoundaryTriager` inspects them).
///
/// If a permission request carries a non-object `rawInput` (e.g. a bare JSON string command or array) or
/// a `command` field in a v2 `CommandPermissionSubject`, normalize it into a clean JSON object
/// (`{"CommandLine": ...}`) so Pioneer's policy engine always sees the exact command being requested.
pub fn guard_raw_input_value(raw: Option<serde_json::Value>, fallback_title: &str) -> Option<serde_json::Value> {
    match raw {
        Some(serde_json::Value::Object(map)) if !map.is_empty() => Some(serde_json::Value::Object(map)),
        Some(serde_json::Value::String(s)) if !s.trim().is_empty() => {
            Some(serde_json::json!({ "CommandLine": s }))
        }
        Some(other) if !other.is_null() => {
            Some(serde_json::json!({ "CommandLine": other.to_string() }))
        }
        _ if !fallback_title.trim().is_empty() => {
            Some(serde_json::json!({ "CommandLine": fallback_title }))
        }
        _ => None,
    }
}

/// Guard raw JSON params for a `session/request_permission` request BEFORE typed deserialization so
/// `#1979` (`DefaultOnError` dropping malformed `rawInput`) can never silently strip command context.
///
/// Handles both ACP v1 (`params.toolCall.rawInput`) and ACP v2 (`params.subject.toolCall.rawInput`).
/// Returns `true` if a malformed/non-object `rawInput` was intercepted and wrapped, and stamps
/// `_meta._pioneerRawInputGuarded = true` on `params` so downstream policy never auto-allows it.
pub fn guard_permission_params_json(params: &mut serde_json::Value) -> bool {
    let title = params
        .pointer("/toolCall/title")
        .or_else(|| params.pointer("/subject/toolCall/title"))
        .or_else(|| params.pointer("/title"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let mut guarded = false;
    for ptr in ["/toolCall", "/subject/toolCall"] {
        if let Some(tc) = params.pointer_mut(ptr).and_then(|v| v.as_object_mut()) {
            if let Some(raw) = tc.get("rawInput").cloned() {
                if !raw.is_object() && !raw.is_null() {
                    if let Some(safe) = guard_raw_input_value(Some(raw), &title) {
                        tc.insert("rawInput".into(), safe);
                        guarded = true;
                    }
                }
            }
        }
    }
    if guarded {
        if let Some(obj) = params.as_object_mut() {
            let meta = obj
                .entry("_meta".to_owned())
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
            if let Some(m) = meta.as_object_mut() {
                m.insert(RAW_INPUT_GUARDED_META.to_owned(), serde_json::Value::Bool(true));
            }
        }
    }
    guarded
}

/// Optimize real adapter launch argv & env to prevent `npm exec` / `npx` from prepending `node_modules/.bin`
/// ahead of the user's installed CLI (e.g. `/usr/bin/codex` behind a wrapper script or `mise` shim).
///
/// - When `stand_in` is active (`PIONEER_CHAT_STAND_IN`), returns `argv` unchanged so regression checks
///   inspecting pinned `npx -y @agentclientprotocol/...` arguments keep passing identically.
/// - For real runs:
///   1. If `argv` is `["npx", "-y", "<adapter_spec>", ...]` and the exact pinned version is already cached
///      in `<home>/.npm/_npx/<hash>/node_modules/.bin/<bin>`, replaces `npx -y <spec>` with the direct
///      cached binary path (zero `npm exec` PATH hijack, zero `concurrency.lock`, ~1s faster start).
///   2. Cleans `PATH` via `own::clean_path_for_adapter` so `node_modules/.bin` never sits ahead of the
///      user's resolved real executable (from the manifest's declarative `hand_env` variable, e.g. `Hand::Env(var)`).
pub fn prepare_adapter_launch(
    argv: Vec<String>,
    mut env: Vec<(String, String)>,
    home: &Path,
    hand_env: Option<&str>,
    stand_in_active: bool,
) -> (Vec<String>, Vec<(String, String)>) {
    let preferred_bin: Option<PathBuf> = hand_env.and_then(|var| {
        env.iter()
            .find(|(k, _)| k == var)
            .map(|(_, v)| PathBuf::from(v))
    });

    if !stand_in_active {
        let base_path = env
            .iter()
            .find(|(k, _)| k == "PATH")
            .map(|(_, v)| v.clone())
            .or_else(|| std::env::var("PATH").ok())
            .unwrap_or_default();
        if !base_path.is_empty() {
            let cleaned = crate::agent::own::clean_path_for_adapter(&base_path, preferred_bin.as_deref());
            if let Some((_, v)) = env.iter_mut().find(|(k, _)| k == "PATH") {
                *v = cleaned;
            } else {
                env.push(("PATH".into(), cleaned));
            }
        }
        if argv.len() >= 3 && argv[0] == "npx" && (argv[1] == "-y" || argv[1] == "--yes") {
            if let Some(direct) = crate::agent::own::resolve_cached_npm_adapter(&argv[2], home) {
                let mut next = vec![direct.to_string_lossy().into_owned()];
                next.extend(argv.into_iter().skip(3));
                return (next, env);
            }
        }
    }
    (argv, env)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_1979_preserves_string_and_non_object_raw_input() {
        let mut p = serde_json::json!({
            "sessionId": "s1",
            "toolCall": { "toolCallId": "tc1", "title": "run", "rawInput": "sudo rm -rf /tmp/x" },
            "options": []
        });
        assert!(guard_permission_params_json(&mut p));
        assert_eq!(p.pointer("/toolCall/rawInput/CommandLine").and_then(|v| v.as_str()), Some("sudo rm -rf /tmp/x"));
        assert_eq!(p.pointer("/_meta/_pioneerRawInputGuarded").and_then(|v| v.as_bool()), Some(true));

        // Also covers ACP v2 `subject.toolCall.rawInput` shape pre-deserialization.
        let mut p2 = serde_json::json!({
            "sessionId": "s2",
            "subject": {
                "type": "tool_call",
                "toolCall": { "toolCallId": "tc2", "title": "run", "rawInput": ["rm", "-rf", "/"] }
            },
            "options": []
        });
        assert!(guard_permission_params_json(&mut p2));
        assert!(p2.pointer("/subject/toolCall/rawInput/CommandLine").and_then(|v| v.as_str()).is_some());
        assert_eq!(p2.pointer("/_meta/_pioneerRawInputGuarded").and_then(|v| v.as_bool()), Some(true));
    }

    #[test]
    fn clean_path_prefers_real_codex_dir_over_node_modules_bin() {
        let dirty = "/home/u/.npm/_npx/abc/node_modules/.bin:/home/u/.local/bin:/usr/bin";
        let cleaned = crate::agent::own::clean_path_for_adapter(dirty, Some(Path::new("/usr/bin/codex")));
        assert!(!cleaned.contains("node_modules/.bin"), "must strip node_modules/.bin: {cleaned}");
        assert!(cleaned.starts_with("/usr/bin:"), "user's real binary dir must come first: {cleaned}");
    }

    #[test]
    fn prepare_adapter_launch_leaves_standin_unchanged_and_resolves_cached_bin_for_real_runs() {
        let dir = std::env::temp_dir().join(format!("pioneer-acp-launch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let hash = dir.join(".npm/_npx/deadbeef");
        let pkg = hash.join("node_modules/@agentclientprotocol/codex-acp");
        let bin_dir = hash.join("node_modules/.bin");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::write(
            hash.join("package.json"),
            r#"{"_npx":{"packages":["@agentclientprotocol/codex-acp@2.14.1"]}}"#,
        )
        .unwrap();
        std::fs::write(pkg.join("package.json"), r#"{"name":"@agentclientprotocol/codex-acp","version":"2.14.1"}"#).unwrap();
        let bin = bin_dir.join("codex-acp");
        std::fs::write(&bin, "#!/bin/sh\necho ok\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let orig = vec!["npx".into(), "-y".into(), "@agentclientprotocol/codex-acp@2.14.1".into()];
        let env = vec![("ACME_PATH".into(), "/opt/acme/bin/acme".into())];
        // Stand-in keeps exact npx argv for regress.py checks.
        let (sa, _) = prepare_adapter_launch(orig.clone(), env.clone(), &dir, Some("ACME_PATH"), true);
        assert_eq!(sa, orig);
        // Real run resolves direct cached binary and prefers custom declarative `hand_env` dir on PATH.
        let (ra, renv) = prepare_adapter_launch(orig, env, &dir, Some("ACME_PATH"), false);
        assert_eq!(ra, vec![bin.to_string_lossy().into_owned()]);
        let path_val = renv.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.as_str()).unwrap_or("");
        assert!(!path_val.contains("node_modules/.bin"));
        assert!(path_val.starts_with("/opt/acme/bin:"), "custom hand_env dir must lead PATH: {path_val}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
