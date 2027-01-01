//! Linux Landlock LSM enforcement (`landlock` 0.4.8, best-effort ABI v1–v5+).

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use landlock::{
    ABI, Access, AccessFs, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset, RulesetAttr,
    RulesetCreated, RulesetCreatedAttr, RulesetStatus,
};

use wire::perms::DiskAccess;

use super::SandboxProfile;

const TARGET_ABI: ABI = ABI::V5;

/// Probe whether the running Linux kernel supports Landlock without restricting the current process.
pub fn probe() -> Option<String> {
    let created = Ruleset::default()
        .set_compatibility(CompatLevel::BestEffort)
        .handle_access(AccessFs::from_all(TARGET_ABI))
        .ok()?
        .create()
        .ok()?;
    drop(created);
    Some("Agents can only read and write inside the active project and your approved folders, enforced by your operating system.".into())
}

/// Map explicit `R/W/X` [`DiskAccess`] flags to Landlock `AccessFs` rights ( §2.2).
///
/// CRITICAL: When `access.exec == false`, strips ONLY `AccessFs::Execute`, leaving `AccessFs::ReadDir`
/// and `AccessFs::ReadFile` intact so directory traversal (`ls`, `read_dir`) never breaks while native
/// `execve` is blocked at the kernel level (`EACCES`).
fn access_for_path(path: &Path, access: DiskAccess, no_symlinks: bool) -> landlock::BitFlags<AccessFs> {
    let mut flags = if access.write {
        AccessFs::from_all(TARGET_ABI)
    } else {
        AccessFs::from_read(TARGET_ABI)
    };
    if !access.exec {
        flags.remove(AccessFs::Execute);
    }
    if no_symlinks {
        flags.remove(AccessFs::MakeSym);
    }
    // Landlock rejects directory-only rights (ReadDir, Make*, Remove*, Refer) on regular files / devices.
    // Keep IoctlDev so character devices like /dev/ptmx and /dev/tty can allocate PTYs under ABI v5+.
    if !path.is_dir() {
        flags &= AccessFs::Execute | AccessFs::WriteFile | AccessFs::ReadFile | AccessFs::Truncate | AccessFs::IoctlDev;
    }
    flags
}

/// Build the kernel Landlock ruleset fd for `profile` (can be called before `fork` or directly in child).
pub fn build_ruleset(profile: &SandboxProfile) -> Result<RulesetCreated, String> {
    let mut created = Ruleset::default()
        .set_compatibility(CompatLevel::BestEffort)
        .handle_access(AccessFs::from_all(TARGET_ABI))
        .map_err(|e| format!("landlock handle_access: {e}"))?
        .create()
        .map_err(|e| format!("landlock create: {e}"))?;

    if !profile.rules.is_empty() {
        let euid = unsafe { libc::geteuid() };
        for rule in &profile.rules {
            if rule.no_symlinks {
                use std::ffi::CString;
                use std::os::fd::{FromRawFd, OwnedFd};
                use std::os::unix::ffi::OsStrExt;
                let Ok(cpath) = CString::new(rule.path.as_os_str().as_bytes()) else {
                    continue;
                };
                let fd = unsafe {
                    libc::open(
                        cpath.as_ptr(),
                        libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                    )
                };
                if fd < 0 {
                    continue;
                }
                let owned = unsafe { OwnedFd::from_raw_fd(fd) };
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                if unsafe { libc::fstat(fd, &mut st) } < 0 {
                    continue;
                }
                let fmt = st.st_mode & libc::S_IFMT;
                if fmt == libc::S_IFLNK || st.st_uid != euid {
                    continue;
                }
                let mut acc = access_for_path(&rule.path, rule.access, true);
                if fmt != libc::S_IFDIR {
                    acc = acc & AccessFs::from_file(TARGET_ABI);
                }
                if !acc.is_empty() {
                    created = created
                        .add_rule(PathBeneath::new(owned, acc))
                        .map_err(|e| format!("landlock rule {} ({}): {e}", rule.path.display(), rule.access.label()))?;
                }
            } else if let Ok(fd) = PathFd::new(&rule.path) {
                let acc = access_for_path(&rule.path, rule.access, false);
                if !acc.is_empty() {
                    created = created
                        .add_rule(PathBeneath::new(fd, acc))
                        .map_err(|e| format!("landlock rule {} ({}): {e}", rule.path.display(), rule.access.label()))?;
                }
            }
        }
    } else {
        // Fallback for hand-constructed profiles in unit tests that populate only `read_paths`/`read_write_paths`.
        for p in &profile.read_paths {
            if let Ok(fd) = PathFd::new(p) {
                let acc = access_for_path(p, DiskAccess::READ_EXEC, false);
                created = created
                    .add_rule(PathBeneath::new(fd, acc))
                    .map_err(|e| format!("landlock read rule {}: {e}", p.display()))?;
            }
        }
        for p in &profile.read_write_paths {
            if let Ok(fd) = PathFd::new(p) {
                let acc = access_for_path(p, DiskAccess::READ_WRITE_EXEC, false);
                created = created
                    .add_rule(PathBeneath::new(fd, acc))
                    .map_err(|e| format!("landlock rw rule {}: {e}", p.display()))?;
            }
        }
    }
    Ok(created)
}

