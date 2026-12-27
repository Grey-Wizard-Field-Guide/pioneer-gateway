//! The person's own Codex and Claude Code: the adapters start the agent the person
//! installed, never their bundled copy. An agent with its ACP server built in (Antigravity) is started
//! from the person's own install directly. The adapter each release runs and the oldest agent it supports
//! come from each agent crate's own `agent.toml` (its entry's pin, step 3; the release's `agents.toml`, shipped beside
//! `bin/` for the install to read, is generated from them by `agents/generate.py`).
//!
//! Detection, matching the installer: the setting
//! `agents.<id>.executable` if set, else `$SHELL -lc 'command -v <program>'` (the person's login shell:
//! the Gateway Service runs under systemd, whose PATH may lack mise, npm's global folder or ~/.local/bin);
//! then `<path> --version`, the version being the first `\d+\.\d+\.\d+` in what it prints, compared
//! numerically with the minimum. Done once, at the Gateway Service's start. One step more where the path
//! found is mise's shim or wrapper: the program `mise which <program>` names (see [`past_mise`]).

use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use wire::Availability;

// The pin's shape and the person's own agent as an entry declares it live in `agent-slots` (the crate split).
pub use agent_slots::own::{Hand, OwnAgent, Pin, adapter_in};

/// What was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    Ready { path: PathBuf, version: String },
    NotInstalled,
    /// `has`: its version, or `None` when `--version` printed none.
    TooOld { path: PathBuf, has: Option<String> },
    /// Found at `path`, but its `--version` gave no version with exit 0 (only with `agent-version-unread-shown` on,
    /// `exit`, its exit code (`None`: none, stopped by a signal or no answer in time). It is offered as found
    /// and not held to the minimum, which is checked only against a version that was read.
    Unread { path: PathBuf, exit: Option<i32> },
}

impl Found {
    pub fn availability(&self, needs: &str) -> Availability {
        match self {
            Found::Ready { .. } => Availability::Ready,
            Found::NotInstalled => Availability::NotInstalled { needs: needs.into() },
            Found::TooOld { has, .. } => Availability::TooOld { has: has.clone().unwrap_or_default(), needs: needs.into() },
            Found::Unread { .. } => Availability::Ready,
        }
    }

    /// Where it was found, when it was.
    pub fn path(&self) -> Option<&Path> {
        match self {
            Found::Ready { path, .. } | Found::TooOld { path, .. } | Found::Unread { path, .. } => Some(path),
            Found::NotInstalled => None,
        }
    }
}

/// The first `\d+\.\d+\.\d+` in `text`.
pub fn version_in(text: &str) -> Option<String> {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() && (i == 0 || !b[i - 1].is_ascii_digit()) {
            let mut j = i;
            let mut parts = 0;
            loop {
                let start = j;
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
                if j == start {
                    break;
                }
                parts += 1;
                if parts == 3 {
                    return Some(text[i..j].to_owned());
                }
                if j < b.len() && b[j] == b'.' && j + 1 < b.len() && b[j + 1].is_ascii_digit() {
                    j += 1;
                } else {
                    break;
                }
            }
        }
        i += 1;
    }
    None
}

/// `a >= b`, part by part as numbers.
pub fn at_least(a: &str, b: &str) -> bool {
    let n = |v: &str| v.split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    n(a) >= n(b)
}

/// Run `cmd`, give it `secs`, and answer what it printed on stdout (and stderr), or `None`.
fn output_of(cmd: Command, secs: u64) -> Option<String> {
    answer_of(cmd, secs).map(|(out, _)| out)
}

/// [`output_of`] with its exit code (`None` when it gave none: stopped by a signal).
fn answer_of(mut cmd: Command, secs: u64) -> Option<(String, Option<i32>)> {
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().ok()?;
    let until = Instant::now() + Duration::from_secs(secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    let mut err = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut err);
    }
    Some((out + "\n" + &err, status.code()))
}

/// The person's login shell: `$SHELL`, else their account's shell, else /bin/sh.
fn login_shell() -> String {
    if let Some(s) = std::env::var("SHELL").ok().filter(|s| !s.is_empty()) {
        return s;
    }
    let user = std::env::var("USER").unwrap_or_default();
    std::fs::read_to_string("/etc/passwd")
        .ok()
        .and_then(|t| t.lines().find(|l| l.split(':').next() == Some(user.as_str())).and_then(|l| l.rsplit(':').next()).map(str::to_owned))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/sh".into())
}

