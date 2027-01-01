//! Every agent in one place: one declared entry per agent, as the widget registry
//! declares each kind of pane.
//!
//! The live conversation stays plain ACP (`agents.rs`). Everything around it reads the agent's entry
//! and never asks which agent it is: how it starts, whether it is installed and signed in, what the
//! host adjusts on the wire, mid-turn messages, what the message box may send, its past
//! conversations, reading one without starting it, a finished sub-agent's record, which of its
//! conversations another program runs now, where its "always" answers live, who captures it for the
//! memory, and how it is shown. Each slot is filled, or declared not offered with the words the app
//! shows. The entry and its slots are `agent-slots`; each agent's slots live in a crate of its own, and the list of
//! them is the generated crate `agents` (`agents/generate.py`, step 3): this module names no agent.
//! Adding an agent: `ADDING-AN-AGENT.md` at the repository's root.

pub mod acp;
pub mod ask;
pub mod folder;
pub mod guard;
pub mod index;
pub mod own;
pub mod report;

pub use guard::SlotGuard;

pub use agent_slots::*;

/// Nice increment applied to spawned agent child processes so heavy agent builds and test
/// suites yield cleanly to the live browser UI and host services.
pub const AGENT_CHILD_NICE_INCREMENT: i32 = 10;

/// Maximum default `CARGO_BUILD_JOBS` cap passed to spawned agent processes when unset,
/// scaled down to at most half the machine's logical cores (min 1, max 6) so small machines
/// are never oversubscribed while large machines leave cores free for the browser UI.
pub const MAX_DEFAULT_AGENT_CARGO_BUILD_JOBS: usize = 6;

/// Compute the default agent `CARGO_BUILD_JOBS` cap for a machine with `cores` logical CPUs,
/// or parse a validated positive-integer override string (rejecting non-digit/zero inputs).
pub fn resolve_default_cargo_build_jobs(override_env: Option<&str>, cores: usize) -> String {
    if let Some(raw) = override_env {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(n) = trimmed.parse::<usize>() {
                if n >= 1 {
                    return n.to_string();
                }
            }
        }
    }
    let half = (cores / 2).max(1);
    half.min(MAX_DEFAULT_AGENT_CARGO_BUILD_JOBS).to_string()
}

/// Wrap `(program, args)` with `nice -n <increment> --` on Unix when `nice` is available and
/// `increment > 0`. Raising niceness is always permitted for unprivileged processes and is
/// inherited by every grandchild (including confined sandboxed commands and cargo builds).
pub fn wrap_with_nice(program: &str, args: Vec<String>, increment: i32) -> (String, Vec<String>) {
    #[cfg(unix)]
    {
        if increment > 0 {
            let nice_bin = ["/usr/bin/nice", "/bin/nice"]
                .into_iter()
                .find(|p| Path::new(p).is_file());
            if let Some(nice_path) = nice_bin {
                let mut wrapped = Vec::with_capacity(args.len() + 4);
                wrapped.push("-n".to_owned());
                wrapped.push(increment.to_string());
                wrapped.push("--".to_owned());
                wrapped.push(program.to_owned());
                wrapped.extend(args);
                return (nice_path.to_owned(), wrapped);
            }
        }
    }
    let _ = increment;
    (program.to_owned(), args)
}

/// Populate a sensible default `CARGO_BUILD_JOBS` in an agent's environment when neither the
/// agent's own env nor the host's inherited environment already sets it.
pub fn ensure_default_cargo_build_jobs(envs: &mut HashMap<String, String>) {
    if envs.contains_key("CARGO_BUILD_JOBS") || std::env::var_os("CARGO_BUILD_JOBS").is_some() {
        return;
    }
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
    let override_val = std::env::var("PIONEER_AGENT_CARGO_BUILD_JOBS").ok();
    let default_jobs = resolve_default_cargo_build_jobs(override_val.as_deref(), cores);
    envs.insert("CARGO_BUILD_JOBS".to_owned(), default_jobs);
}

/// Maximum safe Unix domain socket path length (`SUN_LEN` on Linux is 108 bytes including NUL).
pub const MAX_SCCACHE_UDS_BYTES: usize = 104;

/// Derive the disk-backed `<data>/cache` directory from Gateway's `state_dir`.
/// Delegates to `sandbox::model::cache_dir_for_state_dir` so cache creation and sandbox
/// carve-outs ALWAYS agree on the exact path.
pub fn gateway_cache_dir(state_dir: &Path) -> PathBuf {
    let resolved = crate::sandbox::resolve_path_strict(state_dir);
    crate::sandbox::model::cache_dir_for_state_dir(&resolved)
}

/// Per-session disk cache root `<data>/cache/s`.
pub fn session_cache_root(state_dir: &Path) -> PathBuf {
    gateway_cache_dir(state_dir).join("s")
}

/// Option B runtime shim directory `<data>/cache/shims`.
pub fn cache_shims_dir(state_dir: &Path) -> PathBuf {
    gateway_cache_dir(state_dir).join("shims")
}

fn random_hex8() -> String {
    use std::io::Read;
    let mut b = [0u8; 4];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut b).is_ok() {
            return format!("{:02x}{:02x}{:02x}{:02x}", b[0], b[1], b[2], b[3]);
        }
    }
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let ts = (crate::now_ms() & 0xffff_ffff) as u32;
    format!("{:08x}", ts ^ n.rotate_left(13))
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

/// Create a fresh owner-only (`0700`) per-launch runtime-session directory
/// `<state_dir>/runtime-sessions/<pid>-<16hex>/` BEFORE sandbox wrapping so Landlock mounts
/// ONLY this single directory read-only to the spawned chat (never the parent `runtime-sessions/`
/// directory). Records the owning Gateway PID for orphaned-directory cleanup on startup.
pub fn make_runtime_session_dir(state_dir: &Path) -> std::io::Result<PathBuf> {
    let root = state_dir.join("runtime-sessions");
    std::fs::create_dir_all(&root)?;
    set_mode(&root, 0o700);
    for _ in 0..8 {
        let nonce = format!("{}-{}{}", std::process::id(), random_hex8(), random_hex8());
        let dir = root.join(&nonce);
        match std::fs::create_dir(&dir) {
            Ok(()) => {
                set_mode(&dir, 0o700);
                let pid_file = dir.join("pid");
                let _ = std::fs::write(&pid_file, format!("{}\n", std::process::id()));
                set_mode(&pid_file, 0o600);
                return Ok(dir);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate unique runtime session dir",
    ))
}

/// Atomically write the host-verified wire `session_id` into `<runtime_session_dir>/sid`
/// (temp file + mode `0o444` + `fs::rename`) so `--pre-tool-guard` can read the verified ID
/// for brand-new `Open::New` / `Open::Fork` sessions without widening Landlock.
pub fn write_verified_session_file(runtime_session_dir: &Path, sid: &str) -> std::io::Result<()> {
    if !crate::sandbox::is_valid_session_scratch_id(sid) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid session scratch id",
        ));
    }
    let tmp = runtime_session_dir.join(format!(".sid.tmp.{}.{}", std::process::id(), random_hex8()));
    let dst = runtime_session_dir.join("sid");
    std::fs::write(&tmp, format!("{sid}\n"))?;
    set_mode(&tmp, 0o444);
    if let Err(e) = std::fs::rename(&tmp, &dst) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Safe startup cleanup sweep for orphaned `<state_dir>/runtime-sessions/<nonce>/` directories
/// whose owning Gateway PID is no longer alive.
pub fn sweep_stale_runtime_sessions(state_dir: &Path) {
    let root = state_dir.join("runtime-sessions");
    let Ok(rd) = std::fs::read_dir(&root) else {
        return;
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let name_s = name.to_string_lossy();
        if !crate::sandbox::model::is_valid_runtime_session_nonce(&name_s) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            continue;
        }
        let pid_from_file = std::fs::read_to_string(path.join("pid"))
            .ok()
            .and_then(|t| t.trim().parse::<u32>().ok());
        let pid_from_name = name_s.split('-').next().and_then(|s| s.parse::<u32>().ok());
        let Some(pid) = pid_from_file.or(pid_from_name) else {
            continue;
        };
        if pid_is_alive(pid) {
            continue;
        }
        let _ = std::fs::remove_dir_all(&path);
    }
}

