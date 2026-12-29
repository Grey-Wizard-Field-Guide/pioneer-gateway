//! Lightweight read-only `PATH` shim (`shims/cargo`) for Pioneer's cooperative Rust build queue.
//!
//! Uses only `std` (plus `libc` on Unix for `FD_CLOEXEC`, signal forwarding, and Linux
//! `PR_SET_PDEATHSIG`) so the compiled binary stays tiny and starts in sub-millisecond time.

use std::env;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const BUILD_SLOT_TOKEN_ENV: &str = "PIONEER_BUILD_SLOT_TOKEN";
const BUILD_SLOT_URL_ENV: &str = "PIONEER_BUILD_SLOT_URL";
const BUILD_SLOT_HELD_ENV: &str = "PIONEER_BUILD_SLOT_HELD";
const DEFAULT_CARGO_BUILD_JOBS_ENV: &str = "PIONEER_DEFAULT_CARGO_BUILD_JOBS";
const CARGO_SHIM_SKIP_ENV: &str = "PIONEER_CARGO_SHIM_SKIP";

const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_WAIT: Duration = Duration::from_secs(120);
const RESTART_RETRY_WINDOW: Duration = Duration::from_secs(10);

static CHILD_PID: AtomicI32 = AtomicI32::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
enum CargoAction {
    /// Fast read-only / metadata query: `exec` real `cargo` immediately without taking a slot.
    Bypass,
    /// Compiling / linking / unknown subcommand: acquire a Gateway build slot first.
    Acquire {
        subcommand: String,
        release_on_running: bool,
        has_explicit_jobs: bool,
    },
}

/// Global Cargo flags that take a separate value argument when not passed as `--flag=val`.
const VALUE_GLOBAL_FLAGS: &[&str] = &[
    "--color",
    "--config",
    "-C",
    "-Z",
    "--manifest-path",
    "--target-dir",
    "--explain",
];

/// Fast read-only / non-compiling Cargo subcommands that bypass the build queue.
const BYPASS_SUBCOMMANDS: &[&str] = &[
    "help",
    "version",
    "metadata",
    "pkgid",
    "locate-project",
    "read-manifest",
    "verify-project",
    "tree",
    "fmt",
    "search",
    "fetch",
    "update",
    "vendor",
    "login",
    "logout",
    "owner",
    "yank",
    "clean",
    "new",
    "init",
    "add",
    "remove",
    "generate-lockfile",
    "uninstall",
    "config",
    "report",
];

/// Parse Cargo CLI arguments (skipping leading `+<toolchain>` and global Cargo flags) to classify
/// read-only bypass vs. slot-taking subcommands, defaulting unknown subcommands to taking a slot.
fn classify_cargo_args(args: &[String]) -> CargoAction {
    let mut i = 0usize;
    let mut subcmd: Option<&str> = None;

    // 1. Optional rustup toolchain override `+<toolchain>`.
    if let Some(first) = args.first() {
        if first.starts_with('+') && first.len() > 1 {
            i = 1;
        }
    }

    // 2. Skip leading global Cargo flags before the subcommand.
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            break;
        }
        if matches!(a, "-V" | "--version" | "-h" | "--help" | "--list") {
            return CargoAction::Bypass;
        }
        if a.starts_with('-') {
            if VALUE_GLOBAL_FLAGS.contains(&a) {
                i += 2;
                continue;
            }
            if let Some(eq) = a.find('=') {
                if VALUE_GLOBAL_FLAGS.contains(&&a[..eq]) {
                    i += 1;
                    continue;
                }
            }
            // `-Cdir` or `-Zflag` attached form or boolean global flags (`-v`, `-q`, `--locked`, ...).
            i += 1;
            continue;
        }
        subcmd = Some(a);
        i += 1;
        break;
    }

    let Some(sub) = subcmd else {
        return CargoAction::Bypass;
    };

    if BYPASS_SUBCOMMANDS.contains(&sub) {
        return CargoAction::Bypass;
    }

    // Check if `--help`/`-h` is passed right after the subcommand (e.g. `cargo build --help`),
    // or if `-j`/`--jobs` is explicitly provided anywhere before `--`.
    let mut has_explicit_jobs = false;
    let mut j = i;
    while j < args.len() {
        let a = args[j].as_str();
        if a == "--" {
            break;
        }
        if a == "--help" || a == "-h" {
            return CargoAction::Bypass;
        }
        if a == "-j"
            || a == "--jobs"
            || a.starts_with("--jobs=")
            || (a.starts_with("-j") && a.len() > 2 && a[2..].bytes().all(|b| b.is_ascii_digit()))
        {
            has_explicit_jobs = true;
        }
        j += 1;
    }

    // Only `cargo run` / `r` releases its build slot early once Cargo prints `Running `<bin>``.
    // `cargo bench` compiles and runs multiple targets sequentially, so it holds its slot cleanly.
    let release_on_running = matches!(sub, "run" | "r");
    let clean_sub: String = sub
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(32)
        .collect();
    let subcommand = if clean_sub.is_empty() {
        "build".to_owned()
    } else {
        clean_sub
    };

    CargoAction::Acquire {
        subcommand,
        release_on_running,
        has_explicit_jobs,
    }
}

