//! Pictures a tool returns: kept once with the chat, the page given only where.
//!
//! On every `tool_call` / `tool_call_update` the host forwards, records or reads back, [`lift`] writes
//! each picture's bytes once to `<state>/images/<session>/<sha256>.<ext>` (where pasted images go,
//! `attach::store_image`'s rule) and leaves the update without them:
//!
//! - an image block in `content` (Codex's image generation, Claude's `Read` of a picture, an MCP tool's
//!   picture) keeps no bytes and names its file in `_meta.agentChat.image`;
//! - an image in `rawOutput` (Claude's `{type: image, source: {data}}`, Codex MCP's
//!   `result.content[] {type: image, data}`) has its `data` emptied and `_agentChat` beside it naming the
//!   file, pixels and size (`wire::shows::OUT_KEY`);
//! - a picture the agent names by its path (Codex's `view_image`, a `resource_link`) is read when the
//!   folder's rules allow it (`files`, `links`: in the folder, or under home with nothing hidden) and
//!   kept the same way, with its path;
//! - the update's `_meta.agentChat.images` lists them all, once each, in order.
//!
//! An update already lifted (it has the list) is left alone, so reading back is safe on any record.
//! The memory gets what it got before: [`restore`] puts the bytes back for our harness's chats, which
//! the memory reads from this record (Claude's and Codex's go from their own files, untouched).

use std::path::{Path, PathBuf};

use base64::Engine;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use wire::shows::{OUT_KEY, ToolImage};

/// The most one tool picture may weigh to be kept (bigger ones stay as they came).
const MAX_TOOL_IMAGE: usize = 64 * 1024 * 1024;

/// A picture's pixels from its header: PNG, GIF, JPEG, WebP.
pub fn image_size(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() >= 24 && b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some((u32::from_be_bytes(b[16..20].try_into().ok()?), u32::from_be_bytes(b[20..24].try_into().ok()?)));
    }
    if b.len() >= 10 && (b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a")) {
        return Some((u16::from_le_bytes([b[6], b[7]]) as u32, u16::from_le_bytes([b[8], b[9]]) as u32));
    }
    if b.len() >= 30 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        match &b[12..16] {
            b"VP8X" => {
                let w = 1 + (b[24] as u32 | (b[25] as u32) << 8 | (b[26] as u32) << 16);
                let h = 1 + (b[27] as u32 | (b[28] as u32) << 8 | (b[29] as u32) << 16);
                return Some((w, h));
            }
            b"VP8 " => return Some((u16::from_le_bytes([b[26], b[27]]) as u32 & 0x3fff, u16::from_le_bytes([b[28], b[29]]) as u32 & 0x3fff)),
            b"VP8L" => {
                let v = u32::from_le_bytes(b[21..25].try_into().ok()?);
                return Some(((v & 0x3fff) + 1, ((v >> 14) & 0x3fff) + 1));
            }
            _ => return None,
        }
    }
    if b.len() >= 4 && b[0] == 0xff && b[1] == 0xd8 {
        let mut i = 2;
        while i + 9 < b.len() {
            if b[i] != 0xff {
                i += 1;
                continue;
            }
            let m = b[i + 1];
            if m == 0xd8 || m == 0x01 || (0xd0..=0xd7).contains(&m) || m == 0xff {
                i += if m == 0xff { 1 } else { 2 };
                continue;
            }
            let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
            if matches!(m, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
                return Some((u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32, u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32));
            }
            i += 2 + len;
        }
    }
    None
}

