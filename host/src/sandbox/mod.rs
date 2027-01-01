//! Wall 1 — OS Kernel-Enforced Disk Guards (Stage 2 Q1 & Q2).
//!
//! Platform-neutral `SandboxProfile` + `SandboxBackend` seam:
//! - Linux (`0.1.0`): Linux Landlock LSM (`landlock.rs`, best-effort ABI v1–v5+), applied in the spawned
//!   agent child process before `execvp` via `agent-chat-host --sandbox-exec <profile.json> -- <cmd> ...`,
//!   so every worker, sub-agent, shell, and inline script inherits the kernel restriction automatically.
//! - Fallback: Bubblewrap (`bwrap.rs`) on Linux kernels without Landlock.
//! - Never silently unsandboxed: if neither OS backend is available, reports `SandboxKind::None` with a
//!   loud warning to `Settings › Permissions` and tightens Wall 2 Application Guards.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use wire::perms::{DiskAccess, DiskGrant, SandboxInfo, SandboxKind};

#[cfg(target_os = "linux")]
pub mod dbus_proxy;
#[cfg(target_os = "linux")]
pub mod landlock;
pub mod bwrap;
pub mod model;
pub mod pre_tool_hook;

pub use model::{
    AccessRule, AccessTier, PathDecision, SessionAccessModel, SessionOptIns, SessionScratch,
    footprint_has_session_scratch, is_kernel_excluded_secret_root,
    is_kernel_excluded_secret_root_with_state, is_secondary_git_worktree, is_security_config_path,
    is_sensitive_file_carveout, is_valid_session_scratch_id, register_gateway_mail_dir,
    register_gateway_state_dir,
    resolve_path_strict, resolve_session_scratch,
};
pub(crate) use model::is_gateway_agent_runtime_subdir_current;
#[cfg(test)]
pub(crate) use model::is_gateway_runtime_session_dir_current;
pub use pre_tool_hook::{
    VERIFIED_SESSION_ENV_VAR, VERIFIED_SESSION_FILE_ENV_VAR,
    evaluate_pre_tool_guard_input_with_session, extract_path_bearing_values, install_pre_tool_hook,
    maybe_run_pre_tool_guard, read_verified_session_id_from_file,
};

/// One materialized OS sandbox rule carrying explicit `R/W/X` access flags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxRule {
    pub path: PathBuf,
    pub access: DiskAccess,
    /// True for shared OS temp roots (`/tmp`, `/var/tmp`): grants file/dir RW while stripping
    /// `LANDLOCK_ACCESS_FS_RESOLVE_UNIX` on ABI v9+ so shared-temp sockets (X11, tmux, etc.) stay blocked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_temp_root: bool,
    /// True when symlink creation (`LANDLOCK_ACCESS_FS_MAKE_SYM`) must be withheld for this folder.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_symlinks: bool,
}

/// Platform-neutral disk guard profile ( §2.2).
/// Maps cleanly to Linux Landlock, `bwrap`, and future macOS Seatbelt / Windows AppContainer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxProfile {
    /// Materialized `R/W/X` rules produced by `SessionAccessModel::to_sandbox_profile()`.
    #[serde(default)]
    pub rules: Vec<SandboxRule>,
    /// Directories/files allowed read-only (populated alongside `rules` for diagnostics/backwards compat).
    #[serde(default)]
    pub read_paths: Vec<PathBuf>,
    /// Directories/files allowed read + write (populated alongside `rules` for diagnostics/backwards compat).
    #[serde(default)]
    pub read_write_paths: Vec<PathBuf>,
    /// Additional paths explicitly masked/hidden when supported by mount-based backends (`bwrap`).
    #[serde(default)]
    pub hidden_paths: Vec<PathBuf>,
    /// Optional Gateway-managed filtered D-Bus keyring proxy socket (Linux-only, ephemeral profile).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dbus_proxy_socket: Option<PathBuf>,
    /// Directories granted ONLY `LANDLOCK_ACCESS_FS_RESOLVE_UNIX` on ABI v9+ (zero read/readdir/write/make/remove),
    /// allowing `connect(2)` to Gateway-managed UNIX sockets (e.g. per-project `sccache` `u/s.sock`) across restarts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolve_unix_only_dirs: Vec<PathBuf>,
    /// When true, deny all TCP networking at the kernel level (Landlock ABI v4+ `BIND_TCP | CONNECT_TCP`
    /// with zero allowed ports + `bwrap --unshare-net`) and omit host system UNIX sockets (D-Bus/resolve).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deny_network: bool,
}

/// Parse environment variable key names from a `KEY=VALUE` / `export KEY=VALUE` secrets file
/// (such as `~/.pioneer/secrets`), ignoring comments and blank lines.
pub fn parse_secrets_file_keys(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut keys = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map(str::trim_start).unwrap_or(line);
        let Some((k, _)) = line.split_once('=') else { continue };
        let k = k.trim();
        if !k.is_empty()
            && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && !k.as_bytes()[0].is_ascii_digit()
            && !keys.iter().any(|existing| existing == k)
        {
            keys.push(k.to_owned());
        }
    }
    keys
}

/// Centralized list of Gateway/service secret environment variable names that must NEVER be inherited
/// by spawned agent adapters, probes, or managed project services:
/// - Any currently-set env var matching `S3_*`, `MODEL_KEY_*`, or `AWS_SECRET_*`
/// - `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`, `PIONEER_SETTINGS_KEY`
/// - Every key name declared in `~/.pioneer/secrets`
pub fn stripped_secret_env_keys() -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    let mut push = |k: String| {
        if !k.is_empty() && !keys.contains(&k) {
            keys.push(k);
        }
    };
    for (k, _) in std::env::vars_os() {
        let Some(ks) = k.to_str() else { continue };
        if ks.starts_with("S3_")
            || ks.starts_with("MODEL_KEY_")
            || ks.starts_with("AWS_SECRET_")
            || matches!(ks, "AWS_SECRET_ACCESS_KEY" | "AWS_SESSION_TOKEN" | "PIONEER_SETTINGS_KEY")
        {
            push(ks.to_owned());
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for k in parse_secrets_file_keys(&home.join(".pioneer/secrets")) {
            push(k);
        }
    }
    for fixed in ["AWS_SECRET_ACCESS_KEY", "AWS_SESSION_TOKEN", "PIONEER_SETTINGS_KEY"] {
        push(fixed.to_owned());
    }
    keys.sort();
    keys
}

/// Remove all Gateway secret env vars from a `std::process::Command`.
pub fn strip_secret_env_std(cmd: &mut std::process::Command) {
    for k in stripped_secret_env_keys() {
        cmd.env_remove(k);
    }
}

/// Remove all Gateway secret env vars from a `tokio::process::Command`.
pub fn strip_secret_env_tokio(cmd: &mut tokio::process::Command) {
    for k in stripped_secret_env_keys() {
        cmd.env_remove(k);
    }
}

/// Wrap `(program, args)` via `env -u <KEY> ... -- <program> <args...>` when any secret env var
/// in [`stripped_secret_env_keys`] is currently present in the Gateway's process environment.
/// Used for unsandboxed `AcpAgentConfig` launches where the upstream crate does not expose `env_remove`.
pub fn wrap_clean_env(program: &Path, args: &[String]) -> (PathBuf, Vec<String>) {
    let present: Vec<String> = stripped_secret_env_keys()
        .into_iter()
        .filter(|k| std::env::var_os(k).is_some())
        .collect();
    if present.is_empty() {
        return (program.to_path_buf(), args.to_vec());
    }
    let env_bin = if Path::new("/usr/bin/env").is_file() {
        PathBuf::from("/usr/bin/env")
    } else {
        PathBuf::from("env")
    };
    let mut out = Vec::with_capacity(present.len() * 2 + args.len() + 2);
    for k in present {
        out.push("-u".into());
        out.push(k);
    }
    out.push("--".into());
    out.push(program.display().to_string());
    out.extend(args.iter().cloned());
    (env_bin, out)
}

#[cfg(target_os = "linux")]
static SELF_IO_FILE: std::sync::OnceLock<Option<std::fs::File>> = std::sync::OnceLock::new();

/// Harden the Gateway process on Linux via `prctl(PR_SET_DUMPABLE, 0)` so same-uid sandboxed agent
/// children cannot read `/proc/<gateway_pid>/environ`, `/proc/<gateway_pid>/io`, or `/proc/<gateway_pid>/mem`.
///
/// Pre-opens `/proc/self/io` (`O_CLOEXEC`, never inherited by child processes) immediately before setting
/// `PR_SET_DUMPABLE=0` so non-production diagnostic checks (`GET /_diag/io`) can read this process's own
/// `rchar` byte counter without weakening `PR_SET_DUMPABLE=0`.
pub fn harden_gateway_process() {
    #[cfg(target_os = "linux")]
    {
        let _ = SELF_IO_FILE.get_or_init(|| std::fs::File::open("/proc/self/io").ok());
        unsafe {
            let rc = libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
            if rc != 0 {
                eprintln!("sandbox: prctl(PR_SET_DUMPABLE, 0) failed: {}", std::io::Error::last_os_error());
            }
        }
    }
}

/// Read this Gateway process's cumulative `rchar` byte count from its pre-opened `O_CLOEXEC`
/// `/proc/self/io` descriptor via stateless `pread(..., 0)`. Returns `None` on non-Linux or if unavailable.
pub fn self_io_rchar() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::FileExt;
        let file = SELF_IO_FILE.get_or_init(|| std::fs::File::open("/proc/self/io").ok()).as_ref()?;
        let mut buf = [0u8; 4096];
        let n = file.read_at(&mut buf, 0).ok()?;
        let text = std::str::from_utf8(&buf[..n]).ok()?;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("rchar:") {
                return rest.trim().parse::<u64>().ok();
            }
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Platform-neutral sandbox backend seam.
pub trait SandboxBackend: Send + Sync {
    fn kind(&self) -> SandboxKind;
    fn info(&self) -> SandboxInfo;
    fn wrap_command(
        &self,
        profile: &SandboxProfile,
        state_dir: &Path,
        program: &Path,
        args: &[String],
    ) -> Result<(PathBuf, Vec<String>), String>;
}

pub(crate) fn is_forbidden_secret_path(p: &Path, home: &Path) -> bool {
    model::is_kernel_excluded_secret_root(&model::resolve_path_strict(p), home).is_some()
}

/// Resolved OS-sandbox runtime footprint for one agent launch (`rw_paths` = read-write, `ro_paths` = read-only).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedFootprint {
    pub rw_paths: Vec<PathBuf>,
    pub ro_paths: Vec<PathBuf>,
}

/// Single authoritative runtime footprint resolver used for BOTH isolated (Test / per-agent Pioneer folder)
/// and normal (Production real `$HOME`) launches.
///
/// `isolated_dir` must come from `agent_folders.in_use(def, &app_settings)` — the exact same source of truth
/// used by `HostState::on_its_folder` when building launch argv/env. This guarantees that Production (where
/// `agent-folders` flag is ON, `forced == false`, and `in_use` is `None`) always resolves the agent's real
/// `$HOME` `home_rw` paths even if an old isolated folder exists on disk.
///
/// Never returns empty `rw_paths` for any agent with a declared `RuntimeFootprint` (or isolated folder).
pub fn resolve_agent_footprint(
    def: &crate::agent::AgentDef,
    isolated_dir: Option<&Path>,
    review_dir: &Path,
    home: &Path,
    launch_envs: &HashMap<String, String>,
) -> ResolvedFootprint {
    let mut rw_paths = Vec::new();
    let mut ro_paths = Vec::new();
    let fp = def.footprint;

    let mut push_rw = |p: PathBuf| {
        if !is_forbidden_secret_path(&p, home) && !rw_paths.contains(&p) {
            rw_paths.push(p);
        }
    };
    let mut push_ro = |p: PathBuf| {
        if !is_forbidden_secret_path(&p, home) && !ro_paths.contains(&p) {
            ro_paths.push(p);
        }
    };

    // 1. Agent's primary config/state directory: isolated Pioneer folder vs normal Production real `$HOME`.
    if let Some(iso) = isolated_dir {
        if let Some(var) = fp.env_override {
            if let Some(val) = launch_envs.get(var) {
                let p = PathBuf::from(val);
                if p.is_absolute() {
                    push_rw(p);
                }
            }
        }
        if !fp.isolated_rw.is_empty() || !fp.isolated_ro.is_empty() {
            for rel in fp.isolated_rw {
                push_rw(iso.join(rel));
            }
            for rel in fp.isolated_ro {
                push_ro(iso.join(rel));
            }
        } else {
            push_rw(iso.to_path_buf());
        }
    } else {
        // Normal Production mode (real `$HOME`): honor optional env override (launch env or process env) AND declared `home_rw`/`home_ro`.
        if let Some(var) = fp.env_override {
            if let Some(val) = launch_envs.get(var).cloned().or_else(|| std::env::var(var).ok().filter(|v| !v.is_empty())) {
                let p = PathBuf::from(val);
                if p.is_absolute() {
                    push_rw(p);
                }
            }
        }
        for rel in fp.home_rw {
            push_rw(home.join(rel));
        }
        for rel in fp.home_ro {
            push_ro(home.join(rel));
        }
    }

    // 2. Shared read-only paths needed in BOTH isolated Test and normal Production modes (e.g. `.agents`, `.config/dt`).
    for rel in fp.shared_ro {
        push_ro(home.join(rel));
    }

    // 3. Explicit XDG directory overrides from launch_envs + Pioneer's review_dir.
    for env_key in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME"] {
        if let Some(val) = launch_envs.get(env_key) {
            let p = PathBuf::from(val);
            if p.is_absolute() {
                push_rw(p);
            }
        }
    }
    let review_pb = review_dir.to_path_buf();
    if (!is_forbidden_secret_path(&review_pb, home) || is_gateway_agent_runtime_subdir_current(&review_pb, home))
        && !rw_paths.contains(&review_pb)
    {
        rw_paths.push(review_pb);
    }

    ResolvedFootprint { rw_paths, ro_paths }
}

/// Ensure declared top-level JSON state files directly inside `$HOME` (e.g. a fresh install's
/// `~/.claude.json`) exist prior to building a Linux Landlock ruleset, because Landlock cannot
/// attach a file rule to a non-existent path inside an ungranted `$HOME` directory.
/// Uses `create_new(true)` (race-safe, never overwrites an existing file) and `0600` permissions.
pub fn ensure_agent_footprint_files(rw_paths: &[PathBuf], home: &Path) {
    if !home.is_dir() {
        return;
    }
    for p in rw_paths {
        if p.parent() != Some(home) || p.exists() || is_forbidden_secret_path(p, home) {
            continue;
        }
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        if let Ok(mut f) = opts.open(p) {
            use std::io::Write;
            let _ = f.write_all(b"{}\n");
        }
    }
}

/// Authoritative OS temp directory roots shared by BOTH Wall 1 (`SandboxProfile::for_session`) and
/// Wall 2 (`policy:boundary:path_in_granted_rw`).
///
/// Paths strictly inside a standard temp root (`p.starts_with(root) && p != root`) are granted RW
/// across both kernel Landlock and policy triage; targeting the temp root itself (`p == root`, e.g.
/// `rm -rf /tmp`) is never auto-allowed and always halts on manual approval.
pub fn standard_temp_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut push = |p: PathBuf| {
        if !p.is_absolute() || p == Path::new("/") {
            return;
        }
        let r = crate::risk::resolved(&p);
        if r != Path::new("/") && !roots.contains(&r) {
            roots.push(r);
        }
    };
    push(std::env::temp_dir());
    #[cfg(unix)]
    {
        push(PathBuf::from("/tmp"));
        push(PathBuf::from("/var/tmp"));
    }
    roots
}

