//! What the composer attaches (turn 47): a folder's entries for `@` path completion, files pasted or
//! dropped by their paths, and pasted images kept with the chat in the host's state.
//!
//! - **`list`:** one folder of a session's folder, resolved under `links`' rules (turn 44), so `@`
//!   never lists what the Code view would refuse.
//! - **`attach`:** a file manager's paths. Inside the session's folder they resolve as any path
//!   there; outside it, a file must be under a home root with no hidden name on its way (`links`'
//!   rules 2 and 3), or it is refused. An image's bytes come back for the tray; a small text file
//!   inside the folder comes back with its text (sent embedded); anything else is a link.
//! - **Images:** an image block's bytes are written once to `state/images/<session>/<sha256>.<ext>`,
//!   and the transcript of record keeps the block without its bytes, naming the file in
//!   `_meta.agentChat.image`. The page shows it from `/images/<session>/<file>`. Nothing is written
//!   in the person's folder.

use std::path::{Component, Path, PathBuf};

use agent_client_protocol_schema::v1::ContentBlock;
use base64::Engine;
use sha2::{Digest, Sha256};
use wire::{AttachFile, Copied, MAX_COPY, MAX_EMBED, MAX_IMAGE, MAX_UPLOAD, PathEntry, Uploaded};

use crate::links::Roots;

/// Entries listed for one folder, at most.
const MAX_LIST: usize = 2000;

/// `dir` (relative to `folder`, "" for the folder) listed: folders first, then files, by name.
pub fn list(folder: &Path, dir: &str, roots: &Roots) -> Result<Vec<PathEntry>, String> {
    let dir = dir.trim_matches('/');
    let real = if dir.is_empty() { folder.to_path_buf() } else { crate::links::resolve(folder, Path::new(dir), roots)? };
    if !real.is_dir() {
        return Err(format!("{dir} is not a folder"));
    }
    let mut out = Vec::new();
    for e in std::fs::read_dir(&real).map_err(|e| e.to_string())?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let rel = if dir.is_empty() { name.clone() } else { format!("{dir}/{name}") };
        let t = e.file_type().ok();
        let (is_dir, size) = if t.is_some_and(|t| t.is_symlink()) {
            // Through a link only where the rules let it lead.
            match crate::links::resolve(folder, Path::new(&rel), roots) {
                Ok(r) if r.is_dir() => (true, 0),
                Ok(r) if r.is_file() => (false, std::fs::metadata(&r).map(|m| m.len()).unwrap_or(0)),
                _ => continue,
            }
        } else {
            let m = e.metadata().ok();
            (t.is_some_and(|t| t.is_dir()), m.map(|m| m.len()).unwrap_or(0))
        };
        out.push(PathEntry { name, dir: is_dir, size: if is_dir { 0 } else { size }, ignored: false });
        if out.len() >= MAX_LIST {
            break;
        }
    }
    out.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

/// `~/…` or `/…` as an absolute path (turn 48).
pub fn expand(p: &str) -> Option<PathBuf> {
    let p = p.trim();
    if let Some(rest) = p.strip_prefix("~/").or_else(|| (p == "~").then_some("")) {
        return std::env::var_os("HOME").map(|h| PathBuf::from(h).join(rest));
    }
    p.starts_with('/').then(|| PathBuf::from(p))
}

/// A folder anywhere on the machine (`@/…`, `@~/…`), listed under `links`' rules: only what is
/// under a home root with nothing hidden, and, in a folder above a root (`/`, `/mnt`), only the
/// way down to one. Hidden names are never listed here.
pub fn list_abs(dir: &str, roots: &Roots) -> Result<Vec<PathEntry>, String> {
    let spelled = expand(dir).ok_or_else(|| format!("{dir} is not a full path"))?;
    let real = crate::links::resolve_abs(&spelled, roots)?;
    if !real.is_dir() {
        return Err(format!("{dir} is not a folder"));
    }
    let mut out = Vec::new();
    for e in std::fs::read_dir(&real).map_err(|e| e.to_string())?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(child) = crate::links::resolve_abs(&spelled.join(&name), roots) else { continue };
        let Ok(m) = std::fs::metadata(&child) else { continue };
        // Above a root, only folders on the way down to one.
        if !roots.allows(&child) && !(m.is_dir() && roots.above_a_root(&child)) {
            continue;
        }
        out.push(PathEntry { name, dir: m.is_dir(), size: if m.is_dir() { 0 } else { m.len() }, ignored: false });
        if out.len() >= MAX_LIST {
            break;
        }
    }
    out.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

