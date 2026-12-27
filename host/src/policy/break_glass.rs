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

/// Zeroize a mutable `String`'s buffer in place using volatile writes and clear its length.
pub fn zeroize_string_in_place(s: &mut String) {
    // SAFETY: `zeroize_bytes` overwrites every byte with 0 and clears the Vec to len 0,
    // which is always valid UTF-8.
    let bytes = unsafe { s.as_mut_vec() };
    zeroize_bytes(bytes);
}

/// Zeroize an owned secret `String`'s heap buffer in memory using volatile writes before dropping.
pub fn zeroize_string(mut s: String) {
    zeroize_string_in_place(&mut s);
}

/// RAII wrapper around an optional heap secret `String` that always zeroizes on drop,
/// ensuring early returns, `continue` branches, and async cancellations never leave plaintext secrets behind.
#[derive(Default)]
pub struct ZeroizingSecret(Option<String>);

impl ZeroizingSecret {
    pub fn new(secret: Option<String>) -> Self {
        Self(secret)
    }

    pub fn take(&mut self) -> Option<String> {
        self.0.take()
    }
}

impl Drop for ZeroizingSecret {
    fn drop(&mut self) {
        if let Some(s) = self.0.take() {
            zeroize_string(s);
        }
    }
}

struct ZeroizingBytes(Vec<u8>);

impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.0);
    }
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

/// Return `true` when `command` invokes `sudo` as a command (respecting shell quotes and separators).
pub fn command_invokes_sudo(command: &str) -> bool {
    let bytes = command.as_bytes();
    let mut i = 0;
    let mut at_cmd_start = true;
    let (mut sq, mut dq) = (false, false);
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c == '\\' && !sq && i + 1 < bytes.len() {
            i += 2;
            at_cmd_start = false;
            continue;
        }
        if c == '\'' && !dq {
            sq = !sq;
            at_cmd_start = false;
            i += 1;
            continue;
        }
        if c == '"' && !sq {
            dq = !dq;
            at_cmd_start = false;
            i += 1;
            continue;
        }
        if !sq && !dq {
            if matches!(c, ';' | '\n' | '|' | '&' | '(' | '`') {
                at_cmd_start = true;
                i += 1;
                continue;
            }
            if at_cmd_start && c.is_ascii_whitespace() {
                i += 1;
                continue;
            }
            if at_cmd_start {
                // Scan the current word token (skip leading `VAR=val` env assignments).
                let start = i;
                while i < bytes.len() {
                    let ch = bytes[i] as char;
                    if ch.is_ascii_whitespace() || matches!(ch, ';' | '\n' | '|' | '&' | ')' | '`' | '\'' | '"') {
                        break;
                    }
                    i += 1;
                }
                let tok = &command[start..i];
                let base = tok.rsplit('/').next().unwrap_or(tok);
                if base == "sudo" {
                    return true;
                }
                // Keep `at_cmd_start = true` if this token was a leading `KEY=VAL` assignment.
                let is_env_assign = tok.split_once('=').is_some_and(|(k, _)| {
                    !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                });
                at_cmd_start = is_env_assign;
                continue;
            }
        }
        i += 1;
    }
    false
}

/// Scrub an exact secret string (len >= 4) from command stdout/stderr so a password
/// accidentally echoed by a command or error message can never leak back to logs or agent output.
pub fn scrub_secret_from_text(text: &str, secret: &str) -> String {
    if secret.len() < 4 || text.is_empty() || !text.contains(secret) {
        return text.to_owned();
    }
    text.replace(secret, "[REDACTED]")
}

#[cfg(unix)]
fn kill_process_group(pgid: u32, sig: i32) -> Result<(), std::io::Error> {
    let pgid_i32 = i32::try_from(pgid).map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "pgid overflow"))?;
    if pgid_i32 <= 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid pgid"));
    }
    #[cfg(target_os = "linux")]
    let rc = unsafe { libc::kill(-pgid_i32, sig) };
    #[cfg(not(target_os = "linux"))]
    let rc = {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        unsafe { kill(-pgid_i32, sig) }
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(unix)]
fn process_group_exists(pgid: u32) -> bool {
    match kill_process_group(pgid, 0) {
        Ok(()) => true,
        Err(e) => {
            // ESRCH (errno 3 on POSIX/Linux) means no processes remain in the group.
            // EPERM means a process in the group (e.g. root-owned under sudo) still exists.
            #[cfg(target_os = "linux")]
            let esrch = libc::ESRCH;
            #[cfg(not(target_os = "linux"))]
            let esrch = 3;
            e.raw_os_error() != Some(esrch)
        }
    }
}