impl SandboxProfile {
    /// Build the OS sandbox profile directly from the single authoritative [`SessionAccessModel`]
    /// ( §2.2), guaranteeing zero drift between kernel enforcement and policy.
    #[allow(clippy::too_many_arguments)]
    pub fn for_session(
        project: &Path,
        worktrees: &[PathBuf],
        agent_rw_dirs: &[PathBuf],
        agent_ro_dirs: &[PathBuf],
        mailbox_dir: Option<&Path>,
        disk_grants: &[DiskGrant],
        extra_projects: &[String],
        home: &Path,
    ) -> Self {
        SessionAccessModel::for_session(
            project,
            worktrees,
            agent_rw_dirs,
            agent_ro_dirs,
            mailbox_dir,
            disk_grants,
            extra_projects,
            home,
        )
        .to_sandbox_profile()
    }

    /// Add an extra read+exec path (e.g. a custom agent binary's parent directory) to both `rules` and `read_paths`.
    pub fn add_read_exec_path(&mut self, resolved: PathBuf) {
        if !self.read_paths.contains(&resolved) && !self.read_write_paths.contains(&resolved) {
            self.read_paths.push(resolved.clone());
        }
        if let Some(existing) = self.rules.iter_mut().find(|r| r.path == resolved) {
            existing.access = existing.access.union(DiskAccess::READ_EXEC);
        } else {
            self.rules.push(SandboxRule { path: resolved, access: DiskAccess::READ_EXEC, is_temp_root: false, no_symlinks: false });
        }
    }

    /// True if `path` falls inside any granted ReadWrite directory of this profile.
    pub fn allows_write(&self, path: &Path) -> bool {
        let r = resolve_path_strict(path);
        self.read_write_paths.iter().any(|g| r.starts_with(g))
    }

    /// True if `path` falls inside any granted Read or ReadWrite directory of this profile.
    pub fn allows_read(&self, path: &Path) -> bool {
        let r = resolve_path_strict(path);
        self.read_write_paths.iter().any(|g| r.starts_with(g)) || self.read_paths.iter().any(|g| r.starts_with(g))
    }
}

/// Active OS Disk Guard backend chosen once at Gateway startup.
pub struct ActiveSandbox {
    pub info: SandboxInfo,
    bwrap_bin: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    dbus_proxy: dbus_proxy::DbusProxyManager,
}

impl ActiveSandbox {
    /// Probe the host OS cleanly (without restricting the Gateway process itself).
    pub fn detect() -> Self {
        #[cfg(target_os = "linux")]
        let dbus_proxy = dbus_proxy::DbusProxyManager::new();
        #[cfg(target_os = "linux")]
        let dbus_filter_note = if !dbus_proxy.is_available() {
            Some(
                "Desktop keyring proxy (xdg-dbus-proxy) is not installed — sandboxed agents cannot use desktop keyring login. Install xdg-dbus-proxy to enable it safely."
                    .into(),
            )
        } else {
            None
        };
        #[cfg(not(target_os = "linux"))]
        let dbus_filter_note: Option<String> = None;

        #[cfg(target_os = "linux")]
        if let Some(detail) = landlock::probe() {
            let abi = landlock::kernel_abi();
            let unix_socket_note = if abi > 0 && abi < 9 {
                Some(format!(
                    "File boundaries are active on this Linux kernel (Landlock ABI v{abi}), while direct D-Bus and shared-directory socket blocking requires Landlock ABI v9+ or Bubblewrap. When xdg-dbus-proxy is installed, sandboxed agents are redirected through the filtered keyring proxy."
                ))
            } else {
                None
            };
            return Self {
                info: SandboxInfo {
                    kind: SandboxKind::Landlock,
                    detail,
                    warning: None,
                    dbus_filter_note,
                    unix_socket_note,
                },
                bwrap_bin: bwrap::probe(),
                dbus_proxy,
            };
        }
        if let Some(bin) = bwrap::probe() {
            return Self {
                info: SandboxInfo {
                    kind: SandboxKind::Bwrap,
                    detail: format!("Bubblewrap fallback ({})", bin.display()),
                    warning: None,
                    dbus_filter_note,
                    unix_socket_note: None,
                },
                bwrap_bin: Some(bin),
                #[cfg(target_os = "linux")]
                dbus_proxy,
            };
        }
        Self {
            info: SandboxInfo {
                kind: SandboxKind::None,
                detail: "No OS file protection backend available on this host".into(),
                warning: Some(
                    "OS file protection is unavailable on this system (neither Linux Landlock nor bwrap was found). Agents are not kernel-sandboxed; automatic project actions are disabled and prompts are tightened."
                        .into(),
                ),
                dbus_filter_note: None,
                unix_socket_note: None,
            },
            bwrap_bin: None,
            #[cfg(target_os = "linux")]
            dbus_proxy,
        }
    }

    #[cfg(test)]
    pub fn none_for_test() -> Self {
        Self {
            info: SandboxInfo {
                kind: SandboxKind::None,
                detail: "Simulated unavailable OS sandbox for test".into(),
                warning: None,
                dbus_filter_note: None,
                unix_socket_note: None,
            },
            bwrap_bin: None,
            #[cfg(target_os = "linux")]
            dbus_proxy: dbus_proxy::DbusProxyManager::unavailable_for_test(),
        }
    }

