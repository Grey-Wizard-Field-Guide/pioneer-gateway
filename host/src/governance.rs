//! Gateway-managed Linux agent resource governance.
//!
//! Places spawned ACP agents inside a dash-free top-level sibling systemd user slice
//! (`pioneeragents*.slice`) with `CPUWeight=20`, bounded `MemoryHigh`/`MemoryMax`/`MemorySwapMax`,
//! per-agent `pioneer-agent-<16hex>.scope` units (`KillSignal=SIGCONT`, `TimeoutStopSec=20`,
//! optional `BindsTo=<nearest .service ancestor>`, zero `After=`), and `ionice -c 2 -n 7`.
//!
//! Limits are strictly fairness and desktop-stability controls, never a security boundary.
//! When systemd user scopes are unavailable (containers, WSL, non-systemd sessions), Gateway
//! fails open into `Basic mode` without ever breaking agent startup.

use std::collections::HashMap;
use std::io::Read;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use wire::{GovernanceAbout, GovernanceSettings};

/// Default slice CPUWeight competing against `app.slice` (default 100).
pub const DEFAULT_SLICE_CPU_WEIGHT: u32 = 20;
/// Timeout for the faithful startup systemd probe and live `set-property` calls.
const SYSTEMD_CMD_TIMEOUT: Duration = Duration::from_secs(3);
/// Timeout for non-blocking loopback probe of a local host `sccache` server (`127.0.0.1:4226`).
const HOST_SCCACHE_PROBE_TIMEOUT: Duration = Duration::from_millis(25);
/// Fixed journal-safe description for every agent scope (never contains chat titles or paths).
pub const AGENT_SCOPE_DESCRIPTION: &str = "Pioneer agent worker";

/// Optional validated environment overrides for CI / stress testing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvOverrides {
    pub cpu_weight: Option<u32>,
    pub mem_high_pct: Option<u32>,
    pub mem_max_pct: Option<u32>,
    pub swap_gb: Option<u32>,
}

impl EnvOverrides {
    pub fn from_env() -> Self {
        Self {
            cpu_weight: parse_u32_env("PIONEER_AGENT_SLICE_CPU_WEIGHT", 1, 10_000),
            mem_high_pct: parse_pct_env("PIONEER_AGENT_SLICE_MEM_HIGH", 20, 90),
            mem_max_pct: parse_pct_env("PIONEER_AGENT_SLICE_MEM_MAX", 30, 95),
            swap_gb: parse_gb_env("PIONEER_AGENT_SLICE_SWAP_MAX", 1, 32),
        }
    }
}

fn parse_u32_env(name: &str, lo: u32, hi: u32) -> Option<u32> {
    let raw = std::env::var(name).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<u32>().ok().map(|v| v.clamp(lo, hi))
}

fn parse_pct_env(name: &str, lo: u32, hi: u32) -> Option<u32> {
    let raw = std::env::var(name).ok()?;
    let trimmed = raw.trim().trim_end_matches('%');
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<u32>().ok().map(|v| v.clamp(lo, hi))
}

fn parse_gb_env(name: &str, lo: u32, hi: u32) -> Option<u32> {
    let raw = std::env::var(name).ok()?;
    let trimmed = raw.trim().trim_end_matches(['G', 'g']);
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<u32>().ok().map(|v| v.clamp(lo, hi))
}

/// Server-clamped effective limits computed from `GovernanceSettings` + logical core count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveLimits {
    pub cpu_weight: u32,
    pub slice_mem_high_pct: u32,
    pub slice_mem_max_pct: u32,
    pub slice_swap_gb: u32,
    /// Per-agent hard RAM cap (10% below slice hard cap so kernel OOM targets a runaway agent first).
    pub agent_mem_max_pct: u32,
    /// Per-agent soft RAM cap (tracks below `agent_mem_max_pct`).
    pub agent_mem_high_pct: u32,
    pub build_slots: u32,
    pub jobs_per_build: u32,
    pub max_jobs_allowed: u32,
    pub total_jobs_budget: u32,
    pub preset_jobs_cap: u32,
    pub explicit_jobs_override: Option<u32>,
}

impl EffectiveLimits {
    /// Dynamic per-agent fallback `CARGO_BUILD_JOBS` when the build-queue shim is absent or Gateway
    /// is temporarily unreachable, scaled across live running ACP agent processes (`active_agents`).
    pub fn fallback_jobs_for_active_agents(&self, active_agents: usize) -> usize {
        if let Some(explicit) = self.explicit_jobs_override {
            return (explicit as usize).clamp(1, self.max_jobs_allowed as usize);
        }
        let denom = active_agents.max(1);
        let scaled = (self.total_jobs_budget as usize) / denom;
        scaled
            .clamp(1, self.preset_jobs_cap as usize)
            .min(self.max_jobs_allowed as usize)
            .max(1)
    }
}

/// Detect machine total RAM in GiB from `/proc/meminfo` (falls back cleanly to `32` GiB).
pub fn detect_total_ram_gb() -> u32 {
    #[cfg(target_os = "linux")]
    if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                if let Some(kb) = rest
                    .split_whitespace()
                    .next()
                    .and_then(|tok| tok.parse::<u64>().ok())
                {
                    let gib = ((kb + (512 * 1024)) / (1024 * 1024)).max(1) as u32;
                    return gib;
                }
            }
        }
    }
    32
}

/// RAM-scaled default build slots for the `balanced` preset:
/// `< 24 GB -> 1`, `24..56 GB -> 2`, `>= 56 GB (64 GB physical machines reporting ~62 GiB) -> 3`.
pub fn ram_scaled_balanced_slots(total_ram_gb: u32) -> u32 {
    if total_ram_gb < 24 {
        1
    } else if total_ram_gb < 56 {
        2
    } else {
        3
    }
}

/// Resolve server-clamped resource limits from Settings + machine core count + optional CI env overrides.
pub fn resolve_limits(
    settings: &GovernanceSettings,
    cores: usize,
    overrides: &EnvOverrides,
) -> EffectiveLimits {
    resolve_limits_with_ram(settings, cores, 32, overrides)
}

