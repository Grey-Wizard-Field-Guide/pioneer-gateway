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
/// registered Gateway `state_dir`s and packaged `~/.pioneer` secret/state paths).
pub fn is_kernel_excluded_secret_root(resolved: &Path, home: &Path) -> Option<String> {
    let extra = gateway_state_dirs().read().unwrap().clone();
    is_kernel_excluded_secret_root_with_state(resolved, home, &extra)
}

/// Pure variant of [`is_kernel_excluded_secret_root`] taking explicit `extra_state_dirs`
/// for deterministic testing and custom Gateway state directories.
pub fn is_kernel_excluded_secret_root_with_state(
    resolved: &Path,
    home: &Path,
    extra_state_dirs: &[PathBuf],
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
            let r = resolve_path_strict(d);
            if is_kernel_excluded_secret_root_with_state(&r, &home_r, &state_dirs_snap).is_some()
                && !is_gateway_agent_runtime_subdir(&r, &home_r, &state_dirs_snap)
                && !is_gateway_session_cache_dir(&r, &home_r, &state_dirs_snap)
            {
                continue;
            }
            if let Some(existing) = rules
                .iter_mut()
                .find(|x| x.path == r && x.tier == AccessTier::RuntimeRw && !x.is_temp_root && x.is_agent_runtime)
            {
                existing.access = existing.access.union(DiskAccess::READ_WRITE_EXEC);
            } else {
                rules.push(AccessRule {
                    path: r,
                    access: DiskAccess::READ_WRITE_EXEC,
                    tier: AccessTier::RuntimeRw,
                    is_temp_root: false,
                    is_agent_runtime: true,
                    no_symlinks: false,
                });
            }
        }
        for d in agent_ro_dirs {
            let r = resolve_path_strict(d);
            if is_kernel_excluded_secret_root_with_state(&r, &home_r, &state_dirs_snap).is_some()
                && !is_gateway_cache_shims_dir(&r, &home_r, &state_dirs_snap)
            {
                continue;
            }
            if let Some(existing) = rules
                .iter_mut()
                .find(|x| x.path == r && x.tier == AccessTier::ReadOnly && !x.is_temp_root && x.is_agent_runtime)
            {
                existing.access = existing.access.union(DiskAccess::READ_EXEC);
            } else {
                rules.push(AccessRule {
                    path: r,
                    access: DiskAccess::READ_EXEC,
                    tier: AccessTier::ReadOnly,
                    is_temp_root: false,
                    is_agent_runtime: true,
                    no_symlinks: false,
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
            return PathDecision::SecretManualApproval {
                reason: format!("reads sensitive/credential file ({sec})"),
            };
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
            return PathDecision::SecretManualApproval {
                reason: format!("modifies sensitive/credential file ({sec})"),
            };
        }
        if let Some(cfg) = is_security_config_path(&r, &self.home) {
            return PathDecision::SecurityConfigManualApproval {
                reason: format!("modifies Pioneer/agent security config ({cfg})"),
            };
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
            let r = resolve_path_strict(&rule.path);
            if is_kernel_excluded_secret_root_with_state(&r, &self.home, &state_dirs_snap).is_some()
                && !(rule.tier == AccessTier::RuntimeRw
                    && rule.is_agent_runtime
                    && (is_gateway_agent_runtime_subdir(&r, &self.home, &state_dirs_snap)
                        || is_gateway_session_cache_dir(&r, &self.home, &state_dirs_snap)))
                && !(rule.tier == AccessTier::ReadOnly
                    && rule.is_agent_runtime
                    && !rule.access.write
                    && is_gateway_cache_shims_dir(&r, &self.home, &state_dirs_snap))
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

        // Additional secret roots (.pioneer/data/{datalake,memory-builder,seaweedfs,models}, .config/{gh,gcloud,rclone,sops}).
        for rel in [
            ".pioneer/data/datalake",
            ".pioneer/data/memory-builder",
            ".pioneer/data/seaweedfs",
            ".pioneer/data/models",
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
}