/// Create a fresh owner-only (`0700`) per-session disk cache directory `<data>/cache/s/<pid>-<8hex>/`
/// with `npm/`, `sc/`, and `cc/` subdirectories BEFORE sandbox wrapping so Landlock can admit
/// only this single directory.
pub fn make_session_cache_dir(state_dir: &Path) -> std::io::Result<PathBuf> {
    let root = session_cache_root(state_dir);
    std::fs::create_dir_all(&root)?;
    set_mode(&root, 0o700);
    if let Some(cache_root) = root.parent() {
        set_mode(cache_root, 0o755);
    }
    for _ in 0..8 {
        let dir = root.join(format!("{}-{}", std::process::id(), random_hex8()));
        match std::fs::create_dir(&dir) {
            Ok(()) => {
                set_mode(&dir, 0o700);
                for sub in ["npm", "sc", "cc"] {
                    let s = dir.join(sub);
                    std::fs::create_dir_all(&s)?;
                    set_mode(&s, 0o700);
                }
                return Ok(dir);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate unique session cache dir",
    ))
}

/// Apply Always-ON `0.1.2` sandbox-safe Rust/npm/ccache isolation environment variables pointing
/// strictly into `session_cache_dir` (never `/tmp`, never the owner's external `sccache` server
/// or `~/.cache/{sccache,ccache}`).
pub fn apply_sandbox_safe_rust_cache_envs(
    envs: &mut HashMap<String, String>,
    session_cache_dir: &Path,
) {
    // Always override any `~/.cargo/config.toml` `rustc-wrapper = "sccache"` for spawned agents
    // without touching the owner's own terminal builds.
    envs.insert("RUSTC_WRAPPER".to_owned(), String::new());
    envs.insert("CARGO_BUILD_RUSTC_WRAPPER".to_owned(), String::new());
    if !envs.contains_key("npm_config_cache") {
        envs.insert(
            "npm_config_cache".to_owned(),
            session_cache_dir.join("npm").display().to_string(),
        );
    }
    envs.insert(
        "SCCACHE_DIR".to_owned(),
        session_cache_dir.join("sc").display().to_string(),
    );
    envs.insert(
        "CCACHE_DIR".to_owned(),
        session_cache_dir.join("cc").display().to_string(),
    );
    let uds_path = session_cache_dir.join("s.sock");
    let uds_len = uds_path.as_os_str().len();
    if uds_len <= MAX_SCCACHE_UDS_BYTES {
        envs.insert("SCCACHE_SERVER_UDS".to_owned(), uds_path.display().to_string());
        envs.remove("SCCACHE_SERVER_PORT");
    } else {
        // Very long username / path exceeds Linux SUN_LEN (107 B): fall back to a per-session
        // ephemeral loopback port (never default port 4226).
        envs.remove("SCCACHE_SERVER_UDS");
        let port = pick_ephemeral_sccache_port();
        envs.insert("SCCACHE_SERVER_PORT".to_owned(), port.to_string());
    }
}

/// Ephemeral loopback port fallback reached ONLY when the session UDS path exceeds 104 bytes.
/// Note: binding, closing, and handing out the port number carries a small local TOCTOU window
/// (a peer process on the same host could bind that port first); standard usernames always use UDS.
fn pick_ephemeral_sccache_port() -> u16 {
    if let Ok(listener) = std::net::TcpListener::bind("127.0.0.1:0") {
        if let Ok(addr) = listener.local_addr() {
            if addr.port() != 4226 {
                return addr.port();
            }
        }
    }
    // Deterministic non-4226 fallback in unprivileged dynamic range.
    let base = 49152u16;
    let span = 15000u16;
    base + ((std::process::id() as u16) ^ ((crate::now_ms() & 0xffff) as u16)) % span
}

fn sha256_file_hex(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path).ok()?;
    let digest = Sha256::digest(&bytes);
    Some(digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// If `<root>/SHA256SUMS` exists (sealed releases), verify `shims/cargo` is listed and its SHA-256
/// digest matches verbatim. Because `SHA256SUMS` lives alongside `shims/cargo`, this check catches
/// accidental corruption or an incomplete overwrite (not a deliberate attacker who already has write
/// access to the release directory itself — where `agent-chat-host` is equally exposed). Returns
/// `Ok(())` when verified or when no `SHA256SUMS` exists (packaged archives); returns `Err` when
/// `SHA256SUMS` exists and `shims/cargo` is missing or mismatched.
fn verify_shim_against_release_sums(canonical_root: &Path, src: &Path) -> Result<(), &'static str> {
    let sums_path = canonical_root.join("SHA256SUMS");
    if !sums_path.is_file() {
        return Ok(());
    }
    let text = std::fs::read_to_string(&sums_path).map_err(|_| "cannot read SHA256SUMS")?;
    let expected = text.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let rel = parts.next()?.trim_start_matches("./");
        if rel == "shims/cargo" && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            Some(hash.to_ascii_lowercase())
        } else {
            None
        }
    });
    let Some(expected) = expected else {
        return Err("shims/cargo missing from SHA256SUMS");
    };
    let actual = sha256_file_hex(src).ok_or("cannot hash shims/cargo")?;
    if actual != expected {
        return Err("shims/cargo SHA256SUMS mismatch");
    }
    Ok(())
}

/// Option B runtime shim sync: canonicalize `root` (resolving dev `current` symlinks), refuse
/// syncing from a git working tree (unless `PIONEER_ALLOW_WORKTREE_SHIM=1`), verify `shims/cargo`
/// against `SHA256SUMS` when present, and atomically refresh `<data>/cache/shims/cargo` (`0555`).
/// Whenever the source is absent or rejected, removes any stale copy in `<data>/cache/shims/cargo`.
pub fn sync_cache_shims(root: &Path, state_dir: &Path) -> Option<PathBuf> {
    let dst_dir = cache_shims_dir(state_dir);
    let dst = dst_dir.join("cargo");
    let remove_stale = || {
        let _ = std::fs::remove_file(&dst);
    };

    let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    // Never sync a shim from a mutable git working tree where an agent editing the repo could
    // plant `shims/cargo`.
    let allow_wt = std::env::var("PIONEER_ALLOW_WORKTREE_SHIM").ok().as_deref() == Some("1");
    if !allow_wt && canonical_root.join(".git").exists() {
        remove_stale();
        return None;
    }

    let src = canonical_root.join("shims").join("cargo");
    let Ok(meta) = std::fs::symlink_metadata(&src) else {
        remove_stale();
        return None;
    };
    if !meta.file_type().is_file() {
        remove_stale();
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            remove_stale();
            return None;
        }
    }
    if let Err(why) = verify_shim_against_release_sums(&canonical_root, &src) {
        eprintln!("build-queue: refusing shim sync ({why})");
        remove_stale();
        return None;
    }
    if std::fs::create_dir_all(&dst_dir).is_err() {
        return None;
    }
    set_mode(&dst_dir, 0o755);
    if let Some(cache_root) = dst_dir.parent() {
        set_mode(cache_root, 0o755);
    }
    let tmp = dst_dir.join(format!(".cargo.tmp.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    if std::fs::copy(&src, &tmp).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    set_mode(&tmp, 0o555);
    if std::fs::rename(&tmp, &dst).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    set_mode(&dst, 0o555);
    Some(dst_dir)
}

fn is_legacy_tmp_npm_cache_dirname(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("pioneer-npm-cache-")?;
    let mut parts = rest.split('-');
    let pid_s = parts.next()?;
    let ts_s = parts.next()?;
    let seq_s = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if pid_s.is_empty()
        || ts_s.is_empty()
        || seq_s.is_empty()
        || !pid_s.bytes().all(|b| b.is_ascii_digit())
        || !ts_s.bytes().all(|b| b.is_ascii_digit())
        || !seq_s.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    pid_s.parse::<u32>().ok().filter(|&p| p > 1)
}

fn pid_is_alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        pid == std::process::id()
    }
}