#[cfg(unix)]
fn file_identity(p: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(p).ok()?;
    if !m.is_file() {
        return None;
    }
    Some((m.dev(), m.ino()))
}

#[cfg(not(unix))]
fn file_identity(_p: &Path) -> Option<(u64, u64)> {
    None
}

/// Build the updated `PIONEER_CARGO_SHIM_SKIP` list by appending this shim's canonical directory
/// (if not already present) so two different Gateway shims on `PATH` never invoke each other in a loop.
fn next_skip_env(existing: Option<&std::ffi::OsStr>, self_exe: Option<&Path>) -> Option<std::ffi::OsString> {
    let mut dirs: Vec<PathBuf> = existing
        .map(|s| env::split_paths(s).collect())
        .unwrap_or_default();
    if let Some(exe) = self_exe {
        let canon_dir = std::fs::canonicalize(exe)
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .or_else(|| exe.parent().map(Path::to_path_buf));
        if let Some(d) = canon_dir {
            if !dirs.iter().any(|x| x == &d) {
                dirs.push(d);
            }
        }
    }
    if dirs.is_empty() {
        None
    } else {
        env::join_paths(dirs).ok()
    }
}

/// Locate the real `cargo` binary on `PATH`, skipping any entry resolving to the same `(dev, ino)`
/// as this shim binary OR living in any directory listed in `PIONEER_CARGO_SHIM_SKIP` so two
/// distinct shims from nested Gateways on `PATH` can never invoke each other in an infinite loop.
fn find_real_cargo(
    path_env: Option<&std::ffi::OsStr>,
    self_exe: Option<&Path>,
    skip_env: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let self_id = self_exe.and_then(file_identity);
    let self_canon = self_exe.and_then(|p| std::fs::canonicalize(p).ok());
    let skip_dirs: Vec<PathBuf> = skip_env
        .map(|s| {
            env::split_paths(s)
                .map(|d| std::fs::canonicalize(&d).unwrap_or(d))
                .collect()
        })
        .unwrap_or_default();
    let paths = path_env?;
    for dir in env::split_paths(paths) {
        let dir_canon = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if skip_dirs.iter().any(|s| s == &dir_canon) {
            continue;
        }
        let candidate = dir.join("cargo");
        if !candidate.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(m) = std::fs::metadata(&candidate) {
                if m.permissions().mode() & 0o111 == 0 {
                    continue;
                }
            }
        }
        if let (Some(sid), Some(cid)) = (self_id, file_identity(&candidate)) {
            if sid == cid {
                continue;
            }
        }
        if let Ok(cc) = std::fs::canonicalize(&candidate) {
            if self_canon.as_ref().is_some_and(|sc| *sc == cc) {
                continue;
            }
            if let Some(cp) = cc.parent() {
                if skip_dirs.iter().any(|s| s == cp) {
                    continue;
                }
            }
        }
        return Some(candidate);
    }
    None
}

