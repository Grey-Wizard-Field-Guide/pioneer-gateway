//! A repository's copies (git worktrees) as the page shows them, pure so it is unit-tested.
//!
//! The six rules for the list (accepted, fig-agent-chat-copies-in-list):
//! 1. A copy is never a folder of its own; it lives inside its repository's row.
//! 2. Folded to one line until you open it.
//! 3. Only copies that need you show: a chat, uncommitted files, or work not merged back. Merged,
//!    clean copies wait under "merged".
//! 4. One row per copy, always the same shape: name, branch, badges; its chats under it.
//! 5. Copies other tools made (Claude Code) are listed the same way, with a small mark.
//! 6. Merging or removing a copy takes its row away (it is gone from git's list, so from ours).

use std::collections::HashMap;

use wire::{CopyRow, RepoCopies};

/// The copies of one repository, split by rule 3.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Split {
    pub needs: Vec<CopyRow>,
    pub merged: Vec<CopyRow>,
}

/// Rule 3: the copies that need you (a chat, uncommitted files, work not merged back), in git's
/// order, and the merged, clean ones. A copy whose folder is gone is not shown at all.
pub fn split(c: &RepoCopies, has_chat: impl Fn(&str) -> bool) -> Split {
    let mut s = Split::default();
    for x in c.copies.iter().filter(|x| !x.missing) {
        // Removed from the chat (part 3): shown only while chats that worked there remain.
        if x.removed {
            if has_chat(&x.path) {
                s.needs.push(x.clone());
            }
            continue;
        }
        if x.needs_you(has_chat(&x.path)) {
            s.needs.push(x.clone());
        } else {
            s.merged.push(x.clone());
        }
    }
    s
}

/// Rule 2's one line: "6 copies · 5 merged" ("1 copy", "5 merged copies" when that is all).
pub fn fold_label(needs: usize, merged: usize) -> String {
    let copies = |n: usize| if n == 1 { "1 copy".to_owned() } else { format!("{n} copies") };
    match (needs, merged) {
        (0, 0) => String::new(),
        (n, 0) => copies(n),
        (0, m) => format!("{m} merged {}", if m == 1 { "copy" } else { "copies" }),
        (n, m) => format!("{} · {m} merged", copies(n)),
    }
}

/// Each copy's folder → its repository's main folder, from every answer the page holds.
pub fn root_map(answers: &HashMap<String, RepoCopies>) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for c in answers.values() {
        for x in &c.copies {
            m.insert(x.path.clone(), c.root.clone());
        }
    }
    m
}

/// The repository a folder belongs to when it is a copy: the copy's own folder only. A folder inside
/// a copy is a folder of its own (as any subfolder of a repository is).
pub fn root_of<'a>(map: &'a HashMap<String, String>, folder: &str) -> Option<&'a String> {
    map.get(folder)
}

/// Where a new copy will go, as the host makes it: `<repository>-worktrees/<last part of the
/// branch>` beside the repository, `-2`, `-3`, … when the page knows that folder is taken.
pub fn copy_path(root: &str, branch: &str, taken: &[String]) -> String {
    let root = root.trim_end_matches('/');
    let name = branch.trim().trim_end_matches('/').rsplit('/').next().unwrap_or("").to_owned();
    let (parent, repo) = root.rsplit_once('/').unwrap_or(("", root));
    let base = format!("{parent}/{repo}-worktrees");
    let mut p = format!("{base}/{name}");
    let mut n = 2;
    while taken.iter().any(|t| t == &p) {
        p = format!("{base}/{name}-{n}");
        n += 1;
    }
    p
}

/// Behind and ahead as the menus show them: "↓257 ↑1"; nothing when level.
pub fn behind_ahead(behind: u32, ahead: u32) -> String {
    match (behind, ahead) {
        (0, 0) => String::new(),
        (b, 0) => format!("↓{b}"),
        (0, a) => format!("↑{a}"),
        (b, a) => format!("↓{b} ↑{a}"),
    }
}

