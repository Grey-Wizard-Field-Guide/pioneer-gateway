//! The composer's attachments (turn 47), as plain functions: image tokens in the text, `@` path
//! completion, and the ACP blocks a message with attachments is sent as.
//!
//! - **Images** live in the tray while their token (`[image1]`, `[image2]`, …) is in the text: × on a
//!   thumbnail takes the token out, and deleting the token takes the thumbnail away.
//! - **Files** pasted or dropped are chips (name and size), sent as resource links, or embedded when a
//!   small text file is inside the folder; one outside the folder is marked.
//! - **`@`** completes a path in the session's folder segment by segment: `@src/` lists src, the
//!   segment being typed matches fuzzily, and a picked file stays in the text as `@src/a.py`, sent
//!   as a resource link.

use agent_client_protocol_schema::v1::{
    BlobResourceContents, ContentBlock, EmbeddedResource, EmbeddedResourceResource, ImageContent, PromptCapabilities,
    ResourceLink, TextResourceContents,
};
use wire::PathEntry;

/// How a file chip goes (turn 48).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum FileWay {
    /// As it came: embedded if small text in the folder, else a link (a file manager's path).
    #[default]
    Ready,
    /// Waiting for the person: Attach or Copy (a file the browser gave without a path), or Let the
    /// agent read it there or Copy (a file outside the folder).
    Choose,
    /// Its contents go with the message (text embedded, anything else as a blob).
    Attach,
    /// A link to where it is, outside the folder.
    ReadThere,
}

/// An image in the tray. Since the host keeps its bytes (`file`) the moment it comes in, and
/// the draft holds only this reference, so the unsent message never carries image bytes (the
/// page's local storage dropped them when they did not fit, and the image with them).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct DraftImage {
    pub n: u32,
    pub mime: String,
    /// Base64: only in a draft kept before (sent as it was).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub data: String,
    /// Its file name, when it came from a file.
    pub name: String,
    /// Where the host keeps it: `<session>/<sha256>.<ext>`, served at `/images/<file>`.
    pub file: Option<String>,
    /// Its size in bytes, and its pixels as kept.
    pub size: u64,
    pub w: u32,
    pub h: u32,
    /// A pasted image rescaled to fit: its pixels as it came.
    pub from: Option<(u32, u32)>,
}

impl DraftImage {
    pub fn token(&self) -> String {
        token(self.n)
    }
    pub fn src(&self) -> String {
        match &self.file {
            Some(f) => format!("{}/{f}", wire::IMAGES_PATH),
            None => format!("data:{};base64,{}", self.mime, self.data),
        }
    }
}

/// `w` × `h` fitted so the long side is at most `max`, aspect kept, never upscaled; `None` when it
/// fits already.
pub fn fit(w: u32, h: u32, max: u32) -> Option<(u32, u32)> {
    let long = w.max(h);
    if long <= max || w == 0 || h == 0 {
        return None;
    }
    let s = max as f64 / long as f64;
    let side = |x: u32| ((x as f64 * s).round() as u32).clamp(1, max);
    Some((side(w), side(h)))
}

/// A file chip.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct DraftFile {
    pub name: String,
    pub size: u64,
    pub mime: String,
    /// Its absolute path, when the browser or the file manager gave one.
    pub abs: Option<String>,
    /// Its path in the session's folder, when it is inside it.
    pub rel: Option<String>,
    /// Its text, sent embedded (a small text file inside the folder, or one given without a path).
    pub text: Option<String>,
    /// Its bytes in base64, for Attach (a file the browser gave without a path).
    pub blob: Option<String>,
    /// Its upload in the host's state, for Copy into this folder.
    pub upload: Option<String>,
    pub way: FileWay,
    /// After a Copy that found the name taken: why, and a free name to offer.
    pub copy_note: Option<String>,
    pub copy_to: Option<String>,
}

impl Default for DraftFile {
    fn default() -> Self {
        Self { name: String::new(), size: 0, mime: String::new(), abs: None, rel: None, text: None, blob: None, upload: None, way: FileWay::Ready, copy_note: None, copy_to: None }
    }
}

/// Whether the agent takes a file's bytes (an embedded blob): it says it takes embedded files, and
/// its entry's media say it keeps their bytes. From source: Claude's adapter drops
/// blob resources (`acp-agent.js:8408`, "Ignore blob resources (unsupported)"); Codex's puts them
/// in its context as base64 text (`index.js:35780`); our harness passes them to the model as a
/// binary part (`_content.py:54`).
pub fn takes_blobs(media: Option<wire::MediaCaps>, caps: Option<&PromptCapabilities>) -> bool {
    caps.is_none_or(|c| c.embedded_context) && media.is_none_or(|m| m.blobs)
}

