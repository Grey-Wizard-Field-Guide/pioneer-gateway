//! One row of the thread. Reads its own signal, so a streamed chunk re-renders only this row.

use std::{cell::RefCell, rc::Rc};

use agent_client_protocol_schema::v1::StopReason;
use dioxus::prelude::*;

use super::{PlanCard, SubagentCard, ToolCard, md_click, md_linker};
use crate::{
    markdown,
    model::{ChatIntent, Row, SessionLog, TurnState},
};

fn same_masker(
    a: &Option<Rc<wire::safeshare::Masker>>,
    b: &Option<Rc<wire::safeshare::Masker>>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

#[component]
/// `row_id` is the row's id in `log` (`SessionLog::id_at`): its folds are kept in the log under the
/// row's stable key, never in the row, so the virtualised list can drop and redraw it.
pub fn MessageRow(row: ReadSignal<Row>, row_id: u64, log: SessionLog, on_intent: EventHandler<ChatIntent>) -> Element {
    let tab_open = try_consume_context::<super::workspace_view::TabOpen>()
        .map(|t| (t.0)())
        .unwrap_or(true);
    // Subscribe to the active privacy-mode masker so toggling privacy mode or updating private
    // terms immediately re-renders visible rows and invalidates any hidden-tab cached HTML.
    let cur_masker = crate::safeshare::masker();
    // Cache `(masker_when_rendered, rendered_html)` ONLY for skipping `pulldown_cmark` while this
    // row's tab is hidden. Visible rows always render fresh so privacy mode and async file links
    // stay live.
    let md_cache: Rc<RefCell<Option<(Option<Rc<wire::safeshare::Masker>>, String)>>> =
        use_hook(|| Rc::new(RefCell::new(None)));
    let img_menu = try_use_context::<super::image_copy::ImageMenuCtx>();
    let md_copy_status = use_signal(super::image_copy::CopyStatus::default);
    match &*row.read() {
        Row::User { text, mid_turn, atts } => {
            // Rewind to here: on the chat's own messages (not a sub-agent's, not one told
            // mid-turn, not in a read-only or archived chat), once the host has numbered it.
            let seq = log.span(row_id).map(|s| s.0);
            let entry = log.entry.read();
            let own_row = try_consume_context::<super::branches::WhoCtx>().is_none() && try_consume_context::<super::branches::Depth>().is_none();
            let line = crate::agents::rewind_line(&entry.agent.0);
            let offer = own_row && !*mid_turn && seq.is_some() && log.read_only.read().is_none() && entry.held.is_none() && entry.archived_at.is_none() && line.is_some() && log.rewind.read().is_none();
            let busy = matches!(*log.turn.read(), TurnState::Running | TurnState::Stopping)
                || matches!(entry.state, wire::SessionState::Working | wire::SessionState::WaitingOnYou | wire::SessionState::Starting);
            // An agent that can't rewind (its entry's "Rewind a chat" line) says so mid-turn too, never "Rewind
            // after this turn".
            let cant = matches!(line, Some((false, _)));
            let busy = busy && !cant;
            let off = super::chat_actions::rewind_off(busy, line.as_ref());
            let sid = entry.session_id.clone();
            drop(entry);
            let words = text.clone();
            rsx! {
                // The button floats left of the bubble, at its foot: it takes no room, so the bubble and the
                // thread's spacing are as they were.
                div { class: "user-row group flex justify-end min-w-0", "data-seq": seq.map(|s| s.to_string()).unwrap_or_default(),
                  div { class: "relative flex min-w-0 max-w-[min(720px,80%)]",
                    div { class: "user-bubble min-w-0 bg-raised border border-line rounded-[12px_12px_4px_12px] px-[13px] py-[9px] text-fg-strong whitespace-pre-wrap",
                        "data-mid-turn": if *mid_turn { "yes" } else { "no" },
                        "data-steer-state": if *mid_turn { "delivered" } else { "" },
                        if *mid_turn {
                            div { class: "mid-turn-tag flex items-center gap-1.5 pb-1 text-blue text-[11px] font-semibold", title: "Delivered to the running turn as new information; running sub-agents went on",
                                span { class: "size-[6px] rounded-full bg-blue" } "Delivered mid-turn"
                            }
                        }
                        "{text}"
                        // What it carried: images as thumbnails (a click opens them full size), files as chips.
                        if !atts.is_empty() {
                            super::attachments::SentAtts { atts: atts.clone() }
                        }
                    }
                    if offer {
                        button {
                            class: if off.is_some() { "rewind-to absolute right-full bottom-0 mr-2 opacity-0 pointer-events-none group-hover:pointer-events-auto group-hover:opacity-100 focus-visible:opacity-100 inline-flex items-center gap-1.5 h-6 px-2 rounded-[7px] bg-bg text-ghost text-[11.5px] whitespace-nowrap cursor-default transition-opacity" } else { "rewind-to absolute right-full bottom-0 mr-2 opacity-0 pointer-events-none group-hover:pointer-events-auto group-hover:opacity-100 focus-visible:opacity-100 inline-flex items-center gap-1.5 h-6 px-2 rounded-[7px] bg-bg text-muted text-[11.5px] whitespace-nowrap cursor-pointer hover:bg-raised hover:text-fg transition-opacity" },
                            "data-off": if off.is_some() { "yes" } else { "no" },
                            title: off.clone().map(|w| format!("Rewind to here: {w}")).unwrap_or_else(|| "Go on from this message: it goes back in the box to send as it is or changed; what came after is kept as an earlier branch".into()),
                            onclick: move |e| {
                                e.stop_propagation();
                                if off.is_none() {
                                    if let Some(seq) = seq {
                                        on_intent.call(ChatIntent::RewindTo { session_id: sid.clone(), seq, text: words.clone() });
                                    }
                                }
                            },
                            svg { width: "13", height: "13", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.5", stroke_linecap: "round", stroke_linejoin: "round", "aria-hidden": "true",
                                path { d: "M3.5 6.5h6.25a3.25 3.25 0 0 1 0 6.5H7" }
                                path { d: "M6 4 3.5 6.5 6 9" }
                            }
                            // Dimmed, it says why instead (its title says what it is).
                            match off.clone() {
                                Some(why) if busy => rsx! { span { class: "rewind-why", "Rewind {why}" } },
                                Some(why) => rsx! { span { class: "rewind-why", "{why}" } },
                                None => rsx! { span { "Rewind to here" } },
                            }
                        }
                    }
                  }
                }
            }
        }
        Row::Mail { mail, mid_turn } => rsx! { super::mail::MailCard { mail: mail.clone(), mid_turn: *mid_turn } },
        Row::Agent { text } => {
            let sid = log.entry.read().session_id.0.to_string();
            let text = &streamed(&log, row_id, text);
            // Codex's "show this page": each reference a chip where it stood.
            let kind = log.entry.read().kind;
            let html = if !tab_open {
                let mut cached = md_cache.borrow_mut();
                match cached.as_ref() {
                    Some((prev_mk, prev_html)) if same_masker(prev_mk, &cur_masker) => prev_html.clone(),
                    _ => {
                        // Masker changed while hidden (e.g. privacy mode turned on): drop stale HTML.
                        *cached = None;
                        String::new()
                    }
                }
            } else {
                let (rewritten, refs) = if crate::agents::shows_pages(kind) {
                    crate::visualize::rewrite(text, &crate::agents::page_markers(kind))
                } else {
                    (text.clone(), vec![])
                };
                let mut rendered = markdown::to_html_linked(&rewritten, &md_linker(sid.clone()));
                if !refs.is_empty() {
                    let fp = crate::visualize::fingerprint();
                    if let Some(call) = try_consume_context::<super::widgets::GitCall>() {
                        crate::visualize::ensure(&call, &sid, &fp, &refs);
                    }
                    rendered = crate::visualize::chips(
                        &rendered,
                        &refs,
                        &sid,
                        &fp,
                        &crate::visualize::STATES.read(),
                        &crate::agents::shows_name(kind),
                    );
                }
                *md_cache.borrow_mut() = Some((cur_masker, rendered.clone()));
                rendered
            };
            rsx! {
                div {
                    class: "agent-text md px-0.5 text-fg",
                    dangerous_inner_html: "{html}",
                    onclick: move |e| md_click(&e, &sid, &on_intent),
                    oncontextmenu: move |e: MouseEvent| {
                        if e.modifiers().shift() {
                            return;
                        }
                        #[cfg(target_arch = "wasm32")]
                        {
                            use dioxus::web::WebEventExt;
                            use wasm_bindgen::JsCast;
                            let el = e.as_web_event().target().and_then(|t| t.dyn_into::<web_sys::Element>().ok());
                            if let Some(img) = el.and_then(|x| x.closest("img.md-img").ok().flatten()) {
                                let src = img.get_attribute("src").unwrap_or_default();
                                if !src.is_empty() {
                                    e.prevent_default();
                                    e.stop_propagation();
                                    let pt = e.client_coordinates();
                                    super::image_copy::open_image_menu(
                                        img_menu,
                                        super::image_copy::ImageMenuReq {
                                            x: pt.x,
                                            y: pt.y,
                                            url: src,
                                            status: md_copy_status,
                                            open: None,
                                        },
                                    );
                                }
                            }
                        }
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            let _ = (e, img_menu);
                        }
                    },
                }
            }
        }
        Row::Thought { text } => {
            let sid = log.entry.read().session_id.0.to_string();
            let text = &streamed(&log, row_id, text);
            let html = if !tab_open {
                let mut cached = md_cache.borrow_mut();
                match cached.as_ref() {
                    Some((prev_mk, prev_html)) if same_masker(prev_mk, &cur_masker) => prev_html.clone(),
                    _ => {
                        *cached = None;
                        String::new()
                    }
                }
            } else {
                let rendered = markdown::to_html_linked(text, &md_linker(sid.clone()));
                *md_cache.borrow_mut() = Some((cur_masker, rendered.clone()));
                rendered
            };
            let fold = log.fold_key(row_id, "thought");
            let open = log.is_open(&fold, crate::prefs::folding_here("").thinking_open);
            rsx! {
            details { class: "thought px-0.5 text-faint text-[12px]", open,
                summary { class: "cursor-pointer select-none flex items-center gap-2 list-none",
                    onclick: move |e| { e.prevent_default(); log.set_open(&fold, !open); },
                    span { class: "caret text-ghost", "▸" }
                    "Thinking"
                }
                div { class: "md mt-1 ml-4 pl-3 border-l border-line", dangerous_inner_html: "{html}",
                    onclick: move |e| md_click(&e, &sid, &on_intent) }
            }
        }}
        Row::Tool(_) => rsx! { ToolCard { row, row_id, log, on_intent } },
        Row::Plan { .. } => rsx! { PlanCard { row } },
        Row::Subagent(_) => rsx! { SubagentCard { row, row_id, log, on_intent } },
        Row::Error { text } => rsx! {
            div { class: "px-0.5 text-red text-[12px] whitespace-pre-wrap", "{text}" }
        },
        Row::Mark { text } => rsx! {
            div { class: "accept-all-mark flex items-center gap-2.5 px-0.5 text-yellow text-[11.5px]",
                span { class: "flex-1 h-px bg-gate-edge" }
                span { "{text}" }
                span { class: "flex-1 h-px bg-gate-edge" }
            }
        },
        Row::SystemWake { text, .. } => rsx! {
            div { class: "restart-wake-banner flex items-center gap-2.5 px-0.5 text-[11.5px]",
                "data-kind": "restart-wake",
                style: "color: var(--color-blue);",
                span { class: "flex-1 h-px", style: "background: color-mix(in srgb, var(--color-blue) 35%, transparent);" }
                span {
                    class: "inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 whitespace-nowrap shrink-0",
                    style: "background: color-mix(in srgb, var(--color-blue) 12%, transparent); border: 1px solid color-mix(in srgb, var(--color-blue) 35%, transparent);",
                    span { class: "rounded-full shrink-0", style: "width: 6px; height: 6px; background: currentColor;" }
                    "{text}"
                }
                span { class: "flex-1 h-px", style: "background: color-mix(in srgb, var(--color-blue) 35%, transparent);" }
            }
        },
        Row::TurnEnd { reason } => {
            let words = match reason {
                StopReason::Cancelled => "stopped",
                StopReason::Refusal => "the agent refused",
                StopReason::MaxTokens => "stopped: token limit",
                StopReason::MaxTurnRequests => "stopped: request limit",
                _ => "turn ended",
            };
            rsx! { div { class: "turn-end px-0.5 text-faint text-[12px]", "{words}" } }
        }
        Row::Evicted { thought, bytes } => {
            let kb = (*bytes as f64 / 1024.0).round();
            let what = if *thought { "thinking" } else { "reply" };
            rsx! { div { class: "evicted px-0.5 text-ghost text-[12px] min-h-[120px]", "{what} · {kb} KB · loading" } }
        }
        Row::Unsupported { kind } => rsx! {
            div { class: "px-0.5 text-faint text-[12px]", "not drawn yet: {kind}" }
        },
    }
}

/// Safe-Share: in a window that is on, the last row of a running turn draws its text without its
/// unfinished last word (a key or a path arrives a few letters at a time; it is drawn once whole).
fn streamed(log: &SessionLog, row_id: u64, text: &str) -> String {
    if !crate::safeshare::on() || !matches!(*log.turn.read(), TurnState::Running | TurnState::Stopping) {
        return text.to_owned();
    }
    let n = log.rows.read().len();
    if n == 0 || log.id_at(n - 1) != row_id {
        return text.to_owned();
    }
    crate::safeshare::hold_unfinished(text).to_owned()
}
