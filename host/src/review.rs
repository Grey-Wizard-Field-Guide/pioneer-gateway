//! A session's changed files: what harness-acp kept before the session first touched each one
//! (`<review dir>/<session>/index.json` and its `.before` blobs), and the file as it is now.
//!
//! Nothing here trusts the page or the index file for a path:
//! - the session id must be a plain id;
//! - its folder under the review dir must really be under it;
//! - a blob must be one file name in that folder;
//! - the session's folder comes from the host's own session list, not the index;
//! - every file read, copied over or removed must really be inside that folder.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use wire::{FileDecision, Review, ReviewFile};

pub type Decisions = HashMap<(String, String), FileDecision>;

#[derive(serde::Deserialize)]
struct Index {
    files: std::collections::BTreeMap<String, Entry>,
}

#[derive(serde::Deserialize)]
struct Entry {
    existed: bool,
    #[serde(default)]
    blob: Option<String>,
}

fn read_text(p: &Path) -> Option<String> {
    if !p.is_file() {
        return None;
    }
    std::fs::read(p).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// A plain id: letters, digits, `-` and `_` only.
pub fn plain_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 200 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The session's folder in the review dir, if the id is plain and the folder really is under it.
fn session_dir(review_dir: &Path, session_id: &str) -> Option<PathBuf> {
    if !plain_id(session_id) {
        return None;
    }
    let root = review_dir.canonicalize().ok()?;
    let sdir = root.join(session_id).canonicalize().ok()?;
    (sdir.parent() == Some(root.as_path())).then_some(sdir)
}

/// A blob: one file name, a file directly in `sdir`.
fn blob_path(sdir: &Path, blob: &str) -> Option<PathBuf> {
    let mut parts = Path::new(blob).components();
    let (Some(std::path::Component::Normal(name)), None) = (parts.next(), parts.next()) else { return None };
    let p = sdir.join(name).canonicalize().ok()?;
    (p.parent() == Some(sdir) && p.is_file()).then_some(p)
}

/// `rel` inside `folder` (which must exist): the path, if it does not leave the folder. A file that
/// is gone is judged by its parent folder.
fn inside(folder: &Path, rel: &str) -> Option<PathBuf> {
    let root = folder.canonicalize().ok()?;
    let rel = Path::new(rel);
    if rel.is_absolute() || rel.components().any(|c| !matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir)) {
        return None;
    }
    let p = root.join(rel);
    let real = match p.canonicalize() {
        Ok(r) => r,
        Err(_) => p.parent()?.canonicalize().ok()?.join(p.file_name()?),
    };
    (real.starts_with(&root) && real != root).then_some(real)
}

fn index(sdir: &Path) -> Option<Index> {
    std::fs::read_to_string(sdir.join("index.json")).ok().and_then(|t| serde_json::from_str(&t).ok())
}

/// The review of a session whose folder (from the host's session list) is `folder`.
pub fn load(review_dir: &Path, session_id: &str, folder: Option<&Path>, decisions: &Decisions) -> Review {
    let empty = || Review { session_id: session_id.to_owned(), ..Default::default() };
    let (Some(sdir), Some(folder)) = (session_dir(review_dir, session_id), folder) else { return empty() };
    let Some(index) = index(&sdir) else { return empty() };
    let files = index
        .files
        .iter()
        .filter_map(|(rel, e)| {
            let path = inside(folder, rel)?;
            let before = if e.existed { e.blob.as_deref().and_then(|b| blob_path(&sdir, b)).and_then(|b| read_text(&b)) } else { None };
            Some(ReviewFile {
                path: path.display().to_string(),
                display: rel.clone(),
                before,
                after: read_text(&path),
                decision: decisions
                    .get(&(session_id.to_owned(), path.display().to_string()))
                    .copied()
                    .unwrap_or(FileDecision::Undecided),
            })
        })
        .collect();
    Review { session_id: session_id.to_owned(), folder: folder.display().to_string(), files }
}