/// Whether the agent takes a file's text with the message.
pub fn takes_text(caps: Option<&PromptCapabilities>) -> bool {
    caps.is_none_or(|c| c.embedded_context)
}

impl DraftFile {
    /// Outside the session's folder (marked on its chip).
    pub fn outside(&self) -> bool {
        self.abs.is_some() && self.rel.is_none()
    }

    /// Given by the browser without a path (uploaded).
    pub fn pathless(&self) -> bool {
        self.abs.is_none()
    }
}

pub fn token(n: u32) -> String {
    format!("[image{n}]")
}

/// The lowest number no image in the tray has.
pub fn next_free(taken: &[u32]) -> u32 {
    (1..).find(|n| !taken.contains(n)).unwrap_or(1)
}

/// `ins` put into `text` at byte `at` (moved to a character boundary), with a space either side
/// where it would touch a word. The new text, and where the caret goes (after it).
pub fn insert_at(text: &str, at: usize, ins: &str) -> (String, usize) {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    let (a, b) = text.split_at(at);
    let pre = if a.is_empty() || a.ends_with(char::is_whitespace) { "" } else { " " };
    let post = if b.starts_with(char::is_whitespace) { "" } else { " " };
    let head = format!("{a}{pre}{ins}{post}");
    let caret = head.len();
    (format!("{head}{b}"), caret)
}

/// The text with image `n`'s token taken out (and one space beside it, so no gap is left).
pub fn remove_token(text: &str, n: u32) -> String {
    let t = token(n);
    let Some(i) = text.find(&t) else { return text.to_owned() };
    let (a, b) = (&text[..i], &text[i + t.len()..]);
    if b.starts_with(' ') {
        format!("{a}{}", &b[1..])
    } else if a.ends_with(' ') {
        format!("{}{b}", &a[..a.len() - 1])
    } else {
        format!("{a}{b}")
    }
}

/// The images whose token is still in the text (the tray keeps only these).
pub fn live(text: &str, images: &[DraftImage]) -> Vec<DraftImage> {
    images.iter().filter(|i| text.contains(&i.token())).cloned().collect()
}

/// The `@` word the caret is in or at the end of: its start (the `@`) and end, in bytes. The `@`
/// starts the text or follows whitespace; the word has no whitespace.
pub fn at_word(text: &str, caret: usize) -> Option<(usize, usize)> {
    let caret = caret.min(text.len());
    if !text.is_char_boundary(caret) {
        return None;
    }
    let start = text[..caret].rfind(char::is_whitespace).map(|i| i + text[i..].chars().next().map_or(1, char::len_utf8)).unwrap_or(0);
    if !text[start..].starts_with('@') {
        return None;
    }
    let end = text[caret..].find(char::is_whitespace).map(|i| caret + i).unwrap_or(text.len());
    Some((start, end))
}

/// An `@` query split into the folder being listed (with its `/`, "" for the top) and the segment
/// being typed.
pub fn split_query(q: &str) -> (String, String) {
    match q.rfind('/') {
        Some(i) => (q[..=i].to_owned(), q[i + 1..].to_owned()),
        None => (String::new(), q.to_owned()),
    }
}

/// How well `seg` matches `name` (higher is better), or `None`. Case-insensitive: a prefix beats a
/// word start, which beats a substring, which beats letters in order (fuzzy).
pub fn score(seg: &str, name: &str) -> Option<i32> {
    if seg.is_empty() {
        return Some(0);
    }
    let s = seg.to_lowercase();
    let n = name.to_lowercase();
    if n.starts_with(&s) {
        return Some(1000 - n.len() as i32);
    }
    if let Some(i) = n.find(&s) {
        let word_start = n[..i].ends_with(['_', '-', '.', ' ']);
        return Some(if word_start { 800 } else { 600 } - i as i32);
    }
    // Letters in order, closer together scoring higher.
    let mut gaps = 0i32;
    let mut it = n.chars().peekable();
    for c in s.chars() {
        loop {
            match it.next() {
                Some(x) if x == c => break,
                Some(_) => gaps += 1,
                None => return None,
            }
        }
    }
    Some(300 - gaps)
}

