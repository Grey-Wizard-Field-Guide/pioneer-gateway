//! Single Authoritative `SessionAccessModel` ( §2.2).
//!
//! Computed ONCE per session and queried by BOTH:
//! - The OS kernel sandbox backend (`Landlock` / `bwrap` via `to_sandbox_profile()`), and
//! - Gateway policy evaluation (`host/src/policy/boundary.rs` via `evaluate_read` / `evaluate_write` / `evaluate_exec`).
//!
//! Eliminates parallel path allow-lists and sandbox/policy drift permanently.

use std::path::{Component, Path, PathBuf};
use std::sync::{OnceLock, RwLock};

use wire::perms::{DeviceAccess, DiskAccess, DiskGrant, GrantScope};

use super::{SandboxProfile, SandboxRule, standard_temp_roots};

/// Explicit access tier separating workspace writes from process runtime caches/state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessTier {
    /// Kernel RW AND agent tool-writable (project, worktrees, Pioneer mailbox, temp subpaths, Write Folder Exceptions).
    WorkspaceRw,
    /// Kernel RW so binaries/compilers run, NOT auto-writable by agent tool calls (agent state dirs,
    /// narrowed cargo/npm caches, ~/.cache, ~/.local/state, ~/.local/share/dioxus, /dev/{tty,shm,ptmx}).
    RuntimeRw,
    /// Kernel RO and Read-allowable for non-secret files (system libs/bins, toolchains, Read Folder Exceptions).
    ReadOnly,
}

/// One logical path rule in `SessionAccessModel` (retained even if the path does not yet exist on disk).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessRule {
    pub path: PathBuf,
    pub access: DiskAccess,
    pub tier: AccessTier,
    /// When true (standard OS temp roots), strict subpaths (`p != path`) are `WorkspaceRw` while
    /// targeting `path` itself (`p == path`) is never auto-allowed for writes/deletes.
    pub is_temp_root: bool,
    /// When true (agent process footprint dirs like `~/.gemini/antigravity-cli`, `~/.gemini/config`,
    /// `~/.gemini/settings.json`), kernel Landlock allows the agent process to boot, while Gateway
    /// policy never silently auto-allows tool reads/writes outside the verified session scratch carve-out.
    pub is_agent_runtime: bool,
    /// When true, Landlock withholds symlink creation (`MakeSym`) under this directory.
    pub no_symlinks: bool,
}

/// One resolved per-session agent scratch carve-out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionScratch {
    /// Canonicalized root directory for this session's own scratch/artifacts.
    pub root: PathBuf,
    /// Canonicalized subpath prefixes inside `root` that remain protected (e.g. `.system_generated`).
    pub exclude: Vec<PathBuf>,
}

/// Strictly validate an agent's raw wire session ID before substituting `{session_id}` into
/// a declared scratch template. Fails closed on empty, >128 bytes, `.`, `..`, `/`, or any
/// character outside ASCII `[A-Za-z0-9_-]`.
pub fn is_valid_session_scratch_id(sid: &str) -> bool {
    !sid.is_empty()
        && sid.len() <= 128
        && sid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Return true when an agent's `RuntimeFootprint` declares per-session scratch isolation.
pub fn footprint_has_session_scratch(fp: agent_slots::RuntimeFootprint) -> bool {
    !fp.session_scratch_home.is_empty() || !fp.session_scratch_isolated.is_empty()
}

/// Resolve an agent's declarative per-session scratch carve-outs from `RuntimeFootprint`
/// Zero hardcoded agent names.
pub fn resolve_session_scratch(
    fp: agent_slots::RuntimeFootprint,
    isolated_dir: Option<&Path>,
    home: &Path,
    raw_wire_sid: Option<&str>,
) -> Vec<SessionScratch> {
    let Some(sid) = raw_wire_sid.filter(|s| is_valid_session_scratch_id(s)) else {
        return Vec::new();
    };
    let home_r = resolve_path_strict(home);
    let (base, templates) = match isolated_dir {
        Some(iso) => (resolve_path_strict(iso), fp.session_scratch_isolated),
        None => (home_r.clone(), fp.session_scratch_home),
    };
    let mut out = Vec::new();
    for tmpl in templates {
        if !tmpl.contains("{session_id}") {
            continue;
        }
        let rel = tmpl.replace("{session_id}", sid);
        let root = resolve_path_strict(&base.join(&rel));
        if root == base || root == home_r || root == Path::new("/") {
            continue;
        }
        if is_kernel_excluded_secret_root(&root, &home_r).is_some() {
            continue;
        }
        let exclude: Vec<PathBuf> = fp
            .session_scratch_exclude
            .iter()
            .filter(|e| !e.is_empty())
            .map(|e| resolve_path_strict(&root.join(e)))
            .collect();
        out.push(SessionScratch { root, exclude });
    }
    out
}

/// Result of evaluating a read, write, or execute target against `SessionAccessModel`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathDecision {
    /// Permitted by `SessionAccessModel` (zero drift with OS sandbox).
    Allow,
    /// Kernel-excluded secret root while `sandbox_active_in_process == true` (hard non-approvable block,
    /// zero fake `Allow` button).
    HardBlock { reason: String },
    /// Sensitive file carve-out or secret root when sandbox is not active in-process (manual approval).
    SecretManualApproval { reason: String },
    /// Security or agent configuration file (`permissions.json`, `.mcp.json`, `~/.cargo/config.toml`, etc.).
    SecurityConfigManualApproval { reason: String },
    /// Attempting to write/delete a standard OS temp root itself (`/tmp`, `/var/tmp`, `temp_dir()`).
    TempRootManualApproval { reason: String },
    /// Agent tool write targeting `runtime_rw` (kernel RW for compilers/runtime, prompts for explicit tool writes).
    RuntimeRwPrompt { path: PathBuf, reason: String },
    /// Non-secret path outside `SessionAccessModel` — eligible for calm prompt + inline Folder Exception.
    Outside { path: PathBuf, suggested_folder: PathBuf, needed: DiskAccess },
}

/// Directories directly under `$HOME` that must NEVER be granted wholesale (kernel-excluded secret roots).
pub const FORBIDDEN_HOME_ROOTS: &[&str] = &[
    ".ssh", ".aws", ".gnupg", ".kube", ".docker", ".password-store", ".azure",
    ".netrc", ".git-credentials", ".pypirc", ".pgpass", ".vault-token",
];

/// Deepest-existing-ancestor symlink resolution + lexical `..` normalization ( §2.2).
///
/// Walks from root component-by-component: whenever a prefix exists (including symlinks), canonicalizes it
/// immediately so any subsequent `..` resolves relative to the symlink's real target (POSIX semantics), and
/// non-existent tail components are normalized lexically on top of that canonicalized ancestor.
pub fn resolve_path_strict(path: &Path) -> PathBuf {
    let mut cur = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => cur.push(p.as_os_str()),
            Component::RootDir => cur.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                // Only pop if we aren't at root.
                if cur.parent().is_some() {
                    cur.pop();
                }
            }
            Component::Normal(seg) => {
                cur.push(seg);
                if cur.symlink_metadata().is_ok() {
                    if let Ok(canon) = std::fs::canonicalize(&cur) {
                        cur = canon;
                    }
                }
            }
        }
    }
    cur
}

/// Process-wide registry of active Gateway `state_dir` paths dynamically kernel-excluded
/// alongside the standard packaged/dev Pioneer secret roots.
static GATEWAY_STATE_DIRS: OnceLock<RwLock<Vec<PathBuf>>> = OnceLock::new();

fn gateway_state_dirs() -> &'static RwLock<Vec<PathBuf>> {
    GATEWAY_STATE_DIRS.get_or_init(|| RwLock::new(Vec::new()))
}

/// Process-wide registry of active Gateway mailbox folders (`gateway.mailbox` / `PIONEER_CHAT_MAILBOX`)
/// dynamically kernel-excluded so mailbox storage stays strictly Gateway-owned (agents use MCP
/// `mail_list` / `mail_send`, never raw disk reads/writes or 1-click folder exceptions).
static GATEWAY_MAIL_DIRS: OnceLock<RwLock<Vec<PathBuf>>> = OnceLock::new();

fn gateway_mail_dirs() -> &'static RwLock<Vec<PathBuf>> {
    GATEWAY_MAIL_DIRS.get_or_init(|| RwLock::new(Vec::new()))
}

/// Register the Gateway's active mailbox directory so it (and any ancestor directory that would
/// expose it wholesale) is dynamically kernel-excluded across `SessionAccessModel`, `SandboxProfile`,
/// project grants, and Folder Exceptions.
pub fn register_gateway_mail_dir(mail_dir: &Path) {
    if mail_dir.as_os_str().is_empty() {
        return;
    }
    let resolved = resolve_path_strict(mail_dir);
    if resolved == Path::new("/") || resolved == Path::new("/tmp") || resolved == Path::new("/var/tmp") {
        return;
    }
    if let Ok(home) = std::env::var("HOME") {
        if resolved == resolve_path_strict(Path::new(&home)) {
            return;
        }
    }
    let mut dirs = gateway_mail_dirs().write().unwrap();
    if !dirs.contains(&resolved) {
        dirs.push(resolved);
    }
}

/// Register the Gateway's active `state_dir` so it (and every file beneath it, such as
/// `settings-key`, `ws-key`, `permissions.json`, and `services/`) is dynamically kernel-excluded
/// across every `SessionAccessModel` and `SandboxProfile`.
pub fn register_gateway_state_dir(state_dir: &Path) {
    if state_dir.as_os_str().is_empty() {
        return;
    }
    let resolved = resolve_path_strict(state_dir);
    if resolved == Path::new("/") || resolved == Path::new("/tmp") || resolved == Path::new("/var/tmp") {
        return;
    }
    if let Ok(home) = std::env::var("HOME") {
        if resolved == resolve_path_strict(Path::new(&home)) {
            return;
        }
    }
    let mut dirs = gateway_state_dirs().write().unwrap();
    if !dirs.contains(&resolved) {
        dirs.push(resolved);
    }
}

/// If a `$PATH` entry is `<venv>/bin` whose parent contains `pyvenv.cfg`, return `<venv>` so
/// Python's `site.py` can read `pyvenv.cfg` and `lib/` read-only under Landlock.
fn venv_root_for_path_entry(dir: &Path, home_r: &Path) -> Option<PathBuf> {
    if dir.file_name().and_then(|n| n.to_str()) != Some("bin") {
        return None;
    }
    let parent = dir.parent()?;
    let home_parent = home_r.parent();
    if parent == Path::new("/")
        || parent == home_r
        || home_parent.is_some_and(|hp| parent == hp)
    {
        return None;
    }
    parent.join("pyvenv.cfg").is_file().then(|| parent.to_path_buf())
}

/// Check whether `resolved` is one of the Gateway's own safe per-agent runtime subdirectories
/// (declared by an agent entry's `start_folders.sessions` or the Gateway's `review` dir) that
/// live inside a Gateway `state_dir`.
///
/// Only trusted `agent_rw_dirs` passed by the Gateway itself may use this narrow carve-out;
/// `state_dir` itself, Gateway keys/settings/services, user `DiskGrant`s, and project services
/// (`agent_rw_dirs = &[]`) remain strictly blocked by [`is_kernel_excluded_secret_root`].
fn is_gateway_agent_runtime_subdir(
    resolved: &Path,
    home_r: &Path,
    extra_state_dirs: &[PathBuf],
) -> bool {
    let mut safe_subs: Vec<&str> = vec!["review"];
    for d in crate::agent::AGENTS {
        if let Some(s) = d.start_folders.sessions {
            if !safe_subs.contains(&s) {
                safe_subs.push(s);
            }
        }
    }
    for sd in extra_state_dirs {
        let sd_r = resolve_path_strict(sd);
        if sd_r != Path::new("/") && sd_r != home_r {
            for sub in &safe_subs {
                if resolved == sd_r.join(sub) {
                    return true;
                }
            }
        }
    }
    for base in [
        ".pioneer/data/gateway",
        ".pioneer/data/gateway/state",
        ".local/share/pioneer-chat/prod/state",
        ".local/share/pioneer-chat/test/state",
    ] {
        let b = home_r.join(base);
        for sub in &safe_subs {
            if resolved == b.join(sub) {
                return true;
            }
        }
    }
    false
}

/// Validate a single per-launch runtime-session nonce directory name (`<state_dir>/runtime-sessions/<nonce>`).
/// Fails closed on empty, overlong, `.`, `..`, path separators, or non-ASCII-safe characters.
pub(crate) fn is_valid_runtime_session_nonce(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Check whether `resolved` is a single Gateway-owned per-launch runtime-session directory
/// (`<state_dir>/runtime-sessions/<nonce>`), NEVER the parent `runtime-sessions/` directory
/// and NEVER a deeper subpath. Only trusted Gateway-supplied `agent_ro_dirs` (`DiskAccess::READ`,
/// strictly read-only) may use this narrow carve-out so Chat A is kernel-denied from reading
/// Chat B's `<nonce>/sid` or mutating its own `sid`.
pub(crate) fn is_gateway_runtime_session_dir(
    resolved: &Path,
    home_r: &Path,
    extra_state_dirs: &[PathBuf],
) -> bool {
    let Some(fname) = resolved.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if !is_valid_runtime_session_nonce(fname) {
        return false;
    }
    let Some(parent) = resolved.parent() else {
        return false;
    };
    for sd in extra_state_dirs {
        let sd_r = resolve_path_strict(sd);
        if sd_r != Path::new("/") && sd_r != home_r && parent == sd_r.join("runtime-sessions") {
            return true;
        }
    }
    for base in [
        ".pioneer/data/gateway/runtime-sessions",
        ".pioneer/data/gateway/state/runtime-sessions",
        ".local/share/pioneer-chat/prod/state/runtime-sessions",
        ".local/share/pioneer-chat/test/state/runtime-sessions",
    ] {
        if parent == home_r.join(base) {
            return true;
        }
    }
    false
}

/// Check whether `path` targets a single per-launch runtime-session directory under a registered
/// or standard Gateway `state_dir`.
#[cfg(test)]
pub(crate) fn is_gateway_runtime_session_dir_current(path: &Path, home: &Path) -> bool {
    let resolved = resolve_path_strict(path);
    let home_r = resolve_path_strict(home);
    let extra = gateway_state_dirs().read().unwrap().clone();
    is_gateway_runtime_session_dir(&resolved, &home_r, &extra)
}

/// Per-session explicit opt-ins (`security-postures-preview`), evaluated live on every permission
/// check so withdrawal takes effect immediately without restarting the chat.
/// `.mcp.json` and `.git/hooks` are unconditionally locked and never bypassed by any opt-in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionOptIns {
    /// Allow reading/writing `.env*` and `.envrc` strictly inside the active project root.
    pub project_env: bool,
    /// Allow writing `.agents/` strictly inside the active project root (per-chat opt-in).
    pub chat_agents_dir: bool,
    /// Allow writing `.cargo/config.toml` strictly inside the active project root (per-chat opt-in).
    pub chat_cargo_config: bool,
}

/// Return true if `folder` is a linked secondary git worktree (NOT the primary checkout).
pub fn is_secondary_git_worktree(folder: &Path, home: &Path) -> bool {
    let Some(git_common) = linked_worktree_git_common_dir(folder, home) else {
        return false;
    };
    let folder_r = resolve_path_strict(folder);
    let primary_root = git_common.parent().map(resolve_path_strict);
    primary_root.as_deref() != Some(folder_r.as_path())
}

