//! Kernel-confined per-project shared `sccache` daemon pool (`rust-project-sccache`).
//!
//! Security & operational invariants:
//! - **Kernel-confined daemon:** Every per-project `sccache` daemon executes inside BOTH
//! `bwrap --unshare-net` (isolated network, PID, and `/run` namespaces) AND `agent-chat-host
//! --sandbox-exec` (Linux Landlock ABI v9+ unified ruleset with `deny_network = true`), wrapped
//! in `pioneeragents*.slice` + `ionice -c 2 -n 7` + `nice -n 10`.
//! - **Least-privilege worktree union:** Daemon writable roots are strictly the
//! union of currently attached opted-in worktrees for that registered project + its own `d/`,
//! `u/`, and private `tmp/`. Joining a new sibling worktree cleanly restarts the daemon with the
//! updated union; existing sessions reconnect transparently across new socket inodes via `u/`
//! (`LANDLOCK_ACCESS_FS_RESOLVE_UNIX` ONLY).
//! - **Gateway-owned `meta.json`:** `<cache>/p/<hash8>/meta.json` (`0600`) lives outside
//! both daemon and agent grants and prevents 8-hex prefix collisions.
//! - **No `git` subprocess in Gateway:** Reads `.git` and `<gitdir>/commondir` directly via
//! bounded `<= 4 KiB` `O_NOFOLLOW` I/O and rejects secret roots.
//! - **Strict `env_clear()` + allowlist:** Zero cloud/remote/proxy env vars can reach the
//! daemon; `SCCACHE_CONF` points to a Gateway-owned empty read-only file (`0400`).
//! - **Dirfd-pinned cleanup:** Startup sweep and Clear cache & stop walk `u/` and `d/` via
//! `O_DIRECTORY | O_NOFOLLOW` (`openat`/`unlinkat`), removing only regular files and sockets.
//! - **Caps & stats:** Enforces per-project (`2–16 GB`) and global (`8–32 GB`) caps and parses
//! `sccache --show-stats` strictly as bounded `u64` counters without ever starting an unconfined
//! daemon (`SCCACHE_START_SERVER=0`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use wire::{
    GovernanceSettings, ProjectSccacheStats, SccacheStatusSnapshot, perms::DiskAccess,
};

use crate::governance::{GovernanceManager, find_ionice};
use crate::sandbox::{
    SandboxProfile, SandboxRule, is_kernel_excluded_secret_root,
    is_kernel_excluded_secret_root_with_state, resolve_path_strict,
};

const MAX_GIT_POINTER_BYTES: usize = 4096;
const MAX_UNIX_SUN_PATH_BYTES: usize = 100;
const IDLE_TEARDOWN_SECS: u64 = 600; // 10 minutes after last attached session closes
const DAEMON_READY_TIMEOUT: Duration = Duration::from_secs(4);
const STATS_CMD_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectMeta {
    full_sha256: String,
    common_dir: String,
    label: String,
}

/// Result of probing whether this host can kernel-confine per-project `sccache` daemons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfinementProbe {
    pub ready: bool,
    pub bwrap_unshare_net: bool,
    pub reason: Option<String>,
}

/// Probe Linux Landlock ABI v9+ (required fail-closed: filesystem + UNIX socket + TCP net deny)
/// and optional `bwrap --unshare-net` defense-in-depth layer.
pub fn probe_daemon_confinement() -> ConfinementProbe {
    #[cfg(not(target_os = "linux"))]
    {
        return ConfinementProbe {
            ready: false,
            bwrap_unshare_net: false,
            reason: Some(
                "Shared project Rust cache requires Linux OS file and network confinement."
                    .to_owned(),
            ),
        };
    }

    #[cfg(target_os = "linux")]
    {
        let abi = crate::sandbox::landlock::kernel_landlock_abi();
        if abi < 9 {
            return ConfinementProbe {
                ready: false,
                bwrap_unshare_net: false,
                reason: Some(
                    "This host's Linux kernel does not support UNIX socket and network confinement required to isolate per-project caches."
                        .to_owned(),
                ),
            };
        }
        let bwrap_unshare_net = probe_bwrap_unshare_net();
        if !bwrap_unshare_net {
            return ConfinementProbe {
                ready: false,
                bwrap_unshare_net: false,
                reason: Some(
                    "Network isolation (bubblewrap) is unavailable on this host, so shared project Rust caching stays off."
                        .to_owned(),
                ),
            };
        }
        ConfinementProbe {
            ready: true,
            bwrap_unshare_net: true,
            reason: None,
        }
    }
}

#[cfg(target_os = "linux")]
fn probe_bwrap_unshare_net() -> bool {
    let Some(bwrap) = crate::sandbox::bwrap::probe() else {
        return false;
    };
    let Some(true_bin) = ["/usr/bin/true", "/bin/true"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
    else {
        return false;
    };
    let mut cmd = Command::new(&bwrap);
    cmd.args(["--die-with-parent", "--unshare-net", "--dev", "/dev", "--proc", "/proc"]);
    for sys in ["/usr", "/lib", "/lib64", "/bin"] {
        if Path::new(sys).exists() {
            cmd.args(["--ro-bind", sys, sys]);
        }
    }
    cmd.args(["--", true_bin]);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    matches!(run_cmd_timeout(cmd, Duration::from_secs(3)), Ok(out) if out.status.success())
}

/// Safe bounded `O_NOFOLLOW` `.git` + `<gitdir>/commondir` reader (ZERO `git` subprocess).
///
/// Walks upward from `worktree` looking for `.git`, refuses symlinks and oversized pointers
/// (`> 4 KiB`), rejects secret roots, and returns the canonical common `.git` directory path.
pub fn resolve_git_common_dir_safe(
    worktree: &Path,
    home: &Path,
    state_dir: &Path,
) -> Option<PathBuf> {
    let canon_wt = resolve_path_strict(worktree);
    if !canon_wt.exists() || is_secret_root(&canon_wt, home, state_dir) {
        return None;
    }

    let mut cur = canon_wt.as_path();
    for _ in 0..32 {
        let dot_git = cur.join(".git");
        match fs::symlink_metadata(&dot_git) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return None;
                }
                if meta.is_dir() {
                    let canon = resolve_path_strict(&dot_git);
                    return (!is_secret_root(&canon, home, state_dir)).then_some(canon);
                }
                if meta.is_file() {
                    let raw = read_regular_file_bounded(&dot_git, MAX_GIT_POINTER_BYTES)?;
                    let line = raw.lines().next()?.trim();
                    let rel_or_abs = line.strip_prefix("gitdir:")?.trim();
                    if rel_or_abs.is_empty() || rel_or_abs.contains('\0') {
                        return None;
                    }
                    let gitdir_cand = if Path::new(rel_or_abs).is_absolute() {
                        PathBuf::from(rel_or_abs)
                    } else {
                        cur.join(rel_or_abs)
                    };
                    let gitdir_meta = fs::symlink_metadata(&gitdir_cand).ok()?;
                    if gitdir_meta.file_type().is_symlink() || !gitdir_meta.is_dir() {
                        return None;
                    }
                    let gitdir = resolve_path_strict(&gitdir_cand);
                    if is_secret_root(&gitdir, home, state_dir) {
                        return None;
                    }
                    // Linked git worktrees MUST carry a valid non-symlink
                    // `<gitdir>/commondir`, live structurally inside `<common>/worktrees/<name>`,
                    // AND carry a bidirectional `<gitdir>/gitdir` back-pointer equal to `<cur>/.git`
                    // so a hostile repo in Project B cannot spoof attachment to Project A's daemon.
                    let commondir_file = gitdir.join("commondir");
                    let cm = fs::symlink_metadata(&commondir_file).ok()?;
                    if cm.file_type().is_symlink() || !cm.is_file() {
                        return None;
                    }
                    let ctext = read_regular_file_bounded(&commondir_file, MAX_GIT_POINTER_BYTES)?;
                    let cline = ctext.lines().next()?.trim();
                    if cline.is_empty() || cline.contains('\0') {
                        return None;
                    }
                    let cpath = if Path::new(cline).is_absolute() {
                        PathBuf::from(cline)
                    } else {
                        gitdir.join(cline)
                    };
                    let common = resolve_path_strict(&cpath);
                    if !common.is_dir() || is_secret_root(&common, home, state_dir) {
                        return None;
                    }
                    // 1. Structural check: `<gitdir>` MUST be a direct child of `<common>/worktrees`.
                    let expected_wt_parent = resolve_path_strict(&common.join("worktrees"));
                    if gitdir.parent() != Some(expected_wt_parent.as_path()) {
                        return None;
                    }
                    // 2. Bidirectional back-pointer check: `<gitdir>/gitdir` MUST resolve back to `<cur>/.git`.
                    let back_file = gitdir.join("gitdir");
                    let bm = fs::symlink_metadata(&back_file).ok()?;
                    if bm.file_type().is_symlink() || !bm.is_file() {
                        return None;
                    }
                    let btext = read_regular_file_bounded(&back_file, MAX_GIT_POINTER_BYTES)?;
                    let bline = btext.lines().next()?.trim();
                    if bline.is_empty() || bline.contains('\0') {
                        return None;
                    }
                    let bpath = if Path::new(bline).is_absolute() {
                        PathBuf::from(bline)
                    } else {
                        gitdir.join(bline)
                    };
                    let canon_dot_git = resolve_path_strict(&dot_git);
                    if resolve_path_strict(&bpath) != canon_dot_git {
                        return None;
                    }
                    return Some(common);
                }
                return None;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                cur = cur.parent()?;
            }
            Err(_) => return None,
        }
    }
    None
}

