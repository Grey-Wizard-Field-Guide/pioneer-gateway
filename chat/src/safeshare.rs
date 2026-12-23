//! Safe-Share in the page (`docs/local docs): this window's switch, the
//! masker it draws with, and the one helper that masks every plain text the window writes.
//!
//! Text reaches the screen two ways, and the mask sits on both. Formatted text goes through
//! `markdown::render`, which masks its words and code before they become the page (tokens drawn in the
//! quiet colour). Plain text written straight into a view (names, paths, output, tooltips, the window's
//! title) goes through [`net`]: one observer on the whole page that masks each text and tooltip as the
//! page writes it, before the browser draws (its callback runs before the next frame), so every view,
//! new ones too, is covered without each asking. Its writes are only to what is drawn; the page's own
//! state keeps the real text, and turning the window off puts the real text back.
//!
//! Display only: what agents get, what the memory keeps and every file stay as they are.

use std::{cell::RefCell, rc::Rc};

use dioxus::prelude::*;
use wire::{
    Project,
    safeshare::{Found, Masker, Piece, SafeShareSettings},
};

/// What the window knows: its own switch, the shared words and copy choice, what the Gateway found on
/// this machine, the projects (their private marks), and the masker built from them.
#[derive(Clone, Default)]
pub struct State {
    /// This window is on.
    pub on: bool,
    /// The Gateway has said this window's switch (until then a reload of an on window keeps it on).
    pub known: bool,
    pub settings: SafeShareSettings,
    pub found: Found,
    pub projects: Vec<Project>,
    /// The masker while this window is on.
    pub masker: Option<Rc<Masker>>,
    /// A masker for desktop notices, built whenever any window is on.
    pub notices: Option<Rc<Masker>>,
}

pub static SS: GlobalSignal<State> = Signal::global(State::default);

/// This window's switch on its own: a window that is off subscribes only to this, which changes only when
/// the window is turned on or off; the words, projects and masker (`SS`) are read only while it is on.
pub static ON: GlobalSignal<bool> = Signal::global(|| false);

thread_local! {
    /// The window's way to tell the Gateway its switch (set by the mount).
    static SEND: RefCell<Option<Rc<dyn Fn(bool)>>> = RefCell::new(None);
    /// The masker the page-wide helper uses.
    static NET_MASKER: RefCell<Option<Rc<Masker>>> = const { RefCell::new(None) };
    static NET_READY: RefCell<bool> = const { RefCell::new(false) };
}

/// Whether a Dioxus runtime is running (the page; not a native unit test).
fn live() -> bool {
    dioxus::dioxus_core::Runtime::try_current().is_some()
}

/// Whether this window is on (subscribes the reading component).
pub fn on() -> bool {
    live() && *ON.read()
}

/// The masker of a window that is on (subscribes the reading component); `None` when off.
pub fn masker() -> Option<Rc<Masker>> {
    if !on() {
        return None;
    }
    SS.read().masker.clone()
}

/// Text as this window may draw it.
pub fn m(text: &str) -> String {
    match masker() {
        Some(mk) => mk.mask(text).into_owned(),
        None => text.to_owned(),
    }
}

/// A path the Editor knows, by the one rule for paths, in a window that is on.
pub fn path(p: &str, file: bool) -> String {
    match masker() {
        Some(mk) => mk.mask_path(p, file),
        None => p.to_owned(),
    }
}

/// A path shown relative to a folder the Editor knows (a commit's files, a tool's target).
pub fn rel(folder: &str, rel: &str, file: bool) -> String {
    match masker() {
        Some(mk) => mk.mask_rel(folder, rel, file),
        None => rel.to_owned(),
    }
}

/// One name of a known path (a tree's folder or file, a folder's name in a list), in a window that is on.
pub fn name(full: &str, shown: &str, file: bool) -> String {
    match masker() {
        Some(mk) => mk.mask_name(full, file),
        None => shown.to_owned(),
    }
}

/// Whether a chat or a folder is absent from this window (it is on and they belong to a private project).
pub fn absent(chat: Option<&str>, folders: &[&str]) -> bool {
    if !on() {
        return false;
    }
    let s = SS.read();
    s.on && wire::safeshare::private_of(&s.projects, chat, folders)
}

/// Whether a chat is absent from this window (its id and its folder).
pub fn absent_entry(e: &wire::SessionEntry) -> bool {
    absent(Some(e.session_id.0.as_ref()), &[&e.folder.path])
}

/// Whether a project is absent from this window.
pub fn project_absent(id: Option<&str>) -> bool {
    if !on() {
        return false;
    }
    let s = SS.read();
    s.on && id.is_some_and(|id| s.projects.iter().any(|p| p.id == id && p.private))
}

/// [`project_absent`] as it is now, read without subscribing: for code that changes the workspace (a write
/// is never re-run because the window was turned on or off; item 72).
pub fn project_absent_now(id: Option<&str>) -> bool {
    if !live() || !*ON.peek() {
        return false;
    }
    let s = SS.peek();
    s.on && id.is_some_and(|id| s.projects.iter().any(|p| p.id == id && p.private))
}