fn parse_loopback_url(url: &str) -> Option<(SocketAddr, String)> {
    let rest = url.strip_prefix("http://")?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/build-slot/acquire"),
    };
    let (host, port_s) = host_port.rsplit_once(':')?;
    if host != "127.0.0.1" {
        return None;
    }
    let port: u16 = port_s.parse().ok()?;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    Some((addr, path.to_owned()))
}

#[cfg(unix)]
fn set_cloexec(stream: &TcpStream) {
    use std::os::unix::io::AsRawFd;
    let fd = stream.as_raw_fd();
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }
}

#[cfg(not(unix))]
fn set_cloexec(_stream: &TcpStream) {}

fn connect_acquire(
    addr: SocketAddr,
    path: &str,
    token: &str,
    subcommand: &str,
    reclaim: bool,
) -> Option<BufReader<TcpStream>> {
    let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).ok()?;
    set_cloexec(&stream);
    let _ = stream.set_nodelay(true);
    let body = format!(
        "{{\"token\":\"{}\",\"subcommand\":\"{}\",\"reclaim\":{}}}",
        token,
        subcommand,
        if reclaim { "true" } else { "false" }
    );
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        addr.port(),
        body.len(),
        body
    );
    stream.write_all(req.as_bytes()).ok()?;
    stream.flush().ok()?;

    let mut reader = BufReader::new(stream);
    // Read HTTP status line + headers.
    let mut status = String::new();
    let _ = reader.get_ref().set_read_timeout(Some(Duration::from_secs(5)));
    if reader.read_line(&mut status).ok()? == 0 {
        return None;
    }
    if !status.contains(" 200 ") {
        return None;
    }
    let mut hdr = String::new();
    loop {
        hdr.clear();
        let n = reader.read_line(&mut hdr).ok()?;
        if n == 0 || hdr == "\r\n" || hdr == "\n" {
            break;
        }
    }
    Some(reader)
}

fn parse_usize_field(line: &str, key: &str) -> Option<usize> {
    let needle = format!("\"{key}\":");
    let idx = line.find(&needle)?;
    let rest = &line[idx + needle.len()..];
    let digits: String = rest.chars().skip_while(|c| c.is_ascii_whitespace()).take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn jitter_ms(seed: u64, min_ms: u64, max_ms: u64) -> u64 {
    let mixed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407) ^ (std::process::id() as u64);
    min_ms + (mixed % (max_ms - min_ms + 1))
}