/// `$SHELL -lc '<line>'`: the last line it printed that is an absolute path (a login shell's own start
/// may print other lines).
fn in_login_shell(line: &str) -> Option<PathBuf> {
    let mut cmd = Command::new(login_shell());
    cmd.args(["-lc", line]);
    crate::sandbox::strip_secret_env_std(&mut cmd);
    let out = output_of(cmd, 15)?;
    out.lines().map(str::trim).filter(|l| l.starts_with('/')).last().map(PathBuf::from)
}

/// A mise shim or wrapper script (a link to `mise`, or an account/env wrapper script that invokes `<program>`
/// via `PATH`) picks the program again each time it runs from the `PATH` it is run with. `npm exec` / `npx`
/// prepends its own `node_modules/.bin` to `PATH`, which holds the adapter's bundled older copy of the CLI —
/// causing wrappers (such as account wrapper scripts or `mise` shims) to launch the bundled copy
/// instead of the person's installed binary (e.g. `/usr/bin/codex`).
///
/// Resolution order:
/// 1. If `path` is a `mise` shim, unwrap via `mise which <program>` in the login shell.
/// 2. If `path` lives inside a `node_modules/.bin` directory (e.g. an npm adapter cache), skip it and find
///    the first non-`node_modules` executable from `which -a <program>` in the login shell.
/// 3. If `path` is a small shell wrapper script (`#!`) that delegates to `<program>` on `PATH`, prefer a
///    direct native executable if one exists on `PATH` (unless it sets custom account/auth env vars, in which
///    case `clean_path_for_adapter` + direct cached adapter launch still protects it from `node_modules/.bin`).
fn past_mise(program: &str, path: PathBuf) -> PathBuf {
    let mut cur = path;
    let is_mise = std::fs::canonicalize(&cur).ok().and_then(|r| r.file_name().map(|n| n == "mise")).unwrap_or(false);
    if is_mise {
        if let Some(real) = in_login_shell(&format!("mise which {program}")).filter(|p| is_executable(p)) {
            cur = real;
        }
    }
    if cur.to_string_lossy().contains("node_modules/.bin") {
        if let Some(real) = find_non_npm_in_login_shell(program) {
            cur = real;
        }
    }
    cur
}

/// Find the first executable for `program` in the login shell's `PATH` that is NOT inside `node_modules/.bin`
/// and is not a `mise` shim.
fn find_non_npm_in_login_shell(program: &str) -> Option<PathBuf> {
    let mut cmd = Command::new(login_shell());
    cmd.args(["-lc", &format!("which -a {program} 2>/dev/null || command -v {program}")]);
    crate::sandbox::strip_secret_env_std(&mut cmd);
    let out = output_of(cmd, 15)?;
    for line in out.lines().map(str::trim).filter(|l| l.starts_with('/')) {
        if line.contains("node_modules/.bin") {
            continue;
        }
        let p = PathBuf::from(line);
        let is_mise = std::fs::canonicalize(&p).ok().and_then(|r| r.file_name().map(|n| n == "mise")).unwrap_or(false);
        if !is_mise && is_executable(&p) {
            return Some(p);
        }
    }
    None
}

/// Clean `PATH` for launching an ACP adapter so any `node_modules/.bin` directories are moved out of the front
/// and the user's resolved real binary directory (e.g. `/usr/bin`) stays ahead of any adapter-bundled copy.
pub fn clean_path_for_adapter(path_env: &str, preferred_bin: Option<&Path>) -> String {
    let mut kept: Vec<PathBuf> = Vec::new();
    if let Some(dir) = preferred_bin.and_then(|p| p.parent()).filter(|d| d.is_absolute()) {
        kept.push(dir.to_path_buf());
    }
    for dir in std::env::split_paths(path_env) {
        if dir.to_string_lossy().contains("node_modules/.bin") {
            continue;
        }
        if !kept.contains(&dir) {
            kept.push(dir);
        }
    }
    std::env::join_paths(&kept).map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|_| path_env.to_owned())
}