fn is_secret_root(path: &Path, home: &Path, state_dir: &Path) -> bool {
    let extra = [state_dir.to_path_buf()];
    is_kernel_excluded_secret_root_with_state(path, home, &extra).is_some()
        || is_kernel_excluded_secret_root(path, home).is_some()
}

fn read_regular_file_bounded(path: &Path, max_bytes: usize) -> Option<String> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut buf = Vec::new();
    file.take((max_bytes + 1) as u64).read_to_end(&mut buf).ok()?;
    if buf.len() > max_bytes {
        return None;
    }
    String::from_utf8(buf).ok()
}

/// Compute `(full_sha256_64hex, short_hash8)` for a canonical git common dir.
pub fn project_key_hash(common_dir: &Path) -> (String, String) {
    let mut h = Sha256::new();
    h.update(common_dir.as_os_str().as_encoded_bytes());
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let short = hex[..8].to_owned();
    (hex, short)
}

/// Check that the resolved git `common_dir`'s repository root equals `canon_wt` itself OR
/// be covered by an authorized folder belonging to the SAME Pioneer project as `canon_wt`.
/// (A subfolder registered separately as its own Pioneer project will NOT silently join an
/// enclosing repository's daemon unless the repository root is in the same project.)
pub fn common_dir_authorized_for_project(
    common_dir: &Path,
    canon_wt: &Path,
    authorized_project_roots: &[PathBuf],
) -> bool {
    let repo_root = if common_dir.file_name().and_then(|n| n.to_str()) == Some(".git") {
        common_dir.parent().unwrap_or(common_dir)
    } else {
        common_dir
    };
    let canon_repo = resolve_path_strict(repo_root);
    if canon_wt == canon_repo {
        return true;
    }
    authorized_project_roots.iter().any(|root| {
        let canon_root = resolve_path_strict(root);
        !canon_root.as_os_str().is_empty()
            && canon_root != Path::new("/")
            && (canon_repo == canon_root || canon_repo.starts_with(&canon_root))
    })
}

fn friendly_project_label(common_dir: &Path) -> String {
    if common_dir.file_name().and_then(|n| n.to_str()) == Some(".git")
        && let Some(parent) = common_dir.parent()
        && let Some(name) = parent.file_name().and_then(|n| n.to_str())
    {
        return name.to_owned();
    }
    common_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("rust-project")
        .to_owned()
}

/// Active per-session attachment returned by [`ProjectSccachePool::attach_session`].
/// Dropping the lease detaches the session and arms the 10-minute idle timer when it was the last.
pub struct SccacheSessionLease {
    pool: Arc<ProjectSccachePool>,
    project_key: String,
    session_key: String,
    pub socket_dir: PathBuf,
    pub socket_path: PathBuf,
    pub tmp_dir: PathBuf,
    pub sccache_bin: PathBuf,
    pub empty_conf: PathBuf,
}

impl Drop for SccacheSessionLease {
    fn drop(&mut self) {
        // L3: Clean up this session's private compile scratch directory on detach via dirfd cleanup.
        let _ = clear_dir_nofollow(&self.tmp_dir);
        let _ = fs::remove_dir(&self.tmp_dir);
        self.pool.detach_session(&self.project_key, &self.session_key);
    }
}

struct RunningDaemon {
    child: Child,
    scope_unit: Option<String>,
    worktree_union: BTreeSet<PathBuf>,
    cap_gb: u32,
}

struct ProjectDaemonSlot {
    short_key: String,
    full_sha256: String,
    common_dir: PathBuf,
    label: String,
    socket_dir: PathBuf,
    socket_path: PathBuf,
    cache_dir: PathBuf,
    tmp_dir: PathBuf,
    attached: BTreeMap<String, PathBuf>, // session_key -> canonical worktree dir
    daemon: Option<RunningDaemon>,
    idle_since: Option<Instant>,
}

/// Gateway-managed pool of kernel-confined per-project `sccache` daemons.
pub struct ProjectSccachePool {
    cache_root: PathBuf,
    state_dir: PathBuf,
    home: PathBuf,
    empty_home: PathBuf,
    empty_conf: PathBuf,
    sccache_bin: Option<PathBuf>,
    mold_bin: Option<PathBuf>,
    confinement: ConfinementProbe,
    slots: Mutex<BTreeMap<String, ProjectDaemonSlot>>,
}

/// Canonical sanitizer for per-session `sccache` scratch directory names under
/// `<cache>/p/<8hex>/tmp/<skey>`. Shared by `ProjectSccachePool::attach_session` and
/// `sandbox::model::is_gateway_sccache_tmp_dir` so creation and sandbox carve-out never diverge.
pub(crate) fn sanitize_sccache_session_key(session_key: &str) -> String {
    let safe: String = session_key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    if safe.is_empty() { "sess".to_owned() } else { safe }
}