#[cfg(unix)]
const SIGTERM_NUM: i32 = 15;
#[cfg(unix)]
const SIGKILL_NUM: i32 = 9;

#[cfg(unix)]
async fn sudo_kill_process_group_async(sudo_bin: &str, cwd: &Path, pgid: u32, sig_flag: &str) -> bool {
    let mut cmd = tokio::process::Command::new(sudo_bin);
    cmd.args(["-n", "kill", sig_flag, "--", &format!("-{pgid}")])
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    matches!(
        tokio::time::timeout(Duration::from_secs(2), cmd.status()).await,
        Ok(Ok(st)) if st.success()
    )
}

#[cfg(unix)]
fn sudo_kill_process_group_sync(sudo_bin: &str, cwd: &Path, pgid: u32, sig_flag: &str) -> bool {
    matches!(
        std::process::Command::new(sudo_bin)
            .args(["-n", "kill", sig_flag, "--", &format!("-{pgid}")])
            .current_dir(cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status(),
        Ok(st) if st.success()
    )
}

/// Signal the entire process group (`-pgid`) with `SIGTERM`, wait a brief grace period (~200 ms),
/// then send `SIGKILL`. Reaps `child` before checking `process_group_exists(pgid)` so a killed
/// zombie group leader on Linux never falsely looks alive. Runs best-effort `sudo -n kill`
/// (before `sudo -k`) only when `did_sudo_auth` is true or live processes remain in the group
/// after unprivileged `SIGKILL` and reap (covering passwordless sudo harmlessly since `-n` never
/// prompts). Returns `true` when the group is confirmed gone or a sudo kill succeeded.
async fn terminate_process_group_async(
    pgid: u32,
    mut child: Option<&mut tokio::process::Child>,
    sudo_bin: &str,
    cwd: &Path,
    did_sudo_auth: bool,
) -> bool {
    #[cfg(unix)]
    {
        let _ = kill_process_group(pgid, SIGTERM_NUM);
        let mut sudo_kill_ok = false;
        if did_sudo_auth && sudo_kill_process_group_async(sudo_bin, cwd, pgid, "-TERM").await {
            sudo_kill_ok = true;
        }
        // Brief grace period (~200 ms) so well-behaved tools can flush/exit before SIGKILL;
        // reaping `child` avoids keeping a zombie group leader alive for `kill(-pgid, 0)`.
        let grace_deadline = tokio::time::Instant::now() + Duration::from_millis(200);
        if let Some(c) = child.as_deref_mut() {
            let _ = tokio::time::timeout_at(grace_deadline, c.wait()).await;
        }
        while tokio::time::Instant::now() < grace_deadline {
            if !process_group_exists(pgid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if !process_group_exists(pgid) {
            return true;
        }

        let _ = kill_process_group(pgid, SIGKILL_NUM);
        if let Some(c) = child.as_deref_mut() {
            let _ = tokio::time::timeout(Duration::from_millis(250), c.wait()).await;
        }
        for _ in 0..5 {
            if !process_group_exists(pgid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        // If any live process still remains in the group after unprivileged SIGKILL + reap
        // (e.g. root-owned grandchild via sudo or passwordless sudo), attempt non-interactive
        // `sudo -n kill` before giving up.
        if did_sudo_auth || process_group_exists(pgid) {
            if !did_sudo_auth && sudo_kill_process_group_async(sudo_bin, cwd, pgid, "-TERM").await {
                sudo_kill_ok = true;
            }
            if sudo_kill_process_group_async(sudo_bin, cwd, pgid, "-KILL").await {
                sudo_kill_ok = true;
            }
            if let Some(c) = child.as_deref_mut() {
                let _ = tokio::time::timeout(Duration::from_millis(200), c.wait()).await;
            }
            for _ in 0..5 {
                if !process_group_exists(pgid) {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        }
        sudo_kill_ok || !process_group_exists(pgid)
    }
    #[cfg(not(unix))]
    {
        let _ = (pgid, child, sudo_bin, cwd, did_sudo_auth);
        true
    }
}

/// Best-effort invalidation of any cached `sudo` timestamp so credentials do not linger
/// after a single approved break-glass command finishes.
async fn invalidate_sudo_timestamp_with(sudo_bin: &str, cwd: &Path) {
    let mut cmd = tokio::process::Command::new(sudo_bin);
    cmd.arg("-k")
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let _ = tokio::time::timeout(Duration::from_secs(5), cmd.status()).await;
}

/// Synchronously run best-effort `sudo -k` once (reaping the child via `.wait()` so no zombie is
/// left behind). Called during Gateway session shutdown if any passworded break-glass command ran.
pub fn invalidate_sudo_timestamp_sync(cwd: &Path) {
    let dir = if cwd.is_dir() { cwd } else { Path::new("/") };
    if let Ok(mut child) = std::process::Command::new("sudo")
        .arg("-k")
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        let _ = child.wait();
    }
}

/// Cancel-safe RAII cleanup guard for [`run_host_break_glass`]:
/// always zeroizes secret scrubbing bytes on drop, kills any remaining process group (`-pgid`),
/// and invalidates any cached `sudo` timestamp even if the async execution future is cancelled
/// mid-flight (e.g. MCP HTTP client disconnect).
struct BreakGlassCleanupGuard {
    scrub_bytes: Option<Vec<u8>>,
    did_sudo_auth: bool,
    sudo_cleaned: bool,
    sudo_bin: String,
    cwd: std::path::PathBuf,
    child_pgid: Option<u32>,
}

impl BreakGlassCleanupGuard {
    fn scrub(&self, raw: String) -> String {
        match self.scrub_bytes.as_deref().and_then(|b| std::str::from_utf8(b).ok()) {
            Some(sec) => scrub_secret_from_text(&raw, sec),
            None => raw,
        }
    }

    fn zeroize_scrub(&mut self) {
        if let Some(ref mut sb) = self.scrub_bytes {
            zeroize_bytes(sb);
        }
        self.scrub_bytes = None;
    }

    async fn finish_async(&mut self) {
        self.zeroize_scrub();
        if let Some(pgid) = self.child_pgid.take() {
            let _ = terminate_process_group_async(pgid, None, &self.sudo_bin, &self.cwd, self.did_sudo_auth).await;
        }
        if self.did_sudo_auth && !self.sudo_cleaned {
            self.sudo_cleaned = true;
            invalidate_sudo_timestamp_with(&self.sudo_bin, &self.cwd).await;
        }
    }
}

impl Drop for BreakGlassCleanupGuard {
    fn drop(&mut self) {
        self.zeroize_scrub();
        let pending_pgid = self.child_pgid.take();
        #[cfg(unix)]
        if let Some(pgid) = pending_pgid {
            let _ = kill_process_group(pgid, SIGTERM_NUM);
            let _ = kill_process_group(pgid, SIGKILL_NUM);
        }
        if self.did_sudo_auth && !self.sudo_cleaned {
            self.sudo_cleaned = true;
            let cwd = self.cwd.clone();
            let sudo_bin = self.sudo_bin.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    #[cfg(unix)]
                    if let Some(pgid) = pending_pgid {
                        let _ = sudo_kill_process_group_async(&sudo_bin, &cwd, pgid, "-TERM").await;
                        let _ = sudo_kill_process_group_async(&sudo_bin, &cwd, pgid, "-KILL").await;
                    }
                    invalidate_sudo_timestamp_with(&sudo_bin, &cwd).await;
                });
            } else {
                let _ = std::thread::spawn(move || {
                    #[cfg(unix)]
                    if let Some(pgid) = pending_pgid {
                        let _ = sudo_kill_process_group_sync(&sudo_bin, &cwd, pgid, "-TERM");
                        let _ = sudo_kill_process_group_sync(&sudo_bin, &cwd, pgid, "-KILL");
                    }
                    if let Ok(mut child) = std::process::Command::new(&sudo_bin)
                        .arg("-k")
                        .current_dir(&cwd)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                    {
                        let _ = child.wait();
                    }
                });
            }
        }
    }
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
/// - Spawns `/bin/sh -c` in its own process group (`process_group(0)`) with `kill_on_drop(true)` so
///   timeout, explicit cancel, or future drop kills both the shell AND any non-`exec` grandchildren.
/// - Always run best-effort `sudo -k` cleanup (after any `sudo -n kill` for root-owned grandchildren)
///   when returning or dropping after a password-authenticated attempt so cached sudo timestamps never
///   linger.
/// - Scrub the exact password string (when length >= 4) from stdout/stderr before returning.
pub async fn run_host_break_glass(
    command: &str,
    cwd: &Path,
    timeout: Duration,
    password: Option<String>,
) -> Result<BreakGlassOutput, String> {
    run_host_break_glass_inner(command, cwd, timeout, password, None, "sudo").await
}

/// Like [`run_host_break_glass`], with an explicit cancellation channel (`cancel_rx`) that
/// terminates the spawned process group cleanly and returns `Err(reason)` if triggered mid-flight.
pub async fn run_host_break_glass_cancellable(
    command: &str,
    cwd: &Path,
    timeout: Duration,
    password: Option<String>,
    cancel_rx: tokio::sync::oneshot::Receiver<String>,
) -> Result<BreakGlassOutput, String> {
    run_host_break_glass_inner(command, cwd, timeout, password, Some(cancel_rx), "sudo").await
}

async fn run_host_break_glass_inner(
    command: &str,
    cwd: &Path,
    timeout: Duration,
    password: Option<String>,
    mut cancel_rx: Option<tokio::sync::oneshot::Receiver<String>>,
    sudo_bin: &str,
) -> Result<BreakGlassOutput, String> {
    use tokio::io::AsyncReadExt;

    let mut pw_bytes = password.filter(|s| !s.is_empty()).map(|s| ZeroizingBytes(s.into_bytes()));
    let scrub_bytes: Option<Vec<u8>> = pw_bytes
        .as_ref()
        .filter(|b| b.0.len() >= 4)
        .map(|b| b.0.clone());
    let mut guard = BreakGlassCleanupGuard {
        scrub_bytes,
        did_sudo_auth: false,
        sudo_cleaned: false,
        sudo_bin: sudo_bin.to_owned(),
        cwd: cwd.to_path_buf(),
        child_pgid: None,
    };

    if let Some(ref mut rx) = cancel_rx {
        if let Ok(reason) = rx.try_recv() {
            drop(pw_bytes);
            guard.finish_async().await;
            return Err(reason);
        }
    }

    if let Some(secret) = pw_bytes.take() {
        let auth_timeout = timeout.min(Duration::from_secs(15));
        let mut sudo_v = tokio::process::Command::new(sudo_bin);
        sudo_v
            .args(["-S", "-p", "", "-v"])
            .current_dir(cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut auth_child = match sudo_v.spawn() {
            Ok(c) => c,
            Err(e) => {
                drop(secret);
                guard.finish_async().await;
                return Err(format!("spawn sudo -v: {e}"));
            }
        };
        guard.did_sudo_auth = true;
        if let Some(mut stdin) = auth_child.stdin.take() {
            let mut payload = ZeroizingBytes(Vec::with_capacity(secret.0.len() + 1));
            payload.0.extend_from_slice(&secret.0);
            payload.0.push(b'\n');
            drop(secret);
            let _ = stdin.write_all(&payload.0).await;
            let _ = stdin.flush().await;
            drop(payload);
            drop(stdin);
        } else {
            drop(secret);
        }
        let auth_out = match tokio::time::timeout(auth_timeout, auth_child.wait_with_output()).await {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => {
                guard.finish_async().await;
                return Err(format!("wait sudo -v: {e}"));
            }
            Err(_) => {
                guard.finish_async().await;
                return Err("sudo authentication timed out".into());
            }
        };
        if !auth_out.status.success() {
            let exit_code = auth_out.status.code().unwrap_or(1);
            let stdout = guard.scrub(String::from_utf8_lossy(&auth_out.stdout).into_owned());
            let stderr = guard.scrub(String::from_utf8_lossy(&auth_out.stderr).into_owned());
            guard.finish_async().await;
            return Ok(BreakGlassOutput { exit_code, stdout, stderr });
        }

        // Verify cached sudo credential persists across processes (`timestamp_timeout=0` hosts fail closed).
        let mut sudo_check = tokio::process::Command::new(sudo_bin);
        sudo_check
            .args(["-n", "true"])
            .current_dir(cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let check = tokio::time::timeout(Duration::from_secs(5), sudo_check.status()).await;
        let persisted = matches!(check, Ok(Ok(st)) if st.success());
        if !persisted {
            guard.finish_async().await;
            return Ok(BreakGlassOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: "sudo credentials did not persist after authentication (this host may have timestamp_timeout=0). Run this command directly in your terminal instead.".into(),
            });
        }
    }

    if let Some(ref mut rx) = cancel_rx {
        if let Ok(reason) = rx.try_recv() {
            guard.finish_async().await;
            return Err(reason);
        }
    }

    let mut cmd = tokio::process::Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    crate::sandbox::strip_secret_env_tokio(&mut cmd);

    const BREAK_GLASS_MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

    let uses_sudo = command_invokes_sudo(command);
    let result = match cmd.spawn() {
        Err(e) => Err(format!("spawn host command: {e}")),
        Ok(mut child) => {
            guard.child_pgid = child.id();
            let stdout_pipe = child.stdout.take();
            let stderr_pipe = child.stderr.take();
            // Capture chunks into shared bounded buffers so any bytes already flushed before a
            // detached background child keeps stdout/stderr open are still preserved after the
            // post-exit drain deadline expires.
            let out_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
            let err_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
            let out_buf_task = std::sync::Arc::clone(&out_buf);
            let mut out_task = tokio::spawn(async move {
                if let Some(mut r) = stdout_pipe {
                    let mut tmp = [0u8; 8192];
                    loop {
                        match r.read(&mut tmp).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                let mut dst = out_buf_task.lock().unwrap();
                                let room = BREAK_GLASS_MAX_OUTPUT_BYTES.saturating_sub(dst.len());
                                if room > 0 {
                                    dst.extend_from_slice(&tmp[..n.min(room)]);
                                }
                            }
                        }
                    }
                }
            });
            let err_buf_task = std::sync::Arc::clone(&err_buf);
            let mut err_task = tokio::spawn(async move {
                if let Some(mut r) = stderr_pipe {
                    let mut tmp = [0u8; 8192];
                    loop {
                        match r.read(&mut tmp).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                let mut dst = err_buf_task.lock().unwrap();
                                let room = BREAK_GLASS_MAX_OUTPUT_BYTES.saturating_sub(dst.len());
                                if room > 0 {
                                    dst.extend_from_slice(&tmp[..n.min(room)]);
                                }
                            }
                        }
                    }
                }
            });

            enum WaitOutcome {
                Exited(std::io::Result<std::process::ExitStatus>),
                TimedOut,
                Cancelled(String),
            }

            let wait_outcome = {
                let sleep = tokio::time::sleep(timeout);
                tokio::pin!(sleep);
                match cancel_rx {
                    Some(mut rx) => {
                        tokio::select! {
                            res = child.wait() => WaitOutcome::Exited(res),
                            _ = &mut sleep => WaitOutcome::TimedOut,
                            msg = &mut rx => match msg {
                                Ok(reason) => WaitOutcome::Cancelled(reason),
                                Err(_) => {
                                    // Sender dropped without cancelling: continue waiting on exit/timeout.
                                    tokio::select! {
                                        res = child.wait() => WaitOutcome::Exited(res),
                                        _ = &mut sleep => WaitOutcome::TimedOut,
                                    }
                                }
                            }
                        }
                    }
                    None => {
                        tokio::select! {
                            res = child.wait() => WaitOutcome::Exited(res),
                            _ = &mut sleep => WaitOutcome::TimedOut,
                        }
                    }
                }
            };

            match wait_outcome {
                WaitOutcome::Exited(Ok(status)) => {
                    guard.child_pgid = None;
                    let drain_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
                    if tokio::time::timeout_at(drain_deadline, &mut out_task).await.is_err() {
                        out_task.abort();
                    }
                    if tokio::time::timeout_at(drain_deadline, &mut err_task).await.is_err() {
                        err_task.abort();
                    }
                    let raw_out = std::mem::take(&mut *out_buf.lock().unwrap());
                    let raw_err = std::mem::take(&mut *err_buf.lock().unwrap());
                    let exit_code = status.code().unwrap_or(-1);
                    let stdout = guard.scrub(String::from_utf8_lossy(&raw_out).into_owned());
                    let mut stderr = guard.scrub(String::from_utf8_lossy(&raw_err).into_owned());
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
                WaitOutcome::Exited(Err(e)) => {
                    if let Some(pgid) = guard.child_pgid.take() {
                        let _ = terminate_process_group_async(pgid, Some(&mut child), sudo_bin, cwd, guard.did_sudo_auth).await;
                    }
                    out_task.abort();
                    err_task.abort();
                    Err(format!("wait host command: {e}"))
                }
                WaitOutcome::TimedOut => {
                    let stopped = if let Some(pgid) = guard.child_pgid.take() {
                        terminate_process_group_async(pgid, Some(&mut child), sudo_bin, cwd, guard.did_sudo_auth).await
                    } else {
                        true
                    };
                    drop(child);
                    out_task.abort();
                    err_task.abort();
                    let mut msg = format!("host command timed out after {}s", timeout.as_secs());
                    if !stopped || (uses_sudo && !guard.did_sudo_auth) {
                        msg.push_str(" (the command may still be running)");
                    }
                    Err(msg)
                }
                WaitOutcome::Cancelled(reason) => {
                    let stopped = if let Some(pgid) = guard.child_pgid.take() {
                        terminate_process_group_async(pgid, Some(&mut child), sudo_bin, cwd, guard.did_sudo_auth).await
                    } else {
                        true
                    };
                    drop(child);
                    out_task.abort();
                    err_task.abort();
                    let mut msg = reason;
                    if !stopped || (uses_sudo && !guard.did_sudo_auth) {
                        msg.push_str(" (the command may still be running)");
                    }
                    Err(msg)
                }
            }
        }
    };

    guard.finish_async().await;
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

        let sudo_ok_str = sudo_ok.to_string_lossy().into_owned();
        let out_ok = super::run_host_break_glass_inner(
            "IFS= read -r line; printf 'STDIN:%s|OUT:MySudoSecret42' \"$line\"; printf 'ERR:MySudoSecret42' >&2",
            std::path::Path::new("/tmp"),
            std::time::Duration::from_secs(5),
            Some("MySudoSecret42".into()),
            None,
            &sudo_ok_str,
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
        let out_fail = super::run_host_break_glass_inner(
            "exit 7",
            std::path::Path::new("/tmp"),
            std::time::Duration::from_secs(5),
            Some("MySudoSecret42".into()),
            None,
            &sudo_ok_str,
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
        let sudo_zero_str = sudo_zero.to_string_lossy().into_owned();
        let marker = base.join("should-not-exist");
        let out_zero = super::run_host_break_glass_inner(
            &format!("touch {}", marker.display()),
            std::path::Path::new("/tmp"),
            std::time::Duration::from_secs(5),
            Some("MySudoSecret42".into()),
            None,
            &sudo_zero_str,
        )
        .await
        .expect("timestamp_timeout=0 returns clean output");
        assert_ne!(out_zero.exit_code, 0);
        assert!(!marker.exists(), "command must not execute when sudo -n true fails");
        assert!(out_zero.stderr.contains("timestamp_timeout=0"), "{}", out_zero.stderr);
        assert_eq!(
            std::fs::read_to_string(&k_zero_log).unwrap_or_default().lines().count(),
            1,
            "sudo -k must still run on timestamp_timeout=0 fail-closed exit"
        );

        // 3) Dropping an in-flight `run_host_break_glass` future mid-execution immediately kills
        //    the spawned child AND triggers cancel-safe `sudo -n kill` BEFORE `sudo -k` via Drop!
        let pid_drop = base.join("drop-child.pid");
        let k_drop_log = base.join("k-drop.log");
        let bin_drop = base.join("bin-drop");
        std::fs::create_dir_all(&bin_drop).unwrap();
        let sudo_drop = bin_drop.join("sudo");
        std::fs::write(
            &sudo_drop,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"-k\" ]; then echo k >> \"{}\"; exit 0; fi\nif [ \"$1\" = \"-S\" ]; then read -r pw; exit 0; fi\nif [ \"$1\" = \"-n\" ] && [ \"$2\" = \"kill\" ]; then echo \"kill:$3\" >> \"{}\"; exit 0; fi\nif [ \"$1\" = \"-n\" ]; then exit 0; fi\nexit 0\n",
                k_drop_log.display(),
                k_drop_log.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sudo_drop, std::fs::Permissions::from_mode(0o755)).unwrap();

        let sudo_drop_str = sudo_drop.to_string_lossy().into_owned();
        let drop_cmd = format!("echo $$ > {}; exec sleep 30", pid_drop.display());
        let drop_task = tokio::spawn(async move {
            super::run_host_break_glass_inner(
                &drop_cmd,
                std::path::Path::new("/tmp"),
                std::time::Duration::from_secs(30),
                Some("DropSecret99".into()),
                None,
                &sudo_drop_str,
            )
            .await
        });
        let mut child_pid: Option<u32> = None;
        for _ in 0..100 {
            if let Ok(s) = std::fs::read_to_string(&pid_drop) {
                if let Ok(p) = s.trim().parse::<u32>() {
                    child_pid = Some(p);
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let child_pid = child_pid.expect("child process must have started and written its pid");
        // Abort / drop the future mid-execution (simulating MCP HTTP disconnect).
        drop_task.abort();
        let _ = drop_task.await;
        // Wait briefly for kernel reap + spawned `sudo -n kill` + `sudo -k` cleanup task.
        let mut dead = false;
        let mut k_ran = false;
        for _ in 0..80 {
            if !std::path::Path::new(&format!("/proc/{child_pid}")).exists() {
                dead = true;
            }
            if std::fs::read_to_string(&k_drop_log)
                .unwrap_or_default()
                .lines()
                .any(|l| l == "k")
            {
                k_ran = true;
            }
            if dead && k_ran {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(dead, "dropping run_host_break_glass must kill child pid {child_pid}");
        assert!(k_ran, "dropping run_host_break_glass after sudo auth must run cancel-safe sudo -k");
        let drop_events: Vec<String> = std::fs::read_to_string(&k_drop_log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        let kill_pos = drop_events.iter().position(|l| l.starts_with("kill:"));
        let k_pos = drop_events.iter().position(|l| l == "k");
        assert!(
            matches!((kill_pos, k_pos), (Some(kp), Some(ep)) if kp < ep),
            "sudo -n kill must run BEFORE sudo -k on drop: {drop_events:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn run_host_break_glass_kills_child_process_on_timeout() {
        let base = std::env::temp_dir().join(format!(
            "pioneer-kill-timeout-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let pid_file = base.join("timeout.pid");
        let cmd = format!("echo $$ > {}; exec sleep 30", pid_file.display());

        let err = super::run_host_break_glass(
            &cmd,
            std::path::Path::new("/tmp"),
            std::time::Duration::from_millis(200),
            None,
        )
        .await
        .expect_err("command must time out");
        assert!(err.contains("timed out"), "unexpected error: {err}");

        let pid: u32 = std::fs::read_to_string(&pid_file)
            .expect("pid file written before timeout")
            .trim()
            .parse()
            .expect("valid pid");
        let mut dead = false;
        for _ in 0..60 {
            if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
                dead = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(dead, "timed-out child pid {pid} must be killed cleanly via process group");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn run_host_break_glass_kills_non_exec_grandchild_on_timeout_and_drop() {
        let base = std::env::temp_dir().join(format!(
            "pioneer-pgid-grandchild-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let wait_dead = |pid: u32| async move {
            for _ in 0..80 {
                if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
                    return true;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            false
        };

        // Case 1: Timeout kills BOTH the shell AND the non-`exec` `sleep 30` grandchild.
        let sh_pid_file = base.join("to-sh.pid");
        let gc_pid_file = base.join("to-gc.pid");
        let cmd_to = format!(
            "sh -c 'sleep 30 & echo $! > {}; echo $$ > {}; wait'",
            gc_pid_file.display(),
            sh_pid_file.display(),
        );
        let err = super::run_host_break_glass(
            &cmd_to,
            std::path::Path::new("/tmp"),
            std::time::Duration::from_millis(350),
            None,
        )
        .await
        .expect_err("non-exec grandchild command must time out");
        assert!(err.contains("timed out"), "unexpected error: {err}");

        let sh_pid: u32 = std::fs::read_to_string(&sh_pid_file).unwrap().trim().parse().unwrap();
        let gc_pid: u32 = std::fs::read_to_string(&gc_pid_file).unwrap().trim().parse().unwrap();
        assert!(wait_dead(sh_pid).await, "timeout must kill shell pid {sh_pid}");
        assert!(wait_dead(gc_pid).await, "timeout must kill non-exec grandchild pid {gc_pid}");

        // Case 2: Dropping the future mid-execution kills BOTH the shell AND the grandchild.
        let sh_pid_drop = base.join("drop-sh.pid");
        let gc_pid_drop = base.join("drop-gc.pid");
        let cmd_drop = format!(
            "sh -c 'sleep 30 & echo $! > {}; echo $$ > {}; wait'",
            gc_pid_drop.display(),
            sh_pid_drop.display(),
        );
        let task = tokio::spawn(async move {
            super::run_host_break_glass(
                &cmd_drop,
                std::path::Path::new("/tmp"),
                std::time::Duration::from_secs(30),
                None,
            )
            .await
        });
        let mut pair: Option<(u32, u32)> = None;
        for _ in 0..100 {
            if let (Ok(s1), Ok(s2)) = (
                std::fs::read_to_string(&sh_pid_drop),
                std::fs::read_to_string(&gc_pid_drop),
            ) {
                if let (Ok(p1), Ok(p2)) = (s1.trim().parse::<u32>(), s2.trim().parse::<u32>()) {
                    pair = Some((p1, p2));
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let (sh2, gc2) = pair.expect("shell and grandchild must have written pids");
        task.abort();
        let _ = task.await;
        assert!(wait_dead(sh2).await, "drop must kill shell pid {sh2}");
        assert!(wait_dead(gc2).await, "drop must kill non-exec grandchild pid {gc2}");

        // Case 3: Sudo command without password/sudo-kill appends honest uncertainty note on cancel/timeout.
        assert!(super::command_invokes_sudo("sudo systemctl restart foo"));
        assert!(super::command_invokes_sudo("FOO=1 /usr/bin/sudo sleep 30"));
        assert!(!super::command_invokes_sudo("echo 'sudo sleep 30'"));
        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
        let sudo_fake_cmd = "sleep 30 # && sudo true";
        let _ = sudo_fake_cmd;
        let cmd_sudo_note = "sleep 30; sudo true";
        let cancel_handle = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            let _ = cancel_tx.send("Host command cancelled by caller".into());
        });
        let cerr = super::run_host_break_glass_cancellable(
            cmd_sudo_note,
            std::path::Path::new("/tmp"),
            std::time::Duration::from_secs(10),
            None,
            cancel_rx,
        )
        .await
        .expect_err("cancelled sudo command must return Err");
        let _ = cancel_handle.await;
        assert!(
            cerr.contains("the command may still be running"),
            "cancelled sudo command without sudo-kill must append honest note: {cerr}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn run_host_break_glass_preserves_output_when_background_child_holds_pipes_open() {
        let out = super::run_host_break_glass(
            "(sleep 6 &); echo IMPORTANT; echo ERRLINE >&2; exit 3",
            std::path::Path::new("/tmp"),
            std::time::Duration::from_secs(10),
            None,
        )
        .await
        .expect("command with background child holding pipes open must return captured output");
        assert_eq!(out.exit_code, 3);
        assert!(
            out.stdout.contains("IMPORTANT"),
            "stdout must preserve captured lines even when drain deadline expires: {:?}",
            out.stdout
        );
        assert!(
            out.stderr.contains("ERRLINE"),
            "stderr must preserve captured lines even when drain deadline expires: {:?}",
            out.stderr
        );
    }

    #[tokio::test]
    async fn unprivileged_timeout_reaps_group_leader_without_sudo_kill_or_still_running_note() {
        use std::os::unix::fs::PermissionsExt;

        let base = std::env::temp_dir().join(format!(
            "pioneer-no-zombie-sudo-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let sudo_log = base.join("sudo.log");
        let stub_sudo = base.join("sudo");
        std::fs::write(
            &stub_sudo,
            format!("#!/bin/sh\necho \"$*\" >> \"{}\"\nexit 1\n", sudo_log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&stub_sudo, std::fs::Permissions::from_mode(0o755)).unwrap();
        let stub_sudo_str = stub_sudo.to_string_lossy().into_owned();

        for cmd in ["sleep 30", "sh -c 'sleep 30 & wait'"] {
            let err = super::run_host_break_glass_inner(
                cmd,
                std::path::Path::new("/tmp"),
                std::time::Duration::from_millis(250),
                None,
                None,
                &stub_sudo_str,
            )
            .await
            .expect_err("unprivileged sleep command must time out");
            assert!(err.contains("timed out"), "{cmd}: unexpected error: {err}");
            assert!(
                !err.contains("may still be running"),
                "{cmd}: ordinary dead unprivileged timeout must NOT append still-running note: {err}"
            );
        }
        assert!(
            !sudo_log.exists(),
            "ordinary unprivileged timeout must NOT invoke sudo -n kill, got: {:?}",
            std::fs::read_to_string(&sudo_log)
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
