//! Codex's "show this page": the host checks a page Codex named and serves it wrapped.
//!
//! - **Named in that chat.** The host only shows a page the chat's own record names in a `visualize`
//!   reference (`wire::shows::find_refs`), never on the page's word: each live agent message is read as
//!   it streams ([`Vis::note`]), and a chat's record is read once ([`Vis::names`]) for what came before.
//! - **Where it may be** (Settings → Chat, "Pages outside the chat's folder"; the design rule).
//!   A page in the chat's folder always shows. Outside it: only this chat's folder · pages Codex named
//!   (the default: HTML, 2 MB or less, under the home folder, no hidden name on the way except Codex's own
//!   `~/.codex/visualizations/`, no link leading out) · folders on the allowed list · any HTML page Codex
//!   names. Every mode: an `.html` file of 2 MB or less.
//! - **Wrapped as Codex wraps it.** A fragment goes into Codex's own viewer: an outer page holding a
//!   sandboxed `srcdoc` frame with Codex's stylesheet and runtime and its CDN allowlist, from
//!   openai/codex `codex-rs/tui/src/inline_visualization/viewer.rs` (`render_fragment`) and
//!   `codex-rs/tui/assets/inline_visualization/` (Apache-2.0; copied from the repository, its LICENSE and
//!   NOTICE beside them in `host/assets/codex-inline-visualization/`). Ours: dark always, a small
//!   `window.openai` stand-in (its widget state kept in memory), and 1024 px (or the pane) for "wide".
//!   A full HTML document is served as it is. Either way the answer is sandboxed (`sandbox allow-scripts`):
//!   an opaque origin that can't reach the app, its cookie or its socket.
//! - **Whose pages** ([`Shows`], B14): the chat's own agent's entry answers whether its replies name pages
//!   (`quirks.shows_pages`), its older marker (`page_marker`), its folder of pages (`quirks.pages`) and its name in the
//!   words; a chat of an agent that shows no pages has none read.

use std::{
    collections::{HashMap, HashSet},
    io::BufRead,
    path::{Path, PathBuf},
    sync::Mutex,
};

use agent_client_protocol_schema::v1::{ContentBlock, SessionNotification, SessionUpdate};
use wire::shows::{PagesOutside, VIS_MAX_BYTES, VisAnswer};

const VIEWER_STYLESHEET: &str = include_str!("../assets/codex-inline-visualization/visualize.css");
const VIEWER_RUNTIME: &str = include_str!("../assets/codex-inline-visualization/visualize.html");
const FRAGMENT_PLACEHOLDER: &str = "<!--__INLINE_VISUALIZATION_FRAGMENT__-->";
const FRAME_CSP: &str = "default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval' 'wasm-unsafe-eval' blob: data: https://cdnjs.cloudflare.com https://cdn.jsdelivr.net https://esm.sh https://fonts.bunny.net https://fonts.googleapis.com https://fonts.gstatic.com https://unpkg.com; style-src 'unsafe-inline' blob: data: https://cdnjs.cloudflare.com https://cdn.jsdelivr.net https://esm.sh https://fonts.bunny.net https://fonts.googleapis.com https://fonts.gstatic.com https://unpkg.com; img-src blob: data: https://cdnjs.cloudflare.com https://cdn.jsdelivr.net https://esm.sh https://fonts.bunny.net https://fonts.googleapis.com https://fonts.gstatic.com https://unpkg.com; font-src blob: data: https://cdnjs.cloudflare.com https://cdn.jsdelivr.net https://esm.sh https://fonts.bunny.net https://fonts.googleapis.com https://fonts.gstatic.com https://unpkg.com; media-src blob: data:; worker-src blob:; connect-src blob: data:; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";

/// The page's `window.openai` as Codex's app gives it, enough for a page that reads it: dark, inline,
/// its widget state kept in memory for this view, and calls it can't make answered with an error.
const OPENAI_STANDIN: &str = r#"<script>(()=>{let state=null;const no=()=>Promise.reject(new Error("not available in Pioneer chat"));window.openai={theme:"dark",displayMode:"inline",locale:navigator.language||"en",maxHeight:window.innerHeight,safeArea:{insets:{top:0,bottom:0,left:0,right:0}},userAgent:{device:{type:"desktop"},capabilities:{hover:true,touch:false}},toolInput:{},toolOutput:null,toolResponseMetadata:null,get widgetState(){return state},setWidgetState(s){state=s;return Promise.resolve()},callTool:no,sendFollowUpMessage:no,requestDisplayMode:(m)=>Promise.resolve({mode:"inline"}),openExternal:({href})=>{try{window.open(href,"_blank","noopener")}catch(e){}}};})();</script>"#;