/// Acquire a slot from Gateway, handling calm stderr wait notices, 120 s max-wait ceiling,
/// and jittered retry on Gateway restart. Returns `(Option<TcpStream>, Option<usize>)`.
fn acquire_slot(
    addr: SocketAddr,
    path: &str,
    token: &str,
    subcommand: &str,
) -> (Option<TcpStream>, Option<usize>) {
    let start = Instant::now();
    let mut printed_wait = false;
    let mut ever_queued = false;
    let mut restart_start: Option<Instant> = None;
    let mut attempt = 0u64;

    loop {
        if start.elapsed() >= MAX_WAIT {
            if printed_wait {
                eprintln!("[pioneer] Build slot wait limit reached (120s); starting with 1 job.");
            }
            return (None, Some(1));
        }

        let Some(mut reader) = connect_acquire(addr, path, token, subcommand, false) else {
            if !ever_queued {
                // Gateway unreachable on initial connect: fail open immediately with spawn fallback.
                return (None, None);
            }
            // Gateway restarted while we were queued: jittered backoff over 10 s to avoid thundering herd.
            let rs = *restart_start.get_or_insert_with(Instant::now);
            if rs.elapsed() >= RESTART_RETRY_WINDOW {
                return (None, Some(1));
            }
            attempt += 1;
            let delay = jitter_ms(attempt ^ start.elapsed().as_nanos() as u64, 500, 2000);
            std::thread::sleep(Duration::from_millis(delay));
            continue;
        };
        restart_start = None;

        // Read NDJSON lines (preserving partial text across read timeouts so split lines never drop).
        let _ = reader.get_ref().set_read_timeout(Some(Duration::from_secs(2)));
        let mut line = String::new();
        loop {
            if start.elapsed() >= MAX_WAIT {
                if printed_wait {
                    eprintln!("[pioneer] Build slot wait limit reached (120s); starting with 1 job.");
                }
                return (None, Some(1));
            }
            match reader.read_line(&mut line) {
                Ok(0) => {
                    // Stream EOF (Gateway restarted while queued) -> retry with jitter!
                    ever_queued = true;
                    attempt += 1;
                    let delay = jitter_ms(attempt ^ start.elapsed().as_nanos() as u64, 500, 3500);
                    std::thread::sleep(Duration::from_millis(delay));
                    break;
                }
                Ok(_) => {
                    if !line.ends_with('\n') {
                        continue;
                    }
                    let trimmed = line.trim();
                    let is_json = trimmed.starts_with('{');
                    let granted = is_json && trimmed.contains("\"granted\":true");
                    let queued = is_json && trimmed.contains("\"queued\":true");
                    let jobs_val = if granted { parse_usize_field(trimmed, "jobs") } else { None };
                    let pos_val = if queued { parse_usize_field(trimmed, "position") } else { None };
                    line.clear();
                    if granted {
                        let jobs = jobs_val.unwrap_or(2).clamp(1, 16);
                        let stream = reader.into_inner();
                        let _ = stream.set_read_timeout(None);
                        return (Some(stream), Some(jobs));
                    }
                    if queued {
                        if !printed_wait {
                            let pos = pos_val.unwrap_or(1);
                            eprintln!("[pioneer] Waiting for build slot (position #{pos})...");
                            printed_wait = true;
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {
                    // Keep any partial bytes already buffered in `line` across read timeouts.
                    continue;
                }
                Err(_) => {
                    ever_queued = true;
                    break;
                }
            }
        }
    }
}

#[cfg(unix)]
extern "C" fn forward_signal(sig: libc::c_int) {
    let pid = CHILD_PID.load(Ordering::SeqCst);
    if pid > 1 {
        unsafe {
            // Keep child in the caller's process group so group-wide kills reach `cargo` AND
            // all compiler children directly; forward direct signals to `cargo` cleanly.
            let _ = libc::kill(pid, sig);
        }
    }
}

#[cfg(unix)]
fn install_signal_forwarders() {
    unsafe {
        libc::signal(libc::SIGTERM, forward_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, forward_signal as *const () as libc::sighandler_t);
    }
}

#[cfg(not(unix))]
fn install_signal_forwarders() {}

/// Determine whether a Cargo stderr line marks `cargo run` launching the compiled binary
/// (ignoring verbose compile lines such as ``Running `rustc ...` ``, ``Running `CARGO=...` ``,
/// ``Running `rustdoc ...` ``, or build scripts).
fn is_cargo_run_launch_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    let Some(rest) = trimmed.strip_prefix("Running `") else {
        return false;
    };
    let first_tok = rest.split_whitespace().next().unwrap_or("");
    if matches!(first_tok, "rustc" | "rustdoc")
        || first_tok.ends_with("/rustc")
        || first_tok.ends_with("/rustdoc")
        || first_tok.contains('=')
        || first_tok.contains("build-script-")
    {
        return false;
    }
    true
}

fn sccache_uds_reachable(uds: &std::ffi::OsStr) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::net::UnixStream::connect(uds).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = uds;
        false
    }
}