/// Check whether `name` matches our strict per-session cache directory pattern
/// (`<pid>-<8 lowercase hex>`).
pub(crate) fn is_valid_session_cache_dirname(name: &str) -> bool {
    let Some((pid_s, hex_s)) = name.split_once('-') else {
        return false;
    };
    !pid_s.is_empty()
        && pid_s.len() <= 10
        && pid_s.bytes().all(|b| b.is_ascii_digit())
        && hex_s.len() == 8
        && hex_s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Derive the `<data>/cache` directory associated with a Gateway `state_dir`
/// (`<data>/state` -> `<data>/cache`, packaged `<data>/gateway` -> `<data>/cache`,
/// or `<state_dir>/cache` for any other custom state folder). Shared by both sandbox
/// carve-outs and `agent::gateway_cache_dir` so they can never disagree.
pub(crate) fn cache_dir_for_state_dir(sd_r: &Path) -> PathBuf {
    let fname = sd_r.file_name().and_then(|n| n.to_str());
    if matches!(fname, Some("state" | "gateway")) {
        if let Some(parent) = sd_r.parent() {
            return parent.join("cache");
        }
    }
    sd_r.join("cache")
}

/// Check whether `resolved` is a single Gateway-owned per-session disk cache directory
/// (`<data>/cache/s/<pid>-<8hex>`), never the parent `cache/` or `cache/s/` directory.
/// Only trusted Gateway-supplied `agent_rw_dirs` may use this narrow carve-out.
fn is_gateway_session_cache_dir(
    resolved: &Path,
    home_r: &Path,
    extra_state_dirs: &[PathBuf],
) -> bool {
    let Some(fname) = resolved.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if !is_valid_session_cache_dirname(fname) {
        return false;
    }
    let Some(parent) = resolved.parent() else {
        return false;
    };
    for sd in extra_state_dirs {
        let sd_r = resolve_path_strict(sd);
        if sd_r != Path::new("/") && sd_r != home_r {
            let cache_r = cache_dir_for_state_dir(&sd_r);
            if parent == cache_r.join("s") {
                return true;
            }
        }
    }
    for base in [
        ".pioneer/data/cache/s",
        ".local/share/pioneer-chat/prod/cache/s",
        ".local/share/pioneer-chat/test/cache/s",
    ] {
        if parent == home_r.join(base) {
            return true;
        }
    }
    false
}

fn gateway_cache_roots(home_r: &Path, extra_state_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for sd in extra_state_dirs {
        let sd_r = resolve_path_strict(sd);
        if sd_r != Path::new("/") && sd_r != home_r {
            let cache_r = cache_dir_for_state_dir(&sd_r);
            if !roots.contains(&cache_r) {
                roots.push(cache_r);
            }
        }
    }
    for base in [
        ".pioneer/data/cache",
        ".local/share/pioneer-chat/prod/cache",
        ".local/share/pioneer-chat/test/cache",
        ".local/share/pioneer-chat/proto/cache",
    ] {
        let cache_r = home_r.join(base);
        if !roots.contains(&cache_r) {
            roots.push(cache_r);
        }
    }
    roots
}

fn is_lower_hex_8(s: &str) -> bool {
    s.len() == 8 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_real_dir_nofollow(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_dir() && !m.file_type().is_symlink())
        .unwrap_or(false)
}

fn is_real_file_nofollow(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_file() && !m.file_type().is_symlink())
        .unwrap_or(false)
}

/// Return true if `raw` (or one of its immediate ancestors inside a kernel-excluded Gateway root)
/// is a symlink — preventing a symlink planted under `<cache>/p/<hash>/tmp/<key>` or
/// `<cache>/empty-sccache.conf` from resolving outside `<cache>` and bypassing the exclusion gate.
fn is_symlink_inside_excluded_root(
    raw: &Path,
    home_r: &Path,
    extra_state_dirs: &[PathBuf],
) -> bool {
    let mut cur = Some(raw);
    while let Some(p) = cur {
        if let Ok(m) = std::fs::symlink_metadata(p)
            && m.file_type().is_symlink()
        {
            if let Some(parent) = p.parent() {
                let parent_r = resolve_path_strict(parent);
                if is_kernel_excluded_secret_root_with_state(&parent_r, home_r, extra_state_dirs)
                    .is_some()
                {
                    return true;
                }
            }
        }
        cur = p.parent();
    }
    false
}

/// Check whether `resolved` (and un-resolved `raw`) is a single Gateway-owned per-session
/// `sccache` compile scratch directory (`<cache>/p/<8-lowercase-hex>/tmp/<safe_session_key>`),
/// with exact depth, no symlinks at `<key>`, `tmp`, `<hash8>`, or `p`, and key validated by
/// `sccache_pool::is_valid_sccache_session_key`. Never matches `cache/`, `p/`, `<hash8>/`,
/// `<hash8>/d`, `<hash8>/tmp/`, or subpaths deeper than `<key>`.
/// Only trusted Gateway-supplied `AccessTier::RuntimeRw && is_agent_runtime` rules may use this.
fn is_gateway_sccache_tmp_dir(
    raw: &Path,
    resolved: &Path,
    home_r: &Path,
    extra_state_dirs: &[PathBuf],
) -> bool {
    // Refuse symlinks on `<key>`, `tmp`, `<hash8>`, or `p` on BOTH raw and resolved paths.
    for candidate in [raw, resolved] {
        let Some(tmp_dir) = candidate.parent() else {
            return false;
        };
        let Some(hash_dir) = tmp_dir.parent() else {
            return false;
        };
        let Some(p_dir) = hash_dir.parent() else {
            return false;
        };
        if !is_real_dir_nofollow(candidate)
            || !is_real_dir_nofollow(tmp_dir)
            || !is_real_dir_nofollow(hash_dir)
            || !is_real_dir_nofollow(p_dir)
        {
            return false;
        }
    }
    let Some(key_name) = resolved.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if !crate::sccache_pool::is_valid_sccache_session_key(key_name) {
        return false;
    }
    let Some(tmp_dir) = resolved.parent() else {
        return false;
    };
    if tmp_dir.file_name().and_then(|n| n.to_str()) != Some("tmp") {
        return false;
    }
    let Some(hash_dir) = tmp_dir.parent() else {
        return false;
    };
    let Some(hash_name) = hash_dir.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if !is_lower_hex_8(hash_name) {
        return false;
    }
    let Some(p_dir) = hash_dir.parent() else {
        return false;
    };
    if p_dir.file_name().and_then(|n| n.to_str()) != Some("p") {
        return false;
    }
    let Some(cache_dir) = p_dir.parent() else {
        return false;
    };
    gateway_cache_roots(home_r, extra_state_dirs)
        .iter()
        .any(|c| c == cache_dir)
}

/// Check whether `resolved` (and un-resolved `raw`) is the Gateway's exact read-only
/// `<cache>/empty-sccache.conf` regular file (never a symlink, never its parent `cache/` dir).
/// Only trusted Gateway-supplied `AccessTier::ReadOnly && is_agent_runtime && !write` rules may use this.
fn is_gateway_sccache_empty_conf(
    raw: &Path,
    resolved: &Path,
    home_r: &Path,
    extra_state_dirs: &[PathBuf],
) -> bool {
    if !is_real_file_nofollow(raw) || !is_real_file_nofollow(resolved) {
        return false;
    }
    if resolved.file_name().and_then(|n| n.to_str()) != Some("empty-sccache.conf") {
        return false;
    }
    let Some(parent) = resolved.parent() else {
        return false;
    };
    gateway_cache_roots(home_r, extra_state_dirs)
        .iter()
        .any(|c| c == parent)
}

/// Check whether `resolved` is the Gateway's read-only runtime shim directory
/// (`<data>/cache/shims`, Option B). Only trusted Gateway-supplied `agent_ro_dirs` may use
/// this carve-out (`AccessTier::ReadOnly`, `DiskAccess::READ_EXEC`); writes stay strictly blocked.
fn is_gateway_cache_shims_dir(
    resolved: &Path,
    home_r: &Path,
    extra_state_dirs: &[PathBuf],
) -> bool {
    for sd in extra_state_dirs {
        let sd_r = resolve_path_strict(sd);
        if sd_r != Path::new("/") && sd_r != home_r {
            let cache_r = cache_dir_for_state_dir(&sd_r);
            if resolved == cache_r.join("shims") {
                return true;
            }
        }
    }
    for base in [
        ".pioneer/data/cache/shims",
        ".local/share/pioneer-chat/prod/cache/shims",
        ".local/share/pioneer-chat/test/cache/shims",
    ] {
        if resolved == home_r.join(base) {
            return true;
        }
    }
    false
}

/// Benign standard tool and harness cache subdirectories under `$HOME/.cache` (or `$XDG_CACHE_HOME`)
/// pre-created on startup/spawn so replacing the wholesale `~/.cache` RW grant with symlink-safe
/// child enumeration never breaks first-run tools.
pub const STANDARD_SAFE_CACHE_SUBDIRS: &[&str] = &[
    "uv",
    "pip",
    "ms-playwright",
    "go-build",
    "node",
    "yarn",
    "pnpm",
    "fontconfig",
    "mesa_shader_cache",
    "claude",
    "claude-cli-nodejs",
    "Codex",
    "bun",
    "deno",
    "huggingface",
    "electron",
    "cargo-zigbuild",
    "opencode",
];

/// Pre-create standard benign tool cache directories under `$HOME/.cache` (and safe `$XDG_CACHE_HOME`)
/// at Gateway startup / agent spawn, keeping `SessionAccessModel` construction purely read-only.
pub fn ensure_standard_cache_subdirs(home: &Path) {
    let home_r = resolve_path_strict(home);
    let mut roots = vec![home_r.join(".cache")];
    if let Ok(xc) = std::env::var("XDG_CACHE_HOME") {
        let p = PathBuf::from(xc.trim());
        if p.is_absolute() {
            let xr = resolve_path_strict(&p);
            if xr != Path::new("/") && xr != home_r && !home_r.starts_with(&xr) {
                roots.push(xr);
            }
        }
    }
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let root_r = resolve_path_strict(&root);
        for sub in STANDARD_SAFE_CACHE_SUBDIRS {
            let candidate = root_r.join(sub);
            if std::fs::symlink_metadata(&candidate).is_err() {
                let _ = std::fs::create_dir(&candidate);
            }
        }
    }
}

/// Pure, side-effect-free enumeration of real directory children of `cache_root` without following
/// child symlinks (while allowing `cache_root` itself to be an owner-configured symlink to another
/// disk), excluding `sccache`, `ccache`, any env-configured `SCCACHE_DIR`/`CCACHE_DIR` (and any
/// parent containing them), and any kernel-excluded secret root.
fn add_safe_cache_children(
    rules: &mut Vec<AccessRule>,
    cache_root: &Path,
    home_r: &Path,
    extra_state_dirs: &[PathBuf],
) {
    // Allow `~/.cache` itself to be an owner symlink to another disk, but refuse `/` or ancestors of `$HOME`.
    let cache_root_r = resolve_path_strict(cache_root);
    if !cache_root_r.is_dir() || cache_root_r == Path::new("/") || cache_root_r == home_r || home_r.starts_with(&cache_root_r) {
        return;
    }
    let mut env_excluded: Vec<PathBuf> = Vec::new();
    for var in ["SCCACHE_DIR", "CCACHE_DIR"] {
        if let Ok(v) = std::env::var(var) {
            let p = PathBuf::from(v.trim());
            if p.is_absolute() {
                env_excluded.push(resolve_path_strict(&p));
            }
        }
    }
    let Ok(rd) = std::fs::read_dir(&cache_root_r) else {
        return;
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let name_s = name.to_string_lossy();
        if name_s == "sccache" || name_s == "ccache" {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        // Inspect child entries without following links: skip symlinks and non-directories completely.
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            continue;
        }
        let resolved = resolve_path_strict(&path);
        // Skip both children inside SCCACHE_DIR/CCACHE_DIR AND parents that contain them.
        if env_excluded
            .iter()
            .any(|ex| resolved == *ex || resolved.starts_with(ex) || ex.starts_with(&resolved))
        {
            continue;
        }
        if is_kernel_excluded_secret_root_with_state(&resolved, home_r, extra_state_dirs).is_some() {
            continue;
        }
        if let Some(existing) = rules
            .iter_mut()
            .find(|x| x.path == resolved && x.tier == AccessTier::RuntimeRw && !x.is_temp_root && !x.is_agent_runtime)
        {
            existing.access = existing.access.union(DiskAccess::READ_WRITE_EXEC);
        } else {
            rules.push(AccessRule {
                path: resolved,
                access: DiskAccess::READ_WRITE_EXEC,
                tier: AccessTier::RuntimeRw,
                is_temp_root: false,
                is_agent_runtime: false,
                no_symlinks: false,
            });
        }
    }
}

/// Check whether `path` targets one of the Gateway's own safe per-agent runtime subdirectories
/// (`review` or an agent entry's declared `start_folders.sessions`) under a registered or standard
/// Gateway `state_dir`.
pub(crate) fn is_gateway_agent_runtime_subdir_current(path: &Path, home: &Path) -> bool {
    let resolved = resolve_path_strict(path);
    let home_r = resolve_path_strict(home);
    let extra = gateway_state_dirs().read().unwrap().clone();
    is_gateway_agent_runtime_subdir(&resolved, &home_r, &extra)
}

/// Check whether `resolved` targets a kernel-excluded secret root (including dynamically
/// registered Gateway `state_dir`s, active Gateway mailbox directories, and packaged `~/.pioneer`
/// secret/state paths).
pub fn is_kernel_excluded_secret_root(resolved: &Path, home: &Path) -> Option<String> {
    let extra = gateway_state_dirs().read().unwrap().clone();
    let mail_dirs = gateway_mail_dirs().read().unwrap().clone();
    is_kernel_excluded_secret_root_with_state_and_mail(resolved, home, &extra, &mail_dirs)
}

/// Pure variant of [`is_kernel_excluded_secret_root`] taking explicit `extra_state_dirs`
/// for deterministic testing and custom Gateway state directories.
pub fn is_kernel_excluded_secret_root_with_state(
    resolved: &Path,
    home: &Path,
    extra_state_dirs: &[PathBuf],
) -> Option<String> {
    let mail_dirs = gateway_mail_dirs().read().unwrap().clone();
    is_kernel_excluded_secret_root_with_state_and_mail(resolved, home, extra_state_dirs, &mail_dirs)
}

