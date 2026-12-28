//! Gateway-managed filtered D-Bus keyring proxy (`xdg-dbus-proxy`, Linux only).
//!
//! Sandboxed agents need desktop keyring access (`org.freedesktop.secrets` et al.) for OAuth sign-in,
//! without gaining access to the raw user session bus (which exposes `org.freedesktop.systemd1` and
//! arbitrary desktop services). This module launches one shared `xdg-dbus-proxy --filter` instance per
//! Gateway inside a private `0700` subdirectory of `$XDG_RUNTIME_DIR` (or validated `/run/user/<uid>`),
//! never under `/tmp` or `<state_dir>`, and fails closed (`None`) whenever the proxy binary, runtime
//! directory, or session bus is unavailable.

use std::ffi::CString;
use std::fs::File;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::io::FromRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Narrow keyring-only D-Bus `--talk=` allowlist enforced by `xdg-dbus-proxy --filter`.
pub const KEYRING_TALK_NAMES: &[&str] = &[
    "org.freedesktop.secrets",
    "org.gnome.keyring",
    "org.freedesktop.portal.Secret",
    "org.kde.kwalletd6",
];

const READY_TIMEOUT: Duration = Duration::from_millis(2500);
const READY_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Probe for an executable `xdg-dbus-proxy` binary (`/usr/bin/xdg-dbus-proxy` first, then `$PATH`).
pub fn probe() -> Option<PathBuf> {
    let is_exec_file = |p: &Path| -> bool {
        std::fs::metadata(p)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
            .unwrap_or(false)
    };
    let std_path = PathBuf::from("/usr/bin/xdg-dbus-proxy");
    if is_exec_file(&std_path) {
        return Some(std_path);
    }
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        let candidate = dir.join("xdg-dbus-proxy");
        if is_exec_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Format an absolute socket path as a canonical D-Bus `unix:path=...` address, percent-encoding
/// every byte outside the D-Bus specification's unescaped character set (`[0-9A-Za-z_/-.\\]`).
pub fn encode_dbus_unix_path_addr(path: &Path) -> String {
    let bytes = path.as_os_str().as_bytes();
    let mut out = String::with_capacity("unix:path=".len() + bytes.len());
    out.push_str("unix:path=");
    for &b in bytes {
        let unescaped = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'/' | b'.' | b'\\');
        if unescaped {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Validate a proxy socket path without following a symlink on the final component (`O_NOFOLLOW`),
/// requiring an existing `S_IFSOCK` inode owned by `expected_uid`.
pub(crate) fn validate_proxy_socket_no_follow(path: &Path, expected_uid: u32) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let fd = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        return false;
    }
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::fstat(fd, &mut st) };
    unsafe { libc::close(fd) };
    if rc < 0 {
        return false;
    }
    let is_sock = (st.st_mode & libc::S_IFMT) == libc::S_IFSOCK;
    let uid_ok = st.st_uid == expected_uid;
    if !is_sock || !uid_ok {
        return false;
    }
    // Verify the immediate parent directory is also a real directory owned by `expected_uid`.
    if let Some(parent) = path.parent() {
        if let Ok(pmeta) = std::fs::symlink_metadata(parent) {
            return pmeta.is_dir() && !pmeta.file_type().is_symlink() && pmeta.uid() == expected_uid;
        }
        return false;
    }
    false
}

/// Select a secure owner-only runtime parent directory for `<proxy_dir>`.
///
/// Strictly requires `$XDG_RUNTIME_DIR` (or `/run/user/<uid>` when unset/empty), validated as a
/// non-symlink `0700` directory owned by `uid`, and NEVER falls back to `/tmp` or any other
/// sandbox-writable temp root. Returns `None` (fail closed) if no valid runtime dir exists.
pub(crate) fn select_runtime_dir_from(xdg_runtime_dir: Option<&Path>, uid: u32) -> Option<PathBuf> {
    let cand = match xdg_runtime_dir.filter(|p| !p.as_os_str().is_empty()) {
        Some(p) => p.to_path_buf(),
        None => PathBuf::from(format!("/run/user/{uid}")),
    };
    if !cand.is_absolute() {
        return None;
    }
    let meta = std::fs::symlink_metadata(&cand).ok()?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return None;
    }
    if meta.uid() != uid || (meta.mode() & 0o077) != 0 {
        return None;
    }
    let canon = std::fs::canonicalize(&cand).ok()?;
    let temp_roots = super::standard_temp_roots();
    if temp_roots.iter().any(|t| canon == *t || canon.starts_with(t)) {
        return None;
    }
    Some(canon)
}