/// A file name kept as it is, but safe as one name in a folder.
fn safe_name(name: &str) -> String {
    let n: String = name.chars().map(|c| if c == '/' || c == '\\' || c == '\0' { '_' } else { c }).collect();
    let n = n.trim().trim_start_matches('.').to_owned();
    if n.is_empty() { "file".into() } else { n }
}

/// A file the browser gave without a path (turn 48), kept with the chat in the host's state:
/// `uploads/<session>/<sha256, 16>/<name>`.
pub fn upload(uploads_dir: &Path, session: &str, name: &str, data: &str) -> Result<Uploaded, String> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(data.trim()).map_err(|_| "not base64".to_string())?;
    if bytes.len() as u64 > MAX_UPLOAD {
        return Err(format!("over {} MB", MAX_UPLOAD / 1024 / 1024));
    }
    let hex: String = Sha256::digest(&bytes).iter().take(8).map(|b| format!("{b:02x}")).collect();
    let name = safe_name(name);
    let dir = uploads_dir.join(session_dir(session)).join(&hex);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(&name);
    if !path.exists() {
        std::fs::write(&path, &bytes).map_err(|e| e.to_string())?;
    }
    Ok(Uploaded { id: format!("{}/{hex}/{name}", session_dir(session)), size: bytes.len() as u64 })
}

/// An upload's file, if `id` names one (`<session>/<hex>/<name>`, nothing else).
pub fn upload_path(uploads_dir: &Path, id: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = id.split('/').collect();
    let [s, h, n] = parts.as_slice() else { return None };
    let ok = session_dir(s) == *s && !s.is_empty() && h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()) && safe_name(n) == *n;
    ok.then(|| uploads_dir.join(s).join(h).join(n)).filter(|p| p.is_file())
}

/// A free name beside `p`: `name-2.ext`, `name-3.ext`, …
fn free_beside(p: &Path) -> PathBuf {
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..).map(|n| p.with_file_name(format!("{stem}-{n}{ext}"))).find(|c| !c.exists()).unwrap_or_else(|| p.to_path_buf())
}

/// Copy an upload or a file elsewhere into `folder` at `to` (turn 48). Never overwrites: a taken
/// name answers `exists` with a free name to offer instead.
pub fn copy_in(folder: &Path, uploads_dir: &Path, upload: Option<&str>, path: Option<&str>, to: &str, roots: &Roots) -> Result<Copied, String> {
    let src: PathBuf = match (upload, path) {
        (Some(id), _) => upload_path(uploads_dir, id).ok_or_else(|| "that upload is gone".to_string())?,
        (None, Some(p)) => {
            let spelled = expand(&decode_uri(p)).ok_or_else(|| format!("{p} is not a full path"))?;
            let real = match crate::files::resolve_with(folder, &spelled.display().to_string(), roots) {
                Some((_, real)) => real,
                None => crate::links::resolve_abs(&spelled, roots)?,
            };
            if !real.is_file() || !roots.allows(&real) && !real.starts_with(folder) {
                return Err(format!("{p} is not a file you may copy"));
            }
            real
        }
        (None, None) => return Err("nothing to copy".into()),
    };
    let size = std::fs::metadata(&src).map_err(|e| e.to_string())?.len();
    if size > MAX_COPY {
        return Err(format!("over {} MB: copy it yourself", MAX_COPY / 1024 / 1024));
    }
    let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let to = to.trim().trim_start_matches("./");
    let rel = if to.is_empty() || to.ends_with('/') { format!("{to}{name}") } else { to.to_owned() };
    let dest = crate::links::resolve(folder, Path::new(&rel), roots)?;
    if !dest.starts_with(folder) {
        return Err(format!("{rel} is outside the folder"));
    }
    let suggest = |d: &Path| d.strip_prefix(folder).ok().map(|r| r.display().to_string());
    if dest.exists() {
        return Ok(Copied { rel: None, exists: true, suggestion: suggest(&free_beside(&dest)) });
    }
    let mut out = match std::fs::OpenOptions::new().write(true).create_new(true).open(&dest) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(Copied { rel: None, exists: true, suggestion: suggest(&free_beside(&dest)) }),
        Err(e) => return Err(format!("{rel}: {e}")),
    };
    let mut inp = std::fs::File::open(&src).map_err(|e| e.to_string())?;
    std::io::copy(&mut inp, &mut out).map_err(|e| e.to_string())?;
    Ok(Copied { rel: suggest(&dest), exists: false, suggestion: None })
}