/// The type of a picture's bytes, whatever its block said.
pub fn mime_of_bytes(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(b"\x89PNG") {
        Some("image/png")
    } else if b.starts_with(&[0xff, 0xd8]) {
        Some("image/jpeg")
    } else if b.starts_with(b"GIF8") {
        Some("image/gif")
    } else if b.len() > 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Write one picture's bytes once (`<session>/<sha256>.<ext>`); what the page is told of it.
pub fn keep_bytes(images_dir: &Path, session: &str, bytes: &[u8], mime: &str) -> Option<ToolImage> {
    if bytes.is_empty() || bytes.len() > MAX_TOOL_IMAGE {
        return None;
    }
    let mime = mime_of_bytes(bytes).unwrap_or(mime);
    let ext = wire::image_ext(mime)?;
    let hex: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
    let sdir = crate::attach::session_dir(session);
    let dir = images_dir.join(&sdir);
    let name = format!("{hex}.{ext}");
    let path = dir.join(&name);
    if !path.exists() {
        std::fs::create_dir_all(&dir).ok()?;
        let tmp = dir.join(format!("{name}.tmp"));
        std::fs::write(&tmp, bytes).ok()?;
        std::fs::rename(&tmp, &path).ok()?;
    }
    let (w, h) = image_size(bytes).unwrap_or((0, 0));
    Some(ToolImage { file: format!("{sdir}/{name}"), w, h, bytes: bytes.len() as u64, path: None, name: None })
}

fn keep_b64(images_dir: &Path, session: &str, data: &str, mime: &str) -> Option<ToolImage> {
    // A `data:` address is taken as its bytes too.
    let data = data.split_once(";base64,").map(|(_, d)| d).unwrap_or(data);
    let bytes = base64::engine::general_purpose::STANDARD.decode(data.trim()).ok()?;
    keep_bytes(images_dir, session, &bytes, mime)
}

/// Where a lifted update may read a picture the agent named by its path.
pub struct Reach<'a> {
    pub folder: Option<&'a Path>,
    pub roots: &'a crate::links::Roots,
}

/// A picture file the agent named, if the folder's rules let the chat read it: inside the folder, or
/// under home with nothing hidden on the way.
fn readable(reach: &Reach, raw: &str) -> Option<PathBuf> {
    let raw = raw.strip_prefix("file://").unwrap_or(raw);
    wire::image_ext(crate::attach::mime_of(raw))?;
    if let Some(folder) = reach.folder {
        if let Some((_, real)) = crate::files::resolve_with(folder, raw, reach.roots) {
            return Some(real);
        }
    }
    let p = Path::new(raw);
    if !p.is_absolute() || p.components().any(|c| matches!(c, std::path::Component::Normal(n) if n.to_string_lossy().starts_with('.'))) {
        return None;
    }
    let real = crate::links::resolve_abs(p, reach.roots).ok()?;
    (reach.roots.allows(&real) && real.is_file()).then_some(real)
}

fn push(list: &mut Vec<ToolImage>, img: ToolImage) {
    if !list.iter().any(|x| x.file == img.file) {
        list.push(img);
    }
}

/// Read an allowed picture file from disk (checking `readable()` and `MAX_TOOL_IMAGE` via metadata
/// before reading bytes) and add it to `list`.
fn lift_path(images_dir: &Path, session: &str, reach: &Reach, raw: &str, list: &mut Vec<ToolImage>) {
    let Some(real) = readable(reach, raw) else { return };
    let Ok(meta) = std::fs::metadata(&real) else { return };
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_TOOL_IMAGE as u64 {
        return;
    }
    let Ok(bytes) = std::fs::read(&real) else { return };
    if let Some(mut img) = keep_bytes(images_dir, session, &bytes, crate::attach::mime_of(raw)) {
        img.path = Some(raw.to_owned());
        img.name = Some(raw.rsplit('/').next().unwrap_or(raw).to_owned());
        push(list, img);
    }
}

/// Whether a `tool_call` / `tool_call_update` represents a read-file tool whose `rawInput` or
/// `locations` path may name an image when the adapter emits plain text instead of an image block.
fn is_read_tool(u: &Value) -> bool {
    if u.get("kind").and_then(|k| k.as_str()) == Some("read") {
        return true;
    }
    if let Some(title) = u.get("title").and_then(|t| t.as_str()) {
        let lc = title.trim().to_ascii_lowercase();
        if matches!(lc.as_str(), "read" | "read_file" | "view_file" | "view_image")
            || lc.starts_with("read ")
            || lc.starts_with("read_file ")
            || lc.starts_with("view_file ")
            || lc.starts_with("view image")
        {
            return true;
        }
    }
    if let Some(items) = u.get("content").and_then(|c| c.as_array()) {
        for item in items {
            if let Some(txt) = item.pointer("/content/text").and_then(|t| t.as_str()) {
                if txt.contains("Showing binary file of type image/") {
                    return true;
                }
            }
        }
    }
    false
}

