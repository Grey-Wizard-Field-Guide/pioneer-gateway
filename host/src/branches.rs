//! Branches and copies: the branch menu's facts, a repository's copies (git
//! worktrees), and the host's only git writes: switch, new branch, put changes aside and bring them
//! back, and a new copy.
//!
//! The limits live here, not in the page:
//! - nothing is forced: no `--force`, no `-f`, no `reset --hard`, no `clean`;
//! - uncommitted work is never deleted: a switch with changes brings them (git refuses when they
//!   clash) or puts them aside (`git stash push --include-untracked`), and only when asked;
//! - a copy is removed only by `remove_copy` (part 3): never forced, refused with uncommitted files
//!   (git refuses too); a branch is deleted only when ticked and merged (`git branch -d`, which
//!   refuses an unmerged one); nothing else deletes a branch or a copy;
//! - a merge (part 3) goes only into the branch named, in the folder where it is checked out, only
//!   when that folder is clean; a conflict is undone (`merge --abort`), the folder as before;
//! - only what `git worktree list` reports counts as a copy (the stores beside them are not);
//! - switching is refused while an agent works in that folder (the caller checks; `Busy`).
//!
//! Errors the page acts on start with a word and a colon: `uncommitted:<n>`, `clash:<git's words>`,
//! `in-copy:<path>`, `working:<agent>\x1f<chat>\x1f<session>`, `exists:<what>`.

use std::path::{Path, PathBuf};

use wire::{BranchMenu, BranchRow, CopyRow, FinishInfo, MergeDone, NewCopy, RemoveDone, RepoCopies, SizedPath, StashRow, SwitchDone};

/// The words a stash made here carries: which branch it was put aside on.
pub const STASH_MARK: &str = "pioneer-chat: put aside on ";

fn run(folder: &Path, args: &[&str], read_only: bool) -> Result<String, String> {
    let filter_overrides = if args.first() == Some(&"config") {
        Vec::new()
    } else {
        crate::git::repo_filter_disable_args(folder)
    };
    let mut c = crate::git::hardened_git(folder);
    c.args(&filter_overrides).args(args);
    if read_only {
        c.env("GIT_OPTIONAL_LOCKS", "0");
    }
    // Never launch an interactive editor on host-side git operations.
    c.env("GIT_EDITOR", "true");
    // Because `hardened_git` isolates `GIT_CONFIG_GLOBAL=/dev/null`, stash/merge writes need an
    // author/committer identity if the repository's own `.git/config` does not set one.
    if !read_only && matches!(args.first(), Some(&"stash" | &"merge")) {
        ensure_write_identity(&mut c, folder);
    }
    let out = c.output().map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if err.is_empty() { String::from_utf8_lossy(&out.stdout).trim().to_owned() } else { err });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Read `[user]` `name` and `email` from the user's global git config file without invoking git.
fn read_global_git_user() -> (Option<String>, Option<String>) {
    let mut candidates = Vec::new();
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            candidates.push(PathBuf::from(xdg).join("git/config"));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            let h = PathBuf::from(home);
            candidates.push(h.join(".config/git/config"));
            candidates.push(h.join(".gitconfig"));
        }
    }
    let (mut name, mut email) = (None, None);
    for path in candidates {
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let mut in_user = false;
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                in_user = line[1..line.len() - 1].trim().eq_ignore_ascii_case("user");
                continue;
            }
            if !in_user {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let k = k.trim();
                let v = v.trim().trim_matches('"').trim();
                if k.eq_ignore_ascii_case("name") && !v.is_empty() && name.is_none() {
                    name = Some(v.to_owned());
                } else if k.eq_ignore_ascii_case("email") && !v.is_empty() && email.is_none() {
                    email = Some(v.to_owned());
                }
            }
        }
    }
    (name, email)
}

fn ensure_write_identity(c: &mut std::process::Command, folder: &Path) {
    let has_local_name = read(folder, &["config", "--local", "user.name"])
        .is_ok_and(|s| !s.trim().is_empty());
    let has_local_email = read(folder, &["config", "--local", "user.email"])
        .is_ok_and(|s| !s.trim().is_empty());
    if has_local_name && has_local_email {
        return;
    }
    let (g_name, g_email) = read_global_git_user();
    if !has_local_name && std::env::var_os("GIT_AUTHOR_NAME").is_none() {
        let n = g_name.unwrap_or_else(|| "Pioneer".to_owned());
        c.env("GIT_AUTHOR_NAME", &n).env("GIT_COMMITTER_NAME", &n);
    }
    if !has_local_email && std::env::var_os("GIT_AUTHOR_EMAIL").is_none() {
        let e = g_email.unwrap_or_else(|| "pioneer@localhost".to_owned());
        c.env("GIT_AUTHOR_EMAIL", &e).env("GIT_COMMITTER_EMAIL", &e);
    }
}

fn read(folder: &Path, args: &[&str]) -> Result<String, String> {
    run(folder, args, true)
}

/// Refuse any write (switch, checkout, merge, worktree add, stash) if the repository's `local` or
/// `worktree` git config defines custom `filter.*`, `merge.*.driver`, or `diff.*.{textconv,command}`
/// commands that git could execute unsandboxed on the host.
fn refuse_repo_filters(folder: &Path) -> Result<(), String> {
    let keys = crate::git::repo_dangerous_config_keys(folder);
    if !keys.is_empty() {
        return Err(format!(
            "refused: repository defines custom git filter/driver commands in repo config ({})",
            keys.join(", ")
        ));
    }
    Ok(())
}

/// A git write: checked here against the limits before it runs (belt and braces: no caller passes
/// these, and a unit test proves none does).
fn write(folder: &Path, args: &[&str]) -> Result<String, String> {
    if let Some(bad) = args.iter().find(|a| forbidden_arg(a)) {
        return Err(format!("refused: {bad} is never used here"));
    }
    refuse_repo_filters(folder)?;
    run(folder, args, false)
}

fn forbidden_arg(a: &str) -> bool {
    matches!(a, "-f" | "-ff" | "--hard" | "-D" | "--delete" | "-d" | "clean" | "remove" | "prune" | "drop" | "clear" | "--discard-changes")
        || a.starts_with(concat!("--", "force"))
}

/// The folder's own top (`--show-toplevel`).
pub fn top_of(folder: &Path) -> Option<PathBuf> {
    read(folder, &["rev-parse", "--show-toplevel"]).ok().map(|s| PathBuf::from(s.trim()))
}