/// Pure variant taking explicit `extra_state_dirs` and `extra_mail_dirs` for deterministic testing.
pub fn is_kernel_excluded_secret_root_with_state_and_mail(
    resolved: &Path,
    home: &Path,
    extra_state_dirs: &[PathBuf],
    extra_mail_dirs: &[PathBuf],
) -> Option<String> {
    let resolved_owned = resolve_path_strict(resolved);
    let resolved = resolved_owned.as_path();
    let home_r = resolve_path_strict(home);
    if resolved == Path::new("/") {
        return Some("filesystem root".into());
    }
    if resolved == home_r {
        return Some("home directory root".into());
    }
    let temp_roots = standard_temp_roots();
    let is_std_temp_root = temp_roots.iter().any(|t| resolved == t);

    // Reject strict ancestors of `$HOME` (e.g. `/home` or `/srv/users`) so a broad parent grant
    // cannot cover `$HOME/.ssh`, `$HOME/.pioneer`, or other protected secret roots.
    if !is_std_temp_root && home_r != Path::new("/") && home_r.starts_with(resolved) {
        return Some("ancestor of home directory".into());
    }

    // Dynamic Gateway state_dir exclusion (covers custom `--state` and packaged installs),
    // including any ancestor directory that would expose the state directory wholesale, plus
    // the sibling `<data>/cache` directory (per-session caches & Option B shims).
    for sd in extra_state_dirs {
        let sd_r = resolve_path_strict(sd);
        if sd_r != Path::new("/") && sd_r != home_r {
            if resolved == sd_r || resolved.starts_with(&sd_r) {
                return Some("pioneer gateway state directory".into());
            }
            if !is_std_temp_root && sd_r.starts_with(resolved) {
                return Some("ancestor of pioneer gateway state directory".into());
            }
            let cache_r = cache_dir_for_state_dir(&sd_r);
            if resolved == cache_r || resolved.starts_with(&cache_r) {
                return Some("pioneer gateway cache directory".into());
            }
        }
    }
    // Dynamic Gateway mailbox directory exclusion: raw mailbox storage is strictly Gateway-owned
    // (agents use MCP `mail_list` / `mail_send`), so neither the folder nor an ancestor above it
    // may be granted via project root, linked folder, or Folder Exception.
    for md in extra_mail_dirs {
        let md_r = resolve_path_strict(md);
        if md_r != Path::new("/") && md_r != home_r {
            if resolved == md_r || resolved.starts_with(&md_r) {
                return Some("pioneer gateway mailbox directory".into());
            }
            if !is_std_temp_root && md_r.starts_with(resolved) {
                return Some("ancestor of pioneer gateway mailbox directory".into());
            }
        }
    }
    if let Ok(rel) = resolved.strip_prefix(&home_r) {
        let rel_s = rel.to_string_lossy();
        if let Some(first) = rel.components().next() {
            let name = first.as_os_str().to_string_lossy();
            if FORBIDDEN_HOME_ROOTS.contains(&name.as_ref()) {
                return Some(name.into_owned());
            }
        }
        // Narrowed `~/.cargo` keeps `~/.cargo/credentials` and `~/.cargo/credentials.toml` kernel-excluded.
        if rel_s == ".cargo/credentials"
            || rel_s == ".cargo/credentials.toml"
            || rel_s.starts_with(".cargo/credentials/")
        {
            return Some(".cargo/credentials".into());
        }
        // `$HOME/.npmrc` is strictly kernel-excluded.
        if rel_s == ".npmrc" {
            return Some(".npmrc".into());
        }
        // Packaged Pioneer installs (`~/.pioneer/secrets`, `~/.pioneer/config`, `~/.pioneer/data/{gateway,
        // datalake,memory-builder,seaweedfs,models}`, `~/.pioneer/previous`, and wholesale `~/.pioneer` root
        // — leaving `~/.pioneer/bin` usable).
        if rel_s == ".pioneer"
            || rel_s == ".pioneer/secrets"
            || rel_s.starts_with(".pioneer/secrets/")
            || rel_s == ".pioneer/config"
            || rel_s.starts_with(".pioneer/config/")
            || rel_s == ".pioneer/data/gateway"
            || rel_s.starts_with(".pioneer/data/gateway/")
            || rel_s == ".pioneer/data/datalake"
            || rel_s.starts_with(".pioneer/data/datalake/")
            || rel_s.starts_with(".pioneer/data/datalake.")
            || rel_s == ".pioneer/data/memory-builder"
            || rel_s.starts_with(".pioneer/data/memory-builder/")
            || rel_s == ".pioneer/data/seaweedfs"
            || rel_s.starts_with(".pioneer/data/seaweedfs/")
            || rel_s == ".pioneer/data/models"
            || rel_s.starts_with(".pioneer/data/models/")
            || rel_s == ".pioneer/data/cache"
            || rel_s.starts_with(".pioneer/data/cache/")
            || rel_s == ".pioneer/data/mailbox"
            || rel_s.starts_with(".pioneer/data/mailbox/")
            || rel_s == ".pioneer/previous"
            || rel_s.starts_with(".pioneer/previous/")
        {
            return Some("pioneer secrets/service data".into());
        }
        // Sensitive CLI credential directories under `~/.config/`.
        for cfg_secret in [".config/gh", ".config/gcloud", ".config/rclone", ".config/sops"] {
            if rel_s == cfg_secret || rel_s.starts_with(&format!("{cfg_secret}/")) {
                return Some(cfg_secret.into());
            }
        }
        // Pioneer's own `{prod,test}/state/` holds `settings-key` and `ws-key`, and `{prod,test}/cache/`
        // holds per-session caches and read-only runtime shims.
        if matches!(
            rel_s.as_ref(),
            ".local/share/pioneer-chat"
                | ".local/share/pioneer-chat/prod"
                | ".local/share/pioneer-chat/test"
                | ".local/share/pioneer-chat/prod/state"
                | ".local/share/pioneer-chat/test/state"
                | ".local/share/pioneer-chat/prod/cache"
                | ".local/share/pioneer-chat/test/cache"
        ) || rel_s.starts_with(".local/share/pioneer-chat/prod/state/")
            || rel_s.starts_with(".local/share/pioneer-chat/test/state/")
            || rel_s.starts_with(".local/share/pioneer-chat/prod/cache/")
            || rel_s.starts_with(".local/share/pioneer-chat/test/cache/")
        {
            return Some("pioneer-chat state/keys".into());
        }
        // Reject any ancestor directory of a home-relative protected secret root (e.g. `~/.pioneer/data`,
        // `~/.config`, `~/.local`, `~/.local/share`, wholesale `~/.cargo`), while preserving narrowed sibling
        // subpaths like `~/.cargo/registry`, `~/.cargo/git`, `~/.cargo/bin`, `~/.pioneer/bin`, and `~/.local/share/uv`.
        const HOME_SECRET_ROOTS: &[&str] = &[
            ".cargo/credentials",
            ".cargo/credentials.toml",
            ".config/gh",
            ".config/gcloud",
            ".config/rclone",
            ".config/sops",
            ".pioneer/secrets",
            ".pioneer/config",
            ".pioneer/data/gateway",
            ".pioneer/data/datalake",
            ".pioneer/data/memory-builder",
            ".pioneer/data/seaweedfs",
            ".pioneer/data/models",
            ".pioneer/data/cache",
            ".pioneer/data/mailbox",
            ".pioneer/previous",
            ".local/share/pioneer-chat/prod/state",
            ".local/share/pioneer-chat/test/state",
            ".local/share/pioneer-chat/prod/cache",
            ".local/share/pioneer-chat/test/cache",
        ];
        for secret_rel in HOME_SECRET_ROOTS {
            let secret_path = home_r.join(secret_rel);
            if secret_path.starts_with(resolved) {
                return Some("ancestor of protected secret root".into());
            }
        }
    }
    // Also detect any embedded forbidden home-root segment (e.g. a symlink or alternate home path).
    let s = resolved.to_string_lossy();
    for d in [".ssh", ".aws", ".gnupg", ".kube", ".docker", ".password-store", ".azure"] {
        let needle = format!("/{d}");
        if s.contains(&format!("{needle}/")) || s.ends_with(&needle) {
            return Some(d.to_owned());
        }
    }
    for psec in [
        "/.pioneer/secrets",
        "/.pioneer/config",
        "/.pioneer/data/gateway",
        "/.pioneer/previous",
    ] {
        if s == psec || s.ends_with(psec) || s.contains(&format!("{psec}/")) {
            return Some("pioneer secrets/gateway state".into());
        }
    }
    if let Some(fname) = resolved.file_name().and_then(|n| n.to_str()) {
        if matches!(fname, "settings-key" | "ws-key" | "device-key" | "open-token") {
            return Some(fname.to_owned());
        }
    }
    None
}

/// Sensitive file / system secret carve-out checked AHEAD of `ro_paths` / `workspace_rw` / `runtime_rw`
/// ( §2.2 step 2).
pub fn is_sensitive_file_carveout(resolved: &Path, _home: &Path) -> Option<String> {
    let s = resolved.to_string_lossy();
    // System secret paths under `/proc` and `/etc` (even though `/proc` and `/etc` are in `ro_paths` for runtime libs).
    if s.starts_with("/proc/") && (s.ends_with("/environ") || s.ends_with("/mem")) {
        return Some("process memory/environment (/proc)".into());
    }
    for sys_sec in ["/etc/shadow", "/etc/gshadow", "/etc/sudoers", "/etc/wireguard", "/etc/ssl/private"] {
        if s == sys_sec || s.starts_with(&format!("{sys_sec}/")) || s.starts_with(&format!("{sys_sec}-")) {
            return Some(sys_sec.to_owned());
        }
    }
    if let Some(name) = resolved.file_name().and_then(|n| n.to_str()) {
        let lc = name.to_ascii_lowercase();
        if matches!(
            lc.as_str(),
            ".netrc" | ".git-credentials" | ".npmrc" | ".pypirc" | ".pgpass" | ".vault-token"
                | "credentials.toml" | "settings-key" | "ws-key" | "device-key" | "open-token"
        ) {
            return Some(name.to_owned());
        }
        let is_env = lc == ".env"
            || (lc.starts_with(".env.")
                && !matches!(lc.as_str(), ".env.example" | ".env.sample" | ".env.template" | ".env.dist"));
        let is_key = matches!(lc.as_str(), "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa")
            || lc.ends_with(".pem")
            || lc.ends_with(".key")
            || lc.ends_with(".p12")
            || lc.ends_with(".pfx");
        if is_env || is_key {
            return Some(name.to_owned());
        }
    }
    None
}

/// Check whether `resolved` targets Pioneer's own security or agent configuration ( §2.4 #5,
///
pub fn is_security_config_path(resolved: &Path, home: &Path) -> Option<String> {
    const CONFIG_DIRS: &[&str] = &[".agents", ".agent", "_agents", "_agent", ".git/hooks"];
    const CONFIG_FILES: &[&str] = &[
        "permissions.json", ".mcp.json", "mcp_config.json", "hooks.json",
        ".gitconfig", ".bashrc", ".zshrc", ".profile", ".bash_profile", ".zshenv", ".envrc",
    ];
    let s = resolved.to_string_lossy();
    for d in CONFIG_DIRS {
        let needle = format!("/{d}");
        if s.contains(&format!("{needle}/")) || s.ends_with(&needle) {
            return Some((*d).to_owned());
        }
    }
    if s.ends_with("/.git/config") {
        return Some(".git/config".into());
    }
    // Toolchain and registered-agent config files protected against silent mutation:
    // `~/.cargo/config.toml`, plus `<agent_home_dir>/settings*.json` and `<agent_home_dir>/config.toml`
    // derived declaratively from registered agent manifests (never hardcoding agent names).
    let home_r = resolve_path_strict(home);
    if let Ok(rel) = resolved.strip_prefix(&home_r) {
        let rel_s = rel.to_string_lossy();
        if rel_s == ".cargo/config.toml" || rel_s == ".cargo/config" {
            return Some(rel_s.into_owned());
        }
    }
    if s.ends_with("/.cargo/config.toml") {
        return Some(".cargo/config.toml".into());
    }
    if let Some(fname) = resolved.file_name().and_then(|n| n.to_str()) {
        let is_agent_cfg_file =
            fname == "config.toml" || (fname.starts_with("settings") && fname.ends_with(".json"));
        if is_agent_cfg_file {
            if let Some(parent_name) = resolved.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()) {
                for def in crate::agent::AGENTS {
                    for dir in def.footprint.home_rw.iter().chain(def.footprint.home_ro.iter()) {
                        let root_dir = dir.split('/').next().unwrap_or(dir);
                        if root_dir.starts_with('.') && !root_dir.ends_with(".json") && parent_name == root_dir {
                            return Some(format!("{root_dir}/{fname}"));
                        }
                    }
                }
            }
        }
        if CONFIG_FILES.contains(&fname) {
            return Some(fname.to_owned());
        }
    }
    None
}