/// The entries matching `seg`, best first (folders before files on a tie). Hidden names only when
/// the segment starts with `.`.
pub fn rank(seg: &str, entries: &[PathEntry], limit: usize) -> Vec<PathEntry> {
    let dot = seg.starts_with('.');
    let mut hits: Vec<(i32, &PathEntry)> = entries
        .iter()
        .filter(|e| dot || !e.name.starts_with('.'))
        .filter_map(|e| score(seg, &e.name).map(|s| (s, e)))
        .collect();
    hits.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.dir.cmp(&a.1.dir)).then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase())));
    hits.into_iter().take(limit).map(|(_, e)| e.clone()).collect()
}

/// The picked `@` paths still in the text as whole words (`@src/a.py` followed by a space or the end).
pub fn refs_in(text: &str, picked: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in picked {
        let t = format!("@{p}");
        let found = text.match_indices(&t).any(|(i, _)| {
            let before_ok = i == 0 || text[..i].ends_with(char::is_whitespace);
            let after = &text[i + t.len()..];
            before_ok && (after.is_empty() || after.starts_with(char::is_whitespace) || after.starts_with([',', '.', ';', ':', ')', '?', '!']))
        });
        if found && !out.contains(p) {
            out.push(p.clone());
        }
    }
    out
}

