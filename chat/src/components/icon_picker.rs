//! A chat's icon: the picker the chat's ⋯ → Icon… opens above the
//! message box of its pane, and the icon in the box's upper-left corner.
//!
//! - **Emoji:** the search line takes focus. A word searches the emoji by name; an emoji typed or pasted
//!   and Enter sets it. The arrows move through the grid, Enter picks, Esc closes. With no search, the
//!   whole list in its groups, the group row jumping between them. The list is the Unicode Consortium's
//!   (`wire::icon`); the system's colour emoji font draws it.
//! - **Your picture:** Choose a file…, or paste or drop a picture on the picker. Shrunk in the page to
//!   `wire::icon::ICON_MAX_SIDE` on its long side (never enlarged), kept whole by the Gateway Service,
//!   shown cropped to a square. A file that is not a picture is refused with a note.
//! - **Remove** (with an icon set) puts the chat back to no chosen icon: the box's corner shows the
//!  chat's agent icon again (the corner is on by default, and clicking it opens this picker).

use std::rc::Rc;

use dioxus::prelude::*;
use wasm_bindgen::JsCast;
use wire::icon::{GROUPS, Icon, IconInput};

/// How the picker sets a chat's icon: `host/icon`, answered (a refusal says why).
#[derive(Clone)]
pub struct IconCall(pub Rc<dyn Fn(String, Option<IconInput>) -> futures::channel::oneshot::Receiver<Result<serde_json::Value, String>>>);

/// Columns of the emoji grid (the arrows move by this up and down).
const COLS: usize = 9;

/// A chat's icon as drawn in its message box's corner: an emoji on a tile, or the picture cropped to
/// the square from its middle.
#[component]
pub fn ChatIcon(icon: Icon, #[props(default = 36)] size: u32, #[props(default)] class: String) -> Element {
    match icon {
        Icon::Emoji(e) => {
            let name = wire::icon::name_of(&e).unwrap_or("");
            rsx! {
                span { class: "chat-icon-tile grid place-items-center rounded-[8px] border border-line2 bg-card leading-none select-none {class}",
                    style: "width:{size}px;height:{size}px;font-size:{size * 3 / 4}px",
                    "data-kind": "emoji", "data-icon": "{e}", title: "{name}",
                    "{e}"
                }
            }
        }
        Icon::Picture(f) => {
            let img_src = crate::link::auth_asset_url(&format!("{}/{f}", wire::IMAGES_PATH));
            rsx! {
                span { class: "chat-icon-tile block overflow-hidden rounded-[8px] border border-line2 bg-card select-none {class}",
                    style: "width:{size}px;height:{size}px",
                    "data-kind": "picture", "data-icon": "{f}",
                    img { class: "block w-full h-full object-cover object-center", src: "{img_src}", alt: "", draggable: "false" }
                }
            }
        }
    }
}

/// A chat's mark wherever the Editor names the chat ("the icon should be what shows on
/// the side bar"; it is the main visual identifier, with the title): its chosen icon, else its agent's.
/// Where the mark stands for the agent kind (the agents list, the agent picker) `AgentIcon` stays.
#[component]
pub fn ChatMark(icon: Option<Icon>, kind: wire::AgentKind, #[props(default = 16)] size: u32, #[props(default)] agent: String) -> Element {
    let r = (size / 4).max(3);
    let Some(icon) = icon else {
        // No icon chosen: the mark is the agent's icon itself (no badge).
        return rsx! {
            span { class: "chat-mark shrink-0 flex", "data-kind": "agent", "data-icon": "{kind.key()}",
                super::AgentIcon { kind, size }
            }
        };
    };
    // A chosen icon carries the agent underneath as a badge on its lower-right corner (
    // "still need to understand what harness is used underneath"): ~40% of the icon, ringed in the
    // background colour so it reads on any emoji or picture; its hover names the agent.
    let b = (size * 2 / 5).max(8);
    let who = crate::agents::who(kind, &agent);
    let (data_kind, value) = match &icon {
        Icon::Emoji(e) => ("emoji", e.clone()),
        Icon::Picture(f) => ("picture", f.clone()),
    };
    rsx! {
        span { class: "chat-mark relative shrink-0 inline-flex", style: "width:{size}px;height:{size}px",
            "data-kind": "{data_kind}", "data-icon": "{value}",
            match icon {
                Icon::Emoji(e) => rsx! {
                    span { class: "grid place-items-center w-full h-full border border-line2 bg-card leading-none select-none",
                        style: "border-radius:{r}px;font-size:{size * 7 / 10}px",
                        "{e}"
                    }
                },
                Icon::Picture(f) => {
                    let img_src = crate::link::auth_asset_url(&format!("{}/{f}", wire::IMAGES_PATH));
                    rsx! {
                        span { class: "block w-full h-full overflow-hidden border border-line2 bg-card select-none",
                            style: "border-radius:{r}px",
                            img { class: "block w-full h-full object-cover object-center", src: "{img_src}", alt: "", draggable: "false" }
                        }
                    }
                }
            }
            span { class: "chat-mark-badge absolute flex rounded-[3px] bg-bg",
                style: "right:-{b / 4}px;bottom:-{b / 4}px;box-shadow:0 0 0 1.5px var(--color-bg)",
                "data-agent": "{kind.key()}", title: "{who}",
                super::AgentIcon { kind, size: b }
            }
        }
    }
}