/// An image object in `rawOutput`, its bytes kept (see the module).
fn lift_out(v: &mut Value, images_dir: &Path, session: &str, list: &mut Vec<ToolImage>) {
    match v {
        Value::Object(o) => {
            if o.get("type").and_then(|t| t.as_str()) == Some("image") && !o.contains_key(OUT_KEY) {
                // Claude's shape, then the ACP / MCP shape.
                let (data, mime) = match o.get("source") {
                    Some(s) if s.get("data").and_then(|d| d.as_str()).is_some_and(|d| !d.is_empty()) => (
                        s.get("data").and_then(|d| d.as_str()).unwrap_or("").to_owned(),
                        s.get("media_type").and_then(|m| m.as_str()).unwrap_or("image/png").to_owned(),
                    ),
                    _ => (
                        o.get("data").and_then(|d| d.as_str()).unwrap_or("").to_owned(),
                        o.get("mimeType").or_else(|| o.get("mime_type")).and_then(|m| m.as_str()).unwrap_or("image/png").to_owned(),
                    ),
                };
                if !data.is_empty() {
                    if let Some(img) = keep_b64(images_dir, session, &data, &mime) {
                        if let Some(s) = o.get_mut("source").and_then(|s| s.as_object_mut()).filter(|s| s.contains_key("data")) {
                            s.insert("data".into(), Value::String(String::new()));
                        } else {
                            o.insert("data".into(), Value::String(String::new()));
                        }
                        o.insert(OUT_KEY.into(), json!({ "file": img.file, "w": img.w, "h": img.h, "bytes": img.bytes }));
                        push(list, img);
                    }
                }
                return;
            }
            for (_, x) in o.iter_mut() {
                lift_out(x, images_dir, session, list);
            }
        }
        Value::Array(a) => {
            for x in a.iter_mut() {
                lift_out(x, images_dir, session, list);
            }
        }
        _ => {}
    }
}

/// Lift the pictures of one update (an ACP `SessionUpdate` as JSON). Returns whether it changed.
pub fn lift_value(u: &mut Value, images_dir: &Path, session: &str, reach: &Reach) -> bool {
    let kind = u.get("sessionUpdate").and_then(|k| k.as_str()).unwrap_or("");
    if kind != "tool_call" && kind != "tool_call_update" {
        return false;
    }
    if u.pointer("/_meta/agentChat/images").is_some() {
        return false;
    }
    let mut list: Vec<ToolImage> = Vec::new();
    if let Some(items) = u.get_mut("content").and_then(|c| c.as_array_mut()) {
        for item in items.iter_mut() {
            let Some(c) = item.get_mut("content").and_then(|c| c.as_object_mut()) else { continue };
            match c.get("type").and_then(|t| t.as_str()) {
                Some("image") => {
                    let data = c.get("data").and_then(|d| d.as_str()).unwrap_or("").to_owned();
                    let mime = c.get("mimeType").and_then(|m| m.as_str()).unwrap_or("image/png").to_owned();
                    let saved = c.get("uri").and_then(|u| u.as_str()).map(|u| u.rsplit('/').next().unwrap_or(u).to_owned());
                    if data.is_empty() {
                        // Kept before (a record written by this turn's host).
                        if let Some(file) = c.get("_meta").and_then(|m| m.pointer("/agentChat/image")).and_then(|f| f.as_str()) {
                            push(&mut list, ToolImage { file: file.to_owned(), name: saved, ..Default::default() });
                        }
                        continue;
                    }
                    if let Some(mut img) = keep_b64(images_dir, session, &data, &mime) {
                        c.insert("data".into(), Value::String(String::new()));
                        let meta = c.entry("_meta").or_insert_with(|| Value::Object(Map::new()));
                        if let Some(m) = meta.as_object_mut() {
                            m.insert("agentChat".into(), json!({ "image": img.file, "w": img.w, "h": img.h, "bytes": img.bytes }));
                        }
                        img.name = saved;
                        push(&mut list, img);
                    }
                }
                Some("resource_link") => {
                    let uri = c.get("uri").and_then(|u| u.as_str()).unwrap_or("").to_owned();
                    lift_path(images_dir, session, reach, &uri, &mut list);
                }
                _ => {}
            }
        }
    }
    if let Some(out) = u.get_mut("rawOutput") {
        lift_out(out, images_dir, session, &mut list);
    }
    if list.is_empty() && is_read_tool(u) {
        let mut paths: Vec<String> = Vec::new();
        if let Some(inp) = u.get("rawInput").and_then(|v| v.as_object()) {
            for key in ["Path", "path", "file_path", "AbsolutePath", "absolute_path"] {
                if let Some(p) = inp.get(key).and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    paths.push(p.to_owned());
                }
            }
        }
        if let Some(locs) = u.get("locations").and_then(|v| v.as_array()) {
            for loc in locs {
                if let Some(p) = loc.get("path").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    paths.push(p.to_owned());
                }
            }
        }
        for raw in paths {
            lift_path(images_dir, session, reach, &raw, &mut list);
        }
    }
    if list.is_empty() {
        return false;
    }
    let Some(o) = u.as_object_mut() else { return false };
    let meta = o.entry("_meta").or_insert_with(|| Value::Object(Map::new()));
    if !meta.is_object() {
        *meta = Value::Object(Map::new());
    }
    let m = meta.as_object_mut().unwrap();
    let ac = m.entry("agentChat").or_insert_with(|| Value::Object(Map::new()));
    if !ac.is_object() {
        *ac = Value::Object(Map::new());
    }
    ac.as_object_mut().unwrap().insert("images".into(), serde_json::to_value(&list).unwrap_or_default());
    true
}