/// Select the host's validated runtime directory from the current process environment.
pub fn select_runtime_dir() -> Option<PathBuf> {
    let xdg_rt = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let uid = unsafe { libc::geteuid() };
    select_runtime_dir_from(xdg_rt.as_deref(), uid)
}

/// One live `xdg-dbus-proxy` child process and its private `0700` socket directory.
pub struct DbusProxyInstance {
    child: Child,
    keepalive_write: Option<File>,
    proxy_dir: PathBuf,
    socket_path: PathBuf,
    real_bus: PathBuf,
}

impl DbusProxyInstance {
    /// Path to the filtered proxy UNIX socket (`<proxy_dir>/bus`).
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Private `0700` directory owning the proxy socket.
    pub fn proxy_dir(&self) -> &Path {
        &self.proxy_dir
    }

    /// Child process PID (useful for diagnostics and lifecycle tests).
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// True if the child is still alive, bound to the expected upstream bus, and the socket passes
    /// `O_NOFOLLOW` + `S_IFSOCK` + `st_uid` validation.
    pub fn is_healthy(&mut self, expected_real_bus: &Path) -> bool {
        if self.real_bus != expected_real_bus {
            return false;
        }
        match self.child.try_wait() {
            Ok(None) => {}
            _ => return false,
        }
        let uid = unsafe { libc::geteuid() };
        validate_proxy_socket_no_follow(&self.socket_path, uid)
    }
}

impl Drop for DbusProxyInstance {
    fn drop(&mut self) {
        // Close the `--fd` keepalive pipe write end first so `xdg-dbus-proxy` exits cleanly.
        drop(self.keepalive_write.take());
        let deadline = Instant::now() + Duration::from_millis(250);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break;
                }
            }
        }
        let _ = std::fs::remove_file(&self.socket_path);
        let _ = std::fs::remove_dir(&self.proxy_dir);
    }
}

