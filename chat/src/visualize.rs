//! Codex's "show this page" in the thread: each reference in Codex's text becomes a chip
//! where it stood ("Codex showed: <name> · Open beside"), never inside code; a `cite` reference and one
//! still streaming are left out. The host says whether it will show each page (`host/git`
//! `Visualization`), asked once per page and kept for this page; a click opens it in the browser pane
//! beside the chat, served wrapped by the host (`wire::shows::vis_url`).

use std::{collections::HashMap, ops::Range};

use dioxus::prelude::*;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use wire::shows::{Found, VisAnswer, VisRef};

/// Settings → Chat's choice for pages outside the folder, as part of what an answer is kept under: a
/// change asks the host again.
pub fn fingerprint() -> String {
    try_consume_context::<crate::prefs::PrefsCtx>()
        .map(|p| {
            let c = p.state.read().settings.chat.clone();
            format!("{}|{}", c.pages_outside.id(), c.pages_allowed.join("|"))
        })
        .unwrap_or_default()
}

fn key_of(session: &str, path: &str, fp: &str) -> (String, String) {
    (session.to_owned(), format!("{path}\u{0}{fp}"))
}

/// What the host said of each (session, page, setting), for this page.
pub static STATES: GlobalSignal<HashMap<(String, String), VisAnswer>> = Signal::global(HashMap::new);

thread_local! {
    static ASKED: std::cell::RefCell<std::collections::HashSet<(String, String)>> = Default::default();
}

