//! What agents make, shown in the chat (turn 78).
//!
//! - **Pictures a tool returns.** The host keeps each one once in its state, with pasted images
//!   (`images/<session>/<sha256>.<ext>`), and the update the page gets names it: the tool update's
//!   `_meta.agentChat.images` lists `[{file, w, h, bytes, path?}]`. Inside the update an image block keeps
//!   no bytes (`_meta.agentChat.image` names its file, as pasted images do), and an image in `rawOutput`
//!   has its `data` emptied and an `_agentChat` beside it naming the file ([`OUT_KEY`]).
//! - **Codex's "show this page".** Codex asks to show an HTML page with a reference in its text:
//!   U+E200 `visualize` U+E202 `{"path": …, "mode"?: "wide", "title"?: …}` U+E201, or an older form,
//!   `<marker>file="x.html"}`, whose marker is the agent's own (its entry's `page_marker`; B14). [`find_refs`] finds
//!   them; the host serves the page wrapped at [`vis_url`] after checking it against the chat's own record and
//!   Settings → Chat.

use serde::{Deserialize, Serialize};

/// One picture a tool returned, as the host keeps it: its file under the host's images
/// (`<session>/<sha256>.<ext>`, served at `/images/<file>`), its pixels and size, and the path it was
/// read from when the agent named a file (Codex's `view_image`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ToolImage {
    pub file: String,
    #[serde(default)]
    pub w: u32,
    #[serde(default)]
    pub h: u32,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The name the agent saved it under, when it says (Codex's image generation `uri`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// The key beside an image in a tool's `rawOutput` once the host has kept its bytes.
pub const OUT_KEY: &str = "_agentChat";

/// The pictures a tool update names (`_meta.agentChat.images`).
pub fn tool_images(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Vec<ToolImage> {
    meta.and_then(|m| m.get("agentChat"))
        .and_then(|a| a.get("images"))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

/// "1672 × 941 · 2.3 MB"
pub fn image_words(w: u32, h: u32, bytes: u64) -> String {
    let size = match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{} KB", (bytes as f64 / 1024.0).round() as u64),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    };
    if w > 0 && h > 0 { format!("{w} × {h} · {size}") } else { size }
}

/// A tool's output as the card's Output fold shows it: each kept image (an object with [`OUT_KEY`])
/// becomes "image · W × H · size"; output that is only images is those lines.
pub fn output_words(v: &serde_json::Value) -> String {
    fn collapse(v: &serde_json::Value) -> serde_json::Value {
        match v {
            serde_json::Value::Object(o) => match o.get(OUT_KEY) {
                Some(k) => {
                    let w = k.get("w").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                    let h = k.get("h").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                    let b = k.get("bytes").and_then(|x| x.as_u64()).unwrap_or(0);
                    serde_json::Value::String(format!("image · {}", image_words(w, h, b)))
                }
                None => serde_json::Value::Object(o.iter().map(|(k, v)| (k.clone(), collapse(v))).collect()),
            },
            serde_json::Value::Array(a) => serde_json::Value::Array(a.iter().map(collapse).collect()),
            other => other.clone(),
        }
    }
    let c = collapse(v);
    let only_images = |a: &[serde_json::Value]| !a.is_empty() && a.iter().all(|x| x.as_str().is_some_and(|s| s.starts_with("image · ")));
    match &c {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(a) if only_images(a) => a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("\n"),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

/// A picture of a chat opened in Code: its open-list entry is this prefix and the picture's file.
pub const CHAT_PICTURE: &str = "@chat-picture/";

/// A session id as the host's folder name for it in its state (ACP ids are free text).
pub fn session_dir(session: &str) -> String {
    session.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

// ---- Codex's "show this page" ----

pub const REF_OPEN: char = '\u{e200}';
pub const REF_SEP: char = '\u{e202}';
pub const REF_CLOSE: char = '\u{e201}';

/// A page Codex asked to show.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VisRef {
    /// As Codex wrote it: absolute in the current form, a file name in the older one.
    pub path: String,
    #[serde(default)]
    pub wide: bool,
    #[serde(default)]
    pub title: Option<String>,
}

impl VisRef {
    /// What the chip calls it: its title, else the file's name without `.html`, dashes as spaces.
    pub fn name(&self) -> String {
        if let Some(t) = self.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            return t.to_owned();
        }
        let file = self.path.rsplit('/').next().unwrap_or(&self.path);
        let stem = file.strip_suffix(".html").or_else(|| file.strip_suffix(".htm")).unwrap_or(file);
        let s = stem.replace(['-', '_'], " ");
        if s.trim().is_empty() { "page".into() } else { s }
    }
}

/// What a span of text is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// A page to show.
    Show(VisRef),
    /// Dropped from the text: a `cite` reference, a `visualize` one that can't be read, or one not closed
    /// yet at the text's end (it is still streaming).
    Drop,
}

/// Whether `text` may hold a reference: the current form's opening, or one of `markers` (the older form's, each an
/// agent's own).
pub fn may_hold<M: AsRef<str>>(text: &str, markers: &[M]) -> bool {
    text.contains(REF_OPEN) || markers.iter().any(|m| !m.as_ref().is_empty() && text.contains(m.as_ref()))
}

/// Every reference in `text` (byte ranges, in order), skipping any that starts inside `code` (byte
/// ranges of inline code and code blocks). A reference may sit anywhere in a line. The older form is read only
/// with one of `markers` (its agent's own opening; none: only the current form).
pub fn find_refs<M: AsRef<str>>(text: &str, code: &[std::ops::Range<usize>], markers: &[M]) -> Vec<(std::ops::Range<usize>, Found)> {
    let in_code = |i: usize| code.iter().any(|r| r.start <= i && i < r.end);
    let mut out = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let next_ref = rest.find(REF_OPEN);
        // The older form: the first marker found, the longest where two start at one place.
        let next_legacy = markers
            .iter()
            .map(AsRef::as_ref)
            .filter(|m| !m.is_empty())
            .filter_map(|m| rest.find(m).map(|at| (at, m.len())))
            .min_by_key(|&(at, len)| (at, std::cmp::Reverse(len)));
        let (at, legacy) = match (next_ref, next_legacy) {
            (Some(a), Some((b, len))) if b < a => (b, Some(len)),
            (Some(a), _) => (a, None),
            (None, Some((b, len))) => (b, Some(len)),
            (None, None) => break,
        };
        let start = i + at;
        if in_code(start) {
            i = start + legacy.unwrap_or(REF_OPEN.len_utf8());
            continue;
        }
        if let Some(open_len) = legacy {
            let body = &text[start + open_len..];
            match body.find('}') {
                Some(end) => {
                    let attrs = body[..end].trim();
                    let file = attrs.strip_prefix("file=\"").and_then(|v| v.strip_suffix('"')).filter(|v| !v.is_empty() && !v.contains('"'));
                    let found = match file {
                        Some(f) => Found::Show(VisRef { path: f.to_owned(), wide: false, title: None }),
                        None => Found::Drop,
                    };
                    let stop = start + open_len + end + 1;
                    out.push((start..stop, found));
                    i = stop;
                }
                None if !body.contains('\n') => {
                    out.push((start..text.len(), Found::Drop));
                    break;
                }
                None => i = start + open_len,
            }
            continue;
        }
        let body = &text[start + REF_OPEN.len_utf8()..];
        match body.find(REF_CLOSE) {
            Some(end) => {
                let inner = &body[..end];
                let stop = start + REF_OPEN.len_utf8() + end + REF_CLOSE.len_utf8();
                let found = match inner.split_once(REF_SEP) {
                    Some(("visualize", json)) => parse_payload(json).map(Found::Show).unwrap_or(Found::Drop),
                    Some(("cite", _)) => Found::Drop,
                    // Another kind: left as it is.
                    _ => {
                        i = start + REF_OPEN.len_utf8();
                        continue;
                    }
                };
                out.push((start..stop, found));
                i = stop;
            }
            None => {
                // Not closed yet: hidden while it streams.
                out.push((start..text.len(), Found::Drop));
                break;
            }
        }
    }
    out
}

fn parse_payload(json: &str) -> Option<VisRef> {
    let v: serde_json::Value = serde_json::from_str(json.trim()).ok()?;
    let path = v.get("path")?.as_str()?.trim().to_owned();
    if path.is_empty() {
        return None;
    }
    Some(VisRef {
        path,
        wide: v.get("mode").and_then(|m| m.as_str()) == Some("wide"),
        title: v.get("title").and_then(|t| t.as_str()).map(str::to_owned),
    })
}

/// The pages a text names (the host's check of a chat's record), the older form read with `markers`.
pub fn shown_in<M: AsRef<str>>(text: &str, markers: &[M]) -> Vec<VisRef> {
    find_refs(text, &[], markers).into_iter().filter_map(|(_, f)| match f { Found::Show(r) => Some(r), _ => None }).collect()
}

/// Where the host serves a page Codex showed, wrapped.
pub const VIS_PATH: &str = "/visualize";

fn pct(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// `/visualize/<session>?p=<path>[&wide=1][&t=<title>]`
pub fn vis_url(session: &str, r: &VisRef) -> String {
    let mut u = format!("{VIS_PATH}/{}?p={}", pct(session).replace('/', "%2F"), pct(&r.path));
    if r.wide {
        u.push_str("&wide=1");
    }
    if let Some(t) = &r.title {
        u.push_str(&format!("&t={}", pct(t).replace('/', "%2F")));
    }
    u
}

/// The host's word on a page Codex named (`host/git` `Visualization`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VisAnswer {
    /// `ok`, `missing` (no such file) or `blocked` (outside what Settings → Chat allows).
    pub state: String,
    #[serde(default)]
    pub why: String,
}

/// Settings → Chat, "Pages outside the chat's folder".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PagesOutside {
    /// Only pages in the chat's own folder.
    FolderOnly,
    /// Pages Codex named in that chat: HTML, 2 MB or less, under the home folder, no hidden name on the
    /// way (Codex's own `~/.codex/visualizations/` allowed), no link leading out.
    #[default]
    Named,
    /// Pages in folders on the allowed list.
    Listed,
    /// Any HTML page Codex names.
    Any,
}

impl PagesOutside {
    pub fn id(self) -> &'static str {
        match self {
            Self::FolderOnly => "folder-only",
            Self::Named => "named",
            Self::Listed => "listed",
            Self::Any => "any",
        }
    }
    pub fn from_id(s: &str) -> Self {
        match s {
            "folder-only" => Self::FolderOnly,
            "listed" => Self::Listed,
            "any" => Self::Any,
            _ => Self::Named,
        }
    }
}