#[derive(Default)]
struct Named {
    /// The record has been read for what came before.
    scanned: bool,
    names: HashSet<String>,
    /// The agent message streaming now.
    tail: String,
}

#[derive(Default)]
pub struct Vis {
    by_session: Mutex<HashMap<String, Named>>,
}

fn text_of(u: &SessionUpdate) -> Option<&str> {
    match u {
        SessionUpdate::AgentMessageChunk(c) => match &c.content {
            ContentBlock::Text(t) => Some(&t.text),
            _ => Some(""),
        },
        _ => None,
    }
}

/// What a chat's agent says of the pages it shows (B14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shows {
    /// Its replies are read for pages.
    pub reads: bool,
    /// The openings of the older reference read in them.
    pub markers: Vec<&'static str>,
    /// Where under `$HOME` its pages are kept, shown though hidden.
    pub dirs: Vec<&'static str>,
    /// Who the words say showed a page.
    pub who: &'static str,
}

impl Shows {
    /// The chat's own entry's answer (B14): a chat with no entry, or of an agent that shows no pages, has none read and
    /// no folder. (Every agent's marker read in every chat, `pages-from-the-chats-agent` off, was removed, the
    /// flag being on in production.)
    pub fn of(def: Option<&crate::agent::AgentDef>) -> Self {
        let shows = def.filter(|d| d.quirks.shows_pages);
        Shows {
            reads: shows.is_some(),
            markers: shows.and_then(|d| d.page_marker).into_iter().collect(),
            dirs: shows.and_then(|d| d.quirks.pages).into_iter().collect(),
            who: def.map(|d| d.look.name).unwrap_or("The agent"),
        }
    }

    /// The pages a reply's text names, as this chat's agent reads them.
    fn shown_in(&self, text: &str) -> Vec<wire::shows::VisRef> {
        if self.reads && wire::shows::may_hold(text, &self.markers) { wire::shows::shown_in(text, &self.markers) } else { Vec::new() }
    }
}

impl Vis {
    /// A live update: an agent message's text is read as it streams; anything else ends the message.
    pub fn note(&self, n: &SessionNotification, shows: &Shows) {
        let mut all = self.by_session.lock().unwrap();
        let e = all.entry(n.session_id.0.to_string()).or_default();
        match text_of(&n.update) {
            Some(t) => {
                e.tail.push_str(t);
                for r in shows.shown_in(&e.tail) {
                    e.names.insert(r.path);
                }
            }
            None => e.tail.clear(),
        }
    }

    /// Every page path the chat's record names, reading the record once.
    pub fn names(&self, session: &str, transcript: &Path, shows: &Shows) -> HashSet<String> {
        let scanned = self.by_session.lock().unwrap().get(session).is_some_and(|e| e.scanned);
        if !scanned {
            let found = scan(transcript, shows);
            let mut all = self.by_session.lock().unwrap();
            let e = all.entry(session.to_owned()).or_default();
            e.names.extend(found);
            e.scanned = true;
        }
        self.by_session.lock().unwrap().get(session).map(|e| e.names.clone()).unwrap_or_default()
    }
}

