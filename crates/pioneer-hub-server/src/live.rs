//! Read-only live machine probes for Pioneer Hub (`GET /api/live`).
//!
//! Strictly read-only: never creates or modifies files on the host.
//! Every probe degrades gracefully when paths do not exist (e.g., in CI or sandbox tests).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use pioneer_hub_contract::{FlagState, LiveState, MailboxSummary, ServiceReleaseInfo, Timestamp};

/// Paths inspected by read-only live probes.
#[derive(Debug, Clone)]
pub struct LiveProbeConfig {
    /// Root of Pioneer Chat releases & per-env state (default: `~/.local/share/pioneer-chat`).
    pub pioneer_chat_dir: PathBuf,
    /// Optional root of Pioneer Memory releases (default: `~/.local/share/pioneer-memory`).
    pub pioneer_memory_dir: PathBuf,
    /// Pioneer user config file holding `[dev_flags]` (default: `~/.pioneer/config`).
    pub pioneer_config_path: PathBuf,
    /// Optional editor instance `.env` directory holding `prod.env` / `test.env` (unset by default).
    pub editor_instances_dir: PathBuf,
    /// Optional messaging root containing `to-*/` mailboxes (unset by default).
    pub messaging_dir: PathBuf,
}

impl Default for LiveProbeConfig {
    fn default() -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        Self {
            pioneer_chat_dir: home
                .as_ref()
                .map(|h| h.join(".local/share/pioneer-chat"))
                .unwrap_or_default(),
            pioneer_memory_dir: home
                .as_ref()
                .map(|h| h.join(".local/share/pioneer-memory"))
                .unwrap_or_default(),
            pioneer_config_path: home
                .as_ref()
                .map(|h| h.join(".pioneer/config"))
                .unwrap_or_default(),
            editor_instances_dir: PathBuf::new(),
            messaging_dir: PathBuf::new(),
        }
    }
}

/// Probe live prod/test releases, feature flags, and open Pioneer Messaging mail counts.
pub fn probe_live(config: &LiveProbeConfig, probed_at: Timestamp) -> LiveState {
    let mut services = Vec::new();
    for env in ["prod", "test"] {
        if let Some(info) = probe_service_release(&config.pioneer_chat_dir, "editor", env) {
            services.push(info);
        }
        if let Some(info) = probe_service_release(&config.pioneer_memory_dir, "memory", env) {
            services.push(info);
        }
    }

    let flags = probe_feature_flags(config);
    let mail = probe_open_mail(&config.messaging_dir);
    let total_open_mail = mail.iter().map(|m| m.open_count).sum();

    LiveState {
        services,
        flags,
        mail,
        total_open_mail,
        probed_at: Some(probed_at),
    }
}

/// Inspect `<root>/<env>/current` symlink/directory to extract release tag, commit, and health.
fn probe_service_release(root: &Path, service: &str, env: &str) -> Option<ServiceReleaseInfo> {
    if root.as_os_str().is_empty() {
        return None;
    }
    let current = root.join(env).join("current");
    if !current.exists() {
        return None;
    }

    let resolved = fs::canonicalize(&current).unwrap_or(current);
    let release = resolved
        .file_name()
        .and_then(|n| n.to_str())
        .map(ToOwned::to_owned);
    let commit = read_release_commit(&resolved);
    let has_sums = resolved.join("SHA256SUMS").is_file();
    let has_commit = commit.is_some();
    let healthy = has_sums && has_commit;

    Some(ServiceReleaseInfo {
        service: service.to_owned(),
        env: env.to_owned(),
        release,
        commit,
        healthy,
    })
}

fn read_release_commit(release_dir: &Path) -> Option<String> {
    let commit_file = release_dir.join("COMMIT");
    if let Ok(text) = fs::read_to_string(&commit_file)
        && let Some(first) = text.split_whitespace().next()
        && !first.is_empty()
    {
        return Some(first.to_owned());
    }

    let release_toml = release_dir.join("RELEASE.toml");
    if let Ok(text) = fs::read_to_string(&release_toml) {
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("commit") {
                let rest = rest.trim_start();
                if let Some(val) = rest.strip_prefix('=') {
                    let cleaned = val.trim().trim_matches('"').trim_matches('\'');
                    if !cleaned.is_empty() {
                        return Some(cleaned.to_owned());
                    }
                }
            }
        }
    }

    None
}

