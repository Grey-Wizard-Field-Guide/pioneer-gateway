//! Clean one-shot host execution for privileged commands (Q4 Category 1).
//!
//! Because a Landlock-sandboxed agent inherits `PR_SET_NO_NEW_PRIVS`, setuid binaries like `sudo`
//! cannot elevate privileges inside the sandboxed child. When the owner explicitly approves a
//! `BreakGlassInfo { host_exec: true, .. }` card from a rendered Editor page, the Gateway runs
//! that single approved command on the host and returns its exit code + stdout/stderr cleanly.
//!
//! When elevation requires a password, the owner may enter a one-time password in the approval card
//! over authenticated `/ws`. It is piped directly to `sudo -S -p ''` over stdin in memory, zeroized
//! immediately after write, and is NEVER placed on argv, env, logs, disk, or agent output.

use std::path::Path;
use std::time::Duration;

use tokio::io::AsyncWriteExt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakGlassOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Zeroize a secret byte vector in memory using volatile writes before dropping.
fn zeroize_bytes(buf: &mut Vec<u8>) {
    for b in buf.iter_mut() {
        // SAFETY: `b` is a valid, aligned mutable reference inside `buf`.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    buf.clear();
}

/// Zeroize an owned secret `String`'s heap buffer in memory using volatile writes before dropping.
pub fn zeroize_string(s: String) {
    let mut bytes = s.into_bytes();
    zeroize_bytes(&mut bytes);
}

/// Move (never clone) any one-time host elevation secret out of a permission response's `_meta`.
/// Returns `None` (zeroizing any empty buffer) if absent or blank.
pub fn take_host_auth_secret(
    meta: &mut Option<serde_json::Map<String, serde_json::Value>>,
) -> Option<String> {
    let val = meta.as_mut()?.remove(wire::perms::BREAK_GLASS_SECRET_META)?;
    match val {
        serde_json::Value::String(s) if !s.is_empty() => Some(s),
        serde_json::Value::String(s) => {
            zeroize_string(s);
            None
        }
        _ => None,
    }
}

/// Rewrite `sudo ` invocations to `sudo -S -p '' ` when piping a one-time password on stdin
/// (unless `-S` is already specified) so `sudo` reads from stdin without prompting a TTY.
pub fn inject_sudo_stdin_flag(command: &str) -> String {
    let mut out = String::with_capacity(command.len() + 16);
    let bytes = command.as_bytes();
    let mut i = 0;
    let mut at_cmd_start = true;
    let (mut sq, mut dq) = (false, false);
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c == '\'' && !dq {
            sq = !sq;
            out.push(c);
            at_cmd_start = false;
            i += 1;
            continue;
        }
        if c == '"' && !sq {
            dq = !dq;
            out.push(c);
            at_cmd_start = false;
            i += 1;
            continue;
        }
        if !sq && !dq {
            if c == ';' || c == '\n' || c == '|' || c == '&' {
                at_cmd_start = true;
                out.push(c);
                i += 1;
                continue;
            }
            if at_cmd_start && c.is_ascii_whitespace() {
                out.push(c);
                i += 1;
                continue;
            }
            if at_cmd_start && command[i..].starts_with("sudo") {
                let after = command[i + 4..].chars().next();
                if after.is_some_and(|ch| ch.is_ascii_whitespace()) {
                    let rest = &command[i + 4..];
                    let already_s = rest
                        .split_whitespace()
                        .take_while(|t| t.starts_with('-'))
                        .any(|t| t == "-S" || t == "--stdin" || (t.starts_with('-') && !t.starts_with("--") && t.contains('S')));
                    if already_s {
                        out.push_str("sudo");
                    } else {
                        out.push_str("sudo -S -p ''");
                    }
                    i += 4;
                    at_cmd_start = false;
                    continue;
                }
            }
            at_cmd_start = false;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Scrub an exact secret string (len >= 4) from command stdout/stderr so a password
/// accidentally echoed by a command or error message can never leak back to logs or agent output.
pub fn scrub_secret_from_text(text: &str, secret: &str) -> String {
    if secret.len() < 4 || text.is_empty() || !text.contains(secret) {
        return text.to_owned();
    }
    text.replace(secret, "[REDACTED]")
}

/// Run a single owner-approved privileged command on the host with a hard timeout.
/// MUST ONLY be called after an explicit owner click on a `BREAK_GLASS_ID` card from a rendered page.
///
/// Security contract:
/// Best-effort invalidation of any cached `sudo` timestamp so credentials do not linger
/// after a single approved break-glass command finishes.
async fn invalidate_sudo_timestamp_with(sudo_bin: &str, cwd: &Path) {
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new(sudo_bin)
            .arg("-k")
            .current_dir(cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status(),
    )
    .await;
}

/// Execute a single owner-approved break-glass host command cleanly via `/bin/sh -c` with a hard timeout.
///
/// Security invariants:
/// - Never pipe the owner's password into `/bin/sh -c <command>` stdin (a non-sudo or chained command
///   could read stdin directly).
/// - When a password is provided, authenticate first via standalone `sudo -S -p '' -v` (direct exec,
///   zero shell), zeroize the buffer immediately, verify non-interactive timestamp persistence via
///   `sudo -n true` (failing closed on `timestamp_timeout=0` hosts), and only then execute `/bin/sh -c`
///   with `Stdio::null()` stdin.
/// - Always run best-effort `sudo -k` cleanup when returning after a password-authenticated attempt
///   (success, non-zero exit, spawn/wait error, or timeout) so cached sudo timestamps do not linger.
/// - Scrub the exact password string (when length >= 4) from stdout/stderr before returning.
pub async fn run_host_break_glass(
    command: &str,
    cwd: &Path,
    timeout: Duration,
    password: Option<String>,
) -> Result<BreakGlassOutput, String> {
    let mut pw_bytes = password.filter(|s| !s.is_empty()).map(String::into_bytes);
    let mut scrub_bytes: Option<Vec<u8>> = pw_bytes
        .as_ref()
        .filter(|b| b.len() >= 4)
        .cloned();
    let mut sudo_attempted = false;

    let scrub = |raw: String, needle: &Option<Vec<u8>>| -> String {
        match needle.as_deref().and_then(|b| std::str::from_utf8(b).ok()) {
            Some(sec) => scrub_secret_from_text(&raw, sec),
            None => raw,
        }
    };

    if let Some(mut secret) = pw_bytes.take() {
        sudo_attempted = true;
        let auth_timeout = timeout.min(Duration::from_secs(15));
        let mut sudo_v = tokio::process::Command::new("sudo");
        sudo_v
            .args(["-S", "-p", "", "-v"])
            .current_dir(cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut auth_child = match sudo_v.spawn() {
            Ok(c) => c,
            Err(e) => {
                zeroize_bytes(&mut secret);
                if let Some(ref mut sb) = scrub_bytes {
                    zeroize_bytes(sb);
                }
                return Err(format!("spawn sudo -v: {e}"));
            }
        };
        if let Some(mut stdin) = auth_child.stdin.take() {
            let mut payload = Vec::with_capacity(secret.len() + 1);
            payload.extend_from_slice(&secret);
            payload.push(b'\n');
            zeroize_bytes(&mut secret);
            let _ = stdin.write_all(&payload).await;
            let _ = stdin.flush().await;
            zeroize_bytes(&mut payload);
            drop(stdin);
        } else {
            zeroize_bytes(&mut secret);
        }
        let auth_out = match tokio::time::timeout(auth_timeout, auth_child.wait_with_output()).await {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => {
                if let Some(ref mut sb) = scrub_bytes {
                    zeroize_bytes(sb);
                }
                invalidate_sudo_timestamp_with("sudo", cwd).await;
                return Err(format!("wait sudo -v: {e}"));
            }
            Err(_) => {
                if let Some(ref mut sb) = scrub_bytes {
                    zeroize_bytes(sb);
                }
                invalidate_sudo_timestamp_with("sudo", cwd).await;
                return Err("sudo authentication timed out".into());
            }
        };
        if !auth_out.status.success() {
            let exit_code = auth_out.status.code().unwrap_or(1);
            let stdout = scrub(String::from_utf8_lossy(&auth_out.stdout).into_owned(), &scrub_bytes);
            let stderr = scrub(String::from_utf8_lossy(&auth_out.stderr).into_owned(), &scrub_bytes);
            if let Some(ref mut sb) = scrub_bytes {
                zeroize_bytes(sb);
            }
            invalidate_sudo_timestamp_with("sudo", cwd).await;
            return Ok(BreakGlassOutput { exit_code, stdout, stderr });
        }

        // Verify cached sudo credential persists across processes (`timestamp_timeout=0` hosts fail closed).
        let check = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::process::Command::new("sudo")
                .args(["-n", "true"])
                .current_dir(cwd)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status(),
        )
        .await;
        let persisted = matches!(check, Ok(Ok(st)) if st.success());
        if !persisted {
            if let Some(ref mut sb) = scrub_bytes {
                zeroize_bytes(sb);
            }
            invalidate_sudo_timestamp_with("sudo", cwd).await;
            return Ok(BreakGlassOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: "sudo credentials did not persist after authentication (this host may have timestamp_timeout=0). Run this command directly in your terminal instead.".into(),
            });
        }
    }

    let mut cmd = tokio::process::Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    crate::sandbox::strip_secret_env_tokio(&mut cmd);

    let result = match cmd.spawn() {
        Err(e) => Err(format!("spawn host command: {e}")),
        Ok(child) => match tokio::time::timeout(timeout, child.wait_with_output()).await {
            Ok(Ok(out)) => {
                let exit_code = out.status.code().unwrap_or(-1);
                let stdout = scrub(String::from_utf8_lossy(&out.stdout).into_owned(), &scrub_bytes);
                let mut stderr = scrub(String::from_utf8_lossy(&out.stderr).into_owned(), &scrub_bytes);
                if exit_code != 0 {
                    let low = stderr.to_ascii_lowercase();
                    if low.contains("a password is required") || low.contains("no tty present") || low.contains("terminal is required") {
                        if !stderr.ends_with('\n') && !stderr.is_empty() {
                            stderr.push('\n');
                        }
                        stderr.push_str("Tip: enter your host password in the approval card when approving commands that require sudo authentication.");
                    }
                }
                Ok(BreakGlassOutput { exit_code, stdout, stderr })
            }
            Ok(Err(e)) => Err(format!("wait host command: {e}")),
            Err(_) => Err(format!("host command timed out after {}s", timeout.as_secs())),
        },
    };

    if let Some(ref mut sb) = scrub_bytes {
        zeroize_bytes(sb);
    }
    if sudo_attempted {
        invalidate_sudo_timestamp_with("sudo", cwd).await;
    }
    result
}

#[cfg(test)]
mod tests {
    use crate::policy::{BoundaryTriager, RiskTriager, ServicePorts, TriageContext, TriageDecision, classify_action};
    use wire::{
        AgentId, PortBlock,
        perms::{AnsweredBy, BreakGlassCategory, Permissions, SandboxKind},
    };

    #[test]
    fn wall2_smooth_project_default_vs_services_vs_owner_break_glass() {
        let base = std::env::temp_dir().join(format!("pioneer-wall2-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = home.join("Projects/app");
        let mailbox = home.join("agent-mailbox");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&mailbox).unwrap();

        let services = ServicePorts {
            project_ranges: vec![PortBlock { first: 8740, last: 8759 }],
            project_service_ports: vec![8742],
            custom_protected: vec![9990],
            dev_unprotected: vec![PortBlock { first: 8911, last: 8911 }],
            ..ServicePorts::default()
        };
        let agent = AgentId("antigravity".into());
        // Accept all is OFF!
        let policy = Permissions::default();
        let triager = BoundaryTriager;

        let eval = |subj: crate::risk::Subject, sb: SandboxKind| -> TriageDecision {
            let active = sb != SandboxKind::None;
            let model = crate::sandbox::SessionAccessModel::for_session(
                &proj,
                &[],
                &[],
                &[],
                Some(&mailbox),
                &policy.disk_grants,
                &policy.projects,
                &home,
            );
            let action = classify_action(&subj, &model, &services, active);
            let ctx = TriageContext {
                session_id: "chat-1",
                agent_id: &agent,
                folder: &proj,
                projects: std::slice::from_ref(&proj),
                service_ports: &services,
                sandbox: sb,
                sandbox_intentionally_off: false,
                sandbox_active_in_process: active,
                accept_all_enabled: true,
                policy: &policy,
                action: &action,
                improved_chips: false,
            };
            triager.triage(&ctx)
        };

        // 1. Smooth Project Default (Landlock ON, Accept all OFF): normal project work flows on turn 1!
        for subj in [
            crate::risk::Subject::Read(vec![proj.join("src/main.rs")]),
            crate::risk::Subject::Edit(vec![proj.join("src/main.rs")]),
            crate::risk::Subject::Command("cargo test --workspace".into()),
            crate::risk::Subject::Command("curl -s -X POST http://127.0.0.1:8742/api/docs -d '{}'".into()), // project's own service!
            crate::risk::Subject::Command("curl -s http://127.0.0.1:8701/health".into()), // read-only query on Memory store
            crate::risk::Subject::Command("curl -s -X POST http://127.0.0.1:8911/api/test -d '{}'".into()), // dev-unprotected port
            crate::risk::Subject::Mcp { server: "pioneer".into(), tool: "service_list".into() },
            crate::risk::Subject::Mcp { server: "dt".into(), tool: "search".into() },
        ] {
            assert!(
                matches!(eval(subj.clone(), SandboxKind::Landlock), TriageDecision::Allow { by: AnsweredBy::ProjectDefault, .. }),
                "expected Smooth Project Default allow for {subj:?}"
            );
        }

        // 2. Never silently unsandboxed: when SandboxKind::None, local commands & edits MUST prompt (NOT auto-allowed).
        assert!(matches!(
            eval(crate::risk::Subject::Command("cargo test --workspace".into()), SandboxKind::None),
            TriageDecision::Prompt { break_glass: None, .. }
        ));

        // 3. Third-party MCP asks on first use (with tool + server chips).
        assert!(matches!(
            eval(crate::risk::Subject::Mcp { server: "docs-mcp".into(), tool: "doc_read".into() }, SandboxKind::Landlock),
            TriageDecision::Prompt { break_glass: None, .. }
        ));

        // 4. All 5 Owner-Only Break-Glass categories ALWAYS halt (even with Landlock ON AND even with Accept all ON!).
        // Also verify outside write offers an honest inline folder grant card (NOT a generic break-glass card),
        // and kernel-excluded secret roots (`~/.ssh`) return a hard non-approvable block under Landlock.
        let mut accept_all_policy = Permissions::default();
        accept_all_policy.accept_all.push("chat-1".into());
        let accept_model = crate::sandbox::SessionAccessModel::for_session(
            &proj,
            &[],
            &[],
            &[],
            Some(&mailbox),
            &accept_all_policy.disk_grants,
            &accept_all_policy.projects,
            &home,
        );
        let bg_cases: &[(&str, crate::risk::Subject, BreakGlassCategory, bool, bool)] = &[
            ("sudo", crate::risk::Subject::Command("sudo systemctl restart foo".into()), BreakGlassCategory::HostPrivilege, true, false),
            ("ssh secret", crate::risk::Subject::Command("cat ~/.ssh/id_rsa".into()), BreakGlassCategory::Secrets, false, true),
            (".env edit", crate::risk::Subject::Edit(vec![proj.join(".env")]), BreakGlassCategory::Secrets, false, false),
            ("memory write", crate::risk::Subject::Command("curl -X POST http://127.0.0.1:8701/sessions -d '{}'".into()), BreakGlassCategory::ProdInfra, false, false),
            ("gateway admin", crate::risk::Subject::Command("curl http://127.0.0.1:8700/api/admin".into()), BreakGlassCategory::ProdInfra, false, false),
            ("seaweedfs", crate::risk::Subject::Command("curl http://127.0.0.1:8703/buckets".into()), BreakGlassCategory::ProdInfra, false, false),
            ("custom protected port", crate::risk::Subject::Command("curl -X DELETE http://127.0.0.1:9990/x".into()), BreakGlassCategory::ProdInfra, false, false),
            ("git push force", crate::risk::Subject::Command("git push --force origin main".into()), BreakGlassCategory::IrreversibleExternal, false, false),
            ("mcp.json edit", crate::risk::Subject::Edit(vec![proj.join(".mcp.json")]), BreakGlassCategory::SecurityConfig, false, false),
            ("permissions.json redirect", crate::risk::Subject::Command("echo {} > permissions.json".into()), BreakGlassCategory::SecurityConfig, false, false),
        ];
        for (name, subj, expected_cat, expected_host_exec, expected_hard_block) in bg_cases {
            let action = classify_action(subj, &accept_model, &services, true);
            let ctx = TriageContext {
                session_id: "chat-1",
                agent_id: &agent,
                folder: &proj,
                projects: std::slice::from_ref(&proj),
                service_ports: &services,
                sandbox: SandboxKind::Landlock,
                sandbox_intentionally_off: false,
                sandbox_active_in_process: true,
                accept_all_enabled: true,
                policy: &accept_all_policy,
                action: &action,
                improved_chips: false,
            };
            match triager.triage(&ctx) {
                TriageDecision::Prompt { break_glass: Some(bg), card, folder_grant } => {
                    assert!(folder_grant.is_none(), "{name}: break-glass/hard-block must not offer folder grant");
                    assert_eq!(bg.category, *expected_cat, "{name}: wrong category {bg:?}");
                    assert_eq!(bg.host_exec, *expected_host_exec, "{name}: wrong host_exec {bg:?}");
                    assert_eq!(bg.hard_block, *expected_hard_block, "{name}: wrong hard_block {bg:?}");
                    assert!(card.pieces.iter().all(|p| p.chips.is_empty()), "{name}: break-glass must offer no Always-allow chips");
                    // Finding #7: zero internal jargon in user-facing card reason.
                    for jargon in ["Break-Glass", "Break Glass", "Wall 1", "Wall 2", "LSM", "Disk Guard"] {
                        assert!(!card.reason.contains(jargon), "{name}: user-facing card reason must not contain {jargon:?}: {}", card.reason);
                    }
                }
                other => panic!("{name}: expected manual-approval prompt, got {other:?}"),
            }
        }
        // Outside non-secret write prompts with honest inline folder exception (requires restart when Landlock active).
        let outside_edit = crate::risk::Subject::Edit(vec![std::path::PathBuf::from("/opt/pioneer-outside-test/file.txt")]);
        let outside_action = classify_action(&outside_edit, &accept_model, &services, true);
        let outside_ctx = TriageContext {
            session_id: "chat-1",
            agent_id: &agent,
            folder: &proj,
            projects: std::slice::from_ref(&proj),
            service_ports: &services,
            sandbox: SandboxKind::Landlock,
            sandbox_intentionally_off: false,
            sandbox_active_in_process: true,
            accept_all_enabled: true,
            policy: &accept_all_policy,
            action: &outside_action,
            improved_chips: false,
        };
        match triager.triage(&outside_ctx) {
            TriageDecision::Prompt { break_glass: None, folder_grant: Some(fg), .. } => {
                assert!(fg.sandbox_active_in_process);
                assert_eq!(fg.default_access, wire::perms::DiskAccess::READ_WRITE);
            }
            other => panic!("outside write should prompt with inline folder grant, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Finding #1: Single unified policy engine — Pioneer mail writes and saved Application Grants
    /// behave identically with OS file protection Off (`sandbox_intentionally_off = true`) and On (`Landlock`).
    #[test]
    fn unified_policy_engine_matches_with_sandbox_off_and_on() {
        let base = std::env::temp_dir().join(format!("pioneer-unified-policy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = home.join("Projects/app");
        let mailbox = home.join("agent-mailbox");
        let to_lead = mailbox.join("to-lead-alpha");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&to_lead).unwrap();

        let agent = AgentId("antigravity".into());
        let services = ServicePorts::default();
        let mut policy = Permissions::default();
        policy.rows.push(wire::perms::AllowRow {
            id: "allow-1".into(),
            scope: wire::Scope::McpTool { server: "docs-mcp".into(), tool: "doc_read".into() },
            agents: vec![agent.clone()],
            all: false,
            created_at: String::new(),
            grant_scope: Some(wire::perms::GrantScope::Project { folder: proj.display().to_string() }),
        });

        let mail_file = to_lead.join("20260101-1200-test.md");
        let mail_cmd = crate::risk::Subject::Command(format!("cat <<'EOF' > {}\nhello\nEOF", mail_file.display()));
        let mail_edit = crate::risk::Subject::Edit(vec![mail_file.clone()]);
        let saved_mcp = crate::risk::Subject::Mcp { server: "docs-mcp".into(), tool: "doc_read".into() };
        let sudo_cmd = crate::risk::Subject::Command("sudo --version".into());

        let unified_model = crate::sandbox::SessionAccessModel::for_session(
            &proj,
            &[],
            &[],
            &[],
            Some(&mailbox),
            &policy.disk_grants,
            &policy.projects,
            &home,
        );
        for (sandbox, intentionally_off) in [(SandboxKind::Landlock, false), (SandboxKind::None, true)] {
            let active = sandbox != SandboxKind::None;
            // Direct project file edits remain smooth in both modes.
            let edit_action = classify_action(&mail_edit, &unified_model, &services, active);
            let edit_ctx = TriageContext {
                session_id: "c1",
                agent_id: &agent,
                folder: &proj,
                projects: std::slice::from_ref(&proj),
                service_ports: &services,
                sandbox,
                sandbox_intentionally_off: intentionally_off,
                sandbox_active_in_process: active,
                accept_all_enabled: true,
                policy: &policy,
                action: &edit_action,
                improved_chips: false,
            };
            assert!(
                matches!(BoundaryTriager.triage(&edit_ctx), TriageDecision::Allow { by: AnsweredBy::ProjectDefault, .. }),
                "Pioneer mail edit must auto-allow identically (sandbox={sandbox:?}, off={intentionally_off})"
            );
            // Shell commands auto-allow under active OS protection, and prompt cleanly when OS protection is Off.
            let cmd_action = classify_action(&mail_cmd, &unified_model, &services, active);
            let cmd_ctx = TriageContext {
                session_id: "c1",
                agent_id: &agent,
                folder: &proj,
                projects: std::slice::from_ref(&proj),
                service_ports: &services,
                sandbox,
                sandbox_intentionally_off: intentionally_off,
                sandbox_active_in_process: active,
                accept_all_enabled: true,
                policy: &policy,
                action: &cmd_action,
                improved_chips: false,
            };
            if active {
                assert!(
                    matches!(BoundaryTriager.triage(&cmd_ctx), TriageDecision::Allow { by: AnsweredBy::ProjectDefault, .. }),
                    "LocalWorkspaceCommand must auto-allow when OS protection is active"
                );
            } else {
                assert!(
                    matches!(BoundaryTriager.triage(&cmd_ctx), TriageDecision::Prompt { break_glass: None, .. }),
                    "LocalWorkspaceCommand must prompt cleanly when OS protection is Off"
                );
            }
            // Saved Application Grant behaves identically in both modes.
            let mcp_action = classify_action(&saved_mcp, &unified_model, &services, active);
            let mcp_ctx = TriageContext {
                session_id: "c1",
                agent_id: &agent,
                folder: &proj,
                projects: std::slice::from_ref(&proj),
                service_ports: &services,
                sandbox,
                sandbox_intentionally_off: intentionally_off,
                sandbox_active_in_process: active,
                accept_all_enabled: true,
                policy: &policy,
                action: &mcp_action,
                improved_chips: false,
            };
            assert!(
                matches!(BoundaryTriager.triage(&mcp_ctx), TriageDecision::Allow { by: AnsweredBy::AlwaysAllow, .. }),
                "saved MCP grant must allow identically (sandbox={sandbox:?}, off={intentionally_off})"
            );
            // Manual-approval ceiling still halts in both modes.
            let sudo_action = classify_action(&sudo_cmd, &unified_model, &services, active);
            let sudo_ctx = TriageContext {
                session_id: "c1",
                agent_id: &agent,
                folder: &proj,
                projects: std::slice::from_ref(&proj),
                service_ports: &services,
                sandbox,
                sandbox_intentionally_off: intentionally_off,
                sandbox_active_in_process: active,
                accept_all_enabled: true,
                policy: &policy,
                action: &sudo_action,
                improved_chips: false,
            };
            assert!(
                matches!(BoundaryTriager.triage(&sudo_ctx), TriageDecision::Prompt { break_glass: Some(_), .. }),
                "sudo must still require manual approval (sandbox={sandbox:?}, off={intentionally_off})"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    /// `RTA-04`: one-time sudo password is ONLY piped to standalone `sudo -S -p '' -v`, NEVER to `/bin/sh -c`
    /// stdin; `timestamp_timeout=0` fails closed; and any password (len >= 4) is scrubbed from stdout/stderr.
    #[tokio::test]
    async fn host_exec_never_pipes_password_to_shell_and_scrubs_output() {
        assert_eq!(super::scrub_secret_from_text("err: TopSecret99 leaked", "TopSecret99"), "err: [REDACTED] leaked");
        assert_eq!(super::scrub_secret_from_text("abc ok", "abc"), "abc ok");

        // Without password, `/bin/sh -c` receives `Stdio::null()` stdin (immediate EOF).
        let out_null = super::run_host_break_glass(
            "IFS= read -r line; printf 'GOT:%s' \"$line\"",
            std::path::Path::new("/tmp"),
            std::time::Duration::from_secs(5),
            None,
        )
        .await
        .expect("run host command");
        assert_eq!(out_null.exit_code, 0);
        assert_eq!(out_null.stdout, "GOT:");

        // With a fake `sudo` binary ahead on PATH:
        // 1) `sudo -S -p '' -v` receives the password; `sudo -n true` succeeds -> `/bin/sh -c` stdin is STILL empty
        //    AND echoed password in stdout/stderr is scrubbed to `[REDACTED]`.
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("pioneer-sudo-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let bin_ok = base.join("bin-ok");
        let bin_zero = base.join("bin-zero");
        std::fs::create_dir_all(&bin_ok).unwrap();
        std::fs::create_dir_all(&bin_zero).unwrap();
        let sudo_ok = bin_ok.join("sudo");
        let k_ok_log = base.join("k-ok.log");
        let k_zero_log = base.join("k-zero.log");
        std::fs::write(
            &sudo_ok,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"-k\" ]; then echo k >> \"{}\"; exit 0; fi\nif [ \"$1\" = \"-S\" ]; then read -r pw; [ \"$pw\" = \"MySudoSecret42\" ] && exit 0 || exit 1; fi\nif [ \"$1\" = \"-n\" ]; then exit 0; fi\nexit 0\n",
                k_ok_log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sudo_ok, std::fs::Permissions::from_mode(0o755)).unwrap();

        let sudo_zero = bin_zero.join("sudo");
        std::fs::write(
            &sudo_zero,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"-k\" ]; then echo k >> \"{}\"; exit 0; fi\nif [ \"$1\" = \"-S\" ]; then read -r pw; exit 0; fi\nif [ \"$1\" = \"-n\" ]; then exit 1; fi\nexit 1\n",
                k_zero_log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sudo_zero, std::fs::Permissions::from_mode(0o755)).unwrap();

        let orig_path = std::env::var("PATH").unwrap_or_default();
        // SAFETY: isolated test verifying stub sudo on PATH; restored immediately below.
        unsafe { std::env::set_var("PATH", format!("{}:{orig_path}", bin_ok.display())) };
        let out_ok = super::run_host_break_glass(
            "IFS= read -r line; printf 'STDIN:%s|OUT:MySudoSecret42' \"$line\"; printf 'ERR:MySudoSecret42' >&2",
            std::path::Path::new("/tmp"),
            std::time::Duration::from_secs(5),
            Some("MySudoSecret42".into()),
        )
        .await
        .expect("run host command with stub sudo");
        assert_eq!(out_ok.exit_code, 0, "stderr={}", out_ok.stderr);
        assert_eq!(out_ok.stdout, "STDIN:|OUT:[REDACTED]");
        assert_eq!(out_ok.stderr, "ERR:[REDACTED]");
        assert_eq!(
            std::fs::read_to_string(&k_ok_log).unwrap_or_default().lines().count(),
            1,
            "sudo -k must invalidate the credential cache after successful break-glass command"
        );

        // Non-zero command exit also invalidates the sudo timestamp.
        let out_fail = super::run_host_break_glass(
            "exit 7",
            std::path::Path::new("/tmp"),
            std::time::Duration::from_secs(5),
            Some("MySudoSecret42".into()),
        )
        .await
        .expect("run failing host command with stub sudo");
        assert_eq!(out_fail.exit_code, 7);
        assert_eq!(
            std::fs::read_to_string(&k_ok_log).unwrap_or_default().lines().count(),
            2,
            "sudo -k must invalidate the credential cache after non-zero command exit"
        );

        // 2) When `sudo -n true` fails (`timestamp_timeout=0`), fails closed without executing command,
        //    and still runs `sudo -k` cleanup.
        unsafe { std::env::set_var("PATH", format!("{}:{orig_path}", bin_zero.display())) };
        let marker = base.join("should-not-exist");
        let out_zero = super::run_host_break_glass(
            &format!("touch {}", marker.display()),
            std::path::Path::new("/tmp"),
            std::time::Duration::from_secs(5),
            Some("MySudoSecret42".into()),
        )
        .await
        .expect("timestamp_timeout=0 returns clean output");
        unsafe { std::env::set_var("PATH", orig_path) };
        assert_ne!(out_zero.exit_code, 0);
        assert!(!marker.exists(), "command must not execute when sudo -n true fails");
        assert!(out_zero.stderr.contains("timestamp_timeout=0"), "{}", out_zero.stderr);
        assert_eq!(
            std::fs::read_to_string(&k_zero_log).unwrap_or_default().lines().count(),
            1,
            "sudo -k must still run on timestamp_timeout=0 fail-closed exit"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
