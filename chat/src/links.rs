//! File links: which paths an agent mentions are files inside its session's folder.
//!
//! The mount provides a [`FileLinks`] as context (`use_context_provider`); a component asks it
//! about a path while rendering, and draws a link only once the host has said the path is a file
//! inside the folder. Unknown paths are asked for once, in batches; until the answer comes they are
//! plain text. A Pioneer mount that provides no `FileLinks` gets plain text everywhere.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use dioxus::prelude::*;

/// What the host said about a path.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolved {
    Missing,
    File { rel: String, abs: String },
}

#[derive(Clone)]
pub struct FileLinks {
    /// (session id, path as written) → answer.
    pub cache: Signal<HashMap<(String, String), Resolved>>,
    /// Paths already asked for, so a render never asks twice.
    asked: Rc<RefCell<HashSet<(String, String)>>>,
    /// The mount's batcher: sends `host/resolve_paths`.
    ask: Coroutine<(String, String)>,
}

impl FileLinks {
    pub fn new(cache: Signal<HashMap<(String, String), Resolved>>, ask: Coroutine<(String, String)>) -> Self {
        Self { cache, asked: Rc::default(), ask }
    }

    /// The file a path names in a session, if the host has said it is one. Subscribes the caller,
    /// so a link appears when the answer arrives.
    pub fn lookup(&self, session: &str, raw: &str) -> Option<(String, String)> {
        let key = (session.to_owned(), raw.to_owned());
        match self.cache.read().get(&key) {
            Some(Resolved::File { rel, abs }) => return Some((rel.clone(), abs.clone())),
            Some(Resolved::Missing) => return None,
            None => {}
        }
        if self.asked.borrow_mut().insert(key.clone()) {
            self.ask.send(key);
        }
        None
    }
}

impl FileLinks {
    /// Ask again about every path that was not a file in this session: a tool call just finished and
    /// may have made one. The components reading those answers re-render and ask anew.
    pub fn forget_missing(&self, session: &str) {
        let mut cache = self.cache;
        let missing: Vec<(String, String)> = cache
            .peek()
            .iter()
            .filter(|((s, _), r)| s == session && **r == Resolved::Missing)
            .map(|(k, _)| k.clone())
            .collect();
        if missing.is_empty() {
            return;
        }
        let mut asked = self.asked.borrow_mut();
        let mut c = cache.write();
        for k in missing {
            asked.remove(&k);
            c.remove(&k);
        }
    }
}

/// Files that open in the Browser pane: web pages and PDFs (images and Markdown open in Code).
pub fn browser_shows(rel: &str) -> bool {
    let ext = rel.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(ext.as_str(), "html" | "htm" | "pdf")
}

/// `/files/<session>/<rel>`, each segment percent-encoded.
pub fn file_url(session: &str, rel: &str) -> String {
    encoded(format!("{}/{}/", wire::FILES_PATH, session), rel)
}

/// `/folder-files/<folder key>/<rel>`: a file of a folder the host knows, for Code's
/// image and Markdown views, which may have no chat.
pub fn folder_file_url(folder: &str, rel: &str) -> String {
    encoded(format!("{}/{}/", wire::FOLDER_FILES_PATH, wire::folder_key(folder)), rel)
}

