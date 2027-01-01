//! The agent host: a small native program on the owner's machine.
//!
//! **What it serves** (one local address, `127.0.0.1:<port>`):
//! - `GET /` and every other path: the built chat page (static files from `page_dir`).
//! - `GET /ws`: the one WebSocket. Its messages are [`wire::HostToPage`] and [`wire::PageToHost`]:
//!   ACP carried unchanged, plus `host/registry`, `host/sessions` and `host/start_session`.
//!
//! **What it starts:** each session's agent, as a program of its own, in the session's folder,
//! spoken to in ACP over its stdin/stdout ([`agents::AgentConnection`], group 1 step 3). The agents
//! it can start are the [`registry::AgentRegistry`].

pub mod about;
pub mod acp_core;
pub mod bootstrap;
pub mod build_queue;
pub mod capabilities;
pub mod agent;
pub mod agent_rules;
pub mod agents;
pub mod attach;
pub mod compat;
pub mod confirm;
pub mod discover;
pub mod features;
pub mod files;
pub mod folders;
pub mod fork;
pub mod publish;
pub mod rewind;
pub mod title;
pub mod frame;
pub mod git;
pub mod governance;
pub mod sccache_pool;
pub mod heat;
pub mod links;
pub mod guard;
pub mod guidance;
pub mod registry;
pub mod review;
pub mod sandbox;
pub mod speech;
pub mod transcript;
pub mod tree;
pub mod toolimages;
pub mod vis;
pub mod webmedia;
pub mod branches;
pub mod workspace;
pub mod memory;
pub mod memory_backup;
pub mod memory_capture;
pub mod memory_mcp;
pub mod sweep;
pub mod dtview;
pub mod machine;
pub mod mail;
pub mod mirror;
pub mod net_guard;
pub mod perms;
pub mod policy;
pub mod risk;
pub mod safeshare;
pub mod server;
pub mod services;
pub mod settings;
pub mod standing;

pub use registry::{AgentRegistry, AgentSpec};
pub use server::{HostConfig, HostState, router, serve};

/// A folder as the page sees it: its path, its name, and its git branch if it has one.
pub fn folder(path: &std::path::Path) -> wire::Folder {
    let branch = crate::git::hardened_git(path)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
    let display = home_relative(path);
    wire::Folder {
        path: path.display().to_string(),
        display,
        name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        branch,
    }
}

/// Now, in ms since the epoch (the time stamped on each recorded event).
pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Now, as RFC 3339 UTC (`2026-10-10T14:03:09Z`).
pub fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    rfc3339(secs)
}

/// Seconds since the epoch as RFC 3339 UTC.
pub fn rfc3339(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Milliseconds since the epoch as canonical RFC 3339 UTC.
pub fn rfc3339_ms(ms: u64) -> String {
    rfc3339((ms / 1_000) as i64)
}

/// The path as `~/…` when it is under the home folder, either directly or through a link in the
/// home folder (for example, `~/Projects` linked to `/data/home/user/Projects`).
pub fn home_relative(path: &std::path::Path) -> String {
    let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
        return path.display().to_string();
    };
    let mut roots = vec![(home.clone(), "~".to_owned())];
    if let Ok(entries) = std::fs::read_dir(&home) {
        for e in entries.flatten() {
            if e.file_type().is_ok_and(|t| t.is_symlink()) {
                if let Ok(target) = e.path().canonicalize() {
                    roots.push((target, format!("~/{}", e.file_name().to_string_lossy())));
                }
            }
        }
    }
    // The longest matching root wins.
    roots.sort_by_key(|(r, _)| std::cmp::Reverse(r.as_os_str().len()));
    for (root, shown) in roots {
        if let Ok(rel) = path.strip_prefix(&root) {
            return if rel.as_os_str().is_empty() { shown } else { format!("{shown}/{}", rel.display()) };
        }
    }
    path.display().to_string()
}