/// Resolve server-clamped resource limits using both CPU core count and machine RAM GiB.
pub fn resolve_limits_with_ram(
    settings: &GovernanceSettings,
    cores: usize,
    total_ram_gb: u32,
    overrides: &EnvOverrides,
) -> EffectiveLimits {
    let cores = cores.max(1);
    let max_jobs_allowed = cores.saturating_sub(2).max(1).min(16) as u32;

    let balanced_slots = ram_scaled_balanced_slots(total_ram_gb);
    let fast_slots = if total_ram_gb < 24 {
        2
    } else if total_ram_gb < 56 {
        3
    } else {
        4
    };
    let quiet_jobs = (cores / 6).clamp(1, 4) as u32;
    let balanced_jobs = (cores / 4).clamp(2, 6) as u32;
    let fast_jobs = (cores / 3).clamp(2, 8) as u32;
    let (base_hard, base_swap, base_slots, base_jobs, total_budget) =
        match settings.preset.as_str() {
            "quiet" => (65u32, 2u32, 1u32, quiet_jobs, (cores / 3).clamp(2, 6) as u32),
            "fast" => (85u32, 8u32, fast_slots, fast_jobs, ((cores * 2) / 3).clamp(2, 16) as u32),
            _ => (80u32, 4u32, balanced_slots, balanced_jobs, (cores / 2).clamp(2, 12) as u32),
        };

    let mut slice_mem_max_pct = settings
        .ram_hard_pct
        .unwrap_or(base_hard)
        .clamp(50, 85);
    if let Some(ov) = overrides.mem_max_pct {
        slice_mem_max_pct = ov;
    }

    // Soft cap stays 20% below hard cap for 50..=80% (45%/65%, 60%/80%) and 10% below for 81..=85% (75%/85%).
    let soft_delta = if slice_mem_max_pct > 80 { 10 } else { 20 };
    let mut slice_mem_high_pct = slice_mem_max_pct.saturating_sub(soft_delta).clamp(20, slice_mem_max_pct.saturating_sub(5));
    if let Some(ov) = overrides.mem_high_pct {
        slice_mem_high_pct = ov.min(slice_mem_max_pct.saturating_sub(5).max(20));
    }

    let mut slice_swap_gb = settings.swap_gb.unwrap_or(base_swap).clamp(2, 8);
    if let Some(ov) = overrides.swap_gb {
        slice_swap_gb = ov;
    }

    let cpu_weight = overrides.cpu_weight.unwrap_or(DEFAULT_SLICE_CPU_WEIGHT);
    let agent_mem_max_pct = slice_mem_max_pct.saturating_sub(10).clamp(35, 80);
    let agent_mem_high_pct = slice_mem_high_pct
        .saturating_sub(10)
        .clamp(25, agent_mem_max_pct.saturating_sub(10).max(25));

    let build_slots = settings.build_slots.unwrap_or(base_slots).clamp(1, 4);
    let explicit_jobs_override = settings
        .jobs_per_build
        .map(|j| j.clamp(1, max_jobs_allowed));
    let jobs_per_build = explicit_jobs_override
        .unwrap_or(base_jobs)
        .clamp(1, max_jobs_allowed);

    EffectiveLimits {
        cpu_weight,
        slice_mem_high_pct,
        slice_mem_max_pct,
        slice_swap_gb,
        agent_mem_max_pct,
        agent_mem_high_pct,
        build_slots,
        jobs_per_build,
        max_jobs_allowed,
        total_jobs_budget: total_budget,
        preset_jobs_cap: base_jobs,
        explicit_jobs_override,
    }
}

/// Compute the dash-free top-level sibling slice name for this Gateway instance.
///
/// systemd treats dashes (`-`) as slice hierarchy separators, so every slice name is strictly
/// lowercase ASCII alphanumerics + `.slice` (competing directly alongside `app.slice`).
pub fn slice_name_for(instance: Option<&str>, port: u16) -> String {
    let Some(raw) = instance.map(str::trim).filter(|s| !s.is_empty()) else {
        return "pioneeragents.slice".to_owned();
    };
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .take(32)
        .collect();
    if clean.is_empty() {
        format!("pioneeragents{port}.slice")
    } else {
        format!("pioneeragents{clean}.slice")
    }
}

/// Validate a systemd `.service` unit name (`^[A-Za-z0-9_.@-]+\.service$`).
pub fn is_valid_service_unit(unit: &str) -> bool {
    let Some(stem) = unit.strip_suffix(".service") else {
        return false;
    };
    !stem.is_empty()
        && stem.len() <= 128
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'@' | b'-'))
}

/// Parse `/proc/self/cgroup` text and walk from deepest to shallowest segment to locate the
/// nearest `.service` ancestor unit (for `BindsTo=`).
pub fn parse_nearest_service_unit(cgroup_text: &str) -> Option<String> {
    for line in cgroup_text.lines() {
        let Some((_, path)) = line.rsplit_once(':') else {
            continue;
        };
        for seg in path.split('/').rev() {
            if is_valid_service_unit(seg) {
                return Some(seg.to_owned());
            }
        }
    }
    None
}

/// Discover this Gateway process's nearest systemd `.service` ancestor once at startup.
pub fn discover_gateway_service_unit() -> Option<String> {
    let text = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    parse_nearest_service_unit(&text)
}

/// Mint an opaque per-spawn scope unit name (`pioneer-agent-<16hex>.scope`).
/// Always called inside `make_process` so retries and reconnects never collide.
pub fn mint_scope_unit() -> String {
    let mut b = [0u8; 8];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut b).is_ok() {
            let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
            return format!("pioneer-agent-{hex}.scope");
        }
    }
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let ts = crate::now_ms();
    format!("pioneer-agent-{:016x}.scope", ts.rotate_left(17) ^ n ^ (std::process::id() as u64))
}

