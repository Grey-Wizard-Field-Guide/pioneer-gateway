//! Images open over the chat: a click on a picture in a chat (a tool's or a
//! generated picture, an image sent with a message or waiting in the tray, a file link to a picture) opens
//! a viewer laid over that chat's own pane, covering its thread and message box only. No pane opens,
//! splits or resizes. The viewer is Code's picture view (`widgets::ImageView`): the wheel zooms
//! toward the pointer, a drag pans, a double-click fits; ← → step through the chat's pictures in the
//! chat's order. Esc, Close, or a click outside the picture closes it, the chat as it was. Open in Code
//! does what a click did before: the picture in Code beside the chat.
//!
//! Framed over the chat so the overlay context remains visually clear: the chat stays
//! in view behind the viewer, dimmed, as a frame around it; the picture or video sits in a rounded panel
//! with a margin inside the pane; the panel's bar says where you are ("Viewing a picture from <the chat> ·
//! Esc back to the chat") with Back to chat. A click on the dimmed chat closes it too.

use std::collections::HashMap;

use dioxus::prelude::*;

use crate::model::{Att, ChatIntent, Row, SessionLog};

/// A picture shown over a chat: the chat it was opened in, its address, its name, and what Code opens
/// for it (folder, path), when Code can show it.
#[derive(Clone, Debug, PartialEq)]
pub struct Pic {
    pub session: String,
    pub url: String,
    pub name: String,
    pub code: Option<(String, String)>,
    /// A video: played in the same place, by the video overlay.
    pub video: bool,
}

/// The picture each pane shows over its chat, by pane. Page-wide, so the page's intents (a file link, a
/// tool's picture) and the thread's own clicks (a sent image, the tray) reach the same viewer.
#[derive(Clone, Copy)]
pub struct PictureCtx(pub Signal<HashMap<String, Pic>>);

/// Is `rel` a picture the viewer shows (PNG, JPEG, GIF, WebP, SVG)?
pub fn is_picture(rel: &str) -> bool {
    matches!(super::widgets::view_of(rel), super::widgets::View::Image | super::widgets::View::Svg)
}

/// What Code opens for a picture the host keeps (`/images/<file>`): the chat's picture by its file.
fn kept_in_code(folder: &str, url: &str) -> Option<(String, String)> {
    let clean = url.split(['?', '#']).next().unwrap_or(url);
    let f = clean.strip_prefix(wire::IMAGES_PATH)?.strip_prefix('/')?;
    (!folder.is_empty()).then(|| (folder.to_owned(), format!("{}{f}", wire::shows::CHAT_PICTURE)))
}

/// Extract `(pane, session, folder)` from any DOM element inside a chat pane.
pub fn pane_target_from(el: Option<&web_sys::Element>) -> Option<(String, String, String)> {
    let pane_el = el.and_then(|e| e.closest("[data-pane]").ok().flatten())?;
    let pane = pane_el.get_attribute("data-pane")?;
    let session = pane_el
        .query_selector(".pane-header")
        .ok()
        .flatten()
        .and_then(|h| h.get_attribute("data-session"))
        .unwrap_or_default();
    if session.is_empty() {
        return None;
    }
    let folder = pane_el.get_attribute("data-folder").unwrap_or_default();
    Some((pane, session, folder))
}

/// Show a picture overlay in a known `(pane, session, folder)` without retaining a DOM element.
pub fn show_in_pane(ctx: Option<PictureCtx>, pane: String, session: String, folder: String, url: String, name: String) -> bool {
    let Some(PictureCtx(mut shown)) = ctx else { return false };
    let code = kept_in_code(&folder, &url);
    shown.write().insert(pane, Pic { session, url, name, code, video: false });
    true
}

/// A sent or tray image over the chat its element is drawn in (the pane from its `data-pane`).
pub fn show_from(ctx: Option<PictureCtx>, el: Option<web_sys::Element>, url: String, name: String) -> bool {
    let Some((pane, session, folder)) = pane_target_from(el.as_ref()) else { return false };
    show_in_pane(ctx, pane, session, folder, url, name)
}

