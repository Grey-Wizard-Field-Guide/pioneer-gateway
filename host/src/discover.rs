//! What is on this machine: git folders for the picker, and files in a session's folder for `@`.

use std::path::{Path, PathBuf};

const SKIP: &[&str] = &[".git", "target", "node_modules", ".venv", "dist", "__pycache__", ".cache", ".mypy_cache", ".pytest_cache"];

/// Git folders under `~/Projects`, two levels down at most, most recently changed first.
pub fn machine_folders(limit: usize) -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return vec![] };
    let root = home.join("Projects");
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    let mut stack = vec![(root.canonicalize().unwrap_or(root), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || SKIP.contains(&name.as_str()) {
                continue;
            }
            if p.join(".git").exists() {
                let t = std::fs::metadata(p.join(".git")).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
                found.push((t, p));
            } else if depth < 2 {
                stack.push((p, depth + 1));
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().take(limit).map(|(_, p)| p).collect()
}

/// Places the folder browser never lists or enters: kernel and device trees, not folders to work in.
const NEVER: &[&str] = &["/proc", "/sys", "/dev", "/run", "/snap"];

fn forbidden(p: &Path) -> bool {
    NEVER.iter().any(|n| p == Path::new(n) || p.starts_with(n))
}

fn has_dot_git_component(p: &Path) -> bool {
    p.components().any(|c| matches!(c, std::path::Component::Normal(n) if n == ".git"))
}

/// Strict single-segment directory name validation shared by `discover::create_dir` and `tree::create_dir`.
pub fn validate_dir_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.trim().is_empty() {
        return Err("Folder name cannot be empty".into());
    }
    if name != name.trim() {
        return Err("Folder name cannot start or end with spaces".into());
    }
    if name == "." || name == ".." {
        return Err("Folder name cannot be '.' or '..'".into());
    }
    if name.contains('/') || name.contains('\\') {
        return Err("Folder name cannot contain path separators".into());
    }
    if name.contains('\0') || name.chars().any(char::is_control) {
        return Err("Folder name contains invalid control characters".into());
    }
    if name.len() > 255 {
        return Err("Folder name is too long (255 bytes max)".into());
    }
    Ok(())
}

/// Protected credential or system-key directory (`is_kernel_excluded_secret_root` excluding `/` and `$HOME`
/// so users can still navigate through `/` and `~`, plus `is_sensitive_file_carveout` for system secret dirs).
pub fn is_protected_secret_dir(real: &Path, home: &Path) -> Option<String> {
    let home_real = crate::sandbox::resolve_path_strict(home);
    if real == Path::new("/") || real == home || real == home_real {
        return None;
    }
    crate::sandbox::is_kernel_excluded_secret_root(real, &home_real)
        .or_else(|| crate::sandbox::is_sensitive_file_carveout(real, &home_real))
}

/// Server-side single source of truth mirroring `host/src/perms.rs:248-254` for `FolderPurpose::DiskGrant`.
fn disk_grant_blocked_reason(real: &Path, home: &Path) -> Option<String> {
    let home_real = crate::sandbox::resolve_path_strict(home);
    if real.parent().is_none()
        || home.starts_with(real)
        || home_real.starts_with(real)
        || crate::sandbox::is_kernel_excluded_secret_root(real, &home_real).is_some()
        || crate::sandbox::is_sensitive_file_carveout(real, &home_real).is_some()
    {
        return Some(
            "Select a subfolder — filesystem root, home root, and protected credential folders cannot be added as folder exceptions"
                .into(),
        );
    }
    None
}

fn expand_user_path(path: Option<&str>, home: &Path) -> PathBuf {
    match path.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) if p == "~" => home.to_path_buf(),
        Some(p) if p.starts_with("~/") => home.join(&p[2..]),
        Some(p) => PathBuf::from(p),
        None => home.to_path_buf(),
    }
}

fn can_create_child_at(parent: &Path, parent_real: &Path, name: &str, home: &Path) -> Result<PathBuf, String> {
    validate_dir_name(name)?;
    if forbidden(parent) || forbidden(parent_real) {
        return Err("Cannot create folders in a system tree".into());
    }
    if parent_real == Path::new("/") {
        return Err("Cannot create folders directly in /".into());
    }
    if has_dot_git_component(parent_real) {
        return Err("Cannot create folders inside .git".into());
    }
    let home_real = crate::sandbox::resolve_path_strict(home);
    if parent_real != home && parent_real != home_real && is_protected_secret_dir(parent_real, &home_real).is_some() {
        return Err("Cannot create folders inside a protected credential directory".into());
    }
    let target_real = parent_real.join(name);
    if crate::sandbox::is_kernel_excluded_secret_root(&target_real, &home_real).is_some()
        || crate::sandbox::is_sensitive_file_carveout(&target_real, &home_real).is_some()
    {
        return Err("Cannot create a protected credential or system-key folder".into());
    }
    Ok(target_real)
}