/// Find `ionice` binary if installed on this host.
pub fn find_ionice() -> Option<&'static str> {
    #[cfg(unix)]
    {
        ["/usr/bin/ionice", "/bin/ionice"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Wrap `(program, args)` with `ionice -c 2 -n 7 --` (lowest best-effort disk priority) when available.
pub fn wrap_with_ionice(program: &str, args: Vec<String>) -> (String, Vec<String>) {
    if let Some(ionice) = find_ionice() {
        let mut wrapped = Vec::with_capacity(args.len() + 6);
        wrapped.push("-c".to_owned());
        wrapped.push("2".to_owned());
        wrapped.push("-n".to_owned());
        wrapped.push("7".to_owned());
        wrapped.push("--".to_owned());
        wrapped.push(program.to_owned());
        wrapped.extend(args);
        return (ionice.to_owned(), wrapped);
    }
    (program.to_owned(), args)
}

/// Find `systemd-run` binary if installed on this host.
pub fn find_systemd_run() -> Option<&'static str> {
    #[cfg(unix)]
    {
        ["/usr/bin/systemd-run", "/bin/systemd-run"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Find `systemctl` binary if installed on this host.
pub fn find_systemctl() -> Option<&'static str> {
    #[cfg(unix)]
    {
        ["/usr/bin/systemctl", "/bin/systemctl"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Build the exact `systemd-run` argument vector for launching a scoped agent worker (or the
/// startup probe). Never includes `After=`, never includes chat titles, folders, or secrets.
pub fn build_systemd_run_args(
    slice_name: &str,
    unit_name: &str,
    gateway_unit: Option<&str>,
    limits: &EffectiveLimits,
    program: &str,
    args: &[String],
) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len() + 20);
    out.push("--user".to_owned());
    out.push("--scope".to_owned());
    out.push("--quiet".to_owned());
    out.push("--collect".to_owned());
    out.push(format!("--slice={slice_name}"));
    out.push(format!("--unit={unit_name}"));
    out.push(format!("--description={AGENT_SCOPE_DESCRIPTION}"));
    out.push("-p".to_owned());
    out.push(format!("MemoryHigh={}%", limits.agent_mem_high_pct));
    out.push("-p".to_owned());
    out.push(format!("MemoryMax={}%", limits.agent_mem_max_pct));
    out.push("-p".to_owned());
    out.push("TimeoutStopSec=20".to_owned());
    out.push("-p".to_owned());
    out.push("KillSignal=SIGCONT".to_owned());
    if let Some(gw) = gateway_unit.filter(|u| is_valid_service_unit(u)) {
        out.push("-p".to_owned());
        out.push(format!("BindsTo={gw}"));
    }
    out.push("--".to_owned());
    out.push(program.to_owned());
    out.extend(args.iter().cloned());
    out
}

/// Run a command with a strict wall-clock timeout (kills child if exceeded).
fn run_with_timeout(mut cmd: Command, timeout: Duration) -> Result<std::process::Output, String> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("spawn failed: {e}"))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                return child
                    .wait_with_output()
                    .map_err(|e| format!("wait failed: {e}"));
            }
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("timed out".to_owned());
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("poll failed: {e}"));
            }
        }
    }
}

/// Cooldown before re-probing systemd user scopes when currently in Basic mode.
const BASIC_MODE_REPROBE_COOLDOWN: Duration = Duration::from_secs(60);

/// Verify a candidate executable and its parent directory are not group- or world-writable and
/// live under trusted system or standard toolchain roots (never an agent-writable project `.venv/bin`).
pub(crate) fn is_trusted_toolchain_binary(canon_bin: &Path, home: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(bm) = std::fs::metadata(canon_bin) else {
            return false;
        };
        if !bm.is_file() || (bm.permissions().mode() & 0o111) == 0 || (bm.permissions().mode() & 0o022) != 0 {
            return false;
        }
        let Some(parent) = canon_bin.parent() else {
            return false;
        };
        let Ok(pm) = std::fs::metadata(parent) else {
            return false;
        };
        if (pm.permissions().mode() & 0o022) != 0 {
            return false;
        }
    }
    let home_cargo = home.join(".cargo").join("bin");
    let home_rustup = home.join(".rustup");
    let home_local_bin = home.join(".local").join("bin");
    let home_mise = home.join(".local").join("share").join("mise");
    const SYSTEM_PREFIXES: &[&str] = &[
        "/usr/bin",
        "/usr/local/bin",
        "/bin",
        "/opt",
        "/nix/store",
        "/run/current-system",
        "/snap",
    ];
    SYSTEM_PREFIXES.iter().any(|p| canon_bin.starts_with(p))
        || canon_bin.starts_with(&home_cargo)
        || canon_bin.starts_with(&home_rustup)
        || canon_bin.starts_with(&home_local_bin)
        || canon_bin.starts_with(&home_mise)
}

/// Search `PATH` (and optional extra candidate paths) for a trusted executable binary, returning
/// its canonical absolute path.
pub(crate) fn find_trusted_executable_abs(name: &str, home: &Path, extra: &[PathBuf]) -> Option<PathBuf> {
    let check = |cand: &Path| -> Option<PathBuf> {
        if !cand.is_absolute() || !cand.is_file() {
            return None;
        }
        let canon = std::fs::canonicalize(cand).ok()?;
        is_trusted_toolchain_binary(&canon, home).then_some(canon)
    };
    if let Some(path_env) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_env) {
            if let Some(found) = check(&dir.join(name)) {
                return Some(found);
            }
        }
    }
    for cand in extra {
        if let Some(found) = check(cand) {
            return Some(found);
        }
    }
    None
}

/// Detect whether `cargo` is installed on the host and extract its compact version (`"1.95.0"`).
pub fn detect_rust_toolchain(home: &Path) -> (bool, Option<String>) {
    let extra = [home.join(".cargo").join("bin").join("cargo")];
    let Some(cargo_bin) = find_trusted_executable_abs("cargo", home, &extra) else {
        return (false, None);
    };
    let mut cmd = Command::new(&cargo_bin);
    #[cfg(unix)]
    {
        // Preserve `argv[0] = "cargo"` when `~/.cargo/bin/cargo` canonicalizes to the `rustup`
        // multicall binary so `rustup` dispatches `cargo --version` instead of printing its own.
        use std::os::unix::process::CommandExt;
        cmd.arg0("cargo");
    }
    cmd.arg("--version");
    let version = run_with_timeout(cmd, Duration::from_secs(2))
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            let txt = String::from_utf8_lossy(&o.stdout);
            // `cargo 1.95.0 (hash date)` -> `"1.95.0"`
            let mut parts = txt.split_whitespace();
            let bin = parts.next()?;
            if bin != "cargo" {
                return None;
            }
            parts.next().map(str::to_owned)
        });
    (true, version)
}

/// Detect `mold` on trusted absolute `PATH` entries, returning its canonical absolute binary path
/// (never picking up a project-local or `.venv/bin` `mold`). Verifies the sibling `ld.mold`
/// wrapper exists alongside `mold` so GCC `cc -B<dir> -fuse-ld=mold` can resolve it cleanly.
pub fn detect_mold_abs(home: &Path) -> Option<PathBuf> {
    let abs = find_trusted_executable_abs("mold", home, &[])?;
    let parent = abs.parent()?;
    if parent.join("ld.mold").exists() {
        Some(abs)
    } else {
        None
    }
}