/// A quick look before parsing: an update that can't hold a picture is left alone.
fn may_hold(u: &agent_client_protocol_schema::v1::SessionUpdate) -> bool {
    use agent_client_protocol_schema::v1::SessionUpdate as U;
    matches!(u, U::ToolCall(_) | U::ToolCallUpdate(_))
}

/// Lift a notification in place (see the module).
pub fn lift(n: &mut agent_client_protocol_schema::v1::SessionNotification, images_dir: &Path, reach: &Reach) {
    if !may_hold(&n.update) {
        return;
    }
    let Ok(mut v) = serde_json::to_value(&n.update) else { return };
    let session = n.session_id.0.to_string();
    if lift_value(&mut v, images_dir, &session, reach) {
        if let Ok(u) = serde_json::from_value(v) {
            n.update = u;
        }
    }
}

/// Lift a notification of a chat whose folder is `folder`, under the home folder's rules.
pub fn lift_in(n: &mut agent_client_protocol_schema::v1::SessionNotification, images_dir: &Path, folder: Option<&Path>) {
    if !may_hold(&n.update) {
        return;
    }
    let roots = crate::links::Roots::current();
    lift(n, images_dir, &Reach { folder, roots: &roots });
}

/// Lift every update of a page of history.
pub fn lift_events(events: &mut [wire::HistoryEvent], images_dir: &Path, folder: Option<&Path>) {
    if !events.iter().any(|e| e.update.as_ref().is_some_and(|n| may_hold(&n.update))) {
        return;
    }
    let roots = crate::links::Roots::current();
    let reach = Reach { folder, roots: &roots };
    for e in events.iter_mut() {
        if let Some(n) = e.update.as_mut() {
            lift(n, images_dir, &reach);
        }
    }
}

