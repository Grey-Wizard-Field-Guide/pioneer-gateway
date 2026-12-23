//! Where a path in a folder may lead (turn 44), for the Code view's file tree, its reads and saves
//! (`git::inside`), and the files a chat links to (`files::resolve`).
//!
//! A path is resolved by hand, one name at a time, following each link where the system would, so
//! every place it passes is seen, not only where it ends. A path that stays in the folder is fine,
//! as before. A path that leaves the folder (only a link can take it out) must keep four rules:
//!
//! 1. **No `..`.** `link/..` names the link target's parent, not the folder, so a path that leaves
//!    through a link may not contain `..` at all.
//! 2. **Under home.** Every place it passes outside the folder, and where it ends, must be under a
//!    home root: the home folder, or the real target of a visible link directly in it
//!    (`~/Projects` → `/data/home/user/Projects`). Such a target counts only if it is a
//!    folder owned by the home folder's owner, outside the home folder, not holding it (`/`, `/home`),
//!    and with no hidden name in its own path. The folders above a root (`/data`, `/data/home`) may be
//!    passed on the way down to it.
//! 3. **Nothing hidden.** No place it passes outside the folder, link names included, has a hidden
//!    name (`.ssh`, `.gnupg`, `.aws`, `.config`, …) below its root.
//! 4. **Loops end.** At most 40 links are followed for one path (as the system's own limit); a
//!    walk of the tree keeps the real folders it has listed and never lists one twice.

use std::{
    collections::VecDeque,
    ffi::OsString,
    path::{Component, Path, PathBuf},
};

/// Links followed for one path before it counts as a loop.
pub const MAX_HOPS: usize = 40;

/// The home folder and the folders its visible links lead to, real paths.
#[derive(Debug, Clone, PartialEq)]
pub struct Roots {
    pub roots: Vec<PathBuf>,
}

fn hidden(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().starts_with('.')
}

fn has_hidden(p: &Path) -> bool {
    p.components().any(|c| matches!(c, Component::Normal(n) if hidden(n)))
}

#[cfg(unix)]
fn owner(p: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).ok().map(|m| m.uid())
}

#[cfg(not(unix))]
fn owner(_: &Path) -> Option<u32> {
    Some(0)
}

impl Roots {
    /// The roots for the person's own home folder (`$HOME`).
    pub fn current() -> Self {
        match std::env::var_os("HOME") {
            Some(h) => Self::of_home(Path::new(&h)),
            None => Self { roots: vec![] },
        }
    }

    /// The roots for a home folder: itself, and the real targets of the visible links directly in it
    /// that are its owner's folders outside it (see the module's rule 2).
    pub fn of_home(home: &Path) -> Self {
        let Ok(home) = home.canonicalize() else { return Self { roots: vec![] } };
        let me = owner(&home);
        let mut roots = vec![home.clone()];
        if let Ok(entries) = std::fs::read_dir(&home) {
            for e in entries.flatten() {
                if hidden(&e.file_name()) || !e.file_type().is_ok_and(|t| t.is_symlink()) {
                    continue;
                }
                let Ok(target) = e.path().canonicalize() else { continue };
                let ok = target.is_dir()
                    && !home.starts_with(&target)
                    && !target.starts_with(&home)
                    && !has_hidden(&target)
                    && owner(&target).is_some()
                    && owner(&target) == me;
                if ok && !roots.contains(&target) {
                    roots.push(target);
                }
            }
        }
        Self { roots }
    }

    /// `p` (a real path) is under a root with no hidden name below it.
    pub fn allows(&self, p: &Path) -> bool {
        self.roots.iter().any(|r| p.strip_prefix(r).is_ok_and(|rest| !has_hidden(rest)))
    }

    /// `p` is a folder above a root, passed on the way down to it (`/data` for `/data/home/…`).
    pub fn above_a_root(&self, p: &Path) -> bool {
        self.roots.iter().any(|r| r.starts_with(p) && r != p)
    }
}