/// Safe startup sweep for stale dead-PID session cache folders in BOTH `<data>/cache/s/`
/// and legacy `/tmp/pioneer-npm-cache-*`. Strictly validates directory name regex, verifies
/// real non-symlink directory via `symlink_metadata` (plus UID ownership in `/tmp`), checks
/// `/proc/<pid>` is absent, and removes without following symlinks.
pub fn sweep_stale_session_caches(state_dir: &Path) {
    let disk_root = session_cache_root(state_dir);
    if let Ok(rd) = std::fs::read_dir(&disk_root) {
        for entry in rd.flatten() {
            let name = entry.file_name();
            let name_s = name.to_string_lossy();
            if !crate::sandbox::model::is_valid_session_cache_dirname(&name_s) {
                continue;
            }
            let Some(pid) = name_s.split('-').next().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            if pid_is_alive(pid) {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                continue;
            }
            let _ = std::fs::remove_dir_all(&path);
        }
    }

    // Also sweep legacy `/tmp/pioneer-npm-cache-<pid>-<ms>-<seq>` left by older versions.
    let tmp_dir = std::env::temp_dir();
    #[cfg(unix)]
    let my_uid = unsafe { libc::geteuid() };
    if let Ok(rd) = std::fs::read_dir(&tmp_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name();
            let name_s = name.to_string_lossy();
            let Some(pid) = is_legacy_tmp_npm_cache_dirname(&name_s) else {
                continue;
            };
            if pid_is_alive(pid) {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.uid() != my_uid {
                    continue;
                }
            }
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

/// Send `SIGKILL` to the process group led by `pid` (spawned with `.process_group(0)`).
/// Refuses `pid <= 1` or values that do not fit in `i32` so this can never signal PID `0`
/// (the caller's own group) or `-1` (every process owned by the user). On Linux, calls
/// `libc::killpg` directly instead of shelling out to `kill` (avoiding procps option parsing
/// quirks where `-1xxx` without `--` is misparsed as `-1`).
pub(crate) fn kill_process_group(pid: u32) -> bool {
    let Ok(pgid) = i32::try_from(pid) else {
        return false;
    };
    if pgid <= 1 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `pgid > 1` is a valid positive process group ID; `SIGKILL` has no memory invariants.
        unsafe { libc::killpg(pgid, libc::SIGKILL) == 0 }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        std::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{pgid}")])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(not(unix))]
    {
        let _ = pgid;
        false
    }
}

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use serde_json::Value;
use wire::{AgentKind, AgentRule, SubagentAbout};

use crate::machine::Found;

/// Every agent, in the order New chat offers them, as loaded: the generated list (`agents/src/lib.rs`) with the changes
/// whose flags the Gateway started with applied, once, at `agents:load` (the route,; `main.rs`).
pub use ::agents::LOADED as AGENTS;

/// Every read-only source that is not an agent (Zed's threads), the generated list beside the agents (B8 to B10).
pub use ::agents::SOURCES;

/// The read-only source whose rows are listed in Recent under `key`; `None`: no source's (an agent's, or none).
pub fn source(key: &str) -> Option<&'static source::SourceDef> {
    SOURCES.iter().copied().find(|s| s.key == key)
}

/// The apps that run agents, as the read-only sources declare them, in the list's order (B9: "Live in …").
pub fn source_apps() -> Vec<(&'static str, &'static str)> {
    SOURCES.iter().flat_map(|s| s.apps.iter().copied()).collect()
}

/// The read-only sources as the page is sent them (B8 to B10): each one's Recent source, kind, name and what its rows
/// are called.
pub fn read_only_sources() -> Vec<wire::ReadOnlySource> {
    SOURCES.iter().map(|s| wire::ReadOnlySource { source: s.key.into(), kind: s.kind, name: s.name.into(), called: s.called.into() }).collect()
}

/// Where every agent keeps its records on this machine, from the environment: `$HOME` and each agent's own folder, as
/// its entry declares it (AH-H17, step 6).
pub fn home() -> Home {
    Home::env(&AGENTS)
}

pub fn by_id(id: &str) -> Option<&'static AgentDef> {
    AGENTS.iter().copied().find(|d| d.id == id)
}

/// Whether the entry is offered with these development flags (rule 8): an entry behind a flag that is off is not
/// offered anywhere (New chat, the rail, Settings, the registry, a start), as if it were not in [`AGENTS`].
pub fn offered(d: &AgentDef, flags: &wire::DevFlags) -> bool {
    d.flag().is_none_or(|f| flags.on(f))
}

/// The development flags the agents' own entries declare (B13): the flag an entry is behind (its `agent.toml`'s
/// `flag`) and the flags of its changes the owner sees (its `changes`, the route), each once, in the list's
/// order, and no other (an agent's behaviour is switched by no other flag, and only at the list's load: the standard
/// the editor's guard, check 3). They are its entry's, never in the shared list (`wire:devflags:KNOWN`); the
/// Gateway knows them from here.
pub fn entry_flags() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    // The list as written: these are read before the list is loaded (they decide which flags are on), and are the
    // same in both.
    for f in ::agents::AGENTS.iter().flat_map(|d| d.flag().into_iter().chain(d.change_flags())) {
        if !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

/// Entry-level flags declared by built-in agent manifests (`flag = "..."`) that graduate ON by default
/// on clean installs when `PIONEER_CHAT_DEV_FLAGS` is unset (excluding experimental per-agent `changes` flags).
pub fn default_on_entry_flags() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for f in ::agents::AGENTS.iter().filter_map(|d| d.flag()) {
        if !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

/// Loads the agents' list once, with the flags the Gateway started with (`agents::load`, the one seam where an entry's
/// changes are picked: the route). `Err` in words when the list was read before: it stays as written.
pub fn load_list(flags: &wire::DevFlags) -> Result<(), String> {
    ::agents::load(|f| flags.on(f))
}

/// The flags `names` turns on, the agents' own flags known too ([`entry_flags`]); names that are no flag are ignored.
pub fn dev_flags<'a>(names: impl IntoIterator<Item = &'a str>) -> wire::DevFlags {
    wire::DevFlags::parse_with(names, &entry_flags()).0
}

/// Every flag on, the agents' own too: the checks of every entry (never a running instance's set).
pub fn all_flags() -> wire::DevFlags {
    wire::DevFlags::all_with(&entry_flags())
}

/// The words a chat of an agent that is turned off says when it is opened, prompted or forked.
pub const TURNED_OFF: &str = "this agent is turned off";

/// The entry for a kind of agent (the first, for our harness's two): its records, probes and look
/// are the kind's.
pub fn of_kind(kind: AgentKind) -> Option<&'static AgentDef> {
    AGENTS.iter().copied().find(|d| d.kind == kind)
}

/// The words a saved chat says when no entry has its agent any more (audit, 8): it is listed and reads, read-only,
/// never started or continued; its files and its memory are untouched.
pub const REMOVED: &str = "agent removed";

/// Whether a conversation of `def` found on the machine can be brought in and continued here: its past
/// conversations' slot says so; with `agent-acp-first` on (step 8), once it has listed over ACP, whether it loads one
/// (`loadSession`), so an agent with no reader of its own (Antigravity) brings in the chats made in its own app.
pub fn brings_in(g: &SlotGuard, def: &AgentDef) -> bool {
    g.first(def, || def.sessions.as_ref().is_some_and(|s| s.bring_in), |l, _| l.loads)
}

/// Whether the Gateway brings `def`'s chats in from elsewhere (listing them in the rail, starting a probe before it opens
/// one): its reader's setting.
pub fn brings_in_here(_g: &SlotGuard, def: &AgentDef) -> bool {
    def.sessions.as_ref().is_some_and(|x| x.bring_in)
}

/// One entry per kind: who scans records and probes processes (our harness's two agents share).
pub fn families() -> impl Iterator<Item = &'static AgentDef> {
    let mut seen = HashSet::new();
    AGENTS.iter().copied().filter(move |d| seen.insert(d.kind))
}

/// What the page reads from the registry: its look and its media.
pub fn look(def: &AgentDef) -> wire::AgentLook {
    let l = def.look;
    wire::AgentLook { name: l.name.into(), short: l.short.into(), icon: l.icon.into(), colour: l.colour.into(), hex: l.hex.into(), path: String::new() }
}