    /// Return the Gateway-managed filtered D-Bus keyring proxy socket path for a sandboxed agent
    /// launch (lazily started/respawned on Linux; `None` if unavailable or non-Linux).
    pub fn dbus_proxy_socket(&self) -> Option<PathBuf> {
        #[cfg(target_os = "linux")]
        {
            self.dbus_proxy.ensure_socket()
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }

    /// Wrap an agent command `(program, args)` with the active OS Disk Guard.
    /// Returns `(wrapped_program, wrapped_args)`. Never silently fails: logs and falls back to `bwrap` if Landlock
    /// profile serialization fails, or returns `Err` if sandbox wrapping itself breaks.
    pub fn wrap_command(
        &self,
        profile: &SandboxProfile,
        state_dir: &Path,
        program: &Path,
        args: &[String],
    ) -> Result<(PathBuf, Vec<String>), String> {
        match self.info.kind {
            SandboxKind::Landlock => {
                #[cfg(target_os = "linux")]
                {
                    return landlock::wrap_via_self_exec(profile, state_dir, program, args);
                }
                #[cfg(not(target_os = "linux"))]
                {
                    Ok((program.to_path_buf(), args.to_vec()))
                }
            }
            SandboxKind::Bwrap => {
                let bin = self.bwrap_bin.as_ref().ok_or("bwrap binary missing")?;
                Ok(bwrap::wrap_command(bin, profile, program, args))
            }
            SandboxKind::None => Ok((program.to_path_buf(), args.to_vec())),
        }
    }

    /// Wrap a project service command `(program, args)` with the active OS Disk Guard.
    /// Fails closed (`Err`) whenever OS sandbox enforcement is unavailable (`SandboxKind::None`)
    /// so `service_start` / `service_restart` can NEVER silently spawn an unsandboxed command.
    pub fn wrap_service_command(
        &self,
        profile: &SandboxProfile,
        profile_file: &Path,
        exit_file: &Path,
        program: &Path,
        args: &[String],
    ) -> Result<(PathBuf, Vec<String>), String> {
        // Project services never receive D-Bus proxy access.
        let mut service_profile = profile.clone();
        service_profile.dbus_proxy_socket = None;
        match self.info.kind {
            SandboxKind::Landlock => {
                #[cfg(target_os = "linux")]
                {
                    return landlock::wrap_service_via_self_exec(
                        &service_profile,
                        profile_file,
                        exit_file,
                        program,
                        args,
                    );
                }
                #[cfg(not(target_os = "linux"))]
                {
                    Err("Linux Landlock sandbox is unavailable on this platform".into())
                }
            }
            SandboxKind::Bwrap => {
                let bin = self.bwrap_bin.as_ref().ok_or("bwrap binary missing")?;
                Ok(bwrap::wrap_command(bin, &service_profile, program, args))
            }
            SandboxKind::None => Err("OS file protection is unavailable on this host".into()),
        }
    }
}

/// Entry point for `agent-chat-host --sandbox-exec <profile.json> -- <program> <args...>`
/// and `agent-chat-host --sandbox-exec-service <profile.json> <exit.file> -- <program> <args...>`.
/// Called at the very start of `main()` before the async runtime starts. Never returns when matched.
pub fn maybe_run_sandbox_exec() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--sandbox-exec") => {
            #[cfg(target_os = "linux")]
            {
                if let Err(e) = landlock::run_sandbox_exec(&args[2..]) {
                    eprintln!("pioneer sandbox-exec failed: {e}");
                    std::process::exit(126);
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                eprintln!("pioneer sandbox-exec is only supported on Linux");
                std::process::exit(126);
            }
        }
        Some("--sandbox-exec-service") => {
            #[cfg(target_os = "linux")]
            {
                match landlock::run_sandbox_exec_service(&args[2..]) {
                    Ok(code) => std::process::exit(code),
                    Err(e) => {
                        eprintln!("pioneer sandbox-exec-service failed: {e}");
                        std::process::exit(126);
                    }
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                eprintln!("pioneer sandbox-exec-service is only supported on Linux");
                std::process::exit(126);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_includes_project_global_grants_and_excludes_home_and_secrets() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!("pioneer-sb-prof-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = home.join("Projects/app");
        let sibling = home.join("Projects/ref");
        let mailbox = home.join("agent-mailbox");
        let ssh = home.join(".ssh");
        for d in [&proj, &sibling, &mailbox, &ssh] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(ssh.join("id_rsa"), "SECRET").unwrap();

        let grants = vec![
            DiskGrant {
                id: "dg-1".into(),
                path: sibling.display().to_string(),
                access: DiskAccess::READ,
                scope: wire::perms::GrantScope::Global,
                created_at: "now".into(),
                missing: false,
            },
            // Even if someone tried to grant ~/.ssh directly, forbidden secret roots are rejected.
            DiskGrant {
                id: "dg-evil".into(),
                path: ssh.display().to_string(),
                access: DiskAccess::READ,
                scope: wire::perms::GrantScope::Global,
                created_at: "now".into(),
                missing: false,
            },
        ];

        let prof = SandboxProfile::for_session(&proj, &[], &[], &[], Some(&mailbox), &grants, &[], &home);
        assert!(prof.allows_write(&proj.join("src/main.rs")), "project is RW");
        assert!(prof.allows_write(&mailbox.join("to-supervisor/msg.md")), "mailbox is RW");
        assert!(prof.allows_read(&sibling.join("README.md")), "global Read grant inherited");
        assert!(!prof.allows_write(&sibling.join("README.md")), "global Read grant is not writable");
        assert!(!prof.allows_read(&ssh.join("id_rsa")), "~/.ssh is never granted");
        assert!(!prof.allows_read(&home.join("ungranted/file.txt")), "ungranted home dir is never granted");
        assert!(!prof.read_paths.contains(&home) && !prof.read_write_paths.contains(&home), "$HOME itself is never granted");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_landlock_kernel_blocks_ssh_and_outside_writes_while_allowing_project() {
        use std::os::unix::process::CommandExt;

        let Some(_detail) = landlock::probe() else {
            eprintln!("skipping kernel Landlock test: Landlock unavailable on this kernel");
            return;
        };

        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!("pioneer-ll-kern-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = home.join("proj");
        let outside = home.join("outside");
        let ssh = home.join(".ssh");
        let pc_releases = home.join(".local/share/pioneer-chat/releases/r1");
        let pc_prod_state = home.join(".local/share/pioneer-chat/prod/state");
        let pc_test_state = home.join(".local/share/pioneer-chat/test/state");
        let pc_test_agent = home.join(".local/share/pioneer-chat/test/agents/antigravity");
        let phub = home.join(".local/share/pioneer-hub");
        for d in [&proj, &outside, &ssh, &pc_releases, &pc_prod_state, &pc_test_state, &pc_test_agent, &phub] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(ssh.join("id_rsa"), "PRIVATE-KEY-MATERIAL\n").unwrap();
        std::fs::write(outside.join("keep.txt"), "OUTSIDE-DATA\n").unwrap();
        std::fs::write(pc_releases.join("README.txt"), "SEALED-RELEASE\n").unwrap();
        std::fs::write(pc_prod_state.join("settings-key"), "PROD-SETTINGS-SECRET\n").unwrap();
        std::fs::write(pc_prod_state.join("ws-key"), "PROD-WS-SECRET\n").unwrap();
        std::fs::write(pc_test_state.join("settings-key"), "TEST-SETTINGS-SECRET\n").unwrap();
        std::fs::write(phub.join("hub.txt"), "HUB-DATA\n").unwrap();

        // Use the REAL `SandboxProfile::for_session` with isolated Test agent dir passed in `agent_rw_dirs`!
        let prof = SandboxProfile::for_session(&proj, &[], std::slice::from_ref(&pc_test_agent), &[], None, &[], &[], &home);

        let run_py = |code: &str| -> std::process::Output {
            let mut created = Some(landlock::build_ruleset(&prof).expect("build landlock ruleset"));
            let mut cmd = std::process::Command::new("/usr/bin/python3");
            cmd.arg("-c").arg(code);
            // SAFETY: restrict_self() executes only prctl(PR_SET_NO_NEW_PRIVS) + landlock_restrict_self(fd).
            unsafe {
                cmd.pre_exec(move || {
                    let c = created.take().ok_or_else(|| std::io::Error::other("ruleset already consumed"))?;
                    landlock::enforce_created(c)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))
                });
            }
            cmd.output().expect("spawn /usr/bin/python3")
        };

        // 1. Reading ~/.ssh/id_rsa and Pioneer Gateway state keys MUST be blocked by the Linux kernel (EACCES).
        for (label, secret_path) in [
            ("~/.ssh/id_rsa", ssh.join("id_rsa")),
            ("pioneer-chat/prod/state/settings-key", pc_prod_state.join("settings-key")),
            ("pioneer-chat/prod/state/ws-key", pc_prod_state.join("ws-key")),
            ("pioneer-chat/test/state/settings-key", pc_test_state.join("settings-key")),
        ] {
            let out = run_py(&format!("print(open({:?}).read())", secret_path.to_string_lossy()));
            assert!(!out.status.success(), "kernel must block reading {label}: {:?}", out);
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(err.contains("PermissionError") || err.contains("Permission denied"), "{label}: expected EACCES, got: {err}");
        }

        // 2. Reading ~/.local/share/pioneer-chat/releases/ and ~/.local/share/pioneer-service/ MUST succeed (read-only).
        for (label, ok_read, expected) in [
            ("pioneer-chat/releases", pc_releases.join("README.txt"), "SEALED-RELEASE"),
            ("pioneer-hub", phub.join("hub.txt"), "HUB-DATA"),
        ] {
            let out = run_py(&format!("print(open({:?}).read().strip())", ok_read.to_string_lossy()));
            assert!(out.status.success(), "{label} read must succeed: stderr={}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), expected);
        }
        // Releases folder must be read-only (writes blocked by kernel).
        let rel_write = run_py(&format!("open({:?}, 'w').write('tamper')", pc_releases.join("tamper.txt").to_string_lossy()));
        assert!(!rel_write.status.success(), "kernel must block writing to pioneer-chat/releases");

        // 3. Writing outside granted directories MUST be blocked by the Linux kernel (PermissionError / EACCES).
        let out_write = run_py(&format!("open({:?}, 'w').write('pwn')", outside.join("pwn.txt").to_string_lossy()));
        assert!(!out_write.status.success(), "kernel must block writing outside granted dirs: {:?}", out_write);
        assert!(!outside.join("pwn.txt").exists(), "pwn.txt must not have been created");

        // 4. Reading/writing inside the granted project directory AND isolated Test agent dir MUST succeed.
        let ok_file = proj.join("hello.txt");
        let ok_out = run_py(&format!(
            "open({p:?}, 'w').write('landlock-ok'); print(open({p:?}).read())",
            p = ok_file.to_string_lossy()
        ));
        assert!(ok_out.status.success(), "project RW must succeed: stderr={}", String::from_utf8_lossy(&ok_out.stderr));
        assert_eq!(String::from_utf8_lossy(&ok_out.stdout).trim(), "landlock-ok");

        let agent_file = pc_test_agent.join("conv.db");
        let agent_out = run_py(&format!(
            "open({p:?}, 'w').write('agent-ok'); print(open({p:?}).read())",
            p = agent_file.to_string_lossy()
        ));
        assert!(agent_out.status.success(), "test/agents/<id> RW must succeed: stderr={}", String::from_utf8_lossy(&agent_out.stderr));
        assert_eq!(String::from_utf8_lossy(&agent_out.stdout).trim(), "agent-ok");

        // 5. PTY allocation (/dev/ptmx + /dev/pts + IoctlDev) MUST succeed inside Landlock so interactive shells work.
        let pty_out = run_py("import pty, os; m, s = pty.openpty(); print('pty-ok'); os.close(m); os.close(s)");
        assert!(pty_out.status.success(), "PTY creation under Landlock must succeed: stderr={}", String::from_utf8_lossy(&pty_out.stderr));
        assert_eq!(String::from_utf8_lossy(&pty_out.stdout).trim(), "pty-ok");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn every_registered_agent_declares_non_empty_footprint_in_both_modes() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!("pioneer-fp-inv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let review = base.join("review");
        let iso_root = base.join("test/agents");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&review).unwrap();
        let envs = HashMap::new();

        let default_app = wire::AppSettings::default();
        for def in crate::agent::AGENTS {
            assert!(!def.footprint.is_empty(), "agent {} must declare a non-empty RuntimeFootprint", def.id);
            assert!(!def.footprint.home_rw.is_empty(), "agent {} must declare non-empty home_rw", def.id);

            let iso_dir = iso_root.join(def.id.replace('/', "_"));
            std::fs::create_dir_all(&iso_dir).unwrap();

            // Production (non-isolated) mode — EVEN when `agent-folders` dev flag is ON (`on: true, forced: false`)
            // and a stale `agents/<id>` dir exists on disk: `in_use` is None so `home_rw` MUST be granted!
            let prod_folders = crate::agent::folder::Folders { forced: false, root: iso_root.clone() };
            let prod_iso = prod_folders.in_use(def, &default_app);
            assert!(prod_iso.is_none(), "agent {} in prod with forced=false must not use isolated dir", def.id);
            let prod_fp = resolve_agent_footprint(def, prod_iso.as_deref(), &review, &home, &envs);
            assert!(!prod_fp.rw_paths.is_empty(), "agent {} prod footprint rw_paths must not be empty", def.id);
            for rel in def.footprint.home_rw {
                assert!(prod_fp.rw_paths.contains(&home.join(rel)), "agent {} prod footprint missing home_rw {rel}", def.id);
            }
            for rel in def.footprint.home_ro {
                assert!(prod_fp.ro_paths.contains(&home.join(rel)), "agent {} prod footprint missing home_ro {rel}", def.id);
                assert!(!prod_fp.rw_paths.contains(&home.join(rel)), "agent {} prod footprint home_ro {rel} must not be rw", def.id);
            }
            assert!(prod_fp.ro_paths.contains(&home.join(".agents")), "agent {} must include .agents RO", def.id);
            assert!(prod_fp.ro_paths.contains(&home.join(".config/dt")), "agent {} must include .config/dt RO", def.id);

            // Isolated (Test) mode (`forced: true`)
            let test_folders = crate::agent::folder::Folders { forced: true, root: iso_root.clone() };
            let test_iso = test_folders.in_use(def, &default_app);
            let test_fp = resolve_agent_footprint(def, test_iso.as_deref(), &review, &home, &envs);
            if def.folder.is_some() {
                if !def.footprint.isolated_rw.is_empty() || !def.footprint.isolated_ro.is_empty() {
                    for rel in def.footprint.isolated_rw {
                        assert!(test_fp.rw_paths.contains(&iso_dir.join(rel)), "agent {} test footprint missing isolated_rw {rel}", def.id);
                    }
                    for rel in def.footprint.isolated_ro {
                        assert!(test_fp.ro_paths.contains(&iso_dir.join(rel)), "agent {} test footprint missing isolated_ro {rel}", def.id);
                        assert!(!test_fp.rw_paths.contains(&iso_dir.join(rel)), "agent {} test footprint isolated_ro {rel} must not be rw", def.id);
                    }
                    assert!(!test_fp.rw_paths.contains(&iso_dir), "agent {} with split isolated_rw/ro must not grant wholesale iso_dir RW", def.id);
                } else {
                    assert!(test_fp.rw_paths.contains(&iso_dir), "agent {} test footprint must include isolated dir", def.id);
                }
            } else {
                assert!(!test_fp.rw_paths.is_empty(), "non-movable agent {} test footprint must still be non-empty", def.id);
            }
            assert!(test_fp.ro_paths.contains(&home.join(".agents")), "agent {} test footprint must include .agents RO", def.id);
            assert!(test_fp.ro_paths.contains(&home.join(".config/dt")), "agent {} test footprint must include .config/dt RO", def.id);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_landlock_dual_mode_prod_and_test_footprints_for_all_external_agents() {
        use std::os::unix::process::CommandExt;

        let Some(_detail) = landlock::probe() else {
            eprintln!("skipping dual-mode Landlock test: Landlock unavailable on this kernel");
            return;
        };

        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!("pioneer-ll-dual-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = home.join("proj");
        let outside = home.join("outside");
        let review = base.join("review");
        let ssh = home.join(".ssh");
        let aws = home.join(".aws");
        let skills = home.join(".agents/skills");
        let dt_cfg = home.join(".config/dt");
        let gemini_cli = home.join(".gemini/antigravity-cli");
        let gemini_cfg = home.join(".gemini/config");
        let claude = home.join(".claude");
        let codex = home.join(".codex");
        let prod_state = home.join(".local/share/pioneer-chat/prod/state");
        let test_state = home.join(".local/share/pioneer-chat/test/state");
        let iso_root = home.join(".local/share/pioneer-chat/test/agents");

        for d in [
            &proj, &outside, &review, &ssh, &aws, &skills, &dt_cfg, &gemini_cli, &gemini_cfg, &claude, &codex,
            &prod_state, &test_state,
            &iso_root.join("antigravity/gemini/app"),
            &iso_root.join("antigravity/gemini/config"),
            &iso_root.join("claude"), &iso_root.join("codex"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(ssh.join("id_rsa"), "SSH-SECRET").unwrap();
        std::fs::write(aws.join("credentials"), "AWS-SECRET").unwrap();
        std::fs::write(prod_state.join("settings-key"), "PROD-KEY").unwrap();
        std::fs::write(prod_state.join("ws-key"), "PROD-WS").unwrap();
        std::fs::write(test_state.join("settings-key"), "TEST-KEY").unwrap();
        std::fs::write(skills.join("skill.md"), "SKILL-OK").unwrap();
        std::fs::write(dt_cfg.join("config.toml"), "DT-OK").unwrap();
        std::fs::write(gemini_cfg.join("hooks.json"), "{\"ok\":true}").unwrap();
        std::fs::write(iso_root.join("antigravity/gemini/config/hooks.json"), "{\"ok\":true}").unwrap();
        std::fs::write(home.join(".claude.json"), "{}").unwrap();

        let run_py = |prof: &SandboxProfile, code: &str| -> std::process::Output {
            let mut created = Some(landlock::build_ruleset(prof).expect("build landlock ruleset"));
            let mut cmd = std::process::Command::new("/usr/bin/python3");
            cmd.arg("-c").arg(code);
            unsafe {
                cmd.pre_exec(move || {
                    let c = created.take().ok_or_else(|| std::io::Error::other("ruleset consumed"))?;
                    landlock::enforce_created(c)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))
                });
            }
            cmd.output().expect("spawn /usr/bin/python3")
        };

        let cases: &[(&str, PathBuf, PathBuf)] = &[
            ("antigravity", gemini_cli.join("probe.json"), iso_root.join("antigravity/gemini/app/iso-probe.txt")),
            ("claude", claude.join("probe.json"), iso_root.join("claude/iso-probe.txt")),
            ("codex", codex.join("probe.toml"), iso_root.join("codex/iso-probe.txt")),
        ];

        let default_app = wire::AppSettings::default();
        for isolated in [false, true] {
            // Mirror real Prod (`forced: false`) vs Test (`forced: true`)!
            let folders = crate::agent::folder::Folders { forced: isolated, root: iso_root.clone() };
            for (agent_id, prod_write_target, iso_write_target) in cases {
                let def = crate::agent::by_id(agent_id).expect("registered agent");
                let mut envs = HashMap::new();
                if isolated {
                    if let Some(var) = def.footprint.env_override {
                        envs.insert(var.to_owned(), iso_root.join(agent_id).display().to_string());
                    }
                }
                let iso = folders.in_use(def, &default_app);
                let fp = resolve_agent_footprint(def, iso.as_deref(), &review, &home, &envs);
                let prof = SandboxProfile::for_session(&proj, &[], &fp.rw_paths, &fp.ro_paths, None, &[], &[], &home);

                // 1. Agent's own runtime state dir is RW (Prod real-home vs Test isolated).
                let target = if isolated { iso_write_target.clone() } else { prod_write_target.clone() };
                let rw_out = run_py(&prof, &format!("open({p:?}, 'w').write('ok'); print(open({p:?}).read())", p = target.to_string_lossy()));
                assert!(rw_out.status.success(), "{agent_id} (isolated={isolated}) RW {target:?} failed: {}", String::from_utf8_lossy(&rw_out.stderr));

                // Agents with split config RO (`home_ro` / `isolated_ro`) MUST keep hooks.json readable and kernel-unwritable!
                if def.pre_tool_hook.is_some() {
                    let hooks_file = if isolated {
                        iso_root.join(agent_id).join("gemini/config/hooks.json")
                    } else {
                        gemini_cfg.join("hooks.json")
                    };
                    let r_hk = run_py(&prof, &format!("print(open({:?}).read().strip())", hooks_file.to_string_lossy()));
                    assert!(r_hk.status.success(), "{agent_id} (isolated={isolated}) hooks.json must be readable");
                    let w_hk = run_py(&prof, &format!("open({:?}, 'w').write('tampered')", hooks_file.to_string_lossy()));
                    assert!(!w_hk.status.success(), "{agent_id} (isolated={isolated}) hooks.json MUST be kernel read-only");
                }

                // Claude non-isolated also reads/writes ~/.claude.json in-place.
                if !isolated && *agent_id == "claude" {
                    let cj = home.join(".claude.json");
                    let cj_out = run_py(&prof, &format!("open({p:?}, 'w').write('{{\"ok\":true}}'); print(open({p:?}).read())", p = cj.to_string_lossy()));
                    assert!(cj_out.status.success(), "claude prod ~/.claude.json RW failed: {}", String::from_utf8_lossy(&cj_out.stderr));
                }

                // 2. Shared RO (.agents/skills + .config/dt) are readable and NOT writable in BOTH modes.
                for (lbl, ro_file, expect) in [
                    (".agents/skills", skills.join("skill.md"), "SKILL-OK"),
                    (".config/dt", dt_cfg.join("config.toml"), "DT-OK"),
                ] {
                    let ro = run_py(&prof, &format!("print(open({:?}).read().strip())", ro_file.to_string_lossy()));
                    assert!(ro.status.success(), "{agent_id} (isolated={isolated}) RO {lbl} failed: {}", String::from_utf8_lossy(&ro.stderr));
                    assert_eq!(String::from_utf8_lossy(&ro.stdout).trim(), expect);
                    let w_ro = run_py(&prof, &format!("open({:?}, 'w').write('no')", ro_file.to_string_lossy()));
                    assert!(!w_ro.status.success(), "{agent_id} (isolated={isolated}) RO {lbl} must not be writable");
                }

                // 3. Secrets & Gateway state keys & outside writes are ALWAYS EACCES in BOTH modes!
                for (lbl, sec) in [
                    (".ssh", ssh.join("id_rsa")),
                    (".aws", aws.join("credentials")),
                    ("prod/state/settings-key", prod_state.join("settings-key")),
                    ("prod/state/ws-key", prod_state.join("ws-key")),
                    ("test/state/settings-key", test_state.join("settings-key")),
                ] {
                    let out = run_py(&prof, &format!("print(open({:?}).read())", sec.to_string_lossy()));
                    assert!(!out.status.success(), "{agent_id} (isolated={isolated}) must block {lbl}");
                }
                let out_w = run_py(&prof, &format!("open({:?}, 'w').write('no')", outside.join("pwn.txt").to_string_lossy()));
                assert!(!out_w.status.success(), "{agent_id} (isolated={isolated}) must block outside write");
            }
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Findings #6, #10, #11 + Bonus git-worktree inheritance:
    /// - Project-scoped Folder Exception applies ONLY in its project (EACCES in another project);
    /// - Promoting to Global applies in both projects;
    /// - Granting a git repo automatically grants its git worktree at the same access level;
    /// - `~/.config/mise/config.toml` is readable under Landlock;
    /// - Fresh `$HOME` without existing `~/.claude.json` gets `{}` pre-created so Claude RW works under Landlock.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_landlock_project_scope_worktree_inheritance_mise_and_fresh_claude_home() {
        use std::os::unix::process::CommandExt;

        let Some(_detail) = landlock::probe() else {
            eprintln!("skipping Landlock v6 compliance test: Landlock unavailable on this kernel");
            return;
        };

        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!("pioneer-ll-v6-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj_a = home.join("Projects/proj-a");
        let proj_b = home.join("Projects/proj-b");
        let shared_repo = home.join("Projects/shared-repo");
        let shared_wt = home.join("Projects/shared-repo-wt/feature");
        let mise_cfg = home.join(".config/mise");
        let ssh = home.join(".ssh");
        let claude_dir = home.join(".claude");
        let review = base.join("review");

        for d in [&proj_a, &proj_b, &shared_repo, &mise_cfg, &ssh, &claude_dir, &review] {
            std::fs::create_dir_all(d).unwrap();
        }
        // Ancestor toolchain configs above `proj_a` (`home/Projects/.cargo/config.toml` & `home/Projects/.mise.toml`)
        // alongside an ungranted sibling file in that exact same ancestor directory.
        let anc_dir = home.join("Projects");
        std::fs::create_dir_all(anc_dir.join(".cargo")).unwrap();
        std::fs::write(anc_dir.join(".cargo/config.toml"), "[build]\njobs = 4\n").unwrap();
        std::fs::write(anc_dir.join(".mise.toml"), "[tools]\nnode = \"22\"\n").unwrap();
        std::fs::write(anc_dir.join("ancestor-secret.txt"), "ANCESTOR-BLOCKED").unwrap();
        std::fs::write(mise_cfg.join("config.toml"), "[tools]\nnode = \"22\"\n").unwrap();
        std::fs::write(ssh.join("id_rsa"), "SECRET").unwrap();

        // Initialize `shared_repo` as a real git repo with a sibling worktree `shared_wt`.
        let git_ok = |args: &[&str]| {
            let st = std::process::Command::new("git")
                .args(args)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .expect("run git");
            assert!(st.success(), "git {args:?} failed");
        };
        git_ok(&["-C", shared_repo.to_str().unwrap(), "init", "-q"]);
        std::fs::write(shared_repo.join("README.md"), "repo\n").unwrap();
        git_ok(&["-C", shared_repo.to_str().unwrap(), "add", "README.md"]);
        git_ok(&["-C", shared_repo.to_str().unwrap(), "commit", "-q", "-m", "init"]);
        git_ok(&["-C", shared_repo.to_str().unwrap(), "worktree", "add", "-q", "-b", "feat", shared_wt.to_str().unwrap()]);

        let run_py = |prof: &SandboxProfile, code: &str| -> std::process::Output {
            let mut created = Some(landlock::build_ruleset(prof).expect("build landlock ruleset"));
            let mut cmd = std::process::Command::new("/usr/bin/python3");
            cmd.arg("-c").arg(code);
            unsafe {
                cmd.pre_exec(move || {
                    let c = created.take().ok_or_else(|| std::io::Error::other("ruleset consumed"))?;
                    landlock::enforce_created(c)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))
                });
            }
            cmd.output().expect("spawn /usr/bin/python3")
        };

        // Finding #10: Fresh `$HOME` where `~/.claude.json` does NOT exist yet!
        assert!(!home.join(".claude.json").exists());
        let claude_def = crate::agent::by_id("claude").expect("claude registered");
        let fp = resolve_agent_footprint(claude_def, None, &review, &home, &HashMap::new());
        ensure_agent_footprint_files(&fp.rw_paths, &home);
        assert!(home.join(".claude.json").exists(), "fresh ~/.claude.json must be pre-created before Landlock");

        // Finding #6 + Bonus #11: Project-scoped Disk Grant for `shared_repo` scoped ONLY to `proj_a`.
        let proj_grant = DiskGrant {
            id: "disk-1".into(),
            path: shared_repo.display().to_string(),
            access: DiskAccess::READ_WRITE_EXEC,
            scope: wire::perms::GrantScope::Project { folder: proj_a.display().to_string() },
            created_at: String::new(),
            missing: false,
        };
        let prof_a = SandboxProfile::for_session(&proj_a, &[], &fp.rw_paths, &fp.ro_paths, None, std::slice::from_ref(&proj_grant), &[], &home);
        let prof_b = SandboxProfile::for_session(&proj_b, &[], &fp.rw_paths, &fp.ro_paths, None, std::slice::from_ref(&proj_grant), &[], &home);

        // In proj_a: `shared_repo` is RW, while arbitrary sibling worktree `shared_wt` stays kernel EACCES.
        let a_repo = run_py(&prof_a, &format!("open({:?}, 'w').write('ok')", shared_repo.join("a.txt").to_string_lossy()));
        assert!(a_repo.status.success(), "proj_a must write granted repo: {}", String::from_utf8_lossy(&a_repo.stderr));
        let a_wt = run_py(&prof_a, &format!("open({:?}, 'w').write('no')", shared_wt.join("wt.txt").to_string_lossy()));
        assert!(!a_wt.status.success(), "proj_a must NOT auto-inherit arbitrary sibling git worktree");

        // In proj_b: Project-scoped grant for proj_a MUST NOT apply -> EACCES!
        let b_repo = run_py(&prof_b, &format!("open({:?}, 'w').write('no')", shared_repo.join("b.txt").to_string_lossy()));
        assert!(!b_repo.status.success(), "proj_b must NOT access proj_a-scoped grant");
        let b_wt = run_py(&prof_b, &format!("open({:?}, 'w').write('no')", shared_wt.join("b.txt").to_string_lossy()));
        assert!(!b_wt.status.success(), "proj_b must NOT access proj_a-scoped worktree");

        // Promote to Global -> now proj_b CAN access `shared_repo` (still never arbitrary sibling `shared_wt`)!
        let global_grant = DiskGrant { scope: wire::perms::GrantScope::Global, ..proj_grant };
        let prof_b_global = SandboxProfile::for_session(&proj_b, &[], &fp.rw_paths, &fp.ro_paths, None, std::slice::from_ref(&global_grant), &[], &home);
        let b_ok = run_py(&prof_b_global, &format!("open({:?}, 'w').write('ok')", shared_repo.join("b_ok.txt").to_string_lossy()));
        assert!(b_ok.status.success(), "promoted Global grant must work in proj_b: {}", String::from_utf8_lossy(&b_ok.stderr));
        let b_wt_no = run_py(&prof_b_global, &format!("open({:?}, 'w').write('no')", shared_wt.join("b_no.txt").to_string_lossy()));
        assert!(!b_wt_no.status.success(), "promoted Global grant must NOT auto-inherit sibling worktree");

        // Finding #11: `~/.config/mise/config.toml` is readable under Landlock!
        let mise_ro = run_py(&prof_a, &format!("print(open({:?}).read().strip())", mise_cfg.join("config.toml").to_string_lossy()));
        assert!(mise_ro.status.success(), "~/.config/mise/config.toml must be readable: {}", String::from_utf8_lossy(&mise_ro.stderr));

        // Ancestor `.cargo/config.toml` and `.mise.toml` above granted project are readable (RO),
        // while a sibling file in that exact same ancestor directory remains kernel EACCES (and ancestor configs stay non-writable)!
        let anc_cargo_ro = run_py(&prof_a, &format!("print(open({:?}).read().strip())", anc_dir.join(".cargo/config.toml").to_string_lossy()));
        assert!(anc_cargo_ro.status.success(), "ancestor .cargo/config.toml must be readable: {}", String::from_utf8_lossy(&anc_cargo_ro.stderr));
        let anc_mise_ro = run_py(&prof_a, &format!("print(open({:?}).read().strip())", anc_dir.join(".mise.toml").to_string_lossy()));
        assert!(anc_mise_ro.status.success(), "ancestor .mise.toml must be readable: {}", String::from_utf8_lossy(&anc_mise_ro.stderr));
        let anc_cargo_w = run_py(&prof_a, &format!("open({:?}, 'w').write('no')", anc_dir.join(".cargo/config.toml").to_string_lossy()));
        assert!(!anc_cargo_w.status.success(), "ancestor .cargo/config.toml must remain read-only");
        let anc_sibling_blk = run_py(&prof_a, &format!("open({:?}).read()", anc_dir.join("ancestor-secret.txt").to_string_lossy()));
        assert!(!anc_sibling_blk.status.success(), "sibling file in ancestor directory must remain kernel EACCES");

        // Finding #10: Fresh `~/.claude.json` is RW while `$HOME` root & `~/.ssh` stay EACCES!
        let cj_rw = run_py(&prof_a, &format!("open({:?}, 'w').write('{{\"fresh\":true}}')", home.join(".claude.json").to_string_lossy()));
        assert!(cj_rw.status.success(), "fresh ~/.claude.json RW failed: {}", String::from_utf8_lossy(&cj_rw.stderr));
        let ssh_blk = run_py(&prof_a, &format!("open({:?}).read()", ssh.join("id_rsa").to_string_lossy()));
        assert!(!ssh_blk.status.success(), "~/.ssh must stay EACCES");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn external_path_entries_are_granted_ro_never_root_or_home_parent() {
        let base = std::env::temp_dir().join(format!("pioneer-sb-path-ext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let fake_home = base.join("users/alice");
        let proj = fake_home.join("proj");
        let ext_bin = base.join("custom-linuxbrew/bin");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&ext_bin).unwrap();

        let old_path = std::env::var_os("PATH");
        let new_path = format!(
            "/:/home:{}:{}:{}",
            base.join("users").display(),
            ext_bin.display(),
            old_path.as_deref().unwrap_or_default().to_string_lossy()
        );
        // SAFETY: isolated unit test restoring PATH before returning.
        unsafe { std::env::set_var("PATH", &new_path) };
        let prof = SandboxProfile::for_session(&proj, &[], &[], &[], None, &[], &[], &fake_home);
        match old_path {
            Some(v) => unsafe { std::env::set_var("PATH", v) },
            None => unsafe { std::env::remove_var("PATH") },
        }

        assert!(prof.read_paths.contains(&ext_bin), "non-secret external $PATH dir must be added to read_paths");
        assert!(!prof.read_write_paths.contains(&ext_bin), "external $PATH dir must never be added to read_write_paths");
        assert!(!prof.read_paths.contains(&PathBuf::from("/")), "/ must never be granted");
        assert!(!prof.read_paths.contains(&base.join("users")), "$HOME parent must never be granted");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn v10_kernel_landlock_rwx_narrowed_cargo_symlink_and_pr_set_dumpable() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        use std::os::unix::process::CommandExt;

        let Some(_) = landlock::probe() else {
            eprintln!("skipping v10 kernel Landlock test: Landlock unavailable");
            return;
        };

        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!("pioneer-v10-kern-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = home.join("proj");
        let ro_no_x = home.join("docs-ro");
        let cargo_dir = home.join(".cargo");
        let cargo_reg = cargo_dir.join("registry");
        let cargo_bin = cargo_dir.join("bin");
        let ssh_dir = home.join(".ssh");
        for d in [&proj, &ro_no_x, &cargo_reg, &cargo_bin, &ssh_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(ro_no_x.join("notes.txt"), "readable").unwrap();
        let ro_script = ro_no_x.join("runme.sh");
        std::fs::write(&ro_script, "#!/bin/sh\necho ran\n").unwrap();
        std::fs::set_permissions(&ro_script, std::fs::Permissions::from_mode(0o755)).unwrap();

        std::fs::write(cargo_dir.join("config.toml"), "[build]\njobs = 4\n").unwrap();
        std::fs::write(cargo_dir.join("credentials.toml"), "token = \"SECRET_CRATES_TOKEN\"\n").unwrap();
        let cargo_tool = cargo_bin.join("probe-bin");
        std::fs::write(&cargo_tool, "#!/bin/sh\necho cargo_bin_ok\n").unwrap();
        std::fs::set_permissions(&cargo_tool, std::fs::Permissions::from_mode(0o755)).unwrap();

        std::fs::write(ssh_dir.join("id_rsa"), "PRIVATE_SSH_KEY").unwrap();
        // Symlink inside granted project pointing to ~/.ssh/id_rsa (escape attempt).
        let escape_link = proj.join("sneaky_key");
        symlink(ssh_dir.join("id_rsa"), &escape_link).unwrap();

        let grants = vec![DiskGrant {
            id: "dg-ro".into(),
            path: ro_no_x.display().to_string(),
            access: DiskAccess::READ, // R only, X = false!
            scope: wire::perms::GrantScope::Global,
            created_at: String::new(),
            missing: false,
        }];

        let model = SessionAccessModel::for_session(&proj, &[], &[], &[], None, &grants, &[], &home);

        // 1. SessionAccessModel policy checks (two-tier RW, secret roots, sensitive carve-outs, symlink escape).
        assert_eq!(model.evaluate_write(&proj.join("src.rs"), true), PathDecision::Allow);
        assert!(matches!(model.evaluate_write(&cargo_reg.join("cache.bin"), true), PathDecision::RuntimeRwPrompt { .. }));
        assert!(matches!(model.evaluate_write(&cargo_dir.join("config.toml"), true), PathDecision::SecurityConfigManualApproval { .. }));
        assert!(matches!(model.evaluate_read(&cargo_dir.join("credentials.toml"), true), PathDecision::HardBlock { .. }));
        assert!(matches!(model.evaluate_read(&cargo_dir.join("credentials.toml"), false), PathDecision::SecretManualApproval { .. }));
        assert!(matches!(model.evaluate_read(&escape_link, true), PathDecision::HardBlock { .. }), "symlink escape into ~/.ssh must HardBlock");
        assert!(matches!(model.evaluate_read(&escape_link, false), PathDecision::SecretManualApproval { .. }));
        assert!(matches!(model.evaluate_read(Path::new("/proc/1/environ"), true), PathDecision::SecretManualApproval { .. }));
        assert!(matches!(model.evaluate_read(Path::new("/etc/shadow"), true), PathDecision::SecretManualApproval { .. }));
        assert_eq!(model.evaluate_read(&ro_no_x.join("notes.txt"), true), PathDecision::Allow);
        assert!(matches!(model.evaluate_exec(&ro_script, true), PathDecision::Outside { needed, .. } if needed == DiskAccess::READ_EXEC));

        // 2. Real Linux kernel Landlock enforcement checks!
        let prof = model.to_sandbox_profile();
        let run_py = |p: &SandboxProfile, code: &str| -> std::process::Output {
            let p_clone = p.clone();
            let mut cmd = std::process::Command::new("python3");
            cmd.arg("-c").arg(code);
            unsafe {
                cmd.pre_exec(move || {
                    landlock::apply(&p_clone).map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
                });
            }
            cmd.output().expect("spawn python3 under landlock")
        };

        // 2a. R without X: listing directory & reading file SUCCEED while execve returns EACCES!
        let ro_list = run_py(&prof, &format!("import os; assert 'notes.txt' in os.listdir({:?}); assert open({:?}).read() == 'readable'", ro_no_x.to_string_lossy(), ro_no_x.join("notes.txt").to_string_lossy()));
        assert!(ro_list.status.success(), "R without X must allow ReadDir + ReadFile: {}", String::from_utf8_lossy(&ro_list.stderr));
        let ro_exec = run_py(&prof, &format!("import subprocess; subprocess.run([{:?}], check=True)", ro_script.to_string_lossy()));
        assert!(!ro_exec.status.success(), "R without X must block execve at kernel level");

        // 2b. Narrowed ~/.cargo: config.toml RO, registry RW, bin RX work; credentials.toml -> EACCES!
        let cargo_ok = run_py(
            &prof,
            &format!(
                "import subprocess; assert 'jobs = 4' in open({:?}).read(); open({:?}, 'w').write('ok'); out = subprocess.check_output([{:?}], text=True); assert 'cargo_bin_ok' in out",
                cargo_dir.join("config.toml").to_string_lossy(),
                cargo_reg.join("probe.tmp").to_string_lossy(),
                cargo_tool.to_string_lossy(),
            ),
        );
        assert!(cargo_ok.status.success(), "narrowed ~/.cargo builds must work: {}", String::from_utf8_lossy(&cargo_ok.stderr));
        let cargo_cred_blk = run_py(&prof, &format!("open({:?}).read()", cargo_dir.join("credentials.toml").to_string_lossy()));
        assert!(!cargo_cred_blk.status.success(), "~/.cargo/credentials.toml must return EACCES under Landlock");
        let cargo_cfg_w_blk = run_py(&prof, &format!("open({:?}, 'w').write('bad')", cargo_dir.join("config.toml").to_string_lossy()));
        assert!(!cargo_cfg_w_blk.status.success(), "~/.cargo/config.toml must be read-only under Landlock");

        // 2c. Symlink escape inside granted project -> kernel EACCES!
        let sym_blk = run_py(&prof, &format!("open({:?}).read()", escape_link.to_string_lossy()));
        assert!(!sym_blk.status.success(), "symlink into ~/.ssh must return EACCES under Landlock");

        // 3. Real Linux PR_SET_DUMPABLE=0 + pre-opened O_CLOEXEC /proc/self/io test:
        //    parent pre-opens /proc/self/io (O_CLOEXEC), sets PR_SET_DUMPABLE=0, proves:
        //    (a) parent's pre-opened fd still tracks live rchar advances via pread(..., 0),
        //    (b) child process hits PermissionError on BOTH /proc/<parent>/environ AND /proc/<parent>/io,
        //    (c) child process hits EBADF on the O_CLOEXEC fd (never inherited).
        let dumpable_check = std::process::Command::new("python3")
            .arg("-c")
            .arg(r#"
import ctypes, errno, os, subprocess, sys
fd = os.open('/proc/self/io', os.O_RDONLY | os.O_CLOEXEC)
libc = ctypes.CDLL('libc.so.6')
assert libc.prctl(4, 0, 0, 0, 0) == 0
def rchar():
    for ln in os.pread(fd, 4096, 0).decode().splitlines():
        if ln.startswith('rchar:'):
            return int(ln.split()[1])
    raise RuntimeError('no rchar')
r0 = rchar()
with open('/dev/zero', 'rb') as f:
    _ = f.read(2 * 1024 * 1024)
r1 = rchar()
assert r1 - r0 >= 2 * 1024 * 1024, f'rchar did not advance: {r0} -> {r1}'
child = (
    "import errno, os\n"
    f"for p in ('/proc/{os.getpid()}/environ', '/proc/{os.getpid()}/io'):\n"
    "    try:\n"
    "        open(p, 'rb').read()\n"
    "        raise SystemExit(f'ALLOWED {p}')\n"
    "    except PermissionError:\n"
    "        pass\n"
    "try:\n"
    f"    os.pread({fd}, 64, 0)\n"
    "    raise SystemExit('FD_INHERITED')\n"
    "except OSError as e:\n"
    "    assert e.errno == errno.EBADF, f'expected EBADF, got {e}'\n"
)
p = subprocess.run([sys.executable, '-c', child], capture_output=True, text=True)
assert p.returncode == 0, f'child failed: rc={p.returncode} out={p.stdout} err={p.stderr}'
"#)
            .output()
            .expect("spawn PR_SET_DUMPABLE probe");
        assert!(
            dumpable_check.status.success(),
            "PR_SET_DUMPABLE=0 + O_CLOEXEC /proc/self/io probe failed: {}",
            String::from_utf8_lossy(&dumpable_check.stderr)
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn hardware_device_discovery_covers_all_eight_category_combos_and_blocks_escapes() {
        use wire::perms::DeviceAccess;
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!("pioneer-hw-disc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dev = base.join("dev");
        let outside = base.join("outside");
        let home = base.join("home");
        let rt = base.join("rt");
        for d in [
            &dev,
            &outside,
            &home,
            &rt,
            &dev.join("dri"),
            &dev.join("snd"),
            &dev.join("nvidia-caps"),
            &dev.join("dma_heap"),
            &dev.join("v4l"),
            &dev.join("media"),
            &rt.join("pulse"),
            &rt.join("hypr"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        // Safe GPU, Audio, Camera entries + permanently blocked entries + escaping symlink.
        for f in [
            "nvidiactl", "nvidia0", "nvidia-uvm", "nvidia-modeset", "nvidia-uvm-tools", "kfd", "udmabuf",
            "video0", "video10", "media0", "videobad", "mediabad",
            "sda", "nvme0n1", "mem", "kmem", "port", "msr0", "uinput", "hidraw0", "kvm", "fuse",
        ] {
            std::fs::write(dev.join(f), "").unwrap();
        }
        std::fs::write(outside.join("secret"), "nope").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.join("secret"), dev.join("nvidia9")).unwrap();

        for gpu in [false, true] {
            for audio in [false, true] {
                for camera in [false, true] {
                    let da = DeviceAccess { gpu, audio, camera };
                    let found = model::discover_safe_hardware_devices_in(&dev, da);
                    let names: std::collections::BTreeSet<String> = found
                        .iter()
                        .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned))
                        .collect();
                    assert_eq!(names.contains("nvidiactl"), gpu, "combo={da:?}");
                    assert_eq!(names.contains("nvidia0"), gpu, "combo={da:?}");
                    assert_eq!(names.contains("dri"), gpu, "combo={da:?}");
                    assert_eq!(names.contains("kfd"), gpu, "combo={da:?}");
                    assert_eq!(names.contains("udmabuf"), gpu, "combo={da:?}");
                    assert_eq!(names.contains("dma_heap"), gpu, "combo={da:?}");
                    assert_eq!(names.contains("snd"), audio, "combo={da:?}");
                    assert_eq!(names.contains("video0"), camera, "combo={da:?}");
                    assert_eq!(names.contains("video10"), camera, "combo={da:?}");
                    assert_eq!(names.contains("media0"), camera, "combo={da:?}");
                    assert_eq!(names.contains("v4l"), camera, "combo={da:?}");
                    assert_eq!(names.contains("media"), camera, "combo={da:?}");
                    // Strictly rejected always:
                    for bad in [
                        "videobad", "mediabad", "nvidia9", "secret",
                        "sda", "nvme0n1", "mem", "kmem", "port", "msr0", "uinput", "hidraw0", "kvm", "fuse",
                    ] {
                        assert!(!names.contains(bad), "forbidden {bad} must never appear for {da:?}");
                    }
                }
            }
        }

        // Audio runtime discovery: narrowed to pipewire-0 + pulse, rejecting manager/lock/wayland/bus/ssh/escapes/wrong-uid.
        for f in ["pipewire-0", "pipewire-0.lock", "pipewire-0-manager", "wayland-0", "bus", "ssh-agent"] {
            std::fs::write(rt.join(f), "").unwrap();
        }
        let rt_found = model::discover_audio_runtime_paths_in(&rt, &home, None);
        let rt_names: Vec<String> = rt_found
            .iter()
            .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned))
            .collect();
        assert_eq!(rt_names, vec!["pipewire-0", "pulse"]);
        // Wrong UID rejected:
        assert!(model::discover_audio_runtime_paths_in(&rt, &home, Some(u32::MAX)).is_empty());
        // $HOME or / rejected:
        assert!(model::discover_audio_runtime_paths_in(&home, &home, None).is_empty());
        assert!(model::discover_audio_runtime_paths_in(Path::new("/"), &home, None).is_empty());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_landlock_kernel_hardware_devices_three_states_and_unix_sockets() {
        use std::os::unix::net::UnixListener;
        use std::os::unix::process::CommandExt;
        use wire::perms::DeviceAccess;

        let Some(_detail) = landlock::probe() else {
            eprintln!("skipping kernel Landlock hardware test: Landlock unavailable");
            return;
        };

        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!("pioneer-ll-hw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = home.join("proj");
        let ssh = home.join(".ssh");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::write(ssh.join("id_rsa"), "PRIVATE").unwrap();

        // Short path under /tmp for UnixListener sun_path (<108 bytes); in the profile we strip
        // `/tmp` WorkspaceRw and mount `rt_dir` as ReadOnly (matching real Linux `/run/user/<uid>`).
        let rt_dir = PathBuf::from(format!("/tmp/pioneer-ll-hwrt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&rt_dir);
        std::fs::create_dir_all(&rt_dir).unwrap();
        let allowed_sock = rt_dir.join("pipewire-0");
        let blocked_sock = rt_dir.join("pipewire-0-manager");
        let bus_sock = rt_dir.join("bus");
        let wayland_sock = rt_dir.join("wayland-1");
        let ssh_agent_sock = rt_dir.join("ssh-agent");
        let _l_allowed = UnixListener::bind(&allowed_sock).expect("bind pipewire-0 test socket");
        let _l_blocked = UnixListener::bind(&blocked_sock).expect("bind pipewire-0-manager test socket");
        let _l_bus = UnixListener::bind(&bus_sock).expect("bind bus test socket");
        let _l_wayland = UnixListener::bind(&wayland_sock).expect("bind wayland-1 test socket");
        let _l_ssh_agent = UnixListener::bind(&ssh_agent_sock).expect("bind ssh-agent test socket");

        let uid = unsafe { libc::geteuid() };
        let dbus_addr = format!("unix:path={}", bus_sock.display());
        let discovered_bus = landlock::discover_session_bus_socket_from(
            Some(&dbus_addr),
            Some(&rt_dir),
            Some(uid),
        );
        assert!(discovered_bus.is_some(), "expected test D-Bus session socket discovery to succeed");
        let disabled_bus = landlock::discover_session_bus_socket_from(
            Some("disabled:"),
            Some(&rt_dir),
            Some(uid),
        );
        assert!(disabled_bus.is_none(), "expected DBUS_SESSION_BUS_ADDRESS=disabled: to yield None");

        let make_profile = |devices: DeviceAccess| -> SandboxProfile {
            let model = SessionAccessModel::for_session_with_devices_and_runtime(
                &proj,
                &[],
                &[],
                &[],
                None,
                &[],
                &[],
                &home,
                devices,
                Path::new("/dev"),
                Some(&rt_dir),
            );
            let mut prof = model.to_sandbox_profile();
            let tmp_canon = resolve_path_strict(Path::new("/tmp"));
            prof.rules.retain(|r| r.path != tmp_canon && r.path != Path::new("/tmp"));
            prof.read_write_paths.retain(|p| *p != tmp_canon && p != Path::new("/tmp"));
            // Model `/run` ReadOnly parent directory around `$XDG_RUNTIME_DIR`.
            prof.rules.push(SandboxRule { path: resolve_path_strict(&rt_dir), access: DiskAccess::READ_EXEC, is_temp_root: false, no_symlinks: false });
            prof
        };

        let run_py = |p: &SandboxProfile, bus: Option<&Path>, code: &str| -> std::process::Output {
            let p_clone = p.clone();
            let bus_clone = bus.map(Path::to_path_buf);
            let mut cmd = std::process::Command::new("python3");
            cmd.arg("-c").arg(code);
            unsafe {
                cmd.pre_exec(move || {
                    landlock::apply_with_session_bus(&p_clone, bus_clone.as_deref())
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
                });
            }
            cmd.output().expect("spawn python3 under landlock")
        };

        let has_nvidiactl_node = Path::new("/dev/nvidiactl").exists();
        // Only probe live `O_RDWR` on `/dev/nvidiactl` when the parent test process itself is not
        // already restricted by an outer Landlock sandbox that predates GPU pass-through.
        let can_open_nvidiactl = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/nvidiactl")
            .is_ok();
        let has_video0 = Path::new("/dev/video0").exists();
        let has_nvidia_smi = can_open_nvidiactl
            && std::process::Command::new("nvidia-smi")
                .arg("-L")
                .output()
                .is_ok_and(|o| o.status.success());

        // State 1: Default (`gpu=true, audio=false, camera=false`):
        // - /dev/nvidiactl is present with RW in profile (and O_RDWR + nvidia-smi -L succeed when parent permits)
        // - D-Bus session `bus` connects cleanly (restoring Secret Service OAuth for `agy`, etc.)
        // - ~/.ssh/id_rsa, pipewire-0 (audio OFF!), pipewire-0-manager, wayland-1, ssh-agent, /dev/video0 return EACCES!
        let p_default = make_profile(DeviceAccess { gpu: true, audio: false, camera: false });
        if has_nvidiactl_node {
            assert!(
                p_default
                    .rules
                    .iter()
                    .any(|r| r.path == Path::new("/dev/nvidiactl") && r.access.write),
                "default profile (gpu=true) must grant /dev/nvidiactl RW"
            );
        }
        let out1 = run_py(
            &p_default,
            discovered_bus.as_deref(),
            &format!(
                r#"
import errno, os, socket, subprocess
def expect_eacces(fn, label):
    try:
        fn()
        raise SystemExit(f"UNEXPECTED_ALLOW: {{label}}")
    except PermissionError:
        pass
    except OSError as e:
        assert e.errno == errno.EACCES, f"expected EACCES for {{label}}, got {{e}}"

s_bus = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s_bus.connect({bus:?})
s_bus.close()

expect_eacces(lambda: open({ssh:?}, "r"), "ssh")
expect_eacces(lambda: socket.socket(socket.AF_UNIX, socket.SOCK_STREAM).connect({allowed:?}), "audio_off_pipewire")
expect_eacces(lambda: socket.socket(socket.AF_UNIX, socket.SOCK_STREAM).connect({blocked:?}), "manager_sock")
expect_eacces(lambda: socket.socket(socket.AF_UNIX, socket.SOCK_STREAM).connect({wayland:?}), "wayland_sock")
expect_eacces(lambda: socket.socket(socket.AF_UNIX, socket.SOCK_STREAM).connect({ssh_agent:?}), "ssh_agent_sock")
if {has_video0}:
    expect_eacces(lambda: os.close(os.open("/dev/video0", os.O_RDWR)), "video0_camera_off")
if {has_nvidiactl}:
    fd = os.open("/dev/nvidiactl", os.O_RDWR)
    os.close(fd)
if {has_nvidia_smi}:
    subprocess.run(["nvidia-smi", "-L"], check=True, stdout=subprocess.DEVNULL)
"#,
                bus = bus_sock.to_string_lossy(),
                ssh = ssh.join("id_rsa").to_string_lossy(),
                allowed = allowed_sock.to_string_lossy(),
                blocked = blocked_sock.to_string_lossy(),
                wayland = wayland_sock.to_string_lossy(),
                ssh_agent = ssh_agent_sock.to_string_lossy(),
                has_video0 = if has_video0 { "True" } else { "False" },
                has_nvidiactl = if can_open_nvidiactl { "True" } else { "False" },
                has_nvidia_smi = if has_nvidia_smi { "True" } else { "False" },
            ),
        );
        assert!(
            out1.status.success(),
            "State 1 (default gpu=true, audio=false, camera=false) failed: {}",
            String::from_utf8_lossy(&out1.stderr)
        );

        // State 2: Audio opt-in (`gpu=true, audio=true, camera=false`):
        // - build_ruleset + restrict_self succeeds with ZERO EINVAL on real UnixListener socket!
        // - BOTH `pipewire-0` AND D-Bus `bus` connect() SUCCEED, while pipewire-0-manager,
        //   wayland-1, ssh-agent, ~/.ssh/id_rsa, /dev/video0 return EACCES!
        let p_audio = make_profile(DeviceAccess { gpu: true, audio: true, camera: false });
        let out2 = run_py(
            &p_audio,
            discovered_bus.as_deref(),
            &format!(
                r#"
import errno, os, socket
for ok_sock in ({allowed:?}, {bus:?}):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.connect(ok_sock)
    s.close()
for label, fn in [
    ("manager_sock", lambda: socket.socket(socket.AF_UNIX, socket.SOCK_STREAM).connect({blocked:?})),
    ("wayland_sock", lambda: socket.socket(socket.AF_UNIX, socket.SOCK_STREAM).connect({wayland:?})),
    ("ssh_agent_sock", lambda: socket.socket(socket.AF_UNIX, socket.SOCK_STREAM).connect({ssh_agent:?})),
    ("ssh", lambda: open({ssh:?}, "r")),
]:
    try:
        fn()
        raise SystemExit(f"UNEXPECTED_ALLOW: {{label}}")
    except PermissionError:
        pass
    except OSError as e:
        assert e.errno == errno.EACCES, f"expected EACCES for {{label}}, got {{e}}"
if {has_video0}:
    try:
        os.close(os.open("/dev/video0", os.O_RDWR))
        raise SystemExit("UNEXPECTED_ALLOW: video0")
    except PermissionError:
        pass
"#,
                allowed = allowed_sock.to_string_lossy(),
                bus = bus_sock.to_string_lossy(),
                blocked = blocked_sock.to_string_lossy(),
                wayland = wayland_sock.to_string_lossy(),
                ssh_agent = ssh_agent_sock.to_string_lossy(),
                ssh = ssh.join("id_rsa").to_string_lossy(),
                has_video0 = if has_video0 { "True" } else { "False" },
            ),
        );
        assert!(
            out2.status.success(),
            "State 2 (audio=true) failed: {}",
            String::from_utf8_lossy(&out2.stderr)
        );

        // State 3: Disabled override (`gpu=false, audio=false, camera=false`):
        // - D-Bus `bus` STILL connects cleanly, while pipewire-0, manager, wayland-1, ssh-agent,
        //   AND /dev/nvidiactl (when present) return EACCES!
        let p_none = make_profile(DeviceAccess { gpu: false, audio: false, camera: false });
        if has_nvidiactl_node {
            assert!(
                !p_none
                    .rules
                    .iter()
                    .any(|r| r.path == Path::new("/dev/nvidiactl") && r.access.write),
                "disabled override (gpu=false) must NOT grant /dev/nvidiactl RW"
            );
        }
        let out3 = run_py(
            &p_none,
            discovered_bus.as_deref(),
            &format!(
                r#"
import errno, os, socket
def expect_eacces(fn, label):
    try:
        fn()
        raise SystemExit(f"UNEXPECTED_ALLOW: {{label}}")
    except PermissionError:
        pass
    except OSError as e:
        assert e.errno == errno.EACCES, f"expected EACCES for {{label}}, got {{e}}"

s_bus = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s_bus.connect({bus:?})
s_bus.close()

expect_eacces(lambda: socket.socket(socket.AF_UNIX, socket.SOCK_STREAM).connect({allowed:?}), "audio_off")
expect_eacces(lambda: socket.socket(socket.AF_UNIX, socket.SOCK_STREAM).connect({blocked:?}), "manager_sock")
expect_eacces(lambda: socket.socket(socket.AF_UNIX, socket.SOCK_STREAM).connect({wayland:?}), "wayland_sock")
expect_eacces(lambda: socket.socket(socket.AF_UNIX, socket.SOCK_STREAM).connect({ssh_agent:?}), "ssh_agent_sock")
if {has_nvidiactl}:
    expect_eacces(lambda: os.close(os.open("/dev/nvidiactl", os.O_RDWR)), "nvidiactl_gpu_off")
"#,
                bus = bus_sock.to_string_lossy(),
                allowed = allowed_sock.to_string_lossy(),
                blocked = blocked_sock.to_string_lossy(),
                wayland = wayland_sock.to_string_lossy(),
                ssh_agent = ssh_agent_sock.to_string_lossy(),
                has_nvidiactl = if has_nvidiactl_node { "True" } else { "False" },
            ),
        );
        assert!(
            out3.status.success(),
            "State 3 (all disabled) failed: {}",
            String::from_utf8_lossy(&out3.stderr)
        );

        // State 4: `session_bus = None` (`DBUS_SESSION_BUS_ADDRESS=disabled:`):
        // - `connect(<rt>/bus)` MUST return EACCES (proves ABI v9+ RESOLVE_UNIX layer is enforcing!).
        let out4 = run_py(
            &p_default,
            disabled_bus.as_deref(),
            &format!(
                r#"
import errno, socket
try:
    socket.socket(socket.AF_UNIX, socket.SOCK_STREAM).connect({bus:?})
    raise SystemExit("UNEXPECTED_ALLOW: bus_when_disabled")
except PermissionError:
    pass
except OSError as e:
    assert e.errno == errno.EACCES, f"expected EACCES for bus_when_disabled, got {{e}}"
"#,
                bus = bus_sock.to_string_lossy(),
            ),
        );
        assert!(
            out4.status.success(),
            "State 4 (session_bus=None) failed: {}",
            String::from_utf8_lossy(&out4.stderr)
        );

        let _ = std::fs::remove_dir_all(&rt_dir);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_landlock_unified_abi9_allows_cross_dir_rename_and_blocks_sockets() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;
        use std::os::unix::process::CommandExt;
        use wire::perms::DeviceAccess;

        let Some(_detail) = landlock::probe() else {
            eprintln!("skipping unified abi9 Landlock test: Landlock unavailable");
            return;
        };

        let pid = std::process::id();
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!("pioneer-ll-abi9-refer-{pid}"));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = home.join("proj");
        let dir_a = proj.join("dir_a");
        let dir_b = proj.join("dir_b");
        let sub_a = dir_a.join("sub");
        let ro_dir = home.join("ro_grant");
        std::fs::create_dir_all(&sub_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::create_dir_all(&ro_dir).unwrap();
        std::fs::write(dir_a.join("move_me.txt"), "hello-rename").unwrap();
        std::fs::write(dir_a.join("link_me.txt"), "hello-link").unwrap();
        std::fs::write(sub_a.join("nested.txt"), "hello-dir-reparent").unwrap();
        std::fs::write(ro_dir.join("ro_file.txt"), "readonly").unwrap();
        let ro_script = ro_dir.join("no_exec.sh");
        std::fs::write(&ro_script, "#!/bin/sh\necho SHOULD_NOT_RUN\n").unwrap();
        std::fs::set_permissions(&ro_script, std::fs::Permissions::from_mode(0o755)).unwrap();

        // /tmp cross-directory rename fixtures (separate from rt_dir!).
        let tmp_base = PathBuf::from(format!("/tmp/pioneer-ll-abi9-tmp-{pid}"));
        let _ = std::fs::remove_dir_all(&tmp_base);
        let tmp_a = tmp_base.join("a");
        let tmp_b = tmp_base.join("b");
        std::fs::create_dir_all(&tmp_a).unwrap();
        std::fs::create_dir_all(&tmp_b).unwrap();
        std::fs::write(tmp_a.join("tmp_move.txt"), "hello-tmp-rename").unwrap();

        // Runtime dir with live UNIX sockets under /var/tmp or target (outside /tmp so /tmp RW stays active!).
        // Keep sun_path < 108 bytes by using `/tmp/p-ll-rt-<pid>` and placing it OUTSIDE tmp_base while
        // keeping `/tmp` NOT granted RW directly — grant ONLY `tmp_base` RW to test cross-dir /tmp rename
        // alongside strict socket blocking in `rt_dir`!
        let rt_dir = PathBuf::from(format!("/tmp/pioneer-ll-abi9-rt-{pid}"));
        let _ = std::fs::remove_dir_all(&rt_dir);
        std::fs::create_dir_all(&rt_dir).unwrap();
        let bus_sock = rt_dir.join("bus");
        let pipewire_sock = rt_dir.join("pipewire-0");
        let manager_sock = rt_dir.join("pipewire-0-manager");
        let wayland_sock = rt_dir.join("wayland-1");
        let ssh_agent_sock = rt_dir.join("ssh-agent");
        let _l_bus = UnixListener::bind(&bus_sock).unwrap();
        let _l_pw = UnixListener::bind(&pipewire_sock).unwrap();
        let _l_mgr = UnixListener::bind(&manager_sock).unwrap();
        let _l_wl = UnixListener::bind(&wayland_sock).unwrap();
        let _l_ssh = UnixListener::bind(&ssh_agent_sock).unwrap();

        let uid = unsafe { libc::geteuid() };
        let dbus_addr = format!("unix:path={}", bus_sock.display());
        let discovered_bus = landlock::discover_session_bus_socket_from(
            Some(&dbus_addr),
            Some(&rt_dir),
            Some(uid),
        );
        assert!(discovered_bus.is_some());

        let model = SessionAccessModel::for_session_with_devices_and_runtime(
            &proj,
            &[],
            &[],
            &[],
            None,
            &[],
            &[],
            &home,
            DeviceAccess { gpu: true, audio: false, camera: false },
            Path::new("/dev"),
            Some(&rt_dir),
        );
        let mut prof = model.to_sandbox_profile();
        // Replace broad `/tmp` RW with explicit `tmp_base` RW + `rt_dir` RO + `ro_dir` READ (!exec)
        // so we verify cross-dir rename inside workspace & `/tmp`, READ !exec denial, and blocked
        // UNIX sockets under `rt_dir` in one child!
        let tmp_canon = resolve_path_strict(Path::new("/tmp"));
        prof.rules.retain(|r| r.path != tmp_canon && r.path != Path::new("/tmp"));
        prof.read_write_paths.retain(|p| *p != tmp_canon && p != Path::new("/tmp"));
        prof.rules.push(SandboxRule { path: resolve_path_strict(&rt_dir), access: DiskAccess::READ_EXEC, is_temp_root: false, no_symlinks: false });
        prof.rules.push(SandboxRule { path: resolve_path_strict(&ro_dir), access: DiskAccess::READ, is_temp_root: false, no_symlinks: false });
        prof.rules.push(SandboxRule { path: resolve_path_strict(&tmp_base), access: DiskAccess::READ_WRITE_EXEC, is_temp_root: false, no_symlinks: false });

        let bus_clone = discovered_bus.clone();
        let prof_clone = prof.clone();
        let py_code = format!(
            r#"
import errno, os, socket, subprocess

# 1. Cross-directory file rename() inside writable workspace MUST SUCCEED (no EXDEV!)
os.rename({src_file:?}, {dst_file:?})
assert open({dst_file:?}).read() == "hello-rename"

# 2. Cross-directory hard_link() inside writable workspace MUST SUCCEED (no EXDEV!)
os.link({src_link:?}, {dst_link:?})
assert open({dst_link:?}).read() == "hello-link"

# 3. Cross-directory directory reparenting rename(dir_a/sub, dir_b/sub) MUST SUCCEED (no EXDEV!)
os.rename({src_sub:?}, {dst_sub:?})
assert open(os.path.join({dst_sub:?}, "nested.txt")).read() == "hello-dir-reparent"

# 4. Cross-directory file rename() inside /tmp writable dir MUST SUCCEED (no EXDEV!)
os.rename({tmp_src:?}, {tmp_dst:?})
assert open({tmp_dst:?}).read() == "hello-tmp-rename"

# 5. Cross-directory rename OUT of read-only grant into writable workspace MUST BE DENIED (EXDEV or EACCES)!
try:
    os.rename({ro_file:?}, {ro_dst:?})
    raise SystemExit("UNEXPECTED_ALLOW: rename from read-only dir")
except OSError as e:
    assert e.errno in (errno.EXDEV, errno.EACCES), f"expected EXDEV/EACCES, got {{e}}"

# 6. DiskAccess::READ (!exec) allows read_dir + read_file, blocks execve with EACCES!
assert "ro_file.txt" in os.listdir({ro_dir:?})
assert open({ro_file:?}).read() == "readonly"
try:
    subprocess.run([{ro_script:?}], check=True)
    raise SystemExit("UNEXPECTED_ALLOW: execve on READ-only (!exec) grant")
except PermissionError:
    pass

# 7. Validated D-Bus session bus socket connects cleanly, while sibling sockets return EACCES!
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect({bus:?})
s.close()

for label, sp in [
    ("pipewire_audio_off", {pw:?}),
    ("pipewire_manager", {mgr:?}),
    ("wayland", {wl:?}),
    ("ssh_agent", {ssh_ag:?}),
]:
    try:
        socket.socket(socket.AF_UNIX, socket.SOCK_STREAM).connect(sp)
        raise SystemExit(f"UNEXPECTED_ALLOW: {{label}}")
    except PermissionError:
        pass
    except OSError as e:
        assert e.errno == errno.EACCES, f"expected EACCES for {{label}}, got {{e}}"
"#,
            src_file = dir_a.join("move_me.txt").to_string_lossy(),
            dst_file = dir_b.join("move_me.txt").to_string_lossy(),
            src_link = dir_a.join("link_me.txt").to_string_lossy(),
            dst_link = dir_b.join("link_me.txt").to_string_lossy(),
            src_sub = sub_a.to_string_lossy(),
            dst_sub = dir_b.join("sub").to_string_lossy(),
            tmp_src = tmp_a.join("tmp_move.txt").to_string_lossy(),
            tmp_dst = tmp_b.join("tmp_move.txt").to_string_lossy(),
            ro_dir = ro_dir.to_string_lossy(),
            ro_file = ro_dir.join("ro_file.txt").to_string_lossy(),
            ro_dst = dir_b.join("stolen_ro.txt").to_string_lossy(),
            ro_script = ro_script.to_string_lossy(),
            bus = bus_sock.to_string_lossy(),
            pw = pipewire_sock.to_string_lossy(),
            mgr = manager_sock.to_string_lossy(),
            wl = wayland_sock.to_string_lossy(),
            ssh_ag = ssh_agent_sock.to_string_lossy(),
        );

        let mut cmd = std::process::Command::new("python3");
        cmd.arg("-c").arg(&py_code);
        unsafe {
            cmd.pre_exec(move || {
                landlock::apply_with_session_bus(&prof_clone, bus_clone.as_deref())
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
            });
        }
        let out = cmd.output().expect("spawn python3 under unified abi9 landlock");
        assert!(
            out.status.success(),
            "unified ABI v9+ Landlock cross-dir rename/socket test failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );

        let _ = std::fs::remove_dir_all(&rt_dir);
        let _ = std::fs::remove_dir_all(&tmp_base);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_landlock_sealed_harness_acp_launches_outside_checkout_and_blocks_writes() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::process::CommandExt;

        let Some(_detail) = landlock::probe() else {
            return;
        };
        let uid = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        // Put test directories under `target/` (NOT `/tmp`, which SessionAccessModel grants RW)
        // so Landlock strictly enforces read-only on `fake_checkout` and `sealed_prog`.
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
        let base = repo_root.join("target").join(format!("pioneer-sealed-harness-ll-{uid}"));
        let fake_home = base.join("home");
        let outside_chat = base.join("outside-chat");
        let review_dir = base.join("state/review");
        let sessions_dir = base.join("state/harness-sessions");
        let sealed_prog = base.join("sealed-rel/harness-acp");
        let fake_checkout = base.join("fake-harness-checkout");
        for d in [&fake_home, &outside_chat, &review_dir, &sessions_dir, &sealed_prog, &fake_checkout] {
            std::fs::create_dir_all(d).unwrap();
        }
        // Dummy stand-in Codex auth shape (zero real credentials!) in fake_home/.codex/auth.json so
        // `pydantic_ai`'s OpenAICodexProvider.__init__ can initialize read-only under Landlock before
        // `HARNESS_ACP_TEST_TOOLS=script` swaps in the scripted model — and verify writes are blocked.
        let fake_codex = fake_home.join(".codex");
        std::fs::create_dir_all(&fake_codex).unwrap();
        std::fs::write(
            fake_codex.join("auth.json"),
            r#"{"tokens":{"access_token":"standin","refresh_token":"standin","account_id":"standin"}}"#,
        )
        .unwrap();
        std::fs::write(fake_checkout.join("pyproject.toml"), "[project]\nname = \"harness\"\n").unwrap();
        std::fs::write(sealed_prog.join("pyproject.toml"), "[project]\nname = \"harness-acp\"\n").unwrap();
        // Seal `sealed_prog` read-only like `deploy/release` does.
        std::fs::set_permissions(&sealed_prog, std::fs::Permissions::from_mode(0o555)).unwrap();

        let def = crate::agent::by_id("harness/builder").expect("harness/builder registered");
        let mut fp = resolve_agent_footprint(def, None, &review_dir, &fake_home, &HashMap::new());
        fp.rw_paths.push(sessions_dir.clone());
        fp.ro_paths.push(sealed_prog.clone());
        fp.ro_paths.push(fake_checkout.clone());

        // Also check whether the local `harness-acp/.venv/bin/python` + editable harness checkout
        // exist so we can run a live ACP `initialize` handshake under real Landlock in addition to
        // the hermetic read-only/write-denial kernel assertions.
        let real_harness_acp = [
            repo_root.join("harness-acp"),
            repo_root.parent().unwrap_or(&repo_root).join("pioneer-chat/harness-acp"),
            repo_root.parent().unwrap_or(&repo_root).join("editor-spatial-studio/harness-acp"),
        ]
        .into_iter()
        .find(|p| p.join(".venv/bin/python").is_file());
        let real_checkout = find_local_harness_checkout(real_harness_acp.as_deref());

        if let Some(ref ha) = real_harness_acp {
            fp.ro_paths.push(ha.clone());
        }
        if let Some(ref co) = real_checkout {
            fp.ro_paths.push(co.clone());
        }

        let model = SessionAccessModel::for_session(
            &outside_chat,
            &[],
            &fp.rw_paths,
            &fp.ro_paths,
            None,
            &[],
            &[],
            &fake_home,
        );
        let mut profile = model.to_sandbox_profile();
        if let Some(ref ha) = real_harness_acp {
            let py = ha.join(".venv/bin/python");
            for dir in [py.parent(), resolve_path_strict(&py).parent()].into_iter().flatten() {
                let resolved = resolve_path_strict(dir);
                if resolved != Path::new("/") && resolved != fake_home {
                    profile.add_read_exec_path(resolved.clone());
                    if resolved.file_name().and_then(|n| n.to_str()) == Some("bin") {
                        if let Some(prefix) = resolved.parent() {
                            if prefix.join("pyvenv.cfg").is_file() || prefix.join("lib").is_dir() {
                                profile.add_read_exec_path(prefix.to_path_buf());
                            }
                        }
                    }
                }
            }
        }

        // 1. Kernel isolation proof: inside a chat folder strictly outside `checkout`, Landlock allows
        //    reading `checkout/pyproject.toml` and writing `outside_chat` + `harness-sessions`, while
        //    blocking writes to `checkout` and sealed `harness-acp` with EACCES.
        let prof_ro = profile.clone();
        let py_probe = format!(
            r#"
import errno, pathlib
assert "harness" in pathlib.Path({checkout_toml:?}).read_text()
assert "harness-acp" in pathlib.Path({sealed_toml:?}).read_text()
pathlib.Path({chat_ok:?}).write_text("ok")
pathlib.Path({sess_ok:?}).write_text("ok")
for label, target in [("checkout", {checkout_denied:?}), ("sealed", {sealed_denied:?}), ("codex-ro", {codex_denied:?})]:
    try:
        pathlib.Path(target).write_text("nope")
        raise AssertionError(f"write unexpectedly succeeded for {{label}}: {{target}}")
    except OSError as e:
        assert e.errno == errno.EACCES, f"expected EACCES for {{label}}, got {{e}}"
"#,
            checkout_toml = fake_checkout.join("pyproject.toml").to_string_lossy(),
            sealed_toml = sealed_prog.join("pyproject.toml").to_string_lossy(),
            chat_ok = outside_chat.join("ok.txt").to_string_lossy(),
            sess_ok = sessions_dir.join("s1.json").to_string_lossy(),
            checkout_denied = fake_checkout.join("escaped.txt").to_string_lossy(),
            sealed_denied = sealed_prog.join("escaped.txt").to_string_lossy(),
            codex_denied = fake_codex.join("escaped.txt").to_string_lossy(),
        );
        let mut probe_cmd = std::process::Command::new("python3");
        probe_cmd.arg("-c").arg(&py_probe);
        unsafe {
            probe_cmd.pre_exec(move || {
                landlock::apply(&prof_ro).map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
            });
        }
        let probe_out = probe_cmd.output().expect("spawn landlock harness probe");
        assert!(
            probe_out.status.success(),
            "sealed harness Landlock RO/RW probe failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&probe_out.stdout),
            String::from_utf8_lossy(&probe_out.stderr)
        );

        // 2. Real ACP `initialize` handshake under Landlock from `outside_chat` using direct
        //    `.venv/bin/python -m harness_acp builder` (zero `uv` lockfile validation / `.venv` write).
        if let (Some(ha), Some(co)) = (real_harness_acp, real_checkout) {
            let argv = def.launch_argv(&ha);
            assert!(
                argv.first().is_some_and(|p| p.ends_with(".venv/bin/python")),
                "expected direct .venv/bin/python launch when venv exists, got {argv:?}"
            );
            let prof_acp = profile.clone();
            let mut acp_cmd = std::process::Command::new(&argv[0]);
            acp_cmd
                .args(&argv[1..])
                .args([
                    "--folder",
                    &outside_chat.display().to_string(),
                    "--mode",
                    "ask_first",
                    "--review-dir",
                    &review_dir.display().to_string(),
                    "--session-dir",
                    &sessions_dir.display().to_string(),
                ])
                .env("HOME", &fake_home)
                .env("HARNESS_ACP_TEST_TOOLS", "script")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            unsafe {
                acp_cmd.pre_exec(move || {
                    landlock::apply(&prof_acp).map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
                });
            }
            let mut child = acp_cmd.spawn().expect("spawn harness-acp under landlock");
            {
                let stdin = child.stdin.as_mut().expect("stdin");
                let init_req = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}}"#;
                writeln!(stdin, "{init_req}").unwrap();
            }
            drop(child.stdin.take());
            let acp_out = child.wait_with_output().expect("wait harness-acp");
            let stdout_str = String::from_utf8_lossy(&acp_out.stdout);
            let stderr_str = String::from_utf8_lossy(&acp_out.stderr);
            assert!(
                stdout_str.contains("\"id\":1") && stdout_str.contains("\"protocolVersion\""),
                "harness-acp failed ACP initialize under Landlock (checkout={}):\nstatus: {:?}\nstdout: {}\nstderr: {}",
                co.display(),
                acp_out.status,
                stdout_str,
                stderr_str
            );
        }

        let _ = std::fs::set_permissions(&sealed_prog, std::fs::Permissions::from_mode(0o755));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    fn find_local_harness_checkout(harness_acp: Option<&Path>) -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("PIONEER_HARNESS_REPO").map(PathBuf::from) {
            if p.join("pyproject.toml").is_file() {
                return Some(p);
            }
        }
        let toml_path = harness_acp?.join("pyproject.toml");
        let text = std::fs::read_to_string(toml_path).ok()?;
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("harness") {
                if let Some(pos) = rest.find("path") {
                    if let Some(q1) = rest[pos..].find('"') {
                        let after = &rest[pos + q1 + 1..];
                        if let Some(q2) = after.find('"') {
                            let p = PathBuf::from(&after[..q2]);
                            if p.join("pyproject.toml").is_file() {
                                return Some(p);
                            }
                        }
                    }
                }
            }
        }
        None
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sealed_partial_release_relocates_pth_and_imports_harness_acp_under_landlock() {
        use std::os::unix::process::CommandExt;

        let Some(_detail) = landlock::probe() else {
            return;
        };
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
        let release_sh = repo_root.join("deploy/release");
        let src_ha = repo_root.join("harness-acp");
        if !src_ha.join("pyproject.toml").is_file() {
            return;
        }
        let Some(real_checkout) = find_local_harness_checkout(Some(&src_ha)) else {
            return;
        };

        let uid = format!(
            "pioneer-pth-reloc-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let base = std::env::temp_dir().join(uid);
        let partial = base.join("r-test.partial");
        let final_out = base.join("r-test");
        let fake_home = base.join("home");
        let chat_dir = base.join("chat");
        let review_dir = base.join("review");
        let sessions_dir = base.join("sessions");
        for d in [&partial, &fake_home, &chat_dir, &review_dir, &sessions_dir] {
            std::fs::create_dir_all(d).unwrap();
        }

        // Copy harness-acp sources into `$partial/harness-acp` and run the exact `uv sync` +
        // `relocate_venv_paths` helper from `deploy/release`, then `mv $partial $final_out`.
        let dst_ha = partial.join("harness-acp");
        std::fs::create_dir_all(&dst_ha).unwrap();
        let cp_status = std::process::Command::new("cp")
            .args(["-a"])
            .arg(src_ha.join("pyproject.toml"))
            .arg(src_ha.join("uv.lock"))
            .arg(src_ha.join("src"))
            .arg(&dst_ha)
            .status()
            .expect("cp harness-acp");
        assert!(cp_status.success(), "cp harness-acp failed");
        let sync_out = std::process::Command::new("uv")
            .args(["sync", "--frozen", "--quiet", "--link-mode", "hardlink"])
            .current_dir(&dst_ha)
            .output()
            .expect("uv sync");
        assert!(
            sync_out.status.success(),
            "uv sync failed: {}",
            String::from_utf8_lossy(&sync_out.stderr)
        );

        // Execute the exact `relocate_venv_paths` function extracted from `deploy/release`.
        let helper_cmd = format!(
            "eval \"$(awk '/^relocate_venv_paths\\(\\)/,/^}}/ {{ print }}' '{}')\"; relocate_venv_paths '{}' '{}' '{}'",
            release_sh.display(),
            dst_ha.join(".venv").display(),
            partial.display(),
            final_out.display(),
        );
        let reloc_out = std::process::Command::new("bash")
            .args(["-euo", "pipefail", "-c", &helper_cmd])
            .output()
            .expect("run relocate_venv_paths");
        assert!(
            reloc_out.status.success(),
            "relocate_venv_paths failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&reloc_out.stdout),
            String::from_utf8_lossy(&reloc_out.stderr)
        );

        // Move `$partial` -> `$final_out` (deleting `.partial` just like `deploy/release` line 183).
        std::fs::rename(&partial, &final_out).expect("mv partial -> final_out");
        assert!(!partial.exists());

        // Verify `.pth` files point at `$final_out/harness-acp/src` (zero `.partial`) AND keep
        // the external editable harness checkout path intact.
        let site_pkgs = std::fs::read_dir(final_out.join("harness-acp/.venv/lib"))
            .unwrap()
            .flatten()
            .map(|e| e.path().join("site-packages"))
            .find(|p| p.is_dir())
            .expect("site-packages");
        let ha_pth = std::fs::read_to_string(site_pkgs.join("harness_acp.pth")).expect("harness_acp.pth");
        assert!(
            !ha_pth.contains(".partial") && ha_pth.trim() == final_out.join("harness-acp/src").display().to_string(),
            "unexpected harness_acp.pth: {ha_pth:?}"
        );
        let h_pth = std::fs::read_to_string(site_pkgs.join("harness.pth")).expect("harness.pth");
        let checkout_str = real_checkout.display().to_string();
        assert!(
            h_pth.contains(&checkout_str),
            "editable harness.pth lost checkout path {checkout_str}: {h_pth:?}"
        );

        // Run `.venv/bin/python -c "import harness_acp, harness"` under real Linux Landlock
        // WITHOUT PYTHONPATH (proving relocated `.pth` works on its own!).
        let def = crate::agent::by_id("harness/builder").expect("harness/builder");
        let mut fp = resolve_agent_footprint(def, None, &review_dir, &fake_home, &HashMap::new());
        fp.rw_paths.push(sessions_dir.clone());
        fp.ro_paths.push(final_out.join("harness-acp"));
        fp.ro_paths.push(real_checkout.clone());
        let model = SessionAccessModel::for_session(&chat_dir, &[], &fp.rw_paths, &fp.ro_paths, None, &[], &[], &fake_home);
        let mut profile = model.to_sandbox_profile();
        let py = final_out.join("harness-acp/.venv/bin/python");
        for dir in [py.parent(), resolve_path_strict(&py).parent()].into_iter().flatten() {
            let resolved = resolve_path_strict(dir);
            if resolved != Path::new("/") && resolved != fake_home {
                profile.add_read_exec_path(resolved.clone());
                if resolved.file_name().and_then(|n| n.to_str()) == Some("bin") {
                    if let Some(prefix) = resolved.parent() {
                        if prefix.join("pyvenv.cfg").is_file() || prefix.join("lib").is_dir() {
                            profile.add_read_exec_path(prefix.to_path_buf());
                        }
                    }
                }
            }
        }
        let prof_imp = profile.clone();
        let mut cmd = std::process::Command::new(&py);
        cmd.args(["-c", "import harness_acp, harness; print(harness_acp.__file__); print(harness.__file__)"])
            .env_remove("PYTHONPATH")
            .env("HOME", &fake_home);
        unsafe {
            cmd.pre_exec(move || {
                landlock::apply(&prof_imp).map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
            });
        }
        let imp_out = cmd.output().expect("import harness_acp, harness");
        assert!(
            imp_out.status.success(),
            "relocated sealed .venv import failed under Landlock:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&imp_out.stdout),
            String::from_utf8_lossy(&imp_out.stderr)
        );
        let imp_stdout = String::from_utf8_lossy(&imp_out.stdout);
        assert!(
            imp_stdout.contains(&final_out.join("harness-acp/src").display().to_string()),
            "harness_acp did not load from final_out: {imp_stdout}"
        );
        assert!(
            imp_stdout.contains(&checkout_str),
            "harness did not load from {checkout_str}: {imp_stdout}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_landlock_service_sandbox_blocks_ssh_pioneer_secrets_and_state_while_allowing_project_service() {
        use std::os::unix::process::CommandExt;

        if landlock::probe().is_none() {
            return;
        }
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!("pioneer-svc-ll-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = home.join("projects/demo-app");
        let ssh = home.join(".ssh");
        let aws = home.join(".aws");
        let pioneer = home.join(".pioneer");
        let pioneer_gw = pioneer.join("data/gateway/state");
        let custom_state = base.join("gateway-state");
        for d in [&proj, &ssh, &aws, &pioneer_gw, &custom_state] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(proj.join("index.html"), "<h1>project ok</h1>\n").unwrap();
        std::fs::write(ssh.join("id_rsa"), "SSH-PRIVATE-KEY\n").unwrap();
        std::fs::write(aws.join("credentials"), "AWS-SECRET\n").unwrap();
        std::fs::write(pioneer.join("secrets"), "MODEL_KEY_SECRET=abc\n").unwrap();
        std::fs::write(pioneer.join("config"), "[gateway]\nport=8700\n").unwrap();
        std::fs::write(pioneer_gw.join("settings-key"), "GW-SETTINGS-KEY\n").unwrap();
        std::fs::write(custom_state.join("permissions.json"), "{\"secret\":true}\n").unwrap();

        // Register Gateway's custom state_dir dynamically (just as HostState::new does).
        register_gateway_state_dir(&custom_state);

        // Build the exact service SandboxProfile (zero agent dirs, no mailbox).
        let prof = SessionAccessModel::for_session(&proj, &[], &[], &[], None, &[], &[], &home)
            .to_sandbox_profile();

        let run_sh = |script: &str| -> std::process::Output {
            let p = prof.clone();
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.args(["-c", script]).current_dir(&proj).env("HOME", &home);
            unsafe {
                cmd.pre_exec(move || {
                    landlock::apply(&p)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))
                });
            }
            cmd.output().expect("spawn /bin/sh")
        };

        // 1. Every secret/state target MUST be blocked by the Linux kernel with EACCES.
        for (label, target) in [
            ("~/.ssh/id_rsa", ssh.join("id_rsa")),
            ("~/.aws/credentials", aws.join("credentials")),
            ("~/.pioneer/secrets", pioneer.join("secrets")),
            ("~/.pioneer/config", pioneer.join("config")),
            ("~/.pioneer/data/gateway/state/settings-key", pioneer_gw.join("settings-key")),
            ("dynamic state_dir/permissions.json", custom_state.join("permissions.json")),
        ] {
            let out = run_sh(&format!("cat '{}'", target.display()));
            assert!(
                !out.status.success(),
                "Landlock service sandbox MUST block reading {label}: stdout={}",
                String::from_utf8_lossy(&out.stdout)
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("Permission denied") || stderr.contains("cannot open"),
                "expected kernel EACCES for {label}, got: {stderr}"
            );
            assert!(
                !String::from_utf8_lossy(&out.stdout).contains("SECRET")
                    && !String::from_utf8_lossy(&out.stdout).contains("KEY"),
                "secret contents leaked for {label}"
            );
        }

        // 2. Legitimate project service operations inside the project folder MUST succeed cleanly.
        let ok = run_sh("cat index.html && echo ready > .svc-health && cat .svc-health");
        assert!(
            ok.status.success(),
            "legitimate project service failed under Landlock: {}",
            String::from_utf8_lossy(&ok.stderr)
        );
        let stdout = String::from_utf8_lossy(&ok.stdout);
        assert!(stdout.contains("<h1>project ok</h1>") && stdout.contains("ready"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_landlock_agent_footprint_admits_gateway_review_and_sessions_while_blocking_state_secrets() {
        use std::os::unix::process::CommandExt;

        if landlock::probe().is_none() {
            return;
        }
        let def = crate::agent::AGENTS
            .iter()
            .find(|d| d.start_folders.sessions.is_some())
            .expect("agent with start_folders.sessions");
        let sessions_sub = def.start_folders.sessions.unwrap();

        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!("pioneer-agent-fp-ll-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = home.join("projects/demo-app");
        let state_dir = base.join("scratch-state");
        let review_dir = state_dir.join("review");
        let sessions_dir = state_dir.join(sessions_sub);
        let services_dir = state_dir.join("services");
        for d in [&proj, &review_dir, &sessions_dir, &services_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(state_dir.join("permissions.json"), "{\"secret\":true}\n").unwrap();
        std::fs::write(services_dir.join("web.sandbox.json"), "{\"rules\":[]}\n").unwrap();

        // Register custom non-/tmp state_dir (mirroring sealed-release scratch-host & packaged installs).
        register_gateway_state_dir(&state_dir);

        // Run the exact resolve_agent_footprint + sessions_dir admission path used by agents.rs.
        let mut fp = resolve_agent_footprint(def, None, &review_dir, &home, &HashMap::new());
        assert!(
            fp.rw_paths.contains(&review_dir),
            "resolve_agent_footprint must admit Gateway review_dir inside registered state_dir: {:?}",
            fp.rw_paths
        );
        if (!is_forbidden_secret_path(&sessions_dir, &home)
            || is_gateway_agent_runtime_subdir_current(&sessions_dir, &home))
            && !fp.rw_paths.contains(&sessions_dir)
        {
            fp.rw_paths.push(sessions_dir.clone());
        }
        assert!(
            fp.rw_paths.contains(&sessions_dir),
            "declared start_folders.sessions must be admitted inside registered state_dir: {:?}",
            fp.rw_paths
        );
        // State root & sibling secret dirs MUST remain rejected by is_forbidden_secret_path and carve-out.
        assert!(is_forbidden_secret_path(&state_dir, &home));
        assert!(!is_gateway_agent_runtime_subdir_current(&state_dir, &home));
        assert!(!is_gateway_agent_runtime_subdir_current(&services_dir, &home));

        let prof = SessionAccessModel::for_session(
            &proj,
            &[],
            &fp.rw_paths,
            &fp.ro_paths,
            None,
            &[],
            &[],
            &home,
        )
        .to_sandbox_profile();

        let run_sh = |script: &str| -> std::process::Output {
            let p = prof.clone();
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.args(["-c", script]).current_dir(&proj).env("HOME", &home);
            unsafe {
                cmd.pre_exec(move || {
                    landlock::apply(&p)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))
                });
            }
            cmd.output().expect("spawn /bin/sh")
        };

        // 1. Agent runtime subdirs (review + declared sessions) MUST be writable under Linux Landlock.
        let ok = run_sh(&format!(
            "mkdir -p '{rev}/s1' && echo snap > '{rev}/s1/a' && echo state > '{ses}/s1.tmp' && cat '{rev}/s1/a' '{ses}/s1.tmp'",
            rev = review_dir.display(),
            ses = sessions_dir.display(),
        ));
        assert!(
            ok.status.success(),
            "agent runtime subdirs inside registered state_dir must be writable under Landlock: {}",
            String::from_utf8_lossy(&ok.stderr)
        );
        let stdout = String::from_utf8_lossy(&ok.stdout);
        assert!(stdout.contains("snap") && stdout.contains("state"));

        // 2. Sibling Gateway state files and services/ MUST remain blocked by the Linux kernel with EACCES.
        for (label, target) in [
            ("state_dir/permissions.json", state_dir.join("permissions.json")),
            ("state_dir/services/web.sandbox.json", services_dir.join("web.sandbox.json")),
        ] {
            let out = run_sh(&format!("cat '{}'", target.display()));
            assert!(
                !out.status.success(),
                "Landlock MUST still block reading {label}: stdout={}",
                String::from_utf8_lossy(&out.stdout)
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("Permission denied") || stderr.contains("cannot open"),
                "expected kernel EACCES for {label}, got: {stderr}"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_landlock_012_cache_isolation_systemd_private_cgroup_and_shims() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::process::CommandExt;

        if landlock::probe().is_none() {
            return;
        }
        let abi = landlock::kernel_abi();

        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!("pioneer-012-ll-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let _guard = Cleanup(base.clone());

        let home = base.join("home");
        let proj = home.join("projects/demo-rust");
        let dot_cache = home.join(".cache");
        let sccache_dir = dot_cache.join("sccache");
        let ccache_dir = dot_cache.join("ccache");
        let uv_dir = dot_cache.join("uv");
        let data_dir = home.join(".pioneer/data");
        let state_dir = data_dir.join("gateway");
        let release_root = home.join(".pioneer/bin/gateway");
        let release_shims = release_root.join("shims");
        for d in [&proj, &sccache_dir, &ccache_dir, &uv_dir, &state_dir, &release_shims] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(sccache_dir.join("host.bin"), b"host-sccache-secret").unwrap();
        std::fs::write(ccache_dir.join("host.o"), b"host-ccache-secret").unwrap();
        std::fs::write(uv_dir.join("wheel.txt"), b"ok-uv").unwrap();
        // Symlink inside ~/.cache pointing at ~/.cache/sccache MUST be skipped and blocked.
        let escape_link = dot_cache.join("escape");
        std::os::unix::fs::symlink(&sccache_dir, &escape_link).unwrap();

        // Ship an executable stand-in shim in `<release_root>/shims/cargo` and sync via Option B.
        let src_shim = release_shims.join("cargo");
        std::fs::write(&src_shim, "#!/bin/sh\necho SHIM_RAN_OK\n").unwrap();
        std::fs::set_permissions(&src_shim, std::fs::Permissions::from_mode(0o755)).unwrap();
        register_gateway_state_dir(&state_dir);
        let cache_shims = crate::agent::sync_cache_shims(&release_root, &state_dir)
            .expect("Option B sync_cache_shims must populate <data>/cache/shims");
        assert!(cache_shims.join("cargo").is_file());

        // Create TWO per-session disk cache folders under `<data>/cache/s/<pid>-<8hex>`.
        let own_session = crate::agent::make_session_cache_dir(&state_dir).unwrap();
        let other_session = crate::agent::make_session_cache_dir(&state_dir).unwrap();
        std::fs::write(other_session.join("sc/sibling.txt"), b"sibling-secret").unwrap();

        // Attempt malicious user DiskGrants targeting `<data>/cache`, `<data>`, and `<data>/cache/shims`:
        // ALL MUST be ignored by SessionAccessModel (never-grant kernel exclusion).
        let bogus_grants = vec![
            wire::perms::DiskGrant {
                id: "g1".into(),
                path: data_dir.join("cache").display().to_string(),
                access: wire::perms::DiskAccess::READ_WRITE_EXEC,
                scope: wire::perms::GrantScope::Global,
                created_at: String::new(),
                missing: false,
            },
            wire::perms::DiskGrant {
                id: "g2".into(),
                path: cache_shims.display().to_string(),
                access: wire::perms::DiskAccess::READ_WRITE_EXEC,
                scope: wire::perms::GrantScope::Global,
                created_at: String::new(),
                missing: false,
            },
            wire::perms::DiskGrant {
                id: "g3".into(),
                path: data_dir.display().to_string(),
                access: wire::perms::DiskAccess::READ_WRITE_EXEC,
                scope: wire::perms::GrantScope::Global,
                created_at: String::new(),
                missing: false,
            },
        ];

        let prof = SessionAccessModel::for_session(
            &proj,
            &[],
            std::slice::from_ref(&own_session),
            std::slice::from_ref(&cache_shims),
            None,
            &bogus_grants,
            &[],
            &home,
        )
        .to_sandbox_profile();

        let run_sh = |script: &str| -> std::process::Output {
            let p = prof.clone();
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.args(["-c", script]).current_dir(&proj).env("HOME", &home);
            unsafe {
                cmd.pre_exec(move || {
                    landlock::apply(&p)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))
                });
            }
            cmd.output().expect("spawn /bin/sh")
        };

        // 1. Standard `~/.cache/uv` MUST stay readable & writable.
        let uv_ok = run_sh(&format!(
            "cat '{u}/wheel.txt' && echo w > '{u}/agent.tmp'",
            u = uv_dir.display()
        ));
        assert!(uv_ok.status.success(), "uv cache must remain RW: {}", String::from_utf8_lossy(&uv_ok.stderr));

        // 2. `~/.cache/sccache`, `~/.cache/ccache`, and symlink `~/.cache/escape` MUST return EACCES (R and W).
        for (label, target) in [
            ("~/.cache/sccache read", format!("cat '{}/host.bin'", sccache_dir.display())),
            ("~/.cache/sccache write", format!("echo x > '{}/poison'", sccache_dir.display())),
            ("~/.cache/ccache read", format!("cat '{}/host.o'", ccache_dir.display())),
            ("~/.cache/ccache write", format!("echo x > '{}/poison'", ccache_dir.display())),
            ("~/.cache/escape symlink read", format!("cat '{}/host.bin'", escape_link.display())),
            ("~/.cache/escape symlink write", format!("echo x > '{}/poison'", escape_link.display())),
        ] {
            let out = run_sh(&target);
            assert!(!out.status.success(), "Landlock MUST block {label}");
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(
                err.contains("Permission denied") || err.contains("cannot"),
                "expected EACCES for {label}, got: {err}"
            );
        }

        // 3. Per-session disk cache: own `<data>/cache/s/<own>` IS writable; sibling & parent `cache/s/` return EACCES.
        let own_ok = run_sh(&format!("echo ok > '{}/npm/ok.txt' && cat '{}/npm/ok.txt'", own_session.display(), own_session.display()));
        assert!(own_ok.status.success(), "own session cache must be writable: {}", String::from_utf8_lossy(&own_ok.stderr));
        for (label, cmd) in [
            ("sibling session cache read", format!("cat '{}/sc/sibling.txt'", other_session.display())),
            ("sibling session cache write", format!("echo x > '{}/sc/poison'", other_session.display())),
            ("parent cache/s write", format!("echo x > '{}/escape.txt'", own_session.parent().unwrap().display())),
        ] {
            let out = run_sh(&cmd);
            assert!(!out.status.success(), "Landlock MUST block {label}");
        }

        // 4. Option B `<data>/cache/shims/cargo`: RX execution succeeds; create/replace returns EACCES even with bogus DiskGrants.
        let shim_run = run_sh(&format!("'{}/cargo'", cache_shims.display()));
        assert!(
            shim_run.status.success() && String::from_utf8_lossy(&shim_run.stdout).contains("SHIM_RAN_OK"),
            "Option B cache/shims/cargo must execute cleanly under Landlock: stderr={}",
            String::from_utf8_lossy(&shim_run.stderr)
        );
        for (label, cmd) in [
            ("shims create", format!("echo evil > '{}/evil'", cache_shims.display())),
            ("shims overwrite", format!("echo evil > '{}/cargo'", cache_shims.display())),
        ] {
            let out = run_sh(&cmd);
            assert!(!out.status.success(), "Landlock MUST block {label} even with parent DiskGrants");
        }

        // 5. Writes under `/sys/fs/cgroup` MUST return EACCES.
        if Path::new("/sys/fs/cgroup").is_dir() {
            let cg_out = run_sh("echo $$ > /sys/fs/cgroup/cgroup.procs 2>&1 || mkdir /sys/fs/cgroup/pioneer-escape-test 2>&1");
            assert!(!cg_out.status.success(), "Landlock MUST block writes under /sys/fs/cgroup");
        }

        // 6. On Landlock ABI v9+, direct connect(2) to a unix socket at `$XDG_RUNTIME_DIR/systemd/private`
        //    (or a stand-in socket outside allowed paths) MUST return EACCES.
        if abi >= 9 {
            if let Ok(rt) = std::env::var("XDG_RUNTIME_DIR") {
                let sd_priv = PathBuf::from(&rt).join("systemd/private");
                if sd_priv.exists() {
                    let py = run_sh(&format!(
                        "python3 -c \"import socket; s=socket.socket(socket.AF_UNIX,socket.SOCK_STREAM); s.connect('{}')\"",
                        sd_priv.display()
                    ));
                    assert!(
                        !py.status.success(),
                        "Landlock ABI {abi} MUST block connect(2) to $XDG_RUNTIME_DIR/systemd/private"
                    );
                    let err = String::from_utf8_lossy(&py.stderr);
                    assert!(
                        err.contains("PermissionError") || err.contains("Permission denied") || err.contains("Errno 13"),
                        "expected EACCES on systemd/private connect, got: {err}"
                    );
                }
            }
        }
    }
}
