//! A file the agent named, as a link: a page or PDF opens in the Browser pane (served from the session's
//! folder by the host); anything else opens in Code, at the line if one was given.
//! Alt-click always means the editor. A path that is not a file inside the folder stays plain text.

use dioxus::{prelude::*, web::WebEventExt};
use wasm_bindgen::JsCast;

use crate::{links::FileLinks, model::ChatIntent};

/// The markdown renderer's resolver for one session: a path → (href, rel, abs) when it is a file.
pub fn md_linker(session: String) -> impl Fn(&str) -> Option<crate::markdown::FileTarget> {
    let links = try_consume_context::<FileLinks>();
    move |path: &str| {
        let links = links.as_ref()?;
        let (rel, abs) = links.lookup(&session, path)?;
        Some((crate::links::file_url(&session, &rel), rel, abs))
    }
}

/// The pane an element is drawn in (its `data-pane`): the pane a link was clicked in, whose browser pane
/// beside it the link opens in.
pub fn pane_at(el: &web_sys::Element) -> Option<String> {
    el.closest("[data-pane]").ok().flatten().and_then(|p| p.get_attribute("data-pane"))
}

/// A click inside rendered markdown: a file link opens the file; a web link opens in the browser pane
/// beside the chat's pane. Ctrl-click (or ⌘, or Shift) is the browser's own: a browser tab.
pub fn md_click(e: &MouseEvent, session: &str, on_intent: &EventHandler<ChatIntent>) {
    let ev = e.as_web_event();
    if ev.ctrl_key() || ev.meta_key() || ev.shift_key() {
        return;
    }
    let el = ev.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok());
    // A code block's Copy (the `code-copy` flag): its whole text, by Safe-Share's copy rule; "Copied" a moment.
    if let Some(btn) = el.as_ref().and_then(|el| el.closest(&format!("button.{}", crate::markdown::COPY_BUTTON)).ok().flatten()) {
        e.prevent_default();
        copy_code(btn);
        return;
    }
    // A page Codex showed: Open beside, in the browser pane beside this chat.
    if let Some(c) = el.as_ref().and_then(|el| el.closest(".vis-chip[data-state='ok']").ok().flatten()) {
        e.prevent_default();
        let v = wire::shows::VisRef {
            path: c.get_attribute("data-path").unwrap_or_default(),
            wide: c.get_attribute("data-wide").as_deref() == Some("1"),
            title: c.get_attribute("data-title").filter(|t| !t.is_empty()),
        };
        on_intent.call(ChatIntent::OpenInBrowser { url: wire::shows::vis_url(session, &v), folder: None, from: pane_at(&c) });
        return;
    }
    if let Some(a) = el.as_ref().and_then(|el| el.closest("a[href], a[data-ss-href]").ok().flatten()).filter(|a| !a.class_list().contains("file-link")) {
        let href = crate::safeshare::real_href(&a);
        if href.starts_with("http://") || href.starts_with("https://") {
            e.prevent_default();
            on_intent.call(ChatIntent::OpenInBrowser { url: href, folder: None, from: pane_at(&a) });
        }
        return;
    }
    let Some(a) = el.and_then(|el| el.closest("a.file-link").ok().flatten()) else {
        return;
    };
    e.prevent_default();
    on_intent.call(ChatIntent::OpenFile {
        session_id: session.to_owned(),
        rel: a.get_attribute("data-rel").unwrap_or_default(),
        abs: a.get_attribute("data-abs").unwrap_or_default(),
        line: a.get_attribute("data-line").and_then(|l| l.parse().ok()),
        editor: ev.alt_key(),
    });
}

/// A code block's Copy button pressed: its `data-code` on the clipboard (through [`crate::safeshare::copy_text`], as
/// every Copy in the Editor), and the button says "Copied" for a moment. The button is the rendered Markdown's own
/// (the row's inner HTML), so its state is set on it directly; a row drawn again in that moment simply shows Copy.
fn copy_code(btn: web_sys::Element) {
    let text = btn.get_attribute("data-code").unwrap_or_default();
    if let Some(w) = web_sys::window() {
        let _ = w.navigator().clipboard().write_text(&crate::safeshare::copy_text(text));
    }
    let _ = btn.set_attribute("data-copied", "yes");
    btn.set_text_content(Some("Copied"));
    // The copy icon (`copy-icon-always-shown`) comes back as the icon; the word button as the word.
    let icon = btn.class_list().contains(crate::markdown::COPY_ICON_CLASS);
    spawn(async move {
        crate::clock::sleep_ms(1400).await;
        let _ = btn.remove_attribute("data-copied");
        if icon {
            btn.set_inner_html(crate::markdown::COPY_ICON);
        } else {
            btn.set_text_content(Some("Copy"));
        }
    });
}

#[component]
pub fn FileLink(
    session_id: String,
    /// The path as the agent gave it: relative to the folder, or absolute.
    path: String,
    #[props(default)] line: Option<u32>,
    /// What to show; the path relative to the folder if empty.
    #[props(default)] label: String,
    #[props(default)] class: String,
    on_intent: EventHandler<ChatIntent>,
) -> Element {
    let links = try_use_context::<FileLinks>();
    let hit = links.as_ref().and_then(|l| l.lookup(&session_id, &path));
    let Some((rel, abs)) = hit else {
        let shown = if label.is_empty() { crate::safeshare::path(&path, true) } else { label.clone() };
        return rsx! { span { class: "{class}", "{shown}" } };
    };
    // Safe-Share: the path reads by the one rule for paths in a window that is on.
    let rel_shown = crate::safeshare::rel(abs.strip_suffix(rel.as_str()).unwrap_or(""), &rel, true);
    let shown = if label.is_empty() { rel_shown.clone() } else { label.clone() };
    let href = crate::link::auth_asset_url(&crate::links::file_url(&session_id, &rel));
    let title = format!("{rel_shown}{} · click opens{}, Alt-click opens in your editor",
        line.map(|l| format!(":{l}")).unwrap_or_default(),
        if crate::links::browser_shows(&rel) { " in the browser pane" } else if super::picture_overlay::is_picture(&rel) || super::video::is_media(&rel) { " it over the chat" } else { " in Code" });
    rsx! {
        a { class: "file-link {class}", href: "{href}", title: "{title}", "data-rel": "{rel}",
            onclick: move |e| {
                e.stop_propagation();
                // Ctrl-click: the browser's own, a browser tab.
                if e.modifiers().ctrl() || e.modifiers().meta() {
                    return;
                }
                e.prevent_default();
                on_intent.call(ChatIntent::OpenFile {
                    session_id: session_id.clone(), rel: rel.clone(), abs: abs.clone(), line, editor: e.modifiers().alt(),
                });
            },
            "{shown}"
        }
    }
}