/// Strict validator matching every key [`sanitize_sccache_session_key`] can produce (and refusing
/// empty strings, `.`, `..`, path separators, or oversized names).
pub(crate) fn is_valid_sccache_session_key(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 48
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl ProjectSccachePool {
    /// Initialize the pool under `<cache_root>` (typically `<data_dir>/cache`, where `<data_dir>`
    /// is the parent of `state_dir`), creating isolated read-only `empty-home` and `empty-sccache.conf`,
    /// and sweeping stale sockets via dirfd-pinned cleanup.
    pub fn new(
        state_dir: &Path,
        home: &Path,
        sccache_bin: Option<PathBuf>,
        mold_bin: Option<PathBuf>,
        confinement: ConfinementProbe,
    ) -> Self {
        let data_dir = state_dir.parent().unwrap_or(state_dir);
        let cache_root = data_dir.join("cache");
        let empty_home = cache_root.join("empty-home");
        let empty_conf = cache_root.join("empty-sccache.conf");

        let _ = fs::create_dir_all(cache_root.join("p"));
        let _ = fs::create_dir_all(&empty_home);
        if !empty_conf.exists() {
            let _ = fs::write(&empty_conf, b"");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&cache_root, fs::Permissions::from_mode(0o700));
            let _ = fs::set_permissions(cache_root.join("p"), fs::Permissions::from_mode(0o700));
            let _ = fs::set_permissions(&empty_home, fs::Permissions::from_mode(0o500));
            let _ = fs::set_permissions(&empty_conf, fs::Permissions::from_mode(0o400));
        }

        // Startup stale-socket sweep via dirfd-pinned no-follow cleanup.
        sweep_stale_sockets_dirfd(&cache_root.join("p"));

        Self {
            cache_root,
            state_dir: state_dir.to_path_buf(),
            home: home.to_path_buf(),
            empty_home,
            empty_conf,
            sccache_bin,
            mold_bin,
            confinement,
            slots: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn sccache_detected(&self) -> bool {
        self.sccache_bin.is_some()
    }

    pub fn confinement_ready(&self) -> bool {
        self.confinement.ready
    }

    pub fn unavailable_reason(&self) -> Option<String> {
        if self.sccache_bin.is_none() {
            return Some(
                "sccache is not installed on this machine; using per-session isolation."
                    .to_owned(),
            );
        }
        self.confinement.reason.clone()
    }

    /// Attach an opted-in agent session working in `worktree_dir` to its project's confined
    /// `sccache` daemon, starting or cleanly restarting the daemon if the attached worktree union
    /// expanded. `authorized_project_roots` MUST hold the canonical folders
    /// registered to the SAME Pioneer project as `worktree_dir`. Returns `Ok(None)` if not
    /// a Rust git repo, outside `authorized_project_roots`, or confinement/binary is unavailable.
    pub fn attach_session(
        self: &Arc<Self>,
        session_key: &str,
        worktree_dir: &Path,
        authorized_project_roots: &[PathBuf],
        governance: &GovernanceManager,
        settings: &GovernanceSettings,
    ) -> Result<Option<SccacheSessionLease>, String> {
        let Some(sccache_bin) = self.sccache_bin.clone() else {
            return Ok(None);
        };
        if !self.confinement.ready {
            return Ok(None);
        }
        let canon_wt = resolve_path_strict(worktree_dir);
        if !canon_wt.exists() || is_secret_root(&canon_wt, &self.home, &self.state_dir) {
            return Ok(None);
        }
        // never attach if the agent's writable worktree contains the `sccache` binary dir.
        if let Some(scc_parent) = sccache_bin.parent()
            && (scc_parent.starts_with(&canon_wt) || canon_wt.starts_with(scc_parent))
        {
            return Err("refusing shared sccache: binary lives inside agent-writable folder".into());
        }

        // Pure-Rust bounded O_NOFOLLOW `.git` / `commondir` + bidirectional back-pointer check.
        let Some(common_dir) = resolve_git_common_dir_safe(&canon_wt, &self.home, &self.state_dir)
        else {
            return Ok(None);
        };
        // Confirm the resolved repository root belongs to a folder registered to THIS Pioneer
        // project (never allowing cross-project attachment).
        if !common_dir_authorized_for_project(&common_dir, &canon_wt, authorized_project_roots) {
            return Ok(None);
        }
        let (full_sha256, short_key) = project_key_hash(&common_dir);
        let proj_root = self.cache_root.join("p").join(&short_key);
        let socket_dir = proj_root.join("u");
        let socket_path = socket_dir.join("s.sock");
        let cache_dir = proj_root.join("d");
        let tmp_dir = proj_root.join("tmp");

        if socket_path.as_os_str().as_encoded_bytes().len() > MAX_UNIX_SUN_PATH_BYTES {
            return Err(format!(
                "sccache socket path exceeds {MAX_UNIX_SUN_PATH_BYTES}-byte sun_path budget"
            ));
        }

        let label = friendly_project_label(&common_dir);
        let cap_gb = settings.sccache_project_cap_gb.clamp(2, 16);

        let mut guard = self.slots.lock().unwrap_or_else(|e| e.into_inner());

        // verify or atomically create Gateway-owned `meta.json` (0600, never mounted
        // into daemon or agent sandboxes). Refuse on any 8-hex hash collision!
        ensure_and_verify_meta(&proj_root, &full_sha256, &common_dir, &label)?;
        prepare_project_dirs(&socket_dir, &cache_dir, &tmp_dir)?;

        let slot = guard
            .entry(short_key.clone())
            .or_insert_with(|| ProjectDaemonSlot {
                short_key: short_key.clone(),
                full_sha256: full_sha256.clone(),
                common_dir: common_dir.clone(),
                label: label.clone(),
                socket_dir: socket_dir.clone(),
                socket_path: socket_path.clone(),
                cache_dir: cache_dir.clone(),
                tmp_dir: tmp_dir.clone(),
                attached: BTreeMap::new(),
                daemon: None,
                idle_since: None,
            });

        if slot.full_sha256 != full_sha256 || slot.common_dir != common_dir {
            return Err("sccache project key collision detected; refusing attach".into());
        }

        slot.attached.insert(session_key.to_owned(), canon_wt);
        slot.idle_since = None;

        // Compute Option 2 union of currently attached opted-in worktrees for this project.
        let desired_union: BTreeSet<PathBuf> = slot.attached.values().cloned().collect();

        // Check if existing daemon is still alive AND covers the exact desired worktree union & cap.
        let needs_spawn = match slot.daemon.as_mut() {
            Some(d) => {
                let alive = matches!(d.child.try_wait(), Ok(None));
                !alive || d.worktree_union != desired_union || d.cap_gb != cap_gb
            }
            None => true,
        };

        if needs_spawn {
            if let Some(old) = slot.daemon.take() {
                stop_running_daemon(old);
            }
            // Remove stale socket via dirfd-pinned cleanup before fresh start.
            let _ = clear_dir_nofollow(&slot.socket_dir);

            let running = self.spawn_confined_daemon(
                &sccache_bin,
                &slot.short_key,
                &slot.socket_dir,
                &slot.socket_path,
                &slot.cache_dir,
                &slot.tmp_dir,
                &desired_union,
                cap_gb,
                governance,
                settings,
            )?;
            slot.daemon = Some(running);
        }

        // Give each attached session its OWN private compile scratch subdir `<tmp_dir>/<skey>`
        // (`0700`) so sibling sessions of the same project never share temp files, while the
        // project's confined daemon (which has RW on `<tmp_dir>`) can still write `rustc` scratch
        // outputs for whichever session sent the compile request.
        let safe_skey = sanitize_sccache_session_key(session_key);
        let sess_tmp_dir = tmp_dir.join(&safe_skey);
        match fs::create_dir(&sess_tmp_dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let meta = fs::symlink_metadata(&sess_tmp_dir)
                    .map_err(|err| format!("stat sccache session tmp {}: {err}", sess_tmp_dir.display()))?;
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(format!(
                        "refusing non-directory/symlink sccache session tmp {}",
                        sess_tmp_dir.display()
                    ));
                }
            }
            Err(e) => {
                return Err(format!(
                    "create sccache session tmp {}: {e}",
                    sess_tmp_dir.display()
                ));
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&sess_tmp_dir, fs::Permissions::from_mode(0o700));
        }

        Ok(Some(SccacheSessionLease {
            pool: Arc::clone(self),
            project_key: short_key,
            session_key: session_key.to_owned(),
            socket_dir,
            socket_path,
            tmp_dir: sess_tmp_dir,
            sccache_bin,
            empty_conf: self.empty_conf.clone(),
        }))
    }

    fn detach_session(&self, project_key: &str, session_key: &str) {
        let mut guard = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = guard.get_mut(project_key) {
            slot.attached.remove(session_key);
            if slot.attached.is_empty() {
                slot.idle_since = Some(Instant::now());
            }
        }
    }

    /// Stop any daemon that has had zero attached sessions for at least `IDLE_TEARDOWN_SECS` (10m)
    /// and enforce the global disk cap across stopped projects.
    pub fn sweep_idle_and_enforce_caps(&self, global_cap_gb: u32) {
        let mut guard = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let idle_limit = Duration::from_secs(IDLE_TEARDOWN_SECS);
        let mut active_keys = BTreeSet::new();
        for (k, slot) in guard.iter_mut() {
            if !slot.attached.is_empty() {
                active_keys.insert(k.clone());
                continue;
            }
            if let Some(since) = slot.idle_since
                && since.elapsed() >= idle_limit
            {
                if let Some(old) = slot.daemon.take() {
                    stop_running_daemon(old);
                }
                let _ = clear_dir_nofollow(&slot.socket_dir);
                slot.idle_since = None;
            } else if slot.daemon.is_some() {
                active_keys.insert(k.clone());
            }
        }
        drop(guard);
        enforce_global_cap_bytes(
            &self.cache_root.join("p"),
            (global_cap_gb.clamp(8, 32) as u64) * 1024 * 1024 * 1024,
            &active_keys,
        );
    }

    /// Stop all running per-project daemons and clear all cached artifacts + sockets via
    /// dirfd-pinned cleanup.
    pub fn clear_all_and_stop(&self, settings: &GovernanceSettings) -> SccacheStatusSnapshot {
        {
            let mut guard = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            for slot in guard.values_mut() {
                if let Some(old) = slot.daemon.take() {
                    stop_running_daemon(old);
                }
                let _ = clear_dir_nofollow(&slot.socket_dir);
                let _ = clear_dir_nofollow(&slot.cache_dir);
                let _ = clear_dir_nofollow(&slot.tmp_dir);
                slot.idle_since = None;
            }
        }
        // Also sweep any historical project directories on disk not currently in memory.
        let p_root = self.cache_root.join("p");
        if let Ok(entries) = fs::read_dir(&p_root) {
            for e in entries.flatten() {
                let p = e.path();
                if fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
                {
                    let _ = clear_dir_nofollow(&p.join("u"));
                    let _ = clear_dir_nofollow(&p.join("d"));
                    let _ = clear_dir_nofollow(&p.join("tmp"));
                }
            }
        }
        self.status_snapshot(settings)
    }

    /// Stop all running daemons cleanly on Gateway shutdown (keeping cached artifacts intact).
    pub fn stop_all_daemons(&self) {
        let mut guard = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        for slot in guard.values_mut() {
            if let Some(old) = slot.daemon.take() {
                stop_running_daemon(old);
            }
            let _ = clear_dir_nofollow(&slot.socket_dir);
        }
    }

    /// Gather bounded numeric stats for `GET /api/sccache/status`, never spawning an
    /// unconfined daemon (`SCCACHE_START_SERVER=0`, only querying live running daemons).
    pub fn status_snapshot(&self, settings: &GovernanceSettings) -> SccacheStatusSnapshot {
        let mut projects = Vec::new();
        let mut total_hits = 0u64;
        let mut total_misses = 0u64;
        let mut total_writes = 0u64;
        let mut total_cache_bytes = 0u64;
        let mut active_daemons = 0usize;

        let targets: Vec<(String, String, PathBuf, PathBuf, bool, usize)> = {
            let mut guard = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .values_mut()
                .map(|slot| {
                    let running = match slot.daemon.as_mut() {
                        Some(d) => matches!(d.child.try_wait(), Ok(None)),
                        None => false,
                    };
                    (
                        slot.short_key.clone(),
                        slot.label.clone(),
                        slot.socket_path.clone(),
                        slot.cache_dir.clone(),
                        running,
                        slot.attached.len(),
                    )
                })
                .collect()
        };

        for (key, label, sock, cache_dir, running, attached_sessions) in targets {
            if running {
                active_daemons += 1;
            }
            let (reqs, hits, misses, writes) = if running
                && sock.exists()
                && let Some(ref scc_bin) = self.sccache_bin
            {
                query_live_daemon_stats(scc_bin, &sock, &self.empty_conf, &self.empty_home)
                    .unwrap_or((0, 0, 0, 0))
            } else {
                (0, 0, 0, 0)
            };
            let size_bytes = dir_size_bytes_nofollow(&cache_dir);
            total_hits = total_hits.saturating_add(hits);
            total_misses = total_misses.saturating_add(misses);
            total_writes = total_writes.saturating_add(writes);
            total_cache_bytes = total_cache_bytes.saturating_add(size_bytes);
            projects.push(ProjectSccacheStats {
                project_key: key,
                project_label: label,
                running,
                attached_sessions,
                compile_requests: reqs,
                cache_hits: hits,
                cache_misses: misses,
                cache_writes: writes,
                cache_size_bytes: size_bytes,
            });
        }

        SccacheStatusSnapshot {
            enabled: settings.rust_project_sccache_enabled
                && self.sccache_bin.is_some()
                && self.confinement.ready,
            sccache_detected: self.sccache_bin.is_some(),
            confinement_ready: self.confinement.ready,
            unavailable_reason: self.unavailable_reason(),
            total_hits,
            total_misses,
            total_writes,
            total_cache_bytes,
            project_cap_gb: settings.sccache_project_cap_gb.clamp(2, 16),
            global_cap_gb: settings.sccache_global_cap_gb.clamp(8, 32),
            active_daemons,
            projects,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_confined_daemon(
        &self,
        sccache_bin: &Path,
        short_key: &str,
        socket_dir: &Path,
        socket_path: &Path,
        cache_dir: &Path,
        tmp_dir: &Path,
        worktree_union: &BTreeSet<PathBuf>,
        cap_gb: u32,
        governance: &GovernanceManager,
        settings: &GovernanceSettings,
    ) -> Result<RunningDaemon, String> {
        let profile = self.build_daemon_sandbox_profile(
            sccache_bin,
            socket_dir,
            cache_dir,
            tmp_dir,
            worktree_union,
        );

        // Inner layer: `agent-chat-host --sandbox-exec <profile.json> -- <sccache_bin>`
        #[cfg(target_os = "linux")]
        let (ll_exe, ll_args) = crate::sandbox::landlock::wrap_via_self_exec(
            &profile,
            &self.state_dir,
            sccache_bin,
            &[],
        )?;
        #[cfg(not(target_os = "linux"))]
        return Err("Linux Landlock required for confined sccache daemon".into());

        // Middle layer (REQUIRED fail-closed): `bwrap --unshare-net` (isolated net, pid, and
        // `/run` namespaces, blocking TCP, UDP/DNS, and raw sockets). Never silently drop `bwrap`.
        if !self.confinement.bwrap_unshare_net {
            return Err("refusing shared sccache: bwrap --unshare-net confinement unavailable".into());
        }
        let Some(bwrap_bin) = crate::sandbox::bwrap::probe() else {
            return Err("refusing shared sccache: bwrap binary unavailable at spawn time".into());
        };
        let mut bwrap_profile = profile.clone();
        if let Some(exe_parent) = ll_exe.parent() {
            bwrap_profile.rules.push(SandboxRule {
                path: exe_parent.to_path_buf(),
                access: DiskAccess::READ_EXEC,
                is_temp_root: false,
                no_symlinks: false,
            });
        }
        let prof_dir = self.state_dir.join("sandbox-profiles");
        if prof_dir.exists() {
            bwrap_profile.rules.push(SandboxRule {
                path: prof_dir,
                access: DiskAccess::READ,
                is_temp_root: false,
                no_symlinks: false,
            });
        }
        let (mut prog, mut args) =
            crate::sandbox::bwrap::wrap_command(&bwrap_bin, &bwrap_profile, &ll_exe, &ll_args);

        // Outer layer: `nice -n 10` + `ionice -c 2 -n 7` + `pioneeragents*.slice` when active.
        if let Some(nice_bin) = ["/usr/bin/nice", "/bin/nice"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
        {
            let mut next = vec!["-n".to_owned(), "10".to_owned(), prog.display().to_string()];
            next.extend(args);
            prog = PathBuf::from(nice_bin);
            args = next;
        }
        if let Some(ionice_bin) = find_ionice() {
            let mut next = vec![
                "-c".to_owned(),
                "2".to_owned(),
                "-n".to_owned(),
                "7".to_owned(),
                "--".to_owned(),
                prog.display().to_string(),
            ];
            next.extend(args);
            prog = PathBuf::from(ionice_bin);
            args = next;
        }

        let scope_key = format!("sccache-{short_key}");
        let scope_unit = if let Some((sr_bin, sr_args, unit)) =
            governance.wrap_for_spawn(settings, &scope_key, &prog.display().to_string(), &args)
        {
            prog = PathBuf::from(sr_bin);
            args = sr_args;
            Some(unit)
        } else {
            None
        };

        // Strict `env_clear()` + minimal trusted allowlist ONLY!
        let mut restricted_path_parts: Vec<PathBuf> = Vec::new();
        let cargo_bin = self.home.join(".cargo/bin");
        if cargo_bin.is_dir() {
            restricted_path_parts.push(cargo_bin);
        }
        if let Some(p) = sccache_bin.parent() {
            let pb = p.to_path_buf();
            if !restricted_path_parts.contains(&pb) {
                restricted_path_parts.push(pb);
            }
        }
        if let Some(ref mold) = self.mold_bin
            && let Some(mp) = mold.parent()
        {
            let pb = mp.to_path_buf();
            if !restricted_path_parts.contains(&pb) {
                restricted_path_parts.push(pb);
            }
        }
        for sys in ["/usr/local/bin", "/usr/bin", "/bin"] {
            let pb = PathBuf::from(sys);
            if pb.is_dir() && !restricted_path_parts.contains(&pb) {
                restricted_path_parts.push(pb);
            }
        }
        let restricted_path = std::env::join_paths(&restricted_path_parts)
            .unwrap_or_else(|_| std::ffi::OsString::from("/usr/bin:/bin"));

        let mut cmd = Command::new(&prog);
        cmd.args(&args);
        cmd.env_clear();
        cmd.env("PATH", &restricted_path);
        cmd.env("HOME", &self.empty_home);
        cmd.env("XDG_CONFIG_HOME", &self.empty_home);
        cmd.env("SCCACHE_CONF", &self.empty_conf);
        cmd.env("SCCACHE_SERVER_UDS", socket_path);
        cmd.env("SCCACHE_DIR", cache_dir);
        cmd.env("SCCACHE_CACHE_SIZE", format!("{cap_gb}G"));
        cmd.env("SCCACHE_IDLE_TIMEOUT", "0");
        cmd.env("SCCACHE_START_SERVER", "1");
        cmd.env("SCCACHE_NO_DAEMON", "1");
        cmd.env("TMPDIR", tmp_dir);
        cmd.env("RUSTUP_HOME", self.home.join(".rustup"));
        cmd.env("CARGO_HOME", self.home.join(".cargo"));
        // Preserve XDG_RUNTIME_DIR/DBUS ONLY if systemd-run needs to contact the user manager;
        // `bwrap` immediately strips `DBUS_SESSION_BUS_ADDRESS` and isolates `/run` before sccache starts!
        if scope_unit.is_some() {
            if let Ok(xdg_rt) = std::env::var("XDG_RUNTIME_DIR") {
                cmd.env("XDG_RUNTIME_DIR", xdg_rt);
            }
            if let Ok(dbus) = std::env::var("DBUS_SESSION_BUS_ADDRESS") {
                cmd.env("DBUS_SESSION_BUS_ADDRESS", dbus);
            }
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn confined sccache daemon: {e}"))?;

        // Wait up to DAEMON_READY_TIMEOUT for `u/s.sock` to accept a connection.
        let start = Instant::now();
        while start.elapsed() < DAEMON_READY_TIMEOUT {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!("confined sccache daemon exited early ({status})"));
            }
            #[cfg(unix)]
            if std::os::unix::net::UnixStream::connect(socket_path).is_ok() {
                return Ok(RunningDaemon {
                    child,
                    scope_unit,
                    worktree_union: worktree_union.clone(),
                    cap_gb,
                });
            }
            std::thread::sleep(Duration::from_millis(40));
        }

        let _ = child.kill();
        let _ = child.wait();
        Err("confined sccache daemon did not bind socket in time".into())
    }

    /// Build the strict `SandboxProfile` for the confined per-project `sccache` daemon.
    pub fn build_daemon_sandbox_profile(
        &self,
        sccache_bin: &Path,
        socket_dir: &Path,
        cache_dir: &Path,
        tmp_dir: &Path,
        worktree_union: &BTreeSet<PathBuf>,
    ) -> SandboxProfile {
        let mut rules: Vec<SandboxRule> = Vec::new();
        let mut push_unique = |path: PathBuf, access: DiskAccess| {
            if path.exists() && !rules.iter().any(|r| r.path == path && r.access == access) {
                rules.push(SandboxRule {
                    path,
                    access,
                    is_temp_root: false,
                    no_symlinks: false,
                });
            }
        };

        // 1. Read + Execute ONLY: trusted system & Rust toolchain roots (ZERO write permission!).
        for ro_exec in [
            "/usr",
            "/lib",
            "/lib64",
            "/bin",
            "/etc/ld.so.cache",
            "/etc/ld.so.conf",
            "/etc/ld.so.conf.d",
            "/etc/alternatives",
            "/etc/passwd",
            "/etc/group",
            "/etc/nsswitch.conf",
        ] {
            push_unique(PathBuf::from(ro_exec), DiskAccess::READ_EXEC);
        }
        push_unique(self.home.join(".rustup"), DiskAccess::READ_EXEC);
        push_unique(self.home.join(".cargo/bin"), DiskAccess::READ_EXEC);
        push_unique(self.home.join(".local/share/mise"), DiskAccess::READ_EXEC);
        push_unique(self.home.join(".cargo/registry"), DiskAccess::READ);
        push_unique(self.home.join(".cargo/git"), DiskAccess::READ);
        if let Some(p) = sccache_bin.parent() {
            push_unique(p.to_path_buf(), DiskAccess::READ_EXEC);
        }
        if let Some(ref mold) = self.mold_bin
            && let Some(mp) = mold.parent()
        {
            push_unique(mp.to_path_buf(), DiskAccess::READ_EXEC);
        }
        push_unique(self.empty_home.clone(), DiskAccess::READ);
        push_unique(self.empty_conf.clone(), DiskAccess::READ);

        // 2. Read + Write ONLY (ZERO `LANDLOCK_ACCESS_FS_EXECUTE`!): authorized attached worktrees
        // (Option 2) + private cache/socket/tmp. Because `execve` is restricted strictly to the
        // read-only trusted toolchain roots above, an agent cannot trick `sccache` into executing
        // an attacker-planted binary inside a worktree or temp directory (Probe 1), while `rustc`
        // can still `dlopen()` proc-macro `.so` libraries from `target/`.
        // Note: `<p>/<hash8>/meta.json` is intentionally NOT granted!
        for wt in worktree_union {
            push_unique(wt.clone(), DiskAccess::READ_WRITE);
        }
        push_unique(cache_dir.to_path_buf(), DiskAccess::READ_WRITE);
        push_unique(socket_dir.to_path_buf(), DiskAccess::READ_WRITE);
        if tmp_dir.exists() {
            rules.push(SandboxRule {
                path: tmp_dir.to_path_buf(),
                access: DiskAccess::READ_WRITE,
                is_temp_root: true, // strip FS_RESOLVE_UNIX on compile temp dir too
                no_symlinks: true,
            });
        }

        let read_paths = rules
            .iter()
            .filter(|r| !r.access.write)
            .map(|r| r.path.clone())
            .collect();
        let read_write_paths = rules
            .iter()
            .filter(|r| r.access.write)
            .map(|r| r.path.clone())
            .collect();

        SandboxProfile {
            rules,
            read_paths,
            read_write_paths,
            hidden_paths: Vec::new(),
            dbus_proxy_socket: None,
            resolve_unix_only_dirs: Vec::new(),
            deny_network: true,
        }
    }
}

fn ensure_and_verify_meta(
    proj_root: &Path,
    full_sha256: &str,
    common_dir: &Path,
    label: &str,
) -> Result<(), String> {
    fs::create_dir_all(proj_root).map_err(|e| format!("create sccache project dir: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(proj_root, fs::Permissions::from_mode(0o700));
    }
    let meta_path = proj_root.join("meta.json");
    if meta_path.exists() {
        let raw = read_regular_file_bounded(&meta_path, 4096)
            .ok_or_else(|| "meta.json unreadable or symlink".to_owned())?;
        let parsed: ProjectMeta =
            serde_json::from_str(&raw).map_err(|e| format!("meta.json parse failed: {e}"))?;
        if parsed.full_sha256 != full_sha256
            || Path::new(&parsed.common_dir) != common_dir
        {
            return Err("project key hash collision in meta.json".to_owned());
        }
        return Ok(());
    }
    let meta = ProjectMeta {
        full_sha256: full_sha256.to_owned(),
        common_dir: common_dir.display().to_string(),
        label: label.to_owned(),
    };
    let encoded = serde_json::to_vec_pretty(&meta).map_err(|e| e.to_string())?;
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut f = opts
        .open(&meta_path)
        .map_err(|e| format!("write meta.json: {e}"))?;
    f.write_all(&encoded)
        .and_then(|()| f.sync_all())
        .map_err(|e| format!("sync meta.json: {e}"))?;
    Ok(())
}

fn prepare_project_dirs(socket_dir: &Path, cache_dir: &Path, tmp_dir: &Path) -> Result<(), String> {
    for dir in [socket_dir, cache_dir, tmp_dir] {
        if let Ok(m) = fs::symlink_metadata(dir)
            && m.file_type().is_symlink()
        {
            return Err(format!("refusing symlink cache dir {}", dir.display()));
        }
        fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

fn stop_running_daemon(mut d: RunningDaemon) {
    #[cfg(unix)]
    {
        unsafe {
            let _ = libc::kill(d.child.id() as libc::pid_t, libc::SIGTERM);
        }
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        if matches!(d.child.try_wait(), Ok(Some(_))) {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    let _ = d.child.kill();
    let _ = d.child.wait();
    if let Some(unit) = d.scope_unit
        && let Some(systemctl) = crate::governance::find_systemctl()
    {
        let mut cmd = Command::new(systemctl);
        cmd.args(["--user", "stop", "--no-block", &unit]);
        let _ = run_cmd_timeout(cmd, Duration::from_secs(2));
    }
}

fn sweep_stale_sockets_dirfd(p_root: &Path) {
    let Ok(entries) = fs::read_dir(p_root) else {
        return;
    };
    for e in entries.flatten() {
        let u_dir = e.path().join("u");
        if fs::symlink_metadata(&u_dir).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
            let _ = clear_dir_nofollow(&u_dir);
        }
    }
}

/// Dirfd-pinned recursive cleanup: opens directories with `O_DIRECTORY | O_NOFOLLOW`,
/// unlinks ONLY regular files and UNIX sockets (`S_IFREG | S_IFSOCK`), and recurses ONLY into
/// non-symlink child directories. Never follows symlinks.
pub fn clear_dir_nofollow(dir: &Path) -> std::io::Result<()> {
    #[cfg(not(unix))]
    {
        let _ = dir;
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::io::IntoRawFd;

        fn walk_dirfd(dirfd: i32, depth: usize) -> std::io::Result<()> {
            if depth > 16 {
                return Ok(());
            }
            let dup_fd = unsafe { libc::fcntl(dirfd, libc::F_DUPFD_CLOEXEC, 0) };
            if dup_fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let dirp = unsafe { libc::fdopendir(dup_fd) };
            if dirp.is_null() {
                unsafe { libc::close(dup_fd) };
                return Err(std::io::Error::last_os_error());
            }
            let mut names: Vec<CString> = Vec::new();
            loop {
                let ent = unsafe { libc::readdir(dirp) };
                if ent.is_null() {
                    break;
                }
                let cname = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) };
                let bytes = cname.to_bytes();
                if bytes == b"." || bytes == b".." {
                    continue;
                }
                if let Ok(cs) = CString::new(bytes) {
                    names.push(cs);
                }
            }
            unsafe { libc::closedir(dirp) };

            for name in names {
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                let rc = unsafe {
                    libc::fstatat(dirfd, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW)
                };
                if rc < 0 {
                    continue;
                }
                let fmt = st.st_mode & libc::S_IFMT;
                if fmt == libc::S_IFREG || fmt == libc::S_IFSOCK {
                    unsafe {
                        let _ = libc::unlinkat(dirfd, name.as_ptr(), 0);
                    }
                } else if fmt == libc::S_IFDIR {
                    let sub_fd = unsafe {
                        libc::openat(
                            dirfd,
                            name.as_ptr(),
                            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                        )
                    };
                    if sub_fd >= 0 {
                        let _ = walk_dirfd(sub_fd, depth + 1);
                        unsafe {
                            libc::close(sub_fd);
                            let _ = libc::unlinkat(dirfd, name.as_ptr(), libc::AT_REMOVEDIR);
                        }
                    }
                }
                // Deliberately ignore symlinks (`S_IFLNK`) and special device nodes!
            }
            Ok(())
        }

        let mut opts = OpenOptions::new();
        opts.read(true);
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC);
        let f = match opts.open(dir) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let raw_fd = f.into_raw_fd();
        let res = walk_dirfd(raw_fd, 0);
        unsafe { libc::close(raw_fd) };
        res
    }
}

fn dir_size_bytes_nofollow(dir: &Path) -> u64 {
    fn walk(p: &Path, depth: usize) -> u64 {
        if depth > 16 {
            return 0;
        }
        let Ok(rd) = fs::read_dir(p) else {
            return 0;
        };
        let mut total = 0u64;
        for entry in rd.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            } else if meta.is_dir() {
                total = total.saturating_add(walk(&path, depth + 1));
            }
        }
        total
    }
    walk(dir, 0)
}

fn enforce_global_cap_bytes(p_root: &Path, max_bytes: u64, active_keys: &BTreeSet<String>) {
    let Ok(rd) = fs::read_dir(p_root) else {
        return;
    };
    let mut items: Vec<(String, PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total = 0u64;
    for entry in rd.flatten() {
        let p = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
            continue;
        }
        let d_dir = p.join("d");
        let sz = dir_size_bytes_nofollow(&d_dir);
        let mtime = fs::symlink_metadata(&d_dir)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        total = total.saturating_add(sz);
        items.push((name, d_dir, sz, mtime));
    }
    if total <= max_bytes {
        return;
    }
    // Evict oldest inactive projects first (LRU).
    items.sort_by_key(|(_, _, _, mtime)| *mtime);
    for (name, d_dir, sz, _) in items {
        if total <= max_bytes {
            break;
        }
        if active_keys.contains(&name) {
            continue;
        }
        let _ = clear_dir_nofollow(&d_dir);
        total = total.saturating_sub(sz);
    }
}

/// Query a live running daemon's bounded numeric stats, using `env_clear()` +
/// `SCCACHE_START_SERVER=0` so this helper can NEVER launch an unconfined daemon.
fn query_live_daemon_stats(
    sccache_bin: &Path,
    socket_path: &Path,
    empty_conf: &Path,
    empty_home: &Path,
) -> Option<(u64, u64, u64, u64)> {
    let mut cmd = Command::new(sccache_bin);
    cmd.arg("--show-stats");
    cmd.env_clear();
    cmd.env("HOME", empty_home);
    cmd.env("XDG_CONFIG_HOME", empty_home);
    cmd.env("SCCACHE_CONF", empty_conf);
    cmd.env("SCCACHE_SERVER_UDS", socket_path);
    cmd.env("SCCACHE_START_SERVER", "0");
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let out = run_cmd_timeout(cmd, STATS_CMD_TIMEOUT).ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Some(parse_sccache_stats_bounded(&text))
}

/// Parse bounded `u64` counters from `sccache --show-stats` plain-text output.
pub fn parse_sccache_stats_bounded(text: &str) -> (u64, u64, u64, u64) {
    let mut reqs = 0u64;
    let mut hits = 0u64;
    let mut misses = 0u64;
    let mut writes = 0u64;
    let mut compilations = 0u64;
    for line in text.lines().take(128) {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        let last_num = || -> u64 {
            trimmed
                .split_whitespace()
                .rev()
                .find_map(|tok| tok.parse::<u64>().ok())
                .unwrap_or(0)
        };
        if lower.starts_with("compile requests") && !lower.contains("not") && !lower.contains("executed") {
            reqs = last_num();
        } else if lower.starts_with("cache hits") && !lower.contains('(') && !lower.contains("rate") {
            hits = last_num();
        } else if lower.starts_with("cache misses") && !lower.contains('(') {
            misses = last_num();
        } else if lower.starts_with("cache writes") && !lower.contains("duration") {
            writes = last_num();
        } else if lower.starts_with("compilations") {
            compilations = last_num();
        }
    }
    if writes == 0 && compilations > 0 {
        writes = compilations;
    }
    (reqs, hits, misses, writes)
}

fn run_cmd_timeout(mut cmd: Command, timeout: Duration) -> Result<std::process::Output, String> {
    let mut child = cmd.spawn().map_err(|e| format!("spawn: {e}"))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().map_err(|e| e.to_string()),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("timeout".into());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_git_common_dir_handles_main_repo_sibling_worktree_and_rejects_symlinks() {
        let root = std::env::temp_dir().join(format!(
            "sccache-git-key-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let home = root.join("home");
        let state_dir = root.join("state");
        let main_repo = root.join("repo-main");
        let wt_b = root.join("repo-wt-b");
        let wt_gitdir = main_repo.join(".git/worktrees/repo-wt-b");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&wt_gitdir).unwrap();
        fs::create_dir_all(&wt_b).unwrap();

        fs::write(
            wt_b.join(".git"),
            format!("gitdir: {}\n", wt_gitdir.display()),
        )
        .unwrap();
        fs::write(wt_gitdir.join("commondir"), "../..\n").unwrap();
        fs::write(wt_gitdir.join("gitdir"), format!("{}\n", wt_b.join(".git").display())).unwrap();

        let common_a = resolve_git_common_dir_safe(&main_repo, &home, &state_dir).unwrap();
        let common_b = resolve_git_common_dir_safe(&wt_b, &home, &state_dir).unwrap();
        assert_eq!(common_a, common_b, "sibling worktrees must resolve to identical common_dir");
        assert_eq!(project_key_hash(&common_a), project_key_hash(&common_b));

        // Forged one-way `proj-b/.git` pointing directly at `proj-a/.git` -> None!
        let spoof_direct = root.join("proj-b-direct");
        fs::create_dir_all(&spoof_direct).unwrap();
        fs::write(
            spoof_direct.join(".git"),
            format!("gitdir: {}\n", main_repo.join(".git").display()),
        )
        .unwrap();
        assert!(
            resolve_git_common_dir_safe(&spoof_direct, &home, &state_dir).is_none(),
            "forged one-way .git -> proj-a/.git must be refused"
        );

        // Forged worktree path (`proj-b/.git` -> `proj-b/x`, `proj-b/x/commondir` -> `proj-a/.git`,
        // even WITH a forged back-pointer `proj-b/x/gitdir` -> `proj-b/.git`) -> None because `proj-b/x` is NOT under `<common>/worktrees`!
        let spoof_local = root.join("proj-b-local");
        let fake_gitdir = spoof_local.join("x");
        fs::create_dir_all(&fake_gitdir).unwrap();
        fs::write(
            spoof_local.join(".git"),
            format!("gitdir: {}\n", fake_gitdir.display()),
        )
        .unwrap();
        fs::write(
            fake_gitdir.join("commondir"),
            format!("{}\n", main_repo.join(".git").display()),
        )
        .unwrap();
        fs::write(
            fake_gitdir.join("gitdir"),
            format!("{}\n", spoof_local.join(".git").display()),
        )
        .unwrap();
        assert!(
            resolve_git_common_dir_safe(&spoof_local, &home, &state_dir).is_none(),
            "forged local gitdir with commondir pointing at proj-a/.git must be refused"
        );

        // Forged pointer to a real sibling's `<common>/worktrees/repo-wt-b` -> None
        // because `<gitdir>/gitdir` points back to `wt_b/.git`, NOT `spoof_sibling/.git`!
        let spoof_sibling = root.join("proj-b-steal-sibling");
        fs::create_dir_all(&spoof_sibling).unwrap();
        fs::write(
            spoof_sibling.join(".git"),
            format!("gitdir: {}\n", wt_gitdir.display()),
        )
        .unwrap();
        assert!(
            resolve_git_common_dir_safe(&spoof_sibling, &home, &state_dir).is_none(),
            "forged .git hijacking another worktree's gitdir must fail bidirectional back-pointer check"
        );

        // Even for a legitimate linked worktree or nested subfolder registered as its own
        // Pioneer project, `common_dir_authorized_for_project` refuses attachment if `main_repo`
        // is NOT in the session's authorized Pioneer project folders!
        assert!(
            !common_dir_authorized_for_project(&common_b, &wt_b, &[wt_b.clone()]),
            "unregistered cross-folder repo root must be refused by R4"
        );
        let nested_sub = main_repo.join("sub-project");
        fs::create_dir_all(&nested_sub).unwrap();
        assert!(
            !common_dir_authorized_for_project(&common_a, &nested_sub, &[nested_sub.clone()]),
            "L2: separately registered subfolder must not attach to parent repo daemon"
        );
        assert!(
            common_dir_authorized_for_project(&common_b, &wt_b, &[main_repo.clone(), wt_b.clone()]),
            "registered same-project folders must be authorized by R4"
        );

        // Symlinked `.git` file is strictly refused.
        #[cfg(unix)]
        {
            let evil_wt = root.join("evil-wt");
            fs::create_dir_all(&evil_wt).unwrap();
            std::os::unix::fs::symlink(wt_b.join(".git"), evil_wt.join(".git")).unwrap();
            assert!(resolve_git_common_dir_safe(&evil_wt, &home, &state_dir).is_none());
        }

        // Oversized `.git` file (> 4 KiB) is strictly refused.
        let huge_wt = root.join("huge-wt");
        fs::create_dir_all(&huge_wt).unwrap();
        fs::write(huge_wt.join(".git"), vec![b'a'; 5000]).unwrap();
        assert!(resolve_git_common_dir_safe(&huge_wt, &home, &state_dir).is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn meta_json_detects_hash_collision_and_dirfd_cleanup_ignores_symlinks() {
        let root = std::env::temp_dir().join(format!(
            "sccache-meta-dirfd-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let proj = root.join("p/deadbeef");
        let outside = root.join("outside-keep.txt");
        fs::create_dir_all(&proj).unwrap();
        fs::write(&outside, "must-survive").unwrap();

        ensure_and_verify_meta(&proj, &"a".repeat(64), Path::new("/tmp/proj-a/.git"), "proj-a")
            .unwrap();
        // Matching verification passes.
        ensure_and_verify_meta(&proj, &"a".repeat(64), Path::new("/tmp/proj-a/.git"), "proj-a")
            .unwrap();
        // Different full hash with same 8-hex prefix MUST be refused.
        assert!(
            ensure_and_verify_meta(&proj, &"b".repeat(64), Path::new("/tmp/proj-b/.git"), "proj-b")
                .is_err()
        );

        // Dirfd cleanup removes regular files & subdirs, never follows symlinks to outside files.
        let d_dir = proj.join("d");
        fs::create_dir_all(d_dir.join("sub")).unwrap();
        fs::write(d_dir.join("sub/obj.o"), "cached").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, d_dir.join("evil-link")).unwrap();
        }
        clear_dir_nofollow(&d_dir).unwrap();
        assert!(!d_dir.join("sub/obj.o").exists());
        assert_eq!(fs::read_to_string(&outside).unwrap(), "must-survive");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_sccache_stats_extracts_bounded_counters_cleanly() {
        let sample = "\
Compile requests                      42
Compile requests executed             38
Cache hits                            29
Cache hits (Rust)                     29
Cache misses                           9
Cache misses (Rust)                    9
Cache writes                           9
Cache writes duration              0.42 s
";
        assert_eq!(parse_sccache_stats_bounded(sample), (42, 29, 9, 9));
        // Also verify sccache 0.17.0 `Compilations` fallback when `Cache writes` line is omitted.
        let sample_017 = "\
Compile requests                      14
Compile requests executed              4
Cache hits                             2
Cache hits (Rust)                      2
Cache misses                           2
Cache misses (Rust)                    2
Compilations                           2
";
        assert_eq!(parse_sccache_stats_bounded(sample_017), (14, 2, 2, 2));
    }

    #[test]
    fn daemon_sandbox_profile_denies_network_and_exec_on_writable_roots() {
        let root = std::env::temp_dir().join(format!(
            "sccache-prof-test-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let state_dir = root.join("state");
        let home = root.join("home");
        let wt = root.join("wt-a");
        let u_dir = root.join("u");
        let d_dir = root.join("d");
        let tmp_dir = root.join("tmp");
        for d in [&state_dir, &home, &wt, &u_dir, &d_dir, &tmp_dir] {
            fs::create_dir_all(d).unwrap();
        }
        let pool = ProjectSccachePool::new(
            &state_dir,
            &home,
            Some(PathBuf::from("/usr/bin/sccache")),
            None,
            ConfinementProbe { ready: true, bwrap_unshare_net: true, reason: None },
        );
        let mut union = BTreeSet::new();
        union.insert(wt.clone());
        let prof = pool.build_daemon_sandbox_profile(
            Path::new("/usr/bin/sccache"),
            &u_dir,
            &d_dir,
            &tmp_dir,
            &union,
        );
        assert!(prof.deny_network, "daemon profile MUST enforce deny_network");
        assert!(prof.resolve_unix_only_dirs.is_empty());
        // No writable root may have exec permission (blocks Probe 1 non-toolchain execve).
        for r in &prof.rules {
            if r.access.write {
                assert!(!r.access.exec, "writable daemon root {} must NOT have exec", r.path.display());
            }
        }
        // meta.json parent is never directly granted to the daemon.
        assert!(!prof.rules.iter().any(|r| r.path == root));
        let _ = fs::remove_dir_all(&root);
    }

    /// Test bridge for `checks/rust_project_sccache_e2e.py`: emits the REAL `SandboxProfile` JSON
    /// generated by `ProjectSccachePool::build_daemon_sandbox_profile` AND exercises the real
    /// `resolve_git_common_dir_safe` against a forged spoof worktree when `E2E_FORGED_WT` is set.
    #[test]
    #[ignore]
    fn export_real_daemon_profile_for_e2e() {
        let state_dir = PathBuf::from(std::env::var("E2E_STATE_DIR").expect("E2E_STATE_DIR"));
        let home = PathBuf::from(std::env::var("E2E_HOME").expect("E2E_HOME"));
        let sccache_bin = PathBuf::from(std::env::var("E2E_SCCACHE_BIN").expect("E2E_SCCACHE_BIN"));
        let socket_dir = PathBuf::from(std::env::var("E2E_SOCKET_DIR").expect("E2E_SOCKET_DIR"));
        let cache_dir = PathBuf::from(std::env::var("E2E_CACHE_DIR").expect("E2E_CACHE_DIR"));
        let tmp_dir = PathBuf::from(std::env::var("E2E_TMP_DIR").expect("E2E_TMP_DIR"));
        let worktrees: BTreeSet<PathBuf> = std::env::var("E2E_WORKTREES")
            .expect("E2E_WORKTREES")
            .split(':')
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect();
        if let Ok(forged) = std::env::var("E2E_FORGED_WT") {
            let res = resolve_git_common_dir_safe(Path::new(&forged), &home, &state_dir);
            assert!(
                res.is_none(),
                "F1 FAIL: resolve_git_common_dir_safe accepted forged worktree {forged}: {res:?}"
            );
        }
        let pool = ProjectSccachePool::new(
            &state_dir,
            &home,
            Some(sccache_bin.clone()),
            None,
            ConfinementProbe { ready: true, bwrap_unshare_net: true, reason: None },
        );
        let prof = pool.build_daemon_sandbox_profile(
            &sccache_bin,
            &socket_dir,
            &cache_dir,
            &tmp_dir,
            &worktrees,
        );
        let out_path = PathBuf::from(std::env::var("E2E_PROFILE_OUT").expect("E2E_PROFILE_OUT"));
        fs::write(&out_path, serde_json::to_string_pretty(&prof).unwrap()).unwrap();
    }
}
