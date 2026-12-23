//! The Code view's file tree, one folder level at a time (a Code view on
//! Large folders used to list only their first big directory, because the whole tree was listed in one go and
//! cut at 5,000 files). Nothing here lists a whole tree and nothing is capped:
//!
//! - [`level`]: one folder's entries, folders first, then files, by name; through links only where
//!   `links`' rules let them lead. Inside a git repository everything shows, and what git ignores is
//!  marked `ignored` (the page dims it, as VS Code does;: his ignored `assets/` was
//!   invisible); outside one, hidden names, `target` and `node_modules` are left out, as the plain walk
//!   did. `.git` never shows.
//! - [`Search`]: names matching a filter across the whole tree, found a slice at a time, so the page
//!   shows them as they come; it keeps its own place between slices and stops only when done or
//!   when the page moves on. A repository is read through `git ls-files` (one call for what it keeps,
//!   one for what it ignores); an ignored folder is walked, except the build and dependency folders in
//!   [`HEAVY`] (found by name, never looked into); other folders are walked; a real folder is visited
//!   once, so loops end.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use wire::PathEntry;

use crate::links::{Roots, resolve};

fn plain_skip(name: &str) -> bool {
    name.starts_with('.') || name == "target" || name == "node_modules"
}

fn has_dot_segment(rel: &str) -> bool {
    rel.split('/').any(|seg| seg.starts_with('.'))
}

fn has_dot_git_component(p: &Path) -> bool {
    p.components().any(|c| matches!(c, std::path::Component::Normal(n) if n == ".git"))
}

/// Build and dependency folders the filter's search never looks into when git ignores them (the
/// owner). They still show in the tree, dimmed, and open by hand. The one list.
pub const HEAVY: &[&str] = &["target", "node_modules", ".venv", "__pycache__", "dist", ".deps"];

fn heavy(name: &str) -> bool {
    HEAVY.contains(&name)
}