/// Detect `sccache` on trusted absolute `PATH` entries or `~/.cargo/bin/sccache` (never picking
/// up a project-local or agent-writable binary, verifying non-group/world-writable binary & dir).
pub fn detect_sccache_abs(home: &Path) -> Option<PathBuf> {
    let extra = [home.join(".cargo").join("bin").join("sccache")];
    find_trusted_executable_abs("sccache", home, &extra)
}

/// Fast Always-ON probe checking whether an external `sccache` TCP server answers on `127.0.0.1:4226`.
pub fn probe_host_sccache_4226() -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], 4226));
    TcpStream::connect_timeout(&addr, HOST_SCCACHE_PROBE_TIMEOUT).is_ok()
}

/// Apply optional `-C link-arg=-B<trusted_dir> -C link-arg=-fuse-ld=mold` to `RUSTFLAGS` without
/// duplicating or clobbering an existing `-fuse-ld` flag.
///
/// GCC (`cc`) rejects an absolute path in `-fuse-ld=/usr/bin/mold`; passing `-fuse-ld=mold`
/// paired with `-B<parent_dir>` works with both GCC and Clang while pinning linker lookup to
/// the trusted directory verified by [`detect_mold_abs`].
pub fn apply_mold_rustflags(envs: &mut HashMap<String, String>, mold_abs: &Path) {
    let existing = envs
        .get("RUSTFLAGS")
        .cloned()
        .or_else(|| std::env::var("RUSTFLAGS").ok())
        .unwrap_or_default();
    if existing.contains("fuse-ld=") {
        return;
    }
    let Some(parent_str) = mold_abs.parent().and_then(Path::to_str) else {
        return;
    };
    if parent_str.is_empty() || parent_str.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return;
    }
    let addition = format!("-C link-arg=-B{parent_str} -C link-arg=-fuse-ld=mold");
    let next = if existing.trim().is_empty() {
        addition
    } else {
        format!("{existing} {addition}")
    };
    envs.insert("RUSTFLAGS".to_owned(), next);
}

/// Apply default `line-tables-only` debug info for agent dev/test builds unless `Project default` is
/// selected in Settings, `PIONEER_AGENT_RUST_DEBUG=keep` is set, or the env vars are already set.
pub fn apply_lean_rust_debug_envs(envs: &mut HashMap<String, String>, settings: &GovernanceSettings) {
    apply_lean_rust_debug_envs_with(
        envs,
        settings,
        std::env::var("PIONEER_AGENT_RUST_DEBUG").ok().as_deref(),
        |key| std::env::var_os(key).is_some(),
    );
}

fn apply_lean_rust_debug_envs_with(
    envs: &mut HashMap<String, String>,
    settings: &GovernanceSettings,
    override_env: Option<&str>,
    parent_has: impl Fn(&str) -> bool,
) {
    if settings.rust_debug == "project" {
        return;
    }
    if override_env.is_some_and(|v| v.eq_ignore_ascii_case("keep")) {
        return;
    }
    for key in ["CARGO_PROFILE_DEV_DEBUG", "CARGO_PROFILE_TEST_DEBUG"] {
        if !envs.contains_key(key) && !parent_has(key) {
            envs.insert(key.to_owned(), "line-tables-only".to_owned());
        }
    }
}

struct GovernanceInner {
    probed: bool,
    last_probe_at: Option<Instant>,
    slice_active: bool,
    fallback_reason: Option<String>,
    apply_warning: Option<String>,
    /// Active tracked `pioneer-agent-*.scope` unit names keyed by provisional or bound session ID.
    scopes_by_session: HashMap<String, Vec<String>>,
    /// Cached host `sccache` port 4226 probe `(checked_at, detected)`.
    sccache_cache: Option<(Instant, bool)>,
}

/// Gateway's runtime resource governance manager.
pub struct GovernanceManager {
    pub slice_name: String,
    pub gateway_unit: Option<String>,
    pub cores: usize,
    pub total_ram_gb: u32,
    pub overrides: EnvOverrides,
    pub rust_detected: bool,
    pub rust_version: Option<String>,
    pub mold_path: Option<PathBuf>,
    pub sccache_path: Option<PathBuf>,
    pub sccache_confinement_ready: bool,
    pub sccache_bwrap_net: bool,
    pub sccache_unavailable_reason: Option<String>,
    pub ionice_available: bool,
    inner: Mutex<GovernanceInner>,
}

impl GovernanceManager {
    /// Initialize governance metadata, toolchain detection, and (when `governance_flag_on`) run
    /// the bounded 3 s startup systemd probe.
    pub fn new(
        instance: Option<&str>,
        port: u16,
        home: &Path,
        initial_settings: &GovernanceSettings,
        governance_flag_on: bool,
    ) -> Self {
        let slice_name = slice_name_for(instance, port);
        let gateway_unit = discover_gateway_service_unit();
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        let total_ram_gb = detect_total_ram_gb();
        let overrides = EnvOverrides::from_env();
        let (rust_detected, rust_version) = detect_rust_toolchain(home);
        let mold_path = if rust_detected { detect_mold_abs(home) } else { None };
        let sccache_path = if rust_detected { detect_sccache_abs(home) } else { None };
        let confinement = if rust_detected {
            crate::sccache_pool::probe_daemon_confinement()
        } else {
            crate::sccache_pool::ConfinementProbe {
                ready: false,
                bwrap_unshare_net: false,
                reason: None,
            }
        };
        let sccache_confinement_ready = confinement.ready;
        let sccache_bwrap_net = confinement.bwrap_unshare_net;
        let sccache_unavailable_reason = if !rust_detected {
            None
        } else if sccache_path.is_none() {
            Some("sccache is not installed on this machine.".to_owned())
        } else {
            confinement.reason
        };
        let ionice_available = find_ionice().is_some();
        let host_sccache = probe_host_sccache_4226();

        let mgr = Self {
            slice_name,
            gateway_unit,
            cores,
            total_ram_gb,
            overrides,
            rust_detected,
            rust_version,
            mold_path,
            sccache_path,
            sccache_confinement_ready,
            sccache_bwrap_net,
            sccache_unavailable_reason,
            ionice_available,
            inner: Mutex::new(GovernanceInner {
                probed: false,
                last_probe_at: None,
                slice_active: false,
                fallback_reason: None,
                apply_warning: None,
                scopes_by_session: HashMap::new(),
                sccache_cache: Some((Instant::now(), host_sccache)),
            }),
        };
        if governance_flag_on {
            mgr.ensure_probed(initial_settings);
        }
        mgr
    }

