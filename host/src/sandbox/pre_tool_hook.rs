//! Declarative pre-tool security hook installation & top-of-`main()` infallible `--pre-tool-guard`
//!
//!
//! Zero hardcoded agent names: driven strictly by `[pre_tool_hook]` in agent manifests.
//! Runs before Tokio / logging initialization in <5ms, always exits `0`, and prints strictly valid
//! protojson (`{}` or `{"decision":"force_ask","reason":"..."}`) so hook errors fail closed rather
//! than triggering fail-open on non-zero exit.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::model::{is_security_config_path, is_valid_session_scratch_id, resolve_path_strict};

const GUARD_KEY_PREFIX: &str = "pioneer-guard-";
const DEFAULT_GUARD_ENV_VAR: &str = "PIONEER_SECURITY_HOOK";
/// Host-controlled environment variable carrying a verified session ID when known at launch.
/// `--pre-tool-guard` NEVER trusts caller/tool-supplied session IDs from stdin JSON.
pub const VERIFIED_SESSION_ENV_VAR: &str = "PIONEER_VERIFIED_SESSION_ID";
/// Host-controlled environment variable pointing to a per-launch read-only file
/// (`<state_dir>/runtime-sessions/<nonce>/sid`) atomically populated by Gateway once `session/new`
/// or `session/fork` establishes the verified wire session ID.
pub const VERIFIED_SESSION_FILE_ENV_VAR: &str = "PIONEER_VERIFIED_SESSION_FILE";

/// Read and strictly validate a host-written verified session ID file (capped at 256 bytes).
pub fn read_verified_session_id_from_file(path: &Path) -> Option<String> {
    let f = std::fs::File::open(path).ok()?;
    let mut buf = String::new();
    let mut limited = f.take(256);
    limited.read_to_string(&mut buf).ok()?;
    let trimmed = buf.trim();
    is_valid_session_scratch_id(trimmed).then(|| trimmed.to_owned())
}

/// Process-wide mutex serializing `hooks.json` read-modify-write-rename across concurrent session startups.
static INSTALL_LOCK: Mutex<()> = Mutex::new(());
/// Monotonic counter ensuring every atomic temp file has a unique name even within the same PID.
static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(0);

/// Non-mutating read/search/coordination tools plus shell `run_command` (which is already
/// ACP-gated through `host/src/policy/boundary.rs`). Every other tool is inspected for
/// security-config target paths.
const FAST_RETURN_TOOLS: &[&str] = &[
    "read_file",
    "view_file",
    "view_file_outline",
    "view_code_item",
    "list_dir",
    "find_by_name",
    "grep_search",
    "search_web",
    "read_url_content",
    "list_resources",
    "read_resource",
    "update_steps",
    "ask_question",
    "send_message",
    "manage_task",
    "manage_subagents",
    "schedule",
    "run_command",
];

/// Explicit allowlist of normalized (lowercase alphanumeric) argument keys that carry filesystem paths.
const PATH_BEARING_KEYS: &[&str] = &[
    "path",
    "filepath",
    "targetfile",
    "targetpath",
    "file",
    "uri",
    "notebookpath",
    "destination",
    "dest",
    "dst",
    "source",
    "src",
    "from",
    "to",
    "oldpath",
    "newpath",
    "directory",
    "dir",
    "folder",
    "root",
    "paths",
    "files",
    "targetfiles",
];

/// Explicit denylist of normalized content/body/patch/command keys that MUST NEVER be scanned as
/// target paths (preventing false positives when normal source edits mention `.mcp.json` or `.git/hooks`).
const EXCLUDED_CONTENT_KEYS: &[&str] = &[
    "content",
    "codecontent",
    "target",
    "replacement",
    "targetcontent",
    "replacementcontent",
    "oldstring",
    "newstring",
    "oldstr",
    "newstr",
    "diff",
    "patch",
    "edits",
    "chunks",
    "message",
    "description",
    "reason",
    "prompt",
    "command",
    "commandline",
    "cmd",
];

/// Normalize a JSON key to lowercase ASCII alphanumeric characters (e.g. `TargetFile` -> `targetfile`).
pub fn normalize_arg_key(key: &str) -> String {
    key.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// POSIX single-quote shell escaping (`'foo'\''bar'`) for safe `sh -c` execution.
pub fn posix_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Build the `sh -c` command string written into `hooks.json` for `exe`.
pub fn hook_command_for(exe: &Path) -> String {
    hook_command_for_env(exe, DEFAULT_GUARD_ENV_VAR)
}

/// Build the `sh -c` command string written into `hooks.json` for `exe` and declarative `env_var`.
pub fn hook_command_for_env(exe: &Path, env_var: &str) -> String {
    let resolved = resolve_path_strict(exe);
    let quoted_exe = posix_single_quote(&resolved.display().to_string());
    if env_var.is_empty() || env_var == DEFAULT_GUARD_ENV_VAR {
        format!("{quoted_exe} --pre-tool-guard")
    } else {
        format!("{quoted_exe} --pre-tool-guard --env-var {}", posix_single_quote(env_var))
    }
}

/// Extract the leading executable path from a previously written Pioneer hook command
/// (`'<exe>' --pre-tool-guard[ --env-var ...]`).
fn extract_command_exe(cmd: &str) -> Option<PathBuf> {
    let trimmed = cmd.trim();
    let (prefix, rest) = trimmed.split_once(" --pre-tool-guard")?;
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None;
    }
    let prefix = prefix.trim();
    if prefix.is_empty() {
        return None;
    }
    if let Some(inner) = prefix.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        let unescaped = inner.replace("'\\''", "'");
        return (!unescaped.is_empty()).then(|| PathBuf::from(unescaped));
    }
    Some(PathBuf::from(prefix))
}

