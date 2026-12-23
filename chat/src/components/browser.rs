//! The Browser pane: a link a chat names (web
//! pages, PDFs, pages and files of our own folders) opens in the browser pane beside the pane it was
//! clicked in ([`wsp::browser_beside`]: that pane's neighbour to its right in its row), else in a new one
//! made to its right. Another chat's browser pane is never used. Back, forward, reload, the address (it
//! stays in its own pane) and Open in a browser tab. It is the browser's own `iframe`: the app never
//! reads into it (no script bridge); ← and → step through what the pane itself opened, kept in its
//! layout record (`open`, `at`).
//!
//! - **A domain on Settings → Chat's "Open in their own tab"** opens in its own browser tab, never here.
//! - **Any other web address** is checked by the host first (`host/git` `Frame`: redirects followed, the
//!   last answer's `X-Frame-Options` and `frame-ancestors`), once per address. One that refuses opens in
//!   its own browser tab (the click asked for it), silently: no notice, no pane made, every pane keeps
//!   what it showed.
//! - **The frame's sandbox:** a web page gets `allow-scripts allow-same-origin allow-forms allow-popups
//!   allow-popups-to-escape-sandbox` and never `allow-top-navigation`, so a site can't replace the app.
//!   Our own files (`/files/…`, `/folder-files/…`) carry `Content-Security-Policy: sandbox allow-scripts`
//!   on their response, which sandboxes them in an opaque origin as in a tab today; their frame has no
//!  sandbox attribute, because Chromium refuses to show a PDF in a frame that has one (checked:
//!   "blocked" with the attribute, its PDF viewer without; the response's own sandbox does not block it).
//!   A web address the host found to be a PDF is shown the same way: Chromium's viewer draws it, no page
//!   script runs.
//! - **↻ and the same link again show the page as it is now** (our rebuilt
//!   docs page stayed old in the pane through repeated ↻). Drawing the frame anew with the same `src` is an
//!   ordinary navigation, which Chromium answers from its HTTP cache when the page's answer let it keep it
//!   (`Last-Modified` alone, as Python's http.server sends: measured, zero requests). A frame of another
//!   origin can't be told to reload (`location.reload` is same-origin only; `src` set again and
//!   `location.replace` were answered from the cache too), and the fix is the pane's alone (no server
//!  changes). So ↻, and a link to the page the pane shows (its fragment aside), load
//!   it with a mark of that reload on its query ([`FRESH`], before any `#fragment`): an address the browser
//!   has never kept, so the site is asked. Only a reload is marked; a new address loads as it is. The bar,
//!   ← →, Open in a browser tab and the layout keep the address as it was. Our own routes are fetched anew
//!   by any new frame (they send `no-store`).
//! - **A sound or a video** (an address whose path ends in one's extension; turn 105) plays in the Editor's
//!   own player in place of a frame (`video::BrowserMedia`), a web address through the Gateway Service's
//!   `/web-media`, which answers ranges, so it seeks and scrubs even from a server that doesn't.
//! - **Pane lock**: [`place`] passes a locked Browser pane over (the `usable` it gives
//!   [`wsp::browser_beside`], and the origin's own pane), so a link never changes it.

use std::collections::{HashMap, HashSet};

use dioxus::prelude::*;
use wire::{FrameAnswer, GitRequest, PaneWidget, SplitDir, WidgetKind, Workspace};

use super::{
    Glyph, PaneCtx,
    registry::WidgetProps,
    widgets::{GitCall, ask_within},
    workspace_view::{active_mut, pane_tab_mut},
};
use crate::{model::ChatIntent, workspace as wsp};

/// The sandbox a web page's frame gets.
pub const SANDBOX: &str = "allow-scripts allow-same-origin allow-forms allow-popups allow-popups-to-escape-sandbox";
/// How many addresses a pane keeps for ← and →.
const KEEP: usize = 50;

/// Bumped when the host answers about a site, so the panes draw again.
static ANSWERS: GlobalSignal<u32> = Signal::global(|| 0);
/// Each Browser pane's reloads (turn 84): the page reloaded (its address without the fragment) and how
/// many times, so the frame is drawn anew with a new mark while the pane shows that page.
static RELOADS: GlobalSignal<HashMap<String, (String, u32)>> = Signal::global(HashMap::new);
/// The query parameter that marks one load of a page the browser may keep (see the module).
pub const FRESH: &str = "pioneer-fresh";