/// The repository's main folder: the folder of its common `.git` (a copy's leads back to it).
pub fn root_of(folder: &Path) -> Option<PathBuf> {
    let common = read(folder, &["rev-parse", "--path-format=absolute", "--git-common-dir"]).ok()?;
    let common = PathBuf::from(common.trim());
    if common.file_name().is_some_and(|n| n == ".git") {
        common.parent().map(Path::to_path_buf)
    } else {
        // A bare repository has no main folder to work in.
        None
    }
}

/// The main folder this folder is a copy of; `None` for a main folder or no repository.
pub fn copy_of(folder: &Path) -> Option<String> {
    let top = top_of(folder)?;
    let root = root_of(folder)?;
    (canon(&top) != canon(&root)).then(|| root.display().to_string())
}

/// A folder the host doesn't know by itself, accepted when it is (inside) a copy that a known
/// repository's own `git worktree list` reports.
pub fn known_copy(folder: &Path, known: &[String]) -> Option<PathBuf> {
    let f = folder.canonicalize().ok().filter(|f| f.is_dir())?;
    let root = root_of(&f)?;
    let root_c = canon(&root);
    let root_known = known.iter().filter_map(|k| Path::new(k).canonicalize().ok()).any(|k| k == root_c || k.starts_with(&root_c) || root_c.starts_with(&k));
    if !root_known {
        return None;
    }
    worktrees(&root).iter().any(|w| f.starts_with(canon(&w.path))).then_some(f)
}

fn canon(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// One entry of `git worktree list --porcelain`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Worktree {
    pub path: PathBuf,
    pub head: String,
    pub branch: Option<String>,
    pub prunable: bool,
}

pub fn parse_worktrees(text: &str) -> Vec<Worktree> {
    let mut out = vec![];
    for block in text.split("\n\n") {
        let mut w = Worktree::default();
        let mut bare = false;
        for l in block.lines() {
            if let Some(p) = l.strip_prefix("worktree ") {
                w.path = PathBuf::from(p);
            } else if let Some(h) = l.strip_prefix("HEAD ") {
                w.head = h.to_owned();
            } else if let Some(b) = l.strip_prefix("branch ") {
                w.branch = Some(b.trim_start_matches("refs/heads/").to_owned());
            } else if l.starts_with("prunable") {
                w.prunable = true;
            } else if l == "bare" {
                bare = true;
            }
        }
        if !w.path.as_os_str().is_empty() && !bare {
            out.push(w);
        }
    }
    out
}

pub fn worktrees(root: &Path) -> Vec<Worktree> {
    read(root, &["worktree", "list", "--porcelain"]).map(|t| parse_worktrees(&t)).unwrap_or_default()
}

/// Every uncommitted change, untracked files included (an untracked folder is one, as `git status`
/// shows it).
pub fn uncommitted(folder: &Path) -> u32 {
    read(folder, &["status", "--porcelain=v1"]).map(|s| s.lines().filter(|l| l.len() > 3).count() as u32).unwrap_or(0)
}

/// Who made a copy, where an agent keeps the copies it makes itself (step 6: its entry's `copies`; Claude Code's sit
/// under `.claude/worktrees/`).
pub fn made_by(path: &Path) -> Option<String> {
    let p = path.to_string_lossy();
    crate::agent::AGENTS.iter().filter_map(|d| d.copies).find(|c| p.contains(c.under)).map(|c| c.by.to_owned())
}

fn ahead_behind(root: &Path, mine: &str, theirs: &str) -> (u32, u32) {
    read(root, &["rev-list", "--left-right", "--count", &format!("{mine}...{theirs}")])
        .ok()
        .and_then(|s| {
            let mut it = s.split_whitespace().map(|x| x.parse::<u32>().unwrap_or(0));
            Some((it.next()?, it.next()?))
        })
        .unwrap_or((0, 0))
}

/// A repository's copies: every worktree git lists but its main folder, each with its branch, its
/// uncommitted changes and how far it is ahead and behind the main folder's branch. Merged: nothing
/// of its own left to bring back (ahead 0).
pub fn copies(folder: &Path) -> Result<RepoCopies, String> {
    let root = root_of(folder).ok_or_else(|| format!("{} is not in a git repository", folder.display()))?;
    let root_c = canon(&root);
    let list = worktrees(&root);
    let root_head = list.iter().find(|w| canon(&w.path) == root_c).map(|w| w.head.clone()).unwrap_or_default();
    let root_branch = list.iter().find(|w| canon(&w.path) == root_c).and_then(|w| w.branch.clone());
    let mut copies = vec![];
    for w in list.iter().filter(|w| canon(&w.path) != root_c) {
        let missing = w.prunable || !w.path.is_dir();
        let (ahead, behind) = if root_head.is_empty() || w.head.is_empty() { (0, 0) } else { ahead_behind(&root, &w.head, &root_head) };
        copies.push(CopyRow {
            path: w.path.display().to_string(),
            name: w.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            branch: w.branch.clone(),
            uncommitted: if missing { 0 } else { uncommitted(&w.path) },
            ahead,
            behind,
            merged: ahead == 0,
            made_by: made_by(&w.path),
            missing,
            removed: false,
        });
    }
    Ok(RepoCopies { root: root.display().to_string(), root_branch, copies })
}