/// If an exact pinned npm adapter (`@scope/pkg@x.y.z`) is already cached inside `<home>/.npm/_npx/<hash>/`,
/// return the direct executable inside `node_modules/.bin/` so Pioneer can launch it without `npm exec`
/// prepending `node_modules/.bin` to `PATH` (avoiding wrapper-script hijacks AND saving ~1s per startup).
pub fn resolve_cached_npm_adapter(adapter_spec: &str, home: &Path) -> Option<PathBuf> {
    let (pkg_name, expected_ver) = adapter_spec.rsplit_once('@')?;
    if pkg_name.is_empty() || expected_ver.is_empty() {
        return None;
    }
    let bin_name = pkg_name.rsplit('/').next()?;
    let npx_root = home.join(".npm/_npx");
    let entries = std::fs::read_dir(&npx_root).ok()?;
    for ent in entries.flatten() {
        let dir = ent.path();
        let pkg_json = dir.join("package.json");
        let Ok(raw) = std::fs::read_to_string(&pkg_json) else { continue };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else { continue };
        let matches_pkg = val
            .pointer("/_npx/packages")
            .and_then(|v| v.as_array())
            .is_some_and(|arr| arr.iter().any(|x| x.as_str() == Some(adapter_spec)));
        if !matches_pkg {
            continue;
        }
        // Double-check the installed package version matches the exact pinned version.
        let installed_pkg = dir.join("node_modules").join(pkg_name).join("package.json");
        let Ok(inst_raw) = std::fs::read_to_string(&installed_pkg) else { continue };
        let Ok(inst_val) = serde_json::from_str::<serde_json::Value>(&inst_raw) else { continue };
        if inst_val.get("version").and_then(|v| v.as_str()) != Some(expected_ver) {
            continue;
        }
        let bin = dir.join("node_modules/.bin").join(bin_name);
        if let Some(safe_bin) = verify_cached_adapter_bin(&dir, &bin) {
            return Some(safe_bin);
        }
    }
    None
}