/// What a Copy button gives: in a window that is on, what is on screen, unless Settings › Safe-Share
/// says to copy the real text.
pub fn copy_text(text: String) -> String {
    let s = SS.peek();
    match (&s.masker, s.settings.copy_real) {
        (Some(mk), false) => mk.mask(&text).into_owned(),
        _ => text,
    }
}

/// A desktop notice belongs to no window: while any window is on it is masked, and none about a private
/// project's chat is sent. `None`: not sent.
pub fn notice(title: &str, body: &str, chat: &str, folder: &str) -> Option<(String, String)> {
    let s = SS.peek();
    match &s.notices {
        None => Some((title.to_owned(), body.to_owned())),
        Some(_) if wire::safeshare::private_of(&s.projects, Some(chat), &[folder]) => None,
        Some(mk) => Some((mk.mask(title).into_owned(), mk.mask(body).into_owned())),
    }
}

/// A link's address: kept out of sight in a window that is on (`data-ss-href`), read from there.
pub fn real_href(a: &web_sys::Element) -> String {
    use wasm_bindgen::JsCast;
    let origin = || web_sys::window().and_then(|w| w.location().origin().ok()).unwrap_or_default();
    a.get_attribute("data-ss-href").map(|h| if h.starts_with('/') && !h.starts_with("//") { format!("{}{h}", origin()) } else { h }).or_else(|| a.dyn_ref::<web_sys::HtmlAnchorElement>().map(|x| x.href())).or_else(|| a.get_attribute("href")).unwrap_or_default()
}

/// The mount's way to tell the Gateway this window's switch.
pub fn set_sender(f: Rc<dyn Fn(bool)>) {
    SEND.with(|s| *s.borrow_mut() = Some(f));
}

/// Turn this window on or off (Alt H, the eye's menu, the badge's menu).
pub fn set_on(on: bool) {
    if SS.peek().on == on {
        return;
    }
    if on {
        // Nothing of a private project, nor the real text, is drawn while the page catches up.
        hold_until_drawn();
    }
    SS.write().on = on;
    SS.write().known = true;
    rebuild();
    *ON.write() = on;
    SEND.with(|s| {
        if let Some(f) = s.borrow().as_ref() {
            f(on);
        }
    });
}

/// The Gateway said this window's switch (on connect).
pub fn set_known(on: bool) {
    let changed = SS.peek().on != on || !SS.peek().known;
    if changed {
        if on {
            hold_until_drawn();
        }
        let mut s = SS.write();
        s.on = on;
        s.known = true;
        drop(s);
        rebuild();
        *ON.write() = on;
    }
}

pub fn set_settings(settings: &SafeShareSettings) {
    if &SS.peek().settings != settings {
        SS.write().settings = settings.clone();
        rebuild();
    }
}

pub fn set_found(found: &Found) {
    if &SS.peek().found != found {
        SS.write().found = found.clone();
        rebuild();
    }
}

pub fn set_projects(projects: &[Project]) {
    // Only what the masker reads: names, folders and the private marks.
    let key = |ps: &[Project]| ps.iter().map(|p| (p.id.clone(), p.name.clone(), p.folders.clone(), p.chats.len(), p.private)).collect::<Vec<_>>();
    if key(&SS.peek().projects) != key(projects) || SS.peek().projects.iter().zip(projects).any(|(a, b)| a.chats != b.chats) {
        SS.write().projects = projects.to_vec();
        rebuild();
    }
}

/// The masker built again from what the window knows; the page-wide helper follows.
fn rebuild() {
    let s = SS.peek().clone();
    let any = s.on || s.found.any_on;
    let built = any.then(|| Rc::new(Masker::new(&s.settings, &s.found, &s.projects)));
    if let (Some(new), Some(old)) = (&built, s.masker.as_ref().or(s.notices.as_ref())) {
        new.keep_numbers(old);
    }
    let mine = if s.on { built.clone() } else { None };
    {
        let mut w = SS.write();
        w.masker = mine.clone();
        w.notices = built;
    }
    keep(&s);
    net(mine);
}

/// Kept in this window's `sessionStorage` (the switch's truth is the Gateway's): a reload of an on window
/// is masked from its first frame, before the Gateway has answered.
fn keep(s: &State) {
    let Some(st) = web_sys::window().and_then(|w| w.session_storage().ok().flatten()) else { return };
    if s.on {
        let private: Vec<&Project> = s.projects.iter().filter(|p| p.private).collect();
        let v = serde_json::json!({ "settings": s.settings, "found": s.found, "projects": private });
        let _ = st.set_item("pioneer-safe-share", &v.to_string());
    } else {
        let _ = st.remove_item("pioneer-safe-share");
    }
}