/// A tool's `rawOutput` as it came: every kept image's bytes put back from its file (the memory's
/// payload for our harness's chats stays what it was).
pub fn restore(v: &mut Value, images_dir: &Path) {
    match v {
        Value::Object(o) => {
            if let Some(k) = o.remove(OUT_KEY) {
                let data = k
                    .get("file")
                    .and_then(|f| f.as_str())
                    .and_then(|f| f.split_once('/'))
                    .and_then(|(s, n)| crate::attach::image_path(images_dir, s, n))
                    .and_then(|p| std::fs::read(p).ok())
                    .map(|b| base64::engine::general_purpose::STANDARD.encode(b))
                    .unwrap_or_default();
                match o.get_mut("source").and_then(|s| s.as_object_mut()).filter(|s| s.contains_key("data")) {
                    Some(s) => {
                        s.insert("data".into(), Value::String(data));
                    }
                    None => {
                        o.insert("data".into(), Value::String(data));
                    }
                }
                return;
            }
            for (_, x) in o.iter_mut() {
                restore(x, images_dir);
            }
        }
        Value::Array(a) => {
            for x in a.iter_mut() {
                restore(x, images_dir);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        b.extend(w.to_be_bytes());
        b.extend(h.to_be_bytes());
        b.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
        b
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("toolimages-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn sizes_from_headers() {
        assert_eq!(image_size(&png(1672, 941)), Some((1672, 941)));
        assert_eq!(image_size(b"GIF89a\x10\x00\x20\x00"), Some((16, 32)));
        let jpeg = [0xff, 0xd8, 0xff, 0xe0, 0, 4, 0, 0, 0xff, 0xc0, 0, 11, 8, 0, 30, 0, 40, 3, 0, 0];
        assert_eq!(image_size(&jpeg), Some((40, 30)));
    }

    /// Codex's generation (content), Claude's Read (content and rawOutput, the same picture): kept once,
    /// no bytes left, listed once; restore gives the memory its bytes back; reading back again changes nothing.
    #[test]
    fn pictures_are_kept_once_and_the_update_keeps_none() {
        let d = tmp("lift");
        let roots = crate::links::Roots { roots: vec![] };
        let reach = Reach { folder: None, roots: &roots };
        let b64 = base64::engine::general_purpose::STANDARD.encode(png(1280, 722));
        let mut u = json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed",
            "content": [{ "type": "content", "content": { "type": "image", "data": b64, "mimeType": "image/png" } }],
            "rawOutput": [{ "type": "image", "source": { "type": "base64", "data": b64, "media_type": "image/png" } }] });
        assert!(lift_value(&mut u, &d, "s 1", &reach));
        let text = u.to_string();
        assert!(!text.contains(&b64), "no bytes left");
        let list: Vec<ToolImage> = serde_json::from_value(u.pointer("/_meta/agentChat/images").unwrap().clone()).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!((list[0].w, list[0].h), (1280, 722));
        assert!(list[0].file.starts_with("s_1/") && d.join(&list[0].file).is_file());
        assert_eq!(wire::shows::output_words(u.get("rawOutput").unwrap()), format!("image · 1280 × 722 · {} B", png(1, 1).len()));
        assert!(!lift_value(&mut u, &d, "s 1", &reach));
        let mut out = u.get("rawOutput").unwrap().clone();
        restore(&mut out, &d);
        assert_eq!(out, json!([{ "type": "image", "source": { "type": "base64", "data": b64, "media_type": "image/png" } }]));
        // Codex MCP: only in rawOutput, beside text.
        let mut m = json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t2",
            "rawOutput": { "result": { "content": [{ "type": "text", "text": "shot" }, { "type": "image", "data": b64, "mimeType": "image/png" }] } } });
        assert!(lift_value(&mut m, &d, "s 1", &reach));
        assert!(!m.to_string().contains(&b64));
        assert_eq!(std::fs::read_dir(d.join("s_1")).unwrap().count(), 1);
    }
}

#[cfg(test)]
mod view_tests {
    use super::*;