/// Enforce an already-constructed `RulesetCreated` on the current process (and all future children).
/// Only executes `prctl(PR_SET_NO_NEW_PRIVS)` and `landlock_restrict_self`.
pub fn enforce_created(created: RulesetCreated) -> Result<(), String> {
    let status = created
        .restrict_self()
        .map_err(|e| format!("landlock restrict_self: {e}"))?;
    match status.ruleset {
        RulesetStatus::FullyEnforced | RulesetStatus::PartiallyEnforced => Ok(()),
        RulesetStatus::NotEnforced => Err("landlock ruleset was not enforced by kernel".into()),
    }
}

/// Build and immediately enforce Landlock on the current process (used by `--sandbox-exec`).
///
/// On Linux kernels supporting Landlock ABI v9+ (e.g. Linux 7.x), builds and enforces **one
/// single unified ruleset** (`0x1_FFFF`, ABI v5 filesystem rights including `LANDLOCK_ACCESS_FS_REFER`
/// plus ABI v9 `LANDLOCK_ACCESS_FS_RESOLVE_UNIX`) so:
/// - Writable directories retain full cross-directory `rename(2)` / `link(2)` (`REFER`) alongside
///   pathname UNIX socket resolution in a single kernel domain (zero stacked-layer `EXDEV` bug).
/// - Disabled audio sockets (`pipewire-0`, `pulse`), `pipewire-0-manager`, `wayland-*`,
///   `1Password-BrowserSupport.sock`, `gnupg`, `keyring/*`, `ssh-agent`, raw `$XDG_RUNTIME_DIR/bus`,
///   and `docker.sock` return `EACCES` at the kernel level.
/// - Connect-only access is allowed strictly to `profile.dbus_proxy_socket` when provided (never
///   to the user's raw session bus socket).
///
/// On kernels with Landlock ABI v1–v8, falls back to the `landlock` 0.4.8 `BestEffort` ruleset.
pub fn apply(profile: &SandboxProfile) -> Result<(), String> {
    apply_with_session_bus(profile, profile.dbus_proxy_socket.as_deref())
}

/// Return the running Linux kernel's Landlock ABI version (or negative errno if unavailable).
pub fn kernel_abi() -> i64 {
    kernel_landlock_abi()
}

const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1 << 0;
const LANDLOCK_RULE_PATH_BENEATH: u32 = 1;
const FS_EXECUTE: u64 = 1u64 << 0;
const FS_WRITE_FILE: u64 = 1u64 << 1;
const FS_READ_FILE: u64 = 1u64 << 2;
const FS_READ_DIR: u64 = 1u64 << 3;
const FS_MAKE_SYM: u64 = 1u64 << 12;
const FS_TRUNCATE: u64 = 1u64 << 14;
const FS_IOCTL_DEV: u64 = 1u64 << 15;
const FS_RESOLVE_UNIX: u64 = 1u64 << 16;
const ALL_ABI_V5_FS: u64 = (1u64 << 16) - 1; // bits 0..=15 (includes LANDLOCK_ACCESS_FS_REFER = 1 << 13)
const FILE_COMPAT_ABI_V5: u64 = FS_EXECUTE | FS_WRITE_FILE | FS_READ_FILE | FS_TRUNCATE | FS_IOCTL_DEV;

/// Compute the unified ABI v9+ `allowed_access` bitmask for an `fstat`-inspected fd.
///
/// Invariants:
/// - Read-only paths NEVER receive `LANDLOCK_ACCESS_FS_REFER` or `LANDLOCK_ACCESS_FS_RESOLVE_UNIX`.
/// - Writable directories receive `ALL_ABI_V5_FS` (including `REFER`), plus `FS_RESOLVE_UNIX` ONLY
///   when `allow_unix_connect` is true (always `false` for shared `/tmp` & `/var/tmp` temp roots so
///   shared-temp sockets like X11 or tmux stay kernel-blocked).
/// - Non-directories strip all directory-only bits (`READ_DIR`, `REMOVE_*`, `MAKE_*`, `REFER`),
///   keeping `FS_RESOLVE_UNIX` only on writable `S_IFSOCK` inodes when `allow_unix_connect` is true.
/// - Returns `0` when no rights apply (callers MUST skip `landlock_add_rule` to avoid `ENOMSG`).
fn access_for_abi9_fd(access: DiskAccess, is_dir: bool, is_sock: bool, allow_unix_connect: bool, no_symlinks: bool) -> u64 {
    let mut flags = 0u64;
    if access.write {
        flags |= ALL_ABI_V5_FS;
        if no_symlinks {
            flags &= !FS_MAKE_SYM;
        }
        if allow_unix_connect && (is_dir || is_sock) {
            flags |= FS_RESOLVE_UNIX;
        }
        if !access.read {
            flags &= !(FS_READ_FILE | FS_READ_DIR);
        }
    } else if access.read {
        flags |= FS_READ_FILE | FS_READ_DIR;
    }
    if access.exec {
        flags |= FS_EXECUTE;
    } else {
        flags &= !FS_EXECUTE;
    }
    if !is_dir {
        let mut mask = FILE_COMPAT_ABI_V5;
        if access.write && is_sock && allow_unix_connect {
            mask |= FS_RESOLVE_UNIX;
        }
        flags &= mask;
    }
    flags
}

pub fn kernel_landlock_abi() -> i64 {
    unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<libc::c_void>(),
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    }
}