/// Put a file back as it was before the session first touched it.
pub fn restore(review_dir: &Path, session_id: &str, folder: &Path, path: &str) -> Result<(), String> {
    let sdir = session_dir(review_dir, session_id).ok_or("no review kept for this session")?;
    let index = index(&sdir).ok_or("no review kept for this session")?;
    let (target, entry) = index
        .files
        .iter()
        .find_map(|(rel, e)| inside(folder, rel).filter(|p| p.display().to_string() == path).map(|p| (p, e)))
        .ok_or("this session did not change that file")?;
    match (entry.existed, &entry.blob) {
        (true, Some(blob)) => {
            let from = blob_path(&sdir, blob).ok_or("the file's earlier content is not where it should be")?;
            std::fs::copy(from, &target).map(|_| ()).map_err(|e| e.to_string())
        }
        (false, _) => {
            if target.is_dir() {
                std::fs::remove_dir(&target).map_err(|e| e.to_string())
            } else if target.exists() {
                std::fs::remove_file(&target).map_err(|e| e.to_string())
            } else {
                Ok(())
            }
        }
        (true, None) => Err("the file's earlier content was not kept".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("pioneer-chat-review-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let review = base.join("review");
        let folder = base.join("work");
        let outside = base.join("outside");
        for d in [&review.join("s1"), &folder, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(folder.join("a.txt"), "now").unwrap();
        std::fs::write(review.join("s1/a.before"), "then").unwrap();
        std::fs::write(outside.join("secret"), "keep").unwrap();
        (review, folder, outside)
    }

    #[test]
    fn plain_ids_only() {
        assert!(plain_id("01a12c65-0000-7692-bf96-000000000001"));
        assert!(plain_id("983fab3e46ba4635af2b0f4ac346b0cf"));
        for bad in ["", "..", "../x", "a/b", "s1/../../etc", "a b", "x:y", "/abs"] {
            assert!(!plain_id(bad), "{bad}");
        }
    }

    #[test]
    fn a_good_review_restores() {
        let (review, folder, _) = setup("good");
        std::fs::write(review.join("s1/index.json"), r#"{"folder":"/ignored","files":{"a.txt":{"existed":true,"blob":"a.before"}}}"#).unwrap();
        let r = load(&review, "s1", Some(&folder), &Decisions::new());
        assert_eq!(r.files.len(), 1);
        assert_eq!(r.files[0].before.as_deref(), Some("then"));
        let p = r.files[0].path.clone();
        restore(&review, "s1", &folder, &p).unwrap();
        assert_eq!(std::fs::read_to_string(folder.join("a.txt")).unwrap(), "then");
    }

    #[test]
    fn traversal_ids_blobs_and_paths_are_refused() {
        let (review, folder, outside) = setup("bad");
        // A session id that climbs out of the review dir.
        std::fs::create_dir_all(review.parent().unwrap().join("evil")).unwrap();
        std::fs::write(review.parent().unwrap().join("evil/index.json"), r#"{"folder":"/","files":{"a.txt":{"existed":false}}}"#).unwrap();
        assert!(load(&review, "../evil", Some(&folder), &Decisions::new()).files.is_empty());
        assert!(restore(&review, "../evil", &folder, &folder.join("a.txt").display().to_string()).is_err());
        // A blob that climbs out, and files outside the folder (by `..` and by absolute path).
        std::fs::write(
            review.join("s1/index.json"),
            r#"{"folder":"/","files":{
                "a.txt":{"existed":true,"blob":"../../outside/secret"},
                "../outside/secret":{"existed":false},
                "/etc/hostname":{"existed":false}}}"#,
        )
        .unwrap();
        let r = load(&review, "s1", Some(&folder), &Decisions::new());
        assert_eq!(r.files.len(), 1, "only a.txt is inside the folder");
        assert_eq!(r.files[0].before, None, "the climbing blob is not read");
        assert!(restore(&review, "s1", &folder, &folder.join("a.txt").display().to_string()).is_err());
        assert!(restore(&review, "s1", &folder, &outside.join("secret").display().to_string()).is_err());
        assert_eq!(std::fs::read_to_string(outside.join("secret")).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(folder.join("a.txt")).unwrap(), "now");
        // A link inside the folder that points out of it.
        std::os::unix::fs::symlink(outside.join("secret"), folder.join("link")).unwrap();
        std::fs::write(review.join("s1/index.json"), r#"{"folder":"/","files":{"link":{"existed":false}}}"#).unwrap();
        assert!(load(&review, "s1", Some(&folder), &Decisions::new()).files.is_empty());
        assert!(restore(&review, "s1", &folder, &folder.join("link").display().to_string()).is_err());
        assert!(outside.join("secret").exists());
    }
}