/// The most a page Codex shows may weigh.
pub const VIS_MAX_BYTES: u64 = 2 * 1024 * 1024;

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: &[&str] = &[];

    fn r(path: &str) -> String {
        format!("\u{e200}visualize\u{e202}{{\"path\":\"{path}\"}}\u{e201}")
    }

    #[test]
    fn references_anywhere_but_code_and_a_tail_still_streaming() {
        let t = format!("See {} here, and `{}` and\n```\n{}\n```\n", r("/a/x.html"), r("/a/y.html"), r("/a/z.html"));
        let code: Vec<std::ops::Range<usize>> = {
            let a = t.find('`').unwrap();
            let b = t[a + 1..].find('`').unwrap() + a + 2;
            let c = t.find("```").unwrap();
            vec![a..b, c..t.len()]
        };
        let f = find_refs(&t, &code, NONE);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].1, Found::Show(VisRef { path: "/a/x.html".into(), wide: false, title: None }));
        assert_eq!(&t[f[0].0.clone()], r("/a/x.html"));
        // Unclosed at the end: dropped (hidden) while it streams.
        let s = "Done. \u{e200}visualize\u{e202}{\"path\":\"/a/";
        let f = find_refs(s, &[], NONE);
        assert_eq!(f, vec![(6..s.len(), Found::Drop)]);
        // cite dropped; wide and title read; legacy form.
        let s = "a\u{e200}cite\u{e202}turn0search1\u{e201}b \u{e200}visualize\u{e202}{\"path\":\"/v/p.html\",\"mode\":\"wide\",\"title\":\"Plan\"}\u{e201} ::codex-inline-vis{file=\"chart-one.html\"}";
        // Without the agent's marker, the older form is left as text (B14).
        assert_eq!(find_refs(s, &[], NONE).len(), 2);
        let f = find_refs(s, &[], &["::codex-inline-vis{"]);
        assert_eq!(f[0].1, Found::Drop);
        assert_eq!(f[1].1, Found::Show(VisRef { path: "/v/p.html".into(), wide: true, title: Some("Plan".into()) }));
        match &f[2].1 {
            Found::Show(v) => assert_eq!((v.path.as_str(), v.name()), ("chart-one.html", "chart one".to_owned())),
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn output_words_replace_kept_images() {
        let v = serde_json::json!([{ "type": "image", "source": { "type": "base64", "data": "", "media_type": "image/png" }, "_agentChat": { "file": "s/a.png", "w": 1280, "h": 722, "bytes": 715_776 } }]);
        assert_eq!(output_words(&v), "image · 1280 × 722 · 699 KB");
        let v = serde_json::json!({ "result": { "content": [{ "type": "text", "text": "ok" }, { "type": "image", "data": "", "_agentChat": { "w": 2, "h": 3, "bytes": 10 } }] } });
        let s = output_words(&v);
        assert!(s.contains("\"image · 2 × 3 · 10 B\"") && s.contains("\"ok\""));
    }

    #[test]
    fn vis_url_and_mode_ids() {
        let u = vis_url("s 1", &VisRef { path: "/home/u/.codex/visualizations/a b.html".into(), wide: true, title: None });
        assert_eq!(u, "/visualize/s%201?p=/home/u/.codex/visualizations/a%20b.html&wide=1");
        for m in [PagesOutside::FolderOnly, PagesOutside::Named, PagesOutside::Listed, PagesOutside::Any] {
            assert_eq!(PagesOutside::from_id(m.id()), m);
        }
    }
}
