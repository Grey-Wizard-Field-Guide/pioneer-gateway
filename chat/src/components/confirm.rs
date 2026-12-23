//! "Allow this change?": a change of an Editor-only setting — where speech is
//! sent, the model service an agent runs on, a folder's kept approvals — waits in the Gateway Service
//! until a person clicks Allow in an Editor page. Every open Editor shows it; the person's own change in
//! Settings shows it right there. Allow and Refuse send the one-time token the Gateway Service gave this
//! page's render, and only for a real click (a script's `.click()` in the page is not taken).

use dioxus::prelude::*;
use wire::PendingChange;

use super::chat_actions::Glyph;

/// The pending changes, and how the page answers them.
#[derive(Clone, Copy)]
pub struct ConfirmCtx {
    pub pending: ReadSignal<Vec<PendingChange>>,
    /// Settings panes open in this page (each shows this page's own changes from Settings in place).
    pub inline_open: Signal<u32>,
    /// (pending id, token, allow)
    pub answer: Callback<(String, String, bool)>,
    pub dismiss: Callback<String>,
}

/// This page's own change made in Settings: shown where it was made, when Settings is open.
fn in_settings(p: &PendingChange) -> bool {
    p.yours && p.origin == "settings"
}

fn wait_words(p: &PendingChange) -> String {
    let s = p.expires_ms.saturating_sub(p.at_ms) / 1000;
    if s < 120 { format!("{s} s") } else { format!("{} min", s / 60) }
}

/// A real click by the person (not one a script made in the page).
fn real(e: &Event<MouseData>) -> bool {
    e.data().downcast::<web_sys::MouseEvent>().map(|m| m.is_trusted()).unwrap_or(false)
}

#[component]
pub fn ConfirmBox(item: PendingChange, place: String) -> Element {
    let ctx = use_context::<ConfirmCtx>();
    let expired = item.state == "expired";
    let id = item.id.clone();
    let (id2, id3) = (id.clone(), id.clone());
    let token = item.token.clone().unwrap_or_default();
    let token2 = token.clone();
    let answerable = !token.is_empty();
    let edge = if expired { "border-line2" } else { "border-yellow/60" };
    rsx! {
        div { class: "confirm-change flex items-start gap-3 px-3.5 py-3 rounded-[10px] border {edge} bg-raised shadow-[0_8px_28px_rgba(0,0,0,.45)] text-[12.5px]",
            role: "alertdialog", "aria-live": "assertive",
            "data-pending": "{item.id}", "data-state": "{item.state}", "data-where": "{place}", "data-origin": "{item.origin}",
            span { class: if expired { "mt-0.5 text-faint flex" } else { "mt-0.5 text-yellow flex" }, Glyph { name: "lock" } }
            div { class: "flex-1 min-w-0",
                div { class: if expired { "confirm-title text-fg-dim font-semibold text-[13px]" } else { "confirm-title text-fg-strong font-semibold text-[13px]" },
                    if expired { "Expired: nothing was changed" } else { "Allow this change?" }
                }
                div { class: "confirm-what text-fg mt-1 break-words", "{item.what}" }
                div { class: "grid grid-cols-[auto_1fr] gap-x-2.5 gap-y-0.5 mt-1.5 text-[12px]",
                    span { class: "text-faint", "from" }
                    span { class: "confirm-from text-fg-dim break-words", "{item.from}" }
                    span { class: "text-faint", "to" }
                    span { class: "confirm-to text-fg-strong break-words", "{item.to}" }
                }
                div { class: "confirm-by text-faint text-[11.5px] mt-1.5",
                    "requested by {item.requested_by}"
                    if !expired {
                        " · unanswered, it expires after {wait_words(&item)}"
                    }
                    if !expired && !answerable {
                        " · reload this page to answer it here"
                    }
                }
            }
            div { class: "flex flex-col gap-1.5 shrink-0",
                if expired {
                    button { class: "confirm-dismiss h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg-dim text-[12px] cursor-pointer hover:text-fg",
                        onclick: move |_| ctx.dismiss.call(id3.clone()),
                        "Dismiss"
                    }
                } else {
                    button { class: "confirm-allow h-7 px-3.5 rounded-[7px] border border-blue bg-blue/20 text-fg-strong text-[12px] font-semibold cursor-pointer hover:bg-blue/30 disabled:opacity-40 disabled:cursor-default",
                        disabled: !answerable,
                        onclick: move |e| if real(&e) && !token.is_empty() { ctx.answer.call((id.clone(), token.clone(), true)) },
                        "Allow"
                    }
                    button { class: "confirm-refuse h-7 px-3.5 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-red disabled:opacity-40 disabled:cursor-default",
                        disabled: !answerable,
                        onclick: move |e| if real(&e) && !token2.is_empty() { ctx.answer.call((id2.clone(), token2.clone(), false)) },
                        "Refuse"
                    }
                }
            }
        }
    }
}

/// Over the page: every pending change not shown in place in Settings.
#[component]
pub fn ConfirmDock() -> Element {
    let ctx = use_context::<ConfirmCtx>();
    let inline = (ctx.inline_open)() > 0;
    let shown: Vec<PendingChange> = ctx.pending.read().iter().filter(|p| !(inline && in_settings(p))).cloned().collect();
    if shown.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "confirm-dock fixed top-12 left-1/2 -translate-x-1/2 z-[70] w-[min(600px,calc(100vw-32px))] flex flex-col gap-2",
            for p in shown {
                ConfirmBox { key: "{p.id}", item: p.clone(), place: "dock".to_owned() }
            }
        }
    }
}

/// In Settings, where the change was made: this page's own.
#[component]
pub fn ConfirmInline() -> Element {
    let mut ctx = use_context::<ConfirmCtx>();
    use_hook(move || {
        let n = *ctx.inline_open.peek();
        ctx.inline_open.set(n + 1);
    });
    use_drop(move || {
        let n = *ctx.inline_open.peek();
        ctx.inline_open.set(n.saturating_sub(1));
    });
    let shown: Vec<PendingChange> = ctx.pending.read().iter().filter(|p| in_settings(p)).cloned().collect();
    rsx! {
        if !shown.is_empty() {
            div { class: "confirm-inline sticky top-0 z-10 mb-4 flex flex-col gap-2",
                for p in shown {
                    ConfirmBox { key: "{p.id}", item: p.clone(), place: "inline".to_owned() }
                }
            }
        }
    }
}