    pub fn effective_limits(&self, settings: &GovernanceSettings) -> EffectiveLimits {
        resolve_limits_with_ram(settings, self.cores, self.total_ram_gb, &self.overrides)
    }

    pub fn slice_active(&self) -> bool {
        self.inner.lock().unwrap().slice_active
    }

    pub fn mold_path(&self) -> Option<&Path> {
        self.mold_path.as_deref()
    }

    pub fn sccache_path(&self) -> Option<&Path> {
        self.sccache_path.as_deref()
    }

    /// Run the faithful 3 s startup probe (exact real slice + scope properties against `/usr/bin/true`).
    /// When currently in Basic mode, re-probes periodically after `BASIC_MODE_REPROBE_COOLDOWN` so a
    /// transient systemd user manager outage never leaves limits permanently disabled.
    pub fn ensure_probed(&self, settings: &GovernanceSettings) {
        {
            let g = self.inner.lock().unwrap();
            if g.probed {
                if g.slice_active {
                    return;
                }
                if g.last_probe_at
                    .is_some_and(|at| at.elapsed() < BASIC_MODE_REPROBE_COOLDOWN)
                {
                    return;
                }
            }
        }
        let limits = self.effective_limits(settings);
        let res = self.probe_systemd(&limits);
        let mut g = self.inner.lock().unwrap();
        g.probed = true;
        g.last_probe_at = Some(Instant::now());
        match res {
            Ok(()) => {
                if !g.slice_active {
                    eprintln!(
                        "governance: active on {} (CPUWeight={}, RAM {}%/{}%, swap {}G{})",
                        self.slice_name,
                        limits.cpu_weight,
                        limits.slice_mem_high_pct,
                        limits.slice_mem_max_pct,
                        limits.slice_swap_gb,
                        self.gateway_unit
                            .as_deref()
                            .map(|u| format!(", BindsTo={u}"))
                            .unwrap_or_default()
                    );
                }
                g.slice_active = true;
                g.fallback_reason = None;
            }
            Err(reason) => {
                if g.slice_active || g.fallback_reason.is_none() {
                    eprintln!("governance: Basic mode ({reason})");
                }
                g.slice_active = false;
                g.fallback_reason = Some(reason);
            }
        }
    }