/// The chat's pictures in the thread's order: each message's images, each tool's pictures, once each.
pub fn chat_pictures(log: &SessionLog, folder: &str, session: &str) -> Vec<Pic> {
    let mut out: Vec<Pic> = Vec::new();
    let mut put = |p: Pic| {
        if !out.iter().any(|x| x.url == p.url) {
            out.push(p);
        }
    };
    for r in log.rows.read().iter() {
        match &*r.read() {
            Row::User { atts, .. } => {
                for (i, a) in atts.iter().enumerate() {
                    if let Att::Image { src, token } = a {
                        let name = if token.is_empty() { format!("image {}", i + 1) } else { token.clone() };
                        put(Pic { session: session.to_owned(), url: src.clone(), name, code: kept_in_code(folder, src), video: false });
                    }
                }
            }
            Row::Tool(t) => {
                for i in &t.images {
                    let url = format!("{}/{}", wire::IMAGES_PATH, i.file);
                    let named = i.name.clone().or_else(|| i.path.clone()).unwrap_or_else(|| "picture".into());
                    let name = named.rsplit('/').next().unwrap_or(&named).to_owned();
                    put(Pic { session: session.to_owned(), url: url.clone(), name, code: kept_in_code(folder, &url), video: false });
                }
            }
            _ => {}
        }
    }
    out
}

/// The viewer over one chat pane: the picture `pic`, stepping through the chat's pictures.
#[component]
pub fn PictureOverlay(pane: String, pic: Pic, log: SessionLog, folder: String) -> Element {
    let PictureCtx(mut shown) = use_context::<PictureCtx>();
    let on_intent = use_context::<super::PaneCtx>().on_intent;
    let all = chat_pictures(&log, &folder, &pic.session);
    // A picture not among them (a file link's) is shown on its own.
    let list: Vec<Pic> = if all.iter().any(|p| p.url == pic.url) { all } else { vec![pic.clone()] };
    // The name the chat gives it, when it is one of the chat's.
    let named = list.iter().find(|p| p.url == pic.url).cloned().unwrap_or_else(|| pic.clone());
    let steps: Vec<String> = list.iter().map(|p| p.url.clone()).collect();
    let (p_close, p_step, p_code) = (pane.clone(), pane.clone(), pane.clone());
    let on_close = EventHandler::new(move |_: ()| {
        shown.write().remove(&p_close);
    });
    let on_step = {
        let list = list.clone();
        EventHandler::new(move |url: String| {
            if let Some(p) = list.iter().find(|p| p.url == url) {
                shown.write().insert(p_step.clone(), p.clone());
            }
        })
    };
    let code = named.code.clone().map(|(folder, path)| {
        EventHandler::new(move |_: ()| {
            shown.write().remove(&p_code);
            on_intent.call(ChatIntent::PictureInCode { folder: folder.clone(), path: path.clone(), from_pane: Some(p_code.clone()) });
        })
    });
    let chat = log.entry.read().shown_name();
    rsx! {
        ViewerFrame { class: "pic-overlay", dialog: "picture", url: pic.url.clone(), on_close,
            for k in std::iter::once(pic.url.clone()) {
                super::widgets::ImageView { key: "{k}", pane: pane.clone(), path: k.clone(), url: k.clone(), rel: named.name.clone(), roots: vec![],
                    on_step,
                    steps: Some(steps.clone()),
                    on_close,
                    on_code: code,
                    code_off: Some("Code shows pictures from a folder or kept by the host; this one is neither yet".to_owned()),
                    chat: chat.clone(),
                }
            }
        }
    }
}

/// The frame a viewer sits in over a chat pane, the picture's and the video's alike: the chat
/// dimmed behind it and seen around the panel (a click there closes it); the panel with a margin inside the
/// pane, rounded and bordered.
#[component]
pub fn ViewerFrame(class: String, dialog: String, url: String, on_close: EventHandler<()>, children: Element) -> Element {
    rsx! {
        div { class: "{class} absolute inset-0 z-20",
            "data-dialog": "{dialog}",
            "data-url": "{url}",
            // A click here is the viewer's, never the thread's under it.
            onclick: move |e| e.stop_propagation(),
            oncontextmenu: move |e| e.stop_propagation(),
            div { class: "viewer-backdrop absolute inset-0 bg-bg/60", onclick: move |_| on_close.call(()) }
            div { class: "viewer-panel absolute inset-3 @[560px]:inset-x-12 @[560px]:inset-y-10 flex flex-col overflow-hidden rounded-[12px] border border-line2 bg-bg shadow-[0_16px_56px_rgba(0,0,0,0.65)]",
                {children}
            }
        }
    }
}