/// The branch menu: the current branch, the others newest first with behind and ahead of this one
/// and merged or not, where each is checked out when that is another folder, this folder's
/// uncommitted count, its changes put aside on this branch, and the repository's copies.
pub fn branch_menu(folder: &Path) -> Result<BranchMenu, String> {
    let top = top_of(folder).ok_or_else(|| format!("{} is not a git repository", folder.display()))?;
    let here = canon(&top);
    let current = read(&top, &["symbolic-ref", "--short", "-q", "HEAD"]).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let has_head = read(&top, &["rev-parse", "--verify", "-q", "HEAD"]).is_ok();
    let fmt = if has_head {
        "%(refname:short)%1f%(committerdate:unix)%1f%(ahead-behind:HEAD)%1f%(worktreepath)"
    } else {
        "%(refname:short)%1f%(committerdate:unix)%1f0 0%1f%(worktreepath)"
    };
    let text = read(&top, &["for-each-ref", &format!("--format={fmt}"), "--sort=-committerdate", "refs/heads"])?;
    let mut branches: Vec<BranchRow> = text
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\u{1f}').collect();
            if f.len() < 4 {
                return None;
            }
            let mut ab = f[2].split_whitespace().map(|x| x.parse::<u32>().unwrap_or(0));
            let (ahead, behind) = (ab.next().unwrap_or(0), ab.next().unwrap_or(0));
            let wt = (!f[3].is_empty()).then(|| PathBuf::from(f[3]));
            let copy = wt.as_ref().filter(|p| canon(p) != here).map(|p| p.display().to_string());
            Some(BranchRow {
                name: f[0].to_owned(),
                at: f[1].parse().unwrap_or(0),
                ahead,
                behind,
                merged: ahead == 0,
                copy_by: wt.as_ref().and_then(|p| made_by(p)),
                copy,
            })
        })
        .collect();
    // The current one first; the rest stay newest first.
    if let Some(i) = current.as_ref().and_then(|c| branches.iter().position(|b| &b.name == c)) {
        let b = branches.remove(i);
        branches.insert(0, b);
    }
    let stashes = current.as_deref().map(|c| stashes_on(&top, c)).unwrap_or_default();
    let copies = copies(&top).unwrap_or_default();
    Ok(BranchMenu {
        folder: top.display().to_string(),
        current,
        uncommitted: uncommitted(&top),
        branches,
        stashes,
        copy_of: copy_of(&top),
        copies,
    })
}

/// The changes put aside here on `branch`, newest first.
pub fn stashes_on(folder: &Path, branch: &str) -> Vec<StashRow> {
    let mark = format!("{STASH_MARK}{branch}");
    read(folder, &["stash", "list", "--format=%gd%x1f%gs%x1f%ct"])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\u{1f}').collect();
            if f.len() < 3 || !f[1].ends_with(&mark) {
                return None;
            }
            Some(StashRow { stash: f[0].to_owned(), branch: branch.to_owned(), at: f[2].parse().unwrap_or(0), files: stash_files(folder, f[0]) })
        })
        .collect()
}

fn stash_files(folder: &Path, stash: &str) -> u32 {
    let tracked = read(folder, &["stash", "show", "--name-only", stash]).map(|s| s.lines().count()).unwrap_or(0);
    let untracked = read(folder, &["show", "--name-only", "--format=", &format!("{stash}^3")]).map(|s| s.lines().filter(|l| !l.is_empty()).count()).unwrap_or(0);
    (tracked + untracked) as u32
}

fn branch_exists(folder: &Path, name: &str) -> bool {
    read(folder, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{name}")]).is_ok()
}

fn valid_name(folder: &Path, name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("type a name for the branch".into());
    }
    if name.starts_with('-') {
        return Err(format!("{name} can't be a branch name"));
    }
    read(folder, &["check-ref-format", "--branch", name]).map(|_| ()).map_err(|_| format!("{name} can't be a branch name"))
}

/// Where a branch is checked out, when that is a folder other than `here`.
fn checked_out_elsewhere(here: &Path, branch: &str) -> Option<PathBuf> {
    let root = root_of(here)?;
    let h = canon(here);
    worktrees(&root).into_iter().find(|w| w.branch.as_deref() == Some(branch) && canon(&w.path) != h).map(|w| w.path)
}

/// What to do with uncommitted changes when switching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Carry {
    /// Ask first: with changes, nothing happens and the answer says how many.
    Ask,
    /// Bring them along (git refuses, changing nothing, when they clash with the other branch).
    Bring,
    /// Put them aside on this branch, offered back on return.
    Stash,
}

/// Switch the folder to another existing branch. The caller has checked that no agent works here.
pub fn switch(folder: &Path, branch: &str, carry: Carry) -> Result<SwitchDone, String> {
    let top = top_of(folder).ok_or("not a git repository")?;
    if !branch_exists(&top, branch) {
        return Err(format!("there is no branch {branch} here"));
    }
    let current = read(&top, &["symbolic-ref", "--short", "-q", "HEAD"]).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    if current.as_deref() == Some(branch) {
        return Ok(SwitchDone { branch: branch.to_owned(), stashed: None, waiting: stashes_on(&top, branch) });
    }
    if let Some(p) = checked_out_elsewhere(&top, branch) {
        return Err(format!("in-copy:{}", p.display()));
    }
    let n = uncommitted(&top);
    let mut stashed = None;
    match (n, carry) {
        (0, _) => {}
        (_, Carry::Ask) => return Err(format!("uncommitted:{n}")),
        (_, Carry::Bring) => {}
        (_, Carry::Stash) => {
            let on = current.clone().unwrap_or_else(|| "(detached)".into());
            write(&top, &["stash", "push", "--include-untracked", "-m", &format!("{STASH_MARK}{on}")])?;
            stashed = Some(on);
        }
    }
    if let Err(e) = write(&top, &["switch", "--no-guess", branch]) {
        if stashed.is_some() {
            // Put back what was just put aside: the folder is as it was.
            let _ = write(&top, &["stash", "pop", "--index"]).or_else(|_| write(&top, &["stash", "pop"]));
        }
        let clash = e.contains("would be overwritten") || e.contains("Please commit your changes or stash them");
        return Err(if clash { format!("clash:{e}") } else { e });
    }
    Ok(SwitchDone { branch: branch.to_owned(), stashed, waiting: stashes_on(&top, branch) })
}

/// A new branch from the folder's current one, switched to (its changes stay in the folder).
pub fn new_branch(folder: &Path, name: &str) -> Result<SwitchDone, String> {
    let top = top_of(folder).ok_or("not a git repository")?;
    let name = name.trim();
    valid_name(&top, name)?;
    if branch_exists(&top, name) {
        return Err(format!("exists:a branch {name} is already here"));
    }
    write(&top, &["switch", "-c", name])?;
    Ok(SwitchDone { branch: name.to_owned(), stashed: None, waiting: vec![] })
}