/// `rel` inside `folder` (a real path), resolved by hand under the module's rules: the real path it
/// names. The last name may not exist yet (a new file); every folder before it must.
pub fn resolve(folder: &Path, rel: &Path, roots: &Roots) -> Result<PathBuf, String> {
    let shown = rel.display().to_string();
    if rel.as_os_str().is_empty() || rel.is_absolute() {
        return Err("a path relative to the folder is needed".into());
    }
    let mut queue: VecDeque<OsString> = VecDeque::new();
    let mut dotdot = false;
    for c in rel.components() {
        match c {
            Component::Normal(n) => queue.push_back(n.to_owned()),
            Component::ParentDir => {
                dotdot = true;
                queue.push_back("..".into());
            }
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return Err("a path relative to the folder is needed".into()),
        }
    }
    let mut cur = folder.to_path_buf();
    let mut hops = 0usize;
    // Every place passed outside the folder, link names included.
    let mut outside: Vec<PathBuf> = Vec::new();
    while let Some(name) = queue.pop_front() {
        if name == ".." {
            cur.pop();
        } else {
            let next = cur.join(&name);
            if !next.starts_with(folder) {
                outside.push(next.clone());
            }
            match std::fs::symlink_metadata(&next) {
                Ok(m) if m.file_type().is_symlink() => {
                    hops += 1;
                    if hops > MAX_HOPS {
                        return Err(format!("{shown} goes round a loop of links"));
                    }
                    let target = std::fs::read_link(&next).map_err(|e| format!("{shown}: {e}"))?;
                    if target.is_absolute() {
                        cur = PathBuf::from("/");
                    }
                    // The target's names come first, read from where the link sits.
                    for c in target.components().rev() {
                        match c {
                            Component::Normal(n) => queue.push_front(n.to_owned()),
                            Component::ParentDir => queue.push_front("..".into()),
                            _ => {}
                        }
                    }
                    continue;
                }
                Ok(_) => cur = next,
                Err(_) if queue.is_empty() => cur = next,
                Err(_) => return Err(format!("no folder for {shown}")),
            }
        }
        if !cur.starts_with(folder) {
            outside.push(cur.clone());
        }
    }
    if outside.is_empty() && cur.starts_with(folder) {
        return Ok(cur);
    }
    // It left the folder: only through a link, with no `..` (rule 1).
    if dotdot || hops == 0 {
        return Err(format!("{shown} is outside the folder"));
    }
    // Under home, and nothing hidden, everywhere it passed (rules 2 and 3).
    if let Some(bad) = outside.iter().find(|p| !roots.allows(p) && !roots.above_a_root(p)) {
        return Err(if has_hidden(bad) {
            format!("{shown} leads through a hidden folder")
        } else {
            format!("{shown} leads outside the home folder")
        });
    }
    if !cur.starts_with(folder) && !roots.allows(&cur) {
        return Err(format!("{shown} leads outside the home folder"));
    }
    Ok(cur)
}