thread_local! {
    /// What the host said of each address, for this page.
    static KNOWN: std::cell::RefCell<HashMap<String, FrameAnswer>> = Default::default();
    static ASKED: std::cell::RefCell<HashSet<String>> = Default::default();
    /// When this page started (ms): the browser's cache outlives a page, so a mark is this page's.
    static STARTED: u64 = js_sys::Date::now() as u64;
}

/// An address without its fragment: the page it loads.
fn page_of(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

/// ↻, or the page the pane shows opened again: drawn anew and, for a web page, fetched from the site.
fn reload(pane: &str, url: &str) {
    let mut r = RELOADS.write();
    let e = r.entry(pane.to_owned()).or_insert_with(|| (String::new(), 0));
    e.0 = page_of(url).to_owned();
    e.1 += 1;
}

/// The address with one load's mark on its query, before its fragment (`#backlog` still scrolls there).
pub fn fresh(url: &str, mark: &str) -> String {
    let (base, frag) = match url.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (url, None),
    };
    let sep = if base.contains('?') { if base.ends_with('?') || base.ends_with('&') { "" } else { "&" } } else { "?" };
    let mut out = format!("{base}{sep}{FRESH}={mark}");
    if let Some(f) = frag {
        out.push('#');
        out.push_str(f);
    }
    out
}

/// One of our own file routes (a chat's `/files/…`, a folder's `/folder-files/…`).
pub fn is_own(url: &str) -> bool {
    url.starts_with(&format!("{}/", wire::FILES_PATH)) || url.starts_with(&format!("{}/", wire::FOLDER_FILES_PATH)) || is_vis(url)
}

/// A page Codex showed, served wrapped by the host.
pub fn is_vis(url: &str) -> bool {
    url.starts_with(&format!("{}/", wire::shows::VIS_PATH))
}

/// A page Codex showed: its path as Codex named it, and its title if it gave one.
pub fn vis_parts(url: &str) -> (String, Option<String>) {
    let q = url.split_once('?').map(|(_, q)| q).unwrap_or("");
    let get = |k: &str| q.split('&').find_map(|kv| kv.strip_prefix(&format!("{k}="))).map(percent_decode);
    (get("p").unwrap_or_default(), get("t").filter(|t| !t.is_empty()))
}

/// What an answer is kept under, as the host keeps it: the address, without its fragment (a redirect
/// is the address's, not its site's: one page of a site may move to a page that refuses).
fn key(url: &str) -> Option<String> {
    let (scheme, _) = url.split_once("://")?;
    matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https").then(|| url.split('#').next().unwrap_or(url).to_owned())
}

fn known(url: &str) -> Option<FrameAnswer> {
    let o = key(url)?;
    KNOWN.with(|k| k.borrow().get(&o).cloned())
}

fn remember(url: &str, a: FrameAnswer) {
    if let Some(o) = key(url) {
        KNOWN.with(|k| k.borrow_mut().insert(o, a));
        *ANSWERS.write() += 1;
    }
}