/// What the page draws an agent from (step 3, Plugin principles 1): its icon's path data, its image limit, whether it
/// shows pages, its memory label.
pub fn look_from_entry(def: &AgentDef, entry: &mut wire::AgentEntry) {
    if let Some(l) = entry.look.as_mut() {
        l.path = def.look.path.into();
    }
    if let Some(m) = entry.media.as_mut() {
        m.image_limit = def.media.image_limit.map(|n| n as u64);
    }
    entry.shows_pages = def.quirks.shows_pages;
    entry.mcp_bounded_approval = def.quirks.mcp_bounded_approval;
    entry.memory_label = def.memory.label().map(str::to_owned);
}

/// What the page reads from the entry (step 6): the key of its permission-request extension.
pub fn branches_for_page(def: &AgentDef, entry: &mut wire::AgentEntry) {
    entry.permission_meta = def.permission_meta.map(str::to_owned);
}

/// What the page reads from the entry (B14): the opening of its older page reference, read in its own chats' replies
/// only.
pub fn pages_for_page(def: &AgentDef, entry: &mut wire::AgentEntry) {
    entry.page_marker = def.page_marker.filter(|_| def.quirks.shows_pages).map(str::to_owned);
}

/// What the page reads from the entry (Settings › Memory): how its chats reach the memory, as the entry declares
/// ([`crate::memory::capture_of`]).
pub fn capture_for_page(def: &AgentDef, entry: &mut wire::AgentEntry, _flags: &wire::DevFlags) {
    entry.memory_capture = crate::memory::capture_of(true, def).map(|c| match c {
        Capture::OwnFiles { .. } => wire::MemoryCapture::OwnFiles,
        Capture::Record { .. } => wire::MemoryCapture::Record,
    });
}

/// How the sources that are not agents are shown (Zed's threads, its own drawing).
pub fn source_looks() -> Vec<wire::SourceLook> {
    SOURCES
        .iter()
        .map(|s| {
            let l = s.look;
            wire::SourceLook {
                kind: s.kind,
                look: wire::AgentLook { name: l.name.into(), short: l.short.into(), icon: l.icon.into(), colour: l.colour.into(), hex: l.hex.into(), path: l.path.into() },
            }
        })
        .collect()
}

pub fn rules_here(def: &AgentDef) -> wire::RulesHere {
    let h = def.rules.here();
    wire::RulesHere {
        source: h.source.into(),
        none: h.none.into(),
        some: h.some.into(),
        every_folder: h.every_folder,
        shared: h.shared,
        shared_title: h.shared_title.into(),
    }
}

pub fn sessions(def: &AgentDef) -> Option<wire::SessionsInfo> {
    let s = def.sessions.as_ref()?;
    Some(wire::SessionsInfo { source: s.source.into(), label: s.label.into(), bring_in: s.bring_in })
}

pub fn media(def: &AgentDef) -> wire::MediaCaps {
    wire::MediaCaps { images: def.media.images, files: def.media.files, blobs: def.media.blobs, image_limit: None }
}

/// A folder's placeholder in [`describe_all`]: `$` and its name in capitals, `-` as `_`.
fn placeholder(name: Option<&str>) -> String {
    format!("${}", name.unwrap_or_default().to_uppercase().replace('-', "_"))
}

/// Every entry as data, for the conformance checks generated from them: what each slot
/// holds, so a check can lay out invented records and know what to expect.
pub fn describe_all() -> Value {
    let all: Vec<Value> = AGENTS
        .iter()
        .map(|d| {
            serde_json::json!({
                "id": d.id,
                "kind": d.kind.key(),
                "label": d.label,
                // Its program's folder as a placeholder named for the folder its entry names (`$PROGRAM_FOLDER`).
                "argv": d.launch_argv(Path::new(&placeholder(d.start_folders.program.or_else(|| AGENTS.iter().find_map(|a| a.start_folders.program))))),
                "per_folder": d.launch.per_folder.is_some(),
                // How the registry starts it, in full (checks/acp_matrix.py starts each agent from this): the
                // folder's arguments with placeholders, and how the person's own agent is given: in its adapter's
                // variable (`env`), or as the program itself (`in_argv`: it replaces `argv[0]`).
                "launch": {
                    "per_folder_args": d.launch.per_folder.map(|f| f(&LaunchCtx {
                        folder: "$FOLDER",
                        mode: "$MODE".into(),
                        review_dir: Path::new("$REVIEW_DIR"),
                        session_dir: Path::new("$SESSION_DIR"),
                    })),
                    "own": d.own.as_ref().map(|o| serde_json::json!({
                        "program": o.program,
                        "setting": o.setting,
                        "env": match o.hand { own::Hand::Env(v) => Some(v), own::Hand::Program => None },
                        "in_argv": o.hand == own::Hand::Program,
                        "extra_env": o.extra_env.iter().map(|(k, v)| (k.to_string(), Value::String(v.to_string()))).collect::<serde_json::Map<_, _>>(),
                        "minimum": d.pin().map(|p| p.minimum.clone()).unwrap_or_default(),
                    })),
                },
                // The development flag it is behind (rule 8), if any: a check host turns it on to check the entry.
                "flag": d.flag(),
                "source": d.launch_source(),
                "steering": matches!(d.steering, Offered::Yes(_)),
                "media": media(d),
                "sessions": sessions(d),
                "history": d.history.is_some(),
                "subagents": d.subagents.as_ref().map(|s| serde_json::json!({"keyed": s.key.is_some()})),
                "fork": d.fork.as_ref().map(|f| serde_json::json!({"then_load": f.then_load})),
                "elsewhere": d.elsewhere.as_ref().map(|e| serde_json::json!({"runs": e.run_row.is_some()})),
                "rules": match &d.rules {
                    RulesSource::Host(..) => serde_json::json!({"host": true}),
                    RulesSource::Files { prefix, revoke, .. } => serde_json::json!({"prefix": prefix, "revoke": revoke.is_some()}),
                },
                "memory": serde_json::json!({ "route": d.memory.route(), "label": d.memory.label() }),
                // The folders its entry names (B15) and the checkout it runs from: what a release ships and builds in
                // (deploy/release and deploy/archive read these with `release-reads-agent-entries`, B16).
                "start_folders": {"program": d.start_folders.program, "sessions": d.start_folders.sessions, "review": d.start_folders.review},
                "checkout": d.checkout.map(|c| serde_json::json!({"option": c.option, "build_var": c.build_var, "built_in": c.built_in})),
                "look": look(d),
                "contract": contract(d),
            })
        })
        .collect();
    Value::Array(all)
}

// ---- The features' way in: each asks the entry, never which agent it is ----
//
// Each call into an agent's slot goes through the guard's one seam, `SlotGuard::call` (step 4, behind
// `agent-slots-guarded`): off, called here as before; on, a fault gives what the agent gives when it has nothing.
// Where a slot has an answer-shaped form (step 5, behind `agent-slots-general`), `SlotGuard::shaped` chooses today's
// reader or it, in each call below and nowhere else. Every call that hands a reader a home hands it `SlotGuard::home`'s
// (step 6, behind `agent-slots-branches`): the whole home, or only that agent's own folder.

/// A conversation's own file (`None`: this agent has none). Memory's: the file its client is given, whose send lock the
/// agent's entry keys (`memory.rs`, step 6), read the same with `agent-slots-general` on or off.
pub fn history_file(g: &SlotGuard, kind: AgentKind, home: &Home, id: &str, found: Option<&Found>) -> Option<PathBuf> {
    let d = of_kind(kind)?;
    let file = d.history.as_ref()?.file;
    let (home, id, found) = (g.home(d, home), id.to_owned(), found.cloned());
    g.call(d, Slot::History, move || file(&home, &id, found.as_ref())).ok().flatten()
}

/// Where a conversation's history is, opened at `from`, to be followed without starting it (`None`: this agent has
/// none to read yet).
pub fn history_place(g: &SlotGuard, kind: AgentKind, home: &Home, id: &str, found: Option<&Found>, from: history::From) -> Option<crate::mirror::Place> {
    let d = of_kind(kind)?;
    let open = d.history.as_ref()?.open;
    let (home, id, found) = (g.home(d, home), id.to_owned(), found.cloned());
    let at = g.call(d, Slot::History, move || open(&home, &id, found.as_ref(), from)).ok().flatten()?;
    Some(crate::mirror::Place { path: at.source, offset: at.offset, here: false, open_turn: at.open_turn })
}