/// At the page's start: a window that was on before a reload is on from its first frame.
pub fn boot() {
    let Some(st) = web_sys::window().and_then(|w| w.session_storage().ok().flatten()) else { return };
    let Some(v) = st.get_item("pioneer-safe-share").ok().flatten().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) else { return };
    let settings: SafeShareSettings = serde_json::from_value(v["settings"].clone()).unwrap_or_default();
    let found: Found = serde_json::from_value(v["found"].clone()).unwrap_or_default();
    let projects: Vec<Project> = serde_json::from_value(v["projects"].clone()).unwrap_or_default();
    let mk = Rc::new(Masker::new(&settings, &found, &projects));
    {
        let mut w = SS.write();
        w.on = true;
        w.settings = settings;
        w.found = found;
        w.projects = projects;
        w.masker = Some(mk.clone());
        w.notices = Some(mk.clone());
    }
    *ON.write() = true;
    hold_until_drawn();
    net(Some(mk));
}

/// Invoke a zero-arg method on `window.__ss` via `js_sys::Reflect` (no `eval` / `Function::new`).
fn call_ss_helper(method: &str) -> bool {
    use wasm_bindgen::JsCast;
    let Some(w) = web_sys::window() else { return false };
    let Ok(ss) = js_sys::Reflect::get(&w, &"__ss".into()) else { return false };
    if ss.is_undefined() || ss.is_null() {
        return false;
    }
    let Ok(fn_val) = js_sys::Reflect::get(&ss, &method.into()) else { return false };
    let Ok(func) = fn_val.dyn_into::<js_sys::Function>() else { return false };
    func.call0(&ss).is_ok()
}

/// The page is hidden until the next frames are drawn: turning on with a private tab open, the page
/// moves off it first, and no frame shows it. Uses direct `web_sys` DOM calls + bundled `safeshare.js`.
fn hold_until_drawn() {
    let Some(w) = web_sys::window() else { return };
    if let Some(root) = w.document().and_then(|d| d.document_element()) {
        let _ = root.class_list().add_1("ss-hold");
    }
    if !call_ss_helper("hold") {
        let _ = js_sys::Reflect::set(&w, &"__ssPendingHold".into(), &wasm_bindgen::JsValue::TRUE);
        // Safety fallback in pure `web_sys` in case the script asset is still loading.
        if let Some(root) = w.document().and_then(|d| d.document_element()) {
            let cb = wasm_bindgen::closure::Closure::once_into_js(move || {
                let _ = root.class_list().remove_1("ss-hold");
            });
            if let Ok(f) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(cb) {
                let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(&f, 400);
            }
        }
    }
}

/// The page-wide helper: on with a masker, off with none (the real text put back).
fn net(mk: Option<Rc<Masker>>) {
    use wasm_bindgen::{JsCast, prelude::Closure};
    let first = NET_READY.with(|r| !std::mem::replace(&mut *r.borrow_mut(), true));
    if first {
        // `scope`: the message or card the text is in (its tokens counted within it), or below 0 for none (a
        // count of its own).
        let f = Closure::<dyn Fn(String, f64) -> String>::new(|t: String, scope: f64| NET_MASKER.with(|m| match m.borrow().as_ref() {
            Some(mk) => {
                let _s = mk.enter((scope >= 0.0).then_some(scope as u64));
                mk.mask(&t).into_owned()
            }
            None => t,
        }));
        if let Some(w) = web_sys::window() {
            let _ = js_sys::Reflect::set(&w, &"__ssMask".into(), f.as_ref().unchecked_ref());
        }
        f.forget();
    }
    let on = mk.is_some();
    NET_MASKER.with(|m| *m.borrow_mut() = mk);
    if let Some(w) = web_sys::window() {
        let _ = js_sys::Reflect::set(&w, &"__ssPendingOn".into(), &wasm_bindgen::JsValue::from_bool(on));
    }
    let _ = call_ss_helper(if on { "on" } else { "off" });
}

/// Masked text in pieces: tokens in the quiet colour, replacements as ordinary text.
#[component]
pub fn Masked(text: String) -> Element {
    match masker() {
        None => rsx! { "{text}" },
        Some(mk) => {
            let pieces = mk.pieces(&text);
            rsx! {
                for p in pieces {
                    match p {
                        Piece::Token(t) => rsx! { span { class: "ss-tok", "{t}" } },
                        Piece::Text(t) | Piece::Swap(t) => rsx! { "{t}" },
                    }
                }
            }
        }
    }
}

/// Masked HTML text for the Markdown renderer: escaped, tokens in the quiet colour.
pub fn html_pieces(mk: &Masker, text: &str, escape: impl Fn(&str) -> String) -> Option<String> {
    let pieces = mk.pieces(text);
    if pieces.len() == 1 && matches!(&pieces[0], Piece::Text(t) if t == text) {
        return None;
    }
    let mut out = String::with_capacity(text.len() + 32);
    for p in pieces {
        match p {
            Piece::Token(t) => {
                out.push_str("<span class=\"ss-tok\">");
                out.push_str(&escape(&t));
                out.push_str("</span>");
            }
            Piece::Text(t) | Piece::Swap(t) => out.push_str(&escape(&t)),
        }
    }
    Some(out)
}

/// The unfinished last word of streaming text, held back in a window that is on.
pub fn hold_unfinished(text: &str) -> &str {
    wire::safeshare::hold_unfinished(text)
}