/// Probe `SCCACHE_SERVER_UDS` connectability before invoking `cargo` (non-blocking fallback)
/// and scope `TMPDIR = PIONEER_SCCACHE_TMPDIR` strictly to `cargo` while the daemon is live,
/// keeping the agent session's own `TMPDIR` untouched for all other tools.
fn maybe_strip_unreachable_sccache(cmd: &mut Command) {
    let Some(uds) = env::var_os("SCCACHE_SERVER_UDS").filter(|v| !v.is_empty()) else {
        return;
    };
    if sccache_uds_reachable(&uds) {
        if let Some(scc_tmp) = env::var_os("PIONEER_SCCACHE_TMPDIR").filter(|v| !v.is_empty()) {
            cmd.env("TMPDIR", scc_tmp);
        }
    } else {
        cmd.env_remove("RUSTC_WRAPPER");
        cmd.env_remove("CARGO_BUILD_RUSTC_WRAPPER");
        cmd.env_remove("SCCACHE_SERVER_UDS");
        cmd.env_remove("PIONEER_SCCACHE_TMPDIR");
    }
}

fn exec_direct(real_cargo: &Path, args: &[String], next_skip: Option<&std::ffi::OsStr>) -> ExitCode {
    let mut cmd = Command::new(real_cargo);
    cmd.args(args);
    maybe_strip_unreachable_sccache(&mut cmd);
    if let Some(skip) = next_skip {
        cmd.env(CARGO_SHIM_SKIP_ENV, skip);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        eprintln!("pioneer-cargo-shim: failed to exec {}: {err}", real_cargo.display());
        ExitCode::from(127)
    }
    #[cfg(not(unix))]
    {
        match cmd.status() {
            Ok(s) => ExitCode::from(s.code().unwrap_or(1) as u8),
            Err(e) => {
                eprintln!("pioneer-cargo-shim: failed to run {}: {e}", real_cargo.display());
                ExitCode::from(127)
            }
        }
    }
}