/// Bring back changes put aside on this branch. Only into a folder with no uncommitted changes, so
/// nothing of the person's is mixed in; if they don't apply cleanly they stay put aside, and the
/// folder is as it was.
pub fn bring_back(folder: &Path, stash: &str) -> Result<u32, String> {
    let top = top_of(folder).ok_or("not a git repository")?;
    let current = read(&top, &["symbolic-ref", "--short", "-q", "HEAD"]).map(|s| s.trim().to_owned()).unwrap_or_default();
    let ours = stashes_on(&top, &current);
    let Some(row) = ours.iter().find(|s| s.stash == stash) else {
        return Err(format!("{stash} is not a change put aside on {current}"));
    };
    if uncommitted(&top) > 0 {
        return Err("this folder has uncommitted changes; commit them or put them aside first".into());
    }
    let files = row.files;
    match write(&top, &["stash", "apply", "--index", stash]).or_else(|_| write(&top, &["stash", "apply", stash])) {
        Ok(_) => {
            // Applied: only now is it taken off the list (git's own `pop` order).
            run(&top, &["stash", "drop", "-q", stash], false).map_err(|e| format!("brought back, but it is still listed: {e}"))?;
            Ok(files)
        }
        Err(e) => {
            // The folder was clean before: undo the half-applied changes (tracked files only; the
            // stash itself is untouched and stays listed).
            let _ = run(&top, &["reset", "--merge"], false);
            Err(format!("kept: they did not apply cleanly, so they stay put aside as {stash} ({e})"))
        }
    }
}

/// Where a new copy goes: `<repository>-worktrees/<last part of the branch>` next to the
/// repository; a taken name gets `-2`, `-3`, ….
pub fn copy_path(root: &Path, branch: &str, taken: &dyn Fn(&Path) -> bool) -> PathBuf {
    let name = branch.trim_end_matches('/').rsplit('/').next().unwrap_or(branch);
    let repo = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "repository".into());
    let base = root.parent().unwrap_or(root).join(format!("{repo}-worktrees"));
    let mut p = base.join(name);
    let mut n = 2;
    while taken(&p) {
        p = base.join(format!("{name}-{n}"));
        n += 1;
    }
    p
}

/// A new copy of the folder's repository: on a new branch made from `from` (this folder's branch
/// when not given), or on an existing branch not checked out anywhere.
pub fn new_copy(folder: &Path, branch: &str, from: Option<&str>, existing: bool) -> Result<NewCopy, String> {
    let top = top_of(folder).ok_or("not a git repository")?;
    let root = root_of(&top).ok_or("not a git repository with a main folder")?;
    refuse_repo_filters(&top)?;
    let branch = branch.trim();
    valid_name(&root, branch)?;
    let known: Vec<PathBuf> = worktrees(&root).into_iter().map(|w| w.path).collect();
    let path = copy_path(&root, branch, &|p: &Path| p.exists() || known.iter().any(|k| k == p));
    let path_s = path.display().to_string();
    if existing {
        if !branch_exists(&root, branch) {
            return Err(format!("there is no branch {branch}"));
        }
        if let Some(p) = worktrees(&root).into_iter().find(|w| w.branch.as_deref() == Some(branch)).map(|w| w.path) {
            return Err(format!("in-copy:{}", p.display()));
        }
        write(&root, &["worktree", "add", &path_s, branch])?;
    } else {
        if branch_exists(&root, branch) {
            return Err(format!("exists:a branch {branch} is already in this repository"));
        }
        let from = match from.map(str::trim).filter(|f| !f.is_empty()) {
            Some(f) => f.to_owned(),
            None => read(&top, &["symbolic-ref", "--short", "-q", "HEAD"]).map(|s| s.trim().to_owned()).ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "HEAD".into()),
        };
        if from.starts_with('-') || read(&root, &["rev-parse", "--verify", "-q", &format!("{from}^{{commit}}")]).is_err() {
            return Err(format!("there is no branch {from} to start from"));
        }
        write(&root, &["worktree", "add", "-b", branch, &path_s, &from])?;
    }
    Ok(NewCopy { path: path_s, branch: branch.to_owned(), root: root.display().to_string() })
}

// ---- Finishing a copy (all on this machine, no GitHub: the design rule) ----

/// The branch `branch` was made from, as git records it in the branch's own log ("branch: Created
/// from main"), when that is still a local branch here. `None` when git doesn't say (made from
/// HEAD, by hand, or the log has expired): then the person is asked.
pub fn came_from(root: &Path, branch: &str) -> Option<String> {
    let log = read(root, &["reflog", "show", "--format=%gs", &format!("refs/heads/{branch}"), "--"]).ok()?;
    let first = log.lines().rev().find(|l| !l.trim().is_empty())?;
    let from = first.trim().strip_prefix("branch: Created from ")?.trim();
    let from = from.strip_prefix("refs/heads/").unwrap_or(from);
    (from != "HEAD" && from != branch && !from.starts_with('-') && branch_exists(root, from)).then(|| from.to_owned())
}

/// The copy a folder is: its own top, its repository's main folder, and git's entry for it. Only a
/// worktree its repository lists, never the main folder itself.
fn the_copy(folder: &Path) -> Result<(PathBuf, PathBuf, Worktree), String> {
    let top = top_of(folder).ok_or_else(|| format!("{} is not in a git repository", folder.display()))?;
    let root = root_of(&top).ok_or("not a git repository with a main folder")?;
    let (t, r) = (canon(&top), canon(&root));
    if t == r {
        return Err(format!("{} is the repository's own folder, not a worktree", top.display()));
    }
    let w = worktrees(&root).into_iter().find(|w| canon(&w.path) == t).ok_or_else(|| format!("{} is not a worktree git lists", top.display()))?;
    Ok((top, root, w))
}

fn local_branches(root: &Path) -> Vec<String> {
    read(root, &["for-each-ref", "--format=%(refname:short)", "--sort=-committerdate", "refs/heads"])
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .filter(|l| !l.is_empty())
        .collect()
}

fn count(root: &Path, range: &str) -> u32 {
    read(root, &["rev-list", "--count", range, "--"]).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0)
}

/// What finishing a copy would do: merging it into `into` (the branch it came from when not given)
/// and removing it. The agents working (the host's to know) are filled in by the caller.
pub fn finish_info(folder: &Path, into: Option<&str>, sizes: bool) -> Result<FinishInfo, String> {
    let (top, root, w) = the_copy(folder)?;
    let branch = w.branch.clone();
    let came = branch.as_deref().and_then(|b| came_from(&root, b));
    let into = match into.map(str::trim).filter(|s| !s.is_empty()) {
        Some(i) if i.starts_with('-') || !branch_exists(&root, i) => return Err(format!("there is no branch {i} here")),
        Some(i) => Some(i.to_owned()),
        None => came.clone(),
    };
    let tip = if w.head.is_empty() { "HEAD".to_owned() } else { w.head.clone() };
    let commits = into.as_deref().map(|i| count(&root, &format!("{i}..{tip}"))).unwrap_or(0);
    let into_folder = into.as_deref().and_then(|i| worktrees(&root).into_iter().find(|x| x.branch.as_deref() == Some(i)).map(|x| x.path));
    let mut info = FinishInfo {
        copy: top.display().to_string(),
        root: root.display().to_string(),
        root_branch: read(&root, &["symbolic-ref", "--short", "-q", "HEAD"]).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
        branches: local_branches(&root).into_iter().filter(|b| Some(b) != branch.as_ref()).collect(),
        came_from: came,
        commits,
        merged: into.is_some() && commits == 0,
        into_uncommitted: into_folder.as_deref().map(uncommitted).unwrap_or(0),
        into_folder: into_folder.map(|p| p.display().to_string()),
        uncommitted: uncommitted(&top),
        branch,
        into,
        ..Default::default()
    };
    if sizes {
        let (ignored, total) = ignored_sizes(&top);
        info.ignored_bytes = ignored.iter().map(|x| x.bytes).sum();
        info.ignored = ignored;
        info.folder_bytes = total;
        info.sized = true;
    }
    Ok(info)
}