    fn probe_systemd(&self, limits: &EffectiveLimits) -> Result<(), String> {
        let Some(systemctl) = find_systemctl() else {
            return Err("systemctl is not installed on this machine".to_owned());
        };
        let Some(systemd_run) = find_systemd_run() else {
            return Err("systemd-run is not installed on this machine".to_owned());
        };
        let true_bin = ["/usr/bin/true", "/bin/true"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
            .ok_or_else(|| "probe helper /usr/bin/true not found".to_owned())?;

        // 1. Configure the dash-free sibling slice with the real runtime properties.
        self.set_slice_properties(systemctl, limits)?;

        // 2. Launch a real ephemeral scope with the exact properties agent spawns use.
        let probe_unit = format!("pioneer-agent-probe-{}.scope", &mint_scope_unit()["pioneer-agent-".len()..].trim_end_matches(".scope"));
        let args = build_systemd_run_args(
            &self.slice_name,
            &probe_unit,
            self.gateway_unit.as_deref(),
            limits,
            true_bin,
            &[],
        );
        let mut cmd = Command::new(systemd_run);
        cmd.args(&args);
        let out = run_with_timeout(cmd, SYSTEMD_CMD_TIMEOUT)
            .map_err(|e| format!("user systemd scope probe {e}"))?;
        if !out.status.success() {
            return Err("systemd user manager refused scoped agent launch".to_owned());
        }
        Ok(())
    }

    fn set_slice_properties(&self, systemctl: &str, limits: &EffectiveLimits) -> Result<(), String> {
        let mut cmd = Command::new(systemctl);
        cmd.args([
            "--user",
            "set-property",
            "--runtime",
            &self.slice_name,
            &format!("CPUWeight={}", limits.cpu_weight),
            &format!("MemoryHigh={}%", limits.slice_mem_high_pct),
            &format!("MemoryMax={}%", limits.slice_mem_max_pct),
            &format!("MemorySwapMax={}G", limits.slice_swap_gb),
        ]);
        let out = run_with_timeout(cmd, SYSTEMD_CMD_TIMEOUT)
            .map_err(|e| format!("systemd slice configuration {e}"))?;
        if !out.status.success() {
            return Err("systemd user manager could not apply slice limits".to_owned());
        }
        Ok(())
    }

    /// Called when an agent's scoped start fails before the agent speaks: re-runs the systemd probe
    /// directly so a broken agent binary or sign-in failure NEVER turns off slice limits for other chats.
    /// Returns `true` ONLY when systemd itself failed (indicating Basic mode fallback is warranted).
    pub fn reprobe_on_scoped_failure(&self, settings: &GovernanceSettings) -> bool {
        let limits = self.effective_limits(settings);
        let res = self.probe_systemd(&limits);
        let mut g = self.inner.lock().unwrap();
        g.probed = true;
        g.last_probe_at = Some(Instant::now());
        match res {
            Ok(()) => {
                // Systemd is healthy; the failure came from the agent itself. Keep limits ON!
                g.slice_active = true;
                g.fallback_reason = None;
                false
            }
            Err(reason) => {
                if g.slice_active {
                    eprintln!("governance: switching to Basic mode ({reason})");
                }
                g.slice_active = false;
                g.fallback_reason = Some(reason);
                true
            }
        }
    }

    /// Apply updated Settings limits immediately to BOTH the slice AND every active tracked
    /// `pioneer-agent-*.scope` unit without restarting chats.
    pub fn apply_live_limits(&self, settings: &GovernanceSettings) {
        self.ensure_probed(settings);
        let (active, tracked_scopes) = {
            let g = self.inner.lock().unwrap();
            let scopes: Vec<String> = g
                .scopes_by_session
                .values()
                .flat_map(|v| v.iter().cloned())
                .collect();
            (g.slice_active, scopes)
        };
        if !active {
            return;
        }
        let limits = self.effective_limits(settings);
        let Some(systemctl) = find_systemctl() else {
            return;
        };
        let mut failed = self.set_slice_properties(systemctl, &limits).is_err();
        for scope in tracked_scopes {
            let mut cmd = Command::new(systemctl);
            cmd.args([
                "--user",
                "set-property",
                "--runtime",
                &scope,
                &format!("MemoryHigh={}%", limits.agent_mem_high_pct),
                &format!("MemoryMax={}%", limits.agent_mem_max_pct),
            ]);
            if run_with_timeout(cmd, SYSTEMD_CMD_TIMEOUT)
                .map(|o| o.status.success())
                .unwrap_or(false)
                == false
            {
                // Scope may have just exited; check non-fatal only if slice itself failed.
                let _ = &scope;
            }
        }
        let mut g = self.inner.lock().unwrap();
        if failed {
            g.apply_warning = Some(
                "Could not update live system memory limits right now. New chats will retry automatically."
                    .to_owned(),
            );
        } else {
            g.apply_warning = None;
        }
        let _ = &mut failed;
    }

    /// Wrap `(program, args)` with `systemd-run --user --scope` (minting a fresh per-spawn
    /// `pioneer-agent-<16hex>.scope` unit) when systemd governance is active.
    /// Returns `Some((systemd_run_bin, wrapped_args, minted_unit))` when active, or `None` in Basic mode.
    pub fn wrap_for_spawn(
        &self,
        settings: &GovernanceSettings,
        session_key: &str,
        program: &str,
        args: &[String],
    ) -> Option<(String, Vec<String>, String)> {
        if !self.slice_active() {
            return None;
        }
        let systemd_run = find_systemd_run()?;
        let limits = self.effective_limits(settings);
        let unit = mint_scope_unit();
        let wrapped_args = build_systemd_run_args(
            &self.slice_name,
            &unit,
            self.gateway_unit.as_deref(),
            &limits,
            program,
            args,
        );
        self.register_scope(session_key, &unit);
        Some((systemd_run.to_owned(), wrapped_args, unit))
    }

    pub fn register_scope(&self, session_key: &str, unit: &str) {
        let mut g = self.inner.lock().unwrap();
        let list = g
            .scopes_by_session
            .entry(session_key.to_owned())
            .or_default();
        if !list.iter().any(|u| u == unit) {
            list.push(unit.to_owned());
        }
    }

    /// Re-key tracked scope units from a provisional spawn key to the real bound `session_id`.
    pub fn bind_scope_session(&self, from_key: &str, to_session_id: &str) {
        if from_key == to_session_id {
            return;
        }
        let mut g = self.inner.lock().unwrap();
        if let Some(units) = g.scopes_by_session.remove(from_key) {
            let dst = g
                .scopes_by_session
                .entry(to_session_id.to_owned())
                .or_default();
            for u in units {
                if !dst.iter().any(|x| x == &u) {
                    dst.push(u);
                }
            }
        }
    }

    /// Stop every tracked `pioneer-agent-*.scope` belonging to `session_key` cleanly so any helper
    /// subprocesses inside a Landlock-only sandbox (e.g. per-session `sccache`) exit immediately.
    pub fn stop_scopes_for_session(&self, session_key: &str) {
        let units = {
            let mut g = self.inner.lock().unwrap();
            g.scopes_by_session.remove(session_key).unwrap_or_default()
        };
        Self::stop_unit_list(&units);
    }

    /// Stop every tracked agent scope (used when shutting down outside systemd without `BindsTo=`).
    pub fn stop_all_scopes(&self) {
        let units: Vec<String> = {
            let mut g = self.inner.lock().unwrap();
            g.scopes_by_session
                .drain()
                .flat_map(|(_, v)| v.into_iter())
                .collect()
        };
        Self::stop_unit_list(&units);
    }

    fn stop_unit_list(units: &[String]) {
        if units.is_empty() {
            return;
        }
        let Some(systemctl) = find_systemctl() else {
            return;
        };
        for unit in units {
            let mut cmd = Command::new(systemctl);
            cmd.args(["--user", "stop", "--no-block", unit]);
            let _ = run_with_timeout(cmd, Duration::from_secs(2));
        }
    }

    /// Fresh (short-TTL cached, 5 s) Always-ON check for an external host `sccache` on port `4226`.
    pub fn host_sccache_detected(&self) -> bool {
        {
            let g = self.inner.lock().unwrap();
            if let Some((at, val)) = g.sccache_cache {
                if at.elapsed() < Duration::from_secs(5) {
                    return val;
                }
            }
        }
        let detected = probe_host_sccache_4226();
        let mut g = self.inner.lock().unwrap();
        g.sccache_cache = Some((Instant::now(), detected));
        detected
    }

    /// Build `wire::GovernanceAbout` for `SettingsState.about.governance`.
    pub fn about(
        &self,
        settings: &GovernanceSettings,
        governance_flag_on: bool,
        shim_ready: bool,
    ) -> GovernanceAbout {
        if governance_flag_on {
            self.ensure_probed(settings);
        }
        let limits = self.effective_limits(settings);
        let host_sccache_detected = self.host_sccache_detected();
        let g = self.inner.lock().unwrap();
        GovernanceAbout {
            slice_active: governance_flag_on && g.slice_active,
            slice_name: self.slice_name.clone(),
            fallback_reason: if governance_flag_on && !g.slice_active {
                g.fallback_reason.clone()
            } else {
                None
            },
            apply_warning: if governance_flag_on {
                g.apply_warning.clone()
            } else {
                None
            },
            effective_ram_soft_pct: limits.slice_mem_high_pct,
            effective_ram_hard_pct: limits.slice_mem_max_pct,
            effective_swap_gb: limits.slice_swap_gb,
            effective_build_slots: limits.build_slots,
            effective_jobs_per_build: limits.jobs_per_build,
            max_jobs_allowed: limits.max_jobs_allowed,
            total_ram_gb: self.total_ram_gb,
            rust_detected: self.rust_detected,
            rust_version: self.rust_version.clone(),
            mold_detected: self.mold_path.is_some(),
            sccache_detected: self.sccache_path.is_some(),
            sccache_confinement_ready: self.sccache_confinement_ready,
            sccache_unavailable_reason: self.sccache_unavailable_reason.clone(),
            shim_ready,
            host_sccache_detected,
            cpu_weight: limits.cpu_weight,
            nice_increment: crate::agent::AGENT_CHILD_NICE_INCREMENT,
            ionice_summary: if self.ionice_available {
                "ionice -c 2 -n 7".to_owned()
            } else {
                "not available".to_owned()
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slice_naming_is_dash_free_and_distinct_per_instance() {
        assert_eq!(slice_name_for(None, 8317), "pioneeragents.slice");
        assert_eq!(slice_name_for(Some(""), 8317), "pioneeragents.slice");
        assert_eq!(slice_name_for(Some("production"), 8317), "pioneeragentsproduction.slice");
        assert_eq!(slice_name_for(Some("test"), 8318), "pioneeragentstest.slice");
        assert_eq!(slice_name_for(Some("My-Dev_1!"), 8399), "pioneeragentsmydev1.slice");
        assert_eq!(slice_name_for(Some("---"), 8399), "pioneeragents8399.slice");
        for name in [
            slice_name_for(None, 8317),
            slice_name_for(Some("production"), 8317),
            slice_name_for(Some("test"), 8318),
            slice_name_for(Some("a-b/c;rm"), 8399),
        ] {
            assert!(!name.contains('-'), "slice name must contain zero dashes: {name}");
            assert!(name.ends_with(".slice"), "must end in .slice: {name}");
        }
    }

    #[test]
    fn nearest_service_unit_discovery_walks_cgroup_hierarchy_safely() {
        let cg = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/pioneer-chat-test.service\n";
        assert_eq!(
            parse_nearest_service_unit(cg).as_deref(),
            Some("pioneer-chat-test.service")
        );
        let nested = "0::/user.slice/user-1000.slice/user@1000.service/session-2.scope\n";
        assert_eq!(
            parse_nearest_service_unit(nested).as_deref(),
            Some("user@1000.service")
        );
        let none = "0::/user.slice/session-2.scope\n";
        assert_eq!(parse_nearest_service_unit(none), None);
        let evil = "0::/bad;rm.service\n";
        assert_eq!(parse_nearest_service_unit(evil), None);
    }

    #[test]
    fn presets_clamps_and_dynamic_fallback_jobs_match_design_v3a() {
        let ov = EnvOverrides::default();
        // Balanced on 24-thread 32 GB workstation: 60%/80%, 4G, 2 slots, 6 jobs (24/4), total budget 12.
        let bal = resolve_limits(&GovernanceSettings::default(), 24, &ov);
        assert_eq!(
            (bal.slice_mem_high_pct, bal.slice_mem_max_pct, bal.slice_swap_gb, bal.build_slots, bal.jobs_per_build),
            (60, 80, 4, 2, 6)
        );
        assert_eq!((bal.agent_mem_high_pct, bal.agent_mem_max_pct), (50, 70));
        assert_eq!(bal.fallback_jobs_for_active_agents(1), 6);
        assert_eq!(bal.fallback_jobs_for_active_agents(2), 6);
        assert_eq!(bal.fallback_jobs_for_active_agents(3), 4);
        assert_eq!(bal.fallback_jobs_for_active_agents(4), 3);

        // Balanced on 8-thread 16 GB laptop: 2 jobs (8/4), total budget 4 -> 2, 2, 1.
        let bal8 = resolve_limits(&GovernanceSettings::default(), 8, &ov);
        assert_eq!(bal8.jobs_per_build, 2);
        assert_eq!(bal8.fallback_jobs_for_active_agents(1), 2);
        assert_eq!(bal8.fallback_jobs_for_active_agents(2), 2);
        assert_eq!(bal8.fallback_jobs_for_active_agents(4), 1);

        // Quiet on 24-thread: 45%/65%, 2G, 1 slot, 4 jobs (24/6).
        let quiet = resolve_limits(
            &GovernanceSettings { preset: "quiet".into(), ..Default::default() },
            24,
            &ov,
        );
        assert_eq!(
            (quiet.slice_mem_high_pct, quiet.slice_mem_max_pct, quiet.slice_swap_gb, quiet.build_slots, quiet.jobs_per_build),
            (45, 65, 2, 1, 4)
        );

        // Fast on 24-thread (32 GB): 75%/85%, 8G, 3 slots, 8 jobs (24/3).
        let fast = resolve_limits(
            &GovernanceSettings { preset: "fast".into(), ..Default::default() },
            24,
            &ov,
        );
        assert_eq!(
            (fast.slice_mem_high_pct, fast.slice_mem_max_pct, fast.slice_swap_gb, fast.build_slots, fast.jobs_per_build),
            (75, 85, 8, 3, 8)
        );
        // Fast on 64 GB (>= 56 GiB) workstation steps up to 4 build slots.
        let fast64 = resolve_limits_with_ram(
            &GovernanceSettings { preset: "fast".into(), ..Default::default() },
            24,
            62,
            &ov,
        );
        assert_eq!((fast64.build_slots, fast64.jobs_per_build), (4, 8));

        // Out-of-bounds custom values MUST be clamped strictly server-side.
        let extreme = resolve_limits(
            &GovernanceSettings {
                preset: "balanced".into(),
                ram_hard_pct: Some(99),
                swap_gb: Some(99),
                build_slots: Some(99),
                jobs_per_build: Some(99),
                rust_debug: "lean".into(),
                use_mold: false,
                ..Default::default()
            },
            4,
            &ov,
        );
        assert_eq!(extreme.slice_mem_max_pct, 85);
        assert_eq!(extreme.slice_mem_high_pct, 75);
        assert_eq!(extreme.slice_swap_gb, 8);
        assert_eq!(extreme.build_slots, 4);
        assert_eq!(extreme.jobs_per_build, 2); // 4 - 2 = 2

        // RAM-scaled balanced default build slots (<24G -> 1, 24-48G -> 2, 56G+/64G physical -> 3).
        let def = GovernanceSettings::default();
        assert_eq!(resolve_limits_with_ram(&def, 16, 16, &ov).build_slots, 1);
        assert_eq!(resolve_limits_with_ram(&def, 16, 24, &ov).build_slots, 2);
        assert_eq!(resolve_limits_with_ram(&def, 16, 48, &ov).build_slots, 2);
        assert_eq!(resolve_limits_with_ram(&def, 16, 56, &ov).build_slots, 3);
        assert_eq!(resolve_limits_with_ram(&def, 16, 62, &ov).build_slots, 3);
        assert_eq!(resolve_limits_with_ram(&def, 16, 64, &ov).build_slots, 3);
        assert_eq!(resolve_limits_with_ram(&def, 16, 128, &ov).build_slots, 3);
        assert!(def.use_mold);
        assert!(def.rust_project_sccache_enabled);
        assert_eq!(def.sccache_project_cap_gb, 4);
        assert_eq!(def.sccache_global_cap_gb, 16);
    }

    #[test]
    fn systemd_run_argv_has_sigcont_no_after_unique_units_and_zero_secrets() {
        let limits = resolve_limits(&GovernanceSettings::default(), 16, &EnvOverrides::default());
        let u1 = mint_scope_unit();
        let u2 = mint_scope_unit();
        assert_ne!(u1, u2, "two minted scope units must be distinct");
        assert!(u1.starts_with("pioneer-agent-") && u1.ends_with(".scope"));

        let argv = build_systemd_run_args(
            "pioneeragentstest.slice",
            &u1,
            Some("pioneer-chat-test.service"),
            &limits,
            "/usr/bin/nice",
            &["-n".into(), "10".into(), "--".into(), "/bin/echo".into(), "ok".into()],
        );
        assert!(argv.contains(&"--scope".to_owned()));
        assert!(argv.contains(&"--slice=pioneeragentstest.slice".to_owned()));
        assert!(argv.contains(&format!("--unit={u1}")));
        assert!(argv.contains(&format!("--description={AGENT_SCOPE_DESCRIPTION}")));
        assert!(argv.contains(&"TimeoutStopSec=20".to_owned()));
        assert!(argv.contains(&"KillSignal=SIGCONT".to_owned()));
        assert!(argv.contains(&"BindsTo=pioneer-chat-test.service".to_owned()));
        assert!(
            !argv.iter().any(|a| a.starts_with("After=") || a.contains("After=")),
            "systemd-run argv MUST NOT contain After=: {argv:?}"
        );
        assert!(
            !argv.iter().any(|a| a.contains("--setenv")),
            "systemd-run argv must not leak secrets via --setenv: {argv:?}"
        );

        // Without a gateway service unit (e.g. run.sh), BindsTo= is omitted cleanly.
        let argv_no_gw = build_systemd_run_args(
            "pioneeragents.slice",
            &u2,
            None,
            &limits,
            "/usr/bin/true",
            &[],
        );
        assert!(!argv_no_gw.iter().any(|a| a.starts_with("BindsTo=")));
    }

    #[test]
    fn lean_debug_and_mold_helpers_respect_settings_and_existing_env() {
        let mut envs = HashMap::new();
        apply_lean_rust_debug_envs_with(&mut envs, &GovernanceSettings::default(), None, |_| false);
        assert_eq!(envs.get("CARGO_PROFILE_DEV_DEBUG").map(String::as_str), Some("line-tables-only"));
        assert_eq!(envs.get("CARGO_PROFILE_TEST_DEBUG").map(String::as_str), Some("line-tables-only"));

        let mut envs_keep = HashMap::new();
        apply_lean_rust_debug_envs_with(&mut envs_keep, &GovernanceSettings::default(), Some("keep"), |_| false);
        assert!(!envs_keep.contains_key("CARGO_PROFILE_DEV_DEBUG"));

        let mut envs_parent = HashMap::new();
        apply_lean_rust_debug_envs_with(&mut envs_parent, &GovernanceSettings::default(), None, |k| {
            k == "CARGO_PROFILE_DEV_DEBUG"
        });
        assert!(!envs_parent.contains_key("CARGO_PROFILE_DEV_DEBUG"));
        assert_eq!(envs_parent.get("CARGO_PROFILE_TEST_DEBUG").map(String::as_str), Some("line-tables-only"));

        let mut envs_proj = HashMap::new();
        apply_lean_rust_debug_envs_with(
            &mut envs_proj,
            &GovernanceSettings { rust_debug: "project".into(), ..Default::default() },
            None,
            |_| false,
        );
        assert!(!envs_proj.contains_key("CARGO_PROFILE_DEV_DEBUG"));

        let mut envs_mold = HashMap::new();
        envs_mold.insert("RUSTFLAGS".into(), String::new());
        apply_mold_rustflags(&mut envs_mold, Path::new("/usr/bin/mold"));
        assert_eq!(
            envs_mold.get("RUSTFLAGS").map(String::as_str),
            Some("-C link-arg=-B/usr/bin -C link-arg=-fuse-ld=mold")
        );
        // Existing -fuse-ld is preserved untouched.
        apply_mold_rustflags(&mut envs_mold, Path::new("/opt/other/mold"));
        assert_eq!(
            envs_mold.get("RUSTFLAGS").map(String::as_str),
            Some("-C link-arg=-B/usr/bin -C link-arg=-fuse-ld=mold")
        );
    }

    #[test]
    fn emitted_mold_rustflags_actually_link_with_cc_and_rustc() {
        let Some(mold_abs) = detect_mold_abs(Path::new("/home/person")) else {
            return;
        };
        let mut envs = HashMap::new();
        envs.insert("RUSTFLAGS".into(), String::new());
        apply_mold_rustflags(&mut envs, &mold_abs);
        let flags = envs.get("RUSTFLAGS").expect("RUSTFLAGS must be set");
        let rustc_args: Vec<&str> = flags.split_whitespace().collect();
        assert!(
            rustc_args.contains(&"link-arg=-fuse-ld=mold"),
            "must pass -fuse-ld=mold (name only) for GCC compatibility: {flags}"
        );

        let dir = std::env::temp_dir().join(format!("pioneer-mold-link-test-{}", crate::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("main.rs");
        let bin = dir.join("main_bin");
        std::fs::write(&src, "fn main() {}\n").unwrap();

        // Invoke real `rustc` with the exact emitted flags (which links through the system `cc` driver).
        let out = Command::new("rustc")
            .args(&rustc_args)
            .arg(&src)
            .arg("-o")
            .arg(&bin)
            .env_remove("RUSTFLAGS")
            .output()
            .expect("rustc must run");
        assert!(
            out.status.success(),
            "rustc linking with emitted mold RUSTFLAGS ({flags}) failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let run = Command::new(&bin).status().expect("linked binary must run");
        assert!(run.success(), "linked binary exited non-zero");

        // Also invoke system `cc` directly with the extracted `-B...` and `-fuse-ld=mold` link-args.
        let cc_args: Vec<&str> = rustc_args
            .iter()
            .filter_map(|a| a.strip_prefix("link-arg="))
            .collect();
        let c_src = dir.join("main.c");
        let c_bin = dir.join("main_c_bin");
        std::fs::write(&c_src, "int main(void) { return 0; }\n").unwrap();
        let cc_out = Command::new("cc")
            .arg(&c_src)
            .args(&cc_args)
            .arg("-o")
            .arg(&c_bin)
            .output()
            .expect("cc must run");
        assert!(
            cc_out.status.success(),
            "cc linking with extracted mold flags ({cc_args:?}) failed: {}",
            String::from_utf8_lossy(&cc_out.stderr)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