/// Build and enforce Landlock with an explicit validated D-Bus session bus socket path.
/// Uses ONE unified ruleset on ABI >= 9 (zero stacked-domain `REFER` / `EXDEV` bug) and falls
/// back cleanly to `landlock` 0.4.8 on ABI < 9.
pub fn apply_with_session_bus(
    profile: &SandboxProfile,
    session_bus: Option<&Path>,
) -> Result<(), String> {
    if kernel_landlock_abi() >= 9 {
        let expected_uid = Some(unsafe { libc::geteuid() });
        let ruleset_fd = build_unified_abi9_ruleset(profile, session_bus, expected_uid)?;
        unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
        let rc = unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset_fd, 0u32) };
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(ruleset_fd) };
        if rc < 0 {
            return Err(format!("landlock unified abi9 restrict_self: {err}"));
        }
        return Ok(());
    }
    let created = build_ruleset(profile)?;
    enforce_created(created)
}

/// Decode a D-Bus percent-escaped `unix:path=` value (`%XX` hex bytes, rejecting malformed escapes
/// and NUL bytes). Returns `None` if empty, malformed, or not an absolute path.
fn decode_dbus_path_value(raw: &str) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    if raw.is_empty() {
        return None;
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            let b = ((hi << 4) | lo) as u8;
            if b == 0 {
                return None;
            }
            out.push(b);
            i += 3;
        } else {
            if bytes[i] == 0 {
                return None;
            }
            out.push(bytes[i]);
            i += 1;
        }
    }
    if out.is_empty() || out[0] != b'/' {
        return None;
    }
    Some(PathBuf::from(OsString::from_vec(out)))
}

/// Parse `;`-separated `DBUS_SESSION_BUS_ADDRESS` entries in order, returning every syntactically
/// valid absolute `unix:path=...` candidate (ignoring `abstract=`, `tmpdir=`, `tcp:`, etc.).
fn parse_dbus_unix_paths(addr: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in addr.split(';') {
        let entry = entry.trim();
        let Some(rest) = entry.strip_prefix("unix:") else {
            continue;
        };
        for pair in rest.split(',') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            if k == "path" {
                if let Some(p) = decode_dbus_path_value(v) {
                    out.push(p);
                }
                break;
            }
        }
    }
    out
}

/// Validate that `path` canonicalizes to an existing UNIX domain socket (`S_IFSOCK`) owned by
/// `expected_uid` (when provided). Rejects directories, regular files, FIFOs, and foreign UIDs.
fn validate_session_bus_socket(path: &Path, expected_uid: Option<u32>) -> Option<PathBuf> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    if !path.is_absolute() {
        return None;
    }
    let canon = std::fs::canonicalize(path).ok()?;
    let meta = std::fs::symlink_metadata(&canon).ok()?;
    if !meta.file_type().is_socket() {
        return None;
    }
    if let Some(uid) = expected_uid {
        if meta.uid() != uid {
            return None;
        }
    }
    Some(canon)
}

/// Discover the single validated D-Bus session bus socket from explicit inputs (unit-testable).
///
/// Security invariants:
/// - When `dbus_addr` is `Some` and non-empty, parses `;`-separated `unix:path=...` entries in
///   order and returns the FIRST candidate that passes `S_IFSOCK` + UID validation (at most one
///   socket inode). NEVER falls back to `$XDG_RUNTIME_DIR/bus` when `dbus_addr` is explicitly set.
/// - When `dbus_addr` is `None` or empty, checks `<xdg_runtime_dir>/bus` (or `/run/user/<uid>/bus`).
pub(crate) fn discover_session_bus_socket_from(
    dbus_addr: Option<&str>,
    xdg_runtime_dir: Option<&Path>,
    expected_uid: Option<u32>,
) -> Option<PathBuf> {
    if let Some(addr) = dbus_addr.map(str::trim).filter(|s| !s.is_empty()) {
        for cand in parse_dbus_unix_paths(addr) {
            if let Some(valid) = validate_session_bus_socket(&cand, expected_uid) {
                return Some(valid);
            }
        }
        return None;
    }
    let fallback = xdg_runtime_dir
        .map(|rt| rt.join("bus"))
        .or_else(|| expected_uid.map(|uid| PathBuf::from(format!("/run/user/{uid}/bus"))))?;
    validate_session_bus_socket(&fallback, expected_uid)
}

/// Discover the active user's D-Bus session bus socket from the current process environment.
pub fn discover_session_bus_socket() -> Option<PathBuf> {
    let dbus_addr = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
    let xdg_rt = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let uid = Some(unsafe { libc::geteuid() });
    discover_session_bus_socket_from(dbus_addr.as_deref(), xdg_rt.as_deref(), uid)
}