/// One piece of the picker's work.
enum Job {
    Set(Option<IconInput>),
    File(web_sys::File),
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Emoji,
    Picture,
}

/// The emoji the grid shows now: the search's results, or the whole list (with each group's first index).
fn shown(query: &str) -> Vec<(&'static str, &'static str, &'static str)> {
    if query.trim().is_empty() {
        wire::icon::all().collect()
    } else {
        wire::icon::search(query).into_iter().map(|(e, n)| ("", e, n)).collect()
    }
}

/// The emoji that fills a grid cell under the pointer, from a click anywhere in the grid.
fn emoji_at(e: &MouseEvent) -> Option<String> {
    let ev = e.data().downcast::<web_sys::MouseEvent>()?.clone();
    let t = ev.target()?.dyn_into::<web_sys::Element>().ok()?;
    t.closest("[data-emoji]").ok().flatten()?.get_attribute("data-emoji")
}

/// The picker, above the message box of the pane it was opened in.
#[component]
pub fn IconPicker(session: String, icon: Option<Icon>, on_close: EventHandler<()>) -> Element {
    let call = use_context::<IconCall>();
    // It opens on Emoji, its search focused (a picture is one click away, its tab beside).
    let mut tab = use_signal(|| Tab::Emoji);
    let mut query = use_signal(String::new);
    let mut on = use_signal(|| 0usize);
    let mut note = use_signal(|| None::<String>);
    let mut busy = use_signal(|| false);
    let mut drag = use_signal(|| false);
    let mut picked_name = use_signal(|| None::<String>);
    let file_input: Rc<std::cell::RefCell<Option<web_sys::HtmlInputElement>>> = use_hook(|| Rc::new(std::cell::RefCell::new(None)));
    let grid_el: Rc<std::cell::RefCell<Option<web_sys::Element>>> = use_hook(|| Rc::new(std::cell::RefCell::new(None)));

    // The picker's work, in order, in its own task (a picture comes from the browser's own listeners,
    // outside any render): set (or remove) the icon, or read a picture, shrink it here and set it. An
    // emoji or Remove closes the picker; a picture keeps it open to show it.
    let jobs = use_coroutine({
        let call = call.clone();
        let session = session.clone();
        move |mut rx: UnboundedReceiver<Job>| {
            let call = call.clone();
            let session = session.clone();
            async move {
                use futures::StreamExt;
                while let Some(job) = rx.next().await {
                    let input = match job {
                        Job::Set(i) => i,
                        Job::File(f) => {
                            let (name, mime) = (f.name(), f.type_());
                            tab.set(Tab::Picture);
                            if !mime.starts_with("image/") {
                                note.set(Some(format!("“{name}” is not a picture")));
                                continue;
                            }
                            busy.set(true);
                            match super::composer::shrink_to(&f, &mime, wire::icon::ICON_MAX_SIDE).await {
                                Ok(p) => {
                                    picked_name.set(Some(name));
                                    Some(IconInput::Picture { mime: p.mime, data: p.data })
                                }
                                Err(_) => {
                                    busy.set(false);
                                    note.set(Some(format!("“{name}” is not a picture the browser can read")));
                                    continue;
                                }
                            }
                        }
                    };
                    let close = !matches!(input, Some(IconInput::Picture { .. }));
                    busy.set(true);
                    let got = (call.0)(session.clone(), input).await.unwrap_or_else(|_| Err("no answer from the host".into()));
                    busy.set(false);
                    match got {
                        Ok(_) => {
                            note.set(None);
                            if close {
                                on_close.call(());
                            }
                        }
                        Err(e) => note.set(Some(e)),
                    }
                }
            }
        }
    });
    let set = move |input: Option<IconInput>| jobs.send(Job::Set(input));
    let take_file = move |f: web_sys::File| jobs.send(Job::File(f));
    // Paste and drop on the picker (native listeners: the files come whole).
    let listen = {
        let take_file = take_file.clone();
        move |el: web_sys::Element| {
            use wasm_bindgen::closure::Closure;
            let first_file = |dt: Option<web_sys::DataTransfer>| dt.and_then(|d| d.files()).and_then(|l| l.item(0));
            let tf = take_file.clone();
            let paste = Closure::<dyn FnMut(web_sys::ClipboardEvent)>::new(move |ev: web_sys::ClipboardEvent| {
                if let Some(f) = first_file(ev.clipboard_data()) {
                    ev.prevent_default();
                    tf(f);
                }
            });
            let _ = el.add_event_listener_with_callback("paste", paste.as_ref().unchecked_ref());
            paste.forget();
            let over = Closure::<dyn FnMut(web_sys::DragEvent)>::new(move |ev: web_sys::DragEvent| {
                if ev.data_transfer().is_some_and(|d| d.types().iter().any(|t| t.as_string().as_deref() == Some("Files"))) {
                    ev.prevent_default();
                    if !*drag.peek() {
                        drag.set(true);
                    }
                }
            });
            let _ = el.add_event_listener_with_callback("dragenter", over.as_ref().unchecked_ref());
            let _ = el.add_event_listener_with_callback("dragover", over.as_ref().unchecked_ref());
            over.forget();
            let leave = Closure::<dyn FnMut(web_sys::DragEvent)>::new(move |ev: web_sys::DragEvent| {
                let inside = ev.related_target().and_then(|t| t.dyn_into::<web_sys::Node>().ok()).is_some_and(|n| ev.current_target().and_then(|c| c.dyn_into::<web_sys::Node>().ok()).is_some_and(|c| c.contains(Some(&n))));
                if !inside {
                    drag.set(false);
                }
            });
            let _ = el.add_event_listener_with_callback("dragleave", leave.as_ref().unchecked_ref());
            leave.forget();
            let tf = take_file.clone();
            let drop = Closure::<dyn FnMut(web_sys::DragEvent)>::new(move |ev: web_sys::DragEvent| {
                drag.set(false);
                if let Some(f) = first_file(ev.data_transfer()) {
                    ev.prevent_default();
                    ev.stop_propagation();
                    tf(f);
                }
            });
            let _ = el.add_event_listener_with_callback("drop", drop.as_ref().unchecked_ref());
            drop.forget();
        }
    };
    let listen_file = {
        let take_file = take_file.clone();
        let file_input = file_input.clone();
        move |el: web_sys::Element| {
            use wasm_bindgen::closure::Closure;
            let Ok(input) = el.dyn_into::<web_sys::HtmlInputElement>() else { return };
            *file_input.borrow_mut() = Some(input.clone());
            let i2 = input.clone();
            let tf = take_file.clone();
            let change = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
                let f = i2.files().and_then(|l| l.item(0));
                i2.set_value("");
                if let Some(f) = f {
                    tf(f);
                }
            });
            let _ = input.add_event_listener_with_callback("change", change.as_ref().unchecked_ref());
            change.forget();
        }
    };
    let choose = {
        let file_input = file_input.clone();
        move |_| {
            if let Some(i) = file_input.borrow().as_ref() {
                i.click();
            }
        }
    };
    let choose2 = choose.clone();

    let q = query();
    let list = shown(&q);
    let searching = !q.trim().is_empty();
    let n = list.len();
    let at = on().min(n.saturating_sub(1));
    // The highlighted cell stays in view as the arrows move.
    {
        let grid_el = grid_el.clone();
        use_effect(move || {
            let _ = on();
            if let Some(g) = grid_el.borrow().as_ref() {
                if let Ok(Some(c)) = g.query_selector("[data-on='yes']") {
                    let o = web_sys::ScrollIntoViewOptions::new();
                    o.set_block(web_sys::ScrollLogicalPosition::Nearest);
                    c.scroll_into_view_with_scroll_into_view_options(&o);
                }
            }
        });
    }
    let enter = {
        let set = set.clone();
        let list = list.clone();
        move || {
            let mut note = note;
            let typed = query.peek().clone();
            if let Some(e) = wire::icon::one_emoji(&typed) {
                set(Some(IconInput::Emoji(e.to_owned())));
            } else if let Some((_, e, _)) = list.get(at).filter(|_| !typed.trim().is_empty()) {
                set(Some(IconInput::Emoji((*e).to_owned())));
            } else if typed.trim().is_empty() {
                if let Some((_, e, _)) = list.get(at) {
                    set(Some(IconInput::Emoji((*e).to_owned())));
                }
            } else {
                note.set(Some(format!("No emoji is named “{}”, and it is not one emoji", typed.trim())));
            }
        }
    };
    let pick_cell = {
        let set = set.clone();
        move |e: MouseEvent| {
            if let Some(x) = emoji_at(&e) {
                set(Some(IconInput::Emoji(x)));
            }
        }
    };
    let grid_mount = grid_el.clone();
    let now = icon.clone();
    let preview = match &icon {
        Some(Icon::Picture(f)) => Some(f.clone()),
        _ => None,
    };
    let tab_cls = |on: bool| {
        if on {
            "icon-tab flex-1 h-7 rounded-[7px] bg-raised text-fg-strong text-[12.5px] font-semibold cursor-pointer"
        } else {
            "icon-tab flex-1 h-7 rounded-[7px] text-muted text-[12.5px] cursor-pointer hover:text-fg"
        }
    };
    rsx! {
        div { class: if drag() { "icon-picker relative w-full max-w-[460px] rounded-[10px] border border-blue bg-panel p-2 shadow-[0_12px_30px_rgba(0,0,0,.5)] ring-2 ring-blue/40" } else { "icon-picker relative w-full max-w-[460px] rounded-[10px] border border-line2 bg-panel p-2 shadow-[0_12px_30px_rgba(0,0,0,.5)]" },
            "data-session": "{session}",
            "data-dialog": "icon-picker",
            tabindex: "-1",
            onmounted: move |e: MountedEvent| {
                if let Some(x) = e.data().downcast::<web_sys::Element>() {
                    listen(x.clone());
                }
            },
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape {
                    e.prevent_default();
                    e.stop_propagation();
                    on_close.call(());
                }
            },
            div { class: "flex items-center gap-1.5 mb-2",
                div { class: "flex flex-1 gap-1 p-[3px] rounded-[9px] bg-card border border-line",
                    button { class: tab_cls(tab() == Tab::Emoji), "data-tab": "emoji", onclick: move |_| tab.set(Tab::Emoji), "Emoji" }
                    button { class: tab_cls(tab() == Tab::Picture), "data-tab": "picture", onclick: move |_| tab.set(Tab::Picture), "Your picture" }
                }
                super::chat_actions::CloseX { on_close: move |_| on_close.call(()), show_key: true, push: String::new() }
            }
            if tab() == Tab::Emoji {
                input { class: "icon-search w-full h-8 px-2.5 rounded-[8px] border border-line2 bg-card text-fg-strong text-[13px] outline-none focus:border-blue placeholder:text-faint",
                    placeholder: "Search by name, or type or paste an emoji",
                    value: "{q}",
                    onmounted: super::chat_actions::focus_on_mount,
                    oninput: move |e| {
                        query.set(e.value());
                        on.set(0);
                        note.set(None);
                    },
                    onkeydown: move |e: KeyboardEvent| {
                        let step: isize = match e.key() {
                            Key::ArrowRight => 1,
                            Key::ArrowLeft => -1,
                            Key::ArrowDown => COLS as isize,
                            Key::ArrowUp => -(COLS as isize),
                            Key::Enter => {
                                e.prevent_default();
                                enter();
                                return;
                            }
                            _ => return,
                        };
                        e.prevent_default();
                        let next = (at as isize + step).clamp(0, n.saturating_sub(1) as isize) as usize;
                        on.set(next);
                    },
                }
                if !searching {
                    div { class: "icon-groups flex gap-0.5 mt-1.5",
                        for g in GROUPS.iter() {
                            {
                                let first = list.iter().position(|x| x.0 == *g).unwrap_or(0);
                                let face = list.get(first).map(|x| x.1).unwrap_or("");
                                let gm = grid_el.clone();
                                let gname: &'static str = g;
                                rsx! {
                                    button { key: "{g}", class: "icon-group-btn flex-1 h-7 grid place-items-center rounded-[6px] text-[16px] cursor-pointer hover:bg-raised",
                                        "data-group": "{g}", title: "{g}",
                                        onclick: move |_| {
                                            on.set(first);
                                            if let Some(el) = gm.borrow().as_ref().and_then(|g| g.query_selector(&format!("[data-heading='{gname}']")).ok().flatten()) {
                                                el.scroll_into_view();
                                            }
                                        },
                                        "{face}"
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "mt-1.5 text-faint text-[10.5px] font-bold tracking-[.12em] uppercase",
                    if searching { if n == 0 { "No results" } else { "Results" } } else { "All emoji" }
                }
                div { class: if searching { "icon-grid mt-1 max-h-[148px] overflow-y-auto" } else { "icon-grid mt-1 h-[188px] overflow-y-auto" },
                    onmounted: move |e: MountedEvent| {
                        if let Some(x) = e.data().downcast::<web_sys::Element>() {
                            *grid_mount.borrow_mut() = Some(x.clone());
                        }
                    },
                    onclick: pick_cell,
                    div { class: "grid gap-0.5", style: "grid-template-columns:repeat({COLS},minmax(0,1fr))",
                        for (i, (g, e, name)) in list.iter().enumerate() {
                            Fragment { key: "{e}",
                            if !searching && (i == 0 || list[i - 1].0 != *g) {
                                div { class: "icon-heading col-span-full pt-1 pb-0.5 text-faint text-[10.5px]", style: "grid-column:1/-1", "data-heading": "{g}", "{g}" }
                            }
                            span { class: if i == at { "icon-cell grid place-items-center h-8 rounded-[6px] text-[21px] leading-none cursor-pointer bg-raised ring-1 ring-blue" } else { "icon-cell grid place-items-center h-8 rounded-[6px] text-[21px] leading-none cursor-pointer hover:bg-raised" },
                                "data-emoji": "{e}", "data-on": if i == at { "yes" } else { "no" }, title: "{name}",
                                "{e}"
                            }
                            }
                        }
                    }
                }
            } else {
                input { r#type: "file", accept: "image/*", class: "icon-file hidden", tabindex: "-1",
                    onmounted: move |e: MountedEvent| {
                        if let Some(x) = e.data().downcast::<web_sys::Element>() {
                            listen_file(x.clone());
                        }
                    },
                }
                if let Some(f) = preview.clone() {
                    {
                        let img_src = crate::link::auth_asset_url(&format!("{}/{f}", wire::IMAGES_PATH));
                        rsx! {
                            div { class: "icon-drop flex items-center gap-3 p-2 rounded-[9px] border border-dashed border-line2",
                                div { class: "icon-preview size-[96px] shrink-0 overflow-hidden rounded-[10px] border border-blue/60",
                                    img { class: "block w-full h-full object-cover object-center", src: "{img_src}", alt: "" }
                                }
                                div { class: "min-w-0 flex flex-col items-start gap-2",
                                    span { class: "font-mono text-[11.5px] text-fg-dim truncate max-w-full", "{picked_name().unwrap_or_else(|| \"your picture\".into())}" }
                                    button { class: "icon-choose h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                                        onclick: choose2, "Choose another…" }
                                    span { class: "text-faint text-[11px]", "or paste or drop a picture" }
                                }
                            }
                        }
                    }
                } else {
                    div { class: "icon-drop grid place-items-center gap-2 py-7 rounded-[9px] border border-dashed border-line2",
                        button { class: "icon-choose h-8 px-3.5 rounded-[7px] bg-blue text-bg text-[12.5px] font-semibold cursor-pointer hover:brightness-110",
                            onclick: choose, "Choose a file…" }
                        span { class: "text-faint text-[12px]", "or paste or drop a picture" }
                    }
                }
            }
            if busy() {
                div { class: "icon-busy mt-1.5 text-faint text-[11.5px]", "Setting it…" }
            }
            if let Some(t) = note() {
                div { class: "icon-note mt-1.5 text-yellow text-[11.5px]", "{t}" }
            }
            if let Some(i) = now.clone() {
                div { class: "icon-foot flex items-center gap-2 mt-2 pt-2 border-t border-line",
                    span { class: "icon-now text-faint text-[12px]", "Now" }
                    ChatIcon { icon: i, size: 24, class: "icon-now-icon".to_owned() }
                    button { class: "icon-remove ml-auto h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-red hover:text-red",
                        onclick: move |_| set(None), "Remove" }
                }
            }
        }
    }
}