fn open_tab(url: &str) {
    if let Some(w) = web_sys::window() {
        let auth_url = crate::link::auth_asset_url_now(url);
        let _ = w.open_with_url_and_target(&auth_url, "_blank");
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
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

/// One of our own addresses as the bar shows it: the file's path in its folder.
pub fn own_path(url: &str) -> String {
    if is_vis(url) {
        return vis_parts(url).0;
    }
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let rest = path.strip_prefix(wire::FILES_PATH).or_else(|| path.strip_prefix(wire::FOLDER_FILES_PATH)).unwrap_or(path);
    // `/<session or folder key>/<rel…>`
    let rel = rest.trim_start_matches('/').split_once('/').map(|(_, r)| r).unwrap_or("");
    percent_decode(rel)
}

/// What the bar shows for an address.
pub fn shown(url: &str) -> String {
    if is_own(url) { own_path(url) } else { url.strip_prefix("https://").unwrap_or(url).to_owned() }
}

/// What the person typed in the bar, as an address: a web address (`https://`, or `http://` for this
/// machine or an address with a port), or a file of the pane's folder.
pub fn resolve(text: &str, folder: &str) -> Option<String> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    if t.starts_with("http://") || t.starts_with("https://") || is_own(t) {
        return Some(t.to_owned());
    }
    let first = t.split('/').next().unwrap_or("");
    let ext = t.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let file_like = matches!(ext.as_str(), "md" | "pdf" | "html" | "htm" | "txt" | "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "json" | "toml" | "rs" | "py");
    let webby = first.contains(':') || first == "localhost" || (first.contains('.') && !(file_like && !t.contains('/')));
    if !folder.is_empty() && folder != wire::PROJECT_FOLDERS && !webby {
        return Some(crate::links::folder_file_url(folder, t.trim_start_matches("./")));
    }
    let host = first.split(':').next().unwrap_or("");
    let local = host == "localhost" || host.chars().all(|c| c.is_ascii_digit() || c == '.') || first.contains(':');
    Some(format!("{}://{t}", if local { "http" } else { "https" }))
}

/// The Browser pane a link from `from` opens in (the one function that picks it): `from` itself when it is a
/// Browser pane (its own address bar), else the one beside it ([`wsp::browser_beside`]), else a new one
/// made to its right. `from` is the pane the link was clicked in (the focused pane if it is gone). Given
/// an address, the pane opens it. Returns the pane.
fn place(mut ws: Signal<Workspace>, url: String, folder: String, from: Option<String>) -> Option<String> {
    let mut w = ws.write();
    // The tab of the pane the link was clicked in (the open one).
    let tab = match from.as_deref() {
        Some(p) => pane_tab_mut(&mut w, p),
        None => active_mut(&mut w),
    };
    let at = from.filter(|p| wsp::find(&tab, p).is_some()).unwrap_or_else(|| tab.focused.clone());
    // Pane lock: a locked Browser pane is never used; the rule goes on past it (the one beside,
    // else a new one to the origin's right).
    let locked = wsp::locked_panes(&tab);
    let usable = |id: &str, _: &PaneWidget| !locked.iter().any(|l| l == id);
    let own = wsp::widget_of(&tab, &at).flatten().filter(|x| x.kind.id() == "browser" && usable(&at, x)).map(|_| at.clone());
    let found = own.or_else(|| wsp::browser_beside(&tab, &at, &usable)).and_then(|pid| wsp::widget_of(&tab, &pid).flatten().map(|x| (pid, x)));
    match found {
        Some((pid, mut x)) => {
            let cur = x.at.map(|a| a as usize).unwrap_or(x.open.len().saturating_sub(1));
            // The page it shows, opened again: a reload (turn 84).
            let again = x.open.get(cur).is_some_and(|c| page_of(c) == page_of(&url));
            x.open.truncate((cur + 1).min(x.open.len()));
            if x.open.last() != Some(&url) {
                x.open.push(url.clone());
            }
            if x.open.len() > KEEP {
                let cut = x.open.len() - KEEP;
                x.open.drain(..cut);
            }
            x.at = None;
            x.folder = folder;
            wsp::set_widget(tab, &pid, Some(x));
            if again {
                reload(&pid, &url);
            } else if let Some(e) = RELOADS.write().get_mut(&pid) {
                // Another page: loaded as it is (only a reload is marked).
                e.0.clear();
            }
            Some(pid)
        }
        None => {
            let n = wsp::split(tab, &at, SplitDir::Row, None, false);
            if let Some(n) = &n {
                wsp::set_widget(tab, n, Some(PaneWidget { kind: WidgetKind::new("browser"), folder, open: vec![url], at: None }));
            }
            n
        }
    }
}

/// Open an address (see the module): in the pane beside `from`, or in its own browser tab, silently, when
/// its domain is on the list or the host finds it refuses.
pub fn open(ws: Signal<Workspace>, call: GitCall, own_tab: Vec<String>, url: String, folder: Option<String>, from: Option<String>) {
    if is_own(&url) {
        place(ws, url, folder.unwrap_or_default(), from);
        return;
    }
    let Some(domain) = wire::web_domain(&url) else {
        // Not a web address the pane shows (mailto:, …): the browser's own handling.
        open_tab(&url);
        return;
    };
    if wire::on_own_tab_list(&own_tab, &domain) {
        open_tab(&url);
        return;
    }
    // A sound or a video plays in the Editor's player (turn 105), never in a frame: no frame check.
    if super::video::browser_media_src(&url).is_some() {
        place(ws, url, String::new(), from);
        return;
    }
    match known(&url) {
        Some(a) if a.allows => {
            place(ws, url, String::new(), from);
        }
        Some(_) => open_tab(&url),
        None => {
            spawn(async move {
                match ask_within::<FrameAnswer>(&call, GitRequest::Frame { url: url.clone() }, 6000).await {
                    Ok(a) => {
                        let allows = a.allows;
                        remember(&url, a);
                        if allows {
                            place(ws, url, String::new(), from);
                        } else {
                            open_tab(&url);
                        }
                    }
                    // The host could not say: shown here, where the browser says what it finds.
                    Err(_) => {
                        place(ws, url, String::new(), from);
                    }
                }
            });
        }
    }
}

/// ← and →: the pane's place in what it opened.
pub fn step(mut ws: Signal<Workspace>, pane: &str, to: u32) {
    let mut w = ws.write();
    let tab = pane_tab_mut(&mut w, pane);
    if let Some(Some(mut x)) = wsp::widget_of(&tab, pane) {
        if (to as usize) < x.open.len() {
            x.at = Some(to);
            wsp::set_widget(tab, pane, Some(x));
        }
    }
}

/// The pane's address and its place.
fn current(w: &PaneWidget) -> (Option<String>, usize) {
    let at = w.at.map(|a| a as usize).unwrap_or(w.open.len().saturating_sub(1)).min(w.open.len().saturating_sub(1));
    (w.open.get(at).cloned(), at)
}

/// Its title: the file's name, or the site (a framed page's own title can't be read from outside it).
pub fn title(p: &WidgetProps) -> String {
    match p.widget.as_ref().and_then(|w| current(w).0) {
        Some(u) if is_vis(&u) => {
            let (p, t) = vis_parts(&u);
            t.unwrap_or_else(|| wire::shows::VisRef { path: p, wide: false, title: None }.name())
        }
        Some(u) if is_own(&u) => own_path(&u).rsplit('/').next().unwrap_or("").to_owned(),
        Some(u) => wire::web_domain(&u).unwrap_or_else(|| "Browser".into()),
        None => "Browser".into(),
    }
}

#[allow(non_snake_case)]
pub fn BrowserBody(props: WidgetProps) -> Element {
    let ctx = use_context::<PaneCtx>();
    let on_intent = ctx.on_intent;
    let call = use_context::<GitCall>();
    let pane = props.pane.clone();
    let w = props.widget.clone().unwrap_or(PaneWidget { kind: WidgetKind::new("browser"), folder: String::new(), open: vec![], at: None });
    let (cur, at) = current(&w);
    let len = w.open.len();
    let mut typing = use_signal(|| None::<String>);
    let _ = ANSWERS.read();
    // A page restored from the layout, its site not asked yet this page: asked once (for a PDF's frame).
    if let Some(u) = cur.clone().filter(|u| !is_own(u) && wire::web_domain(u).is_some() && known(u).is_none() && super::video::browser_media_src(u).is_none()) {
        let o = key(&u).unwrap_or_default();
        if ASKED.with(|a| a.borrow_mut().insert(o)) {
            let call = call.clone();
            spawn(async move {
                if let Ok(a) = ask_within::<FrameAnswer>(&call, GitRequest::Frame { url: u.clone() }, 6000).await {
                    remember(&u, a);
                }
            });
        }
    }
    let own = cur.as_deref().is_some_and(is_own);
    let _pdf = cur.as_deref().and_then(known).is_some_and(|a| a.pdf);
    let secure = cur.as_deref().is_some_and(|u| u.starts_with("https://"));
    // Safe-Share: the address of an own file reads by the one rule for paths; a web address is masked
    // as text. What the person types shows as typed.
    let bar = typing().unwrap_or_else(|| {
        cur.as_deref()
            .map(|u| if !crate::safeshare::on() { shown(u) } else if is_own(u) && !is_vis(u) { crate::safeshare::path(&shown(u), true) } else { crate::safeshare::m(&shown(u)) })
            .unwrap_or_default()
    });
    let folder = w.folder.clone();
    let btn = "browser-nav size-7 grid place-items-center rounded-[6px] text-fg-dim cursor-pointer hover:bg-card hover:text-fg disabled:text-ghost disabled:cursor-default disabled:hover:bg-transparent";
    let (p1, p2) = (pane.clone(), pane.clone());
    let p3 = pane.clone();
    let p4 = pane.clone();
    let cur4 = cur.clone();
    let (reloaded, reloads) = RELOADS.read().get(&pane).cloned().unwrap_or_default();
    let out = cur.clone();
    let go_folder = folder.clone();
    rsx! {
        div { class: "browser-widget flex-1 min-h-0 flex flex-col", "data-widget": "Browser", "data-at": "{at}", "data-count": "{len}",
            div { class: "browser-bar h-11 shrink-0 flex items-center gap-1 px-2.5 border-b border-raised",
                button { class: "browser-back {btn}", title: "Back", disabled: at == 0 || len == 0,
                    onclick: move |_| if at > 0 { on_intent.call(ChatIntent::BrowserStep { pane: p1.clone(), to: (at - 1) as u32 }) },
                    Glyph { name: "back" } }
                button { class: "browser-forward {btn}", title: "Forward", disabled: at + 1 >= len,
                    onclick: move |_| if at + 1 < len { on_intent.call(ChatIntent::BrowserStep { pane: p2.clone(), to: (at + 1) as u32 }) },
                    Glyph { name: "forward" } }
                button { class: "browser-reload {btn}", title: "Reload", disabled: cur.is_none(),
                    onclick: move |_| if let Some(u) = &cur4 { reload(&p4, u) },
                    Glyph { name: "reload" } }
                div { class: "browser-address-wrap ml-1 flex-1 min-w-0 h-8 flex items-center gap-2 px-2.5 rounded-[7px] border border-line2 bg-bg focus-within:border-blue",
                    span { class: "shrink-0 text-muted flex",
                        if own { Glyph { name: "folder" } } else if secure { Glyph { name: "lock" } } else { Glyph { name: "globe" } }
                    }
                    input { class: "browser-address flex-1 min-w-0 bg-transparent text-fg text-[12.5px] font-mono outline-none",
                        placeholder: "An address, or a file in this pane's folder",
                        spellcheck: "false",
                        value: "{bar}",
                        oninput: move |e| typing.set(Some(e.value())),
                        onblur: move |_| typing.set(None),
                        onkeydown: move |e: KeyboardEvent| {
                            if e.key() == Key::Enter {
                                let text = typing.peek().clone().unwrap_or_default();
                                typing.set(None);
                                if let Some(u) = resolve(&text, &go_folder) {
                                    let f = is_own(&u).then(|| go_folder.clone());
                                    on_intent.call(ChatIntent::OpenInBrowser { url: u, folder: f, from: Some(p3.clone()) });
                                }
                            } else if e.key() == Key::Escape {
                                typing.set(None);
                            }
                        },
                    }
                }
                button { class: "browser-out shrink-0 h-8 inline-flex items-center gap-1.5 px-2.5 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue disabled:text-ghost disabled:cursor-default",
                    title: "Open this page in its own browser tab", disabled: out.is_none(),
                    onclick: move |_| if let Some(u) = &out { open_tab(u) },
                    Glyph { name: "external" } "Open in a browser tab"
                }
            }
            match cur.clone() {
                // A sound or a video (turn 105): the Editor's player, which seeks (see `video::browser_media_src`).
                Some(u) if super::video::browser_media_src(&u).is_some() => {
                    let k = format!("{at}-{reloads}-{u}");
                    let src = super::video::browser_media_src(&u).unwrap_or_default();
                    let path = u.split(['?', '#']).next().unwrap_or(&u);
                    let name = if is_own(&u) { own_path(&u) } else { percent_decode(path.rsplit('/').next().unwrap_or(path)) };
                    rsx! {
                        for k in std::iter::once(k) {
                            super::video::BrowserMedia { key: "{k}", src: src.clone(), name: name.clone() }
                        }
                    }
                }
                Some(u) => {
                    let k = format!("{at}-{reloads}-{u}");
                    // Never strip iframe `sandbox` for remote URLs (even if the remote claims `application/pdf`).
                    let sandbox = if own { None } else { Some(SANDBOX) };
                    // Reloaded: a web page's own address for this reload, so the site is asked (turn 84).
                    let marked = !own && reloads > 0 && reloaded == page_of(&u) && wire::web_domain(&u).is_some();
                    let src = if marked { fresh(&u, &format!("{}{reloads}", STARTED.with(|s| *s))) } else { u.clone() };
                    // Safe-Share: an own file's address carries this window's id, and the Gateway masks
                    // what it sends a window that is on.
                    let src = if own && crate::safeshare::on() { safe_share_src(&src) } else { src };
                    let iframe_src = crate::link::auth_asset_url(&src);
                    rsx! {
                        iframe { key: "{k}", class: "browser-frame flex-1 min-h-0 w-full border-0 bg-white",
                            src: "{iframe_src}", "data-address": "{u}", title: "{bar}", "sandbox": sandbox, referrerpolicy: "no-referrer",
                            // A page's own full screen (a video's button, the Fullscreen API) works inside the pane (omni's report).
                            "allow": "fullscreen",
                        }
                    }
                }
                None => rsx! {
                    div { class: "browser-empty flex-1 grid place-items-center text-faint text-[12.5px] p-6 text-center",
                        div { class: "flex flex-col items-center gap-2",
                            span { class: "text-muted", Glyph { name: "globe" } }
                            span { "Links you click in the chat beside this pane open here." }
                            span { class: "text-ghost", "Type an address above, or a file of this pane's folder." }
                        }
                    }
                },
            }
        }
    }
}

/// An own file's address with this window's id (`ss=`), before its fragment.
fn safe_share_src(src: &str) -> String {
    let (page, frag) = match src.split_once('#') {
        Some((p, f)) => (p, format!("#{f}")),
        None => (src, String::new()),
    };
    let sep = if page.contains('?') { '&' } else { '?' };
    format!("{page}{sep}ss={}{frag}", crate::link::window_id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_shows_a_site_or_a_files_path_and_takes_either() {
        assert_eq!(shown("https://docs.rs/dioxus/latest/dioxus/"), "docs.rs/dioxus/latest/dioxus/");
        assert_eq!(shown("http://127.0.0.1:8399/allow/one"), "http://127.0.0.1:8399/allow/one");
        let f = crate::links::folder_file_url("/w/p", "docs/my file.pdf");
        assert!(is_own(&f));
        assert_eq!(shown(&f), "docs/my file.pdf");
        assert_eq!(shown(&crate::links::file_url("s1", "notes/page.html")), "notes/page.html");
        assert_eq!(resolve("docs.rs/dioxus", "/w/p").as_deref(), Some("https://docs.rs/dioxus"));
        assert_eq!(resolve("127.0.0.1:8399/allow/three", "").as_deref(), Some("http://127.0.0.1:8399/allow/three"));
        assert_eq!(resolve("localhost:8096/a.html", "").as_deref(), Some("http://localhost:8096/a.html"));
        assert_eq!(resolve("docs/grounding/x.pdf", "/w/p"), Some(crate::links::folder_file_url("/w/p", "docs/grounding/x.pdf")));
        assert_eq!(resolve("README.md", "/w/p"), Some(crate::links::folder_file_url("/w/p", "README.md")));
        assert_eq!(resolve("  ", "/w/p"), None);
    }

    #[test]
    fn a_fresh_load_marks_the_query_and_keeps_the_fragment() {
        assert_eq!(fresh("http://127.0.0.1:9099/spike.html#backlog", "7"), "http://127.0.0.1:9099/spike.html?pioneer-fresh=7#backlog");
        assert_eq!(fresh("http://127.0.0.1:9099/spike.html", "7"), "http://127.0.0.1:9099/spike.html?pioneer-fresh=7");
        assert_eq!(fresh("https://a.org/p?x=1#s", "7"), "https://a.org/p?x=1&pioneer-fresh=7#s");
        assert_eq!(fresh("https://a.org/p?", "7"), "https://a.org/p?pioneer-fresh=7");
    }
}