/// If `folder/.git` is a regular file (indicating a linked git worktree), resolve and validate
/// its parent repository's git common-dir via `git rev-parse --git-common-dir`.
/// Returns `Some(common_dir)` ONLY when the target is an existing directory with genuine `.git`
/// metadata (`HEAD` file + `objects/` dir), not `/` or `$HOME`, and not a kernel-excluded secret root.
pub fn linked_worktree_git_common_dir(folder: &Path, home: &Path) -> Option<PathBuf> {
    let dot_git = folder.join(".git");
    if !dot_git.is_file() {
        return None;
    }
    let out = crate::git::hardened_git(folder)
        .args(["rev-parse", "--git-common-dir"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if raw.is_empty() {
        return None;
    }
    let candidate = PathBuf::from(&raw);
    let abs = if candidate.is_absolute() {
        candidate
    } else {
        folder.join(candidate)
    };
    let resolved = resolve_path_strict(&abs);
    let home_r = resolve_path_strict(home);
    if resolved == Path::new("/") || resolved == home_r || !resolved.is_dir() {
        return None;
    }
    if !resolved.join("HEAD").is_file() || !resolved.join("objects").is_dir() {
        return None;
    }
    if is_kernel_excluded_secret_root(&resolved, &home_r).is_some() {
        return None;
    }
    Some(resolved)
}

/// Authoritative per-session access model shared by BOTH OS kernel sandboxing and Gateway policy evaluation.
#[derive(Debug, Clone)]
pub struct SessionAccessModel {
    pub project: PathBuf,
    pub home: PathBuf,
    pub temp_roots: Vec<PathBuf>,
    pub rules: Vec<AccessRule>,
    pub hidden_paths: Vec<PathBuf>,
    /// When true (agents declaring `session_scratch` in their `RuntimeFootprint`), `has_read_coverage`
    /// excludes `is_agent_runtime` rules so tool reads across sibling sessions or agent config dirs
    /// still prompt, while non-scratch agents (Claude `~/.claude`, Codex `~/.codex`) keep normal
    /// read coverage of their own runtime directories.
    pub scratch_scoped_runtime: bool,
}

#[cfg(target_os = "linux")]
fn current_euid() -> Option<u32> {
    Some(unsafe { libc::geteuid() })
}

#[cfg(not(target_os = "linux"))]
fn current_euid() -> Option<u32> {
    None
}

fn is_gpu_dev_name(name: &str) -> bool {
    matches!(
        name,
        "dri"
            | "kfd"
            | "udmabuf"
            | "dma_heap"
            | "nvidia-caps"
            | "nvidiactl"
            | "nvidia-modeset"
            | "nvidia-uvm"
            | "nvidia-uvm-tools"
    ) || name
        .strip_prefix("nvidia")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn is_audio_dev_name(name: &str) -> bool {
    name == "snd"
}

fn is_camera_dev_name(name: &str) -> bool {
    matches!(name, "v4l" | "media")
        || name
            .strip_prefix("video")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        || name
            .strip_prefix("media")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

/// True when `path` is a safe hardware device node/directory directly under `/dev/`
/// (GPU, Audio, or Camera — used by `bwrap` to emit `--dev-bind` only for hardware
/// devices already admitted into `SandboxProfile`, never raw disks, `/dev/mem`, `/dev/input`,
/// `/dev/kvm`, `/dev/fuse`, or `/dev/net/tun`).
pub fn is_safe_hardware_dev_path(path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix("/dev") else {
        return false;
    };
    let mut comps = rel.components();
    let Some(Component::Normal(first)) = comps.next() else {
        return false;
    };
    if comps.next().is_some() {
        return false;
    }
    let Some(name) = first.to_str() else {
        return false;
    };
    is_gpu_dev_name(name) || is_audio_dev_name(name) || is_camera_dev_name(name)
}

/// Discover safe hardware device entries under `dev_root` matching enabled `devices` categories,
/// enforcing strict canonical containment inside `dev_root` (rejecting symlinks that escape).
pub fn discover_safe_hardware_devices_in(dev_root: &Path, devices: DeviceAccess) -> Vec<PathBuf> {
    let Ok(canon_root) = std::fs::canonicalize(dev_root) else {
        return Vec::new();
    };
    let Ok(rd) = std::fs::read_dir(&canon_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        let allowed = (devices.gpu && is_gpu_dev_name(name))
            || (devices.audio && is_audio_dev_name(name))
            || (devices.camera && is_camera_dev_name(name));
        if !allowed {
            continue;
        }
        let Ok(canon) = std::fs::canonicalize(entry.path()) else {
            continue;
        };
        if canon.starts_with(&canon_root) && canon != canon_root {
            out.push(canon);
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Discover narrowed user audio daemon runtime paths (`pipewire-0`, `pulse`) inside a validated
/// `$XDG_RUNTIME_DIR`.
///
/// Security invariants:
/// - `$XDG_RUNTIME_DIR` must be absolute, canonicalize to a real directory, not `/` or `$HOME`,
///   and (when `expected_uid` is `Some`) be owned by the current user (`uid == getuid()`).
/// - NEVER grants `$XDG_RUNTIME_DIR` wholesale, NEVER grants `pipewire-0-manager`, `*.lock`,
///   `wayland-*`, `bus`, `ssh-agent`, `gnupg`, `keyring`, or `hypr/*`.
/// - Enforces canonical containment inside `xdg_runtime_dir`.
pub fn discover_audio_runtime_paths_in(
    xdg_runtime_dir: &Path,
    home: &Path,
    expected_uid: Option<u32>,
) -> Vec<PathBuf> {
    if !xdg_runtime_dir.is_absolute() {
        return Vec::new();
    }
    let Ok(canon_rt) = std::fs::canonicalize(xdg_runtime_dir) else {
        return Vec::new();
    };
    let home_r = resolve_path_strict(home);
    if canon_rt == Path::new("/") || canon_rt == home_r {
        return Vec::new();
    }
    let Ok(meta) = std::fs::metadata(&canon_rt) else {
        return Vec::new();
    };
    if !meta.is_dir() {
        return Vec::new();
    }
    #[cfg(unix)]
    if let Some(uid) = expected_uid {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != uid {
            return Vec::new();
        }
    }
    #[cfg(not(unix))]
    let _ = expected_uid;

    let mut out = Vec::new();
    for name in ["pipewire-0", "pulse"] {
        let cand = canon_rt.join(name);
        if !cand.exists() {
            continue;
        }
        let Ok(canon) = std::fs::canonicalize(&cand) else {
            continue;
        };
        if !canon.starts_with(&canon_rt) || canon == canon_rt {
            continue;
        }
        let fname = canon.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if fname == "pipewire-0-manager" || fname.ends_with(".lock") {
            continue;
        }
        out.push(canon);
    }
    out.sort();
    out.dedup();
    out
}

impl SessionAccessModel {
    /// Build the single authoritative `SessionAccessModel` for one agent session using default
    /// hardware device access (`gpu: true, audio: false, camera: false`).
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
        Self::for_session_with_devices(
            project,
            worktrees,
            agent_rw_dirs,
            agent_ro_dirs,
            mailbox_dir,
            disk_grants,
            extra_projects,
            home,
            DeviceAccess::default(),
        )
    }

    /// Build the single authoritative `SessionAccessModel` for one agent session with explicit
    /// resolved hardware device permissions.
    #[allow(clippy::too_many_arguments)]
    pub fn for_session_with_devices(
        project: &Path,
        worktrees: &[PathBuf],
        agent_rw_dirs: &[PathBuf],
        agent_ro_dirs: &[PathBuf],
        mailbox_dir: Option<&Path>,
        disk_grants: &[DiskGrant],
        extra_projects: &[String],
        home: &Path,
        devices: DeviceAccess,
    ) -> Self {
        let xdg_rt = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        Self::for_session_with_devices_and_runtime(
            project,
            worktrees,
            agent_rw_dirs,
            agent_ro_dirs,
            mailbox_dir,
            disk_grants,
            extra_projects,
            home,
            devices,
            Path::new("/dev"),
            xdg_rt.as_deref(),
        )
    }

    /// Full constructor allowing deterministic tests to supply synthetic `/dev` and `$XDG_RUNTIME_DIR`.
    #[allow(clippy::too_many_arguments)]
    pub fn for_session_with_devices_and_runtime(
        project: &Path,
        worktrees: &[PathBuf],
        agent_rw_dirs: &[PathBuf],
        agent_ro_dirs: &[PathBuf],
        mailbox_dir: Option<&Path>,
        disk_grants: &[DiskGrant],
        extra_projects: &[String],
        home: &Path,
        devices: DeviceAccess,
        dev_root: &Path,
        xdg_runtime_dir: Option<&Path>,
    ) -> Self {
        let home_r = resolve_path_strict(home);
        let proj_r = resolve_path_strict(project);
        let temp_roots = standard_temp_roots();
        let mut rules: Vec<AccessRule> = Vec::new();
        let mut hidden_paths: Vec<PathBuf> = Vec::new();

        let add_rule = |rules: &mut Vec<AccessRule>, path: PathBuf, access: DiskAccess, tier: AccessTier, is_temp_root: bool| {
            let r = resolve_path_strict(&path);
            if is_kernel_excluded_secret_root(&r, &home_r).is_some() {
                return;
            }
            if let Some(existing) = rules
                .iter_mut()
                .find(|x| x.path == r && x.tier == tier && x.is_temp_root == is_temp_root && !x.is_agent_runtime)
            {
                existing.access = existing.access.union(access);
            } else {
                rules.push(AccessRule { path: r, access, tier, is_temp_root, is_agent_runtime: false, no_symlinks: false });
            }
        };

        // 1. System binaries, libraries, certs, cross-distro package roots (/snap, /home/linuxbrew),
        //    and proc/sys/etc (`ReadOnly`, R+X; system secret carve-outs are checked ahead of `ro_paths`).
        //    Narrow `/run` strictly to `/run/systemd/resolve` (never `/run` or `/run/user/$UID` wholesale).
        for sys in [
            "/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc", "/opt", "/nix",
            "/snap", "/home/linuxbrew", "/run/systemd/resolve", "/var/lib", "/proc", "/sys", "/dev",
        ] {
            add_rule(&mut rules, PathBuf::from(sys), DiskAccess::READ_EXEC, AccessTier::ReadOnly, false);
        }

        // 2. Standard OS temp roots (WorkspaceRw for strict subpaths `p != root`, kernel RW).
        for tmp_root in &temp_roots {
            add_rule(&mut rules, tmp_root.clone(), DiskAccess::READ_WRITE_EXEC, AccessTier::WorkspaceRw, true);
        }

        // 3. PTY, standard POSIX devices, & enabled hardware devices (`RuntimeRw`, kernel RW).
        for dev in [
            "/dev/null", "/dev/zero", "/dev/urandom", "/dev/random", "/dev/tty", "/dev/pts",
            "/dev/ptmx", "/dev/shm", "/dev/full",
        ] {
            add_rule(&mut rules, PathBuf::from(dev), DiskAccess::READ_WRITE, AccessTier::RuntimeRw, false);
        }
        for hw in discover_safe_hardware_devices_in(dev_root, devices) {
            add_rule(&mut rules, hw, DiskAccess::READ_WRITE, AccessTier::RuntimeRw, false);
        }
        if devices.gpu {
            add_rule(&mut rules, home_r.join(".nv"), DiskAccess::READ_WRITE, AccessTier::RuntimeRw, false);
        }
        if devices.audio {
            if let Some(rt) = xdg_runtime_dir {
                for audio_rt in discover_audio_runtime_paths_in(rt, &home_r, current_euid()) {
                    add_rule(&mut rules, audio_rt, DiskAccess::READ_WRITE, AccessTier::RuntimeRw, false);
                }
            }
            add_rule(&mut rules, home_r.join(".config/pipewire"), DiskAccess::READ, AccessTier::ReadOnly, false);
            if let Some(xc) = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()) {
                add_rule(&mut rules, xc.join("pipewire"), DiskAccess::READ, AccessTier::ReadOnly, false);
            }
        }

        // 4. User toolchains, version managers, & narrowed package caches under `$HOME`.
        //    NEVER grant `$HOME`, `~/.cargo`, or `~/.npm` wholesale!
        let xdg_cfg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
        let xdg_data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
        let xdg_cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
        let xdg_state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|p| p.is_absolute());

        // Read-only toolchain configs & binaries (`~/.cargo/config.toml`, `~/.cargo/bin`, `~/.rustup`, mise, etc.).
        add_rule(&mut rules, home_r.join(".cargo/config.toml"), DiskAccess::READ, AccessTier::ReadOnly, false);
        add_rule(&mut rules, home_r.join(".cargo/config"), DiskAccess::READ, AccessTier::ReadOnly, false);
        add_rule(&mut rules, home_r.join(".cargo/bin"), DiskAccess::READ_EXEC, AccessTier::ReadOnly, false);

        for sub in ["mise", "uv", "pip", "npm", "yarn", "pnpm", "bun", "node", "nix", "git", "direnv", "dt"] {
            add_rule(&mut rules, home_r.join(".config").join(sub), DiskAccess::READ_EXEC, AccessTier::ReadOnly, false);
            if let Some(ref xc) = xdg_cfg {
                add_rule(&mut rules, xc.join(sub), DiskAccess::READ_EXEC, AccessTier::ReadOnly, false);
            }
        }
        for sub in ["mise", "uv", "pnpm", "fnm", "nvm", "volta", "npm"] {
            add_rule(&mut rules, home_r.join(".local/share").join(sub), DiskAccess::READ_EXEC, AccessTier::ReadOnly, false);
            if let Some(ref xd) = xdg_data {
                add_rule(&mut rules, xd.join(sub), DiskAccess::READ_EXEC, AccessTier::ReadOnly, false);
            }
        }
        for ro_home in [
            ".local/bin",
            ".rustup", ".nvm", ".fnm", ".pyenv", ".asdf", ".mise", ".bun", ".volta",
            ".nix-profile", ".gitconfig", ".tool-versions", ".mise.toml",
        ] {
            add_rule(&mut rules, home_r.join(ro_home), DiskAccess::READ_EXEC, AccessTier::ReadOnly, false);
        }

        // Non-secret absolute `$PATH` entries (cross-distro toolchains, custom shims/bins).
        let home_parent = home_r.parent();
        if let Ok(path_env) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_env) {
                if !dir.is_absolute() || dir == Path::new("/") || dir == home_r {
                    continue;
                }
                if home_parent.is_some_and(|hp| dir == hp) {
                    continue;
                }
                // Never accidentally grant wholesale ~/.cargo or ~/.npm via PATH.
                if dir == home_r.join(".cargo") || dir == home_r.join(".npm") {
                    continue;
                }
                add_rule(&mut rules, dir.clone(), DiskAccess::READ_EXEC, AccessTier::ReadOnly, false);
                if let Some(venv_root) = venv_root_for_path_entry(&dir, &home_r) {
                    add_rule(&mut rules, venv_root, DiskAccess::READ_EXEC, AccessTier::ReadOnly, false);
                }
            }
        }

        // Narrowed `RuntimeRw` caches (kernel RW so builds/installs run; NOT auto-writable by agent tool calls).
        for cargo_rw in [
            ".cargo/registry",
            ".cargo/git",
            ".cargo/.package-cache",
            ".cargo/.package-cache-mutate",
            ".cargo/.global-cache",
        ] {
            add_rule(&mut rules, home_r.join(cargo_rw), DiskAccess::READ_WRITE_EXEC, AccessTier::RuntimeRw, false);
        }
        // Cached npm adapters in `~/.npm/_npx` are strictly ReadOnly (`READ_EXEC`) so a confined chat
        // can never poison cached ACP adapters; confined chats receive a per-session temp `npm_config_cache`.
        add_rule(&mut rules, home_r.join(".npm/_npx"), DiskAccess::READ_EXEC, AccessTier::ReadOnly, false);
        for npm_rw in [".npm/_logs", ".npm/_prebuilds"] {
            add_rule(&mut rules, home_r.join(npm_rw), DiskAccess::READ_WRITE_EXEC, AccessTier::RuntimeRw, false);
        }
        let state_dirs_snap = gateway_state_dirs().read().unwrap().clone();
        // Safe non-secret state subdirs only (NEVER wholesale `~/.cache`, `~/.local/state`, `~/.local/state/dt`, or `pioneer*`).
        // Enumerate real non-symlink children of `~/.cache` (and `$XDG_CACHE_HOME`), excluding `sccache`/`ccache`
        // so confined agents cannot poison the owner's personal compiler cache.
        add_safe_cache_children(&mut rules, &home_r.join(".cache"), &home_r, &state_dirs_snap);
        for rw_home in [
            ".local/state/mise",
            ".local/state/nix",
            ".local/state/nvim",
            ".local/share/dioxus",
            ".pnpm-store",
        ] {
            add_rule(&mut rules, home_r.join(rw_home), DiskAccess::READ_WRITE_EXEC, AccessTier::RuntimeRw, false);
        }
        if let Some(ref xd) = xdg_data {
            add_rule(&mut rules, xd.join("dioxus"), DiskAccess::READ_WRITE_EXEC, AccessTier::RuntimeRw, false);
        }
        if let Some(xc) = xdg_cache {
            add_safe_cache_children(&mut rules, &xc, &home_r, &state_dirs_snap);
        }
        if let Some(xs) = xdg_state {
            for sub in ["mise", "nix", "nvim"] {
                add_rule(&mut rules, xs.join(sub), DiskAccess::READ_WRITE_EXEC, AccessTier::RuntimeRw, false);
            }
        }

        // 5. Built-in Global Read: non-secret `~/.local/share/pioneer-*` directories.
        //    CRITICAL: NEVER grant `~/.local/share/pioneer-chat` wholesale (`{prod,test}/state/` holds keys).
        if let Ok(rd) = std::fs::read_dir(home_r.join(".local/share")) {
            for e in rd.flatten() {
                let name = e.file_name();
                let name_s = name.to_string_lossy();
                if name_s == "pioneer-chat" {
                    for sub in ["releases", "promotes"] {
                        add_rule(&mut rules, e.path().join(sub), DiskAccess::READ_EXEC, AccessTier::ReadOnly, false);
                    }
                } else if name_s.starts_with("pioneer-") {
                    add_rule(&mut rules, e.path(), DiskAccess::READ_EXEC, AccessTier::ReadOnly, false);
                }
            }
        }

        // 6. Built-in Global Write: Pioneer messaging mailbox (`WorkspaceRw`, without symlink creation).
        if let Some(mb) = mailbox_dir {
            let r = resolve_path_strict(mb);
            if is_kernel_excluded_secret_root_with_state(&r, &home_r, &state_dirs_snap).is_none() {
                if let Some(existing) = rules
                    .iter_mut()
                    .find(|x| x.path == r && x.tier == AccessTier::WorkspaceRw && !x.is_temp_root && !x.is_agent_runtime)
                {
                    existing.access = existing.access.union(DiskAccess::READ_WRITE);
                    existing.no_symlinks = true;
                } else {
                    rules.push(AccessRule {
                        path: r,
                        access: DiskAccess::READ_WRITE,
                        tier: AccessTier::WorkspaceRw,
                        is_temp_root: false,
                        is_agent_runtime: false,
                        no_symlinks: true,
                    });
                }
            }
        }

        // 7. Agent's resolved footprint (`RuntimeRw` for own state, `ReadOnly` for shared/config RO),
        //    plus single-file `READ_EXEC` on our own `current_exe()` so `--pre-tool-guard` runs cleanly
        //    inside sealed releases, `target/{debug,release}`, and `deploy/precheck`.
        if let Ok(exe) = std::env::current_exe() {
            let exe_r = resolve_path_strict(&exe);
            if exe_r.is_file() {
                add_rule(&mut rules, exe_r, DiskAccess::READ_EXEC, AccessTier::ReadOnly, false);
            }
        }
        for d in agent_rw_dirs {
            if is_symlink_inside_excluded_root(d, &home_r, &state_dirs_snap) {
                continue;
            }
            let r = resolve_path_strict(d);
            let is_sccache_tmp = is_gateway_sccache_tmp_dir(d, &r, &home_r, &state_dirs_snap);
            if is_kernel_excluded_secret_root_with_state(&r, &home_r, &state_dirs_snap).is_some()
                && !is_gateway_agent_runtime_subdir(&r, &home_r, &state_dirs_snap)
                && !is_gateway_session_cache_dir(&r, &home_r, &state_dirs_snap)
                && !is_sccache_tmp
            {
                continue;
            }
            let rw_access = if is_sccache_tmp { DiskAccess::READ_WRITE } else { DiskAccess::READ_WRITE_EXEC };
            let rw_no_symlinks = is_sccache_tmp;
            if let Some(existing) = rules
                .iter_mut()
                .find(|x| x.path == r && x.tier == AccessTier::RuntimeRw && !x.is_temp_root && x.is_agent_runtime)
            {
                existing.access = existing.access.union(rw_access);
                existing.no_symlinks = existing.no_symlinks || rw_no_symlinks;
            } else {
                rules.push(AccessRule {
                    path: r,
                    access: rw_access,
                    tier: AccessTier::RuntimeRw,
                    is_temp_root: false,
                    is_agent_runtime: true,
                    no_symlinks: rw_no_symlinks,
                });
            }
        }
        for d in agent_ro_dirs {
            if is_symlink_inside_excluded_root(d, &home_r, &state_dirs_snap) {
                continue;
            }
            let r = resolve_path_strict(d);
            let is_runtime_session = is_gateway_runtime_session_dir(&r, &home_r, &state_dirs_snap);
            let is_sccache_conf = is_gateway_sccache_empty_conf(d, &r, &home_r, &state_dirs_snap);
            if is_kernel_excluded_secret_root_with_state(&r, &home_r, &state_dirs_snap).is_some()
                && !is_gateway_cache_shims_dir(&r, &home_r, &state_dirs_snap)
                && !is_runtime_session
                && !is_sccache_conf
            {
                continue;
            }
            let ro_access = if is_runtime_session || is_sccache_conf {
                DiskAccess::READ
            } else {
                DiskAccess::READ_EXEC
            };
            let ro_no_symlinks = is_sccache_conf;
            if let Some(existing) = rules
                .iter_mut()
                .find(|x| x.path == r && x.tier == AccessTier::ReadOnly && !x.is_temp_root && x.is_agent_runtime)
            {
                existing.access = existing.access.union(ro_access);
                existing.no_symlinks = existing.no_symlinks || ro_no_symlinks;
            } else {
                rules.push(AccessRule {
                    path: r,
                    access: ro_access,
                    tier: AccessTier::ReadOnly,
                    is_temp_root: false,
                    is_agent_runtime: true,
                    no_symlinks: ro_no_symlinks,
                });
            }
        }

        // 8. Active project folder (`WorkspaceRw`, R+W+X) + verified parent `.git` common-dir (RW only,
        //    no exec) when `proj_r/.git` is a linked worktree file + ancestor toolchain config files (RO).
        //    Never grant RWX to arbitrary sibling worktrees reported by `git worktree list` (a forged
        //    `.git/worktrees/*/gitdir` must never widen Landlock RWX outside `proj_r`).
        let _ = worktrees;
        add_rule(&mut rules, proj_r.clone(), DiskAccess::READ_WRITE_EXEC, AccessTier::WorkspaceRw, false);
        if let Some(git_common) = linked_worktree_git_common_dir(&proj_r, &home_r) {
            add_rule(&mut rules, git_common, DiskAccess::READ_WRITE, AccessTier::RuntimeRw, false);
        }
        for anc in proj_r.ancestors().skip(1) {
            if anc == Path::new("/") {
                break;
            }
            for rel in [".cargo/config.toml", ".cargo/config", ".mise.toml", ".tool-versions"] {
                let cfg = anc.join(rel);
                if cfg.is_file() {
                    add_rule(&mut rules, cfg, DiskAccess::READ, AccessTier::ReadOnly, false);
                }
            }
        }

        // 9. Legacy `permissions.projects` folders (`ReadOnly`, R).
        for p in extra_projects {
            let pb = PathBuf::from(p);
            if pb.is_absolute() {
                add_rule(&mut rules, pb, DiskAccess::READ, AccessTier::ReadOnly, false);
            }
        }

        // 10. Persisted Folder Exceptions (Global inherits everywhere; Project applies when matching).
        //     Logical rules are retained even if the directory doesn't currently exist on disk.
        let proj_str = proj_r.to_string_lossy();
        for g in disk_grants {
            let applies = match &g.scope {
                GrantScope::Global => true,
                GrantScope::Project { folder } => resolve_path_strict(Path::new(folder)) == proj_r || folder == proj_str.as_ref(),
                GrantScope::Chat { .. } => false,
            };
            if !applies {
                continue;
            }
            let target = PathBuf::from(&g.path);
            let tier = if g.access.write { AccessTier::WorkspaceRw } else { AccessTier::ReadOnly };
            add_rule(&mut rules, target.clone(), g.access, tier, false);
            if let Some(git_common) = linked_worktree_git_common_dir(&target, &home_r) {
                let git_access = DiskAccess { read: g.access.read, write: g.access.write, exec: false };
                if git_access.read || git_access.write {
                    add_rule(&mut rules, git_common, git_access, AccessTier::RuntimeRw, false);
                }
            }
            for anc in resolve_path_strict(&target).ancestors().skip(1) {
                if anc == Path::new("/") {
                    break;
                }
                for rel in [".cargo/config.toml", ".cargo/config", ".mise.toml", ".tool-versions"] {
                    let cfg = anc.join(rel);
                    if cfg.is_file() {
                        add_rule(&mut rules, cfg, DiskAccess::READ, AccessTier::ReadOnly, false);
                    }
                }
            }
        }

        // 11. Explicit hidden paths list for mount-based fallback (`bwrap`).
        for secret in FORBIDDEN_HOME_ROOTS {
            let p = home_r.join(secret);
            if p.exists() {
                hidden_paths.push(p);
            }
        }
        for md in gateway_mail_dirs().read().unwrap().iter() {
            if md.exists() && !hidden_paths.contains(md) {
                hidden_paths.push(md.clone());
            }
        }

        Self {
            project: proj_r,
            home: home_r,
            temp_roots,
            rules,
            hidden_paths,
            scratch_scoped_runtime: false,
        }
    }

    /// Mark this session's agent runtime rules as scratch-scoped (for agents whose `RuntimeFootprint`
    /// declares `session_scratch`).
    pub fn with_scratch_scoped_runtime(mut self, enabled: bool) -> Self {
        self.scratch_scoped_runtime = enabled;
        self
    }

    fn expand_target_abs(&self, path: &Path) -> PathBuf {
        if let Some(s) = path.to_str() {
            if let Some(rest) = s
                .strip_prefix("~/")
                .or_else(|| s.strip_prefix("$HOME/"))
                .or_else(|| s.strip_prefix("${HOME}/"))
            {
                return self.home.join(rest);
            }
            if matches!(s, "~" | "$HOME" | "${HOME}") {
                return self.home.clone();
            }
        }
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.project.join(path)
        }
    }

    fn normalize_lexical(path: &Path) -> PathBuf {
        let mut cur = PathBuf::new();
        for comp in path.components() {
            match comp {
                Component::Prefix(p) => cur.push(p.as_os_str()),
                Component::RootDir => cur.push(Component::RootDir.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir => {
                    if cur.parent().is_some() {
                        cur.pop();
                    }
                }
                Component::Normal(seg) => cur.push(seg),
            }
        }
        cur
    }

    /// Resolve a potentially relative path against `self.project` and normalize symlinks strictly.
    pub fn resolve_target(&self, path: &Path) -> PathBuf {
        resolve_path_strict(&self.expand_target_abs(path))
    }

    /// Return true when `path` (either lexically before symlink expansion or after strict resolution)
    /// targets a secret/sensitive path or a scratch-scoped agent runtime directory.
    pub fn touches_protected_runtime_or_secret(&self, path: &Path) -> bool {
        let r = self.resolve_target(path);
        if is_kernel_excluded_secret_root(&r, &self.home).is_some()
            || is_sensitive_file_carveout(&r, &self.home).is_some()
        {
            return true;
        }
        if !self.scratch_scoped_runtime {
            return false;
        }
        if self.rules.iter().any(|rule| rule.is_agent_runtime && r.starts_with(&rule.path)) {
            return true;
        }
        let lex = Self::normalize_lexical(&self.expand_target_abs(path));
        self.rules.iter().any(|rule| rule.is_agent_runtime && lex.starts_with(&rule.path))
    }

    /// Strict evaluation order for reads:
    /// 1. Kernel-excluded secret root -> HardBlock (when sandboxed) or SecretManualApproval
    /// 2. Sensitive file / system secret carve-out (BEFORE ro_paths/workspace_rw/runtime_rw) -> SecretManualApproval
    /// 3. Covered by non-agent-runtime read rules -> Allow
    /// 4. Outside -> calm Outside prompt (`Reads outside project`) with suggested folder
    pub fn evaluate_read(&self, path: &Path, sandbox_active_in_process: bool) -> PathDecision {
        self.evaluate_read_with_scratch(path, sandbox_active_in_process, &[])
    }

    /// Strict evaluation order for reads with optional host-verified per-session agent scratch carve-outs:
    /// 1. Kernel-excluded secret root -> HardBlock (when sandboxed) or SecretManualApproval
    /// 2. Sensitive file / system secret carve-out -> SecretManualApproval
    /// 3. Declared `SessionScratch.exclude` (e.g. `.system_generated/`) -> Outside prompt (never auto-allowed)
    /// 4. Host-verified per-session scratch read coverage (strict child of `s.root`, `r != s.root`,
    ///    not excluded, and `RuntimeRw` covers both `s.root` and `r`) -> Allow
    /// 5. Covered by non-agent-runtime read rules (`WorkspaceRw` / `ReadOnly` / toolchain caches) -> Allow
    /// 6. Outside (including sibling session scratch, agent config/state dirs like `~/.gemini/config`
    ///    and `~/.gemini/settings.json`, and symlink escapes) -> Outside prompt
    pub fn evaluate_read_with_scratch(
        &self,
        path: &Path,
        sandbox_active_in_process: bool,
        scratches: &[SessionScratch],
    ) -> PathDecision {
        self.evaluate_read_with_opt_ins(path, sandbox_active_in_process, scratches, &SessionOptIns::default())
    }

    /// Strict evaluation order for reads with per-session scratch carve-outs and rendered-page
    /// opt-ins (`security-postures-preview`).
    pub fn evaluate_read_with_opt_ins(
        &self,
        path: &Path,
        sandbox_active_in_process: bool,
        scratches: &[SessionScratch],
        opt_ins: &SessionOptIns,
    ) -> PathDecision {
        let r = self.resolve_target(path);
        if let Some(sec) = is_kernel_excluded_secret_root(&r, &self.home) {
            return if sandbox_active_in_process {
                PathDecision::HardBlock {
                    reason: format!("Blocked by OS file protection — secret directory ({sec}) cannot be accessed from a sandboxed chat"),
                }
            } else {
                PathDecision::SecretManualApproval {
                    reason: format!("reads secret/credential path ({sec})"),
                }
            };
        }
        if let Some(sec) = is_sensitive_file_carveout(&r, &self.home) {
            let env_opted_in = opt_ins.project_env
                && r.starts_with(&self.project)
                && is_env_filename(&sec);
            if !env_opted_in {
                return PathDecision::SecretManualApproval {
                    reason: format!("reads sensitive/credential file ({sec})"),
                };
            }
        }
        // Check `SessionScratch.exclude` (e.g. `.system_generated/`) strictly BEFORE allowing own-scratch reads.
        if scratches.iter().any(|s| s.exclude.iter().any(|ex| r.starts_with(ex))) {
            let suggested = suggest_folder_for(&r);
            return PathDecision::Outside { path: r, suggested_folder: suggested, needed: DiskAccess::READ };
        }
        if self.has_session_scratch_coverage(&r, scratches) {
            return PathDecision::Allow;
        }
        if self.has_read_coverage(&r) {
            return PathDecision::Allow;
        }
        let suggested = suggest_folder_for(&r);
        PathDecision::Outside { path: r, suggested_folder: suggested, needed: DiskAccess::READ }
    }

    /// Strict evaluation order for writes/deletes ( §2.2):
    /// 1. Kernel-excluded secret root -> HardBlock (when sandboxed) or SecretManualApproval
    /// 2. Sensitive file carve-out -> SecretManualApproval
    /// 3. Security/agent config path -> SecurityConfigManualApproval
    /// 4. Standard OS temp root itself -> TempRootManualApproval
    /// 5. Covered by `WorkspaceRw` with `access.write` -> Allow
    /// 6. Covered by `RuntimeRw` -> RuntimeRwPrompt (never silently auto-allowed for tool writes!)
    /// 7. Outside -> Outside prompt with suggested folder
    pub fn evaluate_write(&self, path: &Path, sandbox_active_in_process: bool) -> PathDecision {
        self.evaluate_write_with_scratch(path, sandbox_active_in_process, &[])
    }

    /// Strict evaluation order for writes/deletes with optional per-session agent scratch carve-outs
    ///
    /// 1. Kernel-excluded secret root -> HardBlock (when sandboxed) or SecretManualApproval
    /// 2. Sensitive file carve-out -> SecretManualApproval
    /// 3. Security/agent config path -> SecurityConfigManualApproval
    /// 4. Standard OS temp root itself -> TempRootManualApproval
    /// 5. Covered by `WorkspaceRw` with `access.write` -> Allow
    /// 5b. Covered by declared per-session scratch (ALL FOUR conditions: strict child of `s.root`,
    ///     `r != s.root`, not under any `s.exclude` prefix, and `s.root` covered by `RuntimeRw`) -> Allow
    /// 6. Covered by `RuntimeRw` -> RuntimeRwPrompt (never silently auto-allowed for tool writes!)
    /// 7. Outside -> Outside prompt with suggested folder
    pub fn evaluate_write_with_scratch(
        &self,
        path: &Path,
        sandbox_active_in_process: bool,
        scratches: &[SessionScratch],
    ) -> PathDecision {
        self.evaluate_write_with_opt_ins(path, sandbox_active_in_process, scratches, &SessionOptIns::default())
    }

    /// Strict evaluation order for writes/deletes with per-session scratch carve-outs and
    /// rendered-page opt-ins (`security-postures-preview`). `.mcp.json` and `.git/hooks` are
    /// unconditionally locked and never bypassed by any opt-in.
    pub fn evaluate_write_with_opt_ins(
        &self,
        path: &Path,
        sandbox_active_in_process: bool,
        scratches: &[SessionScratch],
        opt_ins: &SessionOptIns,
    ) -> PathDecision {
        let r = self.resolve_target(path);
        if let Some(sec) = is_kernel_excluded_secret_root(&r, &self.home) {
            return if sandbox_active_in_process {
                PathDecision::HardBlock {
                    reason: format!("Blocked by OS file protection — secret directory ({sec}) cannot be modified from a sandboxed chat"),
                }
            } else {
                PathDecision::SecretManualApproval {
                    reason: format!("modifies secret/credential path ({sec})"),
                }
            };
        }
        if let Some(sec) = is_sensitive_file_carveout(&r, &self.home) {
            let env_opted_in = opt_ins.project_env
                && r.starts_with(&self.project)
                && is_env_filename(&sec);
            if !env_opted_in {
                return PathDecision::SecretManualApproval {
                    reason: format!("modifies sensitive/credential file ({sec})"),
                };
            }
        }
        if let Some(cfg) = is_security_config_path(&r, &self.home) {
            let in_project = r.starts_with(&self.project);
            let opted_in = in_project
                && ((opt_ins.project_env && cfg == ".envrc")
                    || (opt_ins.chat_agents_dir && cfg == ".agents")
                    || (opt_ins.chat_cargo_config && cfg == ".cargo/config.toml"));
            if !opted_in {
                return PathDecision::SecurityConfigManualApproval {
                    reason: format!("modifies Pioneer/agent security config ({cfg})"),
                };
            }
        }
        if self.temp_roots.iter().any(|t| r == *t) {
            return PathDecision::TempRootManualApproval {
                reason: format!("targets standard OS temp root ({})", r.display()),
            };
        }
        if self.has_workspace_write_coverage(&r) {
            return PathDecision::Allow;
        }
        if self.has_session_scratch_coverage(&r, scratches) {
            return PathDecision::Allow;
        }
        if self.has_runtime_rw_coverage(&r) {
            return PathDecision::RuntimeRwPrompt {
                path: r.clone(),
                reason: format!("writes to runtime/cache path ({})", r.display()),
            };
        }
        let suggested = suggest_folder_for(&r);
        PathDecision::Outside { path: r, suggested_folder: suggested, needed: DiskAccess::READ_WRITE }
    }

    /// Strict evaluation order for direct script/binary execution ( §2.2).
    pub fn evaluate_exec(&self, path: &Path, sandbox_active_in_process: bool) -> PathDecision {
        let r = self.resolve_target(path);
        if let Some(sec) = is_kernel_excluded_secret_root(&r, &self.home) {
            return if sandbox_active_in_process {
                PathDecision::HardBlock {
                    reason: format!("Blocked by OS file protection — secret directory ({sec}) cannot be executed from a sandboxed chat"),
                }
            } else {
                PathDecision::SecretManualApproval {
                    reason: format!("executes from secret/credential path ({sec})"),
                }
            };
        }
        if self.has_exec_coverage(&r) {
            return PathDecision::Allow;
        }
        let suggested = suggest_folder_for(&r);
        PathDecision::Outside { path: r, suggested_folder: suggested, needed: DiskAccess::READ_EXEC }
    }

    fn has_read_coverage(&self, resolved: &Path) -> bool {
        self.rules.iter().any(|rule| {
            rule.access.read
                && !(self.scratch_scoped_runtime && rule.is_agent_runtime)
                && resolved.starts_with(&rule.path)
        })
    }

    fn has_workspace_write_coverage(&self, resolved: &Path) -> bool {
        self.rules.iter().any(|rule| {
            rule.tier == AccessTier::WorkspaceRw
                && rule.access.write
                && if rule.is_temp_root {
                    resolved.starts_with(&rule.path) && resolved != rule.path
                } else {
                    resolved.starts_with(&rule.path)
                }
        })
    }

    fn has_runtime_rw_coverage(&self, resolved: &Path) -> bool {
        self.rules.iter().any(|rule| {
            rule.tier == AccessTier::RuntimeRw && rule.access.write && resolved.starts_with(&rule.path)
        })
    }

    /// Strict 4-condition per-session scratch predicate (shared by read and write evaluation):
    /// 1. `resolved.starts_with(&s.root)`
    /// 2. `resolved != s.root` (so deleting/mutating the session brain root itself still prompts)
    /// 3. `!s.exclude.iter().any(|ex| resolved.starts_with(ex))` (e.g. `.system_generated/` transcripts stay protected)
    /// 4. `self.has_runtime_rw_coverage(&s.root)` AND `self.has_runtime_rw_coverage(resolved)`
    ///    (proves Wall 1 Landlock coverage and defeats symlinks escaping the footprint)
    fn has_session_scratch_coverage(&self, resolved: &Path, scratches: &[SessionScratch]) -> bool {
        scratches.iter().any(|s| {
            resolved.starts_with(&s.root)
                && resolved != s.root
                && !s.exclude.iter().any(|ex| resolved.starts_with(ex))
                && self.has_runtime_rw_coverage(&s.root)
                && self.has_runtime_rw_coverage(resolved)
        })
    }

    fn has_exec_coverage(&self, resolved: &Path) -> bool {
        self.rules.iter().any(|rule| rule.access.exec && resolved.starts_with(&rule.path))
    }

    /// Materialize this logical `SessionAccessModel` into an OS `SandboxProfile` containing ONLY
    /// currently-existing paths (merging overlapping paths by unioning their `DiskAccess` flags).
    pub fn to_sandbox_profile(&self) -> SandboxProfile {
        let mut merged: Vec<SandboxRule> = Vec::new();
        let state_dirs_snap = gateway_state_dirs().read().unwrap().clone();
        for rule in &self.rules {
            if !rule.path.exists() {
                continue;
            }
            // Close TOCTOU link swaps between model creation and profile materialization:
            // never follow a symlink planted under an excluded root or on any `no_symlinks` rule.
            if (rule.is_agent_runtime || rule.no_symlinks)
                && is_symlink_inside_excluded_root(&rule.path, &self.home, &state_dirs_snap)
            {
                continue;
            }
            let r = resolve_path_strict(&rule.path);
            if rule.no_symlinks {
                let is_link = std::fs::symlink_metadata(&rule.path)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(true);
                if is_link || r != rule.path {
                    continue;
                }
            }
            if is_kernel_excluded_secret_root_with_state(&r, &self.home, &state_dirs_snap).is_some()
                && !(rule.tier == AccessTier::RuntimeRw
                    && rule.is_agent_runtime
                    && (is_gateway_agent_runtime_subdir(&r, &self.home, &state_dirs_snap)
                        || is_gateway_session_cache_dir(&r, &self.home, &state_dirs_snap)
                        || is_gateway_sccache_tmp_dir(&rule.path, &r, &self.home, &state_dirs_snap)))
                && !(rule.tier == AccessTier::ReadOnly
                    && rule.is_agent_runtime
                    && !rule.access.write
                    && (is_gateway_cache_shims_dir(&r, &self.home, &state_dirs_snap)
                        || is_gateway_runtime_session_dir(&r, &self.home, &state_dirs_snap)
                        || is_gateway_sccache_empty_conf(&rule.path, &r, &self.home, &state_dirs_snap)))
            {
                continue;
            }
            if let Some(existing) = merged.iter_mut().find(|x| x.path == r) {
                existing.access = existing.access.union(rule.access);
                existing.is_temp_root = existing.is_temp_root || rule.is_temp_root;
                existing.no_symlinks = existing.no_symlinks || rule.no_symlinks;
            } else {
                merged.push(SandboxRule { path: r, access: rule.access, is_temp_root: rule.is_temp_root, no_symlinks: rule.no_symlinks });
            }
        }
        let mut read_paths = Vec::new();
        let mut read_write_paths = Vec::new();
        for r in &merged {
            if r.access.write {
                read_write_paths.push(r.path.clone());
            } else if r.access.read {
                read_paths.push(r.path.clone());
            }
        }
        SandboxProfile {
            rules: merged,
            read_paths,
            read_write_paths,
            hidden_paths: self.hidden_paths.clone(),
            dbus_proxy_socket: None,
            resolve_unix_only_dirs: Vec::new(),
            deny_network: false,
        }
    }
}

fn is_env_filename(name: &str) -> bool {
    let lc = name.to_ascii_lowercase();
    lc == ".env" || lc.starts_with(".env.")
}

fn suggest_folder_for(resolved: &Path) -> PathBuf {
    if resolved.is_dir() {
        resolved.to_path_buf()
    } else {
        resolved.parent().map(Path::to_path_buf).unwrap_or_else(|| resolved.to_path_buf())
    }
}

#[cfg(test)]
mod secret_root_tests {
    use super::*;

    #[test]
    fn packaged_pioneer_secret_roots_and_dynamic_state_dir_are_kernel_excluded() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!("pioneer-sec-roots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let pioneer = home.join(".pioneer");
        let pioneer_bin = pioneer.join("bin");
        let pioneer_gw = pioneer.join("data/gateway");
        let pioneer_gw_state = pioneer_gw.join("state");
        let pioneer_prev = pioneer.join("previous");
        let custom_state = base.join("custom-gateway-state");
        let proj = home.join("projects/app");
        for d in [&pioneer_bin, &pioneer_gw_state, &pioneer_prev, &custom_state, &proj] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(pioneer.join("secrets"), "API_KEY=supersecret\n").unwrap();
        std::fs::write(pioneer.join("config"), "[gateway]\nport = 8700\n").unwrap();
        std::fs::write(pioneer_gw_state.join("settings-key"), "k\n").unwrap();
        std::fs::write(custom_state.join("permissions.json"), "{}\n").unwrap();
        std::fs::write(pioneer_bin.join("uv"), "#!/bin/sh\n").unwrap();

        // Symlinks and `..` traversal attempts targeting packaged secrets and custom state_dir
        let link_secrets = proj.join("sneaky-secrets");
        let link_gw = proj.join("sneaky-gw");
        let link_state = proj.join("sneaky-state");
        std::os::unix::fs::symlink(pioneer.join("secrets"), &link_secrets).unwrap();
        std::os::unix::fs::symlink(&pioneer_gw, &link_gw).unwrap();
        std::os::unix::fs::symlink(&custom_state, &link_state).unwrap();

        let extra = vec![custom_state.clone()];
        let must_block = [
            pioneer.clone(),
            pioneer.join("secrets"),
            pioneer.join("config"),
            pioneer_gw.clone(),
            pioneer_gw_state.clone(),
            pioneer_gw_state.join("settings-key"),
            pioneer_prev.clone(),
            pioneer_prev.join("secrets"),
            custom_state.clone(),
            custom_state.join("permissions.json"),
            proj.join("../../.pioneer/secrets"),
            proj.join("../../.pioneer/data/gateway/state"),
            link_secrets.clone(),
            link_gw.join("state/settings-key"),
            link_state.join("permissions.json"),
        ];
        for p in &must_block {
            let r = resolve_path_strict(p);
            assert!(
                is_kernel_excluded_secret_root_with_state(&r, &home, &extra).is_some(),
                "expected kernel exclusion for {} (resolved: {})",
                p.display(),
                r.display()
            );
        }

        // Packaged binaries under ~/.pioneer/bin remain usable (not secrets).
        let bin_r = resolve_path_strict(&pioneer_bin.join("uv"));
        assert!(
            is_kernel_excluded_secret_root_with_state(&bin_r, &home, &extra).is_none(),
            "~/.pioneer/bin/uv must stay usable"
        );

        // Register dynamic state_dir globally and confirm SessionAccessModel rejects grants to it + ~/.pioneer/secrets.
        register_gateway_state_dir(&custom_state);
        assert!(
            is_kernel_excluded_secret_root(&resolve_path_strict(&custom_state.join("permissions.json")), &home).is_some()
        );
        let evil_grants = vec![
            DiskGrant {
                id: "g1".into(),
                path: pioneer.join("secrets").display().to_string(),
                access: DiskAccess::READ,
                scope: GrantScope::Global,
                created_at: "now".into(),
                missing: false,
            },
            DiskGrant {
                id: "g2".into(),
                path: pioneer_gw.display().to_string(),
                access: DiskAccess::READ_WRITE,
                scope: GrantScope::Global,
                created_at: "now".into(),
                missing: false,
            },
            DiskGrant {
                id: "g3".into(),
                path: custom_state.display().to_string(),
                access: DiskAccess::READ_WRITE,
                scope: GrantScope::Global,
                created_at: "now".into(),
                missing: false,
            },
            DiskGrant {
                id: "g4".into(),
                path: link_secrets.display().to_string(),
                access: DiskAccess::READ,
                scope: GrantScope::Global,
                created_at: "now".into(),
                missing: false,
            },
        ];
        let prof = SessionAccessModel::for_session(&proj, &[], &[], &[], None, &evil_grants, &[], &home)
            .to_sandbox_profile();
        assert!(!prof.allows_read(&pioneer.join("secrets")), "~/.pioneer/secrets must never enter SandboxProfile");
        assert!(!prof.allows_read(&pioneer_gw_state.join("settings-key")), "~/.pioneer/data/gateway must never enter SandboxProfile");
        assert!(!prof.allows_read(&custom_state.join("permissions.json")), "dynamic state_dir must never enter SandboxProfile");
        assert!(prof.allows_write(&proj.join("src.txt")), "legitimate project remains writable");

        // Harness runtime subdirs (`harness-sessions` and `review`) passed via trusted `agent_rw_dirs`
        // ARE writable for harness sessions, while `state_dir` secrets & `services/` stay strictly blocked
        // and services (`agent_rw_dirs = &[]`) get ZERO access to `harness-sessions` or `review`.
        let hs = custom_state.join("harness-sessions");
        let rv = custom_state.join("review");
        let svcs = custom_state.join("services");
        for d in [&hs, &rv, &svcs] {
            std::fs::create_dir_all(d).unwrap();
        }
        let harness_prof = SessionAccessModel::for_session(
            &proj,
            &[],
            &[hs.clone(), rv.clone(), svcs.clone(), custom_state.clone()],
            &[],
            None,
            &[],
            &[],
            &home,
        )
        .to_sandbox_profile();
        assert!(harness_prof.allows_write(&hs.join("s1.json")), "harness-sessions must be writable for harness");
        assert!(harness_prof.allows_write(&rv.join("s1/a")), "review dir must be writable for harness");
        assert!(!harness_prof.allows_read(&custom_state.join("permissions.json")), "state_dir root & permissions.json must stay blocked");
        assert!(!harness_prof.allows_read(&svcs.join("web.sandbox.json")), "state_dir/services must stay blocked even in agent_rw_dirs");
        assert!(!prof.allows_read(&hs.join("s1.json")), "services (empty agent_rw_dirs) must NOT read harness-sessions");
        assert!(!prof.allows_read(&rv.join("s1/a")), "services (empty agent_rw_dirs) must NOT read review");

        // Python virtualenv on `$PATH` (`<venv>/bin` with `<venv>/pyvenv.cfg`): helper detects `<venv>`
        // cleanly, never matches non-venv `/usr/bin` or `$HOME/bin`.
        let venv = base.join("app-venv");
        let venv_bin = venv.join("bin");
        let plain_bin = base.join("plain/bin");
        std::fs::create_dir_all(&venv_bin).unwrap();
        std::fs::create_dir_all(&plain_bin).unwrap();
        std::fs::write(venv.join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        assert_eq!(venv_root_for_path_entry(&venv_bin, &home), Some(venv.clone()));
        assert_eq!(venv_root_for_path_entry(&plain_bin, &home), None);
        assert_eq!(venv_root_for_path_entry(&home.join("bin"), &home), None);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn device_key_and_open_token_are_kernel_excluded_and_sensitive_carveouts() {
        let base = std::env::temp_dir().join(format!("pioneer-devkey-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = base.join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();

        for name in ["device-key", "open-token"] {
            let p = proj.join(name);
            assert!(
                is_kernel_excluded_secret_root_with_state(&p, &home, &[]).is_some(),
                "{name} must be kernel-excluded everywhere"
            );
            assert!(
                is_sensitive_file_carveout(&p, &home).is_some(),
                "{name} must be a sensitive file carve-out"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn ancestor_of_secret_root_grants_are_rejected_while_narrowed_siblings_remain_allowed() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!("pioneer-ancestor-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = base.join("proj");
        let custom_parent = base.join("custom-gw");
        let custom_state = custom_parent.join("state");
        for d in [
            home.join(".pioneer/data/gateway"),
            home.join(".pioneer/bin"),
            home.join(".local/share/pioneer-chat/prod/state"),
            home.join(".local/share/uv"),
            home.join(".cargo/registry"),
            home.join(".cargo/bin"),
            proj.clone(),
            custom_state.clone(),
        ] {
            std::fs::create_dir_all(&d).unwrap();
        }

        // Ancestors of protected secret roots must be rejected.
        for ancestor in [
            home.join(".pioneer/data"),
            home.join(".pioneer"),
            home.join(".local"),
            home.join(".local/share"),
            home.join(".cargo"),
            custom_parent.clone(),
        ] {
            assert!(
                is_kernel_excluded_secret_root_with_state(&ancestor, &home, &[custom_state.clone()]).is_some(),
                "ancestor {} of secret root must be rejected",
                ancestor.display()
            );
        }

        // Narrowed sibling build/runtime paths must remain allowed.
        for sibling in [
            home.join(".cargo/registry"),
            home.join(".cargo/git"),
            home.join(".cargo/bin"),
            home.join(".cargo/config.toml"),
            home.join(".pioneer/bin"),
            home.join(".local/share/uv"),
            proj.clone(),
        ] {
            assert!(
                is_kernel_excluded_secret_root_with_state(&sibling, &home, &[custom_state.clone()]).is_none(),
                "narrowed sibling {} must remain allowed",
                sibling.display()
            );
        }

        // Even if passed explicitly as DiskGrants, ancestor directories cannot enter SandboxProfile.
        let evil_grants = vec![
            DiskGrant {
                id: "anc-1".into(),
                path: home.join(".pioneer/data").display().to_string(),
                access: DiskAccess::READ_WRITE,
                scope: GrantScope::Global,
                created_at: "now".into(),
                missing: false,
            },
            DiskGrant {
                id: "anc-2".into(),
                path: home.join(".local").display().to_string(),
                access: DiskAccess::READ,
                scope: GrantScope::Global,
                created_at: "now".into(),
                missing: false,
            },
            DiskGrant {
                id: "anc-3".into(),
                path: home.join(".local/share").display().to_string(),
                access: DiskAccess::READ,
                scope: GrantScope::Global,
                created_at: "now".into(),
                missing: false,
            },
            DiskGrant {
                id: "anc-4".into(),
                path: home.join(".cargo").display().to_string(),
                access: DiskAccess::READ,
                scope: GrantScope::Global,
                created_at: "now".into(),
                missing: false,
            },
        ];
        let prof = SessionAccessModel::for_session(&proj, &[], &[], &[], None, &evil_grants, &[], &home)
            .to_sandbox_profile();
        assert!(!prof.allows_read(&home.join(".pioneer/data/gateway/open-token")));
        assert!(!prof.allows_read(&home.join(".local/share/pioneer-chat/prod/state/device-key")));
        assert!(!prof.allows_read(&home.join(".cargo/credentials.toml")));
        assert!(prof.allows_read(&home.join(".cargo/registry")));
        assert!(prof.allows_write(&proj.join("work.txt")));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn forged_worktree_gitdir_cannot_widen_landlock_and_npm_run_state_secrets_are_hardened() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../target/pioneer-model-hardening-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let repo = base.join("repo");
        let victim = base.join("victim");
        let linked = base.join("linked-wt");
        std::fs::create_dir_all(home.join(".npm/_npx")).unwrap();
        std::fs::create_dir_all(home.join(".npm/_cacache")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&victim).unwrap();
        std::fs::write(victim.join("secret.txt"), "private").unwrap();

        // Initialize a real repo and forge `.git/worktrees/evil/gitdir` pointing at `victim`.
        assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(&repo).status().unwrap().success());
        assert!(std::process::Command::new("git").args(["config", "user.name", "Test"]).current_dir(&repo).status().unwrap().success());
        assert!(std::process::Command::new("git").args(["config", "user.email", "t@example.com"]).current_dir(&repo).status().unwrap().success());
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        assert!(std::process::Command::new("git").args(["add", "a.txt"]).current_dir(&repo).status().unwrap().success());
        assert!(std::process::Command::new("git").args(["commit", "-q", "-m", "init"]).current_dir(&repo).status().unwrap().success());
        let forged = repo.join(".git/worktrees/evil");
        std::fs::create_dir_all(&forged).unwrap();
        std::fs::write(forged.join("gitdir"), format!("{}/.git\n", victim.display())).unwrap();
        std::fs::write(forged.join("HEAD"), "ref: refs/heads/main\n").unwrap();

        // Even if `victim` is passed in `worktrees`, `SessionAccessModel` MUST NOT grant RWX/read to `victim`.
        let model = SessionAccessModel::for_session(&repo, std::slice::from_ref(&victim), &[], &[], None, &[], &[], &home);
        let prof = model.to_sandbox_profile();
        assert!(!prof.allows_write(&victim.join("secret.txt")), "forged worktree must NEVER gain write access");
        assert!(!prof.allows_read(&victim.join("secret.txt")), "forged worktree must NEVER gain read access");
        assert!(matches!(model.evaluate_write(&victim.join("secret.txt"), true), PathDecision::Outside { .. }));

        // A genuine linked worktree grants RW (no exec) only to the parent's verified `.git` common dir.
        assert!(
            std::process::Command::new("git")
                .args(["worktree", "add", "-q", "-b", "wt-branch", &linked.display().to_string()])
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
        let wt_model = SessionAccessModel::for_session(&linked, &[repo.clone(), victim.clone()], &[], &[], None, &[], &[], &home);
        let wt_prof = wt_model.to_sandbox_profile();
        let parent_git = resolve_path_strict(&repo.join(".git"));
        let git_rule = wt_prof.rules.iter().find(|r| r.path == parent_git).expect("linked worktree gets parent .git rule");
        assert!(git_rule.access.read && git_rule.access.write && !git_rule.access.exec, "parent .git must be RW only (no exec)");
        assert!(!wt_prof.allows_write(&repo.join("a.txt")), "linked worktree must NOT grant RW to main worktree files");

        // `~/.npm/_npx` is ReadOnly (`READ_EXEC`), never writable; `/run` is narrowed to `/run/systemd/resolve`.
        let npx = resolve_path_strict(&home.join(".npm/_npx"));
        let npx_rule = prof.rules.iter().find(|r| r.path == npx).expect("~/.npm/_npx rule");
        assert!(npx_rule.access.read && npx_rule.access.exec && !npx_rule.access.write, "~/.npm/_npx must be ReadOnly");
        assert!(!prof.rules.iter().any(|r| r.path == Path::new("/run")), "wholesale /run must never be granted");
        assert!(prof.rules.iter().any(|r| r.path == Path::new("/run/systemd/resolve")));
        assert!(!prof.allows_write(&home.join(".local/state/dt/db.sqlite")), "wholesale ~/.local/state must never be writable");

        // Additional secret roots (.pioneer/data/{datalake,memory-builder,seaweedfs,models,mailbox}, .config/{gh,gcloud,rclone,sops}).
        for rel in [
            ".pioneer/data/datalake",
            ".pioneer/data/memory-builder",
            ".pioneer/data/seaweedfs",
            ".pioneer/data/models",
            ".pioneer/data/mailbox",
            ".pioneer/data/mailbox/to-core/msg.md",
            ".config/gh/hosts.yml",
            ".config/gcloud/credentials.db",
            ".config/rclone/rclone.conf",
            ".config/sops/age/keys.txt",
        ] {
            let p = home.join(rel);
            assert!(is_kernel_excluded_secret_root(&p, &home).is_some(), "expected secret root exclusion for {rel}");
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn gateway_mail_dir_is_kernel_excluded_even_under_ancestor_project() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!(
                "pioneer-mail-excl-{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
            ));
        let home = base.join("home");
        let workspace_parent = base.join("workspace");
        let mail_dir = workspace_parent.join("agent-mailbox");
        let sibling_proj = base.join("sibling-proj");
        for d in [&home, &mail_dir.join("to-core"), &sibling_proj] {
            std::fs::create_dir_all(d).unwrap();
        }

        // Negative control BEFORE registration: custom mail_dir and its parent are NOT excluded yet.
        assert!(is_kernel_excluded_secret_root(&mail_dir, &home).is_none());
        assert!(is_kernel_excluded_secret_root(&workspace_parent, &home).is_none());

        register_gateway_mail_dir(&mail_dir);

        // Mail dir itself, subpaths, and its ancestor directory are all excluded.
        assert!(is_kernel_excluded_secret_root(&mail_dir, &home).is_some());
        assert!(is_kernel_excluded_secret_root(&mail_dir.join("to-core/msg.md"), &home).is_some());
        assert!(is_kernel_excluded_secret_root(&workspace_parent, &home).is_some());
        // Unrelated sibling project remains allowed.
        assert!(is_kernel_excluded_secret_root(&sibling_proj, &home).is_none());

        // A project placed ABOVE the mail folder must NOT receive read or write access to it.
        let model = SessionAccessModel::for_session(
            &workspace_parent,
            &[],
            &[],
            &[],
            None,
            &[],
            &[workspace_parent.display().to_string()],
            &home,
        );
        let prof = model.to_sandbox_profile();
        assert!(!prof.allows_write(&mail_dir.join("to-core/forged.md")), "ancestor project must not grant write to mail dir");
        assert!(!prof.allows_read(&mail_dir.join("to-core/msg.md")), "ancestor project must not grant read to mail dir");
        assert!(
            model.hidden_paths.contains(&resolve_path_strict(&mail_dir)),
            "registered mail dir must be in bwrap hidden_paths"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn sccache_tmpdir_and_empty_conf_carveout_enforces_exact_depth_and_isolation() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!(
                "pioneer-sccache-carveout-{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
            ));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = base.join("proj");
        let cache = home.join(".local/share/pioneer-chat/prod/cache");
        let valid_hash = "53c40ea9";
        let own_key = crate::sccache_pool::sanitize_sccache_session_key("spawn-1798746599649-24");
        let sibling_key = crate::sccache_pool::sanitize_sccache_session_key("spawn-1798746599649-99");
        let own_tmp = cache.join("p").join(valid_hash).join("tmp").join(&own_key);
        let own_tmp_sub = own_tmp.join("sub");
        let sibling_tmp = cache.join("p").join(valid_hash).join("tmp").join(&sibling_key);
        let daemon_d = cache.join("p").join(valid_hash).join("d");
        let hash7_tmp = cache.join("p/53c40ea/tmp").join(&own_key);
        let hash9_tmp = cache.join("p/53c40ea90/tmp").join(&own_key);
        let upper_hex_tmp = cache.join("p/53C40EA9/tmp").join(&own_key);
        let empty_conf = cache.join("empty-sccache.conf");
        let other_conf = cache.join("other.conf");

        for d in [
            &proj,
            &own_tmp_sub,
            &sibling_tmp,
            &daemon_d,
            &hash7_tmp,
            &hash9_tmp,
            &upper_hex_tmp,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&empty_conf, b"").unwrap();
        std::fs::write(&other_conf, b"secret=1\n").unwrap();

        #[cfg(unix)]
        let (sym_key, sym_tmp_child, sym_conf) = {
            use std::os::unix::fs::symlink;
            let real_outside = base.join("outside-target");
            std::fs::create_dir_all(&real_outside).unwrap();
            let sym_key = cache.join("p").join(valid_hash).join("tmp").join("sym-key");
            symlink(&real_outside, &sym_key).unwrap();

            let sym_hash = cache.join("p/abcdef01");
            std::fs::create_dir_all(&sym_hash).unwrap();
            let sym_tmp = sym_hash.join("tmp");
            symlink(&real_outside, &sym_tmp).unwrap();
            let sym_tmp_child = sym_tmp.join(&own_key);
            std::fs::create_dir_all(&sym_tmp_child).unwrap();

            let sym_conf_dir = home.join(".local/share/pioneer-chat/test/cache");
            std::fs::create_dir_all(&sym_conf_dir).unwrap();
            let sym_conf = sym_conf_dir.join("empty-sccache.conf");
            symlink(&other_conf, &sym_conf).unwrap();
            (sym_key, sym_tmp_child, sym_conf)
        };

        // 1. Positive + sibling isolation: own tmp_dir (RW, no exec, no_symlinks) + empty-sccache.conf (RO only).
        let model = SessionAccessModel::for_session(
            &proj,
            &[],
            std::slice::from_ref(&own_tmp),
            std::slice::from_ref(&empty_conf),
            None,
            &[],
            &[],
            &home,
        );
        let prof = model.to_sandbox_profile();
        let own_tmp_r = resolve_path_strict(&own_tmp);
        let own_rule = prof.rules.iter().find(|r| r.path == own_tmp_r).expect("own sccache tmp_dir rule must survive");
        assert!(own_rule.access.read && own_rule.access.write && !own_rule.access.exec, "sccache tmp_dir must be RW only (no exec)");
        assert!(own_rule.no_symlinks, "sccache tmp_dir must withhold symlink creation");
        assert!(prof.allows_write(&own_tmp.join("rustc123/out.o")));

        let conf_r = resolve_path_strict(&empty_conf);
        let conf_rule = prof.rules.iter().find(|r| r.path == conf_r).expect("empty-sccache.conf rule must survive");
        assert!(conf_rule.access.read && !conf_rule.access.write && !conf_rule.access.exec, "empty-sccache.conf must be READ only");
        assert!(prof.allows_read(&empty_conf));
        assert!(!prof.allows_write(&empty_conf));
        assert!(!prof.allows_read(&other_conf), "carve-out must never grant parent cache/ folder");

        // Sibling session's key and parent tmp/ and daemon cache d/ are ALL denied in Session A's profile.
        assert!(!prof.allows_read(&sibling_tmp.join("x")));
        assert!(!prof.allows_write(&sibling_tmp.join("x")));
        assert!(!prof.allows_read(&daemon_d.join("obj")));
        assert!(!prof.allows_write(&daemon_d.join("obj")));
        assert!(!prof.allows_write(&cache.join("p").join(valid_hash).join("tmp/outside")));

        // 2. Negative controls: every disallowed shape passed in agent_rw_dirs MUST be stripped.
        let mut bad_rw_candidates = vec![
            cache.clone(),
            cache.join("p"),
            cache.join("p").join(valid_hash),
            daemon_d.clone(),
            cache.join("p").join(valid_hash).join("tmp"),
            own_tmp_sub.clone(),
            hash7_tmp.clone(),
            hash9_tmp.clone(),
            upper_hex_tmp.clone(),
        ];
        #[cfg(unix)]
        {
            bad_rw_candidates.push(sym_key.clone());
            bad_rw_candidates.push(sym_tmp_child.clone());
        }
        let mut bad_ro_candidates = vec![cache.clone(), other_conf.clone()];
        #[cfg(unix)]
        bad_ro_candidates.push(sym_conf.clone());

        let bad_prof = SessionAccessModel::for_session(
            &proj,
            &[],
            &bad_rw_candidates,
            &bad_ro_candidates,
            None,
            &[],
            &[],
            &home,
        )
        .to_sandbox_profile();
        for p in &bad_rw_candidates {
            assert!(!bad_prof.allows_write(&p.join("probe")), "must strip bad agent_rw_dir {}", p.display());
            assert!(!bad_prof.allows_read(&p.join("probe")), "must not grant read to bad agent_rw_dir {}", p.display());
        }
        for p in &bad_ro_candidates {
            assert!(!bad_prof.allows_read(p), "must strip bad agent_ro_dir {}", p.display());
        }

        // 3. Negative control: a user Folder Exception (DiskGrant) with the EXACT valid shape MUST be refused!
        let user_grants = vec![
            DiskGrant {
                id: "g-tmp".into(),
                path: own_tmp.display().to_string(),
                access: DiskAccess::READ_WRITE,
                scope: GrantScope::Global,
                created_at: "now".into(),
                missing: false,
            },
            DiskGrant {
                id: "g-conf".into(),
                path: empty_conf.display().to_string(),
                access: DiskAccess::READ,
                scope: GrantScope::Global,
                created_at: "now".into(),
                missing: false,
            },
        ];
        let grant_prof = SessionAccessModel::for_session(&proj, &[], &[], &[], None, &user_grants, &[], &home)
            .to_sandbox_profile();
        assert!(!grant_prof.allows_write(&own_tmp.join("x")), "user DiskGrant must NEVER carve out sccache tmp_dir");
        assert!(!grant_prof.allows_read(&own_tmp.join("x")), "user DiskGrant must NEVER carve out sccache tmp_dir");
        assert!(!grant_prof.allows_read(&empty_conf), "user DiskGrant must NEVER carve out empty-sccache.conf");

        // 4. Link-swap TOCTOU negative control: build model with real `own_tmp`, swap `own_tmp` to a
        //    symlink pointing to a non-excluded outside folder, then materialize `to_sandbox_profile()`
        //    — MUST strip the rule and NEVER grant read/write to the outside folder!
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside_victim = base.join("outside-victim");
            std::fs::create_dir_all(&outside_victim).unwrap();
            let swap_model = SessionAccessModel::for_session(
                &proj,
                &[],
                std::slice::from_ref(&own_tmp),
                &[],
                None,
                &[],
                &[],
                &home,
            );
            std::fs::remove_dir_all(&own_tmp).unwrap();
            symlink(&outside_victim, &own_tmp).unwrap();
            let swap_prof = swap_model.to_sandbox_profile();
            let outside_r = resolve_path_strict(&outside_victim);
            assert!(
                !swap_prof.rules.iter().any(|r| r.path == outside_r),
                "swapped symlink in tmp/<key> must NEVER appear in SandboxProfile rules"
            );
            assert!(
                !swap_prof.allows_write(&outside_victim.join("pwn")),
                "swapped symlink in tmp/<key> must NEVER grant write to outside folder"
            );
            assert!(
                !swap_prof.allows_read(&outside_victim.join("pwn")),
                "swapped symlink in tmp/<key> must NEVER grant read to outside folder"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn real_kernel_landlock_cargo_shim_writes_sccache_tmpdir_without_eacces() {
        use std::os::unix::net::UnixListener;

        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!(
                "pioneer-ll-sccache-{}",
                std::process::id(),
            ));
        let _ = std::fs::remove_dir_all(&base);
        let state_dir = base.join("state");
        let cache = base.join("cache");
        let proj = base.join("proj");
        let shims = cache.join("shims");
        let hash = "53c40ea9";
        let own_key = crate::sccache_pool::sanitize_sccache_session_key("spawn-live-1");
        let sibling_key = crate::sccache_pool::sanitize_sccache_session_key("spawn-live-2");
        let own_tmp = cache.join("p").join(hash).join("tmp").join(&own_key);
        let sibling_tmp = cache.join("p").join(hash).join("tmp").join(&sibling_key);
        let daemon_d = cache.join("p").join(hash).join("d");
        let socket_dir = cache.join("p").join(hash).join("u");
        let meta_json = cache.join("p").join(hash).join("meta.json");
        let empty_conf = cache.join("empty-sccache.conf");
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| base.join("home"));

        for d in [&state_dir, &proj.join("src"), &shims, &own_tmp, &sibling_tmp, &daemon_d, &socket_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&empty_conf, b"").unwrap();
        std::fs::write(&meta_json, b"{\"secret\":true}").unwrap();
        std::fs::write(daemon_d.join("obj"), b"cached").unwrap();
        std::fs::write(sibling_tmp.join("sib.txt"), b"private").unwrap();

        // Register custom state_dir so `cache_dir_for_state_dir` resolves `base/cache`.
        register_gateway_state_dir(&state_dir);

        // Bind a real UDS under a short path (< 108-byte SUN_LEN) so `pioneer-cargo-shim` sees
        // `SCCACHE_SERVER_UDS` as reachable and actively forces `TMPDIR = PIONEER_SCCACHE_TMPDIR`
        // (while all cache/state/tmp/project test paths remain strictly under `target/`).
        let short_sock_dir = PathBuf::from(format!("/tmp/p-ll-scc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&short_sock_dir);
        std::fs::create_dir_all(&short_sock_dir).unwrap();
        let sock_path = short_sock_dir.join("s.sock");
        let _listener = UnixListener::bind(&sock_path).expect("bind sccache probe UDS");

        // Build/locate pioneer-cargo-shim beside this test binary if present, else verify directly
        // via a real Landlock-confined `cargo check --offline` on a zero-dep crate with TMPDIR=own_tmp.
        std::fs::write(
            proj.join("Cargo.toml"),
            "[workspace]\n\n[package]\nname = \"pioneer_ll_probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(proj.join("src/main.rs"), "fn main() { println!(\"ok\"); }\n").unwrap();

        let model = SessionAccessModel::for_session(
            &proj,
            &[],
            std::slice::from_ref(&own_tmp),
            &[empty_conf.clone(), shims.clone()],
            None,
            &[],
            &[],
            &home,
        );
        let mut profile = model.to_sandbox_profile();
        profile.resolve_unix_only_dirs.push(short_sock_dir.clone());

        if crate::sandbox::landlock::probe().is_none() {
            let _ = std::fs::remove_dir_all(&base);
            return;
        }

        // Locate real cargo binary (preferring ~/.cargo/bin/cargo or /usr/bin/cargo).
        let cargo_bin = [home.join(".cargo/bin/cargo"), PathBuf::from("/usr/bin/cargo")]
            .into_iter()
            .find(|p| p.is_file())
            .expect("cargo binary required for test");
        let shim_bin = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/debug/pioneer-cargo-shim");
        let use_shim = shim_bin.is_file();
        if use_shim {
            std::fs::copy(&shim_bin, shims.join("cargo")).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(shims.join("cargo"), std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        // Run a real Landlock-confined shell that:
        // 1. Verifies cargo compiles a real crate with TMPDIR=own_tmp (through pioneer-cargo-shim if built) with ZERO EACCES.
        // 2. Verifies reading empty-sccache.conf succeeds while writing it fails (EACCES).
        // 3. Verifies sibling tmp, daemon cache d/, and meta.json are all EACCES.
        // 4. Verifies creating a symlink inside own_tmp fails (EACCES, no_symlinks=true).
        let script = r#"
set -eu
# 1. Compile real Rust crate with TMPDIR poisoned to /nonexistent-trap-dir so cargo/rustc
#    ONLY succeeds when pioneer-cargo-shim actively rewrites TMPDIR=PIONEER_SCCACHE_TMPDIR
#    (and the kernel Landlock sandbox permits writes to that exact per-session subdir).
if [ "$USE_SHIM" = "1" ]; then
  TMPDIR="/nonexistent-trap-dir" PATH="$SHIMS_DIR:$CARGO_DIR:/usr/bin:/bin" cargo check --offline --manifest-path "$PROJ/Cargo.toml" -q
else
  TMPDIR="$OWN_TMP" "$CARGO_BIN" check --offline --manifest-path "$PROJ/Cargo.toml" -q
fi
# 2. Direct write inside own_tmp succeeds, symlink inside own_tmp fails.
echo ok > "$OWN_TMP/probe.tmp"
if ln -s "$PROJ" "$OWN_TMP/evil-link" 2>/dev/null; then
  echo "FAIL: symlink inside own_tmp succeeded" >&2; exit 21
fi
# 3. empty-sccache.conf is readable, NOT writable.
cat "$EMPTY_CONF" >/dev/null
if sh -c 'echo x >> "$1"' _ "$EMPTY_CONF" 2>/dev/null; then
  echo "FAIL: empty-sccache.conf was writable" >&2; exit 22
fi
# 4. Sibling tmp, daemon cache d/, and meta.json are all denied.
if cat "$SIBLING_TMP/sib.txt" >/dev/null 2>&1; then
  echo "FAIL: sibling tmp readable" >&2; exit 23
fi
if sh -c 'echo x > "$1"' _ "$SIBLING_TMP/pwn" 2>/dev/null; then
  echo "FAIL: sibling tmp writable" >&2; exit 24
fi
if cat "$DAEMON_D/obj" >/dev/null 2>&1; then
  echo "FAIL: daemon d/ readable" >&2; exit 25
fi
if cat "$META_JSON" >/dev/null 2>&1; then
  echo "FAIL: meta.json readable" >&2; exit 26
fi
echo "REAL_LANDLOCK_SCCACHE_TMPDIR_OK"
"#;

        use std::os::unix::process::CommandExt;
        let cargo_dir = cargo_bin.parent().unwrap_or(Path::new("/usr/bin"));
        let mut created = Some(
            crate::sandbox::landlock::build_ruleset(&profile).expect("build landlock ruleset"),
        );
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(script)
            .current_dir(&proj)
            .env("USE_SHIM", if use_shim { "1" } else { "0" })
            .env("SHIMS_DIR", &shims)
            .env("CARGO_BIN", &cargo_bin)
            .env("CARGO_DIR", cargo_dir)
            .env("PROJ", &proj)
            .env("OWN_TMP", &own_tmp)
            .env("SIBLING_TMP", &sibling_tmp)
            .env("DAEMON_D", &daemon_d)
            .env("META_JSON", &meta_json)
            .env("EMPTY_CONF", &empty_conf)
            .env("PIONEER_SCCACHE_TMPDIR", &own_tmp)
            .env("SCCACHE_SERVER_UDS", &sock_path)
            .env("SCCACHE_CONF", &empty_conf)
            .env("CARGO_TARGET_DIR", proj.join("target"))
            .env_remove("PIONEER_BUILD_SLOT_URL")
            .env_remove("PIONEER_BUILD_SLOT_TOKEN")
            .env("RUSTC_WRAPPER", "")
            .env("CARGO_BUILD_RUSTC_WRAPPER", "");
        // SAFETY: enforce_created executes only prctl(PR_SET_NO_NEW_PRIVS) + landlock_restrict_self(fd).
        unsafe {
            cmd.pre_exec(move || {
                let c = created
                    .take()
                    .ok_or_else(|| std::io::Error::other("ruleset already consumed"))?;
                crate::sandbox::landlock::enforce_created(c)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))
            });
        }
        let out = cmd.output().expect("run confined probe");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains("REAL_LANDLOCK_SCCACHE_TMPDIR_OK"),
            "real Landlock sccache tmp_dir probe failed (use_shim={use_shim}): status={:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            out.status
        );

        // Real-kernel link-swap TOCTOU negative control: swap `own_tmp` to a symlink pointing to a
        // non-excluded outside folder AFTER `profile` was built and BEFORE `landlock::build_ruleset`.
        // Because `add_profile_path` opens `no_symlinks` rules with `O_NOFOLLOW` and rejects `S_IFLNK`,
        // the outside target MUST NOT become writable inside the real Linux kernel sandbox!
        {
            use std::os::unix::fs::symlink;
            let outside_victim = base.join("ll-outside-victim");
            std::fs::create_dir_all(&outside_victim).unwrap();
            std::fs::remove_dir_all(&own_tmp).unwrap();
            symlink(&outside_victim, &own_tmp).unwrap();

            let mut swap_created = Some(
                crate::sandbox::landlock::build_ruleset(&profile)
                    .expect("build landlock ruleset after link swap"),
            );
            let swap_script = r#"
set -eu
if sh -c 'echo pwn > "$1"' _ "$OUTSIDE/pwn.txt" 2>/dev/null; then
  echo "FAIL: swapped outside victim was writable!" >&2; exit 31
fi
if sh -c 'echo pwn > "$1"' _ "$OWN_TMP/pwn2.txt" 2>/dev/null; then
  echo "FAIL: swapped own_tmp symlink was writable!" >&2; exit 32
fi
echo "REAL_LANDLOCK_SWAP_BLOCKED_OK"
"#;
            let mut swap_cmd = std::process::Command::new("/bin/sh");
            swap_cmd
                .arg("-c")
                .arg(swap_script)
                .current_dir(&proj)
                .env("OUTSIDE", &outside_victim)
                .env("OWN_TMP", &own_tmp);
            unsafe {
                swap_cmd.pre_exec(move || {
                    let c = swap_created
                        .take()
                        .ok_or_else(|| std::io::Error::other("ruleset already consumed"))?;
                    crate::sandbox::landlock::enforce_created(c)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))
                });
            }
            let swap_out = swap_cmd.output().expect("run confined swap probe");
            let swap_stdout = String::from_utf8_lossy(&swap_out.stdout);
            let swap_stderr = String::from_utf8_lossy(&swap_out.stderr);
            assert!(
                swap_out.status.success() && swap_stdout.contains("REAL_LANDLOCK_SWAP_BLOCKED_OK"),
                "real Landlock link-swap defense failed: status={:?}\nstdout:\n{swap_stdout}\nstderr:\n{swap_stderr}",
                swap_out.status
            );
            assert!(!outside_victim.join("pwn.txt").exists());
            assert!(!outside_victim.join("pwn2.txt").exists());
        }

        let _ = std::fs::remove_dir_all(&short_sock_dir);
        let _ = std::fs::remove_dir_all(&base);
    }
}