/// A sub-agent answered whole (step 5): its key, title and task, and where its events start.
fn child(g: &SlotGuard, d: &'static AgentDef, home: &Home, parent: &str, name: &str) -> Option<history::Child> {
    let child = d.subagents.as_ref()?.child;
    let (home, parent, name) = (g.home(d, home), parent.to_owned(), name.to_owned());
    g.call(d, Slot::Subagents, move || child(&home, &parent, &name)).ok().flatten()
}

/// A finished sub-agent's own record: where its events start.
pub fn subagent_file(g: &SlotGuard, kind: AgentKind, home: &Home, parent: &str, child_id: &str) -> Option<PathBuf> {
    let d = of_kind(kind)?;
    let _ = d.subagents.as_ref()?;
    child(g, d, home, parent, child_id).map(|c| c.at.source)
}

/// A finished sub-agent's events, read without starting it through its guarded stream.
pub fn subagent_events(g: &SlotGuard, kind: AgentKind, home: &Home, parent: &str, child_id: &str) -> Vec<crate::mirror::Ev> {
    subagent_events_in(g, kind, home, parent, child_id, &crate::mirror::SubPlaces::default())
}

/// [`subagent_events`] going on from the place `subs` kept for the sub-agent's record (C5): a second
/// open reads only what was appended since.
pub fn subagent_events_in(g: &SlotGuard, kind: AgentKind, home: &Home, parent: &str, child_id: &str, subs: &crate::mirror::SubPlaces) -> Vec<crate::mirror::Ev> {
    let Some(d) = of_kind(kind) else { return Vec::new() };
    let Some(s) = d.subagents.as_ref() else { return Vec::new() };
    let Some(c) = child(g, d, home, parent, child_id) else { return Vec::new() };
    let follow = s.follow;
    subs.read(kind, c.at, |at| {
        let (from, back) = (at.clone(), at.clone());
        let got = g.follow(d, Slot::Subagents, move || follow(from));
        let next = got.at().cloned();
        (got.events(), next.unwrap_or(back))
    })
}

/// A finished sub-agent's title and task, from its parent's entry.
pub fn subagent_about(g: &SlotGuard, kind: AgentKind, home: &Home, parent: &str, child_id: &str) -> Option<SubagentAbout> {
    let d = of_kind(kind)?;
    let _ = d.subagents.as_ref()?;
    child(g, d, home, parent, child_id)?.about
}

/// The one name of a sub-agent however it was named (`None`: the agent names each once). Its key slot, through the
/// guard: never the whole child. The key comes from the sub-agent's own small files, never its parent's conversation.
pub fn subagent_key(g: &SlotGuard, kind: AgentKind, home: &Home, parent: &str, child_id: &str) -> Option<String> {
    let d = of_kind(kind)?;
    let key = d.subagents.as_ref()?.key?;
    let (home, parent, child) = (g.home(d, home), parent.to_owned(), child_id.to_owned());
    g.call(d, Slot::Subagents, move || key(&home, &parent, &child)).ok().flatten()
}

/// What runs elsewhere now, for every agent that can tell; `Err` (why): it couldn't, so every one of
/// its conversations is held as open elsewhere (fails closed).
pub fn elsewhere(g: &SlotGuard, home: &Home) -> HashMap<AgentKind, Result<Elsewhere, String>> {
    // The apps that run agents are the read-only sources' (B9), asked before each agent's own words.
    let procs = std::sync::Arc::new(Procs { apps: source_apps(), ..Procs::now() });
    families()
        .filter_map(|d| {
            let probe = d.elsewhere.as_ref()?.checked;
            let (procs, home) = (procs.clone(), g.home(d, home));
            Some((d.kind, g.elsewhere(d, move || probe(&procs, &home))))
        })
        .collect()
}

/// Every "always" answer that holds in `folder`, from every agent that keeps its own (Claude's,
/// then Codex's, as before).
pub fn rules(g: &SlotGuard, home: &Home, folder: &Path) -> Vec<AgentRule> {
    families()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .filter_map(|d| match &d.rules {
            RulesSource::Files { read, .. } => {
                let (read, home, folder) = (*read, g.home(d, home), folder.to_path_buf());
                Some(g.call(d, Slot::Rules, move || read(&home, &folder)).unwrap_or_default())
            }
            RulesSource::Host(..) => None,
        })
        .flatten()
        .collect()
}

/// Settings › Agents' lines for an entry (`contract_signed`, which asks its start and its sign-in), through the guard;
/// a fault gives each line "not read". Its "Signed in" line is what the agent answered over ACP (step 7).
pub fn contract_of(g: &SlotGuard, def: &'static AgentDef) -> Vec<wire::SlotLine> {
    let not_read = |_| Slot::ALL.iter().map(|s| wire::SlotLine { slot: s.key().into(), name: s.name().into(), offered: false, says: "not read".into(), fault: None }).collect();
    let acp = g.sign_in(def);
    let out = acp.as_ref().filter(|s| !s.signed_in).map(|s| s.how.clone());
    let mut lines = g.call(def, Slot::State, move || agent_slots::contract_signed(def, || acp)).unwrap_or_else(not_read);
    // Not signed in: with the sign-in methods it named over ACP.
    if let (Some(how), Some(line)) = (out, lines.iter_mut().find(|l| l.slot == Slot::State.key())) {
        line.says = not_signed_in(g, def, &how);
    }
    lines
}

/// Its "Signed in" line when it is not signed in, with `how` its command: and, where it named its sign-in methods over
/// ACP (step 7), those.
pub fn not_signed_in(g: &SlotGuard, def: &AgentDef, how: &str) -> String {
    let methods = g.methods(def);
    if methods.is_empty() { format!("not signed in: run `{how}`") } else { format!("not signed in: run `{how}` (it offers: {})", methods.join(", ")) }
}

/// Its sign-in: what it answered over ACP (step 7); its files are not read.
pub fn state_of(g: &SlotGuard, def: &AgentDef) -> Option<wire::SignIn> {
    g.sign_in(def)
}

/// Its modes known before a chat, through the guard (a fault: none known).
pub fn modes_of(g: &SlotGuard, def: &AgentDef) -> Vec<wire::ModeInfo> {
    g.call(def, Slot::Start, def.modes).unwrap_or_default()
}

/// The agent that keeps a rule in its own files, by the rule's id (its entry's prefix: `claude:`, `codex:`); `None`: a
/// rule this app keeps.
pub fn rules_owner(id: &str) -> Option<&'static AgentDef> {
    families().find(|d| matches!(&d.rules, RulesSource::Files { prefix, .. } if id.starts_with(prefix)))
}

/// Where the Gateway keeps the folders an entry may name ([`StartFolders`]): the app's own folder (`app`: a release's
/// root, or the working tree), this instance's state folder, and its review folder in it (where Review changes reads).
pub fn folders_at(app: &Path, state: &Path) -> FoldersAt {
    FoldersAt { app: app.to_path_buf(), state: state.to_path_buf(), review: state.join("review") }
}

/// The folders `def`'s start is handed, found in `at`: only the ones its own entry names ([`StartFolders::find`]),
/// none for an entry that names none. Every start's folders come from here, and nowhere else (B15).
pub fn start_folders(def: &AgentDef, at: &FoldersAt) -> GivenFolders {
    def.start_folders.find(at)
}

/// The Gateway's own option naming the checkout agents run from, and the checkout its build names (their entries'
/// [`Checkout`]: `option`, `built_in`; B15); `None`: no agent runs from one.
pub fn checkout_option() -> Option<(&'static str, Option<&'static str>)> {
    // The list as written: the Gateway's own options are read before its flags, so before the list is loaded.
    ::agents::AGENTS.iter().find_map(|d| d.checkout).map(|c| (c.option, c.built_in))
}