/// The pages a record names: its agent messages joined chunk by chunk, each read for references. A
/// line that is no message chunk ends the message. Lines are read whole but parsed only when they are one.
pub fn scan(transcript: &Path, shows: &Shows) -> HashSet<String> {
    let mut out = HashSet::new();
    if !shows.reads {
        return out;
    }
    let Ok(f) = std::fs::File::open(transcript) else { return out };
    let mut r = std::io::BufReader::new(f);
    let mut buf = Vec::new();
    let mut msg = String::new();
    let flush = |msg: &mut String, out: &mut HashSet<String>| {
        out.extend(shows.shown_in(msg).into_iter().map(|v| v.path));
        msg.clear();
    };
    loop {
        buf.clear();
        match r.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let is_chunk = buf.windows(19).any(|w| w == b"agent_message_chunk");
        let text = is_chunk
            .then(|| serde_json::from_slice::<serde_json::Value>(&buf).ok())
            .flatten()
            .filter(|v| v.pointer("/update/update/sessionUpdate").and_then(|k| k.as_str()) == Some("agent_message_chunk"))
            .map(|v| v.pointer("/update/update/content/text").and_then(|t| t.as_str()).unwrap_or("").to_owned());
        match text {
            Some(t) => msg.push_str(&t),
            None => flush(&mut msg, &mut out),
        }
    }
    flush(&mut msg, &mut out);
    out
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Where under `$HOME` the agents keep the pages they make (step 6: each one's entry, `quirks.pages`; Codex's
/// `.codex/visualizations`), as spelled: every entry's with the flag off, the chat's own with it on ([`Shows`]).
fn pages_dirs(shows: &Shows) -> Vec<PathBuf> {
    let Some(h) = home() else { return Vec::new() };
    shows.dirs.iter().map(|p| h.join(p)).collect()
}

/// Who names the pages in the words the page shows ("Codex showed …"): the first agent whose entry says it shows
/// pages with the flag off, the chat's own with it on ([`Shows::who`]).
pub fn shower(shows: &Shows) -> &'static str {
    shows.who
}

/// Where a named page is: an absolute path (or `~/…`) as it is; a bare name (the older form) in the
/// chat's folder, else in Codex's folder for that chat (`~/.codex/visualizations/<y>/<m>/<d>/<session>/`).
fn candidates(raw: &str, folder: Option<&Path>, session: &str, shows: &Shows) -> Vec<PathBuf> {
    if let Some(p) = crate::attach::expand(raw) {
        return vec![p];
    }
    let mut out = Vec::new();
    if let Some(f) = folder {
        out.push(f.join(raw));
    }
    for base in pages_dirs(shows) {
        let dirs = |p: &Path| std::fs::read_dir(p).map(|r| r.flatten().map(|e| e.path()).collect::<Vec<_>>()).unwrap_or_default();
        for y in dirs(&base) {
            for m in dirs(&y) {
                for d in dirs(&m) {
                    out.push(d.join(session).join(raw));
                }
            }
        }
    }
    out
}

fn is_html(p: &Path) -> bool {
    matches!(p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(), Some("html" | "htm"))
}

fn answer(state: &str, why: &str) -> VisAnswer {
    VisAnswer { state: state.into(), why: why.into() }
}

/// What the host says of a page `raw` a chat named, and its real path when it shows it.
pub fn check(raw: &str, session: &str, folder: Option<&Path>, named: &HashSet<String>, mode: PagesOutside, allowed: &[String], shows: &Shows) -> Result<PathBuf, VisAnswer> {
    if !named.contains(raw) {
        return Err(answer("blocked", "not a page this chat's agent named"));
    }
    let Some(spelled) = candidates(raw, folder, session, shows).into_iter().find(|p| p.is_file()) else {
        return Err(answer("missing", "file not found"));
    };
    let Ok(real) = spelled.canonicalize() else { return Err(answer("missing", "file not found")) };
    if !is_html(&spelled) || !is_html(&real) {
        return Err(answer("blocked", "not an HTML page"));
    }
    if std::fs::metadata(&real).map(|m| m.len()).unwrap_or(u64::MAX) > VIS_MAX_BYTES {
        return Err(answer("blocked", "over 2 MB"));
    }
    let roots = crate::links::Roots::current();
    // In the chat's folder: always.
    if let Some(f) = folder {
        if crate::files::resolve_with(f, &spelled.display().to_string(), &roots).is_some() {
            return Ok(real);
        }
    }
    let outside = Err(answer("blocked", "outside this chat's folder"));
    match mode {
        PagesOutside::FolderOnly => outside,
        PagesOutside::Named => {
            // The agent's own folder of pages, hidden as it is, reached without a link out of it.
            for h in pages_dirs(shows) {
                let Ok(cv) = h.canonicalize() else { continue };
                let lexical = spelled.components().collect::<PathBuf>();
                if real.starts_with(&cv) && (lexical.starts_with(&h) || lexical.starts_with(&cv)) {
                    let no_parent = !lexical.components().any(|c| matches!(c, std::path::Component::ParentDir));
                    if no_parent {
                        return Ok(real);
                    }
                }
            }
            let hidden = spelled.components().any(|c| matches!(c, std::path::Component::Normal(n) if n.to_string_lossy().starts_with('.')));
            match crate::links::resolve_abs(&spelled, &roots) {
                Ok(r) if !hidden && roots.allows(&r) && r == real => Ok(real),
                _ => outside,
            }
        }
        PagesOutside::Listed => {
            let inside = allowed.iter().filter_map(|a| crate::attach::expand(a)).filter_map(|a| a.canonicalize().ok()).any(|a| real.starts_with(&a));
            if inside { Ok(real) } else { outside }
        }
        PagesOutside::Any => Ok(real),
    }
}

fn escape_html(input: &str) -> String {
    input.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// A whole document, not a fragment: served as it is.
pub fn is_document(text: &str) -> bool {
    let t = text.trim_start_matches('\u{feff}').trim_start();
    let lower: String = t.chars().take(16).collect::<String>().to_ascii_lowercase();
    lower.starts_with("<!doctype") || lower.starts_with("<html")
}

/// Codex's viewer around a fragment (`render_fragment`), dark, with the `window.openai` stand-in; wide
/// pages up to 1024 px (or the pane), others 736 px.
pub fn render_fragment(fragment: &str, title: &str, wide: bool) -> String {
    let runtime = VIEWER_RUNTIME.replacen(FRAGMENT_PLACEHOLDER, fragment, 1);
    let escaped_title = escape_html(title);
    let frame = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><meta name=\"referrer\" content=\"no-referrer\"><meta name=\"color-scheme\" content=\"dark\"><meta http-equiv=\"Content-Security-Policy\" content=\"{FRAME_CSP}\"><title>{escaped_title}</title><style>{VIEWER_STYLESHEET}\nhtml>body{{padding:0}}\n:root{{color-scheme:dark !important}}</style>{OPENAI_STANDIN}</head><body>{runtime}</body></html>"
    );
    let shell_csp = FRAME_CSP.replace("frame-src 'none'", "frame-src 'self'");
    let max = if wide { "1024px" } else { "736px" };
    let shell_style = format!(":root{{color-scheme:dark;background:rgb(24 24 24)}}html,body{{margin:0}}body{{box-sizing:border-box;padding:1rem;background:inherit}}iframe{{display:block;width:100%;max-width:{max};height:calc(100vh - 2rem);margin:0 auto;border:0}}");
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><meta name=\"referrer\" content=\"no-referrer\"><meta name=\"color-scheme\" content=\"dark\"><meta http-equiv=\"Content-Security-Policy\" content=\"{shell_csp}\"><title>{escaped_title}</title><style>{shell_style}</style></head><body><iframe class=\"codex-visualization\" data-wide=\"{wide}\" sandbox=\"allow-scripts\" referrerpolicy=\"no-referrer\" title=\"{escaped_title}\" srcdoc=\"{}\"></iframe></body></html>",
        escape_html(&frame)
    )
}

