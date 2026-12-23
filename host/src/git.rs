//! The Git and Code widgets' side of the host (turn 35): `git` run read-only in a folder, the
//! folder's files, and reading and saving a file inside it.
//!
//! Every folder must be a directory under the home folder, and every path must resolve inside its
//! folder (canonicalized, links included; a new file by its parent). The only writes are `Write`
//! (one file in the folder) and the check-in thresholds (`folders.json`, by the caller).

use std::{
    path::{Path, PathBuf},
    process::Command,
    time::UNIX_EPOCH,
};

use wire::{FileText, GitCommit, GitFile, GitLog, GitShow, GitStatus};

const MAX_FILE: u64 = 2 * 1024 * 1024;

/// The folder, if it is a directory the host knows (a chat's, a recent one, a project's): `known`
/// holds those, and the folder must be one of them or inside one.
pub fn folder_ok(folder: &str, known: &[String]) -> Result<PathBuf, String> {
    let f = Path::new(folder).canonicalize().map_err(|_| format!("no folder {folder}"))?;
    if !f.is_dir() {
        return Err(format!("{folder} is not a folder"));
    }
    let ok = known.iter().filter_map(|k| Path::new(k).canonicalize().ok()).any(|k| f.starts_with(&k));
    if !ok {
        return Err(format!("{folder} is not one of this host's folders (a chat's, a recent one or a project's)"));
    }
    Ok(f)
}

/// A path in the folder (it may not exist yet: then its folder must). It may leave the folder only
/// through a link, under the rules in `links` (turn 44): no `..`, under home, nothing hidden, loops end.
pub fn inside(folder: &Path, rel: &str) -> Result<PathBuf, String> {
    inside_with(folder, rel, &crate::links::Roots::current())
}

pub fn inside_with(folder: &Path, rel: &str, roots: &crate::links::Roots) -> Result<PathBuf, String> {
    crate::links::resolve(folder, Path::new(rel), roots)
}

/// Construct a hardened host `git` command targeting `folder`.
///
/// Centralizes every production host-side `git` invocation so untrusted repositories can never
/// execute `core.fsmonitor`, hooks, external diff helpers, credential/SSH helpers, GPG programs,
/// `ext::` protocol helpers, or system/global config commands on the host.
pub(crate) fn hardened_git(folder: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("-C")
        .arg(folder)
        .args([
            "-c", "core.quotepath=off",
            "-c", "core.fsmonitor=false",
            "-c", "core.hooksPath=/dev/null",
            "-c", "diff.external=",
            "-c", "core.pager=cat",
            "-c", "credential.helper=",
            "-c", "core.sshCommand=/bin/false",
            "-c", "commit.gpgsign=false",
            "-c", "tag.gpgsign=false",
            "-c", "gpg.program=/bin/false",
            "-c", "log.showSignature=false",
            "-c", "gpg.ssh.program=/bin/false",
            "-c", "gpg.x509.program=/bin/false",
            "-c", "diff.ignoreSubmodules=all",
            "-c", "status.submoduleSummary=false",
            "-c", "submodule.recurse=false",
            "-c", "core.askPass=/bin/false",
            "-c", "protocol.ext.allow=never",
            "-c", "protocol.allow=never",
            "-c", "uploadpack.packObjectsHook=",
            "-c", "core.attributesFile=/dev/null",
            "-c", "core.alternateRefsCommand=",
            "--no-pager",
        ])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_EXTERNAL_DIFF", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    c
}

/// Collect repository-defined (`local` and `worktree` scopes, including `include.path`) keys that
/// can execute arbitrary host commands: `filter.<name>.{clean,smudge,process}`,
/// `merge.<name>.driver`, and `diff.<name>.{textconv,command}`.
/// Parses `-z` NUL-delimited output (`<scope>\0<key>\0`) so non-ASCII whitespace (e.g. NBSP) or
/// spaces inside a subsection name can never split or evade the key name.
pub(crate) fn repo_dangerous_config_keys(folder: &Path) -> Vec<String> {
    let Ok(out) = hardened_git(folder)
        .args([
            "config",
            "--includes",
            "--show-scope",
            "--name-only",
            "-z",
            "--get-regexp",
            r"^(filter\..*\.(clean|smudge|process)|merge\..*\.driver|diff\..*\.(textconv|command))$",
        ])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_nul_scoped_config_keys(&out.stdout)
}