/// Verify a cached npm adapter binary stays inside `<cache_dir>/node_modules/` after canonicalization,
/// is a regular executable file owned by the current effective UID, and is not group- or world-writable.
fn verify_cached_adapter_bin(cache_dir: &Path, bin: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let nm_canon = std::fs::canonicalize(cache_dir.join("node_modules")).ok()?;
    let bin_canon = std::fs::canonicalize(bin).ok()?;
    if !bin_canon.starts_with(&nm_canon) {
        return None;
    }
    let meta = std::fs::metadata(&bin_canon).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mode = meta.permissions().mode();
    if (mode & 0o111) == 0 || (mode & 0o022) != 0 {
        return None;
    }
    #[cfg(target_os = "linux")]
    if meta.uid() != unsafe { libc::geteuid() } {
        return None;
    }
    Some(bin_canon)
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Find the person's own agent: `setting` (the executable's path) if set, else the login shell's PATH;
/// then its version against `minimum`. A version is taken only from a `--version` that exits 0; one
/// that exits otherwise or says no version is [`Found:Unread`] (offered, minimum not checked).
pub fn find(program: &str, setting: Option<&str>, minimum: &str) -> Found {
    let path = match setting.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => match in_login_shell(&format!("command -v {program}")) {
            Some(p) => p,
            None => return Found::NotInstalled,
        },
    };
    let path = past_mise(program, path);
    if !is_executable(&path) {
        return Found::NotInstalled;
    }
    let mut cmd = Command::new(&path);
    cmd.arg("--version");
    crate::sandbox::strip_secret_env_std(&mut cmd);
    let answer = answer_of(cmd, 15);
    let exit = answer.as_ref().and_then(|(_, code)| *code);
    match answer.filter(|(_, code)| *code == Some(0)).and_then(|(o, _)| version_in(&o)) {
        Some(v) if at_least(&v, minimum) => Found::Ready { path, version: v },
        Some(v) => Found::TooOld { path, has: Some(v) },
        None => Found::Unread { path, exit },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each agent's pin, from its own crate's `agent.toml` (step 3): read through its entry, never a panic.
    #[test]
    fn pins_read() {
        let pin = |id: &str| crate::agent::by_id(id).unwrap().pin().unwrap();
        assert!(pin("codex").adapter.as_deref().unwrap().starts_with("@agentclientprotocol/codex-acp@"));
        assert!(pin("claude").adapter.as_deref().unwrap().starts_with("@agentclientprotocol/claude-agent-acp@"));
        assert!(pin("antigravity").adapter.is_none(), "Antigravity's ACP server is built in");
        // The installer's keys for the install (name, program, install, update, licence) are left to it.
        assert_eq!(pin("antigravity").minimum, "1.5.17");
        let extra: std::collections::HashMap<String, Pin> = toml::from_str("[x]\nname = \"X\"\nprogram = \"x\"\nminimum = \"1.0.0\"\ninstall = \"i\"\nupdate = \"u\"\nlicence = \"l\"\n").unwrap();
        assert_eq!(extra["x"].minimum, "1.0.0");
        for id in ["codex", "claude", "antigravity"] {
            assert!(version_in(&pin(id).minimum).is_some(), "{id}");
        }
        // Antigravity graduated out of its dev flag in CP2; no built-in agent is currently behind a flag,
        // while the per-entry `flag` and `changes` mechanism (B13) stays live for future flagged agents.
        let flag = |id: &str| crate::agent::by_id(id).unwrap().flag();
        assert_eq!((flag("antigravity"), flag("codex"), flag("claude"), flag("harness/builder")), (None, None, None, None));
        let own = crate::agent::entry_flags();
        for d in crate::agent::AGENTS {
            for f in d.flag().into_iter().chain(d.change_flags()) {
                assert!(own.contains(&f) && !wire::devflags::known(f), "[{}] flag {f}: its entry's, not the shared list's", d.id);
                assert!(wire::devflags::known_with(f, &own) && crate::agent::dev_flags([f]).on(f), "[{}] flag {f} is turned on", d.id);
            }
        }
        // Remaining active non-Prod shared flags + entry-local change flags after (CP1 + CP2).
        const ACTIVE_SHARED: &[&str] = &[
            "mail-signed-by-its-mailbox",
            "mic-opened-too-late",
            "unavailable-pane-shows-agent-initial",
            "uniform-memory-capture",
            "settings-folders-layout",
            "memory-structured-roles",
            "perm-save-restart-auto-continue",
            "file-browser-favorites",
            "settings-agents-protocol-badge",
            "perm-auto-deny-secret-roots",
            "gateway-restart-recovery",
            "agent-filter-dropdown",
            "dictation-fast-start",
            "global-approval-tray",
            "topbar-two-strip",
            "appearance-color-palettes",
            "roll-agent-preview",
            "memory-backup-ui",
            "project-first-workspaces",
        ];
        const CHANGES_SINCE: &[&str] = &["attach-while-steering", "agent-opencode"];
        for f in CHANGES_SINCE {
            assert!(!wire::devflags::known(f) && wire::devflags::known_with(f, &own) && crate::agent::dev_flags([*f]).on(f), "{f}");
        }
        assert_eq!(own, ["attach-while-steering", "agent-opencode"]);
        let graduated_names: Vec<&str> = wire::devflags::KNOWN
            .iter()
            .filter(|s| s.tier == wire::devflags::FlagTier::Graduated)
            .map(|s| s.name)
            .collect();
        assert_eq!(graduated_names.len(), ACTIVE_SHARED.len(), "{graduated_names:?}");
        assert!(ACTIVE_SHARED.iter().all(|f| wire::devflags::known(f)), "{ACTIVE_SHARED:?}");
        // Prototype flags never overlap with graduated defaults or agent manifest flags.
        for s in wire::devflags::KNOWN.iter().filter(|s| s.tier == wire::devflags::FlagTier::Prototype) {
            assert!(!wire::devflags::DEFAULT_ON.contains(&s.name), "prototype {} must not be in DEFAULT_ON", s.name);
            assert!(!own.contains(&s.name), "prototype {} must not duplicate agent manifest flags", s.name);
        }
        // Our harness pins nothing: it has no `own` slot, so it is never asked.
        assert!(crate::agent::by_id("harness/builder").unwrap().pin().is_err());
    }

    #[test]
    fn version_is_the_first_triple() {
        assert_eq!(version_in("codex-cli 0.167.0").as_deref(), Some("0.167.0"));
        assert_eq!(version_in("2.1.319 (Claude Code)").as_deref(), Some("2.1.319"));
        assert_eq!(version_in("v1.2 then 3.4.5.6").as_deref(), Some("3.4.5"));
        assert_eq!(version_in("10.20 only"), None);
        assert_eq!(version_in(""), None);
    }

    #[test]
    fn compared_as_numbers() {
        assert!(at_least("0.167.0", "0.166.0"));
        assert!(at_least("0.166.0", "0.166.0"));
        assert!(!at_least("0.99.9", "0.166.0"));
        assert!(at_least("2.1.1000", "2.1.318"));
        assert!(!at_least("2.1.99", "2.1.318"));
    }

    #[test]
    fn found_by_setting_and_by_version() {
        let d = std::env::temp_dir().join(format!("own-agent-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mk = |name: &str, says: &str| {
            use std::os::unix::fs::PermissionsExt;
            let p = d.join(name);
            std::fs::write(&p, format!("#!/bin/sh\necho '{says}'\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        let new = mk("new", "codex-cli 0.167.0");
        let old = mk("old", "codex-cli 0.150.0");
        let none = mk("none", "no version here");
        assert_eq!(find("codex", Some(new.to_str().unwrap()), "0.166.0"), Found::Ready { path: new.clone(), version: "0.167.0".into() });
        assert_eq!(find("codex", Some(old.to_str().unwrap()), "0.166.0"), Found::TooOld { path: old.clone(), has: Some("0.150.0".into()) });
        assert_eq!(find("codex", Some(none.to_str().unwrap()), "0.166.0"), Found::Unread { path: none.clone(), exit: Some(0) });
        assert_eq!(find("codex", Some(d.join("missing").to_str().unwrap()), "0.166.0"), Found::NotInstalled);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A version only from a `--version` that exits 0; one that exits otherwise
    /// with version-like text (mise's own, seen on this machine) or says none is found unread, offered and not held to
    /// the minimum; a too-old version read with exit 0 is still too old.
    #[test]
    fn unread_versions_are_offered_not_too_old() {
        let d = std::env::temp_dir().join(format!("own-agent-unread-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mk = |name: &str, says: &str, exit: i32| {
            use std::os::unix::fs::PermissionsExt;
            let p = d.join(name);
            std::fs::write(&p, format!("#!/bin/sh\necho '{says}'\nexit {exit}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        let ok = mk("ok", "codex-cli 0.167.0", 0);
        let mise = mk("mise", "mise ERROR shim fallback recursion detected for codex ... Version: 2026.12.2", 1);
        let old = mk("old", "codex-cli 0.150.0", 0);
        let none = mk("none", "no version here", 0);
        let s = |p: &PathBuf| p.to_str().unwrap().to_owned();
        assert_eq!(find("codex", Some(&s(&ok)), "0.166.0"), Found::Ready { path: ok.clone(), version: "0.167.0".into() });
        assert_eq!(find("codex", Some(&s(&old)), "0.166.0"), Found::TooOld { path: old.clone(), has: Some("0.150.0".into()) });
        let unread = find("codex", Some(&s(&mise)), "0.166.0");
        assert_eq!(unread, Found::Unread { path: mise.clone(), exit: Some(1) });
        assert_eq!(unread.availability("0.166.0"), Availability::Ready, "offered, the minimum not checked");
        assert_eq!(unread.path(), Some(mise.as_path()));
        let low = mk("low", "something 0.1.0 failed", 1);
        assert_eq!(find("codex", Some(&s(&low)), "0.166.0"), Found::Unread { path: low.clone(), exit: Some(1) });
        assert_eq!(find("codex", Some(&s(&none)), "0.166.0"), Found::Unread { path: none.clone(), exit: Some(0) });
        assert_eq!(find("codex", Some(&s(&d.join("missing"))), "0.166.0"), Found::NotInstalled);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cached_npm_adapter_verification_blocks_symlink_escape_and_group_or_world_writable_bins() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("own-cached-adapter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let cache = base.join("cache");
        let nm_bin = cache.join("node_modules/.bin");
        let nm_pkg = cache.join("node_modules/@scope/pkg");
        let outside = base.join("outside-evil");
        std::fs::create_dir_all(&nm_bin).unwrap();
        std::fs::create_dir_all(&nm_pkg).unwrap();
        std::fs::write(&outside, "#!/bin/sh\necho pwn\n").unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o755)).unwrap();

        // 1. Valid 0o755 binary inside node_modules passes.
        let good = nm_pkg.join("cli.js");
        std::fs::write(&good, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o755)).unwrap();
        let good_link = nm_bin.join("good");
        std::os::unix::fs::symlink(&good, &good_link).unwrap();
        assert!(verify_cached_adapter_bin(&cache, &good_link).is_some());

        // 2. Group-writable (0o775) or world-writable (0o777) binary is rejected.
        std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert!(verify_cached_adapter_bin(&cache, &good_link).is_none());
        std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(verify_cached_adapter_bin(&cache, &good_link).is_none());

        // 3. Symlink escaping node_modules/ is rejected.
        let escape_link = nm_bin.join("escape");
        std::os::unix::fs::symlink(&outside, &escape_link).unwrap();
        assert!(verify_cached_adapter_bin(&cache, &escape_link).is_none());

        let _ = std::fs::remove_dir_all(&base);
    }
}
