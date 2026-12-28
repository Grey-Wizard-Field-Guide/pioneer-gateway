//! The host's own facts for Settings: which environment it is, the release it runs and the
//! one before it, what each environment runs now, dictation and memory capture. Read from disk at
//! start from `PIONEER_CHAT_DATA`, the running release's parent directory, or the state directory.

use std::path::{Path, PathBuf};

use wire::{DictationInfo, HostAbout, MemoryInfo, ReleaseInfo};

/// Derive the releases/environments data directory dynamically from `PIONEER_CHAT_DATA`,
/// from `exe` (`<data>/releases/<tag>/bin/agent-chat-host`), or from `state_dir` (`<data>/<env>/state`).
pub fn data_dir_from(exe: Option<&Path>, state_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("PIONEER_CHAT_DATA").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(d));
    }
    if let Some(x) = exe.and_then(|p| std::fs::canonicalize(p).ok()) {
        if let Some(rel) = x.parent().and_then(|p| p.parent()) {
            if let Some(releases) = rel.parent().filter(|p| p.file_name().and_then(|n| n.to_str()) == Some("releases")) {
                if let Some(data) = releases.parent() {
                    return Some(data.to_path_buf());
                }
            }
        }
    }
    if let Some(st) = state_dir.and_then(|p| std::fs::canonicalize(p).ok()) {
        if st.file_name().and_then(|n| n.to_str()) == Some("state") {
            if let Some(env_dir) = st.parent().filter(|p| matches!(p.file_name().and_then(|n| n.to_str()), Some("prod" | "test"))) {
                if let Some(data) = env_dir.parent() {
                    return Some(data.to_path_buf());
                }
            }
        }
    }
    None
}

/// Where releases and environments live when `PIONEER_CHAT_DATA` or the current executable provides one.
pub fn data_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    data_dir_from(exe.as_deref(), None)
}