/// Build ONE unified Landlock ABI v9+ ruleset handling `ALL_ABI_V5_FS | FS_RESOLVE_UNIX`
/// (`0x1_FFFF`, bits `0..=16`) in a single kernel domain so writable directories keep
/// `LANDLOCK_ACCESS_FS_REFER` (`1 << 13`) alongside UNIX socket isolation.
fn build_unified_abi9_ruleset(
    profile: &SandboxProfile,
    session_bus: Option<&Path>,
    expected_uid: Option<u32>,
) -> Result<i32, String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    #[repr(C)]
    struct RulesetAttrNet {
        handled_access_fs: u64,
        handled_access_net: u64,
    }

    const LANDLOCK_ACCESS_NET_BIND_TCP: u64 = 1u64 << 0;
    const LANDLOCK_ACCESS_NET_CONNECT_TCP: u64 = 1u64 << 1;

    #[repr(C, packed)]
    struct PathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }

    let attr = RulesetAttrNet {
        handled_access_fs: ALL_ABI_V5_FS | FS_RESOLVE_UNIX,
        handled_access_net: if profile.deny_network {
            LANDLOCK_ACCESS_NET_BIND_TCP | LANDLOCK_ACCESS_NET_CONNECT_TCP
        } else {
            0
        },
    };
    let ruleset_fd = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &attr as *const RulesetAttrNet,
            std::mem::size_of::<RulesetAttrNet>(),
            0u32,
        )
    };
    if ruleset_fd < 0 {
        return Err(format!(
            "landlock unified abi9 create_ruleset: {}",
            std::io::Error::last_os_error()
        ));
    }
    let ruleset_fd = ruleset_fd as i32;

    // Profile paths: normal rules open with `O_PATH | O_CLOEXEC` (so symlinked system dirs
    // like `/bin` -> `/usr/bin` open their target directory inode and `fstat(fd)` sees `S_IFDIR`).
    // Hardened `no_symlinks` rules open with `O_NOFOLLOW`, reject `S_IFLNK`, and verify owner UID
    // on the opened fd so a post-check symlink swap can never widen a grant (zero-TOCTOU).
    let add_profile_path = |p: &Path, access: DiskAccess, allow_unix_connect: bool, no_symlinks: bool| -> Result<(), String> {
        let Ok(cpath) = CString::new(p.as_os_str().as_bytes()) else {
            return Ok(());
        };
        let open_flags = if no_symlinks {
            libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW
        } else {
            libc::O_PATH | libc::O_CLOEXEC
        };
        let fd = unsafe { libc::open(cpath.as_ptr(), open_flags) };
        if fd < 0 {
            return Ok(());
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } < 0 {
            unsafe { libc::close(fd) };
            return Ok(());
        }
        let fmt = st.st_mode & libc::S_IFMT;
        if no_symlinks {
            let uid_ok = expected_uid.is_none_or(|uid| st.st_uid == uid);
            if fmt == libc::S_IFLNK || !uid_ok {
                unsafe { libc::close(fd) };
                return Ok(());
            }
        }
        let allowed_access = access_for_abi9_fd(
            access,
            fmt == libc::S_IFDIR,
            fmt == libc::S_IFSOCK,
            allow_unix_connect,
            no_symlinks,
        );
        if allowed_access == 0 {
            unsafe { libc::close(fd) };
            return Ok(());
        }
        let rule = PathBeneathAttr { allowed_access, parent_fd: fd };
        let rc = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset_fd,
                LANDLOCK_RULE_PATH_BENEATH,
                &rule as *const PathBeneathAttr,
                0u32,
            )
        };
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        if rc < 0 {
            return Err(format!(
                "landlock unified rule {} ({}): {err}",
                p.display(),
                access.label()
            ));
        }
        Ok(())
    };

    // Benign system socket paths: grant `FS_RESOLVE_UNIX` ONLY (zero extra read/write rights).
    let add_resolve_only_path = |p: &Path| -> Result<(), String> {
        let Ok(cpath) = CString::new(p.as_os_str().as_bytes()) else {
            return Ok(());
        };
        let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if fd < 0 {
            return Ok(());
        }
        let rule = PathBeneathAttr {
            allowed_access: FS_RESOLVE_UNIX,
            parent_fd: fd,
        };
        let rc = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset_fd,
                LANDLOCK_RULE_PATH_BENEATH,
                &rule as *const PathBeneathAttr,
                0u32,
            )
        };
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        if rc < 0 {
            return Err(format!("landlock resolve_unix rule {}: {err}", p.display()));
        }
        Ok(())
    };

    // Zero-TOCTOU session-bus rule: open canonical socket with O_PATH | O_CLOEXEC | O_NOFOLLOW
    // and verify S_IFSOCK + st_uid on the EXACT fd handed to `landlock_add_rule`.
    let add_verified_socket = |p: &Path| -> Result<(), String> {
        let Ok(cpath) = CString::new(p.as_os_str().as_bytes()) else {
            return Ok(());
        };
        let fd = unsafe {
            libc::open(
                cpath.as_ptr(),
                libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if fd < 0 {
            return Ok(());
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let fstat_rc = unsafe { libc::fstat(fd, &mut st) };
        if fstat_rc < 0 {
            unsafe { libc::close(fd) };
            return Ok(());
        }
        let is_sock = (st.st_mode & libc::S_IFMT) == libc::S_IFSOCK;
        let uid_ok = expected_uid.is_none_or(|uid| st.st_uid == uid);
        if !is_sock || !uid_ok {
            unsafe { libc::close(fd) };
            return Ok(());
        }
        let rule = PathBeneathAttr {
            allowed_access: FS_RESOLVE_UNIX,
            parent_fd: fd,
        };
        let rc = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset_fd,
                LANDLOCK_RULE_PATH_BENEATH,
                &rule as *const PathBeneathAttr,
                0u32,
            )
        };
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        if rc < 0 {
            return Err(format!("landlock resolve_unix session_bus {}: {err}", p.display()));
        }
        Ok(())
    };

    let temp_roots = super::standard_temp_roots();
    let mut res = Ok(());
    if !profile.rules.is_empty() {
        for r in &profile.rules {
            let allow_unix_connect = !r.is_temp_root && !temp_roots.iter().any(|t| r.path == *t);
            if let Err(e) = add_profile_path(&r.path, r.access, allow_unix_connect, r.no_symlinks) {
                res = Err(e);
                break;
            }
        }
    } else {
        for p in &profile.read_paths {
            if let Err(e) = add_profile_path(p, DiskAccess::READ_EXEC, false, false) {
                res = Err(e);
                break;
            }
        }
        if res.is_ok() {
            for p in &profile.read_write_paths {
                let allow_unix_connect = !temp_roots.iter().any(|t| p == t);
                if let Err(e) = add_profile_path(p, DiskAccess::READ_WRITE_EXEC, allow_unix_connect, false) {
                    res = Err(e);
                    break;
                }
            }
        }
    }
    // Zero-TOCTOU resolve-unix-only directory rule (e.g. per-project sccache `u/`):
    // open with `O_PATH | O_CLOEXEC | O_NOFOLLOW`, verify `S_IFDIR` and owner UID, and grant ONLY
    // `FS_RESOLVE_UNIX` (zero read, readdir, write, make, or remove rights).
    let add_verified_resolve_unix_dir = |p: &Path| -> Result<(), String> {
        let Ok(cpath) = CString::new(p.as_os_str().as_bytes()) else {
            return Ok(());
        };
        let fd = unsafe {
            libc::open(
                cpath.as_ptr(),
                libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if fd < 0 {
            return Ok(());
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let fstat_rc = unsafe { libc::fstat(fd, &mut st) };
        if fstat_rc < 0 {
            unsafe { libc::close(fd) };
            return Ok(());
        }
        let is_dir = (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
        let uid_ok = expected_uid.is_none_or(|uid| st.st_uid == uid);
        if !is_dir || !uid_ok {
            unsafe { libc::close(fd) };
            return Ok(());
        }
        let rule = PathBeneathAttr {
            allowed_access: FS_RESOLVE_UNIX,
            parent_fd: fd,
        };
        let rc = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset_fd,
                LANDLOCK_RULE_PATH_BENEATH,
                &rule as *const PathBeneathAttr,
                0u32,
            )
        };
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        if rc < 0 {
            return Err(format!("landlock resolve_unix_only_dir {}: {err}", p.display()));
        }
        Ok(())
    };

    if res.is_ok() {
        for u_dir in &profile.resolve_unix_only_dirs {
            if let Err(e) = add_verified_resolve_unix_dir(u_dir) {
                res = Err(e);
                break;
            }
        }
    }
    if res.is_ok() && !profile.deny_network {
        for sys_sock in ["/run/systemd/resolve", "/run/systemd/userdb", "/run/nscd", "/dev/log"] {
            if let Err(e) = add_resolve_only_path(Path::new(sys_sock)) {
                res = Err(e);
                break;
            }
        }
    }
    if res.is_ok() && !profile.deny_network {
        if let Some(bus_path) = session_bus {
            res = add_verified_socket(bus_path);
        }
    }

    match res {
        Ok(()) => Ok(ruleset_fd),
        Err(e) => {
            unsafe { libc::close(ruleset_fd) };
            Err(e)
        }
    }
}

/// Write `profile` to a temporary file under `<state_dir>/sandbox-profiles/` and return the self-exec
/// command `(current_exe, ["--sandbox-exec", profile_file, "--", program, args...])`.
pub fn wrap_via_self_exec(
    profile: &SandboxProfile,
    state_dir: &Path,
    program: &Path,
    args: &[String],
) -> Result<(PathBuf, Vec<String>), String> {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let dir = state_dir.join("sandbox-profiles");
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir sandbox-profiles: {e}"))?;
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let file = dir.join(format!("prof-{}-{n}.json", std::process::id()));
    let json = serde_json::to_string(profile).map_err(|e| format!("serialize sandbox profile: {e}"))?;
    std::fs::write(&file, json).map_err(|e| format!("write sandbox profile: {e}"))?;

    let mut out_args = Vec::with_capacity(args.len() + 4);
    out_args.push("--sandbox-exec".into());
    out_args.push(file.display().to_string());
    out_args.push("--".into());
    out_args.push(program.display().to_string());
    out_args.extend(args.iter().cloned());
    Ok((exe, out_args))
}

/// Execute `--sandbox-exec <profile.json> -- <program> <args...>`:
/// reads & deletes the profile file, enforces Landlock in this process, then `execvp`s `<program>`.
pub fn run_sandbox_exec(rest: &[String]) -> Result<(), String> {
    let profile_path = rest.first().ok_or("missing profile path")?;
    let sep = rest.iter().position(|a| a == "--").ok_or("missing `--` separator")?;
    let cmd_slice = &rest[sep + 1..];
    let (prog, prog_args) = cmd_slice.split_first().ok_or("missing target command after `--`")?;

    let text = std::fs::read_to_string(profile_path)
        .map_err(|e| format!("read profile {profile_path}: {e}"))?;
    let _ = std::fs::remove_file(profile_path);
    let profile: SandboxProfile = serde_json::from_str(&text)
        .map_err(|e| format!("parse profile {profile_path}: {e}"))?;

    let uid = unsafe { libc::geteuid() };
    let valid_proxy = profile
        .dbus_proxy_socket
        .as_deref()
        .filter(|p| super::dbus_proxy::validate_proxy_socket_no_follow(p, uid))
        .map(Path::to_path_buf);

    apply_with_session_bus(&profile, valid_proxy.as_deref())?;

    let mut cmd = std::process::Command::new(prog);
    cmd.args(prog_args);
    super::strip_secret_env_std(&mut cmd);
    if let Some(ref sock) = valid_proxy {
        cmd.env(
            "DBUS_SESSION_BUS_ADDRESS",
            super::dbus_proxy::encode_dbus_unix_path_addr(sock),
        );
    } else {
        cmd.env_remove("DBUS_SESSION_BUS_ADDRESS");
    }
    let err = cmd.exec();
    Err(format!("exec {prog}: {err}"))
}

/// Write a persistent `0600` sandbox profile for a project service and return
/// `(current_exe, ["--sandbox-exec-service", profile_file, exit_file, "--", program, args...])`.
pub fn wrap_service_via_self_exec(
    profile: &SandboxProfile,
    profile_file: &Path,
    exit_file: &Path,
    program: &Path,
    args: &[String],
) -> Result<(PathBuf, Vec<String>), String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    if let Some(parent) = profile_file.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir service sandbox dir: {e}"))?;
    }
    let json = serde_json::to_string(profile).map_err(|e| format!("serialize service sandbox profile: {e}"))?;
    let tmp = profile_file.with_extension(format!("sandbox.tmp.{}", std::process::id()));
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("open service sandbox profile tmp: {e}"))?;
        f.write_all(json.as_bytes())
            .map_err(|e| format!("write service sandbox profile: {e}"))?;
    }
    std::fs::rename(&tmp, profile_file).map_err(|e| format!("install service sandbox profile: {e}"))?;

    let mut out_args = Vec::with_capacity(args.len() + 5);
    out_args.push("--sandbox-exec-service".into());
    out_args.push(profile_file.display().to_string());
    out_args.push(exit_file.display().to_string());
    out_args.push("--".into());
    out_args.push(program.display().to_string());
    out_args.extend(args.iter().cloned());
    Ok((exe, out_args))
}