/// Merge feature flags from read-only Pioneer settings, instance `.env` files, and `~/.pioneer/config`.
fn probe_feature_flags(config: &LiveProbeConfig) -> Vec<FlagState> {
    let mut prod_map: BTreeMap<String, (bool, String)> = BTreeMap::new();
    let mut test_map: BTreeMap<String, (bool, String)> = BTreeMap::new();

    // 1. ~/.pioneer/config ([dev_flags], [dev_flags.prod], [dev_flags.test])
    if !config.pioneer_config_path.as_os_str().is_empty()
        && let Ok(text) = fs::read_to_string(&config.pioneer_config_path)
    {
        let src = config.pioneer_config_path.display().to_string();
        let parsed = parse_pioneer_config_flags(&text);
        for (k, v) in parsed.global {
            prod_map.insert(k.clone(), (v, src.clone()));
            test_map.insert(k, (v, src.clone()));
        }
        for (k, v) in parsed.prod {
            prod_map.insert(k, (v, src.clone()));
        }
        for (k, v) in parsed.test {
            test_map.insert(k, (v, src.clone()));
        }
    }

    // 2. ~/.local/share/pioneer-chat/{prod,test}/settings.json
    if !config.pioneer_chat_dir.as_os_str().is_empty() {
        let prod_settings = config.pioneer_chat_dir.join("prod/settings.json");
        if let Some(flags) = read_settings_json_flags(&prod_settings) {
            let src = prod_settings.display().to_string();
            for (k, v) in flags {
                prod_map.insert(k, (v, src.clone()));
            }
        }
        let test_settings = config.pioneer_chat_dir.join("test/settings.json");
        if let Some(flags) = read_settings_json_flags(&test_settings) {
            let src = test_settings.display().to_string();
            for (k, v) in flags {
                test_map.insert(k, (v, src.clone()));
            }
        }
    }

    // 3. deploy/instances/{prod,test}.env (PIONEER_CHAT_DEV_FLAGS=a,b,c)
    let (prod_env_flags, test_env_flags) = if config.editor_instances_dir.as_os_str().is_empty() {
        (None, None)
    } else {
        let prod_env_path = config.editor_instances_dir.join("prod.env");
        let prod_flags = read_instance_env_flags(&prod_env_path);
        let test_env_path = config.editor_instances_dir.join("test.env");
        let test_flags = read_instance_env_flags(&test_env_path);

        if let Some(ref set) = prod_flags {
            let src = prod_env_path.display().to_string();
            for f in set {
                prod_map.insert(f.clone(), (true, src.clone()));
            }
        }
        if let Some(ref set) = test_flags {
            let src = test_env_path.display().to_string();
            for f in set {
                test_map.insert(f.clone(), (true, src.clone()));
            }
        }
        (prod_flags, test_flags)
    };

    let mut all_names: BTreeSet<String> = BTreeSet::new();
    all_names.extend(prod_map.keys().cloned());
    all_names.extend(test_map.keys().cloned());

    let mut out = Vec::with_capacity(all_names.len());
    for name in all_names {
        let prod_entry = prod_map.get(&name);
        let test_entry = test_map.get(&name);

        let on_prod = match prod_entry {
            Some((v, _)) => Some(*v),
            None if prod_env_flags.is_some() => Some(false),
            None => None,
        };
        let on_test = match test_entry {
            Some((v, _)) => Some(*v),
            None if test_env_flags.is_some() => Some(false),
            None => None,
        };
        let source = test_entry
            .map(|(_, s)| s.clone())
            .or_else(|| prod_entry.map(|(_, s)| s.clone()));

        out.push(FlagState {
            name,
            on_test,
            on_prod,
            source,
        });
    }

    out
}