/// Start a filtered `xdg-dbus-proxy` instance inside a fresh `0700` subdirectory of `runtime_parent`.
///
/// Uses `--fd=<read_end>` (keeping the write end open in the Gateway) plus `PR_SET_PDEATHSIG(SIGKILL)`
/// so even a sudden Gateway crash or `SIGKILL` tears down the proxy immediately with zero orphans,
/// and waits deterministically (up to 2.5s) until `<proxy_dir>/bus` binds, is `chmod 0600`, and
/// accepts a probe `connect(2)`.
pub fn start_in_dir(
    proxy_bin: &Path,
    runtime_parent: &Path,
    real_bus: &Path,
) -> Result<DbusProxyInstance, String> {
    static SEQ: AtomicU64 = AtomicU64::new(1);

    let uid = unsafe { libc::geteuid() };
    let canon_real_bus = std::fs::canonicalize(real_bus)
        .map_err(|e| format!("canonicalize real bus {}: {e}", real_bus.display()))?;
    let real_meta = std::fs::symlink_metadata(&canon_real_bus)
        .map_err(|e| format!("stat real bus {}: {e}", canon_real_bus.display()))?;
    if !real_meta.file_type().is_socket() || real_meta.uid() != uid {
        return Err(format!(
            "real session bus {} is not a user-owned UNIX socket",
            canon_real_bus.display()
        ));
    }

    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let proxy_dir = runtime_parent.join(format!("pioneer-dbus-proxy-{}-{seq}", std::process::id()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&proxy_dir)
        .map_err(|e| format!("create proxy dir {}: {e}", proxy_dir.display()))?;

    let dir_meta = std::fs::symlink_metadata(&proxy_dir)
        .map_err(|e| format!("stat proxy dir {}: {e}", proxy_dir.display()))?;
    if dir_meta.file_type().is_symlink()
        || !dir_meta.is_dir()
        || dir_meta.uid() != uid
        || (dir_meta.mode() & 0o077) != 0
    {
        let _ = std::fs::remove_dir(&proxy_dir);
        return Err(format!("proxy dir {} failed 0700 owner verification", proxy_dir.display()));
    }

    let socket_path = proxy_dir.join("bus");

    // Create an O_CLOEXEC keepalive pipe: child inherits read end via pre_exec, parent keeps write end.
    let mut fds = [-1i32; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        let err = std::io::Error::last_os_error();
        let _ = std::fs::remove_dir(&proxy_dir);
        return Err(format!("pipe2 for xdg-dbus-proxy --fd: {err}"));
    }
    let read_fd = fds[0];
    let write_fd = fds[1];
    let keepalive_write = unsafe { File::from_raw_fd(write_fd) };

    let parent_pid = unsafe { libc::getpid() };
    let upstream_addr = encode_dbus_unix_path_addr(&canon_real_bus);
    let mut cmd = Command::new(proxy_bin);
    cmd.arg(format!("--fd={read_fd}"))
        .arg(&upstream_addr)
        .arg(&socket_path)
        .arg("--filter");
    for name in KEYRING_TALK_NAMES {
        cmd.arg(format!("--talk={name}"));
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    // SAFETY: pre_exec runs only async-signal-safe syscalls (`prctl`, `getppid`, `_exit`, `fcntl`).
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != parent_pid {
                libc::_exit(1);
            }
            if libc::fcntl(read_fd, libc::F_SETFD, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let spawn_res = cmd.spawn();
    // Always close the parent's copy of `read_fd` immediately after spawn.
    unsafe {
        libc::close(read_fd);
    }

    let mut child = match spawn_res {
        Ok(c) => c,
        Err(e) => {
            drop(keepalive_write);
            let _ = std::fs::remove_dir(&proxy_dir);
            return Err(format!("spawn {}: {e}", proxy_bin.display()));
        }
    };

    // Deterministic readiness wait: confirm child is alive, socket exists with O_NOFOLLOW + S_IFSOCK
    // + uid == geteuid(), permissions tightened to 0600, and connect(2) succeeds.
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                drop(keepalive_write);
                let _ = std::fs::remove_file(&socket_path);
                let _ = std::fs::remove_dir(&proxy_dir);
                return Err(format!("xdg-dbus-proxy exited before ready ({status})"));
            }
            Ok(None) => {}
            Err(e) => {
                drop(keepalive_write);
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&socket_path);
                let _ = std::fs::remove_dir(&proxy_dir);
                return Err(format!("wait xdg-dbus-proxy: {e}"));
            }
        }

        if validate_proxy_socket_no_follow(&socket_path, uid) {
            if std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600)).is_ok()
                && std::fs::symlink_metadata(&socket_path)
                    .map(|m| (m.mode() & 0o777) == 0o600)
                    .unwrap_or(false)
                && UnixStream::connect(&socket_path).is_ok()
            {
                return Ok(DbusProxyInstance {
                    child,
                    keepalive_write: Some(keepalive_write),
                    proxy_dir,
                    socket_path,
                    real_bus: canon_real_bus,
                });
            }
        }

        if Instant::now() >= deadline {
            drop(keepalive_write);
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&socket_path);
            let _ = std::fs::remove_dir(&proxy_dir);
            return Err("timed out waiting for xdg-dbus-proxy socket to bind".into());
        }
        std::thread::sleep(READY_POLL_INTERVAL);
    }
}