    /// Codex's view_image: a picture named by its path in the chat's folder is kept with its path; one
    /// outside every allowed place is not read.
    #[test]
    fn a_picture_named_by_path_is_read_when_the_folder_allows_it() {
        let d = std::env::temp_dir().join(format!("toolimages-view-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let folder = d.join("work");
        std::fs::create_dir_all(&folder).unwrap();
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        b.extend(640u32.to_be_bytes());
        b.extend(360u32.to_be_bytes());
        std::fs::write(folder.join("shot.png"), &b).unwrap();
        let roots = crate::links::Roots { roots: vec![] };
        let reach = Reach { folder: Some(&folder), roots: &roots };
        let path = folder.join("shot.png").display().to_string();
        let u = agent_client_protocol_schema::v1::SessionNotification::new(
            "s".to_owned(),
            serde_json::from_value(json!({ "sessionUpdate": "tool_call", "toolCallId": "v", "title": "View Image", "kind": "read", "status": "completed",
                "content": [{ "type": "content", "content": { "type": "resource_link", "name": path, "uri": path } }] })).unwrap(),
        );
        let mut n = u.clone();
        lift(&mut n, &d.join("images"), &reach);
        let v = serde_json::to_value(&n.update).unwrap();
        let list = wire::shows::tool_images(v.get("_meta").and_then(|m| m.as_object()));
        assert_eq!(list.len(), 1, "{v}");
        assert_eq!((list[0].w, list[0].h, list[0].path.as_deref()), (640, 360, Some(path.as_str())));
    }

    #[test]
    fn read_tool_raw_input_and_locations_lift_allowed_images_and_reject_blocked_or_non_images() {
        let d = std::env::temp_dir().join(format!("toolimages-read-raw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let folder = d.join("proj");
        let outside = d.join("outside");
        let hidden = d.join(".secret");
        let images = d.join("images");
        for p in [&folder, &outside, &hidden] {
            std::fs::create_dir_all(p).unwrap();
        }

        let mut png_bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png_bytes.extend(800u32.to_be_bytes());
        png_bytes.extend(600u32.to_be_bytes());
        png_bytes.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);

        let ok_png = folder.join("chart.png");
        let txt_file = folder.join("notes.rs");
        let out_png = outside.join("leak.png");
        let hid_png = hidden.join("key.png");
        std::fs::write(&ok_png, &png_bytes).unwrap();
        std::fs::write(&txt_file, "fn main() {}\n").unwrap();
        std::fs::write(&out_png, &png_bytes).unwrap();
        std::fs::write(&hid_png, &png_bytes).unwrap();

        let roots = crate::links::Roots { roots: vec![] };
        let reach = Reach { folder: Some(&folder), roots: &roots };

        // 1. Read tool with `rawInput.Path` + plain text (and duplicate in `locations`) lifts once.
        let ok_path = ok_png.display().to_string();
        let mut tc = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "read-1",
            "title": "read_file",
            "kind": "read",
            "status": "completed",
            "rawInput": { "Path": ok_path },
            "locations": [{ "path": ok_path }],
            "content": [{ "type": "content", "content": { "type": "text", "text": "Showing binary file of type image/png" } }]
        });
        assert!(lift_value(&mut tc, &images, "s-read", &reach));
        let list: Vec<ToolImage> = serde_json::from_value(tc.pointer("/_meta/agentChat/images").unwrap().clone()).unwrap();
        assert_eq!(list.len(), 1, "must deduplicate identical rawInput + locations path");
        assert_eq!((list[0].w, list[0].h, list[0].name.as_deref()), (800, 600, Some("chart.png")));
        assert!(images.join(&list[0].file).is_file());

        // Already-lifted update is a no-op (no duplicate).
        assert!(!lift_value(&mut tc, &images, "s-read", &reach));

        // 2. Delta `tool_call_update` with binary-image text + `rawInput.Path` (even without kind/title) lifts cleanly.
        let mut tcu = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "read-2",
            "status": "completed",
            "rawInput": { "Path": ok_path },
            "content": [{ "type": "content", "content": { "type": "text", "text": "Showing binary file of type image/png" } }]
        });
        assert!(lift_value(&mut tcu, &images, "s-read", &reach));
        assert_eq!(tcu.pointer("/_meta/agentChat/images").unwrap().as_array().unwrap().len(), 1);

        // 3. Hidden dir (`.secret`) and outside-roots paths are rejected (`false`).
        for bad in [&hid_png, &out_png] {
            let mut u = json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "read-bad",
                "title": "read_file",
                "kind": "read",
                "rawInput": { "Path": bad.display().to_string() }
            });
            assert!(!lift_value(&mut u, &images, "s-read", &reach), "must reject {}", bad.display());
            assert!(u.pointer("/_meta/agentChat/images").is_none());
        }

        // 4. Non-image file (`.rs`) is untouched (`false`).
        let mut non_img = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "read-txt",
            "title": "read_file",
            "kind": "read",
            "rawInput": { "Path": txt_file.display().to_string() }
        });
        assert!(!lift_value(&mut non_img, &images, "s-read", &reach));

        // 5. Existing `image` block in `content` prevents fallback duplicate.
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
        let mut with_block = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "read-dup",
            "kind": "read",
            "rawInput": { "Path": ok_path },
            "content": [{ "type": "content", "content": { "type": "image", "data": b64, "mimeType": "image/png" } }]
        });
        assert!(lift_value(&mut with_block, &images, "s-read", &reach));
        assert_eq!(with_block.pointer("/_meta/agentChat/images").unwrap().as_array().unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(&d);
    }
}