/// A type for a file name, enough for the composer and the agents.
pub fn mime_of(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "md" | "markdown" => "text/markdown",
        "html" | "htm" => "text/html",
        "csv" => "text/csv",
        "txt" | "rs" | "py" | "toml" | "yaml" | "yml" | "js" | "ts" | "css" | "sh" | "log" | "c" | "h" | "go" | "java" | "rb" | "lua" | "ini" | "cfg" | "xml" => "text/plain",
        _ => "application/octet-stream",
    }
}

/// Text, if `bytes` read as text (UTF-8, no NUL in the first 8000 bytes).
fn as_text(bytes: &[u8]) -> Option<String> {
    if bytes.iter().take(8000).any(|b| *b == 0) {
        return None;
    }
    String::from_utf8(bytes.to_vec()).ok()
}

/// Files pasted or dropped by their absolute paths (or `file://` URIs), described for the composer.
pub fn attach(folder: &Path, paths: &[String], roots: &Roots) -> Vec<AttachFile> {
    paths.iter().map(|p| attach_one(folder, p, roots)).collect()
}

fn decode_uri(raw: &str) -> String {
    let raw = raw.trim();
    let path = raw.strip_prefix("file://").map(|r| r.strip_prefix("localhost").unwrap_or(r)).unwrap_or(raw);
    // Percent-decoding, as file managers write spaces and other characters.
    let b = path.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&path[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn attach_one(folder: &Path, raw: &str, roots: &Roots) -> AttachFile {
    let path = decode_uri(raw);
    let path = expand(&path).map(|p| p.display().to_string()).unwrap_or(path);
    let name = Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone());
    let mut f = AttachFile { path: path.clone(), name: name.clone(), mime: mime_of(&name).to_owned(), ..Default::default() };
    let p = Path::new(&path);
    if !p.is_absolute() {
        f.error = Some("not a full path".into());
        return f;
    }
    // Inside the session's folder, by the same resolution as any path there.
    let (real, rel) = match crate::files::resolve_with(folder, &path, roots) {
        Some((rel, real)) => (real, Some(rel)),
        None => {
            // Outside it: under a home root, nothing hidden on the way, no `..`.
            if p.components().any(|c| matches!(c, Component::ParentDir)) {
                f.error = Some("a path with .. is not attached".into());
                return f;
            }
            let hidden_on_way = p.components().any(|c| matches!(c, Component::Normal(n) if n.to_string_lossy().starts_with('.')));
            match crate::links::resolve_abs(p, roots) {
                Ok(r) if roots.allows(&r) && !hidden_on_way => (r, None),
                Ok(_) => {
                    f.error = Some("outside your home folders, or hidden: not attached".into());
                    return f;
                }
                Err(e) if e.starts_with("no such") => {
                    f.error = Some("no such file".into());
                    return f;
                }
                Err(_) => {
                    f.error = Some("outside your home folders, or hidden: not attached".into());
                    return f;
                }
            }
        }
    };
    let Ok(meta) = std::fs::metadata(&real) else {
        f.error = Some("no such file".into());
        return f;
    };
    if meta.is_dir() {
        f.error = Some("a folder: use @ to point at it".into());
        return f;
    }
    f.size = meta.len();
    f.rel = rel;
    if wire::image_ext(&f.mime).is_some() {
        if f.size > MAX_IMAGE {
            f.error = Some(format!("over {} MB", MAX_IMAGE / 1024 / 1024));
            return f;
        }
        match std::fs::read(&real) {
            Ok(b) => f.image = Some(base64::engine::general_purpose::STANDARD.encode(b)),
            Err(e) => f.error = Some(e.to_string()),
        }
        return f;
    }
    if f.rel.is_some() && f.size <= MAX_EMBED {
        if let Ok(b) = std::fs::read(&real) {
            f.text = as_text(&b);
            if f.text.is_some() && f.mime == "application/octet-stream" {
                f.mime = "text/plain".into();
            }
        }
    }
    f
}

/// A session id as a folder name in the state (ACP ids are free text).
pub fn session_dir(session: &str) -> String {
    session.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

/// The prompt's blocks as the record keeps them: each image's bytes written once to
/// `images_dir/<session>/<sha256>.<ext>`, and the block kept without them, naming the file. The
/// agent still gets the blocks as sent. An image that can't be kept stays as it is.
pub fn record_blocks(images_dir: &Path, session: &str, blocks: &[ContentBlock]) -> Vec<ContentBlock> {
    blocks
        .iter()
        .map(|b| match b {
            ContentBlock::Image(i) if !i.data.is_empty() => match store_image(images_dir, session, &i.data, &i.mime_type) {
                Some(file) => {
                    let mut kept = i.clone();
                    kept.data = String::new();
                    let mut meta = kept.meta.clone().unwrap_or_default();
                    meta.insert("agentChat".into(), serde_json::json!({ "image": file }));
                    kept.meta = Some(meta);
                    ContentBlock::Image(kept)
                }
                None => b.clone(),
            },
            // An attached file's bytes stay in the upload (turn 48); the record names it.
            ContentBlock::Resource(r) => match &r.resource {
                agent_client_protocol_schema::v1::EmbeddedResourceResource::BlobResourceContents(bl) if !bl.blob.is_empty() => {
                    let mut kept = r.clone();
                    let mut bl = bl.clone();
                    bl.blob = String::new();
                    kept.resource = agent_client_protocol_schema::v1::EmbeddedResourceResource::BlobResourceContents(bl);
                    ContentBlock::Resource(kept)
                }
                _ => b.clone(),
            },
            _ => b.clone(),
        })
        .collect()
}

/// Write one image; its name in the store (`<session>/<sha256>.<ext>`).
pub fn store_image(images_dir: &Path, session: &str, data: &str, mime: &str) -> Option<String> {
    let ext = wire::image_ext(mime)?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data.trim()).ok()?;
    if bytes.len() as u64 > MAX_IMAGE {
        return None;
    }
    let digest = Sha256::digest(&bytes);
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let dir = images_dir.join(session_dir(session));
    std::fs::create_dir_all(&dir).ok()?;
    let name = format!("{hex}.{ext}");
    let path = dir.join(&name);
    if !path.exists() {
        let tmp = dir.join(format!("{name}.tmp"));
        std::fs::write(&tmp, &bytes).ok()?;
        std::fs::rename(&tmp, &path).ok()?;
    }
    Some(format!("{}/{name}", session_dir(session)))
}

/// An image for a chat's tray kept at once: the unsent message then holds only its name.
pub fn keep_image(images_dir: &Path, session: &str, mime: &str, data: &str) -> Result<wire::KeptImage, String> {
    if wire::image_ext(mime).is_none() {
        return Err(format!("{mime} is not an image the chat keeps"));
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(data.trim()).map_err(|_| "its bytes did not arrive whole".to_string())?;
    if bytes.len() as u64 > MAX_IMAGE {
        return Err(format!("over {} MB", MAX_IMAGE / 1024 / 1024));
    }
    let file = store_image(images_dir, session, data, mime).ok_or_else(|| "the host could not write it".to_string())?;
    Ok(wire::KeptImage { file, size: bytes.len() as u64 })
}

/// The prompt's image blocks given by reference (`_meta.agentChat.image`, no bytes) with
/// their bytes put back from the host's kept file, as the agents take them. One that can't be read
/// is an error: the message is not sent without it.
pub fn fill_images(images_dir: &Path, blocks: &[ContentBlock]) -> Result<Vec<ContentBlock>, String> {
    blocks
        .iter()
        .map(|b| match b {
            ContentBlock::Image(i) if i.data.is_empty() => {
                let token = i.meta.as_ref().and_then(|m| m.get("agentChat")).and_then(|a| a.get("token")).and_then(|t| t.as_str()).unwrap_or("an image").to_owned();
                let file = wire::stored_image(b).ok_or_else(|| format!("{token} has no picture"))?;
                let (session, name) = file.split_once('/').ok_or_else(|| format!("{token}: no such kept image"))?;
                let path = image_path(images_dir, session, name).ok_or_else(|| format!("{token}: no such kept image"))?;
                let bytes = std::fs::read(&path).map_err(|_| format!("{token}: the host no longer has its picture"))?;
                let mut full = i.clone();
                full.data = base64::engine::general_purpose::STANDARD.encode(bytes);
                Ok(ContentBlock::Image(full))
            }
            _ => Ok(b.clone()),
        })
        .collect()
}

/// A stored image's path, if `session` and `file` name one (`image_name_ok`).
pub fn image_path(images_dir: &Path, session: &str, file: &str) -> Option<PathBuf> {
    if !wire::image_name_ok(file) || session.is_empty() || session_dir(session) != session {
        return None;
    }
    Some(images_dir.join(session).join(file))
}

/// A kept picture (`<chat>/<file>`) copied into another chat's place (turn 108: a fork's copy of its
/// original's icon): the copy's `<chat>/<file>`, or `None` when the original's file can't be read.
pub fn copy_kept_image(images_dir: &Path, kept: &str, to_session: &str) -> Option<String> {
    let (from, name) = kept.split_once('/')?;
    let src = image_path(images_dir, from, name)?;
    let dir = images_dir.join(session_dir(to_session));
    std::fs::create_dir_all(&dir).ok()?;
    let dst = dir.join(name);
    if !dst.exists() {
        let tmp = dir.join(format!("{name}.tmp"));
        std::fs::copy(&src, &tmp).ok()?;
        std::fs::rename(&tmp, &dst).ok()?;
    }
    Some(format!("{}/{name}", session_dir(to_session)))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_forks_icon_picture_is_its_own_copy() {
        let dir = std::env::temp_dir().join(format!("icon-copy-{}", std::process::id()));
        let images = dir.join("images");
        let sha = "b".repeat(64);
        std::fs::create_dir_all(images.join("s1")).unwrap();
        std::fs::write(images.join("s1").join(format!("{sha}.png")), b"png").unwrap();
        let got = copy_kept_image(&images, &format!("s1/{sha}.png"), "s2").unwrap();
        assert_eq!(got, format!("s2/{sha}.png"));
        assert_eq!(std::fs::read(images.join("s2").join(format!("{sha}.png"))).unwrap(), b"png");
        assert_eq!(copy_kept_image(&images, "../x/y.png", "s3"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_kept_image_goes_to_the_agent_with_its_bytes() {
        use agent_client_protocol_schema::v1::ImageContent;
        let d = tmp("keep");
        let png = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nnot really");
        let k = keep_image(&d, "s 1", "image/png", &png).unwrap();
        assert!(k.file.starts_with("s_1/") && k.file.ends_with(".png") && k.size == 18);
        assert!(keep_image(&d, "s 1", "image/png", "!!").is_err());
        assert!(keep_image(&d, "s 1", "image/svg+xml", &png).is_err());
        let mut meta = serde_json::Map::new();
        meta.insert("agentChat".into(), serde_json::json!({ "token": "image1", "image": k.file }));
        let by_ref = ContentBlock::Image(ImageContent::new(String::new(), "image/png".to_owned()).meta(meta.clone()));
        let filled = fill_images(&d, &[ContentBlock::from("look [image1]".to_owned()), by_ref]).unwrap();
        match &filled[1] {
            ContentBlock::Image(i) => assert_eq!(i.data, png),
            other => panic!("{other:?}"),
        }
        // Gone from the host: not sent.
        std::fs::remove_file(d.join(&k.file)).unwrap();
        let by_ref = ContentBlock::Image(ImageContent::new(String::new(), "image/png".to_owned()).meta(meta));
        assert!(fill_images(&d, &[by_ref]).unwrap_err().contains("image1"));
    }

    #[test]
    fn uploads_are_kept_and_copied_in_without_overwriting() {
        let base = tmp("upload");
        let folder = base.join("work");
        std::fs::create_dir_all(folder.join("docs")).unwrap();
        let state = base.join("state");
        let roots = Roots { roots: vec![base.clone()] };
        assert_eq!(safe_name("../x.pdf"), "_x.pdf");
        let up = upload(&state, "s 1", "board.pdf", "JVBERi0=").unwrap();
        assert!(up.id.starts_with("s_1/") && up.id.ends_with("/board.pdf") && up.size == 5);
        assert!(upload_path(&state, "s_1/../../x").is_none());
        let c = copy_in(&folder, &state, Some(&up.id), None, "docs/", &roots).unwrap();
        assert_eq!(c.rel.as_deref(), Some("docs/board.pdf"));
        assert_eq!(std::fs::read(folder.join("docs/board.pdf")).unwrap(), b"%PDF-");
        // Taken: never overwritten; a free name is offered.
        std::fs::write(folder.join("docs/board.pdf"), "mine").unwrap();
        let c = copy_in(&folder, &state, Some(&up.id), None, "docs/board.pdf", &roots).unwrap();
        assert!(c.exists && c.rel.is_none());
        assert_eq!(c.suggestion.as_deref(), Some("docs/board-2.pdf"));
        assert_eq!(std::fs::read_to_string(folder.join("docs/board.pdf")).unwrap(), "mine");
        // From elsewhere under home; never out of the folder; never a hidden source.
        std::fs::write(base.join("far.txt"), "far").unwrap();
        std::fs::create_dir_all(base.join(".ssh")).unwrap();
        std::fs::write(base.join(".ssh/id"), "k").unwrap();
        let c = copy_in(&folder, &state, None, Some(&base.join("far.txt").display().to_string()), "", &roots).unwrap();
        assert_eq!(c.rel.as_deref(), Some("far.txt"));
        assert!(copy_in(&folder, &state, None, Some(&base.join(".ssh/id").display().to_string()), "", &roots).is_err());
        assert!(copy_in(&folder, &state, Some(&up.id), None, "../out.pdf", &roots).is_err());
    }

    #[test]
    fn the_machine_lists_only_under_home_roots_and_never_hidden() {
        let base = tmp("abs");
        std::fs::create_dir_all(base.join("Projects/a")).unwrap();
        std::fs::create_dir_all(base.join(".config")).unwrap();
        std::fs::write(base.join("notes.md"), "n").unwrap();
        std::os::unix::fs::symlink(base.join(".config"), base.join("cfg")).unwrap();
        std::os::unix::fs::symlink("/etc", base.join("etc")).unwrap();
        let roots = Roots { roots: vec![base.clone()] };
        let names: Vec<String> = list_abs(&base.display().to_string(), &roots).unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names, vec!["Projects", "notes.md"]);
        // Above the root: only the way down.
        let parent = base.parent().unwrap();
        let up: Vec<String> = list_abs(&parent.display().to_string(), &roots).unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(up, vec![base.file_name().unwrap().to_string_lossy().into_owned()]);
        assert!(list_abs("/etc", &roots).is_err());
        assert!(list_abs(&base.join(".config").display().to_string(), &roots).is_err());
        assert!(list_abs(&base.join("cfg").display().to_string(), &roots).is_err());
        assert!(list_abs(&base.join("Projects/../.config").display().to_string(), &roots).is_err());
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("attach-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    #[test]
    fn lists_folders_first_and_never_dot_git() {
        let f = tmp("list");
        std::fs::create_dir_all(f.join("src/harness")).unwrap();
        std::fs::create_dir_all(f.join(".git")).unwrap();
        std::fs::write(f.join("src/harness/run.py"), "x").unwrap();
        std::fs::write(f.join("README.md"), "hello").unwrap();
        std::fs::write(f.join(".env.example"), "a").unwrap();
        let roots = Roots { roots: vec![f.clone()] };
        let top = list(&f, "", &roots).unwrap();
        let names: Vec<_> = top.iter().map(|e| (e.name.as_str(), e.dir)).collect();
        assert_eq!(names, vec![("src", true), (".env.example", false), ("README.md", false)]);
        assert_eq!(top[2].size, 5);
        let sub = list(&f, "src/harness/", &roots).unwrap();
        assert_eq!(sub.len(), 1);
        assert_eq!(sub[0].name, "run.py");
        assert!(list(&f, "../", &roots).is_err());
        assert!(list(&f, "README.md", &roots).is_err());
    }

    #[test]
    fn attaches_inside_embedded_outside_marked_and_refuses_hidden() {
        let base = tmp("attach");
        let folder = base.join("work");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(base.join(".secret")).unwrap();
        std::fs::write(folder.join("notes.txt"), "the notes").unwrap();
        std::fs::write(base.join("outside.bin"), [0u8, 1, 2]).unwrap();
        std::fs::write(base.join(".secret/key"), "k").unwrap();
        std::fs::write(base.join("shot one.png"), [137u8, 80, 78, 71]).unwrap();
        let roots = Roots { roots: vec![base.clone()] };
        let paths = vec![
            format!("file://{}", folder.join("notes.txt").display()),
            base.join("outside.bin").display().to_string(),
            base.join(".secret/key").display().to_string(),
            format!("file://{}", base.join("shot%20one.png").display()),
            folder.display().to_string(),
        ];
        let got = attach(&folder, &paths, &roots);
        assert_eq!(got[0].rel.as_deref(), Some("notes.txt"));
        assert_eq!(got[0].text.as_deref(), Some("the notes"));
        assert_eq!(got[1].rel, None);
        assert_eq!(got[1].size, 3);
        assert!(got[1].error.is_none() && got[1].text.is_none());
        assert!(got[2].error.is_some());
        assert_eq!(got[3].name, "shot one.png");
        assert_eq!(got[3].image.as_deref(), Some("iVBORw=="));
        assert!(got[4].error.is_some());
    }

    #[test]
    fn images_are_kept_once_in_the_state_and_the_record_drops_their_bytes() {
        let d = tmp("images");
        let block = ContentBlock::Image(agent_client_protocol_schema::v1::ImageContent::new("iVBORw==", "image/png"));
        let kept = record_blocks(&d, "sess/1", &[ContentBlock::from("hi [image1]"), block.clone(), block]);
        let file = wire::stored_image(&kept[1]).unwrap();
        assert!(file.starts_with("sess_1/") && file.ends_with(".png"));
        assert_eq!(wire::stored_image(&kept[2]).unwrap(), file);
        if let ContentBlock::Image(i) = &kept[1] {
            assert!(i.data.is_empty());
        }
        let (s, f) = file.split_once('/').unwrap();
        let p = image_path(&d, s, f).unwrap();
        assert_eq!(std::fs::read(p).unwrap(), vec![137u8, 80, 78, 71]);
        assert_eq!(std::fs::read_dir(d.join("sess_1")).unwrap().count(), 1);
        assert!(image_path(&d, "..", f).is_none());
        assert!(image_path(&d, s, "x.svg").is_none());
        assert!(image_path(&d, s, "../../etc.png").is_none());
    }
}