fn spawn_and_wait(
    real_cargo: &Path,
    args: &[String],
    next_skip: Option<&std::ffi::OsStr>,
    jobs: Option<usize>,
    has_explicit_jobs: bool,
    release_on_running: bool,
    lease_stream: Option<TcpStream>,
    reclaim_info: Option<(SocketAddr, String, String, String)>,
) -> ExitCode {
    install_signal_forwarders();

    let mut cmd = Command::new(real_cargo);
    cmd.args(args);
    maybe_strip_unreachable_sccache(&mut cmd);
    cmd.env(BUILD_SLOT_HELD_ENV, "1");
    if let Some(skip) = next_skip {
        cmd.env(CARGO_SHIM_SKIP_ENV, skip);
    }

    // Apply live granted jobs (or fallback) ONLY when neither `-j` nor user `CARGO_BUILD_JOBS` is set.
    if !has_explicit_jobs && env::var_os("CARGO_BUILD_JOBS").is_none() {
        let chosen = jobs.or_else(|| {
            env::var(DEFAULT_CARGO_BUILD_JOBS_ENV)
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok())
                .filter(|&n| n >= 1)
                .map(|n| n.clamp(1, 16))
        });
        if let Some(j) = chosen {
            cmd.env("CARGO_BUILD_JOBS", j.to_string());
        }
    }

    if release_on_running {
        cmd.stderr(Stdio::piped());
        #[cfg(unix)]
        {
            if env::var_os("CARGO_TERM_COLOR").is_none()
                && unsafe { libc::isatty(libc::STDERR_FILENO) } == 1
            {
                cmd.env("CARGO_TERM_COLOR", "always");
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                // Keep `cargo` in the caller's process group (so process-group kills reach
                // `cargo` and every `rustc`/linker child directly, and terminal stdin never
                // receives SIGTTIN) while delivering `SIGTERM` on shim death so `cargo` tears
                // down its children cleanly.
                let _ = libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("pioneer-cargo-shim: failed to spawn {}: {e}", real_cargo.display());
            return ExitCode::from(127);
        }
    };
    CHILD_PID.store(child.id() as i32, Ordering::SeqCst);

    let done = Arc::new(AtomicBool::new(false));
    let release_now = Arc::new(AtomicBool::new(false));

    // Background lease keeper: holds the TCP stream until `done` or `release_now`; if Gateway
    // restarts mid-build (EOF), reconnects with `reclaim: true` without ever touching the running build!
    let keeper_done = Arc::clone(&done);
    let keeper_release = Arc::clone(&release_now);
    let keeper = std::thread::spawn(move || {
        let mut active_stream = lease_stream;
        let mut buf = [0u8; 64];
        while !keeper_done.load(Ordering::Relaxed) && !keeper_release.load(Ordering::Relaxed) {
            if let Some(ref mut s) = active_stream {
                let _ = s.set_read_timeout(Some(Duration::from_millis(250)));
                match s.read(&mut buf) {
                    Ok(0) => {
                        // Gateway closed stream (restarted) -> attempt bounded reclaim!
                        active_stream = None;
                        if let Some((addr, ref path, ref tok, ref sub)) = reclaim_info {
                            let start_r = Instant::now();
                            let mut attempt = 0u64;
                            while !keeper_done.load(Ordering::Relaxed)
                                && !keeper_release.load(Ordering::Relaxed)
                                && start_r.elapsed() < RESTART_RETRY_WINDOW
                            {
                                attempt += 1;
                                std::thread::sleep(Duration::from_millis(jitter_ms(attempt, 300, 1200)));
                                if let Some(mut r) = connect_acquire(addr, path, tok, sub, true) {
                                    let _ = r.get_ref().set_read_timeout(Some(Duration::from_secs(2)));
                                    let mut line = String::new();
                                    while r.read_line(&mut line).unwrap_or(0) > 0 {
                                        if line.contains("\"granted\":true") {
                                            active_stream = Some(r.into_inner());
                                            break;
                                        }
                                        line.clear();
                                    }
                                    if active_stream.is_some() {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {}
                    Err(_) => {
                        active_stream = None;
                    }
                }
            } else {
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        drop(active_stream);
    });

    // For `cargo run`: pass stderr through byte-for-byte unchanged, release the build slot as soon
    // as Cargo prints `Running `<bin>`` (ignoring verbose `rustc`/build-script lines), and then
    // immediately switch to raw chunk-by-chunk forwarding so prompts and progress bars stream live.
    if release_on_running {
        if let Some(child_err) = child.stderr.take() {
            let rel = Arc::clone(&release_now);
            let mut reader = BufReader::new(child_err);
            let mut line_bytes = Vec::new();
            let mut stderr = std::io::stderr();
            while !rel.load(Ordering::Relaxed) {
                line_bytes.clear();
                match reader.read_until(b'\n', &mut line_bytes) {
                    Ok(0) => break,
                    Ok(_) => {
                        let _ = stderr.write_all(&line_bytes);
                        let _ = stderr.flush();
                        let s = String::from_utf8_lossy(&line_bytes);
                        if is_cargo_run_launch_line(&s) {
                            rel.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            // Stream remaining bytes (including any buffered bytes in `BufReader`) raw without
            // waiting for newlines so interactive prompts & progress bars display immediately.
            let mut raw_buf = [0u8; 4096];
            loop {
                match reader.read(&mut raw_buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let _ = stderr.write_all(&raw_buf[..n]);
                        let _ = stderr.flush();
                    }
                }
            }
        }
    }

    let status = child.wait();
    CHILD_PID.store(0, Ordering::SeqCst);
    done.store(true, Ordering::Relaxed);
    let _ = keeper.join();

    match status {
        Ok(s) => {
            if let Some(code) = s.code() {
                ExitCode::from(code as u8)
            } else {
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    let sig = s.signal().unwrap_or(1);
                    ExitCode::from((128 + sig) as u8)
                }
                #[cfg(not(unix))]
                {
                    ExitCode::from(1)
                }
            }
        }
        Err(_) => ExitCode::from(1),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let self_exe = env::current_exe().ok();
    let cur_skip = env::var_os(CARGO_SHIM_SKIP_ENV);
    let next_skip = next_skip_env(cur_skip.as_deref(), self_exe.as_deref());
    let Some(real_cargo) = find_real_cargo(
        env::var_os("PATH").as_deref(),
        self_exe.as_deref(),
        cur_skip.as_deref(),
    ) else {
        eprintln!("cargo: command not found");
        return ExitCode::from(127);
    };

    // Already inside a held slot (nested cargo from `cargo test` / `dx` / `zigbuild`): zero deadlock.
    if env::var(BUILD_SLOT_HELD_ENV).ok().as_deref() == Some("1") {
        return exec_direct(&real_cargo, &args, next_skip.as_deref());
    }

    let action = classify_cargo_args(&args);
    let CargoAction::Acquire {
        subcommand,
        release_on_running,
        has_explicit_jobs,
    } = action
    else {
        return exec_direct(&real_cargo, &args, next_skip.as_deref());
    };

    let url = env::var(BUILD_SLOT_URL_ENV).ok();
    let token = env::var(BUILD_SLOT_TOKEN_ENV).ok();
    let (Some(url), Some(token)) = (url, token) else {
        return exec_direct(&real_cargo, &args, next_skip.as_deref());
    };
    let Some((addr, path)) = parse_loopback_url(&url) else {
        return exec_direct(&real_cargo, &args, next_skip.as_deref());
    };

    let (lease_stream, jobs) = acquire_slot(addr, &path, &token, &subcommand);
    let reclaim_info = lease_stream
        .as_ref()
        .map(|_| (addr, path, token, subcommand));
    spawn_and_wait(
        &real_cargo,
        &args,
        next_skip.as_deref(),
        jobs,
        has_explicit_jobs,
        release_on_running,
        lease_stream,
        reclaim_info,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sv(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn leading_flags_and_subcommand_classification_cover_all_cases() {
        assert_eq!(classify_cargo_args(&sv(&["--version"])), CargoAction::Bypass);
        assert_eq!(classify_cargo_args(&sv(&["-q", "--version"])), CargoAction::Bypass);
        assert_eq!(classify_cargo_args(&sv(&["+nightly", "metadata", "--no-deps"])), CargoAction::Bypass);
        assert_eq!(classify_cargo_args(&sv(&["build", "--help"])), CargoAction::Bypass);
        assert_eq!(classify_cargo_args(&sv(&["tree", "-i", "serde"])), CargoAction::Bypass);
        assert_eq!(classify_cargo_args(&sv(&["clean"])), CargoAction::Bypass);
        assert_eq!(classify_cargo_args(&sv(&["add", "serde"])), CargoAction::Bypass);
        assert_eq!(classify_cargo_args(&sv(&["generate-lockfile"])), CargoAction::Bypass);
        assert_eq!(classify_cargo_args(&sv(&["config", "get"])), CargoAction::Bypass);

        assert!(!is_cargo_run_launch_line("   Running `rustc --crate-name foo src/main.rs`"));
        assert!(!is_cargo_run_launch_line("   Running `CARGO=/usr/bin/cargo rustc src/lib.rs`"));
        assert!(!is_cargo_run_launch_line("   Running `/tmp/target/debug/build/foo-123/build-script-build`"));
        assert!(is_cargo_run_launch_line("   Running `target/debug/my-app --flag`"));
        assert!(is_cargo_run_launch_line("   Running `/tmp/proj/target/debug/my-app`"));

        assert_eq!(
            classify_cargo_args(&sv(&["+nightly", "test", "-p", "host"])),
            CargoAction::Acquire {
                subcommand: "test".into(),
                release_on_running: false,
                has_explicit_jobs: false,
            }
        );
        assert_eq!(
            classify_cargo_args(&sv(&["--manifest-path", "x/Cargo.toml", "build", "-j4"])),
            CargoAction::Acquire {
                subcommand: "build".into(),
                release_on_running: false,
                has_explicit_jobs: true,
            }
        );
        assert_eq!(
            classify_cargo_args(&sv(&["-C", "/tmp/proj", "run", "--", "--help"])),
            CargoAction::Acquire {
                subcommand: "run".into(),
                release_on_running: true,
                has_explicit_jobs: false,
            }
        );
        // Unknown third-party `cargo-*` subcommand MUST default to taking a build slot!
        assert_eq!(
            classify_cargo_args(&sv(&["+1.95.0", "-v", "foo-custom"])),
            CargoAction::Acquire {
                subcommand: "foo-custom".into(),
                release_on_running: false,
                has_explicit_jobs: false,
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn find_real_cargo_skips_duplicate_self_inodes_without_looping() {
        use std::os::unix::fs::PermissionsExt;
        let base = env::temp_dir().join(format!("pioneer-shim-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let shim_a = base.join("shims_a");
        let shim_b = base.join("shims_b");
        let real_dir = base.join("real_bin");
        for d in [&shim_a, &shim_b, &real_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        let shim_bin = shim_a.join("cargo");
        std::fs::write(&shim_bin, "#!/bin/sh\necho SHIM\n").unwrap();
        std::fs::set_permissions(&shim_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Duplicate symlink pointing to the same inode on PATH!
        std::os::unix::fs::symlink(&shim_bin, shim_b.join("cargo")).unwrap();
        let real_bin = real_dir.join("cargo");
        std::fs::write(&real_bin, "#!/bin/sh\necho REAL\n").unwrap();
        std::fs::set_permissions(&real_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let path_val = env::join_paths([&shim_a, &shim_b, &real_dir]).unwrap();
        let found = find_real_cargo(Some(path_val.as_os_str()), Some(&shim_bin), None);
        assert_eq!(found, Some(real_bin.clone()));

        // When only self shims are on PATH -> returns None (clean not-found, never loops).
        let only_self = env::join_paths([&shim_a, &shim_b]).unwrap();
        assert_eq!(find_real_cargo(Some(only_self.as_os_str()), Some(&shim_bin), None), None);

        // Two distinct shim binaries on PATH (nested Gateways): shim B passes
        // `PIONEER_CARGO_SHIM_SKIP=<shim_b_dir>`, so shim A skips BOTH itself and shim B and
        // lands directly on `real_bin` instead of bouncing back to shim B!
        let shim_c = base.join("shims_c");
        std::fs::create_dir_all(&shim_c).unwrap();
        let other_shim_bin = shim_c.join("cargo");
        std::fs::write(&other_shim_bin, "#!/bin/sh\necho OTHER_SHIM\n").unwrap();
        std::fs::set_permissions(&other_shim_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let nested_path = env::join_paths([&shim_c, &shim_a, &real_dir]).unwrap();
        // Step 1: shim_c runs first, skips itself, finds shim_a, and computes next_skip containing shim_c.
        let step1 = find_real_cargo(Some(nested_path.as_os_str()), Some(&other_shim_bin), None);
        assert_eq!(step1, Some(shim_bin.clone()));
        let skip_after_c = next_skip_env(None, Some(&other_shim_bin)).unwrap();
        // Step 2: shim_a runs with PIONEER_CARGO_SHIM_SKIP=<shim_c>, skips both shim_c and shim_a, reaches real_bin!
        let step2 = find_real_cargo(
            Some(nested_path.as_os_str()),
            Some(&shim_bin),
            Some(skip_after_c.as_os_str()),
        );
        assert_eq!(step2, Some(real_bin));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn sccache_uds_reachability_probe_distinguishes_live_and_dead_sockets() {
        use std::os::unix::net::UnixListener;
        let base = env::temp_dir().join(format!("pioneer-shim-uds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let sock = base.join("s.sock");

        // Non-existent socket -> unreachable (triggers B5 wrapper stripping).
        assert!(!sccache_uds_reachable(sock.as_os_str()));

        // Live listening socket -> reachable (preserves sccache wrapper).
        let listener = UnixListener::bind(&sock).unwrap();
        assert!(sccache_uds_reachable(sock.as_os_str()));

        // Listener dropped & stale socket file left behind -> unreachable (zero wedge!).
        drop(listener);
        assert!(!sccache_uds_reachable(sock.as_os_str()));

        let _ = std::fs::remove_dir_all(&base);
    }
}