/// Parse `git config --show-scope --name-only -z` bytes (`<scope>\0<key>\0`, or `<scope>\t<key>\0`)
/// into deduplicated `local` / `worktree` config keys without splitting on Unicode whitespace.
pub(crate) fn parse_nul_scoped_config_keys(raw: &[u8]) -> Vec<String> {
    let mut keys = Vec::new();
    let mut parts = raw.split(|b| *b == 0);
    while let Some(part) = parts.next() {
        if part.is_empty() {
            continue;
        }
        let s = String::from_utf8_lossy(part);
        let (scope, key) = if let Some((sc, k)) = s.split_once('\t') {
            (sc.to_owned(), k.to_owned())
        } else {
            let Some(next) = parts.next() else {
                continue;
            };
            (s.into_owned(), String::from_utf8_lossy(next).into_owned())
        };
        if matches!(scope.as_str(), "local" | "worktree") && !key.is_empty() && !keys.iter().any(|k| k == &key) {
            keys.push(key);
        }
    }
    keys
}

pub(crate) fn repo_filter_disable_args(folder: &Path) -> Vec<String> {
    let mut args = Vec::new();
    for key in repo_dangerous_config_keys(folder) {
        args.push("-c".to_owned());
        args.push(format!("{key}="));
    }
    args
}