/// The top of the git repository `dir` is in, if it is in one.
fn repo_top(dir: &Path) -> Option<PathBuf> {
    let out = crate::git::hardened_git(dir)
        .args(["rev-parse", "--show-toplevel"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    out.status.success().then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}

/// Whether `dir` is a folder git keeps: in a repository, and not itself ignored there (the search
/// walks an ignored one).
fn kept_by_git(dir: &Path) -> bool {
    repo_top(dir).is_some()
        && !crate::git::hardened_git(dir)
            .args(["check-ignore", "-q", "."])
            .env("GIT_OPTIONAL_LOCKS", "0")
            .status()
            .is_ok_and(|s| s.success())
}

/// Of `names` in `dir` (folders ending in `/`), the ones git ignores there.
fn ignored(dir: &Path, names: &[String]) -> HashSet<String> {
    use std::io::Write;
    if names.is_empty() {
        return HashSet::new();
    }
    let Ok(mut child) = crate::git::hardened_git(dir)
        .args(["check-ignore", "--stdin"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return HashSet::new();
    };
    // Written from its own thread: git answers as it reads, and a big folder's answer fills the pipe
    // before all the names are in (25,000 names stood still).
    let writer = child.stdin.take().map(|mut input| {
        let text = names.join("\n") + "\n";
        std::thread::spawn(move || {
            let _ = input.write_all(text.as_bytes());
        })
    });
    let out = child.wait_with_output().map(|o| o.stdout).unwrap_or_default();
    if let Some(w) = writer {
        let _ = w.join();
    }
    String::from_utf8_lossy(&out).lines().map(|l| l.trim_end_matches('/').to_owned()).collect()
}

/// One folder of the tree: `dir` relative to `folder` ("" for the folder itself), its entries,
/// folders first, then files, by name.
pub fn level(folder: &Path, dir: &str, roots: &Roots) -> Result<Vec<PathEntry>, String> {
    level_with(folder, dir, roots, None)
}

/// Like [`level`], with explicit `show_hidden` override when `file-browser-improvements` is ON:
/// - `None`: legacy behavior (dotfiles visible inside git repos, `plain_skip` outside git repos).
/// - `Some(true)`: show dotfiles/dotfolders everywhere (`.git` always excluded); non-git `target`/`node_modules` shown dimmed (`ignored: true`).
/// - `Some(false)`: hide all dot-prefixed entries everywhere (and `target`/`node_modules` outside git repos).
pub fn level_with(folder: &Path, dir: &str, roots: &Roots, show_hidden: Option<bool>) -> Result<Vec<PathEntry>, String> {
    let dir = dir.trim_matches('/');
    let real = if dir.is_empty() { folder.to_path_buf() } else { resolve(folder, Path::new(dir), roots)? };
    if !real.is_dir() {
        return Err(format!("{dir} is not a folder"));
    }
    let in_repo = repo_top(&real).is_some();
    let mut out = Vec::new();
    for e in std::fs::read_dir(&real).map_err(|e| e.to_string())?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        match show_hidden {
            None => {
                if !in_repo && plain_skip(&name) {
                    continue;
                }
            }
            Some(false) => {
                if name.starts_with('.') || (!in_repo && plain_skip(&name)) {
                    continue;
                }
            }
            Some(true) => {}
        }
        let rel = if dir.is_empty() { name.clone() } else { format!("{dir}/{name}") };
        let t = e.file_type().ok();
        let (is_dir, size) = if t.is_some_and(|t| t.is_symlink()) {
            match resolve(folder, Path::new(&rel), roots) {
                Ok(r) if r.is_dir() => (true, 0),
                Ok(r) if r.is_file() => (false, std::fs::metadata(&r).map(|m| m.len()).unwrap_or(0)),
                _ => continue,
            }
        } else {
            (t.is_some_and(|t| t.is_dir()), e.metadata().map(|m| m.len()).unwrap_or(0))
        };
        let non_git_dim = !in_repo && show_hidden == Some(true) && (name == "target" || name == "node_modules");
        out.push(PathEntry { name, dir: is_dir, size: if is_dir { 0 } else { size }, ignored: non_git_dim });
    }
    // In a repository nothing is left out: what git ignores is marked (inside an ignored folder, all
    // of it but what git tracks there).
    if in_repo {
        let asked: Vec<String> = out.iter().map(|e| if e.dir { format!("{}/", e.name) } else { e.name.clone() }).collect();
        let dim = ignored(&real, &asked);
        for e in &mut out {
            e.ignored = dim.contains(&e.name);
        }
    }
    out.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

/// Create one new subfolder `name` inside `parent` (relative to `folder`, "" for root) (`file-browser-improvements`).
pub fn create_dir(folder: &Path, parent: &str, name: &str, roots: &Roots) -> Result<String, String> {
    crate::discover::validate_dir_name(name)?;
    if name == ".git" {
        return Err("Cannot create a .git folder".into());
    }
    let parent = parent.trim_matches('/');
    let parent_real = if parent.is_empty() {
        folder.to_path_buf()
    } else {
        resolve(folder, Path::new(parent), roots)?
    };
    if !parent_real.is_dir() {
        return Err(format!("{parent} is not a folder"));
    }
    if has_dot_git_component(&parent_real) {
        return Err("Cannot create folders inside .git".into());
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
    let home_real = crate::sandbox::resolve_path_strict(&home);
    if parent_real != home && parent_real != home_real && crate::discover::is_protected_secret_dir(&parent_real, &home_real).is_some() {
        return Err("Cannot create folders inside a protected credential directory".into());
    }
    let target_real = parent_real.join(name);
    if crate::sandbox::is_kernel_excluded_secret_root(&target_real, &home_real).is_some()
        || crate::sandbox::is_sensitive_file_carveout(&target_real, &home_real).is_some()
    {
        return Err("Cannot create a protected credential or system-key folder".into());
    }
    if std::fs::symlink_metadata(&target_real).is_ok() {
        return Err(format!("A folder or file named '{name}' already exists"));
    }
    std::fs::create_dir(&target_real).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => format!("A folder or file named '{name}' already exists"),
        std::io::ErrorKind::PermissionDenied => "Permission denied creating folder here".into(),
        _ => format!("Could not create folder: {e}"),
    })?;
    Ok(if parent.is_empty() { name.to_owned() } else { format!("{parent}/{name}") })
}

/// What the search has still to visit: a folder, a folder git ignores (all of it is), or a kept
/// folder's ignored list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Visit {
    Folder,
    Ignored,
    LeftOut,
}

/// A search for names across a folder's whole tree, done a slice at a time.
pub struct Search {
    folder: PathBuf,
    roots: Roots,
    query: String,
    pub show_hidden: Option<bool>,
    /// What is still to visit (folders relative to `folder`).
    stack: Vec<(String, Visit)>,
    /// Real folders visited (a folder is visited once, so loops end).
    seen: HashSet<PathBuf>,
    /// Matches already given (a path is given once).
    given: HashSet<String>,
    /// Matches git ignores (the page dims them).
    pub dim: HashSet<String>,
    pub scanned: u64,
    pub done: bool,
    pub touched: Instant,
}

impl Search {
    pub fn new(folder: &Path, query: &str, roots: Roots) -> Self {
        Self::new_with(folder, query, roots, None)
    }

    pub fn new_with(folder: &Path, query: &str, roots: Roots, show_hidden: Option<bool>) -> Self {
        Self {
            folder: folder.to_path_buf(),
            roots,
            query: query.trim().to_lowercase(),
            show_hidden,
            // A folder opened inside an ignored one is all ignored.
            stack: vec![(String::new(), if repo_top(folder).is_some() && !kept_by_git(folder) { Visit::Ignored } else { Visit::Folder })],
            seen: HashSet::new(),
            given: HashSet::new(),
            dim: HashSet::new(),
            scanned: 0,
            done: false,
            touched: Instant::now(),
        }
    }

    fn hit(&mut self, path: String, out: &mut Vec<String>) {
        if self.given.insert(path.clone()) {
            out.push(path);
        }
    }

    fn hit_dim(&mut self, path: String, out: &mut Vec<String>) {
        self.dim.insert(path.clone());
        self.hit(path, out);
    }

    /// Matches found within about `budget` (paths relative to the folder; a folder ends in `/`).
    pub fn step(&mut self, budget: Duration) -> Vec<String> {
        let start = Instant::now();
        self.touched = start;
        let mut out = Vec::new();
        while let Some((rel, visit)) = self.stack.pop() {
            let real = if rel.is_empty() { Ok(self.folder.clone()) } else { resolve(&self.folder, Path::new(&rel), &self.roots) };
            let Ok(real) = real else { continue };
            let prefix = |p: &str| if rel.is_empty() { p.to_owned() } else { format!("{rel}/{p}") };
            // What git ignores in a kept folder, asked after what it keeps there (a big repository's
            // ignored list takes seconds; the kept matches show first): an ignored folder is one entry,
            // walked next unless it is heavy.
            if visit == Visit::LeftOut {
            let left_out = crate::git::hardened_git(&real)
                .args(["ls-files", "--others", "--ignored", "--exclude-standard", "--directory", "-z"])
                .env("GIT_OPTIONAL_LOCKS", "0")
                .output();
            let left_out = left_out.ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
            for p in left_out.split('\0').filter(|p| !p.is_empty()) {
                let is_dir = p.ends_with('/');
                let p = p.trim_end_matches('/');
                if self.show_hidden == Some(false) && has_dot_segment(p) {
                    continue;
                }
                let linked_dir = !is_dir
                    && std::fs::symlink_metadata(real.join(p)).is_ok_and(|m| m.file_type().is_symlink())
                    && resolve(&self.folder, Path::new(&prefix(p)), &self.roots).is_ok_and(|r| r.is_dir());
                let parts: Vec<&str> = p.split('/').collect();
                let last = parts.len() - 1;
                // The folders it sits in are kept ones (found as folders); it is ignored.
                for (i, part) in parts[..last].iter().enumerate() {
                    if part.to_lowercase().contains(&self.query) {
                        let d = prefix(&format!("{}/", parts[..=i].join("/")));
                        self.hit(d, &mut out);
                    }
                }
                let name = parts[last];
                if name.to_lowercase().contains(&self.query) {
                    let path = if is_dir || linked_dir { prefix(&format!("{p}/")) } else { prefix(p) };
                    self.hit_dim(path, &mut out);
                }
                if (is_dir || linked_dir) && !heavy(name) {
                    self.stack.push((prefix(p), Visit::Ignored));
                }
            }
                if start.elapsed() >= budget {
                    return out;
                }
                continue;
            }
            if !self.seen.insert(real.clone()) {
                continue;
            }
            self.scanned += 1;
            // A folder in a repository: git lists all it keeps in one call. A repository's own top
            // inside an ignored folder starts again.
            let ignored_here = visit == Visit::Ignored && !real.join(".git").exists();
            if !ignored_here && kept_by_git(&real) {
                let listed = crate::git::hardened_git(&real)
                    .args(["ls-files", "--cached", "--others", "--exclude-standard", "-z"])
                    .env("GIT_OPTIONAL_LOCKS", "0")
                    .output();
                if let Some(o) = listed.ok().filter(|o| o.status.success()) {
                    let text = String::from_utf8_lossy(&o.stdout).into_owned();
                    let mut dirs_hit: Vec<String> = Vec::new();
                    self.stack.push((rel.clone(), Visit::LeftOut));
                    for p in text.split('\0').filter(|p| !p.is_empty()) {
                        if self.show_hidden == Some(false) && has_dot_segment(p) {
                            continue;
                        }
                        // A link to a folder is one entry to git: a folder here, walked on its own,
                        // under the rules.
                        let full = real.join(p);
                        let linked_dir = std::fs::symlink_metadata(&full).is_ok_and(|m| m.file_type().is_symlink())
                            && resolve(&self.folder, Path::new(&prefix(p)), &self.roots).is_ok_and(|r| r.is_dir());
                        let parts: Vec<&str> = p.split('/').collect();
                        for (i, part) in parts.iter().enumerate() {
                            if part.to_lowercase().contains(&self.query) {
                                let sub = parts[..=i].join("/");
                                if i + 1 < parts.len() || linked_dir {
                                    dirs_hit.push(prefix(&format!("{sub}/")));
                                } else {
                                    let path = prefix(&sub);
                                    self.hit(path, &mut out);
                                }
                            }
                        }
                        if linked_dir {
                            self.stack.push((prefix(p), Visit::Folder));
                        }
                    }
                    for d in dirs_hit {
                        self.hit(d, &mut out);
                    }
                    if start.elapsed() >= budget {
                        return out;
                    }
                    continue;
                }
            }
            let Ok(rd) = std::fs::read_dir(&real) else { continue };
            let mut names: Vec<(String, bool, bool)> = rd
                .flatten()
                .map(|e| {
                    let t = e.file_type().ok();
                    (e.file_name().to_string_lossy().into_owned(), t.is_some_and(|t| t.is_dir()), t.is_some_and(|t| t.is_symlink()))
                })
                .collect();
            names.sort();
            let mut dirs = Vec::new();
            for (name, is_dir, is_link) in names {
                if name == ".git" {
                    continue;
                }
                match self.show_hidden {
                    None => {
                        if !ignored_here && plain_skip(&name) {
                            continue;
                        }
                    }
                    Some(false) => {
                        if name.starts_with('.') || (!ignored_here && plain_skip(&name)) {
                            continue;
                        }
                    }
                    Some(true) => {}
                }
                let child = prefix(&name);
                let dir_now = is_dir || (is_link && resolve(&self.folder, Path::new(&child), &self.roots).is_ok_and(|r| r.is_dir()));
                let file_now = !dir_now && (!is_link || resolve(&self.folder, Path::new(&child), &self.roots).is_ok_and(|r| r.is_file()));
                if name.to_lowercase().contains(&self.query) && (dir_now || file_now) {
                    let path = if dir_now { format!("{child}/") } else { child.clone() };
                    let dim_hit = ignored_here || (self.show_hidden == Some(true) && heavy(&name));
                    if dim_hit { self.hit_dim(path, &mut out) } else { self.hit(path, &mut out) }
                }
                let skip_recurse = match self.show_hidden {
                    Some(true) => heavy(&name),
                    _ => ignored_here && heavy(&name),
                };
                if dir_now && !skip_recurse {
                    dirs.push(child);
                }
            }
            // Depth first, in name order.
            let v = if ignored_here { Visit::Ignored } else { Visit::Folder };
            self.stack.extend(dirs.into_iter().rev().map(|d| (d, v)));
            if start.elapsed() >= budget {
                return out;
            }
        }
        self.done = true;
        out
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use super::*;

    /// A folder whose first subfolder is big: every top-level folder still lists, and a search finds
    /// a file in a folder after the big one.
    #[test]
    fn a_big_first_folder_hides_nothing() {
        let base = std::env::temp_dir().join(format!("tree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let big = base.join("aaa-big");
        std::fs::create_dir_all(&big).unwrap();
        for i in 0..6000 {
            std::fs::write(big.join(format!("f{i}.txt")), "x").unwrap();
        }
        std::fs::create_dir_all(base.join("zzz-after/inner")).unwrap();
        std::fs::write(base.join("zzz-after/inner/needle-file.rs"), "x").unwrap();
        std::fs::create_dir_all(base.join(".hidden")).unwrap();
        std::fs::write(base.join("top.md"), "x").unwrap();
        let roots = Roots { roots: vec![base.clone()] };
        let top = level(&base, "", &roots).unwrap();
        assert_eq!(top.iter().map(|e| (e.name.as_str(), e.dir)).collect::<Vec<_>>(), vec![("aaa-big", true), ("zzz-after", true), ("top.md", false)]);
        assert_eq!(level(&base, "zzz-after", &roots).unwrap()[0].name, "inner");
        assert_eq!(level(&base, "aaa-big", &roots).unwrap().len(), 6000);
        let mut s = Search::new(&base, "NEEDLE", roots);
        let mut found = Vec::new();
        while !s.done {
            found.extend(s.step(Duration::from_millis(5)));
        }
        assert_eq!(found, vec!["zzz-after/inner/needle-file.rs".to_string()]);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// What git ignores shows, marked: `/assets/` and `target/` list, dimmed; `.git` never;
    /// the search finds a file in `assets/` and not one inside `target/` (heavy), though it finds
    /// `target/` itself by name.
    #[test]
    fn ignored_shows_dimmed_and_heavy_folders_are_not_searched() {
        let base = std::env::temp_dir().join(format!("tree-ign-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for d in ["assets/sub", "target/debug", "src"] {
            std::fs::create_dir_all(base.join(d)).unwrap();
        }
        std::fs::write(base.join(".gitignore"), "/assets/\ntarget/\n*.log\n").unwrap();
        std::fs::write(base.join("assets/pic-needle.png"), "x").unwrap();
        std::fs::write(base.join("assets/sub/deep-needle.txt"), "x").unwrap();
        std::fs::write(base.join("target/debug/build-needle.rs"), "x").unwrap();
        std::fs::write(base.join("src/main-needle.rs"), "x").unwrap();
        std::fs::write(base.join("run-needle.log"), "x").unwrap();
        // A big ignored folder: git's answer for it is more than a pipe holds.
        std::fs::create_dir_all(base.join("target/many")).unwrap();
        for i in 0..6000 {
            std::fs::write(base.join(format!("target/many/file-with-a-long-name-{i:05}.o")), "x").unwrap();
        }
        let git = |a: &[&str]| assert!(Command::new("git").arg("-C").arg(&base).args(a).status().unwrap().success());
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"]);
        let roots = Roots { roots: vec![base.clone()] };
        let top: Vec<(String, bool, bool)> = level(&base, "", &roots).unwrap().into_iter().map(|e| (e.name, e.dir, e.ignored)).collect();
        let want: Vec<(String, bool, bool)> = [("assets", true, true), ("src", true, false), ("target", true, true), (".gitignore", false, false), ("run-needle.log", false, true)]
            .into_iter().map(|(n, d, i)| (n.to_owned(), d, i)).collect();
        assert_eq!(top, want);
        let inside: Vec<(String, bool)> = level(&base, "assets", &roots).unwrap().into_iter().map(|e| (e.name, e.ignored)).collect();
        assert_eq!(inside, vec![("sub".to_owned(), true), ("pic-needle.png".to_owned(), true)]);
        assert!(level(&base, "target/debug", &roots).unwrap().iter().all(|e| e.ignored));
        let many = level(&base, "target/many", &roots).unwrap();
        assert!(many.len() == 6000 && many.iter().all(|e| e.ignored));
        assert!(level(&base, "src", &roots).unwrap().iter().all(|e| !e.ignored));
        let mut s = Search::new(&base, "needle", roots.clone());
        let mut found = Vec::new();
        while !s.done {
            found.extend(s.step(Duration::from_millis(5)));
        }
        found.sort();
        assert_eq!(found, vec!["assets/pic-needle.png", "assets/sub/deep-needle.txt", "run-needle.log", "src/main-needle.rs"]);
        let mut dim: Vec<&String> = s.dim.iter().collect();
        dim.sort();
        assert_eq!(dim, vec!["assets/pic-needle.png", "assets/sub/deep-needle.txt", "run-needle.log"]);
        let mut s = Search::new(&base, "target", roots.clone());
        let mut found = Vec::new();
        while !s.done {
            found.extend(s.step(Duration::from_millis(5)));
        }
        assert_eq!(found, vec!["target/"]);
        let mut s = Search::new(&base, "git", roots);
        let mut found = Vec::new();
        while !s.done {
            found.extend(s.step(Duration::from_millis(5)));
        }
        assert_eq!(found, vec![".gitignore"], "never .git");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn show_hidden_toggle_and_create_dir_work_across_git_and_non_git() {
        let base = std::env::temp_dir().join(format!("tree-hidden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        // 1. Non-git folder: show_hidden=false skips dotfiles/target; show_hidden=true shows them (target dimmed, never recursed in Search).
        let plain = base.join("plain");
        std::fs::create_dir_all(plain.join(".agents")).unwrap();
        std::fs::write(plain.join(".agents/skill-needle.md"), "x").unwrap();
        std::fs::create_dir_all(plain.join("target/debug")).unwrap();
        std::fs::write(plain.join("target/debug/target-needle.rs"), "x").unwrap();
        std::fs::create_dir_all(plain.join("src")).unwrap();
        std::fs::write(plain.join("src/app-needle.rs"), "x").unwrap();
        let roots_plain = Roots { roots: vec![plain.clone()] };

        let off_names: Vec<_> = level_with(&plain, "", &roots_plain, Some(false)).unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(off_names, vec!["src"]);

        let on_entries = level_with(&plain, "", &roots_plain, Some(true)).unwrap();
        let on_names: Vec<_> = on_entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(on_names, vec![".agents", "src", "target"]);
        assert!(on_entries.iter().find(|e| e.name == "target").unwrap().ignored);
        assert!(!on_entries.iter().find(|e| e.name == ".agents").unwrap().ignored);

        // Non-git Search with show_hidden=true finds .agents/skill-needle.md and target/ by name, never recurses into target/debug.
        let mut s_on = Search::new_with(&plain, "needle", roots_plain.clone(), Some(true));
        let mut found_on = Vec::new();
        while !s_on.done {
            found_on.extend(s_on.step(Duration::from_millis(5)));
        }
        found_on.sort();
        assert_eq!(found_on, vec![".agents/skill-needle.md", "src/app-needle.rs"]);

        let mut s_tgt = Search::new_with(&plain, "target", roots_plain.clone(), Some(true));
        let mut found_tgt = Vec::new();
        while !s_tgt.done {
            found_tgt.extend(s_tgt.step(Duration::from_millis(5)));
        }
        assert_eq!(found_tgt, vec!["target/"]);
        assert!(s_tgt.dim.contains("target/"));

        // Non-git Search with show_hidden=false skips .agents and target completely.
        let mut s_off = Search::new_with(&plain, "needle", roots_plain.clone(), Some(false));
        let mut found_off = Vec::new();
        while !s_off.done {
            found_off.extend(s_off.step(Duration::from_millis(5)));
        }
        assert_eq!(found_off, vec!["src/app-needle.rs"]);

        // 2. Git repo: show_hidden=false filters whole-path dot segments (.github/workflows/ci-needle.yml, .env-needle, src/.hidden/nested-needle.rs).
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
        std::fs::create_dir_all(repo.join("src/.hidden")).unwrap();
        std::fs::write(repo.join(".gitignore"), "*.log\n.env*\n").unwrap();
        std::fs::write(repo.join(".github/workflows/ci-needle.yml"), "x").unwrap();
        std::fs::write(repo.join("src/.hidden/nested-needle.rs"), "x").unwrap();
        std::fs::write(repo.join(".env-needle"), "x").unwrap();
        std::fs::write(repo.join("src/main-needle.rs"), "x").unwrap();
        let git = |a: &[&str]| assert!(Command::new("git").arg("-C").arg(&repo).args(a).status().unwrap().success());
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"]);
        let roots_repo = Roots { roots: vec![repo.clone()] };

        let repo_off: Vec<_> = level_with(&repo, "", &roots_repo, Some(false)).unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(repo_off, vec!["src"]);
        let repo_on: Vec<_> = level_with(&repo, "", &roots_repo, Some(true)).unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(repo_on, vec![".github", "src", ".env-needle", ".gitignore"]);

        let mut gs_off = Search::new_with(&repo, "needle", roots_repo.clone(), Some(false));
        let mut gfound_off = Vec::new();
        while !gs_off.done {
            gfound_off.extend(gs_off.step(Duration::from_millis(5)));
        }
        assert_eq!(gfound_off, vec!["src/main-needle.rs"]);

        let mut gs_on = Search::new_with(&repo, "needle", roots_repo.clone(), Some(true));
        let mut gfound_on = Vec::new();
        while !gs_on.done {
            gfound_on.extend(gs_on.step(Duration::from_millis(5)));
        }
        gfound_on.sort();
        assert_eq!(gfound_on, vec![".env-needle", ".github/workflows/ci-needle.yml", "src/.hidden/nested-needle.rs", "src/main-needle.rs"]);

        // 3. tree::create_dir: creates valid dir inside root & subdir, rejects .git, traversal, and duplicates.
        assert_eq!(create_dir(&repo, "", "components", &roots_repo).unwrap(), "components");
        assert_eq!(create_dir(&repo, "components", "forms", &roots_repo).unwrap(), "components/forms");
        assert!(repo.join("components/forms").is_dir());
        assert!(create_dir(&repo, "", "components", &roots_repo).is_err());
        assert!(create_dir(&repo, "", ".git", &roots_repo).is_err());
        assert!(create_dir(&repo, "", "../escape", &roots_repo).is_err());
        assert!(create_dir(&repo, "../..", "escape", &roots_repo).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }
}