/// A size as a person reads it: 912 B, 4.2 KB, 1.3 MB.
pub fn human_size(n: u64) -> String {
    match n {
        0..1024 => format!("{n} B"),
        1024..1_048_576 => format!("{:.1} KB", n as f64 / 1024.0),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

fn file_uri(abs: &str) -> String {
    format!("file://{}", abs.replace(' ', "%20"))
}

/// Why this message can't go to this agent as it is, if it can't. `caps` is `None` before the
/// agent has run here (then it is sent, and the agent answers).
pub fn held_why(caps: Option<&PromptCapabilities>, agent: &str, images: usize, files: &[DraftFile]) -> Option<String> {
    if let Some(f) = files.iter().find(|f| f.way == FileWay::Choose) {
        return Some(if f.pathless() {
            format!("Choose Attach or Copy into this folder for {} to send.", f.name)
        } else {
            format!("Choose Copy into this folder or Let the agent read it there for {} to send.", f.name)
        });
    }
    let caps = caps?;
    if images > 0 && !caps.image {
        return Some(format!("{agent} can't take images: remove them to send."));
    }
    None
}

/// The message's blocks after its text: each image (in token order), each file, then each `@`
/// reference. `folder` is the session's folder.
pub fn blocks(text: &str, images: &[DraftImage], files: &[DraftFile], refs: &[String], folder: &str, caps: Option<&PromptCapabilities>) -> Vec<ContentBlock> {
    let embedded_ok = caps.is_none_or(|c| c.embedded_context);
    let mut imgs = live(text, images);
    imgs.sort_by_key(|i| text.find(&i.token()).unwrap_or(usize::MAX));
    let mut out: Vec<ContentBlock> = imgs
        .into_iter()
        .map(|i| {
            let mut meta = serde_json::Map::new();
            // Kept by the host: sent by reference; the host puts the bytes in for the agent.
            let (data, image) = match i.file {
                Some(f) => (String::new(), serde_json::Value::String(f)),
                None => (i.data, serde_json::Value::Null),
            };
            let mut a = serde_json::json!({ "token": format!("image{}", i.n), "name": i.name });
            if !image.is_null() {
                a["image"] = image;
            }
            meta.insert("agentChat".into(), a);
            ContentBlock::Image(ImageContent::new(data, i.mime).meta(meta))
        })
        .collect();
    for f in files {
        let uri = f.abs.as_deref().map(file_uri).unwrap_or_else(|| format!("file:///{}", f.name.replace(' ', "%20")));
        let shown = f.rel.clone().unwrap_or_else(|| f.name.clone());
        if f.way == FileWay::Attach && f.text.is_none() {
            if let Some(b) = &f.blob {
                let r = BlobResourceContents::new(b.clone(), uri).mime_type(f.mime.clone());
                let mut meta = serde_json::Map::new();
                meta.insert("agentChat".into(), serde_json::json!({ "name": shown, "size": f.size, "upload": f.upload }));
                out.push(ContentBlock::Resource(EmbeddedResource::new(EmbeddedResourceResource::BlobResourceContents(r)).meta(meta)));
                continue;
            }
        }
        match &f.text {
            Some(t) if embedded_ok && f.way != FileWay::ReadThere && (f.rel.is_some() || f.abs.is_none()) => {
                let r = TextResourceContents::new(t.clone(), uri).mime_type(f.mime.clone());
                let mut meta = serde_json::Map::new();
                meta.insert("agentChat".into(), serde_json::json!({ "name": shown, "size": f.size, "outside": f.outside() }));
                out.push(ContentBlock::Resource(EmbeddedResource::new(EmbeddedResourceResource::TextResourceContents(r)).meta(meta)));
            }
            _ => {
                let mut l = ResourceLink::new(shown, uri).size(f.size as i64).mime_type(f.mime.clone());
                if f.outside() {
                    l = l.description("outside the session's folder".to_owned());
                }
                out.push(ContentBlock::ResourceLink(l));
            }
        }
    }
    for r in refs {
        let abs = format!("{}/{}", folder.trim_end_matches('/'), r.trim_end_matches('/'));
        let mut meta = serde_json::Map::new();
        meta.insert("agentChat".into(), serde_json::json!({ "ref": true }));
        out.push(ContentBlock::ResourceLink(ResourceLink::new(r.clone(), file_uri(&abs)).meta(meta)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(n: u32) -> DraftImage {
        DraftImage { n, mime: "image/png".into(), data: "iVBORw==".into(), ..Default::default() }
    }

    #[test]
    fn tokens_go_in_at_the_cursor_and_the_tray_follows_the_text() {
        let (t, c) = insert_at("look at this", 7, &token(1));
        assert_eq!(t, "look at [image1] this");
        assert_eq!(&t[..c], "look at [image1]");
        let (t, _) = insert_at(&t, t.len(), &token(2));
        assert_eq!(t, "look at [image1] this [image2] ");
        let images = vec![img(1), img(2)];
        assert_eq!(live(&t, &images).len(), 2);
        // Deleting part of a token takes its image away.
        let cut = t.replace("[image1]", "[image");
        assert_eq!(live(&cut, &images).iter().map(|i| i.n).collect::<Vec<_>>(), vec![2]);
        // × takes the token out without leaving a gap.
        assert_eq!(remove_token(&t, 1), "look at this [image2] ");
        assert_eq!(next_free(&[2]), 1);
        assert_eq!(next_free(&[1, 2]), 3);
    }

    #[test]
    fn a_pasted_image_fits_2048_on_its_long_side_and_is_never_upscaled() {
        assert_eq!(fit(3840, 2160, 2048), Some((2048, 1152)));
        assert_eq!(fit(2160, 3840, 2048), Some((1152, 2048)));
        assert_eq!(fit(5000, 10, 2048), Some((2048, 4)));
        assert_eq!(fit(2048, 1000, 2048), None);
        assert_eq!(fit(480, 300, 2048), None);
        assert_eq!(fit(0, 0, 2048), None);
    }

    #[test]
    fn a_kept_image_goes_by_reference_and_shows_from_the_host() {
        let kept = DraftImage { n: 1, mime: "image/png".into(), file: Some("s1/abcdef0123456789.png".into()), size: 9, w: 2048, h: 1152, from: Some((3840, 2160)), ..Default::default() };
        assert_eq!(kept.src(), "/images/s1/abcdef0123456789.png");
        match &blocks("see [image1]", &[kept.clone()], &[], &[], "/w", None)[0] {
            ContentBlock::Image(i) => {
                assert!(i.data.is_empty());
                assert_eq!(wire::stored_image(&ContentBlock::Image(i.clone())).as_deref(), Some("s1/abcdef0123456789.png"));
                assert_eq!(i.meta.as_ref().unwrap()["agentChat"]["token"], "image1");
            }
            other => panic!("{other:?}"),
        }
        // A draft kept before: its bytes as they were. Stored, the reference has no bytes at all.
        assert!(img(1).src().starts_with("data:image/png;base64,"));
        assert!(!serde_json::to_string(&kept).unwrap().contains("\"data\""));
        let old: DraftImage = serde_json::from_str(r#"{"n":1,"mime":"image/png","data":"iVBO","name":""}"#).unwrap();
        assert_eq!((old.data.as_str(), old.file.as_deref()), ("iVBO", None));
    }

    #[test]
    fn at_words_split_into_folder_and_segment() {
        let t = "see @src/har and";
        let (s, e) = at_word(t, 12).unwrap();
        assert_eq!(&t[s..e], "@src/har");
        assert_eq!(split_query(&t[s + 1..12]), ("src/".into(), "har".into()));
        assert_eq!(at_word("mail a@b", 8), None);
        assert_eq!(at_word("@", 1), Some((0, 1)));
        assert_eq!(split_query(""), (String::new(), String::new()));
    }

    #[test]
    fn matching_in_a_segment_is_fuzzy_and_ranked() {
        let e = |n: &str, dir: bool| PathEntry { name: n.into(), dir, size: 0, ignored: false };
        let entries = vec![e("harness", true), e("README.md", false), e("run_harness.py", false), e("hx.rs", false), e(".hidden", false)];
        let names = |v: Vec<PathEntry>| v.into_iter().map(|e| e.name).collect::<Vec<_>>();
        assert_eq!(names(rank("har", &entries, 10)), vec!["harness", "run_harness.py"]);
        assert_eq!(names(rank("hrs", &entries, 10)), vec!["hx.rs", "harness", "run_harness.py"]);
        assert_eq!(names(rank("", &entries, 10)), vec!["harness", "hx.rs", "README.md", "run_harness.py"]);
        assert_eq!(names(rank(".h", &entries, 10)), vec![".hidden"]);
    }

    #[test]
    fn picked_references_count_only_while_whole_in_the_text() {
        let picked = vec!["src/harness/run.py".to_owned(), "README.md".to_owned()];
        assert_eq!(refs_in("look at @src/harness/run.py, please", &picked), vec!["src/harness/run.py"]);
        assert!(refs_in("look at @src/harness/run.pyx", &picked).is_empty());
        assert_eq!(refs_in("@README.md", &picked), vec!["README.md"]);
    }

    #[test]
    fn blocks_carry_images_files_and_references() {
        let files = vec![
            DraftFile { name: "notes.txt".into(), size: 9, mime: "text/plain".into(), abs: Some("/w/notes.txt".into()), rel: Some("notes.txt".into()), text: Some("the notes".into()), ..Default::default() },
            DraftFile { name: "far.bin".into(), size: 3, mime: "application/octet-stream".into(), abs: Some("/x/far.bin".into()), rel: None, text: None, way: FileWay::ReadThere, ..Default::default() },
        ];
        let text = "[image2] then [image1] and @src/a.py";
        let b = blocks(text, &[img(1), img(2)], &files, &["src/a.py".into()], "/w", None);
        assert_eq!(b.len(), 5);
        match (&b[0], &b[2], &b[3], &b[4]) {
            (ContentBlock::Image(i), ContentBlock::Resource(_), ContentBlock::ResourceLink(far), ContentBlock::ResourceLink(r)) => {
                assert_eq!(i.meta.as_ref().unwrap()["agentChat"]["token"], "image2");
                assert_eq!(far.description.as_deref(), Some("outside the session's folder"));
                assert_eq!(r.uri, "file:///w/src/a.py");
            }
            other => panic!("{other:?}"),
        }
        // An agent without embedded context gets the text file as a link.
        let caps = PromptCapabilities::new().image(true);
        let b = blocks(text, &[], &files[..1], &[], "/w", Some(&caps));
        assert!(matches!(b[0], ContentBlock::ResourceLink(_)));
        assert_eq!(held_why(Some(&PromptCapabilities::new()), "codex", 1, &[]).unwrap(), "codex can't take images: remove them to send.");
        assert_eq!(held_why(None, "codex", 1, &[]), None);
        // A PDF the browser gave without a path: held until chosen; attached as a blob.
        let mut pdf = DraftFile { name: "board.pdf".into(), size: 5, mime: "application/pdf".into(), blob: Some("JVBERi0=".into()), upload: Some("s/abc/board.pdf".into()), way: FileWay::Choose, ..Default::default() };
        assert!(held_why(None, "codex", 0, std::slice::from_ref(&pdf)).unwrap().contains("Attach or Copy"));
        pdf.way = FileWay::Attach;
        assert_eq!(held_why(None, "codex", 0, std::slice::from_ref(&pdf)), None);
        match &blocks("see", &[], &[pdf], &[], "/w", None)[0] {
            ContentBlock::Resource(r) => assert!(matches!(&r.resource, EmbeddedResourceResource::BlobResourceContents(b) if b.mime_type.as_deref() == Some("application/pdf") && b.blob == "JVBERi0=")),
            other => panic!("{other:?}"),
        }
        let claude = wire::MediaCaps { images: true, files: true, blobs: false, image_limit: None };
        let codex = wire::MediaCaps { images: true, files: true, blobs: true, image_limit: None };
        assert!(!takes_blobs(Some(claude), None));
        assert!(takes_blobs(Some(codex), Some(&PromptCapabilities::new().embedded_context(true))));
    }
}