/// The panel's bar: where you are ("Viewing a picture from <the chat> · Esc back to the chat"),
/// the shown item's details under it (`children`), Back to chat, Open in Code and Close.
#[component]
pub fn ViewerBar(
    kind: String,
    glyph: &'static str,
    chat: String,
    on_close: EventHandler<()>,
    on_code: Option<EventHandler<()>>,
    code_class: String,
    code_title: String,
    #[props(default)] on_copy: Option<EventHandler<()>>,
    #[props(default)] copy_status: Option<super::image_copy::CopyStatus>,
    #[props(default)] bar_class: String,
    children: Element,
) -> Element {
    let code_cls = if on_code.is_some() { "text-fg cursor-pointer hover:border-blue" } else { "text-faint cursor-not-allowed" };
    rsx! {
        div { class: "{bar_class} pic-bar shrink-0 flex flex-col border-b border-raised bg-panel text-[11.5px] text-faint whitespace-nowrap",
            // Where you are, the whole width of the panel.
            div { class: "h-9 flex items-center gap-2.5 pl-3.5 pr-2",
                span { class: "text-muted flex shrink-0", super::Glyph { name: glyph } }
                span { class: "viewer-where min-w-0 flex-1 truncate text-[12.5px] text-fg-dim", title: "{chat}",
                    "Viewing a {kind} from "
                    // A long name gives way before the way back does.
                    span { class: "inline-block max-w-[45%] truncate align-bottom text-fg-strong font-medium", "{chat}" }
                    " · Esc back to the chat"
                }
                super::chat_actions::CloseX { on_close: move |_| on_close.call(()), push: "".to_owned(), show_key: false }
            }
            // What is shown (its name, place and size), Copy, Open in Code, and the way back.
            div { class: "h-10 flex items-center gap-2 pl-3.5 pr-2",
                div { class: "viewer-details min-w-0 flex-1 flex items-center gap-2.5 overflow-hidden", {children} }
                if let Some(copy_cb) = on_copy {
                    {
                        let st = copy_status.unwrap_or_default();
                        let label = st.label();
                        let is_copied = st.is_copied();
                        let failed = st.failed_reason().map(str::to_owned);
                        let copy_cls = if is_copied {
                            "border-green/60 bg-green/15 text-green"
                        } else if failed.is_some() {
                            "border-red/60 bg-red/10 text-red"
                        } else {
                            "border-line2 bg-card text-fg hover:border-blue"
                        };
                        let copy_title = failed.unwrap_or_else(|| "Copy image to clipboard (Ctrl+C)".to_owned());
                        rsx! {
                            button {
                                r#type: "button",
                                class: "pic-copy shrink-0 h-7 px-2.5 inline-flex items-center gap-1.5 rounded-[7px] border text-[12px] cursor-pointer {copy_cls}",
                                "data-copied": if is_copied { "yes" } else { "no" },
                                title: "{copy_title}",
                                onclick: move |e: MouseEvent| { e.stop_propagation(); copy_cb.call(()); },
                                span { class: "flex", super::CopyIcon {} }
                                span { "{label}" }
                            }
                        }
                    }
                }
                button { class: "{code_class} shrink-0 h-7 px-2.5 inline-flex items-center gap-1.5 rounded-[7px] border border-line2 bg-card text-[12px] {code_cls}",
                    disabled: on_code.is_none(),
                    title: "{code_title}",
                    onclick: move |e: MouseEvent| { e.stop_propagation(); if let Some(h) = on_code { h.call(()) } },
                    "Open in Code"
                }
                button { class: "viewer-back shrink-0 h-7 px-2.5 inline-flex items-center gap-1.5 rounded-[7px] border border-blue/60 bg-blue/10 text-fg text-[12px] cursor-pointer hover:bg-blue/20",
                    title: "Back to the chat (Esc)",
                    onclick: move |e: MouseEvent| { e.stop_propagation(); on_close.call(()) },
                    span { class: "flex", super::Glyph { name: "back" } }
                    "Back to chat"
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_open_over_the_chat_and_kept_ones_have_their_code_path() {
        for p in ["a.png", "b/c.JPG", "d.jpeg", "e.gif", "f.webp", "g.svg"] {
            assert!(is_picture(p), "{p}");
        }
        for p in ["greet.py", "README.md", "page.html", "doc.pdf"] {
            assert!(!is_picture(p), "{p}");
        }
        assert_eq!(kept_in_code("/f", "/images/s1/ab.png"), Some(("/f".into(), format!("{}s1/ab.png", wire::shows::CHAT_PICTURE))));
        assert_eq!(kept_in_code("/f", "data:image/png;base64,AA"), None);
        assert_eq!(kept_in_code("", "/images/s1/ab.png"), None);
    }
}