fn stable_guard_key(config_dir: &Path) -> String {
    let resolved = resolve_path_strict(config_dir);
    let mut hasher = Sha256::new();
    hasher.update(resolved.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("{GUARD_KEY_PREFIX}{hex}")
}

/// Check whether an existing `pioneer-guard-*` entry points exclusively to a binary that no longer exists.
fn guard_entry_has_dead_binary(val: &Value) -> bool {
    let Some(pre) = val.get("PreToolUse").and_then(|v| v.as_array()) else {
        return false;
    };
    let mut found_any = false;
    for group in pre {
        let Some(hooks) = group.get("hooks").and_then(|v| v.as_array()) else {
            continue;
        };
        for h in hooks {
            if let Some(cmd) = h.get("command").and_then(|c| c.as_str()) {
                if let Some(exe) = extract_command_exe(cmd) {
                    found_any = true;
                    if exe.is_file() {
                        return false;
                    }
                }
            }
        }
    }
    found_any
}

/// Install or update Pioneer's pre-tool security hook in the agent's config file (`hooks.json`).
///
/// - **Strict isolation:** When `isolated_dir` is `Some(iso)`, writes ONLY under `iso.join(hook.config_rel_isolated)`
///   and NEVER touches real `$HOME`.
/// - **Zero key accumulation on real `$HOME`:** Prunes dead `pioneer-guard-*` entries whose executable path
///   no longer exists, and reuses any existing surviving `pioneer-guard-*` key (updating `command` in place on
///   release upgrades).
/// - **Preserves user hooks:** Never drops or modifies non-`pioneer-guard-*` entries.
pub fn install_pre_tool_hook(
    hook: agent_slots::PreToolHook,
    isolated_dir: Option<&Path>,
    home: &Path,
    exe: &Path,
) -> Result<PathBuf, String> {
    if hook.format != "gemini-hooks-json" {
        return Err(format!("unsupported pre_tool_hook format: {}", hook.format));
    }
    let hooks_path = match isolated_dir {
        Some(iso) => iso.join(hook.config_rel_isolated),
        None => home.join(hook.config_rel_home),
    };
    let config_dir = hooks_path
        .parent()
        .ok_or_else(|| format!("pre_tool_hook path has no parent: {}", hooks_path.display()))?;
    std::fs::create_dir_all(config_dir)
        .map_err(|e| format!("create hook config dir {}: {e}", config_dir.display()))?;

    let _lock = INSTALL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut root_obj: Map<String, Value> = match std::fs::read_to_string(&hooks_path) {
        Ok(text) if !text.trim().is_empty() => serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .ok_or_else(|| format!("existing {} is not a JSON object; refusing to overwrite", hooks_path.display()))?,
        Ok(_) => Map::new(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(e) => return Err(format!("read {}: {e}", hooks_path.display())),
    };

    // Prune any dead `pioneer-guard-*` entries pointing to removed binaries (e.g. old sealed releases).
    let dead_keys: Vec<String> = root_obj
        .iter()
        .filter(|(k, v)| k.starts_with(GUARD_KEY_PREFIX) && guard_entry_has_dead_binary(v))
        .map(|(k, _)| k.clone())
        .collect();
    for k in &dead_keys {
        root_obj.remove(k);
    }

    // Reuse an existing surviving `pioneer-guard-*` key in place so upgrades never accumulate duplicates.
    let target_key = root_obj
        .keys()
        .find(|k| k.starts_with(GUARD_KEY_PREFIX))
        .cloned()
        .unwrap_or_else(|| stable_guard_key(config_dir));

    // Remove any secondary stray `pioneer-guard-*` keys if multiple existed from older runs.
    let extra_keys: Vec<String> = root_obj
        .keys()
        .filter(|k| k.starts_with(GUARD_KEY_PREFIX) && k.as_str() != target_key.as_str())
        .cloned()
        .collect();
    for k in &extra_keys {
        root_obj.remove(k);
    }
    let pruned = !dead_keys.is_empty() || !extra_keys.is_empty();

    let command = hook_command_for_env(exe, hook.env_var);
    let entry = json!({
        "PreToolUse": [
            {
                "matcher": hook.matcher,
                "hooks": [
                    {
                        "type": "command",
                        "command": command,
                        "timeout": 10
                    }
                ]
            }
        ]
    });

    if !pruned && root_obj.get(&target_key) == Some(&entry) && hooks_path.is_file() {
        return Ok(hooks_path);
    }
    root_obj.insert(target_key, entry);

    let serialized = serde_json::to_string_pretty(&Value::Object(root_obj))
        .map_err(|e| format!("serialize {}: {e}", hooks_path.display()))?;
    let tmp_seq = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let tmp_path = config_dir.join(format!(".hooks.json.tmp.{}.{tmp_seq}", std::process::id()));
    std::fs::write(&tmp_path, format!("{serialized}\n"))
        .map_err(|e| format!("write {}: {e}", tmp_path.display()))?;
    std::fs::rename(&tmp_path, &hooks_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        format!("rename {} -> {}: {e}", tmp_path.display(), hooks_path.display())
    })?;
    Ok(hooks_path)
}

/// Extract candidate filesystem paths strictly from allowlisted path-bearing keys in a JSON tool input,
/// skipping content/body/patch keys so normal code edits never produce false positives.
pub fn extract_path_bearing_values(val: &Value) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect_paths_from_value(val, false, &mut out);
    out
}