/// The Gateway's start-up line for the agents that run from a checkout (their entries' `checkout`: our harness's),
/// offered only with the development flag (`dev`), from `repo`; `None`: no agent runs from one.
pub fn checkout_line(dev: bool, repo: &Path) -> Option<String> {
    let from: Vec<&AgentDef> = AGENTS.iter().copied().filter(|d| d.checkout.is_some()).collect();
    let c = from.first()?.checkout?;
    let names = from.iter().map(|d| d.label).collect::<Vec<_>>().join(" and ");
    Some(format!(
        "{}: {}",
        c.called,
        if dev { format!("on (--dev; checkout {})", if repo.as_os_str().is_empty() { "none configured".into() } else { repo.display().to_string() }) } else { format!("off (no --dev): {names} are not offered") }
    ))
}

/// Take one rule out of the file its agent keeps it in. Returns whether it was found.
pub fn revoke(id: &str) -> Result<bool, String> {
    for d in families() {
        if let RulesSource::Files { prefix, revoke, .. } = &d.rules {
            if id.starts_with(prefix) {
                return match revoke {
                    Some(r) => r(id),
                    None => Err(format!("revoke it in {} itself", d.look.name)),
                };
            }
        }
    }
    Ok(false)
}


#[cfg(test)]
mod tests {
    use super::*;

    /// Every entry declares every slot: filled, or not offered in words, for this interface (`agent_slots::INTERFACE`);
    /// ids are unique; each kind's records are scanned once.
    #[test]
    fn every_entry_declares_every_slot_and_says_what_it_lacks() {
        let mut ids = HashSet::new();
        for d in AGENTS {
            assert!(ids.insert(d.id), "{} is declared twice", d.id);
            // Every slot in Slot::ALL's order, each filled or said in words; written for this interface (step 2); its own
            // id, label, look and program.
            if let Err(e) = declares_every_slot(d) {
                panic!("{e}");
            }
        }
        assert_eq!(families().count(), 5);
        assert!(by_id("codex").is_some_and(|d| d.kind.key() == "codex"));
        // zed-threads removed before 0.1.0: no read-only sources ship.
        assert!(SOURCES.is_empty());
        assert!(source("zed").is_none() && source("codex").is_none() && source_apps().is_empty());
        assert!(read_only_sources().is_empty());
        // A kind no entry declares any more (a removed agent): no entry, never a panic.
        assert!(of_kind(AgentKind::read("gone")).is_none());
    }

    /// Fork a chat: Claude and Codex natively (each open at once), our
    /// harness's two by a copy of their saved record; Antigravity offers no `session/fork`, so Fork shows
    /// dimmed with its words; Settings says how.
    #[test]
    fn every_agent_forks_and_says_how() {
        let forks: Vec<(&str, Option<bool>)> = AGENTS.iter().map(|d| (d.id, d.fork.as_ref().map(|f| f.then_load))).collect();
        assert_eq!(forks, vec![("harness/builder", Some(false)), ("harness/agent1", Some(false)), ("codex", Some(false)), ("claude", Some(false)), ("antigravity", None), ("opencode", None)]);
        for d in AGENTS {
            let l = contract(d).into_iter().find(|l| l.slot == "fork").unwrap();
            assert!(l.offered == d.fork.is_some() && l.says.contains("fork"), "{}: {}", d.id, l.says);
        }
    }

    /// Rewind a chat: Claude and Codex by the id of the message before (their adapters' fork
    /// point), our harness's two by the turns before; Settings says how.
    #[test]
    fn every_agent_rewinds_and_says_how() {
        let r: Vec<(&str, Option<RewindPoint>)> = AGENTS.iter().map(|d| (d.id, d.rewind.as_ref().map(|r| r.point))).collect();
        assert_eq!(r, vec![
            ("harness/builder", Some(RewindPoint::TurnsBefore)),
            ("harness/agent1", Some(RewindPoint::TurnsBefore)),
            ("codex", Some(RewindPoint::LastMessageBefore)),
            ("claude", Some(RewindPoint::LastMessageBefore)),
            ("antigravity", None),
            ("opencode", None),
        ]);
        for d in AGENTS {
            let l = contract(d).into_iter().find(|l| l.slot == "rewind").unwrap();
            assert!(l.offered == d.rewind.is_some() && l.says.contains("rewind"), "{}: {}", d.id, l.says);
        }
    }

    /// Every agent is captured by this app (the only sender), labelled with its agent;
    /// the labels are the ones the store already holds conversations under.
    #[test]
    fn every_agent_is_captured_with_its_label() {
        let routes: Vec<(&str, &str, Option<&str>)> = AGENTS.iter().map(|d| (d.id, d.memory.route(), d.memory.label())).collect();
        assert_eq!(routes, vec![
            ("harness/builder", "this app", Some("pioneer")),
            ("harness/agent1", "this app", Some("pioneer")),
            ("codex", "this app", Some("codex")),
            ("claude", "this app", Some("claude-code")),
            ("antigravity", "this app", Some("pioneer")),
            ("opencode", "this app", Some("pioneer")),
        ]);
    }

    /// `agents-declare-route-and-label` (B3, B19): each entry declares its route and its label, and with the flag on the
    /// Gateway's route for every agent is the one it worked out from the entry's shape before; only Antigravity's label
    /// is its own name (which uses only where memory's client takes it), and our harness's stays `pioneer` because
    /// it says so, not because of the `/` in its id.
    #[test]
    fn every_entry_declares_its_route_and_label() {
        use crate::memory::{capture_of, open_name};
        let declared: Vec<(&str, Option<Capture>)> = AGENTS.iter().map(|d| (d.id, d.memory_keys.capture)).collect();
        assert_eq!(declared, vec![
            ("harness/builder", Some(Capture::Record { label: "pioneer", called: "harness chat" })),
            ("harness/agent1", Some(Capture::Record { label: "pioneer", called: "harness chat" })),
            ("codex", Some(Capture::OwnFiles { label: "codex" })),
            ("claude", Some(Capture::OwnFiles { label: "claude-code" })),
            ("antigravity", Some(Capture::Record { label: "antigravity", called: "Antigravity chat" })),
            ("opencode", Some(Capture::Record { label: "opencode", called: "OpenCode chat" })),
        ]);
        for d in AGENTS {
            let (on, off) = (capture_of(true, d), capture_of(false, d));
            assert_eq!(on.map(|c| c.from_record()), off.map(|c| c.from_record()), "{}: the same route on and off", d.id);
            if let Some(Capture::OwnFiles { label }) = on {
                assert_eq!(off, Some(Capture::OwnFiles { label }), "{}: the same label for its own files", d.id);
            }
            // A chat sent from this app's record: the name its spool post goes under where the client takes agents'
            // names, the same on and off. (An agent memory reads the own files of has no spool post; off, its id still
            // read as a name, `claude`; on, it declares none.)
            if on.is_some_and(|c| c.from_record()) {
                assert_eq!(open_name(true, d.id), open_name(false, d.id), "{}", d.id);
            } else {
                assert_eq!(open_name(true, d.id), None, "{}", d.id);
            }
        }
        assert_eq!(open_name(true, "antigravity"), Some("antigravity"));
        assert_eq!(open_name(true, "opencode"), Some("opencode"));
        assert_eq!(open_name(true, "harness/builder"), None);
        // An agent no entry has (a removed one's chats): on, no name of its own; BASE declares none: not captured.
        assert_eq!(open_name(true, "gone"), None);
        assert_eq!(capture_of(true, &AgentDef::BASE), None);
        assert_eq!(capture_of(false, &AgentDef::BASE), None);
        // Memory's report words: each chat's own with the flag on; off, the first entry's for all, as before.
        let c = wire::MemoryCaughtUp { pieces: 3, caught_up: 3, ..Default::default() };
        assert!(crate::memory::caught_up_lines(&c, "s", true).contains("  3 pieces (Claude and Codex conversations on disk, their sub-agents and side files, harness chats and Antigravity chats and OpenCode chats): 3 in, 0 not\n"));
    }