/// `r20261014-130523-ff0435c164` → `2026-10-14T13:05:23` (local time, as the tag was made).
pub fn made_of(tag: &str) -> Option<String> {
    let t = tag.strip_prefix('r')?;
    let (d, rest) = t.split_once('-')?;
    let time = rest.split('-').next()?;
    if d.len() != 8 || time.len() != 6 || !d.chars().chain(time.chars()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(format!("{}-{}-{}T{}:{}:{}", &d[..4], &d[4..6], &d[6..], &time[..2], &time[2..4], &time[4..]))
}

/// A release folder, read.
pub fn release_at(dir: &Path) -> Option<ReleaseInfo> {
    // A release archive's folder (`gateway/`) is named by its `RELEASE.toml`'s version; ours by its tag.
    let version = std::fs::read_to_string(dir.join("RELEASE.toml"))
        .ok()
        .and_then(|t| t.parse::<toml::Table>().ok())
        .and_then(|t| t.get("version").and_then(|v| v.as_str()).map(str::to_owned));
    let tag = match version {
        Some(v) => v,
        None => dir.file_name()?.to_string_lossy().into_owned(),
    };
    let commit = std::fs::read_to_string(dir.join("COMMIT")).ok().map(|c| c.trim().to_owned()).filter(|c| !c.is_empty());
    Some(ReleaseInfo { made: made_of(&tag), tag, commit })
}

/// The release a link (`<env>/current`, `<env>/previous`) points at.
fn release_of_link(link: &Path) -> Option<ReleaseInfo> {
    let target = std::fs::canonicalize(link).ok()?;
    release_at(&target)
}

/// The instance's own name for itself, as its files say (`PIONEER_CHAT_INSTANCE`: the env files of
/// production and test, deploy/scratch-host, run.sh): never inferred from where its data is. None: a
/// release install, which is just the Editor (no environments named anywhere).
pub const INSTANCE_ENV: &str = "PIONEER_CHAT_INSTANCE";

pub fn instance() -> Option<String> {
    std::env::var(INSTANCE_ENV).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// An environment's folder under the data folder (`prod`, `test`), for the ones promote keeps links for.
fn env_folder(env: &str) -> Option<&'static str> {
    match env {
        "production" => Some("prod"),
        "test" => Some("test"),
        _ => None,
    }
}

/// What each environment runs now, read from the data folder's links; only for a named instance.
fn envs_of(env: &str, data: Option<&Path>) -> Vec<(String, ReleaseInfo)> {
    let Some(d) = data.and_then(|d| std::fs::canonicalize(d).ok()).filter(|_| !env.is_empty()) else { return vec![] };
    [("production", "prod"), ("test", "test")]
        .into_iter()
        .filter_map(|(label, n)| release_of_link(&d.join(n).join("current")).map(|r| (label.to_owned(), r)))
        .collect()
}

/// The release this environment ran before (production and test only).
fn previous_of(env: &str, data: Option<&Path>) -> Option<ReleaseInfo> {
    let d = data.and_then(|d| std::fs::canonicalize(d).ok())?;
    release_of_link(&d.join(env_folder(env)?).join("previous"))
}

/// What each environment runs now, and the release this one ran before: read again each time (a
/// promote moves the links while a host runs).
pub fn refresh(a: &mut HostAbout) {
    let data = data_dir();
    a.envs = envs_of(&a.env, data.as_deref());
    if env_folder(&a.env).is_some() {
        a.previous = previous_of(&a.env, data.as_deref());
    }
}

/// The host's facts. `instance` is the instance's own name for itself ([`instance`]; none: a release
/// install); `state_dir` the host's own data (canonical); `root` its app folder (a release, or the
/// working tree); `exe` the running binary; `dev` the development flag.
#[allow(clippy::too_many_arguments)]
pub fn detect(instance: Option<&str>, state_dir: &Path, root: &Path, exe: Option<&Path>, port: u16, memory: bool, mem: &crate::memory::Memory, dictation: DictationInfo, dev: bool) -> HostAbout {
    let store = mem.store.as_deref();
    let env = instance.unwrap_or_default();
    let data = data_dir_from(exe, Some(state_dir));
    // The release: the folder the binary runs from (`releases/<tag>/bin/agent-chat-host`), else the working tree.
    let release = exe
        .and_then(|x| std::fs::canonicalize(x).ok())
        .and_then(|x| x.parent()?.parent().map(Path::to_path_buf))
        .filter(|r| r.join("COMMIT").is_file())
        .and_then(|r| release_at(&r))
        .or_else(|| {
            let commit = crate::git::hardened_git(root)
                .args(["rev-parse", "HEAD"])
                .env("GIT_OPTIONAL_LOCKS", "0")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
            Some(ReleaseInfo { tag: "working tree".into(), commit, made: None })
        });
    HostAbout {
        env: env.into(),
        dev,
        previous: previous_of(env, data.as_deref()),
        envs: envs_of(env, data.as_deref()),
        port,
        release,
        state_dir: crate::home_relative(state_dir),
        dictation,
        gateway: Default::default(),
        governance: Default::default(),
        memory: MemoryInfo {
            launch_on: memory,
            store: match store {
                Some(_) => format!("{}, {}", crate::memory::store_name(store), crate::memory::address_source(mem.from_bootstrap)),
                None => format!("none: {}", mem.why_not().unwrap_or_default()),
            },
            address: store.map(str::to_owned),
            why_not: mem.why_not(),
            routes: crate::agent::AGENTS
                .iter()
                .map(|d| wire::MemoryRouteLine { agent: d.id.into(), name: d.look.name.into(), route: d.memory.route().into(), label: d.memory.label().unwrap_or_default().into() })
                .collect(),
            caught_up: None,
            pending: vec![],
            sweep: None,
            every_agent: None,
            public_id_name: None,
            service_health: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_is_read_from_its_folder_and_the_environments_from_their_links() {
        assert_eq!(made_of("r20261014-130523-ff0435c164").as_deref(), Some("2026-10-14T13:05:23"));
        assert_eq!(made_of("working tree"), None);
        let data = std::env::temp_dir().join(format!("pioneer-about-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let rel = |t: &str| {
            let d = data.join("releases").join(t);
            std::fs::create_dir_all(d.join("bin")).unwrap();
            std::fs::write(d.join("COMMIT"), format!("{t}-sha\n")).unwrap();
            std::fs::write(d.join("bin/agent-chat-host"), "").unwrap();
            d
        };
        let (a, b, c) = (rel("r20261013-210130-9b906fd444"), rel("r20261014-012751-5c1b2e7659"), rel("r20261014-130523-ff0435c164"));
        for (env, cur, prev) in [("prod", &a, None), ("test", &c, Some(&b))] {
            std::fs::create_dir_all(data.join(env).join("state")).unwrap();
            std::os::unix::fs::symlink(cur, data.join(env).join("current")).unwrap();
            if let Some(p) = prev {
                std::os::unix::fs::symlink(p, data.join(env).join("previous")).unwrap();
            }
        }
        // SAFETY: the test sets the variable before anything reads it; no other test reads it.
        unsafe { std::env::set_var("PIONEER_CHAT_DATA", &data) };
        let state = std::fs::canonicalize(data.join("test/state")).unwrap();
        let x = detect(Some("test"), &state, &c, Some(&c.join("bin/agent-chat-host")), 8702, true, &crate::memory::Memory { store: Some("http://127.0.0.1:8701".into()), ..Default::default() }, DictationInfo::default(), true);
        assert_eq!(x.env, "test");
        assert_eq!(x.release.as_ref().map(|r| r.tag.as_str()), Some("r20261014-130523-ff0435c164"));
        assert_eq!(x.release.as_ref().and_then(|r| r.commit.as_deref()), Some("r20261014-130523-ff0435c164-sha"));
        assert_eq!(x.previous.as_ref().map(|r| r.tag.as_str()), Some("r20261014-012751-5c1b2e7659"));
        let envs: Vec<(&str, &str)> = x.envs.iter().map(|(e, r)| (e.as_str(), r.tag.as_str())).collect();
        assert_eq!(envs, vec![("production", "r20261013-210130-9b906fd444"), ("test", "r20261014-130523-ff0435c164")]);
        assert!(x.memory.launch_on);
        assert!(x.memory.store.contains("127.0.0.1:8701") && x.memory.routes.len() == crate::agent::AGENTS.len());
        std::fs::create_dir_all(data.join("scratch/state-1")).unwrap();
        let s = detect(Some("scratch"), &std::fs::canonicalize(data.join("scratch/state-1")).unwrap(), &c, Some(&c.join("bin/agent-chat-host")), 8709, false, &crate::memory::Memory::default(), DictationInfo::default(), true);
        assert_eq!((s.env.as_str(), s.previous.is_none(), s.envs.len()), ("scratch", true, 2));
        // A release install names no instance: no environment, whatever its data folder's place, even
        // test's own state folder (never inferred from paths).
        let r = detect(None, &state, &c, Some(&c.join("bin/agent-chat-host")), 8700, true, &crate::memory::Memory::default(), DictationInfo::default(), false);
        assert_eq!((r.env.as_str(), r.previous.is_none(), r.envs.is_empty(), r.dev), ("", true, true, false));
        let _ = std::fs::remove_dir_all(&data);
    }
}