/// An absolute path anywhere on the machine (turn 48: `@/…` and `@~/…`), resolved by hand as
/// `resolve` does: no `..`, and every place it passes (link names and targets included) is under a
/// home root with nothing hidden below it (rules 2 and 3), or a folder above a root on the way down
/// to one (`/`, `/mnt`). The real path it names; it must exist.
pub fn resolve_abs(abs: &Path, roots: &Roots) -> Result<PathBuf, String> {
    let shown = abs.display().to_string();
    if !abs.is_absolute() {
        return Err("a full path is needed".into());
    }
    let mut queue: VecDeque<OsString> = VecDeque::new();
    for c in abs.components() {
        match c {
            Component::Normal(n) => queue.push_back(n.to_owned()),
            Component::ParentDir => return Err(format!("{shown}: a path with .. is not followed")),
            _ => {}
        }
    }
    let ok = |p: &Path| roots.allows(p) || roots.above_a_root(p);
    let mut cur = PathBuf::from("/");
    let mut hops = 0usize;
    while let Some(name) = queue.pop_front() {
        if name == ".." {
            cur.pop();
            if !ok(&cur) {
                return Err(format!("{shown} leads outside the home folder"));
            }
            continue;
        }
        let next = cur.join(&name);
        if !ok(&next) {
            return Err(if has_hidden(&next) { format!("{shown} goes through a hidden folder") } else { format!("{shown} is outside your home folders") });
        }
        match std::fs::symlink_metadata(&next) {
            Ok(m) if m.file_type().is_symlink() => {
                hops += 1;
                if hops > MAX_HOPS {
                    return Err(format!("{shown} goes round a loop of links"));
                }
                let target = std::fs::read_link(&next).map_err(|e| format!("{shown}: {e}"))?;
                if target.is_absolute() {
                    cur = PathBuf::from("/");
                }
                for c in target.components().rev() {
                    match c {
                        Component::Normal(n) => queue.push_front(n.to_owned()),
                        Component::ParentDir => queue.push_front("..".into()),
                        _ => {}
                    }
                }
            }
            Ok(_) => cur = next,
            Err(_) => return Err(format!("no such file or folder: {shown}")),
        }
    }
    Ok(cur)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A home of its own under the temp folder: `home/work/folder` is the chat's folder, `home/shared`
    /// a folder under home, `home/.secret` a hidden one, and `ext` a folder outside home that
    /// `home/Projects` links to (a home root).
    struct Fixture {
        base: PathBuf,
        home: PathBuf,
        folder: PathBuf,
        ext: PathBuf,
        roots: Roots,
    }

    fn fixture(name: &str) -> Fixture {
        let base = std::env::temp_dir().join(format!("pioneer-links-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let base = base.canonicalize().unwrap();
        let home = base.join("home");
        let folder = home.join("work/folder");
        let ext = base.join("ext");
        for d in [folder.join("sub"), home.join("shared/deep"), home.join(".secret"), ext.join("lib")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(folder.join("sub/a.txt"), "a\n").unwrap();
        std::fs::write(home.join("shared/deep/b.txt"), "b\n").unwrap();
        std::fs::write(home.join(".secret/key"), "k\n").unwrap();
        std::fs::write(ext.join("lib/c.txt"), "c\n").unwrap();
        symlink(&ext, home.join("Projects")).unwrap();
        let roots = Roots::of_home(&home);
        Fixture { base, home, folder, ext, roots }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    fn ok(f: &Fixture, rel: &str) -> Result<PathBuf, String> {
        resolve(&f.folder, Path::new(rel), &f.roots)
    }

    #[test]
    fn inside_the_folder_is_as_before() {
        let f = fixture("inside");
        assert_eq!(ok(&f, "sub/a.txt").unwrap(), f.folder.join("sub/a.txt"));
        assert_eq!(ok(&f, "sub/../sub/a.txt").unwrap(), f.folder.join("sub/a.txt"), "`..` that stays inside is fine");
        assert_eq!(ok(&f, "sub/new.txt").unwrap(), f.folder.join("sub/new.txt"), "a new file");
        assert!(ok(&f, "nope/new.txt").is_err(), "its folder must exist");
        assert!(ok(&f, "/etc/passwd").is_err());
        assert!(ok(&f, "").is_err());
    }

    #[test]
    fn rule_1_no_dotdot_once_a_link_leads_out() {
        let f = fixture("dotdot");
        symlink(f.home.join("shared"), f.folder.join("skills")).unwrap();
        assert!(ok(&f, "skills/deep/b.txt").is_ok());
        // Hostile: `skills/..` is the target's parent (home), not the folder.
        assert!(ok(&f, "skills/../shared/deep/b.txt").is_err());
        assert!(ok(&f, "skills/deep/../deep/b.txt").is_err(), "no `..` at all once out");
        // Spelling alone never climbs out.
        assert!(ok(&f, "../../shared/deep/b.txt").is_err());
    }

    #[test]
    fn rule_2_only_under_home_and_its_own_linked_folders() {
        let f = fixture("home");
        // ~/Projects links outside home to the owner's folder: a root.
        assert!(f.roots.roots.contains(&f.ext.canonicalize().unwrap()));
        symlink(f.home.join("Projects/lib"), f.folder.join("lib")).unwrap();
        assert_eq!(ok(&f, "lib/c.txt").unwrap(), f.ext.join("lib/c.txt"));
        // Hostile: a link straight out of home.
        let out = f.base.join("outside");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("s.txt"), "s\n").unwrap();
        symlink(&out, f.folder.join("elsewhere")).unwrap();
        assert!(ok(&f, "elsewhere/s.txt").is_err());
        symlink("/etc", f.folder.join("etc")).unwrap();
        assert!(ok(&f, "etc/hostname").is_err());
        symlink("/", f.folder.join("slash")).unwrap();
        assert!(ok(&f, "slash").is_err(), "a link to / itself");
        // Hostile: links in home that would widen the roots are not roots.
        symlink("/", f.home.join("root")).unwrap();
        symlink("/etc", f.home.join("etc")).unwrap();
        symlink(f.home.join("shared"), f.home.join("inner")).unwrap();
        symlink(&out, f.home.join(".hidden-out")).unwrap();
        let r = Roots::of_home(&f.home);
        assert_eq!(r.roots, vec![f.home.clone(), f.ext.clone()], "/, /etc (another owner), a folder under home and a hidden link are not roots");
        // Hostile: a hop out of home on the way to an allowed place.
        symlink(format!("{}/../ext/lib", out.display()), f.folder.join("detour")).unwrap();
        assert!(ok(&f, "detour/c.txt").is_err());
    }

    #[test]
    fn rule_3_never_through_a_hidden_folder() {
        let f = fixture("hidden");
        symlink(f.home.join(".secret"), f.folder.join("keys")).unwrap();
        assert!(ok(&f, "keys/key").is_err(), "a link into a hidden folder");
        symlink(&f.home, f.folder.join("up")).unwrap();
        assert!(ok(&f, "up/shared/deep/b.txt").is_ok());
        assert!(ok(&f, "up/.secret/key").is_err(), "a hidden folder below a linked one");
        // Hostile: an allowed end reached through a hidden folder on the way.
        symlink(f.home.join("shared"), f.home.join(".secret/via")).unwrap();
        symlink(f.home.join(".secret/via"), f.folder.join("sneaky")).unwrap();
        assert!(ok(&f, "sneaky/deep/b.txt").is_err());
        // Hostile: a hidden link name outside the folder.
        symlink(f.home.join("shared"), f.home.join("shared/.alias")).unwrap();
        symlink(f.home.join("shared/.alias"), f.folder.join("alias")).unwrap();
        assert!(ok(&f, "alias/deep/b.txt").is_err());
        // Hidden names inside the folder itself are the folder's own.
        std::fs::write(f.folder.join(".env.example"), "x\n").unwrap();
        assert!(ok(&f, ".env.example").is_ok());
    }

    #[test]
    fn both_doors_keep_every_rule() {
        let f = fixture("doors");
        symlink(f.home.join("shared"), f.folder.join("skills")).unwrap();
        symlink(f.base.join("outside"), f.folder.join("elsewhere")).unwrap();
        std::fs::create_dir_all(f.base.join("outside")).unwrap();
        std::fs::write(f.base.join("outside/s.txt"), "s\n").unwrap();
        symlink(f.home.join(".secret"), f.folder.join("keys")).unwrap();
        symlink(f.folder.join("loop2"), f.folder.join("loop1")).unwrap();
        symlink(f.folder.join("loop1"), f.folder.join("loop2")).unwrap();
        let git = |rel: &str| crate::git::inside_with(&f.folder, rel, &f.roots);
        let files = |rel: &str| crate::files::resolve_with(&f.folder, rel, &f.roots);
        // Allowed through a link, by both.
        assert!(git("skills/deep/b.txt").is_ok());
        assert_eq!(files("skills/deep/b.txt").map(|r| r.0), Some("skills/deep/b.txt".into()));
        let abs = f.folder.join("skills/deep/b.txt");
        assert_eq!(files(abs.to_str().unwrap()).map(|r| r.0), Some("skills/deep/b.txt".into()), "absolute, spelled through the folder");
        // Each rule's hostile case, refused by both.
        for hostile in ["skills/../shared/deep/b.txt", "elsewhere/s.txt", "keys/key", "loop1/x"] {
            assert!(git(hostile).is_err(), "git::inside let {hostile} through");
            assert!(files(hostile).is_none(), "files::resolve let {hostile} through");
        }
        assert!(files(f.home.join(".secret/key").to_str().unwrap()).is_none(), "an absolute path elsewhere");
        assert!(files("../../shared/deep/b.txt").is_none());
    }

    #[test]
    fn a_repo_lists_through_its_links_to_folders() {
        let f = fixture("tree");
        let run = |args: &[&str]| {
            std::process::Command::new("git").arg("-C").arg(&f.folder).args(args).output().unwrap()
        };
        run(&["init", "-q"]);
        symlink(f.home.join("Projects/lib"), f.folder.join("lib")).unwrap();
        symlink(f.home.join(".secret"), f.folder.join("keys")).unwrap();
        symlink(&f.folder, f.folder.join("sub/again")).unwrap();
        // Relative symlink inside the folder: `skills/the-loop` → `../.claude/skills/the-loop`.
        std::fs::create_dir_all(f.folder.join(".claude/skills/the-loop")).unwrap();
        std::fs::write(f.folder.join(".claude/skills/the-loop/SKILL.md"), "s\n").unwrap();
        std::fs::create_dir_all(f.folder.join("skills")).unwrap();
        symlink("../.claude/skills/the-loop", f.folder.join("skills/the-loop")).unwrap();
        run(&["add", "-A"]);
        run(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"]);
        // The Code view's tree, a level at a time: through links where the rules allow.
        let names = |dir: &str| crate::tree::level(&f.folder, dir, &f.roots).unwrap().into_iter().map(|e| e.name).collect::<Vec<_>>();
        assert!(names("sub").contains(&"a.txt".to_owned()));
        assert!(names("lib").contains(&"c.txt".to_owned()), "a linked folder is listed through");
        assert!(names("skills/the-loop").contains(&"SKILL.md".to_owned()), "a link to a folder inside it too");
        assert!(!names("").contains(&"keys".to_owned()), "a hidden one is not");
        // The search visits each real folder once: a loop back finds nothing twice.
        let mut s = crate::tree::Search::new(&f.folder, "a.txt", f.roots.clone());
        let mut found = Vec::new();
        while !s.done {
            found.extend(s.step(std::time::Duration::from_millis(50)));
        }
        assert_eq!(found.iter().filter(|p| p.ends_with("a.txt")).count(), 1, "{found:?}");
    }

    #[test]
    fn rule_4_loops_end() {
        let f = fixture("loops");
        // Hostile: two links naming each other, and one naming itself.
        symlink(f.folder.join("b"), f.folder.join("a")).unwrap();
        symlink(f.folder.join("a"), f.folder.join("b")).unwrap();
        symlink(f.folder.join("me"), f.folder.join("me")).unwrap();
        assert!(ok(&f, "a/x").unwrap_err().contains("loop"));
        assert!(ok(&f, "me").unwrap_err().contains("loop"));
        // A folder linking back up to itself: the walk lists each real folder once.
        symlink(&f.folder, f.folder.join("sub/again")).unwrap();
        symlink(f.home.join("shared"), f.folder.join("skills")).unwrap();
        symlink(f.home.join("shared"), f.folder.join("skills2")).unwrap();
        let mut s = crate::tree::Search::new(&f.folder, ".txt", f.roots.clone());
        let mut out = Vec::new();
        while !s.done {
            out.extend(s.step(std::time::Duration::from_millis(50)));
        }
        assert!(out.contains(&"sub/a.txt".to_owned()), "{out:?}");
        assert!(out.contains(&"skills/deep/b.txt".to_owned()), "{out:?}");
        assert!(!out.iter().any(|p| p.starts_with("sub/again/")), "{out:?}");
        assert_eq!(out.iter().filter(|p| p.ends_with("deep/b.txt")).count(), 1, "{out:?}");
    }
}
