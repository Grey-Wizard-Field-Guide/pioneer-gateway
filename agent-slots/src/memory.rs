//! The sweep's one question (`memory-sweep-every-agent`, "The sweep asks every agent"): which conversations an agent has, as documents memory's client reads, each with the
//! label to read it under. Every agent answers the same thing ([`MemoryKeys::conversations`](crate::MemoryKeys)); the
//! Gateway's sweep asks each one and names none. How far each goes is memory's client's own count, never the Gateway's.
//!
//! An optional field of the Memory part of the entry, not a slot of its own (a slot would add a line to Settings ›
//! Agents), so the interface stays at 3.
//!
//! - An agent that keeps files of its own answers with its top-level conversation files, from a listing of its own
//!   folder: never a sub-agent's or a side file (memory's client expands each conversation into its pieces), and no
//!   conversation file is opened to answer.
//! - An agent whose chats are captured from the Gateway's own record answers with [`from_spools`]: the spool documents
//!   the Gateway has already written for its chats, handed in as [`Spools`] (as the file index is handed in its
//!   [`Home`]), since an agent crate cannot reach the Gateway's state otherwise.
//! - No lock key is in the answer: keys are taken only for what is sent, as before.

use std::path::{Path, PathBuf};

use crate::Home;

/// One of an agent's top-level conversations, as a document memory's client reads; or, at most once per home, the
/// folder an agent keeps its conversation files in (its folder entry), from which memory's client reads only what no
/// conversation file leads to (sessions whose file is gone, their side and memory files). Memory's client takes a
/// folder entry only under the label of an agent whose folder it knows how to read, and refuses it otherwise.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Conversation {
    /// The label the client reads it under (the agent's own files' label, or the spool label the Gateway picks).
    pub host: String,
    /// The document itself.
    pub path: PathBuf,
}

/// The spool documents the Gateway has written for one agent's chats (the chat's, its explorers', its earlier
/// branches'), each with the label a send of it goes under. Handed in by the Gateway for the agent it asks, so it holds
/// that agent's chats only; a listing of the Gateway's spool folder, never a document opened.
pub trait Spools: Send + Sync {
    fn documents(&self) -> Vec<Conversation>;
}

/// No spool documents: what an agent is handed where the Gateway keeps none for it (a test, a check).
pub struct NoSpools;

impl Spools for NoSpools {
    fn documents(&self) -> Vec<Conversation> {
        Vec::new()
    }
}

/// The answer of an agent whose chats are captured from the Gateway's own record: the spool documents it is handed,
/// in order, each once.
pub fn from_spools(_: &Home, spools: &dyn Spools) -> Vec<Conversation> {
    let mut out = spools.documents();
    out.sort();
    out.dedup();
    out
}

/// The answer of an agent that keeps files of its own with `agent-file-index` on: the files the home's index holds a
/// record of that `top` takes and whose folded state `keep` takes (a sub-agent's file can be told apart by its
/// record), so no conversation file is opened. `listed` is its top-level files from a listing of its folder: one the
/// index has no record of yet is queued for the index's worker (an ask that never waits, so never reads) and answered
/// once folded, the next time the sweep asks; a record behind its file is queued too. `None`: the index keeps no records (the flag off); the agent answers
/// from its listing.
pub fn from_index(
    h: &Home,
    fold: Option<&'static crate::index::Fold>,
    listed: &[PathBuf],
    top: impl Fn(&Path) -> bool,
    keep: impl Fn(&Path, &crate::index::Indexed) -> bool,
) -> Option<Vec<PathBuf>> {
    let records = h.index.records(fold)?;
    let mut out: Vec<PathBuf> = records.iter().filter(|(p, i)| top(p) && keep(p, i)).map(|(p, _)| p.clone()).collect();
    let known: std::collections::HashSet<&Path> = records.iter().map(|(p, _)| p.as_path()).collect();
    // Queued, never waited on: a listed file with no record, and a record behind its file (brought up to its end).
    for p in listed.iter().filter(|p| !known.contains(p.as_path())).chain(records.iter().filter(|(_, i)| !i.whole).map(|(p, _)| p)) {
        let _ = h.index.ask(p, fold, std::time::Duration::ZERO);
    }
    out.sort();
    Some(out)
}

/// Every file under `dir` (down to `depth` folders below it) whose name `keep` takes, from folder listings only (no file
/// is opened), in order. Hidden names are left out. A missing folder: none.
pub fn files_under(dir: &Path, depth: usize, keep: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((d, n)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            match e.file_type() {
                Ok(t) if t.is_dir() && n < depth => stack.push((e.path(), n + 1)),
                Ok(t) if t.is_file() && keep(&name) => out.push(e.path()),
                _ => {}
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Given(Vec<Conversation>);

    impl Spools for Given {
        fn documents(&self) -> Vec<Conversation> {
            self.0.clone()
        }
    }

    /// The spool answer is what the Gateway hands in, in order and each once; with none handed in, none.
    #[test]
    fn from_spools_answers_what_it_is_handed() {
        let home = Home::with_vars(&[], |_| None);
        let c = |p: &str| Conversation { host: "x".into(), path: PathBuf::from(p) };
        let got = from_spools(&home, &Given(vec![c("/s/b.json"), c("/s/a.json"), c("/s/b.json")]));
        assert_eq!(got, vec![c("/s/a.json"), c("/s/b.json")]);
        assert!(from_spools(&home, &NoSpools).is_empty());
    }

    /// A listing: the names kept, to the depth asked, hidden names and folders left out.
    #[test]
    fn files_under_lists_without_reading() {
        let d = std::env::temp_dir().join(format!("slots-files-under-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("a/b/c")).unwrap();
        for f in ["x.jsonl", "a/y.jsonl", "a/b/z.jsonl", "a/b/c/deep.jsonl", "a/.hidden.jsonl", "a/no.txt"] {
            std::fs::write(d.join(f), "").unwrap();
        }
        let got: Vec<String> = files_under(&d, 2, |n| n.ends_with(".jsonl")).iter().map(|p| p.strip_prefix(&d).unwrap().display().to_string()).collect();
        assert_eq!(got, vec!["a/b/z.jsonl", "a/y.jsonl", "x.jsonl"]);
        assert!(files_under(&d.join("none"), 2, |_| true).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
