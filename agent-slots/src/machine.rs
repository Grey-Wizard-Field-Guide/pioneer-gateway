//! A conversation found on the machine, and the small readers the agents' entries share with the Gateway (moved from
//! the Gateway's `machine.rs`, which keeps Recent's index and re-exports these).

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::Command,
    time::SystemTime,
};

use agent_types::AgentKind;

/// One conversation found on the machine.
#[derive(Clone, Debug)]
pub struct Found {
    pub id: String,
    pub kind: AgentKind,
    pub source: &'static str,
    pub title: String,
    pub cwd: PathBuf,
    /// Seconds since the epoch.
    pub updated: i64,
    pub resumable: bool,
    pub note: Option<String>,
    pub open_elsewhere: bool,
    /// Where it is running, when it is: "Claude Code", "Zed", "Codex", "the terminal".
    pub elsewhere: Option<String>,
    /// The file it was read from (a talk record, a Claude transcript).
    pub path: Option<PathBuf>,
    /// A terminal run (non-interactive, launched from a terminal), and the marker that says so:
    /// "codex exec", "claude -p", "claude Python SDK", "harness --turns".
    pub terminal: Option<&'static str>,
    /// The agent folder it was found in (behind `agent-folders`): a chat made of it records it. `None` with the
    /// flag off.
    pub ran_in: Option<agent_types::RanIn>,
}

pub fn stamp(p: &Path) -> Option<(u64, i64)> {
    let m = std::fs::metadata(p).ok()?;
    let t = m.modified().ok()?.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs() as i64;
    Some((m.len(), t))
}

/// A title of one line, at most 90 characters.
pub fn one_line(s: &str) -> String {
    let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() > 90 { format!("{}…", t.chars().take(89).collect::<String>()) } else { t }
}

/// Rows from `sqlite3 -json` on a copy of a database.
pub fn query(db: &Path, sql: &str) -> Vec<serde_json::Map<String, serde_json::Value>> {
    let Ok(out) = Command::new("sqlite3").arg("-json").arg("-readonly").arg(db).arg(sql).output() else { return vec![] };
    serde_json::from_slice::<Vec<serde_json::Map<String, serde_json::Value>>>(&out.stdout).unwrap_or_default()
}

/// Copy a database (and its write-ahead log) into `dir`, leaving the original untouched.
pub fn copy_db(src: &Path, dir: &Path, name: &str) -> Option<PathBuf> {
    std::fs::create_dir_all(dir).ok()?;
    let dst = dir.join(name);
    std::fs::copy(src, &dst).ok()?;
    let wal = PathBuf::from(format!("{}-wal", src.display()));
    let dst_wal = PathBuf::from(format!("{}-wal", dst.display()));
    let _ = std::fs::remove_file(&dst_wal);
    let _ = std::fs::remove_file(format!("{}-shm", dst.display()));
    if wal.exists() {
        std::fs::copy(&wal, &dst_wal).ok()?;
    }
    Some(dst)
}

pub fn cmdline(pid: u32) -> String {
    std::fs::read(format!("/proc/{pid}/cmdline")).map(|b| String::from_utf8_lossy(&b).replace('\0', " ")).unwrap_or_default()
}

/// Whether a process was started by another agent-chat host (this manager on another port).
fn under_other_host(pid: u32) -> bool {
    let mut cur = pid;
    for _ in 0..12 {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{cur}/stat")) else { return false };
        let Some(pp) = stat.rsplit_once(')').and_then(|(_, r)| r.split_whitespace().nth(1)).and_then(|x| x.parse::<u32>().ok()) else { return false };
        if pp <= 1 {
            return false;
        }
        if cmdline(pp).contains("agent-chat-host") {
            return true;
        }
        cur = pp;
    }
    false
}

/// The app a process belongs to, by its command line (or the chat host that started it): `apps` are the agent's own
/// reader's words, each a part of a command line and the app it names, the first that matches (AH-H16, step 6: each
/// agent names its own apps), after the apps that run agents the read-only sources declare (`procs.apps`; B9: never
/// named here).
pub fn app_label(pid: u32, cmd: &str, apps: &[(&str, &str)], procs: &crate::Procs) -> String {
    if under_other_host(pid) {
        "another chat host".into()
    } else {
        app_of(cmd, &procs.apps, apps).into()
    }
}

/// The app a process belongs to, by its command line: the sources' apps that run agents first, then the agent's own.
fn app_of<'a>(cmd: &str, runners: &[(&str, &'a str)], apps: &[(&str, &'a str)]) -> &'a str {
    runners.iter().chain(apps).find(|(part, _)| cmd.contains(part)).map(|(_, app)| *app).unwrap_or("another app")
}

/// This host and everything it started (its agents), which never count as "elsewhere".
pub fn own_pids() -> HashSet<u32> {
    let me = std::process::id();
    let mut parent: HashMap<u32, u32> = HashMap::new();
    if let Ok(procs) = std::fs::read_dir("/proc") {
        for p in procs.flatten() {
            let Ok(pid) = p.file_name().to_string_lossy().parse::<u32>() else { continue };
            if let Ok(stat) = std::fs::read_to_string(p.path().join("stat")) {
                // `pid (comm) state ppid …`; comm may hold spaces, so read after the last ')'.
                if let Some(ppid) = stat.rsplit_once(')').and_then(|(_, r)| r.split_whitespace().nth(1)).and_then(|x| x.parse().ok()) {
                    parent.insert(pid, ppid);
                }
            }
        }
    }
    parent
        .keys()
        .copied()
        .filter(|&pid| {
            let mut cur = pid;
            for _ in 0..64 {
                if cur == me {
                    return true;
                }
                match parent.get(&cur) {
                    Some(&pp) if pp > 1 => cur = pp,
                    _ => return false,
                }
            }
            false
        })
        .chain(std::iter::once(me))
        .collect()
}

pub fn parse_secs(s: &str) -> i64 {
    // `2026-09-12T17:44:51.53…+00:00` or `…Z`, UTC.
    let n = |a: usize, b: usize| s.get(a..b).and_then(|x| x.parse::<i64>().ok());
    let (Some(y), Some(m), Some(d), Some(hh), Some(mm), Some(ss)) = (n(0, 4), n(5, 7), n(8, 10), n(11, 13), n(14, 16), n(17, 19)) else { return 0 };
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe - 719_468) * 86_400 + hh * 3600 + mm * 60 + ss
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The app holding a chat, by the agent's own words (AH-H16, step 6), as the Gateway's guess said it: the apps the
    /// read-only sources declare first (Zed's, B9), then the agent's own list in its order, else "another app".
    #[test]
    fn the_app_is_named_by_the_agents_own_words() {
        let apps = [("codex", "Codex"), ("claude", "Claude Code")];
        let runners = [("/zed/", "Zed")];
        assert_eq!(app_of("/opt/zed/bin/claude-agent-acp", &runners, &apps), "Zed");
        assert_eq!(app_of("/opt/zed/bin/claude-agent-acp", &[], &apps), "Claude Code");
        assert_eq!(app_of("node codex-acp", &runners, &apps), "Codex");
        assert_eq!(app_of("/usr/bin/claude --resume", &runners, &apps), "Claude Code");
        assert_eq!(app_of("vim", &runners, &apps), "another app");
        assert_eq!(app_of("node codex-acp", &runners, &[]), "another app");
    }
}
