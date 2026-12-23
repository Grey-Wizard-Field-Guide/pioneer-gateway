//! A sub-agent in its parent's thread: its task, its own steps and tool calls streaming in while
//! it works, its result when it ends, and Open to see it full width.

use dioxus::prelude::*;

use super::MessageRow;
use crate::model::{ChatIntent, Row, SessionLog, now_ms};

fn mmss(ms: f64) -> String {
    let s = (ms / 1000.0).max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

#[component]
pub fn SubagentCard(row: ReadSignal<Row>, row_id: u64, log: SessionLog, on_intent: EventHandler<ChatIntent>) -> Element {
    // A sub-agent's own sub-agents (turn 33): two levels below the supervisor are drawn; deeper
    // ones are one line that opens full width.
    let depth = try_use_context::<super::branches::Depth>().map(|d| d.0).unwrap_or(1);
    use_context_provider(|| super::branches::Depth(depth + 1));
    let mut tick = use_signal(|| 0u32);
    use_future(move || async move {
        loop {
            crate::clock::sleep_ms(1000).await;
            tick += 1;
        }
    });
    let _ = tick();
    let Row::Subagent(info) = &*row.read() else { return rsx! {} };
    let info = info.clone();
    let child = log.children.read().get(info.latest().0.as_ref()).copied();
    let running = info.state == "running";
    let fold = log.fold_key(row_id, "sub");
    // Kept as "open" in the log: a running sub-agent shows its steps, a finished one folds.
    let folding = crate::prefs::folding_here(&log.entry.read().folder.path);
    let is_folded = !log.is_open(&fold, crate::prefs::subagent_open(&folding, running));
    let elapsed = mmss(info.ended_ms.unwrap_or_else(now_ms) - info.started_ms);
    // Subscribe to the child's rows so its steps stream into the card.
    let rows: Vec<Signal<Row>> = child.map(|c| c.rows.read().clone()).unwrap_or_default();
    let result = child.and_then(|c| c.last_text());
    let id = info.latest().clone();
    let colour = super::branches::SUB_COLOURS[log.entry.read().subagent_colour(info.session_id.0.as_ref()).unwrap_or(0) as usize % 4];
    if depth >= 3 {
        let more = 1 + child.map(|c| c.children.read().len()).unwrap_or(0);
        return rsx! {
            div { class: "more-below flex items-center gap-2 h-7 px-2.5 rounded-[7px] border border-dashed border-line2 text-faint text-[12px]",
                style: "border-left: 3px solid {colour}",
                span { "+{more} more below" }
                button { class: "open-sub ml-auto h-6 px-2 rounded-md border border-line2 bg-card text-fg text-[11.5px] cursor-pointer",
                    onclick: move |e| on_intent.call(ChatIntent::ShowSubagent { parent: log.entry.peek().session_id.clone(), child: id.clone(), right: e.modifiers().ctrl() || e.modifiers().meta() }),
                    "Open ↗"
                }
            }
        };
    }
    rsx! {
        div { class: "subagent-card card border border-line rounded-[9px] bg-panel overflow-hidden",
            style: "border-left: 3px solid {colour}",
            "data-state": "{info.state}",
            div { class: "flex items-center gap-2.5 min-h-[38px] px-3 text-[12.5px] cursor-pointer select-none",
                onclick: move |_| log.set_open(&fold, is_folded),
                span { style: "color: {colour}", "↳" }
                span { class: "text-fg-strong font-semibold whitespace-nowrap shrink-0", "{info.title}" }
                span { class: "text-faint whitespace-nowrap shrink-0", "sub-agent" }
                if is_folded {
                    span { class: "text-fg-dim truncate min-w-0", "{info.task}" }
                }
                span { class: "ml-auto flex items-center gap-2.5 text-faint text-[11.5px] shrink-0",
                    if running {
                        span { class: "flex items-center gap-1.5 text-blue", super::WorkRing { colour: "var(--color-blue)", size: 9 } "working" }
                    }
                    span { "{elapsed}" }
                    if !running {
                        span { class: if info.stop.as_deref() == Some("end_turn") { "text-green" } else { "text-red" },
                            if info.stop.as_deref() == Some("end_turn") { "✓" } else { "ended" }
                        }
                    }
                    button { class: "open-sub h-6 px-2 rounded-md border border-line2 bg-card text-fg text-[11.5px] cursor-pointer",
                        title: "Its own record, read-only, in this pane (Ctrl-click: to the right)",
                        onclick: move |e| { e.stop_propagation(); on_intent.call(ChatIntent::ShowSubagent { parent: log.entry.peek().session_id.clone(), child: id.clone(), right: e.modifiers().ctrl() || e.modifiers().meta() }); },
                        "Open ⤢"
                    }
                    span { class: "text-ghost", if is_folded { "▸" } else { "▾" } }
                }
            }
            if is_folded {
                if let Some(r) = result.clone() {
                    div { class: "border-t border-raised bg-result px-3.5 py-2 text-[12.5px] flex gap-2.5",
                        span { class: "text-green font-mono text-[11px] font-semibold tracking-wide shrink-0 pt-0.5", "RESULT" }
                        {
                            let sid = info.session_id.0.to_string();
                            let html = crate::markdown::to_html_linked(&r, &super::md_linker(sid.clone()));
                            rsx! { div { class: "md text-fg", dangerous_inner_html: "{html}", onclick: move |e| super::md_click(&e, &sid, &on_intent) } }
                        }
                    }
                }
            } else {
                div { class: "border-t border-raised px-3.5 py-2.5 flex flex-col gap-2",
                    div { class: "text-[12.5px] flex gap-2.5",
                        span { class: "text-faint font-mono text-[11px] font-semibold tracking-wide shrink-0 pt-0.5", "TASK" }
                        span { class: "text-fg", "{info.task}" }
                    }
                    if let Some(c) = child {
                        for (i, r) in rows.iter().enumerate() {
                            MessageRow { key: "{c.id_at(i)}", row: *r, row_id: c.id_at(i), log: c, on_intent }
                        }
                    }
                }
            }
        }
    }
}
