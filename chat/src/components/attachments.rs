//! Images and files in the composer and the thread.
//!
//! - **The tray** sits directly above the composer's text: each pasted, dropped or picked image as a
//!   thumbnail with its token's name and a ×, then each file as a chip (name and size; marked when
//!   it is outside the session's folder). A click on a thumbnail opens it full size.
//! - **The bubble** of a sent message shows its images the same way (from the host's state), and its
//!   files as chips.
//! - **A click on an image** opens it over its chat's pane (`picture_overlay`).

use dioxus::prelude::*;

use crate::{
    attach::{DraftFile, DraftImage, FileWay, human_size, takes_blobs, takes_text},
    model::Att,
};
use agent_client_protocol_schema::v1::PromptCapabilities;
use wire::AgentKind;

/// A thumbnail's click: the picture over its chat's pane, the pane it is drawn in.
fn open_over(ctx: Option<super::picture_overlay::PictureCtx>, e: &MouseEvent, src: String, label: String) {
    use dioxus::web::WebEventExt;
    use wasm_bindgen::JsCast;
    let el = e.as_web_event().target().and_then(|t| t.dyn_into::<web_sys::Element>().ok());
    super::picture_overlay::show_from(ctx, el, src, label);
}

/// The tray above the composer's text: thumbnails, then file chips. `held`: the agent can't take
/// images (each thumbnail says so).
#[component]
pub fn Tray(
    images: Vec<DraftImage>,
    files: Vec<DraftFile>,
    #[props(default)] no_images: Option<String>,
    on_remove_image: EventHandler<u32>,
    on_remove_file: EventHandler<usize>,
    /// The agent (its kind and name) and what it takes, for Attach.
    #[props(default)] agent: Option<(AgentKind, String)>,
    #[props(default)] caps: Option<PromptCapabilities>,
    /// The chat's folder's name, shown before the Copy path.
    #[props(default)] folder_name: String,
    on_way: EventHandler<(usize, FileWay)>,
    on_copy: EventHandler<(usize, String)>,
) -> Element {
    // The chip whose Copy path is being edited, and that path.
    let mut copying = use_signal(|| None::<(usize, String)>);
    let over = try_use_context::<super::picture_overlay::PictureCtx>();
    if images.is_empty() && files.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "attach-tray flex flex-wrap items-end gap-2 mb-2",
            for img in images.iter() {
                {
                    let n = img.n;
                    let src = img.src();
                    let label = format!("image{n}");
                    // Its pixels as kept, and as it came when a paste was rescaled.
                    let px = match (img.w, img.from) {
                        (0, _) => String::new(),
                        (w, Some((fw, fh))) => format!(" · {w} × {} (pasted at {fw} × {fh}, rescaled)", img.h),
                        (w, None) => format!(" · {w} × {}", img.h),
                    };
                    let title = if img.name.is_empty() { format!("{label}{px} · click to look at it over the chat") } else { format!("{label} · {}{px} · click to look at it over the chat", img.name) };
                    let refused = no_images.is_some();
                    rsx! {
                        div { key: "img{n}", class: "tray-thumb group relative size-[60px] shrink-0", "data-token": "{label}", "data-refused": if refused { "yes" } else { "no" },
                            button { class: if refused { "thumb-open block size-full rounded-lg overflow-hidden border-2 border-red/80 cursor-zoom-in opacity-60" } else { "thumb-open block size-full rounded-lg overflow-hidden border border-line2 cursor-zoom-in hover:border-blue" },
                                title: "{title}",
                                onclick: {
                                    let (src, label) = (src.clone(), label.clone());
                                    move |e: MouseEvent| open_over(over, &e, src.clone(), label.clone())
                                },
                                img { class: "size-full object-cover", src: "{crate::link::auth_asset_url(&src)}", alt: "{label}" }
                            }
                            span { class: "thumb-label pointer-events-none absolute left-1 bottom-1 px-1 rounded bg-bg/80 text-fg text-[10px] font-mono leading-[15px]", "{label}" }
                            if refused {
                                span { class: "thumb-refused pointer-events-none absolute inset-x-0 top-1 text-center text-red text-[9.5px] font-semibold leading-tight", "no images" }
                            }
                            button { class: "thumb-x absolute -top-1.5 -right-1.5 size-[18px] grid place-items-center rounded-full bg-bg border border-line2 text-muted text-[12px] leading-none cursor-pointer hover:text-red hover:border-red",
                                title: "Remove {label} (and its token)",
                                "aria-label": "Remove {label}",
                                onclick: move |e| { e.stop_propagation(); on_remove_image.call(n) },
                                "×"
                            }
                        }
                    }
                }
            }
            for (i, f) in files.iter().enumerate() {
                {
                    let outside = f.outside();
                    let size = human_size(f.size);
                    let where_ = f.abs.clone().unwrap_or_else(|| "given by the browser without a path; kept with this chat".into());
                    let way = f.way;
                    let pathless = f.pathless();
                    let can_attach = if f.text.is_some() { takes_text(caps.as_ref()) } else { takes_blobs(agent.as_ref().and_then(|a| crate::agents::media(a.0)), caps.as_ref()) };
                    let who = agent.as_ref().map(|a| a.1.clone()).unwrap_or_else(|| "This agent".into());
                    let attach_why = if can_attach {
                        "Send its contents with the message".to_owned()
                    } else if f.text.is_some() {
                        format!("{who} doesn't take a file's contents: Copy it into the folder instead")
                    } else {
                        format!("{who} drops a file's bytes: Copy it into the folder instead")
                    };
                    let tag = match (way, outside, pathless) {
                        (FileWay::Attach, _, _) => Some(("attached", "text-blue")),
                        (FileWay::ReadThere, _, _) => Some(("read where it is · outside the folder", "text-yellow")),
                        (_, true, _) => Some(("outside the folder", "text-yellow")),
                        (FileWay::Choose, _, true) => Some(("from the browser", "text-faint")),
                        _ => None,
                    };
                    let editing = copying().filter(|(j, _)| *j == i).map(|(_, p)| p);
                    let default_to = f.copy_to.clone().unwrap_or_else(|| f.name.clone());
                    let fname = folder_name.clone();
                    rsx! {
                        span { key: "f{i}-{f.name}", class: "file-chip inline-flex flex-wrap items-center gap-1.5 min-h-7 pl-2 pr-1 py-0.5 rounded-lg border border-line2 bg-card text-fg text-[12px] max-w-full",
                            "data-outside": if outside { "yes" } else { "no" },
                            "data-way": "{way:?}",
                            title: "{where_}",
                            span { class: "text-muted flex", super::Glyph { name: "file" } }
                            span { class: "file-name truncate max-w-[260px] font-mono", "{crate::safeshare::name(&f.name, &f.name, true)}" }
                            span { class: "file-size text-faint whitespace-nowrap", "{size}" }
                            if let Some((t, c)) = tag {
                                span { class: "file-outside {c} text-[11px] whitespace-nowrap", "{t}" }
                            }
                            if way == FileWay::Choose && editing.is_none() {
                                if pathless {
                                    button { class: if can_attach { "file-attach h-6 px-2 rounded-md bg-blue text-bg font-semibold text-[11.5px] cursor-pointer" } else { "file-attach h-6 px-2 rounded-md bg-line text-faint text-[11.5px] cursor-not-allowed" },
                                        disabled: !can_attach,
                                        title: "{attach_why}",
                                        onclick: move |_| on_way.call((i, FileWay::Attach)),
                                        "Attach"
                                    }
                                } else {
                                    button { class: "file-read-there h-6 px-2 rounded-md bg-blue text-bg font-semibold text-[11.5px] cursor-pointer",
                                        title: "Send a link to where it is; the agent reads it there",
                                        onclick: move |_| on_way.call((i, FileWay::ReadThere)),
                                        "Let the agent read it there"
                                    }
                                }
                                button { class: "file-copy h-6 px-2 rounded-md border border-line2 text-fg text-[11.5px] cursor-pointer hover:border-blue",
                                    title: "Copy it into this chat's folder, then point at it there (nothing is overwritten)",
                                    onclick: { let d = default_to.clone(); move |_| copying.set(Some((i, d.clone()))) },
                                    "Copy into this folder"
                                }
                                if !can_attach && pathless {
                                    span { class: "file-why text-red text-[11px]", "{attach_why}" }
                                }
                            }
                            if let Some(to) = editing {
                                span { class: "copy-form inline-flex items-center gap-1",
                                    span { class: "text-faint font-mono", "{fname}/" }
                                    input { class: "copy-path h-6 w-[220px] px-1.5 rounded-[5px] border border-line2 bg-bg text-fg font-mono text-[11.5px] outline-none focus:border-blue",
                                        value: "{to}",
                                        title: "Where in the folder (a folder ending in / keeps the name)",
                                        onmounted: move |e| async move { let _ = e.set_focus(true).await; },
                                        oninput: move |e| copying.set(Some((i, e.value()))),
                                        onkeydown: move |e: KeyboardEvent| {
                                            e.stop_propagation();
                                            match e.key() {
                                                Key::Enter => {
                                                    e.prevent_default();
                                                    let cur = copying.peek().clone(); if let Some((_, p)) = cur { copying.set(None); on_copy.call((i, p)); }
                                                }
                                                Key::Escape => { e.prevent_default(); e.stop_propagation(); copying.set(None); }
                                                _ => {}
                                            }
                                        },
                                    }
                                    button { class: "copy-go h-6 px-2 rounded-md bg-blue text-bg font-semibold text-[11.5px] cursor-pointer",
                                        onclick: move |_| { let cur = copying.peek().clone(); if let Some((_, p)) = cur { copying.set(None); on_copy.call((i, p)); } },
                                        "Copy" span { class: "kbd kbd-on-blue ml-1", "Enter" }
                                    }
                                    button { class: "copy-cancel h-6 px-1.5 text-muted text-[11.5px] cursor-pointer hover:text-fg", title: "Cancel (Esc)", onclick: move |_| copying.set(None), "Cancel" }
                                }
                            }
                            if let Some(n) = f.copy_note.clone() {
                                span { class: "copy-note text-yellow text-[11px]", "{n}" }
                            }
                            button { class: "file-x size-5 grid place-items-center rounded text-muted text-[13px] leading-none cursor-pointer hover:text-red",
                                title: "Remove {f.name}",
                                onclick: move |_| on_remove_file.call(i),
                                "×"
                            }
                        }
                    }
                }
            }
        }
        if let Some(why) = no_images {
            div { class: "attach-held mb-2 text-red text-[11.5px]", "{why}" }
        }
    }
}