/// The page to send for a file: a fragment wrapped, a document as it is.
pub fn page_for(path: &Path, title: Option<&str>, wide: bool) -> std::io::Result<String> {
    let text = std::fs::read_to_string(path)?;
    if is_document(&text) {
        return Ok(text);
    }
    let fallback = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Visualization").replace('-', " ");
    Ok(render_fragment(&text, title.filter(|t| !t.trim().is_empty()).unwrap_or(&fallback), wide))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_fragment_is_wrapped_dark_and_a_document_is_not() {
        let p = render_fragment("<div id=\"x\">hi</div>", "My <chart>", true);
        assert!(p.contains("sandbox=\"allow-scripts\"") && p.contains("max-width:1024px") && p.contains("color-scheme:dark"));
        assert!(p.contains("&lt;div id=&quot;x&quot;&gt;hi") && p.contains("My &lt;chart&gt;") && p.contains("window.openai"));
        assert!(render_fragment("x", "t", false).contains("max-width:736px"));
        assert!(is_document("\n<!DOCTYPE html><html>") && is_document("<HTML>") && !is_document("<div>"));
    }

    /// B14: only the chat's own agent's pages are read, and a chat of an agent that shows no pages has none read,
    /// whatever its replies say.
    #[test]
    fn pages_come_from_the_chats_own_agent() {
        use agent_client_protocol_schema::v1::{ContentChunk, SessionId, TextContent};
        let codex = crate::agent::by_id("codex");
        let claude = crate::agent::by_id("claude");
        // Codex's own; Claude's none; no entry none.
        assert_eq!(Shows::of(codex), Shows { reads: true, markers: vec!["::codex-inline-vis{"], dirs: vec![".codex/visualizations"], who: "Codex" });
        assert_eq!(Shows::of(claude), Shows { reads: false, markers: vec![], dirs: vec![], who: "Claude" });
        assert_eq!(Shows::of(None), Shows { reads: false, markers: vec![], dirs: vec![], who: "The agent" });
        // The same reply, live and in a record: named for Codex's chat, never for Claude's.
        let reply = "Made it: ::codex-inline-vis{file=\"chart.html\"} and \u{e200}visualize\u{e202}{\"path\":\"/h/p.html\"}\u{e201}";
        let chunk = |sid: &str| SessionNotification::new(SessionId::new(sid), SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(reply)))));
        let dir = std::env::temp_dir().join(format!("vis-shows-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rec = dir.join("t.jsonl");
        let line = serde_json::json!({ "update": { "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": reply } } } });
        std::fs::write(&rec, format!("{line}\n")).unwrap();
        let both: HashSet<String> = ["chart.html".to_owned(), "/h/p.html".to_owned()].into();
        for (def, want) in [(codex, both.clone()), (claude, HashSet::new())] {
            let sh = Shows::of(def);
            let v = Vis::default();
            v.note(&chunk("s"), &sh);
            assert_eq!(v.by_session.lock().unwrap().get("s").map(|e| e.names.clone()).unwrap_or_default(), want, "live, {:?}", def.map(|d| d.id));
            assert_eq!(scan(&rec, &sh), want, "record, {:?}", def.map(|d| d.id));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn modes_allow_and_block_as_written() {
        let base = std::env::temp_dir().join(format!("vis-modes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let folder = base.join("work");
        let other = base.join("other");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(folder.join("in.html"), "<p>").unwrap();
        std::fs::write(other.join("out.html"), "<p>").unwrap();
        std::fs::write(other.join("big.html"), vec![b'a'; (VIS_MAX_BYTES + 1) as usize]).unwrap();
        std::fs::write(other.join("note.txt"), "x").unwrap();
        let s = |p: &Path| p.display().to_string();
        let named: HashSet<String> = [s(&folder.join("in.html")), s(&other.join("out.html")), s(&other.join("big.html")), s(&other.join("note.txt")), s(&other.join("gone.html"))].into_iter().collect();
        let f = Some(folder.as_path());
        let sh = Shows::of(crate::agent::by_id("codex"));
        let st = |r: Result<PathBuf, VisAnswer>| r.map(|_| "ok".to_owned()).unwrap_or_else(|a| a.state);
        for m in [PagesOutside::FolderOnly, PagesOutside::Named, PagesOutside::Listed, PagesOutside::Any] {
            assert_eq!(st(check(&s(&folder.join("in.html")), "s", f, &named, m, &[], &sh)), "ok");
            assert_eq!(st(check(&s(&other.join("gone.html")), "s", f, &named, m, &[], &sh)), "missing");
            assert_eq!(st(check(&s(&other.join("big.html")), "s", f, &named, m, &[], &sh)), "blocked");
            assert_eq!(st(check(&s(&other.join("note.txt")), "s", f, &named, m, &[], &sh)), "blocked");
            assert_eq!(st(check(&s(&base.join("never.html")), "s", f, &named, m, &[], &sh)), "blocked");
        }
        let out = s(&other.join("out.html"));
        assert_eq!(st(check(&out, "s", f, &named, PagesOutside::FolderOnly, &[], &sh)), "blocked");
        assert_eq!(st(check(&out, "s", f, &named, PagesOutside::Listed, &[], &sh)), "blocked");
        assert_eq!(st(check(&out, "s", f, &named, PagesOutside::Listed, &[s(&other)], &sh)), "ok");
        assert_eq!(st(check(&out, "s", f, &named, PagesOutside::Any, &[], &sh)), "ok");
        let _ = std::fs::remove_dir_all(&base);
    }
}