#[derive(Default)]
struct ConfigFlags {
    global: BTreeMap<String, bool>,
    prod: BTreeMap<String, bool>,
    test: BTreeMap<String, bool>,
}

fn parse_pioneer_config_flags(text: &str) -> ConfigFlags {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        Other,
        Global,
        Prod,
        Test,
    }

    let mut out = ConfigFlags::default();
    let mut section = Section::Other;

    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let name = line[1..line.len() - 1].trim();
            section = match name {
                "dev_flags" => Section::Global,
                "dev_flags.prod" => Section::Prod,
                "dev_flags.test" => Section::Test,
                _ => Section::Other,
            };
            continue;
        }
        if section == Section::Other {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim().trim_matches('"').trim_matches('\'');
            let val = match v.trim() {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            };
            if let (false, Some(b)) = (key.is_empty(), val) {
                match section {
                    Section::Global => {
                        out.global.insert(key.to_owned(), b);
                    }
                    Section::Prod => {
                        out.prod.insert(key.to_owned(), b);
                    }
                    Section::Test => {
                        out.test.insert(key.to_owned(), b);
                    }
                    Section::Other => {}
                }
            }
        }
    }

    out
}

fn read_settings_json_flags(path: &Path) -> Option<BTreeMap<String, bool>> {
    let text = fs::read_to_string(path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&text).ok()?;
    let obj = val
        .get("dev_flags")
        .or_else(|| val.get("flags"))
        .and_then(serde_json::Value::as_object)?;

    let mut map = BTreeMap::new();
    for (k, v) in obj {
        if let Some(b) = v.as_bool() {
            map.insert(k.clone(), b);
        }
    }
    Some(map)
}

fn read_instance_env_flags(path: &Path) -> Option<BTreeSet<String>> {
    let text = fs::read_to_string(path).ok()?;
    let mut set = BTreeSet::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("PIONEER_CHAT_DEV_FLAGS=") {
            let unquoted = rest.trim().trim_matches('"').trim_matches('\'');
            for flag in unquoted.split(',') {
                let f = flag.trim();
                if !f.is_empty() {
                    set.insert(f.to_owned());
                }
            }
        }
    }
    Some(set)
}

