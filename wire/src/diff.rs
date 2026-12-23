//! Line diffs, one way for the whole chat: the thread's edit cards, the gate and the review.

use similar::{ChangeTag, TextDiff};

/// One line of a diff view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// A hunk header: where it starts in the old and the new text (1-based).
    Hunk { old_start: usize, new_start: usize },
    Same { old: usize, new: usize, text: String },
    Added { new: usize, text: String },
    Removed { old: usize, text: String },
}

/// The diff of `old` → `new`, with `context` unchanged lines around each change. Line numbers
/// start at `first_line` (a snippet's place in its file, or 1).
pub fn lines(old: &str, new: &str, context: usize, first_line: usize) -> Vec<Line> {
    let diff = TextDiff::from_lines(old, new);
    let mut out = Vec::new();
    for group in diff.grouped_ops(context) {
        let (Some(first), Some(_)) = (group.first(), group.last()) else { continue };
        out.push(Line::Hunk {
            old_start: first.old_range().start + first_line,
            new_start: first.new_range().start + first_line,
        });
        for op in &group {
            for change in diff.iter_changes(op) {
                let text = change.value().trim_end_matches('\n').to_owned();
                let old_i = change.old_index().map(|i| i + first_line);
                let new_i = change.new_index().map(|i| i + first_line);
                out.push(match change.tag() {
                    ChangeTag::Equal => Line::Same { old: old_i.unwrap_or(0), new: new_i.unwrap_or(0), text },
                    ChangeTag::Insert => Line::Added { new: new_i.unwrap_or(0), text },
                    ChangeTag::Delete => Line::Removed { old: old_i.unwrap_or(0), text },
                });
            }
        }
    }
    out
}

/// Lines added and removed.
pub fn counts(old: &str, new: &str) -> (usize, usize) {
    let diff = TextDiff::from_lines(old, new);
    let (mut a, mut r) = (0, 0);
    for c in diff.iter_all_changes() {
        match c.tag() {
            ChangeTag::Insert => a += 1,
            ChangeTag::Delete => r += 1,
            ChangeTag::Equal => {}
        }
    }
    (a, r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_lines() {
        let l = lines("a\nb\nc\n", "a\nB\nc\n", 1, 10);
        assert_eq!(l[0], Line::Hunk { old_start: 10, new_start: 10 });
        assert!(l.contains(&Line::Removed { old: 11, text: "b".into() }));
        assert!(l.contains(&Line::Added { new: 11, text: "B".into() }));
        assert_eq!(counts("a\nb\n", "a\nc\nd\n"), (2, 1));
    }
}