fn push_candidate_str(s: &str, out: &mut Vec<PathBuf>) {
    let t = s.trim();
    if t.is_empty() {
        return;
    }
    let clean = t.strip_prefix("file://").unwrap_or(t);
    if !clean.is_empty() {
        out.push(PathBuf::from(clean));
    }
}

fn collect_paths_from_value(val: &Value, inside_path_key: bool, out: &mut Vec<PathBuf>) {
    match val {
        Value::String(s) if inside_path_key => push_candidate_str(s, out),
        Value::Array(arr) => {
            for item in arr {
                collect_paths_from_value(item, inside_path_key, out);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                let norm = normalize_arg_key(k);
                if EXCLUDED_CONTENT_KEYS.contains(&norm.as_str()) {
                    continue;
                }
                let is_path_key = PATH_BEARING_KEYS.contains(&norm.as_str());
                if is_path_key {
                    collect_paths_from_value(v, true, out);
                } else if matches!(v, Value::Object(_) | Value::Array(_)) {
                    // Traverse nested non-excluded containers (e.g. `options: { targetPath: ... }`)
                    // without treating arbitrary string fields as paths.
                    collect_paths_from_value(v, false, out);
                }
            }
        }
        _ => {}
    }
}

fn force_ask_json(reason: &str) -> String {
    json!({
        "decision": "force_ask",
        "reason": reason
    })
    .to_string()
}

/// Check whether `resolved` targets an agent session-scratch/brain root and enforce identical
/// host-recorded session ID binding: ONLY strict non-excluded children of the host-verified
/// session's own scratch directory pass through; sibling sessions, `.system_generated/`, brain
/// roots, or unverified/spoofed session IDs return `Some(reason)` so `--pre-tool-guard` emits
/// `force_ask` and routes the call through Gateway's host-verified ACP policy triager.
fn check_agent_scratch_binding(
    resolved: &Path,
    home: &Path,
    verified_session_id: Option<&str>,
) -> Option<String> {
    let verified = verified_session_id.filter(|s| is_valid_session_scratch_id(s));
    let home_r = resolve_path_strict(home);
    let resolved_s = resolved.to_string_lossy();

    for def in crate::agent::AGENTS {
        let fp = def.footprint;
        // Check home-layout scratch templates (e.g. `.gemini/antigravity-cli/brain/{session_id}`).
        for tmpl in fp.session_scratch_home {
            let Some((prefix_rel, _suffix)) = tmpl.split_once("{session_id}") else {
                continue;
            };
            let prefix_clean = prefix_rel.trim_end_matches('/');
            if prefix_clean.is_empty() {
                continue;
            }
            let brain_parent = resolve_path_strict(&home_r.join(prefix_clean));
            if let Ok(rel_after_brain) = resolved.strip_prefix(&brain_parent) {
                return evaluate_brain_rel_path(rel_after_brain, fp.session_scratch_exclude, verified);
            }
        }
        // Check isolated-layout scratch templates (e.g. `gemini/app/brain/{session_id}`).
        for tmpl in fp.session_scratch_isolated {
            let Some((prefix_rel, _suffix)) = tmpl.split_once("{session_id}") else {
                continue;
            };
            let prefix_clean = prefix_rel.trim_end_matches('/');
            if prefix_clean.is_empty() {
                continue;
            }
            let marker = format!("/{prefix_clean}/");
            if let Some(idx) = resolved_s.find(&marker) {
                let tail = &resolved_s[idx + marker.len()..];
                return evaluate_brain_rel_path(Path::new(tail), fp.session_scratch_exclude, verified);
            }
            let marker_root = format!("/{prefix_clean}");
            if resolved_s.ends_with(&marker_root) {
                return Some("session brain root requires host-verified approval".into());
            }
        }
    }
    None
}