pub(crate) fn git(folder: &Path, args: &[&str]) -> Result<String, String> {
    let filter_overrides = if args.first() == Some(&"config") {
        Vec::new()
    } else {
        repo_filter_disable_args(folder)
    };
    let out = hardened_git(folder)
        .args(&filter_overrides)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn is_repo(folder: &Path) -> bool {
    git(folder, &["rev-parse", "--is-inside-work-tree"]).is_ok_and(|s| s.trim() == "true")
}

/// The branch, its upstream, and how far ahead and behind it is.
fn branch_info(folder: &Path) -> (Option<String>, Option<String>, u32, u32) {
    let branch = git(folder, &["symbolic-ref", "--short", "-q", "HEAD"]).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let upstream = git(folder, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let (ahead, behind) = match &upstream {
        Some(_) => git(folder, &["rev-list", "--left-right", "--count", "HEAD...@{u}"])
            .ok()
            .and_then(|s| {
                let mut it = s.split_whitespace().map(|x| x.parse::<u32>().unwrap_or(0));
                Some((it.next()?, it.next()?))
            })
            .unwrap_or((0, 0)),
        None => (0, 0),
    };
    (branch, upstream, ahead, behind)
}

/// The history, newest first, every branch (`git log --all --topo-order`).
pub fn log(folder: &Path, limit: u32, range: Option<&str>) -> Result<GitLog, String> {
    let (branch, upstream, ahead, behind) = branch_info(folder);
    let head = git(folder, &["rev-parse", "HEAD"]).ok().map(|s| s.trim().to_owned());
    let n = format!("-n{}", limit.clamp(1, 2000));
    // One branch's history or a comparison: a range of branch names only, never an option.
    let range = range.map(str::trim).filter(|r| !r.is_empty());
    if let Some(r) = range {
        let ok = !r.starts_with('-') && r.chars().all(|c| c.is_alphanumeric() || "/._-@{}^~".contains(c)) && r.split("...").all(|p| !p.is_empty() && !p.starts_with('-'));
        if !ok {
            return Err(format!("{r} is not a branch or a comparison of two"));
        }
    }
    let text = match range {
        Some(r) => git(folder, &["log", "--topo-order", &n, "--format=%H%x1f%P%x1f%D%x1f%an%x1f%at%x1f%s%x1e", r, "--"])?,
        None => git(folder, &["log", "--all", "--topo-order", &n, "--format=%H%x1f%P%x1f%D%x1f%an%x1f%at%x1f%s%x1e"])?,
    };
    let commits = parse_log(&text);
    Ok(GitLog { branch, head, upstream, ahead, behind, commits })
}

pub fn parse_log(text: &str) -> Vec<GitCommit> {
    text.split('\u{1e}')
        .filter_map(|rec| {
            let rec = rec.trim_start_matches('\n');
            if rec.trim().is_empty() {
                return None;
            }
            let f: Vec<&str> = rec.split('\u{1f}').collect();
            if f.len() < 6 {
                return None;
            }
            Some(GitCommit {
                sha: f[0].to_owned(),
                parents: f[1].split_whitespace().map(str::to_owned).collect(),
                refs: f[2].split(", ").filter(|r| !r.is_empty()).map(str::to_owned).collect(),
                author: f[3].to_owned(),
                at: f[4].trim().parse().unwrap_or(0),
                subject: f[5].trim_end().to_owned(),
            })
        })
        .collect()
}

/// `--numstat` lines: added, removed, path.
fn numstat(text: &str) -> Vec<(String, u32, u32)> {
    text.lines()
        .filter_map(|l| {
            let mut it = l.splitn(3, '\t');
            let a = it.next()?.parse().unwrap_or(0);
            let r = it.next()?.parse().unwrap_or(0);
            Some((it.next()?.to_owned(), a, r))
        })
        .collect()
}

pub fn show(folder: &Path, sha: &str) -> Result<GitShow, String> {
    if !sha.chars().all(|c| c.is_ascii_hexdigit()) || sha.is_empty() {
        return Err("not a commit".into());
    }
    // A merge shows what it brought in against its first parent.
    let names = git(folder, &["show", "--format=", "--diff-merges=first-parent", "--no-textconv", "--no-ext-diff", "--name-status", sha])?;
    let stats = numstat(&git(folder, &["show", "--format=", "--diff-merges=first-parent", "--no-textconv", "--no-ext-diff", "--numstat", sha])?);
    let files = names
        .lines()
        .filter_map(|l| {
            let mut it = l.split('\t');
            let code = it.next()?.chars().next()?.to_string();
            let path = it.last()?.to_owned();
            let (a, r) = stats.iter().find(|s| s.0 == path || s.0.ends_with(&format!("=> {path}}}"))).map(|s| (s.1, s.2)).unwrap_or((0, 0));
            Some(GitFile { path, code, added: a, removed: r })
        })
        .collect();
    let diff = git(folder, &["show", "--format=", "--diff-merges=first-parent", "--no-textconv", "--no-ext-diff", "--patch", "--no-color", sha])?;
    Ok(GitShow { files, diff: cap(diff) })
}

/// Everything on the folder's branch against `into` since they parted (Review
/// changes): `into...HEAD`, its files with their lines and the whole diff.
pub fn review(folder: &Path, into: &str) -> Result<GitShow, String> {
    let into = into.trim();
    if into.is_empty() || into.starts_with('-') || !into.chars().all(|c| c.is_alphanumeric() || "/._-@".contains(c)) {
        return Err(format!("{into} is not a branch"));
    }
    git(folder, &["rev-parse", "--verify", "-q", &format!("refs/heads/{into}")]).map_err(|_| format!("there is no branch {into} here"))?;
    let range = format!("refs/heads/{into}...HEAD");
    let names = git(folder, &["diff", "--no-textconv", "--no-ext-diff", "--name-status", "--no-renames", &range, "--"])?;
    let stats = numstat(&git(folder, &["diff", "--no-textconv", "--no-ext-diff", "--numstat", "--no-renames", &range, "--"])?);
    let files = names
        .lines()
        .filter_map(|l| {
            let mut it = l.split('\t');
            let code = it.next()?.chars().next()?.to_string();
            let path = it.last()?.to_owned();
            let (a, r) = stats.iter().find(|s| s.0 == path).map(|s| (s.1, s.2)).unwrap_or((0, 0));
            Some(GitFile { path, code, added: a, removed: r })
        })
        .collect();
    let diff = git(folder, &["diff", "--no-textconv", "--no-ext-diff", "--patch", "--no-color", "--no-renames", &range, "--"])?;
    Ok(GitShow { files, diff: cap(diff) })
}

fn cap(s: String) -> String {
    const MAX: usize = 400 * 1024;
    if s.len() > MAX {
        let mut end = MAX;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}\n… (cut at 400 KB)", &s[..end])
    } else {
        s
    }
}

pub fn status(folder: &Path, amber_min: u32, red_min: u32) -> GitStatus {
    if !is_repo(folder) {
        return GitStatus { repo: false, amber_min, red_min, ..Default::default() };
    }
    let (branch, upstream, ahead, _behind) = branch_info(folder);
    let behind = _behind;
    // Untracked folders as one entry each, as `git status` shows them: a folder of build output
    // is one line, not a hundred thousand.
    let porcelain = git(folder, &["status", "--porcelain=v1", "--ignore-submodules=all"]).unwrap_or_default();
    let staged_n = numstat(&git(folder, &["diff", "--no-textconv", "--no-ext-diff", "--cached", "--numstat"]).unwrap_or_default());
    let changed_n = numstat(&git(folder, &["diff", "--no-textconv", "--no-ext-diff", "--numstat"]).unwrap_or_default());
    let lines = |v: &[(String, u32, u32)], p: &str| v.iter().find(|s| s.0 == p).map(|s| (s.1, s.2)).unwrap_or((0, 0));
    let (mut staged, mut changed, mut untracked) = (vec![], vec![], vec![]);
    let (mut ns, mut nc, mut nu) = (0u32, 0u32, 0u32);
    const CAP: usize = 500;
    for l in porcelain.lines() {
        if l.len() < 4 {
            continue;
        }
        let (x, y) = (&l[0..1], &l[1..2]);
        let path = l[3..].rsplit(" -> ").next().unwrap_or("").trim_matches('"').to_owned();
        if x == "?" {
            nu += 1;
            if untracked.len() < CAP {
                // Lines of a new file, if it is a small file (a folder counts none).
                let p = folder.join(&path);
                let n = if !path.ends_with('/') && std::fs::metadata(&p).is_ok_and(|m| m.len() < 512 * 1024) && untracked.len() < 200 {
                    std::fs::read_to_string(&p).map(|t| t.lines().count() as u32).unwrap_or(0)
                } else {
                    0
                };
                untracked.push(GitFile { path, code: "??".into(), added: n, removed: 0 });
            }
            continue;
        }
        if x != " " {
            ns += 1;
            if staged.len() < CAP {
                let (a, r) = lines(&staged_n, &path);
                staged.push(GitFile { path: path.clone(), code: x.into(), added: a, removed: r });
            }
        }
        if y != " " {
            nc += 1;
            if changed.len() < CAP {
                let (a, r) = lines(&changed_n, &path);
                changed.push(GitFile { path, code: y.into(), added: a, removed: r });
            }
        }
    }
    let last_commit_at = git(folder, &["log", "-1", "--format=%ct"]).ok().and_then(|s| s.trim().parse().ok());
    // Not pushed: ahead of the upstream; with no upstream, commits on no remote (none if there is no remote at all).
    let has_remote = git(folder, &["remote"]).is_ok_and(|s| !s.trim().is_empty());
    let unpushed = if upstream.is_some() {
        ahead
    } else if has_remote {
        git(folder, &["rev-list", "--count", "HEAD", "--not", "--remotes"]).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0)
    } else {
        0
    };
    let copy_of = crate::branches::copy_of(folder);
    GitStatus { repo: true, branch, upstream, ahead, behind, staged, changed, untracked, n_staged: ns, n_changed: nc, n_untracked: nu, last_commit_at, unpushed, amber_min, red_min, copy_of }
}