/// The branch named by a checkout's HEAD (`.git/HEAD`, or a worktree's `gitdir:`), if any.
fn branch_of(dir: &Path) -> Option<String> {
    let dot = dir.join(".git");
    let head = if dot.is_dir() {
        dot.join("HEAD")
    } else {
        let gitdir = std::fs::read_to_string(&dot).ok()?;
        let g = PathBuf::from(gitdir.strip_prefix("gitdir:")?.trim());
        let g = if g.is_absolute() { g } else { dir.join(g) };
        g.join("HEAD")
    };
    let text = std::fs::read_to_string(head).ok()?;
    text.trim().strip_prefix("ref: refs/heads/").map(str::to_owned)
}

/// A folder's subfolders for the browser: directories only (no file is opened beyond a checkout's
/// HEAD for its branch), sorted git checkouts first then by name, symlinks resolved and dropped if
/// they lead into a forbidden tree, at most 3 000. An unreadable or forbidden folder comes back
/// with an error and its breadcrumb, never a failure.
pub fn list_dirs(path: Option<&str>, hidden: bool) -> wire::DirListing {
    list_dirs_with(path, hidden, false)
}

pub fn list_dirs_with(path: Option<&str>, hidden: bool, improved: bool) -> wire::DirListing {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
    list_dirs_in_home(path, hidden, improved, &home)
}

fn list_dirs_in_home(path: Option<&str>, hidden: bool, improved: bool, home: &Path) -> wire::DirListing {
    let asked = expand_user_path(path, home);
    // Absolute and lexically clean (`..` folded, symlinks kept), then the nearest existing folder
    // at or above it (a half-typed path still lands somewhere).
    let mut clean = PathBuf::from("/");
    for c in asked.components() {
        match c {
            std::path::Component::ParentDir => {
                clean.pop();
            }
            std::path::Component::Normal(n) => clean.push(n),
            _ => {}
        }
    }
    let mut dir = clean.as_path();
    while !dir.is_dir() {
        match dir.parent() {
            Some(p) => dir = p,
            None => break,
        }
    }
    let dir = if dir.is_dir() { dir.to_path_buf() } else { home.to_path_buf() };
    let real = dir.canonicalize().unwrap_or_else(|_| dir.clone());
    let mut crumbs = vec![("/".to_owned(), "/".to_owned())];
    let mut acc = PathBuf::from("/");
    for c in dir.components().skip(1) {
        acc.push(c);
        crumbs.push((c.as_os_str().to_string_lossy().into_owned(), acc.display().to_string()));
    }
    let mut out = wire::DirListing {
        path: dir.display().to_string(),
        real: real.display().to_string(),
        display: crate::home_relative(&dir),
        crumbs,
        parent: dir.parent().map(|p| p.display().to_string()),
        git: dir.join(".git").exists(),
        branch: branch_of(&dir),
        disk_grant_blocked: if improved { disk_grant_blocked_reason(&real, home) } else { None },
        ..Default::default()
    };
    if forbidden(&dir) || forbidden(&real) {
        out.error = Some("not a place to work in".into());
        return out;
    }
    // Check protected secret directories BEFORE calling `read_dir` (zero enumeration).
    if improved {
        if let Some(reason) = is_protected_secret_dir(&real, home) {
            out.error = Some(format!("Protected credential folder ({reason}) — cannot be opened or granted in Pioneer"));
            out.protected_reason = Some(reason);
            return out;
        }
    }
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) => {
            out.error = Some(match e.kind() {
                std::io::ErrorKind::PermissionDenied => "you can't read this folder".into(),
                _ => format!("can't list this folder: {e}"),
            });
            return out;
        }
    };
    if improved && clean != dir && clean.parent() == Some(dir.as_path()) {
        if let Some(tail) = clean.file_name().and_then(|n| n.to_str()) {
            if can_create_child_at(&dir, &real, tail, home).is_ok()
                && std::fs::symlink_metadata(real.join(tail)).is_err()
            {
                out.missing_tail = Some(tail.to_owned());
            }
        }
    }
    for e in entries.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        let p = e.path();
        let (is_dir, entry_real) = if ft.is_symlink() {
            match p.canonicalize() {
                Ok(t) if t.is_dir() && !forbidden(&t) => (true, t),
                _ => (false, PathBuf::new()),
            }
        } else if ft.is_dir() {
            (true, p.canonicalize().unwrap_or_else(|_| crate::sandbox::resolve_path_strict(&p)))
        } else {
            (false, PathBuf::new())
        };
        if !is_dir || forbidden(&p) {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let is_hidden = name.starts_with('.');
        if is_hidden && !hidden {
            out.hidden_count += 1;
            continue;
        }
        let protected = improved && is_protected_secret_dir(&entry_real, home).is_some();
        let git = !protected && p.join(".git").exists();
        out.dirs.push(wire::DirEntry {
            branch: if git { branch_of(&p) } else { None },
            readable: !protected && std::fs::read_dir(&p).is_ok(),
            path: p.display().to_string(),
            name,
            git,
            hidden: is_hidden,
            protected,
        });
        if out.dirs.len() >= 3000 {
            break;
        }
    }
    out.dirs.sort_by(|a, b| b.git.cmp(&a.git).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

/// Create one new subfolder `name` inside existing allowed directory `parent` (`file-browser-improvements`).
/// Uses atomic `std::fs::create_dir` (never `create_dir_all`, never overwrites files/dirs/symlinks).
pub fn create_dir(parent: &str, name: &str, hidden: bool) -> Result<wire::DirListing, String> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
    create_dir_in_home(parent, name, hidden, &home)
}