fn evaluate_brain_rel_path(
    rel_after_brain: &Path,
    excludes: &[&str],
    verified_sid: Option<&str>,
) -> Option<String> {
    let mut comps = rel_after_brain.components();
    let Some(std::path::Component::Normal(first)) = comps.next() else {
        return Some("session brain root requires host-verified approval".into());
    };
    let target_sid = first.to_string_lossy();
    let rest: PathBuf = comps.collect();
    if rest.as_os_str().is_empty() {
        return Some("session brain directory root requires owner approval".into());
    }
    // Check excluded subpaths (e.g. `.system_generated/`) strictly before any own-scratch passthrough.
    for ex in excludes.iter().filter(|e| !e.is_empty()) {
        if rest.starts_with(Path::new(ex)) {
            return Some(format!("protected session subpath ({ex}) requires owner approval"));
        }
    }
    match verified_sid {
        Some(vsid) if target_sid.as_ref() == vsid => None,
        _ => Some("unverified or sibling session brain directory requires host-verified approval".into()),
    }
}

/// Pure, deterministic core of `--pre-tool-guard`, returning either empty string (no-op passthrough
/// to the agent's native ACP permission flow) or strictly valid protojson `{"decision":"force_ask",...}`.
pub fn evaluate_pre_tool_guard_input(
    input: &str,
    hook_active: bool,
    home: &Path,
    fallback_cwd: &Path,
) -> String {
    evaluate_pre_tool_guard_input_with_session(input, hook_active, home, fallback_cwd, None)
}

/// Pure core of `--pre-tool-guard` with explicit host-recorded session ID binding.
/// Strictly ignores any `session_id` / `sessionId` / `conversationId` inside the untrusted JSON `input`.
pub fn evaluate_pre_tool_guard_input_with_session(
    input: &str,
    hook_active: bool,
    home: &Path,
    fallback_cwd: &Path,
    verified_session_id: Option<&str>,
) -> String {
    if !hook_active {
        return String::new();
    }
    let Ok(v) = serde_json::from_str::<Value>(input) else {
        return force_ask_json("Pioneer security hook error; owner confirmation required.");
    };
    let tool_name = v
        .pointer("/toolCall/name")
        .or_else(|| v.get("tool_name"))
        .or_else(|| v.get("name"))
        .and_then(|n| n.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    if !tool_name.is_empty() && FAST_RETURN_TOOLS.contains(&tool_name.as_str()) {
        return String::new();
    }

    let cwd = v
        .get("cwd")
        .and_then(|c| c.as_str())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            v.get("workspacePaths")
                .and_then(|a| a.as_array())
                .and_then(|a| a.first())
                .and_then(|s| s.as_str())
                .filter(|s| !s.trim().is_empty())
        })
        .map(PathBuf::from)
        .unwrap_or_else(|| fallback_cwd.to_path_buf());

    let args = v
        .pointer("/toolCall/args")
        .or_else(|| v.get("tool_input"))
        .or_else(|| v.get("args"))
        .unwrap_or(&Value::Null);

    let candidates = extract_path_bearing_values(args);
    for raw in candidates {
        let abs = if raw.is_absolute() { raw } else { cwd.join(raw) };
        let resolved = resolve_path_strict(&abs);
        if let Some(matched) = is_security_config_path(&resolved, home) {
            return force_ask_json(&format!(
                "Writing to protected security or agent configuration ({matched}) requires explicit owner approval."
            ));
        }
        if let Some(reason) = check_agent_scratch_binding(&resolved, home, verified_session_id) {
            return force_ask_json(&reason);
        }
    }

    String::new()
}