/// Count open `.md` mail files directly inside `<messaging_dir>/to-*/` (excluding `done/`).
fn probe_open_mail(messaging_dir: &Path) -> Vec<MailboxSummary> {
    if messaging_dir.as_os_str().is_empty() {
        return Vec::new();
    }
    let entries = match fs::read_dir(messaging_dir) {
        Ok(rd) => rd,
        Err(_) => return Vec::new(),
    };

    let mut boxes = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
            continue;
        };
        let Some(mailbox) = name.strip_prefix("to-") else {
            continue;
        };
        if mailbox.is_empty() {
            continue;
        }

        let mut open_count: u32 = 0;
        if let Ok(items) = fs::read_dir(&path) {
            for item in items.flatten() {
                let item_path = item.path();
                // Strictly count regular `.md` files directly inside `to-*`, never `done/` subdirs.
                if !item_path.is_file() {
                    continue;
                }
                let is_md = item_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
                if is_md {
                    open_count += 1;
                }
            }
        }

        boxes.push(MailboxSummary {
            mailbox: mailbox.to_owned(),
            open_count,
        });
    }

    boxes.sort_by(|a, b| a.mailbox.cmp(&b.mailbox));
    boxes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_paths_return_empty_defaults_gracefully() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = LiveProbeConfig {
            pioneer_chat_dir: dir.path().join("no-chat"),
            pioneer_memory_dir: dir.path().join("no-memory"),
            pioneer_config_path: dir.path().join("no-config"),
            editor_instances_dir: dir.path().join("no-instances"),
            messaging_dir: dir.path().join("no-mail"),
        };

        let live = probe_live(&cfg, "2026-02-01T00:00:00Z".into());
        assert!(live.services.is_empty());
        assert!(live.flags.is_empty());
        assert!(live.mail.is_empty());
        assert_eq!(live.total_open_mail, 0);
        assert_eq!(live.probed_at.as_deref(), Some("2026-02-01T00:00:00Z"));

        let default_cfg = LiveProbeConfig::default();
        assert!(default_cfg.editor_instances_dir.as_os_str().is_empty());
        assert!(default_cfg.messaging_dir.as_os_str().is_empty());
    }

    #[test]
    fn probes_releases_flags_and_mail_excluding_done() {
        let dir = tempfile::tempdir().unwrap();
        let chat_dir = dir.path().join("pioneer-chat");
        let rel = chat_dir.join("releases/r20260201-120000-0123456789");
        fs::create_dir_all(&rel).unwrap();
        fs::write(rel.join("COMMIT"), "0123456789abcdef\n").unwrap();
        fs::write(rel.join("SHA256SUMS"), "abc  bin/host\n").unwrap();

        fs::create_dir_all(chat_dir.join("prod")).unwrap();
        fs::create_dir_all(chat_dir.join("test")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&rel, chat_dir.join("prod/current")).unwrap();
            std::os::unix::fs::symlink(&rel, chat_dir.join("test/current")).unwrap();
        }
        fs::write(
            chat_dir.join("test/settings.json"),
            r#"{"dev_flags": {"sample-plugin-launcher": true, "compact-header": false}}"#,
        )
        .unwrap();

        let instances = dir.path().join("instances");
        fs::create_dir_all(&instances).unwrap();
        fs::write(instances.join("prod.env"), "PIONEER_CHAT_DEV_FLAGS=flag-alpha\n").unwrap();
        fs::write(
            instances.join("test.env"),
            "PIONEER_CHAT_DEV_FLAGS=flag-alpha,flag-beta\n",
        )
        .unwrap();

        let mail_dir = dir.path().join("mailboxes");
        fs::create_dir_all(mail_dir.join("to-core/done")).unwrap();
        fs::create_dir_all(mail_dir.join("to-storage/done")).unwrap();
        fs::write(mail_dir.join("to-core/note-1.md"), "hi").unwrap();
        fs::write(mail_dir.join("to-core/note-2.md"), "hi").unwrap();
        fs::write(mail_dir.join("to-core/ignore.txt"), "not md").unwrap();
        fs::write(mail_dir.join("to-core/done/archived.md"), "archived").unwrap();
        fs::write(mail_dir.join("to-storage/done/archived.md"), "archived").unwrap();

        let cfg = LiveProbeConfig {
            pioneer_chat_dir: chat_dir,
            pioneer_memory_dir: dir.path().join("no-memory"),
            pioneer_config_path: dir.path().join("no-config"),
            editor_instances_dir: instances,
            messaging_dir: mail_dir,
        };

        let live = probe_live(&cfg, "2026-02-01T00:00:00Z".into());
        assert_eq!(live.services.len(), 2);
        assert_eq!(live.services[0].service, "editor");
        assert_eq!(live.services[0].env, "prod");
        assert_eq!(
            live.services[0].release.as_deref(),
            Some("r20260201-120000-0123456789")
        );
        assert_eq!(live.services[0].commit.as_deref(), Some("0123456789abcdef"));
        assert!(live.services[0].healthy);

        let flag_by_name: BTreeMap<_, _> = live.flags.iter().map(|f| (f.name.as_str(), f)).collect();
        assert_eq!(flag_by_name["flag-alpha"].on_prod, Some(true));
        assert_eq!(flag_by_name["flag-alpha"].on_test, Some(true));
        assert_eq!(flag_by_name["flag-beta"].on_prod, Some(false));
        assert_eq!(flag_by_name["flag-beta"].on_test, Some(true));
        assert_eq!(flag_by_name["sample-plugin-launcher"].on_test, Some(true));
        assert_eq!(flag_by_name["compact-header"].on_test, Some(false));

        assert_eq!(live.mail.len(), 2);
        assert_eq!(
            live.mail[0],
            MailboxSummary {
                mailbox: "core".into(),
                open_count: 2
            }
        );
        assert_eq!(
            live.mail[1],
            MailboxSummary {
                mailbox: "storage".into(),
                open_count: 0
            }
        );
        assert_eq!(live.total_open_mail, 2);
    }
}