fn create_dir_in_home(parent: &str, name: &str, hidden: bool, home: &Path) -> Result<wire::DirListing, String> {
    validate_dir_name(name)?;
    let parent_trimmed = parent.trim();
    if parent_trimmed.is_empty() {
        return Err("Parent folder path is required".into());
    }
    let parent_p = expand_user_path(Some(parent_trimmed), home);
    if !parent_p.is_absolute() {
        return Err("Parent path must be absolute".into());
    }
    let parent_real = std::fs::canonicalize(&parent_p).map_err(|e| format!("Parent folder does not exist: {e}"))?;
    if !parent_real.is_dir() {
        return Err("Parent path is not a folder".into());
    }
    let target_real = can_create_child_at(&parent_p, &parent_real, name, home)?;
    if std::fs::symlink_metadata(&target_real).is_ok() {
        return Err(format!("A folder or file named '{name}' already exists"));
    }
    std::fs::create_dir(&target_real).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => format!("A folder or file named '{name}' already exists"),
        std::io::ErrorKind::PermissionDenied => "Permission denied creating folder here".into(),
        _ => format!("Could not create folder: {e}"),
    })?;
    let navigated = parent_p.join(name);
    Ok(list_dirs_in_home(Some(&navigated.to_string_lossy()), hidden, true, home))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_folders_only_and_survives_unreadable() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("agent-chat-dirs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("b/.git")).unwrap();
        std::fs::write(root.join("b/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(root.join(".hid")).unwrap();
        std::fs::create_dir_all(root.join("locked")).unwrap();
        std::fs::write(root.join("file.txt"), "x").unwrap();
        std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let l = super::list_dirs(Some(root.to_str().unwrap()), false);
        let names: Vec<_> = l.dirs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["b", "a", "locked"]);
        assert_eq!(l.dirs[0].branch.as_deref(), Some("main"));
        assert_eq!(l.hidden_count, 1);
        assert!(l.missing_tail.is_none() && l.disk_grant_blocked.is_none() && l.protected_reason.is_none());
        let locked = super::list_dirs(Some(root.join("locked").to_str().unwrap()), false);
        if !l.dirs[2].readable {
            assert!(locked.error.is_some());
        }
        assert!(super::list_dirs(Some("/proc/self"), false).error.is_some());
        assert_eq!(super::list_dirs(Some(root.join("a/not/yet").to_str().unwrap()), false).path, root.join("a").display().to_string());
        assert_eq!(super::list_dirs(Some(root.join("a/../b").to_str().unwrap()), false).path, root.join("b").display().to_string());
        std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn validate_dir_name_rejects_invalid_and_allows_valid() {
        assert!(validate_dir_name("my-project").is_ok());
        assert!(validate_dir_name("My Project 2").is_ok());
        assert!(validate_dir_name(".config-local").is_ok());
        for bad in ["", "   ", " leading", "trailing ", ".", "..", "a/b", "a\\b", "a\0b", "a\nb", &"x".repeat(256)] {
            assert!(validate_dir_name(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn protected_dirs_disk_grant_and_create_dir_boundaries() {
        use std::os::unix::fs::symlink;
        let base = std::env::temp_dir().join(format!("agent-chat-dirs-sec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(home.join(".aws")).unwrap();
        std::fs::create_dir_all(home.join(".config/app")).unwrap();
        std::fs::create_dir_all(home.join("Projects/repo/.git")).unwrap();
        std::fs::create_dir_all(home.join(".local/share/pioneer-chat/prod/state")).unwrap();
        std::fs::write(home.join("Projects/existing.txt"), "hi").unwrap();
        symlink(home.join(".ssh"), home.join("Projects/sneaky-ssh")).unwrap();
        symlink(home.join("nonexistent-target"), home.join("Projects/dangling")).unwrap();

        // Listing home with hidden=true marks .ssh/.aws protected & unreadable, and .config protected
        // (as ancestor of secret subdirs like .config/gh), while Projects stays unprotected & readable.
        let hl = list_dirs_in_home(Some(home.to_str().unwrap()), true, true, &home);
        assert!(hl.disk_grant_blocked.is_some(), "home root cannot be disk-granted");
        let ssh = hl.dirs.iter().find(|d| d.name == ".ssh").unwrap();
        assert!(ssh.protected && !ssh.readable);
        let cfg = hl.dirs.iter().find(|d| d.name == ".config").unwrap();
        assert!(cfg.protected && !cfg.readable);
        let proj = hl.dirs.iter().find(|d| d.name == "Projects").unwrap();
        assert!(!proj.protected && proj.readable);

        // Symlink to ~/.ssh is also marked protected.
        let pl = list_dirs_in_home(Some(home.join("Projects").to_str().unwrap()), true, true, &home);
        assert!(pl.disk_grant_blocked.is_none(), "Projects subfolder is grantable");
        let sneaky = pl.dirs.iter().find(|d| d.name == "sneaky-ssh").unwrap();
        assert!(sneaky.protected && !sneaky.readable);

        // Navigating directly into ~/.ssh fails BEFORE enumeration.
        let ssh_direct = list_dirs_in_home(Some(home.join(".ssh").to_str().unwrap()), true, true, &home);
        assert!(ssh_direct.error.is_some() && ssh_direct.protected_reason.is_some() && ssh_direct.dirs.is_empty());

        // Single-segment missing_tail vs multi-segment vs disallowed.
        let one_missing = list_dirs_in_home(Some(home.join("Projects/brand-new").to_str().unwrap()), false, true, &home);
        assert_eq!(one_missing.missing_tail.as_deref(), Some("brand-new"));
        let two_missing = list_dirs_in_home(Some(home.join("Projects/a/b").to_str().unwrap()), false, true, &home);
        assert!(two_missing.missing_tail.is_none());
        let bad_missing = list_dirs_in_home(Some(home.join(".gnupg").to_str().unwrap()), false, true, &home);
        assert!(bad_missing.missing_tail.is_none(), "never offer to create .gnupg in home");

        // create_dir: allowed normal folder and dotfolder in Projects, plus visible folder in home.
        let created = create_dir_in_home(home.join("Projects").to_str().unwrap(), "new-app", false, &home).unwrap();
        assert_eq!(created.path, home.join("Projects/new-app").display().to_string());
        assert!(home.join("Projects/new-app").is_dir());
        assert!(create_dir_in_home(home.join("Projects").to_str().unwrap(), ".meta-dir", false, &home).is_ok());
        assert!(create_dir_in_home(home.to_str().unwrap(), "Scratch", false, &home).is_ok());

        // create_dir rejects existing dir, existing file, dangling symlink, secret roots, symlink-to-secret, .git, and /.
        assert!(create_dir_in_home(home.join("Projects").to_str().unwrap(), "new-app", false, &home).is_err());
        assert!(create_dir_in_home(home.join("Projects").to_str().unwrap(), "existing.txt", false, &home).is_err());
        assert!(create_dir_in_home(home.join("Projects").to_str().unwrap(), "dangling", false, &home).is_err());
        assert!(create_dir_in_home(home.to_str().unwrap(), ".gnupg", false, &home).is_err());
        assert!(create_dir_in_home(home.join(".ssh").to_str().unwrap(), "sub", false, &home).is_err());
        assert!(create_dir_in_home(home.join("Projects/sneaky-ssh").to_str().unwrap(), "sub", false, &home).is_err());
        assert!(create_dir_in_home(home.join(".local/share/pioneer-chat/prod/state").to_str().unwrap(), "x", false, &home).is_err());
        assert!(create_dir_in_home(home.join("Projects/repo/.git").to_str().unwrap(), "x", false, &home).is_err());
        assert!(create_dir_in_home("/", "nope", false, &home).is_err());
        assert!(create_dir_in_home("/proc", "nope", false, &home).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }
}