/// Execute `--sandbox-exec-service <profile.json> <exit.file> -- <program> <args...>`:
/// keeps `<profile.json>` on disk for restarts/reboots, pre-opens `<exit.file>` with `O_CLOEXEC`
/// (`0600`, empty until natural exit), enforces Landlock on this process (and all descendants)
/// before spawning `<program>`, waits for natural exit, records the exit code via the pre-opened
/// `O_CLOEXEC` fd (never exposing `state_dir` to the service), and exits with the child's code.
pub fn run_sandbox_exec_service(rest: &[String]) -> Result<i32, String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let profile_path = rest.first().ok_or("missing profile path")?;
    let exit_path = rest.get(1).ok_or("missing exit file path")?;
    let sep = rest.iter().position(|a| a == "--").ok_or("missing `--` separator")?;
    let cmd_slice = &rest[sep + 1..];
    let (prog, prog_args) = cmd_slice.split_first().ok_or("missing target command after `--`")?;

    let text = std::fs::read_to_string(profile_path)
        .map_err(|e| format!("read service profile {profile_path}: {e}"))?;
    let profile: SandboxProfile = serde_json::from_str(&text)
        .map_err(|e| format!("parse service profile {profile_path}: {e}"))?;

    // Pre-open exit file BEFORE Landlock with O_CLOEXEC + 0600 (empty until natural child exit,
    // so external stop/reboot leaves it empty -> parsed as stopped, not exited).
    if let Some(parent) = Path::new(exit_path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut exit_file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(exit_path)
        .map_err(|e| format!("open exit file {exit_path}: {e}"))?;

    // Harden the wrapper itself (`PR_SET_DUMPABLE=0`) so the same-UID service child cannot
    // inspect `/proc/<ppid>/fd/*` or `/proc/<ppid>/mem` before Landlock restricts everything.
    unsafe {
        let _ = libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
    }

    // Enforce Landlock on this wrapper process BEFORE spawning the child (fail closed on error).
    // Child inherits the Landlock domain automatically and receives zero access to state_dir,
    // exit_file, or any D-Bus socket regardless of profile JSON.
    apply_with_session_bus(&profile, None)?;

    let mut cmd = std::process::Command::new(prog);
    cmd.args(prog_args)
        .env_remove("DBUS_SESSION_BUS_ADDRESS");
    super::strip_secret_env_std(&mut cmd);
    let status = cmd
        .status()
        .map_err(|e| format!("spawn {prog}: {e}"))?;
    let code = status.code().unwrap_or(1);
    let _ = writeln!(exit_file, "{code}");
    let _ = exit_file.flush();
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn dbus_session_bus_discovery_parses_valid_and_rejects_invalid_or_fallback_when_set() {
        let rt = PathBuf::from(format!("/tmp/pioneer-dbus-disc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&rt);
        std::fs::create_dir_all(&rt).unwrap();

        let bus_sock = rt.join("bus");
        let space_sock = rt.join("my bus");
        let regular_file = rt.join("not-a-sock");
        let dir_link = rt.join("link-to-dir");
        let _l_bus = UnixListener::bind(&bus_sock).unwrap();
        let _l_space = UnixListener::bind(&space_sock).unwrap();
        std::fs::write(&regular_file, "hi").unwrap();
        std::os::unix::fs::symlink(&rt, &dir_link).unwrap();

        let uid = unsafe { libc::geteuid() };
        let canon_bus = std::fs::canonicalize(&bus_sock).unwrap();
        let canon_space = std::fs::canonicalize(&space_sock).unwrap();

        // 1. Standard unix:path= and unix:path=,guid=...
        let a1 = format!("unix:path={}", bus_sock.display());
        assert_eq!(
            discover_session_bus_socket_from(Some(&a1), Some(&rt), Some(uid)),
            Some(canon_bus.clone())
        );
        let a2 = format!("unix:path={},guid=deadbeef1234", bus_sock.display());
        assert_eq!(
            discover_session_bus_socket_from(Some(&a2), Some(&rt), Some(uid)),
            Some(canon_bus.clone())
        );

        // 2. Multi-entry list: skips tcp:, skips missing/regular, picks first valid S_IFSOCK.
        let a3 = format!(
            "tcp:host=127.0.0.1,port=1234;unix:path={};unix:path={};unix:path={}",
            regular_file.display(),
            bus_sock.display(),
            space_sock.display()
        );
        assert_eq!(
            discover_session_bus_socket_from(Some(&a3), Some(&rt), Some(uid)),
            Some(canon_bus.clone())
        );

        // 3. Percent-escaped path (%20) decodes cleanly; malformed escapes or NUL (%00) rejected.
        let a_esc = format!("unix:path={}/my%20bus", rt.display());
        assert_eq!(
            discover_session_bus_socket_from(Some(&a_esc), Some(&rt), Some(uid)),
            Some(canon_space)
        );
        let a_nul = format!("unix:path={}/bus%00x", rt.display());
        assert_eq!(discover_session_bus_socket_from(Some(&a_nul), Some(&rt), Some(uid)), None);
        let a_bad_hex = format!("unix:path={}/bus%ZZ", rt.display());
        assert_eq!(discover_session_bus_socket_from(Some(&a_bad_hex), Some(&rt), Some(uid)), None);

        // 4. Explicit DBUS_SESSION_BUS_ADDRESS set -> NEVER falls back to rt_dir/bus.
        assert_eq!(
            discover_session_bus_socket_from(Some("unix:abstract=/tmp/dbus-abs"), Some(&rt), Some(uid)),
            None
        );
        assert_eq!(
            discover_session_bus_socket_from(Some("disabled:"), Some(&rt), Some(uid)),
            None
        );
        assert_eq!(
            discover_session_bus_socket_from(Some("unix:path=/nonexistent/bus"), Some(&rt), Some(uid)),
            None
        );

        // 5. Rejects directories, regular files, symlinks to directories, relative paths, and wrong UID.
        let a_dir = format!("unix:path={}", rt.display());
        assert_eq!(discover_session_bus_socket_from(Some(&a_dir), Some(&rt), Some(uid)), None);
        let a_file = format!("unix:path={}", regular_file.display());
        assert_eq!(discover_session_bus_socket_from(Some(&a_file), Some(&rt), Some(uid)), None);
        let a_link = format!("unix:path={}", dir_link.display());
        assert_eq!(discover_session_bus_socket_from(Some(&a_link), Some(&rt), Some(uid)), None);
        assert_eq!(
            discover_session_bus_socket_from(Some("unix:path=relative/bus"), Some(&rt), Some(uid)),
            None
        );
        assert_eq!(
            discover_session_bus_socket_from(Some(&a1), Some(&rt), Some(u32::MAX)),
            None
        );

        // 6. Unset or empty DBUS_SESSION_BUS_ADDRESS falls back to <xdg_runtime_dir>/bus.
        assert_eq!(
            discover_session_bus_socket_from(None, Some(&rt), Some(uid)),
            Some(canon_bus.clone())
        );
        assert_eq!(
            discover_session_bus_socket_from(Some("  "), Some(&rt), Some(uid)),
            Some(canon_bus)
        );

        let _ = std::fs::remove_dir_all(&rt);
    }

    #[test]
    fn access_for_abi9_fd_masks_every_disk_access_and_file_type_cleanly() {
        const FS_REFER: u64 = 1u64 << 13;
        // Empty access returns 0 so caller skips landlock_add_rule cleanly (zero ENOMSG).
        assert_eq!(access_for_abi9_fd(DiskAccess { read: false, write: false, exec: false }, true, false, true, false), 0);
        assert_eq!(access_for_abi9_fd(DiskAccess { read: false, write: false, exec: false }, false, true, true, false), 0);

        // Read-only dir / file: NEVER grants REFER or RESOLVE_UNIX; READ strips EXECUTE.
        let ro_dir = access_for_abi9_fd(DiskAccess::READ, true, false, true, false);
        assert_eq!(ro_dir, FS_READ_FILE | FS_READ_DIR);
        assert_eq!(ro_dir & (FS_REFER | FS_RESOLVE_UNIX | FS_EXECUTE), 0);

        let rx_dir = access_for_abi9_fd(DiskAccess::READ_EXEC, true, false, true, false);
        assert_eq!(rx_dir, FS_READ_FILE | FS_READ_DIR | FS_EXECUTE);
        assert_eq!(rx_dir & (FS_REFER | FS_RESOLVE_UNIX), 0);

        let ro_sock = access_for_abi9_fd(DiskAccess::READ_EXEC, false, true, true, false);
        assert_eq!(ro_sock, FS_READ_FILE | FS_EXECUTE);
        assert_eq!(ro_sock & (FS_REFER | FS_RESOLVE_UNIX), 0);

        // Shared temp root (allow_unix_connect = false): keeps FULL file/dir RWX + REFER, strips RESOLVE_UNIX.
        let tmp_rwx = access_for_abi9_fd(DiskAccess::READ_WRITE_EXEC, true, false, false, false);
        assert_eq!(tmp_rwx, ALL_ABI_V5_FS);
        assert_ne!(tmp_rwx & FS_REFER, 0);
        assert_eq!(tmp_rwx & FS_RESOLVE_UNIX, 0);

        // Writable dir: grants REFER + RESOLVE_UNIX; RW strips EXECUTE, RWX keeps it.
        let rw_dir = access_for_abi9_fd(DiskAccess::READ_WRITE, true, false, true, false);
        assert_ne!(rw_dir & FS_REFER, 0);
        assert_ne!(rw_dir & FS_RESOLVE_UNIX, 0);
        assert_eq!(rw_dir & FS_EXECUTE, 0);

        // no_symlinks strips FS_MAKE_SYM in both ABI v5 and ABI v9 masks.
        assert_eq!(FS_MAKE_SYM, landlock::BitFlags::<AccessFs>::from(AccessFs::MakeSym).bits());
        let rw_nosym = access_for_abi9_fd(DiskAccess::READ_WRITE, true, false, true, true);
        assert_eq!(rw_nosym & FS_MAKE_SYM, 0);
        assert_ne!(rw_nosym & FS_WRITE_FILE, 0);
        let v5_nosym = access_for_path(Path::new("/tmp"), DiskAccess::READ_WRITE, true);
        assert!(!v5_nosym.contains(AccessFs::MakeSym));
        assert!(v5_nosym.contains(AccessFs::WriteFile));

        let rwx_dir = access_for_abi9_fd(DiskAccess::READ_WRITE_EXEC, true, false, true, false);
        assert_eq!(rwx_dir, ALL_ABI_V5_FS | FS_RESOLVE_UNIX);

        // Writable socket: keeps RESOLVE_UNIX only when allowed, strips dir-only bits (REFER, READ_DIR).
        let rw_sock = access_for_abi9_fd(DiskAccess::READ_WRITE, false, true, true, false);
        assert_ne!(rw_sock & FS_RESOLVE_UNIX, 0);
        assert_eq!(rw_sock & (FS_REFER | FS_READ_DIR | FS_EXECUTE), 0);

        let rw_sock_denied = access_for_abi9_fd(DiskAccess::READ_WRITE, false, true, false, false);
        assert_eq!(rw_sock_denied & FS_RESOLVE_UNIX, 0);

        // Writable regular/device node: keeps IOCTL_DEV, strips dir-only bits and RESOLVE_UNIX.
        let rw_dev = access_for_abi9_fd(DiskAccess::READ_WRITE, false, false, true, false);
        assert_ne!(rw_dev & FS_IOCTL_DEV, 0);
        assert_eq!(rw_dev & (FS_REFER | FS_READ_DIR | FS_RESOLVE_UNIX | FS_EXECUTE), 0);
    }

    #[test]
    fn abi9_blocks_unix_socket_connect_in_shared_tmp_while_allowing_regular_file_rw() {
        if kernel_landlock_abi() < 9 {
            eprintln!("skipping ABI v9+ shared /tmp socket EACCES check on ABI v{}", kernel_landlock_abi());
            return;
        }
        let base = PathBuf::from(format!("/tmp/pioneer-tmp-sock-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let proj = base.join("proj");
        let home = base.join("home");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&home).unwrap();

        // Bind a UNIX socket directly inside shared `/tmp` (modeling `/tmp/.X11-unix/X0` or `/tmp/tmux-$UID/default`).
        let tmp_sock = base.join("shared-x11-like.sock");
        let _listener = UnixListener::bind(&tmp_sock).unwrap();

        // Use the real `SandboxProfile::for_session` which includes `/tmp` (`is_temp_root: true`) as RW.
        let prof = SandboxProfile::for_session(&proj, &[], &[], &[], None, &[], &[], &home);
        assert!(
            prof.rules.iter().any(|r| r.path == Path::new("/tmp") && r.is_temp_root && r.access.write),
            "expected /tmp rule with is_temp_root=true in session profile"
        );

        let rw_file = base.join("scratch-ok.txt");
        let renamed_file = base.join("scratch-renamed.txt");
        let mut cmd = std::process::Command::new("/usr/bin/python3");
        cmd.arg("-c").arg(format!(
            r#"
import errno, os, socket
# 1. Regular file RW + rename inside /tmp MUST still work.
with open({rw_file:?}, "w") as f:
    f.write("tmp-rw-ok")
os.rename({rw_file:?}, {renamed_file:?})
assert open({renamed_file:?}).read() == "tmp-rw-ok"

# 2. Connecting to a UNIX socket inside /tmp MUST return kernel EACCES on ABI v9+!
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
try:
    s.connect({tmp_sock:?})
    raise SystemExit("UNEXPECTED_TMP_SOCK_CONNECT")
except PermissionError:
    pass
except OSError as e:
    assert e.errno == errno.EACCES, f"expected EACCES on /tmp socket, got {{e}}"
finally:
    s.close()
print("TMP_SOCK_BLOCKED_AND_RW_OK")
"#,
            rw_file = rw_file.to_string_lossy(),
            renamed_file = renamed_file.to_string_lossy(),
            tmp_sock = tmp_sock.to_string_lossy(),
        ));
        let p_clone = prof.clone();
        unsafe {
            cmd.pre_exec(move || {
                apply(&p_clone).map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))
            });
        }
        let out = cmd.output().expect("spawn python3 under landlock");
        assert!(
            out.status.success(),
            "shared /tmp socket isolation check failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "TMP_SOCK_BLOCKED_AND_RW_OK");

        let _ = std::fs::remove_dir_all(&base);
    }
}
