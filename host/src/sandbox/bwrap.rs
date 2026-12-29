//! Bubblewrap (`bwrap`) fallback OS Disk Guard for Linux kernels without Landlock.

use std::path::{Path, PathBuf};

use super::SandboxProfile;

/// Locate `bwrap` on the machine.
pub fn probe() -> Option<PathBuf> {
    let std_path = PathBuf::from("/usr/bin/bwrap");
    if std_path.is_file() {
        return Some(std_path);
    }
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        let candidate = dir.join("bwrap");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Wrap `(program, args)` in a `bwrap` invocation matching `profile`.
pub fn wrap_command(
    bwrap_bin: &Path,
    profile: &SandboxProfile,
    program: &Path,
    args: &[String],
) -> (PathBuf, Vec<String>) {
    let mut out = vec![
        "--die-with-parent".to_owned(),
        "--new-session".to_owned(),
        "--unshare-pid".to_owned(),
        "--dev".to_owned(),
        "/dev".to_owned(),
        "--proc".to_owned(),
        "/proc".to_owned(),
        "--tmpfs".to_owned(),
        "/run".to_owned(),
    ];
    if profile.deny_network {
        out.push("--unshare-net".to_owned());
        out.extend(["--unsetenv".to_owned(), "XDG_RUNTIME_DIR".to_owned()]);
    }
    if !profile.deny_network && Path::new("/run/systemd/resolve").exists() {
        out.extend([
            "--ro-bind".to_owned(),
            "/run/systemd/resolve".to_owned(),
            "/run/systemd/resolve".to_owned(),
        ]);
    }
    for u_dir in &profile.resolve_unix_only_dirs {
        let s = u_dir.display().to_string();
        out.extend(["--ro-bind".to_owned(), s.clone(), s]);
    }
    let is_excluded_compiler_cache = |p: &Path| -> bool {
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        if name != "sccache" && name != "ccache" {
            return false;
        }
        p.parent().and_then(|par| par.file_name()).and_then(|n| n.to_str()) == Some(".cache")
    };
    if !profile.rules.is_empty() {
        for r in &profile.rules {
            if r.path == Path::new("/dev")
                || r.path == Path::new("/proc")
                || r.path == Path::new("/run")
                || r.path == Path::new("/run/systemd/resolve")
                || is_excluded_compiler_cache(&r.path)
            {
                continue;
            }
            if r.path.starts_with("/dev/") {
                if super::model::is_safe_hardware_dev_path(&r.path) && r.path.exists() {
                    let s = r.path.display().to_string();
                    out.extend(["--dev-bind".to_owned(), s.clone(), s]);
                }
                continue;
            }
            let s = r.path.display().to_string();
            if r.access.write {
                out.extend(["--bind".to_owned(), s.clone(), s]);
            } else if r.access.read {
                out.extend(["--ro-bind".to_owned(), s.clone(), s]);
            }
        }
    } else {
        for p in &profile.read_paths {
            if p == Path::new("/dev")
                || p == Path::new("/proc")
                || p == Path::new("/run")
                || p == Path::new("/run/systemd/resolve")
            {
                continue;
            }
            let s = p.display().to_string();
            out.extend(["--ro-bind".to_owned(), s.clone(), s]);
        }
        for p in &profile.read_write_paths {
            if is_excluded_compiler_cache(p) {
                continue;
            }
            if p.starts_with("/dev/") {
                if super::model::is_safe_hardware_dev_path(p) && p.exists() {
                    let s = p.display().to_string();
                    out.extend(["--dev-bind".to_owned(), s.clone(), s]);
                }
                continue;
            }
            let s = p.display().to_string();
            out.extend(["--bind".to_owned(), s.clone(), s]);
        }
    }
    for key in super::stripped_secret_env_keys() {
        out.extend(["--unsetenv".to_owned(), key]);
    }
    // Bind only the Gateway-managed filtered D-Bus keyring proxy socket when present and valid;
    // never bind the raw session bus, and unset DBUS_SESSION_BUS_ADDRESS when no proxy is present.
    #[cfg(target_os = "linux")]
    let valid_dbus_proxy = profile.dbus_proxy_socket.as_deref().filter(|sock| {
        let uid = unsafe { libc::geteuid() };
        super::dbus_proxy::validate_proxy_socket_no_follow(sock, uid)
    });
    #[cfg(not(target_os = "linux"))]
    let valid_dbus_proxy: Option<&Path> = None;

    if let Some(sock) = valid_dbus_proxy {
        let s = sock.display().to_string();
        #[cfg(target_os = "linux")]
        let addr = super::dbus_proxy::encode_dbus_unix_path_addr(sock);
        #[cfg(not(target_os = "linux"))]
        let addr = format!("unix:path={s}");
        out.extend(["--bind".to_owned(), s.clone(), s]);
        out.extend(["--setenv".to_owned(), "DBUS_SESSION_BUS_ADDRESS".to_owned(), addr]);
    } else {
        out.extend(["--unsetenv".to_owned(), "DBUS_SESSION_BUS_ADDRESS".to_owned()]);
    }

    out.push("--".into());
    out.push(program.display().to_string());
    out.extend(args.iter().cloned());
    (bwrap_bin.to_path_buf(), out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::SandboxRule;
    use wire::perms::DiskAccess;

    #[test]
    fn bwrap_dev_binds_safe_hardware_devices_in_both_rules_and_fallback_branches() {
        let probe_hw = [
            "/dev/nvidiactl",
            "/dev/dri",
            "/dev/snd",
            "/dev/udmabuf",
            "/dev/dma_heap",
        ]
        .into_iter()
        .map(PathBuf::from)
        .find(|p| p.exists());

        let Some(hw) = probe_hw else {
            return;
        };
        let hw_s = hw.display().to_string();

        // Branch 1: `profile.rules` populated.
        let profile_rules = SandboxProfile {
            rules: vec![
                SandboxRule { path: PathBuf::from("/dev/null"), access: DiskAccess::READ_WRITE, is_temp_root: false, no_symlinks: false },
                SandboxRule { path: PathBuf::from("/dev/mem"), access: DiskAccess::READ_WRITE, is_temp_root: false, no_symlinks: false },
                SandboxRule { path: hw.clone(), access: DiskAccess::READ_WRITE, is_temp_root: false, no_symlinks: false },
                SandboxRule { path: PathBuf::from("/tmp"), access: DiskAccess::READ_WRITE_EXEC, is_temp_root: true, no_symlinks: false },
            ],
            read_paths: Vec::new(),
            read_write_paths: Vec::new(),
            hidden_paths: Vec::new(),
            dbus_proxy_socket: None,
            resolve_unix_only_dirs: Vec::new(),
            deny_network: false,
        };
        let (_, args1) = wrap_command(Path::new("/usr/bin/bwrap"), &profile_rules, Path::new("/bin/true"), &[]);
        assert!(
            args1.windows(3).any(|w| w == ["--dev-bind", &hw_s, &hw_s]),
            "rules branch must --dev-bind safe hardware device {hw_s}: {args1:?}"
        );
        assert!(
            !args1.iter().any(|a| a == "/dev/null" || a == "/dev/mem"),
            "rules branch must never --dev-bind /dev/null or /dev/mem: {args1:?}"
        );

        // Branch 2: fallback `read_write_paths` (`profile.rules` empty).
        let profile_fallback = SandboxProfile {
            rules: Vec::new(),
            read_paths: vec![PathBuf::from("/usr")],
            read_write_paths: vec![
                PathBuf::from("/dev/null"),
                PathBuf::from("/dev/mem"),
                hw,
                PathBuf::from("/tmp"),
            ],
            hidden_paths: Vec::new(),
            dbus_proxy_socket: None,
            resolve_unix_only_dirs: Vec::new(),
            deny_network: false,
        };
        let (_, args2) = wrap_command(Path::new("/usr/bin/bwrap"), &profile_fallback, Path::new("/bin/true"), &[]);
        assert!(
            args2.windows(3).any(|w| w == ["--dev-bind", &hw_s, &hw_s]),
            "fallback branch must --dev-bind safe hardware device {hw_s}: {args2:?}"
        );
        assert!(
            !args2.iter().any(|a| a == "/dev/null" || a == "/dev/mem"),
            "fallback branch must never --dev-bind /dev/null or /dev/mem: {args2:?}"
        );
        assert!(
            args2.windows(2).any(|w| w == ["--unsetenv", "DBUS_SESSION_BUS_ADDRESS"]),
            "profile without dbus_proxy_socket must --unsetenv DBUS_SESSION_BUS_ADDRESS: {args2:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bwrap_binds_only_valid_dbus_proxy_socket_and_never_raw_bus() {
        use std::os::unix::net::UnixListener;

        let base = PathBuf::from(format!("/tmp/pioneer-bwrap-dbus-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let proxy_sock = base.join("bus");
        let _listener = UnixListener::bind(&proxy_sock).unwrap();
        let symlink_sock = base.join("bus-link");
        std::os::unix::fs::symlink(&proxy_sock, &symlink_sock).unwrap();
        let regular_file = base.join("not-a-sock");
        std::fs::write(&regular_file, "x").unwrap();

        // 1. Valid proxy socket -> --bind <sock> <sock> + --setenv DBUS_SESSION_BUS_ADDRESS unix:path=<sock>
        let prof_ok = SandboxProfile {
            rules: vec![SandboxRule { path: PathBuf::from("/usr"), access: DiskAccess::READ_EXEC, is_temp_root: false, no_symlinks: false }],
            read_paths: Vec::new(),
            read_write_paths: Vec::new(),
            hidden_paths: Vec::new(),
            dbus_proxy_socket: Some(proxy_sock.clone()),
            resolve_unix_only_dirs: Vec::new(),
            deny_network: false,
        };
        let (_, args_ok) = wrap_command(Path::new("/usr/bin/bwrap"), &prof_ok, Path::new("/bin/true"), &[]);
        let sock_s = proxy_sock.display().to_string();
        let expected_addr = crate::sandbox::dbus_proxy::encode_dbus_unix_path_addr(&proxy_sock);
        assert!(
            args_ok.windows(3).any(|w| w == ["--bind", &sock_s, &sock_s]),
            "valid proxy socket must be --bind mounted: {args_ok:?}"
        );
        assert!(
            args_ok
                .windows(3)
                .any(|w| w == ["--setenv", "DBUS_SESSION_BUS_ADDRESS", &expected_addr]),
            "valid proxy socket must --setenv DBUS_SESSION_BUS_ADDRESS: {args_ok:?}"
        );
        assert!(
            !args_ok.windows(2).any(|w| w == ["--unsetenv", "DBUS_SESSION_BUS_ADDRESS"]),
            "valid proxy socket must not --unsetenv DBUS_SESSION_BUS_ADDRESS: {args_ok:?}"
        );
        if let Some(raw_bus) = crate::sandbox::landlock::discover_session_bus_socket() {
            let raw_s = raw_bus.display().to_string();
            assert!(
                !args_ok.iter().any(|a| a == &raw_s),
                "bwrap must NEVER bind raw session bus {raw_s}: {args_ok:?}"
            );
        }

        // 2. None / symlink / regular file -> --unsetenv DBUS_SESSION_BUS_ADDRESS and no --bind
        for bad in [None, Some(symlink_sock), Some(regular_file)] {
            let prof_bad = SandboxProfile {
                rules: vec![SandboxRule { path: PathBuf::from("/usr"), access: DiskAccess::READ_EXEC, is_temp_root: false, no_symlinks: false }],
                read_paths: Vec::new(),
                read_write_paths: Vec::new(),
                hidden_paths: Vec::new(),
                dbus_proxy_socket: bad.clone(),
                resolve_unix_only_dirs: Vec::new(),
                deny_network: false,
            };
            let (_, args_bad) =
                wrap_command(Path::new("/usr/bin/bwrap"), &prof_bad, Path::new("/bin/true"), &[]);
            assert!(
                args_bad.windows(2).any(|w| w == ["--unsetenv", "DBUS_SESSION_BUS_ADDRESS"]),
                "bad/missing proxy {bad:?} must --unsetenv DBUS_SESSION_BUS_ADDRESS: {args_bad:?}"
            );
            assert!(
                !args_bad.iter().any(|a| a == "--setenv"),
                "bad/missing proxy {bad:?} must never --setenv: {args_bad:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn bwrap_enforces_unshare_pid_tmpfs_run_and_unsetenv_secrets() {
        let prof = SandboxProfile {
            rules: vec![SandboxRule { path: PathBuf::from("/usr"), access: DiskAccess::READ_EXEC, is_temp_root: false, no_symlinks: false }],
            read_paths: Vec::new(),
            read_write_paths: Vec::new(),
            hidden_paths: Vec::new(),
            dbus_proxy_socket: None,
            resolve_unix_only_dirs: Vec::new(),
            deny_network: false,
        };
        let (_, args) = wrap_command(Path::new("/usr/bin/bwrap"), &prof, Path::new("/bin/true"), &[]);
        assert!(args.iter().any(|a| a == "--unshare-pid"), "missing --unshare-pid: {args:?}");
        assert!(args.windows(2).any(|w| w == ["--tmpfs", "/run"]), "missing --tmpfs /run: {args:?}");
        assert!(
            args.windows(2).any(|w| w == ["--unsetenv", "AWS_SECRET_ACCESS_KEY"]),
            "missing --unsetenv for secret keys: {args:?}"
        );
    }
}