/// The host's refusals, read (`working:…`, `uncommitted:<n>`, `clash:…`, `in-copy:<path>`, `exists:…`;
/// finishing: `dirty:<n>␟<folder>`, `conflict:<files>`, `not-checked-out:<words>`).
#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    /// An agent works in the folder: its name, its chat's name, its session.
    Working { agent: String, chat: String, session: String },
    Uncommitted(u32),
    Clash(String),
    InCopy(String),
    /// The folder a merge goes into has uncommitted changes: how many, and the folder.
    Dirty(u32, String),
    /// A merge that conflicted, stopped and undone: the files.
    Conflict(Vec<String>),
    Other(String),
}

pub fn refusal(e: &str) -> Refusal {
    if let Some(w) = e.strip_prefix("working:") {
        let mut it = w.split('\u{1f}');
        return Refusal::Working {
            agent: it.next().unwrap_or("an agent").to_owned(),
            chat: it.next().unwrap_or("").to_owned(),
            session: it.next().unwrap_or("").to_owned(),
        };
    }
    if let Some(n) = e.strip_prefix("uncommitted:") {
        return Refusal::Uncommitted(n.trim().parse().unwrap_or(0));
    }
    if let Some(c) = e.strip_prefix("clash:") {
        return Refusal::Clash(c.to_owned());
    }
    if let Some(p) = e.strip_prefix("in-copy:") {
        return Refusal::InCopy(p.to_owned());
    }
    if let Some(d) = e.strip_prefix("dirty:") {
        let (n, f) = d.split_once('\u{1f}').unwrap_or((d, ""));
        return Refusal::Dirty(n.trim().parse().unwrap_or(0), f.to_owned());
    }
    if let Some(c) = e.strip_prefix("conflict:") {
        return Refusal::Conflict(c.split('\u{1f}').map(str::to_owned).filter(|f| !f.is_empty()).collect());
    }
    let e = e.strip_prefix("not-checked-out:").unwrap_or(e);
    Refusal::Other(e.strip_prefix("exists:").unwrap_or(e).to_owned())
}

/// A Git view's mode, kept as the pane's first `open` entry: one branch's history, or a
/// comparison of two. Returns the label and the range git reads.
pub fn git_mode(open: &[String]) -> Option<(&'static str, String)> {
    let m = open.first()?;
    if let Some(b) = m.strip_prefix("history:") {
        return Some(("history", b.to_owned()));
    }
    if let Some(r) = m.strip_prefix("compare:") {
        return Some(("compare", r.to_owned()));
    }
    // Review changes (part 3): this folder's branch against the branch it goes into; git reads
    // the commits on it that are not in that one.
    if let Some(into) = m.strip_prefix("review:") {
        return Some(("review", format!("{into}..HEAD")));
    }
    None
}

/// The branch a review is against, from its range ("main..HEAD" → "main").
pub fn review_into(range: &str) -> &str {
    range.strip_suffix("..HEAD").unwrap_or(range)
}

