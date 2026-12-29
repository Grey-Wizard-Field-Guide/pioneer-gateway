//! Unconditional dual-lock exclusivity guard for a Pioneer Hub data root.
//!
//! Acquires BOTH:
//! 1. Portable regular file `<root>/.hub.lock` opened with `O_CREAT | O_NOFOLLOW`
//!    (rejecting symlinks on `root` and `.hub.lock`) + non-blocking exclusive `try_lock()`.
//! 2. Legacy Unix directory-fd `File::open(root)` + non-blocking exclusive `try_lock()`,
//!    so standalone `pioneer-hub-server` (`68d99122`) and embedded Pioneer Gateway always
//!    observe each other's lock.
//!
//! Writes bounded advisory `<root>/.hub-owner.json` atomically while both locks are held.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use chrono::SecondsFormat;
use serde::{Deserialize, Serialize};

use crate::error::ServerError;

pub const HUB_LOCK_FILE: &str = ".hub.lock";
pub const HUB_OWNER_FILE: &str = ".hub-owner.json";
const MAX_OWNER_JSON_BYTES: usize = 4096;
const MAX_TEXT_FIELD_CHARS: usize = 128;

/// Bounded advisory metadata written to `<root>/.hub-owner.json` while holding [`HubLockGuard`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubLockOwner {
    pub pid: u32,
    pub port: u16,
    pub instance: String,
    pub started_at: String,
}

impl HubLockOwner {
    pub fn current(port: u16, instance: impl Into<String>, started_at: Option<String>) -> Self {
        let started_at = started_at.unwrap_or_else(|| {
            chrono::Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
        });
        Self {
            pid: std::process::id(),
            port,
            instance: sanitize_plain_text(&instance.into()),
            started_at: sanitize_plain_text(&started_at),
        }
    }

    pub fn summary(&self) -> String {
        let instance = sanitize_plain_text(&self.instance);
        let started_at = sanitize_plain_text(&self.started_at);
        if self.port > 0 {
            format!(
                "instance={} pid={} port={} started_at={}",
                if instance.is_empty() { "unknown" } else { &instance },
                self.pid,
                self.port,
                if started_at.is_empty() { "unknown" } else { &started_at },
            )
        } else {
            format!(
                "instance={} pid={} started_at={}",
                if instance.is_empty() { "unknown" } else { &instance },
                self.pid,
                if started_at.is_empty() { "unknown" } else { &started_at },
            )
        }
    }
}

/// Exclusive dual-lock guard for a Pioneer Hub data directory.
///
/// Dropping the guard releases both the portable `<root>/.hub.lock` file lock and
/// (on Unix) the legacy directory-fd lock on `<root>`.
#[derive(Debug)]
pub struct HubLockGuard {
    root: PathBuf,
    owner_path: PathBuf,
    _lock_file: File,
    #[cfg(unix)]
    dir_lock: File,
}