    /// Step 6 (`agent-slots-branches`): every place the Gateway named an agent is answered by the entries, with the
    /// same answer as before, word for word (the words below are what the Gateway's own code said until step 6).
    #[test]
    fn the_entries_answer_what_the_gateway_named() {
        use std::path::Path;
        // AH-H17: each agent's own folder, by its variable, else under $HOME.
        let h = Home::with_vars(&AGENTS, |k| (k == "HOME").then(|| PathBuf::from("/h")));
        assert_eq!(h.folders, vec![("CODEX_HOME", PathBuf::from("/h/.codex")), ("CLAUDE_CONFIG_DIR", PathBuf::from("/h/.claude"))]);
        // AH-H22: a harness chat's store id; every other chat goes under its own id.
        let ids: Vec<(&str, Option<String>)> = AGENTS.iter().map(|d| (d.id, d.memory_keys.store_id.map(|f| f(d.id, "3f2a")))).collect();
        assert_eq!(ids, vec![
            ("harness/builder", Some("builder__chat-3f2a".into())),
            ("harness/agent1", Some("agent1__chat-3f2a".into())),
            ("codex", None),
            ("claude", None),
            ("antigravity", None),
            ("opencode", None),
        ]);
        // Whether a steer takes attachments: Claude's and Codex's.
        let steer: Vec<&str> = AGENTS.iter().filter(|d| d.steer_attachments).map(|d| d.id).collect();
        assert_eq!(steer, ["codex", "claude"]);
        // Our harness left out without --dev; its settings and their words.
        let from: Vec<&str> = AGENTS.iter().filter(|d| d.checkout.is_some()).map(|d| d.id).collect();
        assert_eq!(from, ["harness/builder", "harness/agent1"]);
        let c = by_id("harness/builder").unwrap().checkout.unwrap();
        assert_eq!((c.settings, c.settings_say.replace("{id}", "builder"), crate::confirm::service_words(&Value::Null, c.unset)), ("harness.agents.", "Our harness's agent builder".into(), "not set (harness.toml's)".into()));
        assert_eq!(checkout_line(false, Path::new("")).as_deref(), Some("native harness: off (no --dev): builder and agent1 are not offered"));
        assert_eq!(checkout_line(true, Path::new("")).as_deref(), Some("native harness: on (--dev; checkout none configured)"));
        assert_eq!(checkout_line(true, Path::new("/r")).as_deref(), Some("native harness: on (--dev; checkout /r)"));
        // The `_meta.harness` extension; Claude Code's own copies; Codex's pages and its "in use" words.
        assert_eq!(AGENTS.iter().filter_map(|d| d.permission_meta).collect::<Vec<_>>(), ["harness", "harness"]);
        assert_eq!(crate::branches::made_by(Path::new("/r/.claude/worktrees/x")).as_deref(), Some("Claude Code"));
        assert_eq!(crate::branches::made_by(Path::new("/r/x")), None);
        assert_eq!(AGENTS.iter().filter_map(|d| d.quirks.pages).collect::<Vec<_>>(), [".codex/visualizations"]);
        assert_eq!(crate::vis::shower(&crate::vis::Shows::of(by_id("codex"))), "Codex");
        let in_use: Vec<(&str, &[&str])> = AGENTS.iter().filter_map(|d| d.in_use).map(|u| (u.app, u.says)).collect();
        assert_eq!(in_use, vec![("another Codex app", &["thread_active_writer", "in use by another Codex"][..])]);
        // Revoke's words: whose kept answer, by its id.
        assert_eq!(rules_owner("claude:/f:allow:x").map(|d| d.look.name), Some("Claude"));
        assert_eq!(rules_owner("codex:/r:x").map(|d| d.look.name), Some("Codex"));
        assert!(rules_owner("r1").is_none());
        // A harness talk's Recent row while it runs; any other agent's says "Live in …".
        let mut f = crate::machine::Found {
            id: "run:1".into(), kind: AgentKind::of("harness"), source: "harness-cli", title: String::new(), cwd: PathBuf::from("/"), updated: 0,
            resumable: false, note: None, open_elsewhere: true, elsewhere: Some("the terminal".into()), path: None, terminal: None, ran_in: None,
        };
        assert_eq!(crate::machine::row(&f).note.as_deref(), Some("running in the terminal; its record appears here when it ends"));
        f.source = "codex";
        f.elsewhere = Some("Codex".into());
        assert_eq!(crate::machine::row(&f).note.as_deref(), Some("Live in Codex — Start here once it lets go"));
        // Memory's words for what it checks and for a chat this app sends.
        let c = wire::MemoryCaughtUp { pieces: 3, caught_up: 3, ..Default::default() };
        assert!(crate::memory::caught_up_lines(&c, "s", false).contains("  3 pieces (Claude and Codex conversations on disk, their sub-agents and side files, harness chats): 3 in, 0 not\n"));
        let called: Vec<&str> = AGENTS.iter().map(|d| d.memory_keys.called).collect();
        assert_eq!(called, ["harness chat", "harness chat", "", "", "harness chat", "harness chat"]);
    }