/// Byte ranges of inline code and code blocks in Markdown (an unclosed fence runs to the end).
pub fn code_ranges(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = None;
    for (ev, r) in Parser::new_ext(text, Options::empty()).into_offset_iter() {
        match ev {
            Event::Start(Tag::CodeBlock(_)) => start = Some(r.start),
            Event::End(TagEnd::CodeBlock) => {
                if let Some(s) = start.take() {
                    out.push(s..r.end);
                }
            }
            Event::Code(_) => out.push(r),
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push(s..text.len());
    }
    out
}

const MARK_OPEN: char = '\u{f8f0}';
const MARK_CLOSE: char = '\u{f8f1}';

/// The text with each reference replaced by a mark the HTML keeps (dropped ones by nothing), and the
/// pages in order. The older form is read with `markers` (the chat's agent's, `crate::agents::page_markers`).
pub fn rewrite(text: &str, markers: &[String]) -> (String, Vec<VisRef>) {
    if !wire::shows::may_hold(text, markers) {
        return (text.to_owned(), vec![]);
    }
    let found = wire::shows::find_refs(text, &code_ranges(text), markers);
    let mut out = String::with_capacity(text.len());
    let mut refs = Vec::new();
    let mut at = 0;
    for (r, f) in found {
        out.push_str(&text[at..r.start]);
        if let Found::Show(v) = f {
            out.push(MARK_OPEN);
            out.push_str(&refs.len().to_string());
            out.push(MARK_CLOSE);
            refs.push(v);
        }
        at = r.end;
    }
    out.push_str(&text[at..]);
    (out, refs)
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// One chip's HTML.
pub fn chip(v: &VisRef, state: Option<&VisAnswer>, who: &str) -> String {
    let (st, tail) = match state.map(|a| a.state.as_str()) {
        Some("ok") => ("ok", r#"<span class="vis-sep">·</span><span class="vis-open">Open beside</span>"#.to_owned()),
        Some("missing") => ("missing", r#"<span class="vis-sep">·</span><span class="vis-why">file not found</span>"#.to_owned()),
        Some(_) => {
            let why = state.map(|a| a.why.as_str()).filter(|w| !w.is_empty()).unwrap_or("outside this chat's folder");
            ("blocked", format!(r#"<span class="vis-sep">·</span><span class="vis-why">{}</span>"#, esc(why)))
        }
        None => ("checking", String::new()),
    };
    format!(
        r#"<span class="vis-chip" data-state="{st}" data-path="{}" data-wide="{}" data-title="{}" title="{}"{}><svg class="vis-ico" viewBox="0 0 16 16" width="13" height="13" aria-hidden="true"><rect x="1.5" y="2.5" width="13" height="11" rx="2" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="M1.5 5.5h13" stroke="currentColor" stroke-width="1.3"/></svg><span class="vis-who">{} showed:</span><span class="vis-name">{}</span>{tail}</span>"#,
        esc(&v.path),
        if v.wide { "1" } else { "0" },
        esc(v.title.as_deref().unwrap_or("")),
        esc(&format!("{who} showed {} · {}{}", v.name(), v.path, state.filter(|a| a.state != "ok").map(|a| format!(" · {}", if a.why.is_empty() { a.state.as_str() } else { a.why.as_str() })).unwrap_or_default())),
        if st == "ok" { r#" role="button" tabindex="0""# } else { "" },
        esc(who),
        esc(&v.name()),
    )
}

/// The rendered HTML with each mark replaced by its chip.
pub fn chips(html: &str, refs: &[VisRef], session: &str, fp: &str, states: &HashMap<(String, String), VisAnswer>, who: &str) -> String {
    if refs.is_empty() {
        return html.to_owned();
    }
    let mut out = String::with_capacity(html.len() + refs.len() * 400);
    let mut rest = html;
    while let Some(a) = rest.find(MARK_OPEN) {
        out.push_str(&rest[..a]);
        let after = &rest[a + MARK_OPEN.len_utf8()..];
        let Some(b) = after.find(MARK_CLOSE) else {
            rest = after;
            continue;
        };
        if let Some(v) = after[..b].parse::<usize>().ok().and_then(|i| refs.get(i)) {
            out.push_str(&chip(v, states.get(&key_of(session, &v.path, fp)), who));
        }
        rest = &after[b + MARK_CLOSE.len_utf8()..];
    }
    out.push_str(rest);
    out
}

/// Ask the host about each page once (this page keeps the answer).
pub fn ensure(call: &crate::components::widgets::GitCall, session: &str, fp: &str, refs: &[VisRef]) {
    for v in refs {
        let key = key_of(session, &v.path, fp);
        let path = v.path.clone();
        if !ASKED.with(|a| a.borrow_mut().insert(key.clone())) {
            continue;
        }
        let call = call.clone();
        spawn(async move {
            let req = wire::GitRequest::Visualization { session: key.0.clone(), path };
            let a = crate::components::widgets::ask::<VisAnswer>(&call, req).await.unwrap_or(VisAnswer { state: "blocked".into(), why: "the host could not check it".into() });
            STATES.write().insert(key, a);
        });
    }
}

/// Ask now and wait (the turn's end opens what the host will show).
pub async fn answer(call: &crate::components::widgets::GitCall, session: &str, fp: &str, v: &VisRef) -> VisAnswer {
    let key = key_of(session, &v.path, fp);
    let req = wire::GitRequest::Visualization { session: key.0.clone(), path: v.path.clone() };
    let a = crate::components::widgets::ask::<VisAnswer>(call, req).await.unwrap_or(VisAnswer { state: "blocked".into(), why: "the host could not check it".into() });
    ASKED.with(|x| x.borrow_mut().insert(key.clone()));
    STATES.write().insert(key, a.clone());
    a
}

const OPENED_KEY: &str = "agent-chat.vis-opened";

/// Whether a (session, message, page) was opened by itself before, in this browser; noted if not.
pub fn first_time(key: &str) -> bool {
    let Some(st) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) else { return true };
    let mut list: Vec<String> = st.get_item(OPENED_KEY).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    if list.iter().any(|k| k == key) {
        return false;
    }
    list.push(key.to_owned());
    if list.len() > 500 {
        let cut = list.len() - 500;
        list.drain(..cut);
    }
    let _ = st.set_item(OPENED_KEY, &serde_json::to_string(&list).unwrap_or_default());
    true
}

/// The pages Codex asked to show in a turn that just ended live open by themselves, once, in the browser
/// pane beside this chat's pane (pane lock respected by the Browser pane's own rule); never from history
/// or a replay, and never twice for one message (kept in this browser). A page the host won't show only
/// keeps its chip.
#[component]
pub fn VisAutoOpen(log: crate::model::SessionLog, pane: String) -> Element {
    let ctx = use_context::<crate::components::PaneCtx>();
    let call = use_context::<crate::components::widgets::GitCall>();
    let on_intent = ctx.on_intent;
    use_effect(move || {
        let pending = log.shows.read().clone();
        if pending.is_empty() {
            return;
        }
        let mut s = log.shows;
        s.set(Vec::new());
        let sid = log.entry.peek().session_id.0.to_string();
        let fp = fingerprint();
        for (v, key) in pending {
            if !first_time(&key) {
                continue;
            }
            let (call, sid, pane, fp) = (call.clone(), sid.clone(), pane.clone(), fp.clone());
            spawn(async move {
                if answer(&call, &sid, &fp, &v).await.state == "ok" {
                    on_intent.call(crate::model::ChatIntent::OpenInBrowser { url: wire::shows::vis_url(&sid, &v), folder: None, from: Some(pane) });
                }
            });
        }
    });
    rsx! {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_become_marks_outside_code_only() {
        let r = "\u{e200}visualize\u{e202}{\"path\":\"/h/a-chart.html\"}\u{e201}";
        let t = format!("Here {r} now.\n\n```\n{r}\n```\nand `{r}` \u{e200}cite\u{e202}x\u{e201}end");
        let (out, refs) = rewrite(&t, &[]);
        assert_eq!(refs.len(), 1);
        assert!(out.starts_with("Here \u{f8f0}0\u{f8f1} now."));
        assert!(out.contains(&format!("```\n{r}\n```")) && out.ends_with("end"));
        let html = crate::markdown::to_html(&out);
        let with = chips(&html, &refs, "s", "", &HashMap::new(), "Codex");
        assert!(with.contains("class=\"vis-chip\"") && with.contains("a chart") && !with.contains('\u{f8f0}'));
    }
}