impl HubLockGuard {
    /// Acquire both `<root>/.hub.lock` and (on Unix) the legacy directory-fd lock on `<root>`,
    /// rejecting symlinks on `<root>` and `<root>/.hub.lock`, and atomically write advisory
    /// `<root>/.hub-owner.json`.
    pub fn acquire(
        root: impl AsRef<Path>,
        owner: Option<HubLockOwner>,
    ) -> Result<Self, ServerError> {
        let root = root.as_ref().to_path_buf();
        ensure_non_symlink_dir(&root)?;

        #[cfg(unix)]
        let dir_lock = open_root_dir_nofollow(&root)?;

        let lock_path = root.join(HUB_LOCK_FILE);
        let lock_file = open_lock_file_nofollow(&lock_path)?;

        match lock_file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let owner_summary = read_owner_summary(&root);
                return Err(ServerError::Locked { owner_summary });
            }
            Err(TryLockError::Error(err)) => return Err(ServerError::Io(err)),
        }

        #[cfg(unix)]
        match dir_lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let owner_summary = read_owner_summary(&root);
                return Err(ServerError::Locked { owner_summary });
            }
            Err(TryLockError::Error(err)) => return Err(ServerError::Io(err)),
        }

        let owner_path = root.join(HUB_OWNER_FILE);
        let guard = Self {
            root,
            owner_path,
            _lock_file: lock_file,
            #[cfg(unix)]
            dir_lock,
        };

        let owner = owner.unwrap_or_else(|| HubLockOwner::current(0, "pioneer-hub", None));
        guard.write_owner(&owner)?;
        Ok(guard)
    }

    /// Root data directory protected by this lock guard.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Atomically update advisory `<root>/.hub-owner.json` while holding the exclusive lock.
    pub fn write_owner(&self, owner: &HubLockOwner) -> Result<(), ServerError> {
        reject_symlink_if_present(&self.owner_path, "hub owner metadata")?;

        let sanitized = HubLockOwner {
            pid: owner.pid,
            port: owner.port,
            instance: sanitize_plain_text(&owner.instance),
            started_at: sanitize_plain_text(&owner.started_at),
        };
        let bytes = serde_json::to_vec(&sanitized)?;
        if bytes.len() > MAX_OWNER_JSON_BYTES {
            return Err(ServerError::BadRequest(
                "hub owner metadata exceeds maximum size".into(),
            ));
        }

        let mut tmp = tempfile::NamedTempFile::new_in(&self.root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = tmp
                .as_file()
                .set_permissions(fs::Permissions::from_mode(0o600));
        }
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.owner_path).map_err(|e| e.error)?;

        #[cfg(unix)]
        let _ = self.dir_lock.sync_all();

        Ok(())
    }
}

impl Drop for HubLockGuard {
    fn drop(&mut self) {
        // Remove advisory metadata while both OS locks are still held (fields drop after drop()).
        if self
            .owner_path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
        {
            let _ = fs::remove_file(&self.owner_path);
        }
    }
}

fn ensure_non_symlink_dir(root: &Path) -> Result<(), ServerError> {
    match fs::symlink_metadata(root) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(ServerError::Io(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("refusing symlink hub data root: {}", root.display()),
                )));
            }
            if !meta.is_dir() {
                return Err(ServerError::Io(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    format!("hub data root is not a directory: {}", root.display()),
                )));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(root)?;
            let meta = fs::symlink_metadata(root)?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(ServerError::Io(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("refusing symlink hub data root: {}", root.display()),
                )));
            }
        }
        Err(err) => return Err(ServerError::Io(err)),
    }
    Ok(())
}

fn reject_symlink_if_present(path: &Path, label: &str) -> Result<(), ServerError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(ServerError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing symlink {label}: {}", path.display()),
        ))),
        Ok(meta) if !meta.is_file() => Err(ServerError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} is not a regular file: {}", path.display()),
        ))),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(ServerError::Io(err)),
    }
}

#[cfg(unix)]
fn open_root_dir_nofollow(root: &Path) -> Result<File, ServerError> {
    use std::os::unix::fs::OpenOptionsExt;

    let flags = (rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW).bits() as i32;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(root)?;
    if !file.metadata()?.is_dir() {
        return Err(ServerError::Io(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!("hub data root is not a directory: {}", root.display()),
        )));
    }
    Ok(file)
}

fn open_lock_file_nofollow(lock_path: &Path) -> Result<File, ServerError> {
    reject_symlink_if_present(lock_path, "hub lock file")?;

    let mut opts = OpenOptions::new();
    opts.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    let file = opts.open(lock_path)?;
    if !file.metadata()?.is_file() {
        return Err(ServerError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("hub lock path is not a regular file: {}", lock_path.display()),
        )));
    }
    Ok(file)
}

/// Safely parse advisory `<root>/.hub-owner.json` (<= 4 KiB, numeric pid/port, plain text instance).
pub fn read_owner_summary(root: &Path) -> String {
    let owner_path = root.join(HUB_OWNER_FILE);
    match read_owner_file(&owner_path) {
        Ok(Some(owner)) => owner.summary(),
        Ok(None) => "another Pioneer Hub process (owner metadata unavailable)".into(),
        Err(reason) => format!("another Pioneer Hub process ({reason})"),
    }
}