/// Top-of-`main()` entry point for `agent-chat-host --pre-tool-guard`.
///
/// Dispatched right after `maybe_run_sandbox_exec()` before Tokio or logging starts.
/// Always exits `0`: emits empty stdout for no-op passthrough to the agent's native permission
/// flow, or strictly valid protojson `{"decision":"force_ask","reason":"..."}` when gating.
pub fn maybe_run_pre_tool_guard() {
    if std::env::args().nth(1).as_deref() != Some("--pre-tool-guard") {
        return;
    }
    let out = std::panic::catch_unwind(|| {
        let mut args = std::env::args().skip(2);
        let mut env_var = DEFAULT_GUARD_ENV_VAR.to_owned();
        while let Some(arg) = args.next() {
            if arg == "--env-var" {
                if let Some(v) = args.next().filter(|s| !s.is_empty()) {
                    env_var = v;
                }
            }
        }
        let hook_active = std::env::var(&env_var).ok().as_deref() == Some("1");
        if !hook_active {
            return String::new();
        }
        let mut buf = String::new();
        if std::io::stdin().read_to_string(&mut buf).is_err() {
            return force_ask_json("Pioneer security hook error; owner confirmation required.");
        }
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
        let fallback_cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        let verified_sid = std::env::var(VERIFIED_SESSION_ENV_VAR)
            .ok()
            .filter(|s| is_valid_session_scratch_id(s))
            .or_else(|| {
                std::env::var_os(VERIFIED_SESSION_FILE_ENV_VAR)
                    .map(PathBuf::from)
                    .and_then(|p| read_verified_session_id_from_file(&p))
            });
        evaluate_pre_tool_guard_input_with_session(&buf, true, &home, &fallback_cwd, verified_sid.as_deref())
    })
    .unwrap_or_else(|_| force_ask_json("Pioneer security hook error; owner confirmation required."));
    if !out.is_empty() {
        println!("{out}");
    }
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_single_quote_handles_spaces_and_single_quotes() {
        assert_eq!(posix_single_quote("/usr/bin/host"), "'/usr/bin/host'");
        assert_eq!(
            posix_single_quote("/tmp/a b/c'd/agent-chat-host"),
            "'/tmp/a b/c'\\''d/agent-chat-host'"
        );
        let cmd = hook_command_for(Path::new("/tmp/with space/it's/agent-chat-host"));
        assert!(cmd.ends_with(" --pre-tool-guard"));
        assert_eq!(
            extract_command_exe(&cmd).unwrap(),
            resolve_path_strict(Path::new("/tmp/with space/it's/agent-chat-host"))
        );
    }

    #[test]
    fn pre_tool_guard_enforces_security_configs_and_avoids_false_positives() {
        let base = std::env::temp_dir().join(format!("pioneer-ptg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = base.join("proj");
        std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
        std::fs::create_dir_all(proj.join(".git/hooks")).unwrap();
        std::fs::create_dir_all(proj.join("src")).unwrap();

        // 1. Standalone CLI (env unset) -> always empty stdout (no-op passthrough)
        let mcp_payload = json!({
            "toolCall": { "name": "write_file", "args": { "Path": ".mcp.json", "Content": "{}" } },
            "cwd": proj.display().to_string()
        })
        .to_string();
        assert_eq!(evaluate_pre_tool_guard_input(&mcp_payload, false, &home, &proj), "");

        // 2. Active Pioneer hook: blocks relative & absolute security-config targets with force_ask
        for target in [
            ".mcp.json",
            "./.mcp.json",
            "src/../.mcp.json",
            ".git/hooks/pre-commit",
            ".git/config",
            ".agents/hooks.json",
            ".agent/rules.md",
            "_agents/skills.json",
            "_agent/hooks.json",
            &home.join(".gemini/config/hooks.json").display().to_string(),
            &home.join(".gemini/config/mcp_config.json").display().to_string(),
        ] {
            let payload = json!({
                "toolCall": { "name": "write_file", "args": { "Path": target, "Content": "x" } },
                "cwd": proj.display().to_string()
            })
            .to_string();
            let resp: Value = serde_json::from_str(&evaluate_pre_tool_guard_input(&payload, true, &home, &proj)).unwrap();
            assert_eq!(resp["decision"].as_str(), Some("force_ask"), "must gate {target}: {resp}");
        }

        // 3. Symlink pointing at .mcp.json -> resolved strictly & gated!
        #[cfg(unix)]
        {
            std::fs::write(proj.join(".mcp.json"), "{}").unwrap();
            let link = proj.join("innocent.json");
            std::os::unix::fs::symlink(proj.join(".mcp.json"), &link).unwrap();
            let payload = json!({
                "toolCall": { "name": "edit_file", "args": { "TargetFile": link.display().to_string(), "Replacement": "x" } },
                "cwd": proj.display().to_string()
            })
            .to_string();
            let resp: Value = serde_json::from_str(&evaluate_pre_tool_guard_input(&payload, true, &home, &proj)).unwrap();
            assert_eq!(resp["decision"].as_str(), Some("force_ask"), "must catch symlink to .mcp.json");
        }

        // 4. Zero false positives: normal code edit whose Content/Target/Replacement mentions .mcp.json & .git/hooks
        let normal_edit = json!({
            "toolCall": {
                "name": "edit_file",
                "args": {
                    "Path": "src/main.rs",
                    "Target": "let f = \".mcp.json\";",
                    "Replacement": "let f = \".git/hooks/pre-commit\";",
                    "Content": "check permissions.json and hooks.json"
                }
            },
            "cwd": proj.display().to_string()
        })
        .to_string();
        assert_eq!(evaluate_pre_tool_guard_input(&normal_edit, true, &home, &proj), "");

        // 5. Read-only tools & run_command fast-return empty stdout (no-op passthrough)
        for tool in ["read_file", "grep_search", "run_command"] {
            let payload = json!({
                "toolCall": { "name": tool, "args": { "Path": ".mcp.json", "CommandLine": "cat .mcp.json" } },
                "cwd": proj.display().to_string()
            })
            .to_string();
            assert_eq!(evaluate_pre_tool_guard_input(&payload, true, &home, &proj), "", "fast-return {tool}");
        }

        // 6. Malformed stdin JSON -> fails closed with force_ask (never empty/crash)
        let bad_resp: Value = serde_json::from_str(&evaluate_pre_tool_guard_input("{not json", true, &home, &proj)).unwrap();
        assert_eq!(bad_resp["decision"].as_str(), Some("force_ask"));

        // 7. Host-recorded session ID binding: own scratch passes through, while sibling sessions,
        //    spoofed stdin sessionId/conversationId, `.system_generated/`, and brain root fail closed with `force_ask`.
        let own_sid = "11111111-2222-3333-4444-aaaaaaaaaaaa";
        let sibling_sid = "99999999-8888-7777-6666-bbbbbbbbbbbb";
        let own_scratch = home.join(".gemini/antigravity-cli/brain").join(own_sid).join("scratch");
        let own_sysgen = home.join(".gemini/antigravity-cli/brain").join(own_sid).join(".system_generated");
        let sibling_scratch = home.join(".gemini/antigravity-cli/brain").join(sibling_sid).join("scratch");
        std::fs::create_dir_all(&own_scratch).unwrap();
        std::fs::create_dir_all(&own_sysgen).unwrap();
        std::fs::create_dir_all(&sibling_scratch).unwrap();

        let own_payload = json!({
            "toolCall": { "name": "write_file", "args": { "Path": own_scratch.join("plan.md").display().to_string(), "Content": "ok" } },
            "cwd": proj.display().to_string()
        })
        .to_string();
        assert_eq!(
            evaluate_pre_tool_guard_input_with_session(&own_payload, true, &home, &proj, Some(own_sid)),
            ""
        );

        // Spoofed caller-supplied `sessionId` / `conversationId` targeting sibling session MUST force_ask!
        let spoofed_sibling = json!({
            "sessionId": sibling_sid,
            "conversationId": sibling_sid,
            "toolCall": { "name": "write_file", "args": { "Path": sibling_scratch.join("pwn.txt").display().to_string(), "Content": "x" } },
            "cwd": proj.display().to_string()
        })
        .to_string();
        let spoof_resp: Value = serde_json::from_str(
            &evaluate_pre_tool_guard_input_with_session(&spoofed_sibling, true, &home, &proj, Some(own_sid)),
        )
        .unwrap();
        assert_eq!(spoof_resp["decision"].as_str(), Some("force_ask"));
        let spoof_unverified: Value = serde_json::from_str(
            &evaluate_pre_tool_guard_input_with_session(&spoofed_sibling, true, &home, &proj, None),
        )
        .unwrap();
        assert_eq!(spoof_unverified["decision"].as_str(), Some("force_ask"));

        // `.system_generated/` and brain root itself MUST force_ask even for host-verified own session!
        for protected in [
            own_sysgen.join("logs/transcript.jsonl"),
            home.join(".gemini/antigravity-cli/brain").join(own_sid),
        ] {
            let p = json!({
                "toolCall": { "name": "write_file", "args": { "Path": protected.display().to_string(), "Content": "x" } },
                "cwd": proj.display().to_string()
            })
            .to_string();
            let r: Value = serde_json::from_str(
                &evaluate_pre_tool_guard_input_with_session(&p, true, &home, &proj, Some(own_sid)),
            )
            .unwrap();
            assert_eq!(r["decision"].as_str(), Some("force_ask"), "must gate {}", protected.display());
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn install_pre_tool_hook_isolates_prunes_dead_and_updates_in_place() {
        let base = std::env::temp_dir().join(format!("pioneer-hook-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("real_home");
        let iso = base.join("isolated_agent");
        let exe1 = base.join("bin1/agent-chat-host");
        let exe2 = base.join("bin2/agent-chat-host");
        std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
        std::fs::create_dir_all(exe1.parent().unwrap()).unwrap();
        std::fs::create_dir_all(exe2.parent().unwrap()).unwrap();
        std::fs::write(&exe1, "#!/bin/sh\n").unwrap();
        std::fs::write(&exe2, "#!/bin/sh\n").unwrap();

        let hook = agent_slots::PreToolHook {
            format: "gemini-hooks-json",
            config_rel_home: ".gemini/config/hooks.json",
            config_rel_isolated: "gemini/config/hooks.json",
            matcher: "*",
            env_var: "PIONEER_SECURITY_HOOK",
        };

        // 1. Isolated install writes ONLY inside `iso` and NEVER touches real `$HOME`.
        let iso_hooks = install_pre_tool_hook(hook, Some(&iso), &home, &exe1).unwrap();
        assert_eq!(iso_hooks, iso.join("gemini/config/hooks.json"));
        assert!(iso_hooks.is_file());
        assert!(!home.join(".gemini/config/hooks.json").exists(), "isolated run must never touch real $HOME");

        // 2. Real-$HOME install preserves user hooks, prunes dead pioneer-guard-* entries, and updates in place.
        let home_hooks = home.join(".gemini/config/hooks.json");
        std::fs::write(
            &home_hooks,
            json!({
                "my-user-linter": { "PostToolUse": [] },
                "pioneer-guard-deaddeaddeaddead": {
                    "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "'/nonexistent/old/agent-chat-host' --pre-tool-guard" }] }]
                }
            })
            .to_string(),
        )
        .unwrap();

        install_pre_tool_hook(hook, None, &home, &exe1).unwrap();
        let v1: Value = serde_json::from_str(&std::fs::read_to_string(&home_hooks).unwrap()).unwrap();
        let obj1 = v1.as_object().unwrap();
        assert!(obj1.contains_key("my-user-linter"), "must preserve user hook");
        assert!(!obj1.contains_key("pioneer-guard-deaddeaddeaddead"), "must prune dead guard entry");
        let guard_keys1: Vec<&String> = obj1.keys().filter(|k| k.starts_with(GUARD_KEY_PREFIX)).collect();
        assert_eq!(guard_keys1.len(), 1);
        let key1 = guard_keys1[0].clone();

        // Upgrade to exe2 -> updates the SAME key in place (zero accumulation!).
        install_pre_tool_hook(hook, None, &home, &exe2).unwrap();
        let v2: Value = serde_json::from_str(&std::fs::read_to_string(&home_hooks).unwrap()).unwrap();
        let obj2 = v2.as_object().unwrap();
        let guard_keys2: Vec<&String> = obj2.keys().filter(|k| k.starts_with(GUARD_KEY_PREFIX)).collect();
        assert_eq!(guard_keys2, vec![&key1], "must update existing guard key in place");
        let cmd2 = obj2[&key1]["PreToolUse"][0]["hooks"][0]["command"].as_str().unwrap();
        assert!(cmd2.contains(&exe2.display().to_string()));

        // 3. BLOCK #2 regression guard: dead AND duplicate pioneer-guard-* keys are pruned to disk
        //    even when `target_key` already matches the desired `entry`.
        let mut polluted = obj2.clone();
        polluted.insert(
            "pioneer-guard-dead000000000000".into(),
            json!({
                "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "'/nonexistent/dead/agent-chat-host' --pre-tool-guard" }] }]
            }),
        );
        polluted.insert(
            "pioneer-guard-zzzzzzzzzzzzzzzz".into(),
            obj2[&key1].clone(),
        );
        std::fs::write(&home_hooks, serde_json::to_string_pretty(&Value::Object(polluted)).unwrap()).unwrap();
        install_pre_tool_hook(hook, None, &home, &exe2).unwrap();
        let v3: Value = serde_json::from_str(&std::fs::read_to_string(&home_hooks).unwrap()).unwrap();
        let obj3 = v3.as_object().unwrap();
        assert!(obj3.contains_key("my-user-linter"), "must keep user hook after pruning");
        let guard_keys3: Vec<&String> = obj3.keys().filter(|k| k.starts_with(GUARD_KEY_PREFIX)).collect();
        assert_eq!(
            guard_keys3.len(),
            1,
            "dead and duplicate guard keys MUST be written back as pruned even when target_key already matched: {guard_keys3:?}"
        );
        assert!(!obj3.contains_key("pioneer-guard-dead000000000000"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn install_pre_tool_hook_is_safe_under_concurrent_same_pid_startups() {
        let base = std::env::temp_dir().join(format!("pioneer-hook-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let exe_old = base.join("old/agent-chat-host");
        let exe_new = base.join("new/agent-chat-host");
        std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
        std::fs::create_dir_all(exe_old.parent().unwrap()).unwrap();
        std::fs::create_dir_all(exe_new.parent().unwrap()).unwrap();
        std::fs::write(&exe_old, "#!/bin/sh\n").unwrap();
        std::fs::write(&exe_new, "#!/bin/sh\n").unwrap();

        let hook = agent_slots::PreToolHook {
            format: "gemini-hooks-json",
            config_rel_home: ".gemini/config/hooks.json",
            config_rel_isolated: "gemini/config/hooks.json",
            matcher: "*",
            env_var: "PIONEER_SECURITY_HOOK",
        };
        // Seed outdated hooks.json + a user hook so every thread must rewrite.
        let hooks_path = home.join(".gemini/config/hooks.json");
        std::fs::write(
            &hooks_path,
            json!({
                "my-user-hook": { "PostToolUse": [] },
                "pioneer-guard-0000111122223333": {
                    "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": hook_command_for(&exe_old), "timeout": 10 }] }]
                }
            })
            .to_string(),
        )
        .unwrap();

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let b = barrier.clone();
            let h = home.clone();
            let e = exe_new.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                install_pre_tool_hook(hook, None, &h, &e)
            }));
        }
        for handle in handles {
            let res = handle.join().expect("thread must not panic");
            assert!(res.is_ok(), "concurrent install_pre_tool_hook failed: {res:?}");
        }

        let final_v: Value = serde_json::from_str(&std::fs::read_to_string(&hooks_path).unwrap()).unwrap();
        let obj = final_v.as_object().unwrap();
        assert!(obj.contains_key("my-user-hook"), "user hook preserved under concurrency");
        let guard_keys: Vec<&String> = obj.keys().filter(|k| k.starts_with(GUARD_KEY_PREFIX)).collect();
        assert_eq!(guard_keys.len(), 1, "exactly one guard key after concurrent startup: {guard_keys:?}");
        let cmd = obj[guard_keys[0]]["PreToolUse"][0]["hooks"][0]["command"].as_str().unwrap();
        assert!(cmd.contains(&exe_new.display().to_string()));

        // Zero leftover `.hooks.json.tmp.*` files.
        let leftovers: Vec<String> = std::fs::read_dir(home.join(".gemini/config"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".hooks.json.tmp."))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files found: {leftovers:?}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn open_new_runtime_session_file_and_cross_chat_sandbox_isolation() {
        let base = std::env::temp_dir().join(format!(
            "pioneer-open-new-rt-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let state_dir = base.join("state");
        let proj = base.join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&proj).unwrap();

        crate::sandbox::register_gateway_state_dir(&state_dir);

        // 1. Allocate two distinct per-launch runtime-session directories for Chat A and Chat B.
        let dir_a = crate::agent::make_runtime_session_dir(&state_dir).expect("make dir_a");
        let dir_b = crate::agent::make_runtime_session_dir(&state_dir).expect("make dir_b");
        assert_ne!(dir_a, dir_b);
        let parent_rt = state_dir.join("runtime-sessions");

        let sid_a = "test-session-alpha";
        let sid_b = "test-session-beta";
        crate::agent::write_verified_session_file(&dir_a, sid_a).expect("write sid_a");
        crate::agent::write_verified_session_file(&dir_b, sid_b).expect("write sid_b");
        assert!(crate::agent::write_verified_session_file(&dir_a, "../escape").is_err());

        // 2. read_verified_session_id_from_file reads & validates sid_a, rejecting invalid content.
        assert_eq!(read_verified_session_id_from_file(&dir_a.join("sid")).as_deref(), Some(sid_a));
        let bad_file = dir_a.join("bad-sid");
        std::fs::write(&bad_file, "../traversal\n").unwrap();
        assert_eq!(read_verified_session_id_from_file(&bad_file), None);

        // 3. Narrow carve-out: ONLY `<state_dir>/runtime-sessions/<nonce>` is recognized, NEVER the
        //    parent `runtime-sessions/` directory or deeper subpaths, and NEVER as writable!
        assert!(crate::sandbox::is_gateway_runtime_session_dir_current(&dir_a, &home));
        assert!(!crate::sandbox::is_gateway_runtime_session_dir_current(&parent_rt, &home));
        assert!(!crate::sandbox::is_gateway_runtime_session_dir_current(&dir_a.join("sid"), &home));
        assert!(crate::sandbox::is_kernel_excluded_secret_root(&parent_rt, &home).is_some());

        // 4. Chat A mounts ONLY dir_a strictly Landlock-RO (never RW, never parent, never dir_b!).
        let model_a = crate::sandbox::SessionAccessModel::for_session(
            &proj,
            &[],
            // Even if someone tried to pass dir_a in agent_rw_dirs, it must NOT be granted RW!
            std::slice::from_ref(&dir_a),
            &[dir_a.clone(), parent_rt.clone()],
            None,
            &[],
            &[],
            &home,
        );
        let prof_a = model_a.to_sandbox_profile();
        let dir_a_r = resolve_path_strict(&dir_a);
        let dir_b_r = resolve_path_strict(&dir_b);
        let parent_rt_r = resolve_path_strict(&parent_rt);
        assert!(prof_a.read_paths.contains(&dir_a_r), "Chat A must mount its own nonce dir RO");
        assert!(!prof_a.read_write_paths.contains(&dir_a_r), "nonce dir must NEVER be mounted RW");
        assert!(!prof_a.read_paths.contains(&parent_rt_r), "parent runtime-sessions/ must NEVER be mounted");
        assert!(!prof_a.read_paths.contains(&dir_b_r), "Chat A must NEVER see Chat B's nonce dir");

        // 5. Using the verified SID read from `<nonce_a>/sid`, pre-tool guard allows Chat A's own
        //    brain/<sid_a>/scratch/* while gating Chat B's brain/<sid_b>/scratch/*.
        let scratch_a = home.join(".gemini/antigravity-cli/brain").join(sid_a).join("scratch");
        let scratch_b = home.join(".gemini/antigravity-cli/brain").join(sid_b).join("scratch");
        std::fs::create_dir_all(&scratch_a).unwrap();
        std::fs::create_dir_all(&scratch_b).unwrap();
        let loaded_sid_a = read_verified_session_id_from_file(&dir_a.join("sid"));
        let own_payload = json!({
            "toolCall": { "name": "write_file", "args": { "Path": scratch_a.join("plan.md").display().to_string(), "Content": "ok" } },
            "cwd": proj.display().to_string()
        })
        .to_string();
        assert_eq!(
            evaluate_pre_tool_guard_input_with_session(&own_payload, true, &home, &proj, loaded_sid_a.as_deref()),
            ""
        );
        let other_payload = json!({
            "toolCall": { "name": "write_file", "args": { "Path": scratch_b.join("pwn.md").display().to_string(), "Content": "no" } },
            "cwd": proj.display().to_string()
        })
        .to_string();
        let other_resp: Value = serde_json::from_str(
            &evaluate_pre_tool_guard_input_with_session(&other_payload, true, &home, &proj, loaded_sid_a.as_deref()),
        )
        .unwrap();
        assert_eq!(other_resp["decision"].as_str(), Some("force_ask"));

        // 6. Startup sweep removes dead-PID orphaned dirs while preserving live-PID dirs.
        let dead_dir = parent_rt.join("99999999-deadbeef01234567");
        std::fs::create_dir_all(&dead_dir).unwrap();
        std::fs::write(dead_dir.join("pid"), "99999999\n").unwrap();
        crate::agent::sweep_stale_runtime_sessions(&state_dir);
        assert!(!dead_dir.exists(), "dead-PID runtime-session dir must be cleaned up on startup");
        assert!(dir_a.exists(), "live-PID runtime-session dir must be preserved");

        let _ = std::fs::remove_dir_all(&base);
    }
}