/// A sent message's images and files, in its bubble.
#[component]
pub fn SentAtts(atts: Vec<Att>) -> Element {
    let over = try_use_context::<super::picture_overlay::PictureCtx>();
    let img_menu = try_use_context::<super::image_copy::ImageMenuCtx>();
    let mut copied_idx = use_signal(|| None::<usize>);
    let copy_status = use_signal(super::image_copy::CopyStatus::default);
    rsx! {
        div { class: "sent-atts flex flex-wrap gap-2 mt-2 whitespace-normal",
            for (i, a) in atts.into_iter().enumerate() {
                match a {
                    Att::Image { src, token } => {
                        let label = if token.is_empty() { format!("image {}", i + 1) } else { token };
                        let st = copy_status();
                        let is_this_copied = copied_idx() == Some(i) && st.is_copied();
                        let is_this_failed = copied_idx() == Some(i) && st.failed_reason().is_some();
                        let copy_btn_cls = if is_this_copied {
                            "opacity-100 border-green/70 bg-bg/95 text-green"
                        } else if is_this_failed {
                            "opacity-100 border-red/70 bg-bg/95 text-red"
                        } else {
                            "opacity-0 group-hover:opacity-100 focus-visible:opacity-100 border-line2 bg-bg/90 text-fg hover:border-blue"
                        };
                        let copy_title = if is_this_copied {
                            "Copied".to_owned()
                        } else if is_this_failed {
                            st.failed_reason().unwrap_or("Copy failed").to_owned()
                        } else {
                            format!("Copy {label} to clipboard")
                        };
                        let (src_open, label_open) = (src.clone(), label.clone());
                        let (src_ctx, label_ctx) = (src.clone(), label.clone());
                        let src_copy = src.clone();
                        rsx! {
                            div {
                                key: "a{i}",
                                class: "sent-thumb-wrap group relative size-[72px] shrink-0",
                                oncontextmenu: move |e: MouseEvent| {
                                    if e.modifiers().shift() {
                                        return;
                                    }
                                    e.prevent_default();
                                    e.stop_propagation();
                                    use dioxus::web::WebEventExt;
                                    use wasm_bindgen::JsCast;
                                    let el = e.as_web_event().target().and_then(|t| t.dyn_into::<web_sys::Element>().ok());
                                    let pt = e.client_coordinates();
                                    copied_idx.set(Some(i));
                                    let open = super::picture_overlay::pane_target_from(el.as_ref()).map(|(pane, session, folder)| {
                                        super::image_copy::ImageMenuOpen::PictureOverlay {
                                            pane,
                                            session,
                                            folder,
                                            url: src_ctx.clone(),
                                            name: label_ctx.clone(),
                                        }
                                    });
                                    super::image_copy::open_image_menu(
                                        img_menu,
                                        super::image_copy::ImageMenuReq {
                                            x: pt.x,
                                            y: pt.y,
                                            url: src_ctx.clone(),
                                            status: copy_status,
                                            open,
                                        },
                                    );
                                },
                                button { class: "sent-thumb relative block size-full rounded-lg overflow-hidden border border-line2 cursor-zoom-in hover:border-blue",
                                    "data-token": "{label}",
                                    title: "{label} · click to look at it over the chat",
                                    onclick: move |e: MouseEvent| open_over(over, &e, src_open.clone(), label_open.clone()),
                                    img { class: "size-full object-cover", src: "{crate::link::auth_asset_url(&src)}", alt: "{label}" }
                                    span { class: "pointer-events-none absolute left-1 bottom-1 px-1 rounded bg-bg/80 text-fg text-[10px] font-mono leading-[15px]", "{label}" }
                                }
                                button {
                                    r#type: "button",
                                    class: "img-copy-btn absolute top-1 right-1 h-[22px] px-1.5 inline-flex items-center justify-center gap-1 rounded-[5px] border text-[10px] leading-none cursor-pointer transition-opacity {copy_btn_cls}",
                                    "data-copied": if is_this_copied { "yes" } else { "no" },
                                    "aria-label": "Copy image",
                                    title: "{copy_title}",
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        copied_idx.set(Some(i));
                                        super::image_copy::trigger_copy_image(src_copy.clone(), copy_status);
                                    },
                                    if is_this_copied {
                                        span { "Copied" }
                                    } else {
                                        span { class: "flex", super::CopyIcon {} }
                                    }
                                }
                            }
                        }
                    }
                    Att::File { name, note } => rsx! {
                        span { key: "a{i}", class: "sent-file inline-flex items-center gap-1.5 h-7 px-2 rounded-lg border border-line2 bg-card text-fg text-[12px]",
                            span { class: "text-muted flex", super::Glyph { name: "file" } }
                            span { class: "font-mono", "{crate::safeshare::name(&name, &name, true)}" }
                            if !note.is_empty() { span { class: "text-faint", "{note}" } }
                        }
                    },
                }
            }
        }
    }
}