fn read_owner_file(path: &Path) -> Result<Option<HubLockOwner>, &'static str> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("owner metadata unreadable"),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("owner metadata is not a regular file");
    }

    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    let file = opts.open(path).map_err(|_| "owner metadata unreadable")?;
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file())
    {
        return Err("owner metadata is not a regular file");
    }

    let mut buf = Vec::new();
    file.take((MAX_OWNER_JSON_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|_| "owner metadata read failed")?;
    if buf.len() > MAX_OWNER_JSON_BYTES {
        return Err("owner metadata exceeded 4 KiB");
    }

    let parsed: HubLockOwner =
        serde_json::from_slice(&buf).map_err(|_| "owner metadata invalid JSON")?;
    Ok(Some(parsed))
}

fn sanitize_plain_text(raw: &str) -> String {
    raw.chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{061c}'
                        | '\u{200e}'
                        | '\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                )
        })
        .take(MAX_TEXT_FIELD_CHARS)
        .collect::<String>()
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_lock_blocks_second_acquire_and_legacy_dir_lock_and_releases_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("hub-data");
        let owner = HubLockOwner {
            pid: 4242,
            port: 8318,
            instance: "gateway-embedded".into(),
            started_at: "2026-02-01T10:00:00Z".into(),
        };
        let guard = HubLockGuard::acquire(&root, Some(owner)).unwrap();

        // Second HubLockGuard fails with ServerError::Locked carrying bounded owner summary.
        let err = HubLockGuard::acquire(&root, None).unwrap_err();
        match err {
            ServerError::Locked { owner_summary } => {
                assert!(owner_summary.contains("gateway-embedded"), "{owner_summary}");
                assert!(owner_summary.contains("pid=4242"), "{owner_summary}");
                assert!(owner_summary.contains("port=8318"), "{owner_summary}");
            }
            other => panic!("expected ServerError::Locked, got {other:?}"),
        }

        // Legacy standalone dir-fd lock also sees our lock.
        #[cfg(unix)]
        {
            let legacy_dir = File::open(&root).unwrap();
            assert!(legacy_dir.try_lock().is_err());
        }

        drop(guard);

        // After drop, both locks are released and a new acquirer succeeds.
        let guard2 = HubLockGuard::acquire(&root, None).unwrap();
        drop(guard2);

        // Conversely, if a legacy process holds ONLY the dir-fd lock, HubLockGuard rejects.
        #[cfg(unix)]
        {
            let legacy_dir = File::open(&root).unwrap();
            legacy_dir.try_lock().unwrap();
            let err = HubLockGuard::acquire(&root, None).unwrap_err();
            assert!(matches!(err, ServerError::Locked { .. }), "{err:?}");
            drop(legacy_dir);
            let _ok = HubLockGuard::acquire(&root, None).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_on_root_and_lock_file() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let real_root = dir.path().join("real");
        fs::create_dir(&real_root).unwrap();
        let link_root = dir.path().join("link-root");
        symlink(&real_root, &link_root).unwrap();

        assert!(HubLockGuard::acquire(&link_root, None).is_err());

        let target = dir.path().join("outside-file");
        fs::write(&target, "x").unwrap();
        symlink(&target, real_root.join(HUB_LOCK_FILE)).unwrap();

        assert!(HubLockGuard::acquire(&real_root, None).is_err());
    }

    #[test]
    fn bounded_owner_json_parsing_handles_oversized_and_malformed_and_control_chars() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // Oversized (> 4 KiB)
        fs::write(root.join(HUB_OWNER_FILE), vec![b'a'; 5000]).unwrap();
        assert!(read_owner_summary(root).contains("exceeded 4 KiB"));

        // Control chars / bidi stripped from instance
        let evil = serde_json::json!({
            "pid": 123,
            "port": 8491,
            "instance": "hub\x1b[31m\u{202e}evil",
            "started_at": "2026-02-01T00:00:00Z"
        });
        fs::write(root.join(HUB_OWNER_FILE), serde_json::to_vec(&evil).unwrap()).unwrap();
        let summary = read_owner_summary(root);
        assert!(!summary.contains('\x1b'));
        assert!(!summary.contains('\u{202e}'));
        assert!(summary.contains("pid=123"));
        assert!(summary.contains("port=8491"));
    }
}
