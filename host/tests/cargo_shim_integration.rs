#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("pioneer-{label}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn shim_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pioneer-cargo-shim"))
}

fn pid_alive(pid: i32) -> bool {
    // SAFETY: kill(pid, 0) only probes process existence without delivering a signal.
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        return true;
    }
    let err = std::io::Error::last_os_error().raw_os_error();
    err == Some(libc::EPERM)
}

fn wait_for_pid_file(path: &std::path::Path, timeout: Duration) -> i32 {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(txt) = std::fs::read_to_string(path) {
            if let Ok(pid) = txt.trim().parse::<i32>() {
                if pid > 1 {
                    return pid;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for stand-in compiler PID in {}", path.display());
}

fn run_group_kill_case(signal: i32, sig_name: &str) {
    let base = unique_temp_dir(&format!("shim-kill-{sig_name}"));
    let bin_dir = base.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let pid_file = base.join("compiler.pid");

    // Stand-in `cargo` that spawns a background child process (representing rustc/linker),
    // records its PID, and waits on it.
    let fake_cargo = bin_dir.join("cargo");
    std::fs::write(
        &fake_cargo,
        format!(
            "#!/bin/sh\nsleep 30 &\necho $! > \"{}\"\nwait\n",
            pid_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_cargo, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Minimal loopback slot server granting 2 jobs and observing connection close on kill.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let slot_closed = Arc::new(AtomicBool::new(false));
    let slot_closed_bg = Arc::clone(&slot_closed);
    let server_thread = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut req_buf = [0u8; 1024];
        let _ = stream.read(&mut req_buf);
        let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\n\r\n1c\r\n{\"granted\":true,\"jobs\":2}\n\r\n";
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
        let mut drain = [0u8; 64];
        loop {
            match stream.read(&mut drain) {
                Ok(0) => {
                    slot_closed_bg.store(true, Ordering::SeqCst);
                    break;
                }
                Ok(_) => continue,
                Err(_) => {
                    slot_closed_bg.store(true, Ordering::SeqCst);
                    break;
                }
            }
        }
    });

    let path_env = format!("{}:/usr/bin:/bin", bin_dir.display());
    let mut cmd = Command::new(shim_exe());
    cmd.arg("build")
        .env("PATH", path_env)
        .env("PIONEER_BUILD_SLOT_URL", format!("http://{addr}/build-slot/acquire"))
        .env("PIONEER_BUILD_SLOT_TOKEN", "test-slot-token")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Put the shim into its own process group so we can deliver a process-group signal cleanly.
    // SAFETY: setpgid(0, 0) is async-signal-safe and runs before exec in the child process.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child = cmd.spawn().expect("failed to spawn pioneer-cargo-shim");
    let pgid = child.id() as i32;
    let compiler_pid = wait_for_pid_file(&pid_file, Duration::from_secs(5));
    assert!(
        pid_alive(compiler_pid),
        "stand-in compiler child {compiler_pid} must be alive before group {sig_name}"
    );

    // Send group signal to the shim's process group (`-pgid`).
    // SAFETY: sending SIGKILL/SIGTERM to the test-created process group `-pgid`.
    let rc = unsafe { libc::kill(-pgid, signal) };
    assert_eq!(rc, 0, "group {sig_name} to -{pgid} failed");

    let _ = child.wait();

    // Verify no orphan compiler child survives the process-group signal.
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && pid_alive(compiler_pid) {
        std::thread::sleep(Duration::from_millis(25));
    }
    let alive = pid_alive(compiler_pid);
    if alive {
        // SAFETY: cleanup fallback if the assertion is about to fail.
        unsafe {
            libc::kill(compiler_pid, libc::SIGKILL);
        }
    }
    assert!(
        !alive,
        "orphan compiler child {compiler_pid} survived process-group {sig_name}"
    );

    let _ = server_thread.join();
    assert!(
        slot_closed.load(Ordering::SeqCst),
        "build-slot HTTP stream must close promptly on group {sig_name}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn cargo_shim_group_sigkill_and_sigterm_stop_child_compiler() {
    run_group_kill_case(libc::SIGKILL, "sigkill");
    run_group_kill_case(libc::SIGTERM, "sigterm");
}

#[test]
fn cargo_shim_interactive_pty_cargo_run_reads_stdin() {
    let base = unique_temp_dir("shim-pty-run");
    let bin_dir = base.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();

    // Stand-in `cargo` that reads one interactive line from its controlling terminal stdin.
    let fake_cargo = bin_dir.join("cargo");
    std::fs::write(
        &fake_cargo,
        "#!/bin/sh\nIFS= read -r line\nprintf 'PTY_REPLY:%s\\n' \"$line\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake_cargo, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut master: libc::c_int = -1;
    let mut slave: libc::c_int = -1;
    // SAFETY: openpty populates master and slave file descriptors on Linux.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "openpty failed: {}", std::io::Error::last_os_error());

    let path_env = format!("{}:/usr/bin:/bin", bin_dir.display());
    let mut cmd = Command::new(shim_exe());
    cmd.arg("run")
        .env("PATH", path_env)
        .env_remove("PIONEER_BUILD_SLOT_URL")
        .env_remove("PIONEER_BUILD_SLOT_TOKEN");
    // Attach the slave PTY as the controlling terminal of a new session so any backgrounded
    // process group attempting to read stdin would receive SIGTTIN and hang.
    // SAFETY: setsid, ioctl(TIOCSCTTY), dup2, and close are async-signal-safe in pre_exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::ioctl(slave, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            for fd in 0..=2 {
                if libc::dup2(slave, fd) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            if slave > 2 {
                libc::close(slave);
            }
            libc::close(master);
            Ok(())
        });
    }

    let mut child = cmd.spawn().expect("failed to spawn pioneer-cargo-shim on PTY");
    // SAFETY: close parent's copy of the slave fd so EOF propagates cleanly on child exit.
    unsafe {
        libc::close(slave);
    }

    // Write one interactive line into the PTY master.
    let input = b"hello-from-pty\n";
    // SAFETY: master is a valid open PTY file descriptor.
    let written = unsafe { libc::write(master, input.as_ptr().cast(), input.len()) };
    assert_eq!(written, input.len() as isize, "failed to write to PTY master");

    // Read output from the PTY master with a bounded poll loop so SIGTTIN hangs fail cleanly.
    let mut out = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut buf = [0u8; 256];
    let mut status = None;
    while Instant::now() < deadline {
        let mut pfd = libc::pollfd {
            fd: master,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: valid pollfd on master fd.
        let pr = unsafe { libc::poll(&mut pfd, 1, 50) };
        if pr > 0 && (pfd.revents & libc::POLLIN) != 0 {
            // SAFETY: master has readable bytes.
            let n = unsafe { libc::read(master, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                out.extend_from_slice(&buf[..n as usize]);
            }
        }
        if let Ok(Some(st)) = child.try_wait() {
            status = Some(st);
            // Drain any remaining buffered bytes after exit.
            loop {
                let mut pfd2 = libc::pollfd {
                    fd: master,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: valid pollfd on master fd.
                if unsafe { libc::poll(&mut pfd2, 1, 20) } > 0 && (pfd2.revents & libc::POLLIN) != 0 {
                    // SAFETY: master has readable bytes.
                    let n = unsafe { libc::read(master, buf.as_mut_ptr().cast(), buf.len()) };
                    if n > 0 {
                        out.extend_from_slice(&buf[..n as usize]);
                        continue;
                    }
                }
                break;
            }
            break;
        }
    }

    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    // SAFETY: close PTY master fd.
    unsafe {
        libc::close(master);
    }

    let text = String::from_utf8_lossy(&out);
    let st = status.unwrap_or_else(|| {
        panic!("pioneer-cargo-shim run hung on PTY stdin (possible SIGTTIN); output={text:?}")
    });
    assert!(st.success(), "pioneer-cargo-shim run exited with {st}; output={text:?}");
    assert!(
        text.contains("PTY_REPLY:hello-from-pty"),
        "expected interactive PTY echo in output, got: {text:?}"
    );

    let _ = std::fs::remove_dir_all(&base);
}