    #[test]
    fn kill_process_group_refuses_unsafe_pids() {
        assert!(!kill_process_group(0));
        assert!(!kill_process_group(1));
        assert!(!kill_process_group(u32::MAX));
        assert!(!kill_process_group((i32::MAX as u32) + 1));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn kill_process_group_terminates_child_and_grandchild_without_hitting_caller() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let mut cmd = Command::new("/bin/sh");
        cmd.process_group(0)
            .args(["-c", "sleep 30 & echo $!; wait"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().expect("spawn test process group");
        let stdout = child.stdout.take().expect("child stdout");
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).expect("read grandchild pid");
        let grandchild_pid: i32 = line.trim().parse().expect("parse grandchild pid");
        assert!(grandchild_pid > 1, "unexpected grandchild pid: {grandchild_pid}");
        // SAFETY: signal 0 checks process existence without delivering a signal.
        assert_eq!(unsafe { libc::kill(grandchild_pid, 0) }, 0, "grandchild should be alive before killpg");

        assert!(kill_process_group(child.id()), "kill_process_group should succeed for live child group");
        let status = child.wait().expect("reap child");
        assert!(!status.success(), "child should have been killed by SIGKILL");

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut grandchild_dead = false;
        while Instant::now() < deadline {
            // SAFETY: signal 0 checks process existence without delivering a signal.
            if unsafe { libc::kill(grandchild_pid, 0) } != 0 {
                grandchild_dead = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(grandchild_dead, "grandchild {grandchild_pid} should be dead after kill_process_group");
    }

    #[test]
    fn host_sources_never_shell_out_to_bare_kill_command() {
        const NEEDLE: &str = concat!("Command::new(", "\"kill\"", ")");

        fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("read host/src dir").flatten() {
                let p = entry.path();
                if p.is_dir() {
                    collect_rs(&p, out);
                } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                    out.push(p);
                }
            }
        }

        let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        collect_rs(&src_root, &mut files);
        assert!(!files.is_empty());

        for path in files {
            let rel = path.strip_prefix(&src_root).unwrap().to_string_lossy().replace('\\', "/");
            let text = std::fs::read_to_string(&path).expect("read rust source");
            if !text.contains(NEEDLE) {
                continue;
            }
            assert_eq!(
                rel,
                "agent/mod.rs",
                "unexpected Command::new(\"kill\") in host/src/{rel}; use agent::kill_process_group instead"
            );
            // In `agent/mod.rs`, any non-Linux fallback MUST sit behind `#[cfg(all(unix, not(target_os = "linux")))]`
            // and MUST pass `"--"` before the negative process-group argument.
            assert!(
                text.contains(r#"#[cfg(all(unix, not(target_os = "linux")))]"#),
                "non-Linux fallback in agent/mod.rs must never compile on Linux"
            );
            for (idx, line) in text.lines().enumerate() {
                if line.contains(NEEDLE) {
                    let window: String = text.lines().skip(idx).take(3).collect::<Vec<_>>().join(" ");
                    assert!(
                        window.contains("\"--\""),
                        "kill fallback at agent/mod.rs:{} must pass \"--\" before -pgid: {window}",
                        idx + 1
                    );
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn wrap_with_nice_lowers_spawned_child_priority_and_sets_cargo_jobs_default() {
        let parent_out = std::process::Command::new("/bin/sh")
            .args(["-c", "ps -o ni= -p $$"])
            .output()
            .expect("query parent nice");
        assert!(parent_out.status.success());
        let parent_ni: i32 = String::from_utf8_lossy(&parent_out.stdout)
            .trim()
            .parse()
            .expect("parse parent nice");

        let (prog, args) = wrap_with_nice(
            "/bin/sh",
            vec!["-c".into(), "ps -o ni= -p $$".into()],
            AGENT_CHILD_NICE_INCREMENT,
        );
        let child_out = std::process::Command::new(&prog)
            .args(&args)
            .output()
            .expect("spawn nice child");
        assert!(child_out.status.success(), "stderr={}", String::from_utf8_lossy(&child_out.stderr));
        let child_ni: i32 = String::from_utf8_lossy(&child_out.stdout)
            .trim()
            .parse()
            .expect("parse child nice");
        let expected = (parent_ni + AGENT_CHILD_NICE_INCREMENT).min(19);
        assert_eq!(child_ni, expected, "parent_ni={parent_ni} child_ni={child_ni}");

        assert_eq!(resolve_default_cargo_build_jobs(None, 2), "1");
        assert_eq!(resolve_default_cargo_build_jobs(None, 4), "2");
        assert_eq!(resolve_default_cargo_build_jobs(None, 16), "6");
        assert_eq!(resolve_default_cargo_build_jobs(Some("4"), 16), "4");
        // Reject malformed or zero override values and fall back safely to the core-scaled default.
        assert_eq!(resolve_default_cargo_build_jobs(Some("0"), 16), "6");
        assert_eq!(resolve_default_cargo_build_jobs(Some("abc"), 16), "6");
        assert_eq!(resolve_default_cargo_build_jobs(Some("-2"), 16), "6");

        let mut envs = HashMap::new();
        envs.insert("CARGO_BUILD_JOBS".into(), "3".into());
        ensure_default_cargo_build_jobs(&mut envs);
        assert_eq!(envs.get("CARGO_BUILD_JOBS").map(String::as_str), Some("3"));
    }

    #[test]
    fn sandbox_safe_rust_cache_envs_and_sun_len_fallback_with_32char_username() {
        // 1. Standard packaged & dev paths with a 32-char username + 7-digit PID.
        let user32 = "a".repeat(32);
        let packaged = PathBuf::from(format!("/home/{user32}/.pioneer/data/cache/s/4194304-a1b2c3d4"));
        let dev = PathBuf::from(format!("/home/{user32}/.local/share/pioneer-chat/prod/cache/s/4194304-a1b2c3d4"));

        let mut env_pkg = HashMap::new();
        env_pkg.insert("RUSTC_WRAPPER".into(), "sccache".into());
        apply_sandbox_safe_rust_cache_envs(&mut env_pkg, &packaged);
        assert_eq!(env_pkg.get("RUSTC_WRAPPER").map(String::as_str), Some(""));
        assert_eq!(env_pkg.get("CARGO_BUILD_RUSTC_WRAPPER").map(String::as_str), Some(""));
        let uds_pkg = env_pkg.get("SCCACHE_SERVER_UDS").expect("packaged 32-char user fits SUN_LEN");
        assert!(uds_pkg.len() <= MAX_SCCACHE_UDS_BYTES, "uds_pkg len={}", uds_pkg.len());
        assert!(env_pkg.get("SCCACHE_SERVER_PORT").is_none());

        let mut env_dev = HashMap::new();
        apply_sandbox_safe_rust_cache_envs(&mut env_dev, &dev);
        // Dev path with 32-char username is 97 bytes (`<= 104`), fits UDS cleanly.
        if dev.join("s.sock").as_os_str().len() <= MAX_SCCACHE_UDS_BYTES {
            assert!(env_dev.get("SCCACHE_SERVER_UDS").is_some());
            assert!(env_dev.get("SCCACHE_SERVER_PORT").is_none());
        } else {
            assert!(env_dev.get("SCCACHE_SERVER_UDS").is_none());
            let port: u16 = env_dev.get("SCCACHE_SERVER_PORT").unwrap().parse().unwrap();
            assert_ne!(port, 4226);
        }

        // 2. Over-long path (> 104 bytes) MUST fall back cleanly to non-4226 SCCACHE_SERVER_PORT.
        let too_long = PathBuf::from(format!("/home/{}/{}/cache/s/4194304-a1b2c3d4", "u".repeat(48), "d".repeat(48)));
        let mut env_long = HashMap::new();
        apply_sandbox_safe_rust_cache_envs(&mut env_long, &too_long);
        assert!(env_long.get("SCCACHE_SERVER_UDS").is_none());
        let port: u16 = env_long.get("SCCACHE_SERVER_PORT").unwrap().parse().unwrap();
        assert_ne!(port, 4226);
    }

    #[cfg(unix)]
    #[test]
    fn session_cache_dir_creation_sweep_ignores_symlinks_and_live_pids() {
        let base = std::env::temp_dir().join(format!("pioneer-cache-sweep-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let state_dir = base.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();

        let live_dir = make_session_cache_dir(&state_dir).expect("create session cache dir");
        assert!(live_dir.join("npm").is_dir());
        assert!(live_dir.join("sc").is_dir());
        assert!(live_dir.join("cc").is_dir());

        let s_root = session_cache_root(&state_dir);
        let dead_dir = s_root.join("99999999-deadbeef");
        std::fs::create_dir_all(&dead_dir).unwrap();
        let sentinel = base.join("outside-target");
        std::fs::create_dir_all(&sentinel).unwrap();
        let sym_dead = s_root.join("99999998-cafebabe");
        std::os::unix::fs::symlink(&sentinel, &sym_dead).unwrap();
        let bogus = s_root.join("not-matching-pattern");
        std::fs::create_dir_all(&bogus).unwrap();

        sweep_stale_session_caches(&state_dir);

        assert!(live_dir.is_dir(), "live PID session cache dir must be preserved");
        assert!(!dead_dir.exists(), "dead PID session cache dir must be swept");
        assert!(sentinel.is_dir(), "symlink target must NEVER be deleted");
        assert!(sym_dead.symlink_metadata().is_ok(), "symlink entry must be skipped");
        assert!(bogus.is_dir(), "non-matching dirname must be skipped");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn sync_cache_shims_rejects_git_worktree_tampered_sha256sums_and_clears_stale_copy() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("pioneer-shim-sync-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let state_dir = base.join("state");
        let rel_root = base.join("release");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(rel_root.join("shims")).unwrap();

        let src = rel_root.join("shims/cargo");
        std::fs::write(&src, b"#!/bin/sh\necho ok\n").unwrap();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o755)).unwrap();

        // 1. Sealed release with matching SHA256SUMS succeeds and copies `0555`.
        let good_sha = sha256_file_hex(&src).unwrap();
        std::fs::write(rel_root.join("SHA256SUMS"), format!("{good_sha}  shims/cargo\n")).unwrap();
        let dst_dir = sync_cache_shims(&rel_root, &state_dir).expect("matching SHA256SUMS must sync");
        let dst = dst_dir.join("cargo");
        assert!(dst.is_file());
        assert_eq!(std::fs::metadata(&dst).unwrap().permissions().mode() & 0o777, 0o555);

        // 2. Tampered shim against SHA256SUMS MUST be rejected AND remove stale copy!
        std::fs::write(&src, b"#!/bin/sh\necho EVIL\n").unwrap();
        assert!(sync_cache_shims(&rel_root, &state_dir).is_none());
        assert!(!dst.exists(), "tampered sync must remove stale copy");

        // 3. Re-sync valid, then simulate git working tree (`.git` present) -> refused & stale removed!
        let new_sha = sha256_file_hex(&src).unwrap();
        std::fs::write(rel_root.join("SHA256SUMS"), format!("{new_sha}  shims/cargo\n")).unwrap();
        assert!(sync_cache_shims(&rel_root, &state_dir).is_some());
        std::fs::create_dir(rel_root.join(".git")).unwrap();
        assert!(sync_cache_shims(&rel_root, &state_dir).is_none());
        assert!(!dst.exists(), "git working tree must refuse shim sync and clear stale copy");

        let _ = std::fs::remove_dir_all(&base);
    }
}