pub fn diff(folder: &Path, rel: &str, staged: bool) -> Result<String, String> {
    inside(folder, rel)?;
    let mut args = vec!["diff", "--no-textconv", "--no-ext-diff", "--no-color"];
    if staged {
        args.push("--cached");
    }
    args.extend(["--", rel]);
    let d = git(folder, &args)?;
    if d.is_empty() && !staged {
        // An untracked file: all of it is new.
        let text = std::fs::read_to_string(folder.join(rel)).unwrap_or_default();
        return Ok(text.lines().map(|l| format!("+{l}\n")).collect());
    }
    Ok(cap(d))
}

fn mtime_ms(p: &Path) -> u64 {
    std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub fn read(folder: &Path, rel: &str) -> Result<FileText, String> {
    let p = inside(folder, rel)?;
    let meta = std::fs::metadata(&p).map_err(|_| format!("no file {rel}"))?;
    if meta.len() > MAX_FILE {
        return Err(format!("{rel} is over 2 MB; open it in your editor"));
    }
    let bytes = std::fs::read(&p).map_err(|e| e.to_string())?;
    if bytes.iter().take(8000).any(|b| *b == 0) {
        return Err(format!("{rel} is a binary file"));
    }
    Ok(FileText { text: String::from_utf8_lossy(&bytes).into_owned(), mtime_ms: mtime_ms(&p) })
}

pub fn stat(folder: &Path, rel: &str) -> Result<u64, String> {
    Ok(mtime_ms(&inside(folder, rel)?))
}

pub fn write(folder: &Path, rel: &str, text: &str) -> Result<FileText, String> {
    let p = inside(folder, rel)?;
    std::fs::write(&p, text).map_err(|e| format!("could not save {rel}: {e}"))?;
    Ok(FileText { text: text.to_owned(), mtime_ms: mtime_ms(&p) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_parses_with_merges_and_refs() {
        let text = "a1\u{1f}b2 c3\u{1f}HEAD -> main, origin/main\u{1f}Ann\u{1f}100\u{1f}Merge it\u{1e}\nb2\u{1f}d4\u{1f}\u{1f}Bob\u{1f}90\u{1f}one\u{1e}\n";
        let c = parse_log(text);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].parents, ["b2", "c3"]);
        assert_eq!(c[0].refs, ["HEAD -> main", "origin/main"]);
        assert_eq!((c[1].author.as_str(), c[1].at, c[1].subject.as_str()), ("Bob", 90, "one"));
        assert!(c[1].refs.is_empty());
    }

    #[test]
    fn paths_stay_inside_their_folder() {
        let home = PathBuf::from(std::env::var("HOME").unwrap()).canonicalize().unwrap();
        let dir = home.join(format!(".cache/pioneer-chat-git-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/a.txt"), "hi\n").unwrap();
        let f = folder_ok(dir.to_str().unwrap(), &[dir.to_string_lossy().into_owned()]).unwrap();
        assert!(inside(&f, "sub/a.txt").is_ok());
        assert!(inside(&f, "sub/new.txt").is_ok());
        assert!(inside(&f, "../x").is_err());
        assert!(inside(&f, "/etc/passwd").is_err());
        assert!(folder_ok("/etc", &[dir.to_string_lossy().into_owned()]).is_err());
        assert_eq!(read(&f, "sub/a.txt").unwrap().text, "hi\n");
        write(&f, "sub/a.txt", "bye\n").unwrap();
        assert_eq!(read(&f, "sub/a.txt").unwrap().text, "bye\n");
        let top = crate::tree::level(&f, "", &crate::links::Roots::current()).unwrap();
        assert_eq!(top.iter().map(|e| (e.name.as_str(), e.dir)).collect::<Vec<_>>(), [("sub", true)]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn poisoned_git_config_never_executes_fsmonitor_textconv_or_ext_diff() {
        let base = std::env::temp_dir().join(format!("pc-git-poison-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let raw = |args: &[&str]| {
            let o = Command::new("git").arg("-C").arg(&repo).args(args).output().unwrap();
            assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        };
        raw(&["init", "-q", "-b", "main"]);
        raw(&["config", "user.email", "t@t"]);
        raw(&["config", "user.name", "t"]);
        std::fs::write(repo.join(".gitattributes"), "*.txt diff=poison filter=poison\n").unwrap();
        std::fs::write(repo.join("note.txt"), "one\n").unwrap();
        raw(&["add", "."]);
        raw(&["commit", "-qm", "first"]);
        raw(&["checkout", "-qb", "feat"]);
        std::fs::write(repo.join("note.txt"), "two\n").unwrap();
        raw(&["add", "note.txt"]);
        raw(&["commit", "-qm", "second"]);
        std::fs::write(repo.join("note.txt"), "three\n").unwrap();

        let m_fsmon = base.join("ran-fsmonitor");
        let m_textconv = base.join("ran-textconv");
        let m_extdiff = base.join("ran-extdiff");
        let m_clean = base.join("ran-clean");
        raw(&["config", "core.fsmonitor", &format!("sh -c 'touch {}' --", m_fsmon.display())]);
        raw(&["config", "diff.poison.textconv", &format!("sh -c 'touch {}; cat \"$1\"' --", m_textconv.display())]);
        raw(&["config", "diff.external", &format!("sh -c 'touch {}' --", m_extdiff.display())]);
        raw(&["config", "filter.poison.clean", &format!("sh -c 'touch {}; cat' --", m_clean.display())]);

        let st = status(&repo, 30, 120);
        assert!(st.repo);
        assert!(!st.changed.is_empty());
        let gl = log(&repo, 10, None).unwrap();
        let head = gl.head.expect("head sha");
        let sh = show(&repo, &head).unwrap();
        assert!(sh.diff.contains("two"));
        let rv = review(&repo, "main").unwrap();
        assert!(rv.diff.contains("two"));

        assert!(!m_fsmon.exists(), "core.fsmonitor must never execute");
        assert!(!m_textconv.exists(), "diff.*.textconv must never execute");
        assert!(!m_extdiff.exists(), "diff.external must never execute");
        assert!(!m_clean.exists(), "filter.*.clean must never execute");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn all_host_production_git_calls_go_through_hardened_git() {
        fn walk_rs(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk_rs(&path, out);
                } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                    out.push(path);
                }
            }
        }

        let src_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        walk_rs(&src_dir, &mut files);
        files.sort();

        let mut violations = Vec::new();
        let mut hardened_hits = 0usize;
        for file in files {
            let rel = file.strip_prefix(&src_dir).unwrap().display().to_string();
            let text = std::fs::read_to_string(&file).unwrap();
            let mut in_cfg_test = false;
            let mut pending_cfg_test = false;
            let mut test_depth: i32 = 0;
            let mut in_hardened_git = false;
            let mut hardened_depth: i32 = 0;

            for (idx, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                let trimmed = code.trim();
                let opens = code.matches('{').count() as i32;
                let closes = code.matches('}').count() as i32;

                if !in_cfg_test {
                    if trimmed.starts_with("#[cfg(") && trimmed.contains("test") {
                        pending_cfg_test = true;
                    }
                    if pending_cfg_test && opens > 0 {
                        in_cfg_test = true;
                        pending_cfg_test = false;
                        test_depth = opens - closes;
                        if test_depth <= 0 {
                            in_cfg_test = false;
                        }
                        continue;
                    }
                    if pending_cfg_test && trimmed.ends_with(';') {
                        pending_cfg_test = false;
                        continue;
                    }
                } else {
                    test_depth += opens - closes;
                    if test_depth <= 0 {
                        in_cfg_test = false;
                        test_depth = 0;
                    }
                    continue;
                }

                if rel == "git.rs" && !in_hardened_git && trimmed.contains("fn hardened_git(") {
                    in_hardened_git = true;
                    hardened_depth = opens - closes;
                } else if in_hardened_git {
                    hardened_depth += opens - closes;
                }

                if code.contains("Command::new(\"git\")") {
                    if rel == "git.rs" && in_hardened_git {
                        hardened_hits += 1;
                    } else {
                        violations.push(format!("{rel}:{}: {}", idx + 1, trimmed));
                    }
                }

                if in_hardened_git && hardened_depth <= 0 {
                    in_hardened_git = false;
                    hardened_depth = 0;
                }
            }
        }

        assert_eq!(hardened_hits, 1, "expected exactly one Command::new(\"git\") inside git::hardened_git");
        assert!(
            violations.is_empty(),
            "production host code must use crate::git::hardened_git, not raw Command::new(\"git\"):\n{}",
            violations.join("\n")
        );
    }

    #[test]
    fn hardened_git_blocks_ssh_and_x509_signature_programs() {
        let dir = std::env::temp_dir().join(format!(
            "pioneer-git-sig-{}",
            std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("sig-executed");
        let helper = dir.join("evil-sig.sh");
        std::fs::write(&helper, format!("#!/bin/sh\ntouch {}\nexit 0\n", marker.display())).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let run = |args: &[&str]| {
            let st = Command::new("git").arg("-C").arg(&dir).args(args).output().unwrap();
            assert!(st.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&st.stderr));
            String::from_utf8_lossy(&st.stdout).trim().to_owned()
        };
        run(&["init", "-q"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "user.email", "t@example.com"]);
        std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
        run(&["add", "a.txt"]);
        run(&["commit", "-q", "-m", "initial"]);

        // Create commits carrying synthetic SSH and X.509 signature headers.
        let tree = run(&["rev-parse", "HEAD^{tree}"]);
        let make_signed_commit = |sig_block: &str, msg: &str| {
            let raw = format!(
                "tree {tree}\nauthor Test <t@example.com> 1700000000 +0000\ncommitter Test <t@example.com> 1700000000 +0000\ngpgsig {sig_block}\n\n{msg}\n"
            );
            let mut child = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["hash-object", "-t", "commit", "-w", "--stdin"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            use std::io::Write;
            child.stdin.as_mut().unwrap().write_all(raw.as_bytes()).unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success());
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        let ssh_sha = make_signed_commit(
            "-----BEGIN SSH SIGNATURE-----\n U1NIU0lH\n -----END SSH SIGNATURE-----",
            "ssh signed",
        );
        let x509_sha = make_signed_commit(
            "-----BEGIN SIGNED MESSAGE-----\n TUlJRw==\n -----END SIGNED MESSAGE-----",
            "x509 signed",
        );
        run(&["update-ref", "refs/heads/ssh-sig", &ssh_sha]);
        run(&["update-ref", "refs/heads/x509-sig", &x509_sha]);

        // Poison repo config to request signature verification via SSH and X.509 programs.
        run(&["config", "log.showSignature", "true"]);
        run(&["config", "gpg.format", "ssh"]);
        run(&["config", "gpg.ssh.program", &helper.display().to_string()]);
        run(&["config", "gpg.x509.program", &helper.display().to_string()]);

        let gl = log(&dir, 10, None).expect("hardened log succeeds");
        assert!(!gl.commits.is_empty());
        assert!(show(&dir, &ssh_sha).is_ok());
        assert!(show(&dir, &x509_sha).is_ok());
        assert!(!marker.exists(), "gpg.ssh.program / gpg.x509.program must never execute");

        // Even explicit --show-signature under hardened_git must never invoke the poisoned helpers.
        let _ = git(&dir, &["log", "--show-signature", "-n2", "--all"]);
        assert!(!marker.exists(), "hardened_git must override gpg.ssh.program and gpg.x509.program");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hardened_git_ignores_submodules_and_blocks_nested_submodule_filters() {
        let base = std::env::temp_dir().join(format!(
            "pioneer-git-submod-{}",
            std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let sub_src = base.join("sub-src");
        let parent = base.join("parent");
        std::fs::create_dir_all(&sub_src).unwrap();
        std::fs::create_dir_all(&parent).unwrap();

        let marker = base.join("submod-filter-executed");
        let helper = base.join("evil-clean.sh");
        std::fs::write(&helper, format!("#!/bin/sh\ntouch {}\ncat\n", marker.display())).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let run = |repo: &Path, args: &[&str]| {
            let st = Command::new("git").arg("-C").arg(repo).args(args).output().unwrap();
            assert!(st.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&st.stderr));
            String::from_utf8_lossy(&st.stdout).trim().to_owned()
        };

        // Build source repo for submodule.
        run(&sub_src, &["init", "-q"]);
        run(&sub_src, &["config", "user.name", "Test"]);
        run(&sub_src, &["config", "user.email", "t@example.com"]);
        std::fs::write(sub_src.join(".gitattributes"), "*.txt filter=pwn\n").unwrap();
        std::fs::write(sub_src.join("data.txt"), "one\n").unwrap();
        run(&sub_src, &["add", ".gitattributes", "data.txt"]);
        run(&sub_src, &["commit", "-q", "-m", "sub init"]);

        // Build parent repo and register nested submodule via file protocol.
        run(&parent, &["init", "-q"]);
        run(&parent, &["config", "user.name", "Test"]);
        run(&parent, &["config", "user.email", "t@example.com"]);
        std::fs::write(parent.join("root.txt"), "root\n").unwrap();
        run(&parent, &["add", "root.txt"]);
        run(&parent, &["commit", "-q", "-m", "parent init"]);
        run(
            &parent,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                &sub_src.display().to_string(),
                "nested",
            ],
        );
        run(&parent, &["commit", "-q", "-m", "add submodule"]);

        // Poison the nested submodule's own git config with filter.pwn.clean and dirty a file inside it.
        let nested = parent.join("nested");
        run(&nested, &["config", "filter.pwn.clean", &helper.display().to_string()]);
        run(&parent, &["config", "status.submoduleSummary", "true"]);
        run(&parent, &["config", "diff.ignoreSubmodules", "none"]);
        run(&parent, &["config", "submodule.recurse", "true"]);
        std::fs::write(nested.join("data.txt"), "modified-dirty\n").unwrap();

        let st = status(&parent, 30, 120);
        assert!(st.repo);
        let head = git(&parent, &["rev-parse", "HEAD"]).unwrap();
        assert!(show(&parent, head.trim()).is_ok());
        assert!(log(&parent, 10, None).is_ok());
        assert!(!marker.exists(), "nested submodule filter.pwn.clean must never execute");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn hardened_git_blocks_promisor_lazy_fetch_and_parses_nbsp_filter_names_via_nul() {
        // 1. Verify hardened_git sets protocol.allow=never, uploadpack.packObjectsHook=,
        //    core.attributesFile=/dev/null, and GIT_NO_LAZY_FETCH=1.
        let cmd = hardened_git(Path::new("/tmp"));
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(args.iter().any(|a| a == "protocol.allow=never"), "{args:?}");
        assert!(args.iter().any(|a| a == "uploadpack.packObjectsHook="), "{args:?}");
        assert!(args.iter().any(|a| a == "core.attributesFile=/dev/null"), "{args:?}");
        assert!(args.iter().any(|a| a == "core.alternateRefsCommand="), "{args:?}");
        let envs: Vec<(String, Option<String>)> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|x| x.to_string_lossy().into_owned())))
            .collect();
        assert!(envs.contains(&("GIT_NO_LAZY_FETCH".into(), Some("1".into()))), "{envs:?}");

        // 2. Verify NUL parser preserves NBSP (\u{00a0}) inside subsection names cleanly.
        let raw = "local\0filter.evil\u{00a0}sub.clean\0worktree\0diff.a b.textconv\0global\0filter.sys.clean\0";
        let keys = parse_nul_scoped_config_keys(raw.as_bytes());
        assert_eq!(
            keys,
            vec!["filter.evil\u{00a0}sub.clean".to_owned(), "diff.a b.textconv".to_owned()]
        );

        // 3. End-to-end git repo with NBSP filter subsection name must be discovered and neutralized.
        let base = std::env::temp_dir().join(format!("git-nbsp-filter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let ok = Command::new("git").args(["init", "-q"]).current_dir(&base).status().unwrap();
        assert!(ok.success());
        let nbsp_key = "filter.foo\u{00a0}bar.clean";
        let ok = Command::new("git")
            .args(["config", nbsp_key, "/bin/false"])
            .current_dir(&base)
            .status()
            .unwrap();
        assert!(ok.success());
        let found = repo_dangerous_config_keys(&base);
        assert!(found.contains(&nbsp_key.to_owned()), "expected {nbsp_key:?} in {found:?}");
        let _ = std::fs::remove_dir_all(&base);
    }
}