/// "1 commit", "3 commits"; "1 file", ….
pub fn count_words(n: u32, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(name: &str, uncommitted: u32, ahead: u32, by: Option<&str>) -> CopyRow {
        CopyRow {
            path: format!("/r-worktrees/{name}"),
            name: name.into(),
            branch: Some(format!("spike/{name}")),
            uncommitted,
            ahead,
            behind: 3,
            merged: ahead == 0,
            made_by: by.map(Into::into),
            missing: false,
            removed: false,
        }
    }

    #[test]
    fn copies_split_by_the_six_rules() {
        let c = RepoCopies {
            root: "/r".into(),
            root_branch: Some("main".into()),
            copies: vec![
                copy("dofm", 17, 1, None),
                copy("relief", 0, 0, None),
                copy("chatty", 0, 0, None),
                copy("agent-a3", 0, 0, Some("Claude Code")),
                copy("b4", 1, 0, None),
                CopyRow { missing: true, ..copy("gone", 0, 1, None) },
                CopyRow { removed: true, ..copy("removed-chatty", 0, 1, None) },
                CopyRow { removed: true, ..copy("removed-quiet", 0, 0, None) },
            ],
        };
        let s = split(&c, |p| p.ends_with("/chatty") || p.ends_with("/removed-chatty"));
        let names = |v: &[CopyRow]| v.iter().map(|x| x.name.clone()).collect::<Vec<_>>();
        // A removed copy stays only while its chats do.
        assert_eq!(names(&s.needs), ["dofm", "chatty", "b4", "removed-chatty"]);
        assert_eq!(names(&s.merged), ["relief", "agent-a3"]);
        assert_eq!(s.merged[1].made_by.as_deref(), Some("Claude Code"));
        assert_eq!(fold_label(s.needs.len(), s.merged.len()), "4 copies · 2 merged");
        assert_eq!(fold_label(1, 2), "1 copy · 2 merged");
        assert_eq!(fold_label(0, 1), "1 merged copy");
        assert_eq!(fold_label(0, 0), "");
    }

    #[test]
    fn a_copy_leads_to_its_repository_and_new_ones_go_beside_it() {
        let mut a = HashMap::new();
        a.insert("/p/r".to_owned(), RepoCopies { root: "/p/r".into(), root_branch: None, copies: vec![CopyRow { path: "/p/r-worktrees/x".into(), ..Default::default() }] });
        let m = root_map(&a);
        assert_eq!(root_of(&m, "/p/r-worktrees/x").map(String::as_str), Some("/p/r"));
        assert_eq!(root_of(&m, "/p/r-worktrees/x/sub"), None);
        assert_eq!(root_of(&m, "/p/r-worktrees/xy"), None);
        assert_eq!(copy_path("/p/r", "spike/heat-map", &[]), "/p/r-worktrees/heat-map");
        assert_eq!(copy_path("/p/r", "other/heat-map", &["/p/r-worktrees/heat-map".into()]), "/p/r-worktrees/heat-map-2");
        assert_eq!(behind_ahead(257, 1), "↓257 ↑1");
        assert_eq!(behind_ahead(0, 0), "");
    }

    #[test]
    fn refusals_and_modes_read() {
        assert_eq!(refusal("working:builder\u{1f}New session\u{1f}s1"), Refusal::Working { agent: "builder".into(), chat: "New session".into(), session: "s1".into() });
        assert_eq!(refusal("uncommitted:3"), Refusal::Uncommitted(3));
        assert!(matches!(refusal("clash:error: x would be overwritten"), Refusal::Clash(_)));
        assert_eq!(refusal("in-copy:/a/b"), Refusal::InCopy("/a/b".into()));
        assert_eq!(refusal("exists:a branch x is already here"), Refusal::Other("a branch x is already here".into()));
        assert_eq!(git_mode(&["history:main".into()]), Some(("history", "main".into())));
        assert_eq!(git_mode(&["compare:main...side".into()]), Some(("compare", "main...side".into())));
        assert_eq!(git_mode(&[]), None);
        assert_eq!(git_mode(&["review:main".into()]), Some(("review", "main..HEAD".into())));
        assert_eq!(review_into("digest-rebuild..HEAD"), "digest-rebuild");
        assert_eq!(refusal("dirty:3\u{1f}/r"), Refusal::Dirty(3, "/r".into()));
        assert_eq!(refusal("conflict:a.txt\u{1f}b/c.rs"), Refusal::Conflict(vec!["a.txt".into(), "b/c.rs".into()]));
        assert_eq!(refusal("not-checked-out:old is not checked out"), Refusal::Other("old is not checked out".into()));
        assert_eq!(count_words(1, "commit"), "1 commit");
        assert_eq!(count_words(2, "file"), "2 files");
    }
}
