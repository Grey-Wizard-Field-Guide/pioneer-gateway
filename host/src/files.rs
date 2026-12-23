//! A session's folder, read-only: which paths are files inside it, and serving them to a browser
//! tab at `/files/<session id>/<path>`. Anything outside the folder is refused: `..`, absolute paths
//! elsewhere and symlinks that lead out are all caught by resolving the real path first.

use std::path::{Path, PathBuf};

/// `raw` (relative to `folder`, or absolute, or `~/…`) as a file in `folder`: (relative, absolute).
/// It may leave the folder only through a link, under the rules in `links` (turn 44).
pub fn resolve(folder: &Path, raw: &str) -> Option<(String, PathBuf)> {
    resolve_with(folder, raw, &crate::links::Roots::current())
}

pub fn resolve_with(folder: &Path, raw: &str, roots: &crate::links::Roots) -> Option<(String, PathBuf)> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let root = folder.canonicalize().ok()?;
    let candidate = if let Some(rest) = raw.strip_prefix("~/") {
        PathBuf::from(std::env::var_os("HOME")?).join(rest)
    } else {
        PathBuf::from(raw)
    };
    // As spelled from the folder: a relative path is; an absolute one is the part after the
    // nearest folder above it that is this folder (however it was reached, e.g. `~/Projects/…`).
    let rel = if candidate.is_absolute() {
        let mut at = candidate.clone();
        loop {
            if at.canonicalize().ok().as_deref() == Some(root.as_path()) {
                break candidate.strip_prefix(&at).ok()?.to_path_buf();
            }
            if !at.pop() {
                return None;
            }
        }
    } else {
        candidate
    };
    let real = crate::links::resolve(&root, &rel, roots).ok()?;
    if !real.is_file() {
        return None;
    }
    // A file in the folder by its real place; one through a link by its spelling.
    let shown = match real.strip_prefix(&root) {
        Ok(r) => r.display().to_string(),
        Err(_) => rel.components().filter(|c| matches!(c, std::path::Component::Normal(_))).collect::<PathBuf>().display().to_string(),
    };
    Some((shown, real))
}

/// The type a browser needs to show a file itself. Text the browser would download (markdown,
/// source) is sent as plain text, so it reads in the tab.
pub fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("pdf") => "application/pdf",
        Some("wasm") => "application/wasm",
        // Videos: the browser's player takes these; M4V is MP4 by another name.
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("mkv") => "video/x-matroska",
        // Sounds (turn 105): played by the Editor's player; text/plain made Chromium refuse them in a page.
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("ogg" | "oga" | "opus") => "audio/ogg",
        Some("flac") => "audio/flac",
        Some("m4a") => "audio/mp4",
        Some("aac") => "audio/aac",
        Some("weba") => "audio/webm",
        Some("woff2") => "font/woff2",
        _ => "text/plain; charset=utf-8",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_outside() {
        let dir = std::env::temp_dir().join(format!("agent-chat-files-{}", std::process::id()));
        let inside = dir.join("folder");
        std::fs::create_dir_all(inside.join("sub")).unwrap();
        std::fs::write(inside.join("sub/a.html"), "<p>a</p>").unwrap();
        std::fs::write(dir.join("secret.txt"), "no").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("secret.txt"), inside.join("link.txt")).unwrap();
        assert_eq!(resolve(&inside, "sub/a.html").map(|r| r.0), Some("sub/a.html".into()));
        assert_eq!(resolve(&inside, "sub/../sub/a.html").map(|r| r.0), Some("sub/a.html".into()));
        assert!(resolve(&inside, "../secret.txt").is_none());
        assert!(resolve(&inside, dir.join("secret.txt").to_str().unwrap()).is_none());
        assert!(resolve(&inside, "link.txt").is_none(), "a symlink leading out is refused");
        assert!(resolve(&inside, "sub").is_none(), "a folder is not a file");
        assert!(resolve(&inside, "missing.html").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn videos_have_their_types() {
        for (f, t) in [("a.mp4", "video/mp4"), ("b.M4V", "video/mp4"), ("c.webm", "video/webm"), ("d.mov", "video/quicktime"), ("e.mkv", "video/x-matroska")] {
            assert_eq!(content_type(Path::new(f)), t, "{f}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_folder_inside_workspace_resolves_cleanly() {
        // Tier 0 replacement for Playwright `links` group: a symlinked subfolder pointing inside
        // the workspace resolves files cleanly, while a symlinked folder pointing outside is refused.
        let dir = std::env::temp_dir().join(format!("agent-chat-files-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = dir.join("workspace");
        let outside = dir.join("outside");
        std::fs::create_dir_all(ws.join(".claude/skills/the-loop")).unwrap();
        std::fs::create_dir_all(ws.join("skills")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(ws.join(".claude/skills/the-loop/SKILL.md"), "# loop\n").unwrap();
        std::fs::write(outside.join("secret.md"), "nope\n").unwrap();
        std::os::unix::fs::symlink(Path::new("../.claude/skills/the-loop"), ws.join("skills/the-loop")).unwrap();
        std::os::unix::fs::symlink(&outside, ws.join("skills/escape")).unwrap();

        let got = resolve(&ws, "skills/the-loop/SKILL.md");
        assert!(got.is_some(), "in-workspace symlink folder must resolve its file");
        assert!(got.unwrap().1.ends_with("SKILL.md"));
        assert!(resolve(&ws, "skills/escape/secret.md").is_none(), "out-of-workspace symlink folder must be refused");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