/// Shared per-Gateway `xdg-dbus-proxy` manager with lazy startup, health checking, and respawn.
pub struct DbusProxyManager {
    proxy_bin: Option<PathBuf>,
    instance: Mutex<Option<DbusProxyInstance>>,
}

impl DbusProxyManager {
    pub fn new() -> Self {
        Self {
            proxy_bin: probe(),
            instance: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub fn unavailable_for_test() -> Self {
        Self {
            proxy_bin: None,
            instance: Mutex::new(None),
        }
    }

    /// True when an executable `xdg-dbus-proxy` binary was found on the host.
    pub fn is_available(&self) -> bool {
        self.proxy_bin.is_some()
    }

    /// Return the validated path to the live filtered D-Bus proxy socket, lazily starting or
    /// respawning the shared proxy when healthy inputs are present. Fails closed (`None`) if the
    /// proxy binary, validated runtime directory, or real session bus is unavailable.
    pub fn ensure_socket(&self) -> Option<PathBuf> {
        let bin = self.proxy_bin.as_ref()?;
        let real_bus = super::landlock::discover_session_bus_socket()?;
        let mut guard = self.instance.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut inst) = *guard {
            if inst.is_healthy(&real_bus) {
                return Some(inst.socket_path.clone());
            }
        }
        *guard = None;
        let rt_dir = select_runtime_dir()?;
        match start_in_dir(bin, &rt_dir, &real_bus) {
            Ok(inst) => {
                let sock = inst.socket_path.clone();
                *guard = Some(inst);
                Some(sock)
            }
            Err(e) => {
                eprintln!("sandbox: xdg-dbus-proxy failed to start ({e}); failing closed with no D-Bus access");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_dbus_unix_path_escapes_special_bytes_cleanly() {
        assert_eq!(
            encode_dbus_unix_path_addr(Path::new("/run/user/1000/pioneer-dbus-proxy-1/bus")),
            "unix:path=/run/user/1000/pioneer-dbus-proxy-1/bus"
        );
        assert_eq!(
            encode_dbus_unix_path_addr(Path::new("/run/user/1000/my bus,a;b%c/bus")),
            "unix:path=/run/user/1000/my%20bus%2Ca%3Bb%25c/bus"
        );
    }

    #[test]
    fn select_runtime_dir_rejects_tmp_and_loose_permissions() {
        let uid = unsafe { libc::geteuid() };
        // Never allows /tmp or subdirectories of /tmp.
        assert_eq!(select_runtime_dir_from(Some(Path::new("/tmp")), uid), None);

        let tmp_sub = PathBuf::from(format!("/tmp/pioneer-rt-reject-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_sub);
        std::fs::DirBuilder::new().mode(0o700).create(&tmp_sub).unwrap();
        assert_eq!(select_runtime_dir_from(Some(&tmp_sub), uid), None);
        let _ = std::fs::remove_dir_all(&tmp_sub);

        // Rejects non-existent or relative paths.
        assert_eq!(select_runtime_dir_from(Some(Path::new("relative/rt")), uid), None);
        assert_eq!(
            select_runtime_dir_from(Some(Path::new("/nonexistent/pioneer-rt-dir")), uid),
            None
        );

        // When XDG_RUNTIME_DIR is a valid 0700 non-temp dir owned by current uid (e.g. /run/user/<uid>), accepts it.
        if let Some(real_rt) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
            if let Ok(m) = std::fs::symlink_metadata(&real_rt) {
                if !m.file_type().is_symlink() && m.is_dir() && m.uid() == uid && (m.mode() & 0o077) == 0 {
                    assert!(
                        select_runtime_dir_from(Some(&real_rt), uid).is_some(),
                        "valid XDG_RUNTIME_DIR {} should be accepted",
                        real_rt.display()
                    );
                }
            }
        }
    }

    #[test]
    fn real_kernel_dbus_proxy_blocks_systemd1_and_raw_bus_while_allowing_secrets_and_cleans_up() {
        use crate::sandbox::{SandboxProfile, SandboxRule, landlock};
        use wire::perms::DiskAccess;

        let Some(proxy_bin) = probe() else {
            eprintln!("skipping real-kernel dbus proxy test: xdg-dbus-proxy not installed");
            return;
        };
        let Some(real_bus) = landlock::discover_session_bus_socket() else {
            eprintln!("skipping real-kernel dbus proxy test: no live session bus");
            return;
        };
        let abi = landlock::kernel_abi();
        if abi < 9 {
            eprintln!("skipping ABI v9+ raw-bus EACCES check on kernel Landlock ABI v{abi}");
            return;
        }

        // Use a private 0700 parent directory writable even when cargo test itself runs inside a sandbox,
        // while removing `/tmp` from the child's Landlock ruleset so ONLY `proxy_sock` gets FS_RESOLVE_UNIX.
        let test_parent = PathBuf::from(format!("/tmp/pioneer-dbus-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&test_parent);
        std::fs::DirBuilder::new().mode(0o700).create(&test_parent).unwrap();

        let inst = start_in_dir(&proxy_bin, &test_parent, &real_bus)
            .expect("xdg-dbus-proxy should start cleanly against live session bus");
        let proxy_sock = inst.socket_path().to_path_buf();
        let proxy_dir = inst.proxy_dir().to_path_buf();
        let proxy_pid = inst.pid();

        // Verify socket mode is 0600 and directory mode is 0700.
        assert_eq!(std::fs::symlink_metadata(&proxy_sock).unwrap().mode() & 0o777, 0o600);
        assert_eq!(std::fs::symlink_metadata(&proxy_dir).unwrap().mode() & 0o777, 0o700);

        let proj = test_parent.join("proj");
        let home = test_parent.join("home");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&home).unwrap();

        let mut prof = SandboxProfile::for_session(&proj, &[], &[], &[], None, &[], &[], &home);
        // Strip /tmp RW so ONLY the explicit proxy socket gets Landlock FS_RESOLVE_UNIX.
        let tmp_canon = crate::sandbox::resolve_path_strict(Path::new("/tmp"));
        prof.rules.retain(|r| r.path != tmp_canon && r.path != Path::new("/tmp"));
        prof.read_write_paths.retain(|p| *p != tmp_canon && p != Path::new("/tmp"));
        prof.rules.push(SandboxRule { path: test_parent.clone(), access: DiskAccess::READ_EXEC, is_temp_root: false, no_symlinks: false });

        let run_in_landlock = |p: &SandboxProfile, env_bus: Option<&str>, code: &str| -> std::process::Output {
            let p_clone = p.clone();
            let mut cmd = Command::new("/usr/bin/python3");
            cmd.arg("-c").arg(code);
            if let Some(addr) = env_bus {
                cmd.env("DBUS_SESSION_BUS_ADDRESS", addr);
            } else {
                cmd.env_remove("DBUS_SESSION_BUS_ADDRESS");
            }
            unsafe {
                cmd.pre_exec(move || {
                    landlock::apply(&p_clone)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))
                });
            }
            cmd.output().expect("spawn python3 under landlock")
        };

        // 1. With dbus_proxy_socket = Some(proxy_sock):
        //    (a) ListNames works and NEVER lists org.freedesktop.systemd1; calling systemd1 is denied.
        //    (b) Direct AF_UNIX connect(2) to real `$XDG_RUNTIME_DIR/bus` returns kernel EACCES!
        //    (c) NameHasOwner(org.freedesktop.secrets) works cleanly over the proxy.
        let mut prof_with_proxy = prof.clone();
        prof_with_proxy.dbus_proxy_socket = Some(proxy_sock.clone());
        let proxy_addr = encode_dbus_unix_path_addr(&proxy_sock);
        let out_proxy = run_in_landlock(
            &prof_with_proxy,
            Some(&proxy_addr),
            &format!(
                r#"
import errno, socket, subprocess

# (a) ListNames must omit org.freedesktop.systemd1
r_list = subprocess.run(
    ["dbus-send", "--session", "--print-reply", "--dest=org.freedesktop.DBus",
     "/org/freedesktop/DBus", "org.freedesktop.DBus.ListNames"],
    capture_output=True, text=True, timeout=5
)
assert r_list.returncode == 0, f"ListNames failed: {{r_list.stderr}}"
assert "org.freedesktop.systemd1" not in r_list.stdout, f"systemd1 leaked in ListNames: {{r_list.stdout}}"

# (a2) Direct call to org.freedesktop.systemd1 over proxy MUST be denied
r_sd = subprocess.run(
    ["dbus-send", "--session", "--print-reply", "--dest=org.freedesktop.systemd1",
     "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager.ListUnits"],
    capture_output=True, text=True, timeout=5
)
assert r_sd.returncode != 0, f"systemd1 unexpectedly succeeded: {{r_sd.stdout}}"

# (b) Direct AF_UNIX connect(2) to real session bus MUST return kernel EACCES
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
try:
    s.connect({real_bus:?})
    raise SystemExit("UNEXPECTED_RAW_BUS_CONNECT")
except PermissionError:
    pass
except OSError as e:
    assert e.errno == errno.EACCES, f"expected EACCES on raw bus, got {{e}}"
finally:
    s.close()

# (c) org.freedesktop.secrets is permitted through the proxy
r_sec = subprocess.run(
    ["dbus-send", "--session", "--print-reply", "--dest=org.freedesktop.DBus",
     "/org/freedesktop/DBus", "org.freedesktop.DBus.NameHasOwner", "string:org.freedesktop.secrets"],
    capture_output=True, text=True, timeout=5
)
assert r_sec.returncode == 0, f"NameHasOwner(org.freedesktop.secrets) failed: {{r_sec.stderr}}"
print("PROXY_AND_ISOLATION_OK")
"#,
                real_bus = real_bus.to_string_lossy(),
            ),
        );
        assert!(
            out_proxy.status.success(),
            "proxy isolation check failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out_proxy.stdout),
            String::from_utf8_lossy(&out_proxy.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out_proxy.stdout).trim(), "PROXY_AND_ISOLATION_OK");

        // 2. Fail-closed absence: dbus_proxy_socket = None blocks BOTH proxy_sock AND real_bus with EACCES!
        let mut prof_none = prof.clone();
        prof_none.dbus_proxy_socket = None;
        let out_none = run_in_landlock(
            &prof_none,
            None,
            &format!(
                r#"
import errno, os, socket
assert "DBUS_SESSION_BUS_ADDRESS" not in os.environ
for label, target in [("real_bus", {real_bus:?}), ("proxy_sock", {proxy_sock:?})]:
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        s.connect(target)
        raise SystemExit(f"UNEXPECTED_CONNECT_{{label}}")
    except PermissionError:
        pass
    except OSError as e:
        assert e.errno == errno.EACCES, f"{{label}}: expected EACCES, got {{e}}"
    finally:
        s.close()
print("FAIL_CLOSED_NONE_OK")
"#,
                real_bus = real_bus.to_string_lossy(),
                proxy_sock = proxy_sock.to_string_lossy(),
            ),
        );
        assert!(
            out_none.status.success(),
            "fail-closed None check failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out_none.stdout),
            String::from_utf8_lossy(&out_none.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out_none.stdout).trim(), "FAIL_CLOSED_NONE_OK");

        // 3. Dropping DbusProxyInstance tears down the child PID and removes <proxy_dir>/bus + <proxy_dir>.
        drop(inst);
        assert!(!proxy_sock.exists(), "proxy socket should be removed on drop");
        assert!(!proxy_dir.exists(), "proxy dir should be removed on drop");
        let alive = unsafe { libc::kill(proxy_pid as libc::pid_t, 0) } == 0;
        assert!(!alive, "xdg-dbus-proxy child pid {proxy_pid} should be terminated on drop");

        let _ = std::fs::remove_dir_all(&test_parent);
    }
}