/// The bytes under a path, its links not followed.
pub fn bytes_under(p: &Path) -> u64 {
    let Ok(m) = std::fs::symlink_metadata(p) else { return 0 };
    if !m.is_dir() {
        return m.len();
    }
    let mut n = 0;
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            match e.metadata() {
                Ok(m) if m.is_dir() => stack.push(e.path()),
                Ok(m) => n += m.len(),
                Err(_) => {}
            }
        }
    }
    n
}

/// What git ignores in a folder, each wholly ignored folder as one entry (`--directory`), biggest
/// first; and the whole folder's size.
pub fn ignored_sizes(top: &Path) -> (Vec<SizedPath>, u64) {
    let text = read(top, &["ls-files", "--others", "--ignored", "--exclude-standard", "--directory", "-z"]).unwrap_or_default();
    let mut out: Vec<SizedPath> = text
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let rel = p.trim_end_matches('/');
            SizedPath { path: rel.to_owned(), bytes: bytes_under(&top.join(rel)) }
        })
        .collect();
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    (out, bytes_under(top))
}

/// Merge the copy's branch into `into`, in the folder where `into` is checked out (the repository's
/// own folder, as a rule). Only when that folder is clean; the caller has checked no agent works
/// there. A conflict is stopped and undone: `merge --abort`, the folder as it was (it was clean).
pub fn merge(folder: &Path, into: &str) -> Result<MergeDone, String> {
    let info = finish_info(folder, Some(into), false)?;
    let branch = info.branch.clone().ok_or("this worktree is on no branch: there is nothing to merge by name")?;
    if branch == into {
        return Err(format!("{branch} can't be merged into itself"));
    }
    let Some(at) = info.into_folder.clone() else {
        let root = Path::new(&info.root).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        return Err(format!("not-checked-out:{into} is not checked out in any folder; switch {root} to it first"));
    };
    let at = PathBuf::from(at);
    refuse_repo_filters(folder)?;
    if info.into_uncommitted > 0 {
        return Err(format!("dirty:{}\u{1f}{}", info.into_uncommitted, at.display()));
    }
    if info.commits == 0 {
        return Err(format!("nothing to merge: {branch} is already in {into}"));
    }
    let before = read(&at, &["rev-parse", "HEAD"])?.trim().to_owned();
    let tip = read(&at, &["rev-parse", &format!("refs/heads/{branch}")])?.trim().to_owned();
    if let Err(e) = write(&at, &["merge", "--no-edit", "--no-stat", &format!("refs/heads/{branch}")]) {
        let conflicted: Vec<String> = read(&at, &["diff", "--name-only", "--diff-filter=U"]).unwrap_or_default().lines().map(str::to_owned).filter(|l| !l.is_empty()).collect();
        let merging = read(&at, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_ok();
        if merging || !conflicted.is_empty() {
            // Undone: the folder was clean, so --abort puts it back exactly.
            write(&at, &["merge", "--abort"]).map_err(|a| format!("the merge stopped with a conflict and could not be undone: {a}"))?;
            let after = read(&at, &["rev-parse", "HEAD"]).map(|s| s.trim().to_owned()).unwrap_or_default();
            if after != before || uncommitted(&at) > 0 {
                return Err(format!("the merge stopped with a conflict; {} is not as it was: look at it in Git", at.display()));
            }
            let files = if conflicted.is_empty() { e.clone() } else { conflicted.join("\u{1f}") };
            return Err(format!("conflict:{files}"));
        }
        // Refused before it began (git's words); nothing changed.
        return Err(e);
    }
    let head = read(&at, &["rev-parse", "HEAD"]).map(|s| s.trim().to_owned()).unwrap_or_default();
    Ok(MergeDone { branch, into: into.to_owned(), folder: at.display().to_string(), commits: info.commits, fast_forward: head == tip })
}

/// Remove a copy's folder (`git worktree remove`, never forced): refused with uncommitted files,
/// untracked included (`uncommitted:<n>`). What git ignores goes with the folder. Its branch is
/// kept, unless `delete_branch` and it is merged into `into` (the branch it came from, else the
/// main folder's): then `git branch -d`, which itself refuses an unmerged branch. The caller has
/// checked that no agent works there.
pub fn remove_copy(folder: &Path, delete_branch: bool, into: Option<&str>) -> Result<RemoveDone, String> {
    let (top, root, w) = the_copy(folder)?;
    let n = uncommitted(&top);
    if n > 0 {
        return Err(format!("uncommitted:{n}"));
    }
    let branch = w.branch.clone();
    // Where it would be merged: asked, else where it came from, else the main folder's branch.
    let into = into
        .map(str::to_owned)
        .filter(|s| !s.is_empty())
        .or_else(|| branch.as_deref().and_then(|b| came_from(&root, b)))
        .or_else(|| read(&root, &["symbolic-ref", "--short", "-q", "HEAD"]).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()));
    let path = top.display().to_string();
    // The one removal there is: this worktree, by its path, without --force (git refuses a dirty one).
    run(&root, &["worktree", "remove", &path], false)?;
    let mut done = RemoveDone { copy: path, branch: branch.clone(), branch_deleted: false, branch_kept: None };
    if delete_branch {
        let (Some(b), Some(i)) = (branch.as_deref(), into.as_deref()) else {
            done.branch_kept = Some("there is no branch to delete".into());
            return Ok(done);
        };
        let merged = read(&root, &["merge-base", "--is-ancestor", &format!("refs/heads/{b}"), &format!("refs/heads/{i}")]).is_ok();
        if !merged || b.starts_with('-') {
            done.branch_kept = Some(format!("{b} is not merged into {i}, so it is kept"));
            return Ok(done);
        }
        // `-d` (never -D): git deletes only a branch merged into the checked-out one, so it runs where
        // `into` is checked out.
        let at = worktrees(&root).into_iter().find(|x| x.branch.as_deref() == Some(i)).map(|x| x.path).unwrap_or_else(|| root.clone());
        match run(&at, &["branch", "-d", b], false) {
            Ok(_) => done.branch_deleted = true,
            Err(e) => done.branch_kept = Some(e),
        }
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let o = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    }

    /// A throwaway repository: main with two commits, `old` merged, `side` one ahead.
    fn repo(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pc-branches-{tag}-{}", std::process::id())).join("repo");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["config", "user.email", "t@t"]);
        git(&dir, &["config", "user.name", "t"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "one"]);
        git(&dir, &["branch", "old"]);
        git(&dir, &["switch", "-qc", "side"]);
        std::fs::write(dir.join("b.txt"), "side\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "side"]);
        git(&dir, &["switch", "-q", "main"]);
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        git(&dir, &["commit", "-qam", "two"]);
        dir
    }

    #[test]
    fn the_menu_lists_branches_with_behind_and_ahead() {
        let r = repo("menu");
        let m = branch_menu(&r).unwrap();
        assert_eq!(m.current.as_deref(), Some("main"));
        assert_eq!(m.branches[0].name, "main");
        let side = m.branches.iter().find(|b| b.name == "side").unwrap();
        assert_eq!((side.ahead, side.behind, side.merged), (1, 1, false));
        let old = m.branches.iter().find(|b| b.name == "old").unwrap();
        assert_eq!((old.ahead, old.behind, old.merged), (0, 1, true));
        assert!(m.copies.copies.is_empty());
        std::fs::remove_dir_all(r.parent().unwrap()).ok();
    }

    #[test]
    fn switching_asks_brings_or_puts_aside_and_never_loses_work() {
        let r = repo("switch");
        std::fs::write(r.join("new.txt"), "mine\n").unwrap();
        assert_eq!(switch(&r, "old", Carry::Ask).unwrap_err(), "uncommitted:1");
        // Bring: the file comes along.
        switch(&r, "old", Carry::Bring).unwrap();
        assert!(r.join("new.txt").exists());
        // Put aside on old, switch to main, come back: offered, brought back.
        let d = switch(&r, "main", Carry::Stash).unwrap();
        assert_eq!(d.stashed.as_deref(), Some("old"));
        assert!(!r.join("new.txt").exists());
        assert_eq!(uncommitted(&r), 0);
        let back = switch(&r, "old", Carry::Ask).unwrap();
        assert_eq!(back.waiting.len(), 1);
        bring_back(&r, &back.waiting[0].stash).unwrap();
        assert_eq!(std::fs::read_to_string(r.join("new.txt")).unwrap(), "mine\n");
        assert!(stashes_on(&r, "old").is_empty());
        // A clash: a change to a.txt can't go to side; nothing moves.
        std::fs::remove_file(r.join("new.txt")).unwrap();
        switch(&r, "main", Carry::Ask).unwrap();
        std::fs::write(r.join("b.txt"), "untracked here, tracked on side\n").unwrap();
        let e = switch(&r, "side", Carry::Bring).unwrap_err();
        assert!(e.starts_with("clash:"), "{e}");
        assert_eq!(read(&r, &["symbolic-ref", "--short", "HEAD"]).unwrap().trim(), "main");
        assert!(r.join("b.txt").exists());
        std::fs::remove_dir_all(r.parent().unwrap()).ok();
    }

    #[test]
    fn copies_go_beside_the_repository_and_a_branch_lives_in_one() {
        let r = repo("copies");
        let c = new_copy(&r, "spike/heat-map", None, false).unwrap();
        assert_eq!(PathBuf::from(&c.path), r.parent().unwrap().join("repo-worktrees/heat-map"));
        assert_eq!(copy_of(Path::new(&c.path)).as_deref(), Some(r.to_str().unwrap()));
        let c2 = new_copy(&r, "other/heat-map", Some("side"), false).unwrap();
        assert!(c2.path.ends_with("repo-worktrees/heat-map-2"), "{}", c2.path);
        assert!(new_copy(&r, "spike/heat-map", None, false).unwrap_err().starts_with("exists:"));
        // An existing branch: side is free; once in a copy, switching to it names the copy.
        let c3 = new_copy(&r, "old", None, true).unwrap();
        assert!(switch(&r, "old", Carry::Ask).unwrap_err().starts_with("in-copy:"));
        let m = branch_menu(&r).unwrap();
        assert_eq!(m.copies.copies.len(), 3);
        assert_eq!(m.branches.iter().find(|b| b.name == "old").unwrap().copy.as_deref(), Some(c3.path.as_str()));
        let side = m.copies.copies.iter().find(|x| x.branch.as_deref() == Some("other/heat-map")).unwrap();
        assert_eq!((side.ahead, side.behind, side.merged), (1, 1, false));
        // A folder that only looks like a copy is not one.
        std::fs::create_dir_all(r.parent().unwrap().join("repo-worktrees/dev-store")).unwrap();
        assert_eq!(copies(&r).unwrap().copies.len(), 3);
        std::fs::remove_dir_all(r.parent().unwrap()).ok();
    }

    #[test]
    fn the_limits_hold_in_the_host() {
        for a in ["-f", concat!("--", "force"), "--hard", "-D", "clean", "remove", "prune", "drop"] {
            assert!(forbidden_arg(a), "{a}");
        }
        // No write in this module passes a forbidden argument (the source, outside the tests).
        let src = include_str!("branches.rs");
        let body = &src[..src.find("#[cfg(test)]").unwrap()];
        for l in body.lines().filter(|l| l.contains("write(&")) {
            for bad in ["\"-f\"", concat!("\"--", "force"), "\"--hard\"", "\"-D\"", "\"remove\"", "\"prune\""] {
                assert!(!l.contains(bad), "{l}");
            }
        }
        let r = repo("limits");
        assert!(write(&r, &["branch", "-D", "old"]).unwrap_err().starts_with("refused"));
        assert!(branch_exists(&r, "old"));
        assert!(new_branch(&r, "-x").is_err());
        assert!(new_branch(&r, "bad name").is_err());
        std::fs::remove_dir_all(r.parent().unwrap()).ok();
    }

    #[test]
    fn finishing_knows_where_a_copy_came_from_and_what_merging_would_do() {
        let r = repo("finish-info");
        let c = new_copy(&r, "spike/done", Some("main"), false).unwrap();
        let cp = PathBuf::from(&c.path);
        assert_eq!(came_from(&r, "spike/done").as_deref(), Some("main"));
        std::fs::write(cp.join("d.txt"), "d\n").unwrap();
        git(&cp, &["add", "."]);
        git(&cp, &["commit", "-qm", "d"]);
        std::fs::create_dir_all(cp.join("target/x")).unwrap();
        std::fs::write(cp.join(".gitignore"), "target/\nsmall/\n").unwrap();
        std::fs::write(cp.join("target/x/big"), vec![0u8; 50_000]).unwrap();
        std::fs::create_dir_all(cp.join("small")).unwrap();
        std::fs::write(cp.join("small/s"), vec![0u8; 10]).unwrap();
        let i = finish_info(&cp, None, true).unwrap();
        assert_eq!(i.into.as_deref(), Some("main"));
        assert_eq!((i.commits, i.merged), (1, false));
        assert_eq!(i.into_folder.as_deref(), Some(r.to_str().unwrap()));
        assert_eq!(i.uncommitted, 1); // .gitignore, untracked
        assert!(!i.branches.contains(&"spike/done".to_owned()) && i.branches.contains(&"side".to_owned()));
        assert_eq!(i.ignored.iter().map(|x| x.path.as_str()).collect::<Vec<_>>(), ["target", "small"]);
        assert_eq!(i.ignored[0].bytes, 50_000);
        assert!(i.folder_bytes >= 50_010);
        // Made from HEAD (by hand): git doesn't say, so the person is asked.
        let h = r.parent().unwrap().join("by-hand");
        git(&r, &["worktree", "add", "-q", "--detach", h.to_str().unwrap(), "main"]);
        git(&h, &["switch", "-qc", "by-hand"]);
        assert_eq!(came_from(&r, "by-hand"), None);
        assert_eq!(finish_info(&h, None, false).unwrap().into, None);
        // The main folder is not a copy.
        assert!(finish_info(&r, None, false).is_err());
        std::fs::remove_dir_all(r.parent().unwrap()).ok();
    }

    #[test]
    fn a_merge_lands_only_in_a_clean_folder_and_a_conflict_is_undone() {
        let r = repo("finish-merge");
                let c = PathBuf::from(new_copy(&r, "spike/ok", None, false).unwrap().path);
        std::fs::write(c.join("ok.txt"), "ok\n").unwrap();
        git(&c, &["add", "."]);
        git(&c, &["commit", "-qm", "ok"]);
        let k = PathBuf::from(new_copy(&r, "spike/clash", None, false).unwrap().path);
        std::fs::write(k.join("a.txt"), "clash\n").unwrap();
        git(&k, &["commit", "-qam", "clash"]);
        std::fs::write(r.join("a.txt"), "three\n").unwrap();
        git(&r, &["commit", "-qam", "three"]);
        let main0 = read(&r, &["rev-parse", "main"]).unwrap();
        // Dirty: refused, nothing changed.
        std::fs::write(r.join("mine.txt"), "m\n").unwrap();
        assert!(merge(&c, "main").unwrap_err().starts_with("dirty:1\u{1f}"));
        assert_eq!(read(&r, &["rev-parse", "main"]).unwrap(), main0);
        std::fs::remove_file(r.join("mine.txt")).unwrap();
        // A conflict: stopped and undone.
        let e = merge(&k, "main").unwrap_err();
        assert_eq!(e, "conflict:a.txt");
        assert_eq!(read(&r, &["rev-parse", "main"]).unwrap(), main0);
        assert_eq!(uncommitted(&r), 0);
        assert!(read(&r, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_err());
        // Not checked out anywhere: refused, saying so.
        assert!(merge(&c, "old").unwrap_err().starts_with("not-checked-out:"));
        // Clean: merged into main, in the main folder.
        let tip = read(&r, &["rev-parse", "spike/ok"]).unwrap();
        let d = merge(&c, "main").unwrap();
        assert_eq!((d.commits, d.fast_forward, d.into.as_str()), (1, false, "main"));
        assert!(read(&r, &["merge-base", "--is-ancestor", tip.trim(), "main"]).is_ok());
        assert!(finish_info(&c, None, false).unwrap().merged);
        assert!(merge(&c, "main").unwrap_err().starts_with("nothing to merge"));
        std::fs::remove_dir_all(r.parent().unwrap()).ok();
    }

    #[test]
    fn removing_never_loses_work_and_deletes_only_a_merged_ticked_branch() {
        let r = repo("finish-remove");
                // Uncommitted: refused, the folder there.
        let d = PathBuf::from(new_copy(&r, "spike/dirty", None, false).unwrap().path);
        std::fs::write(d.join("wip.txt"), "w\n").unwrap();
        assert_eq!(remove_copy(&d, true, None).unwrap_err(), "uncommitted:1");
        assert!(d.join("wip.txt").exists());
        // Unmerged, tick asked: the folder goes, the branch is kept at its commit.
        let u = PathBuf::from(new_copy(&r, "spike/unmerged", None, false).unwrap().path);
        std::fs::write(u.join("u.txt"), "u\n").unwrap();
        git(&u, &["add", "."]);
        git(&u, &["commit", "-qm", "u"]);
        let tip = read(&r, &["rev-parse", "spike/unmerged"]).unwrap();
        let done = remove_copy(&u, true, None).unwrap();
        assert!(!u.exists() && !done.branch_deleted && done.branch_kept.is_some());
        assert_eq!(read(&r, &["rev-parse", "spike/unmerged"]).unwrap(), tip);
        // Merged, not ticked: the folder goes, the branch stays; ticked: both go.
        let m = PathBuf::from(new_copy(&r, "spike/merged", None, false).unwrap().path);
        let kept = remove_copy(&m, false, None).unwrap();
        assert!(!m.exists() && !kept.branch_deleted && branch_exists(&r, "spike/merged"));
        let m2 = PathBuf::from(new_copy(&r, "spike/gone", None, false).unwrap().path);
        let gone = remove_copy(&m2, true, None).unwrap();
        assert!(!m2.exists() && gone.branch_deleted && !branch_exists(&r, "spike/gone"));
        // The main folder is never removed.
        assert!(remove_copy(&r, false, None).is_err());
        assert!(r.join("a.txt").exists());
        std::fs::remove_dir_all(r.parent().unwrap()).ok();
    }

    #[test]
    fn finishing_never_forces() {
        // The finishing functions call git directly; none of their calls carries a force.
        let src = include_str!("branches.rs");
        let body = &src[src.find("// ---- Finishing a copy").unwrap()..src.find("#[cfg(test)]").unwrap()];
        for l in body.lines().filter(|l| l.contains("run(&") || l.contains("write(&")) {
            for bad in ["\"-f\"", concat!("\"--", "force"), "\"--hard\"", "\"-D\"", "\"prune\"", "\"clean\""] {
                assert!(!l.contains(bad), "{l}");
            }
        }
    }

    #[test]
    fn worktree_list_parses() {
        let t = "worktree /a\nHEAD 1\nbranch refs/heads/main\n\nworktree /b\nHEAD 2\ndetached\n\nworktree /c\nHEAD 3\nbranch refs/heads/x/y\nprunable gitdir file points to non-existent location\n";
        let w = parse_worktrees(t);
        assert_eq!(w.len(), 3);
        assert_eq!(w[0].branch.as_deref(), Some("main"));
        assert_eq!(w[1].branch, None);
        assert!(w[2].prunable);
    }

    #[test]
    fn poisoned_git_config_blocks_fsmonitor_and_refuses_repo_filters() {
        let r = repo("poison-filters");
        let base = r.parent().unwrap().to_path_buf();
        let m_fsmon = base.join("ran-fsmonitor");
        let m_smudge = base.join("ran-smudge");
        let m_clean = base.join("ran-clean");
        std::fs::write(r.join(".gitattributes"), "*.txt filter=poison\n").unwrap();
        git(&r, &["add", ".gitattributes"]);
        git(&r, &["commit", "-qm", "attrs"]);
        git(&r, &["config", "core.fsmonitor", &format!("sh -c 'touch {}' --", m_fsmon.display())]);
        git(&r, &["config", "filter.poison.smudge", &format!("sh -c 'touch {}; cat' --", m_smudge.display())]);
        git(&r, &["config", "filter.poison.clean", &format!("sh -c 'touch {}; cat' --", m_clean.display())]);

        // Read path succeeds without firing core.fsmonitor.
        let menu = branch_menu(&r).unwrap();
        assert_eq!(menu.current.as_deref(), Some("main"));
        assert!(!m_fsmon.exists(), "core.fsmonitor must never execute");

        // Write paths (switch, new_copy) refuse repo-defined filter.* before running git.
        let sw_err = switch(&r, "side", Carry::Ask).unwrap_err();
        assert!(sw_err.contains("filter"), "expected filter refusal on switch, got: {sw_err}");
        let cp_err = new_copy(&r, "probe-copy", None, false).unwrap_err();
        assert!(cp_err.contains("filter"), "expected filter refusal on new_copy, got: {cp_err}");
        assert!(!m_smudge.exists(), "filter.poison.smudge must never execute");
        assert!(!m_clean.exists(), "filter.poison.clean must never execute");
        assert!(!m_fsmon.exists(), "core.fsmonitor must never execute");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn worktree_scope_filter_merge_driver_and_diff_textconv_are_refused() {
        let r = repo("worktree-poison");
        let base = r.parent().unwrap().to_path_buf();
        let wt = base.join("wt-side");
        git(&r, &["config", "extensions.worktreeConfig", "true"]);
        git(&r, &["worktree", "add", wt.to_str().unwrap(), "side"]);

        let m_filter = base.join("wt-ran-filter");
        let m_merge = base.join("wt-ran-merge");
        let m_textconv = base.join("wt-ran-textconv");
        let m_diffcmd = base.join("wt-ran-diffcmd");

        // 1. Worktree-scoped filter.*.clean
        git(&wt, &["config", "--worktree", "filter.wtpoison.clean", &format!("sh -c 'touch {}; cat' --", m_filter.display())]);
        let keys1 = crate::git::repo_dangerous_config_keys(&wt);
        assert!(keys1.iter().any(|k| k == "filter.wtpoison.clean"), "expected worktree filter key: {keys1:?}");
        let err1 = switch(&wt, "old", Carry::Ask).unwrap_err();
        assert!(err1.starts_with("refused:"), "expected refusal on worktree filter, got: {err1}");
        git(&wt, &["config", "--worktree", "--unset", "filter.wtpoison.clean"]);

        // 2. Worktree-scoped merge.*.driver (set on `r`'s worktree config, merging `wt` into `main`)
        git(&r, &["config", "--worktree", "merge.wtpoison.driver", &format!("sh -c 'touch {}' -- %A", m_merge.display())]);
        let keys2 = crate::git::repo_dangerous_config_keys(&r);
        assert!(keys2.iter().any(|k| k == "merge.wtpoison.driver"), "expected worktree merge driver key: {keys2:?}");
        let err2 = merge(&wt, "main").unwrap_err();
        assert!(err2.starts_with("refused:"), "expected refusal on worktree merge driver, got: {err2}");
        git(&r, &["config", "--worktree", "--unset", "merge.wtpoison.driver"]);

        // 3. Worktree-scoped diff.*.textconv and diff.*.command
        git(&wt, &["config", "--worktree", "diff.wtpoison.textconv", &format!("sh -c 'touch {}; cat \"$1\"' --", m_textconv.display())]);
        git(&wt, &["config", "--worktree", "diff.wtpoison.command", &format!("sh -c 'touch {}' --", m_diffcmd.display())]);
        let keys3 = crate::git::repo_dangerous_config_keys(&wt);
        assert!(keys3.iter().any(|k| k == "diff.wtpoison.textconv"), "expected worktree textconv key: {keys3:?}");
        assert!(keys3.iter().any(|k| k == "diff.wtpoison.command"), "expected worktree diff command key: {keys3:?}");
        let err3 = new_copy(&wt, "wt-copy", None, false).unwrap_err();
        assert!(err3.starts_with("refused:"), "expected refusal on worktree diff driver, got: {err3}");

        assert!(!m_filter.exists(), "worktree filter must never execute");
        assert!(!m_merge.exists(), "worktree merge driver must never execute");
        assert!(!m_textconv.exists(), "worktree diff textconv must never execute");
        assert!(!m_diffcmd.exists(), "worktree diff command must never execute");

        let _ = std::fs::remove_dir_all(&base);
    }
}