/// A path in a folder, from a page in it (`base`, the page's own path in the folder): `None` if it
/// leaves the folder, names a web address, or is empty. An absolute path inside `folder` is taken as
/// its path in it. A `#part` or `?query` is dropped.
pub fn in_folder(folder: &str, base: &str, raw: &str) -> Option<String> {
    let raw = raw.split(['#', '?']).next().unwrap_or("").trim();
    if raw.is_empty() || raw.contains("://") || raw.starts_with("mailto:") || raw.starts_with("data:") {
        return None;
    }
    let joined = if raw.starts_with('/') {
        raw.strip_prefix(folder.trim_end_matches('/'))?.strip_prefix('/')?.to_owned()
    } else {
        let dir = base.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        if dir.is_empty() { raw.to_owned() } else { format!("{dir}/{raw}") }
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in joined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn encoded(mut out: String, rel: &str) -> String {
    for (i, seg) in rel.split('/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        for b in seg.bytes() {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

/// Strip a `file://` URI prefix (percent-decoding `%XX` bytes) so standard Markdown `[a](file:///abs/path#L10-L20)`
/// links resolve identically to plain paths. Non-`file://` inputs are returned untouched.
pub fn strip_file_scheme(s: &str) -> std::borrow::Cow<'_, str> {
    let Some(rest) = s.strip_prefix("file://") else {
        return std::borrow::Cow::Borrowed(s);
    };
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.contains('%') {
        return std::borrow::Cow::Borrowed(rest);
    }
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    std::borrow::Cow::Owned(String::from_utf8_lossy(&out).into_owned())
}

/// A path as written, split from a trailing line or line-range suffix (`:12`, `:12:4`, `:12-20`, `#L12`, `#L12-L20`, `#L12-20`).
pub fn split_line_range(s: &str) -> (&str, Option<u32>, Option<u32>) {
    if let Some((p, tail)) = s.rsplit_once("#L") {
        if let Ok(n) = tail.parse::<u32>() {
            return (p, Some(n), None);
        }
        if let Some((a, b)) = tail.split_once('-') {
            let b = b.strip_prefix('L').unwrap_or(b);
            if let (Ok(start), Ok(end)) = (a.parse::<u32>(), b.parse::<u32>()) {
                return (p, Some(start), Some(end));
            }
        }
    }
    if let Some((p, tail)) = s.rsplit_once(':') {
        if let Some((a, b)) = tail.split_once('-') {
            if let (Ok(start), Ok(end)) = (a.parse::<u32>(), b.parse::<u32>()) {
                return (p, Some(start), Some(end));
            }
        }
    }
    let mut path = s;
    let mut line = None;
    // Up to two trailing `:number`s; the first one from the left is the line.
    for _ in 0..2 {
        if let Some((p, n)) = path.rsplit_once(':') {
            if let Ok(v) = n.parse::<u32>() {
                line = Some(v);
                path = p;
                continue;
            }
        }
        break;
    }
    (path, line, None)
}

/// A path as written, split from a trailing `:line` (or `:line:col`, `:line-end`, `#L12`, `#L12-L20`).
pub fn split_line(s: &str) -> (&str, Option<u32>) {
    let (p, l, _) = split_line_range(s);
    (p, l)
}

/// Does this word look like a file path (before asking the host)? A name with an extension, or a
/// path with a slash and an extension (including `file://` URIs); never an http(s)/mailto URL.
pub fn looks_like_path(word: &str) -> bool {
    let stripped = strip_file_scheme(word);
    let (p, _) = split_line(&stripped);
    if p.is_empty() || p.contains("://") || p.starts_with("mailto:") || p.chars().any(char::is_whitespace) {
        return false;
    }
    let last = p.rsplit('/').next().unwrap_or(p);
    match last.rsplit_once('.') {
        Some((stem, ext)) => {
            !stem.is_empty()
                && (1..=10).contains(&ext.len())
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
                && ext.chars().any(|c| c.is_ascii_alphabetic())
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_and_markdown_open_in_code_pages_and_pdfs_in_a_tab() {
        for f in ["shot.png", "a.JPG", "b.jpeg", "c.gif", "d.webp", "e.svg", "README.md", "notes.markdown", "x.txt"] {
            assert!(!browser_shows(f), "{f} should open in Code");
        }
        for f in ["index.html", "page.htm", "paper.pdf"] {
            assert!(browser_shows(f), "{f} should open in a browser tab");
        }
    }

    #[test]
    fn a_pages_paths_stay_in_its_folder() {
        assert_eq!(in_folder("/w", "README.md", "docs/a.md").as_deref(), Some("docs/a.md"));
        assert_eq!(in_folder("/w", "docs/a.md", "b.md#part").as_deref(), Some("docs/b.md"));
        assert_eq!(in_folder("/w", "docs/a.md", "../img/s.png").as_deref(), Some("img/s.png"));
        assert_eq!(in_folder("/w", "docs/a.md", "./c.md").as_deref(), Some("docs/c.md"));
        assert_eq!(in_folder("/w", "docs/a.md", "../../etc/passwd"), None);
        assert_eq!(in_folder("/w", "a.md", "/w/docs/x.md").as_deref(), Some("docs/x.md"));
        assert_eq!(in_folder("/w", "a.md", "/etc/passwd"), None);
        assert_eq!(in_folder("/w", "a.md", "/wx/a.md"), None);
        assert_eq!(in_folder("/w", "a.md", "https://x.y/a.md"), None);
        assert_eq!(folder_file_url("/w", "docs/a b.png"), format!("/folder-files/{}/docs/a%20b.png", wire::folder_key("/w")));
    }

    #[test]
    fn paths() {
        assert_eq!(split_line("greet.py:2"), ("greet.py", Some(2)));
        assert_eq!(split_line("src/a.rs:10:4"), ("src/a.rs", Some(10)));
        assert_eq!(split_line("a.md#L7"), ("a.md", Some(7)));
        assert_eq!(split_line_range("a.md#L10-L20"), ("a.md", Some(10), Some(20)));
        assert_eq!(split_line_range("a.md#L10-20"), ("a.md", Some(10), Some(20)));
        assert_eq!(split_line_range("src/a.rs:10-20"), ("src/a.rs", Some(10), Some(20)));
        assert_eq!(strip_file_scheme("file:///abs/my%20file.md#L10-L20"), "/abs/my file.md#L10-L20");
        assert!(looks_like_path("file:///abs/notes.md#L10-L20"));
        assert!(looks_like_path("helloworld.html"));
        assert!(looks_like_path("try-here/greet.py:2"));
        assert!(looks_like_path("try-here/greet.py:10-20"));
        assert!(!looks_like_path("https://x.y/a.html"));
        assert!(!looks_like_path("e.g."));
        assert!(!looks_like_path("3.14"));
        assert!(!looks_like_path("hello"));
        assert_eq!(file_url("s1", "dir/a b.html"), "/files/s1/dir/a%20b.html");
    }
}
