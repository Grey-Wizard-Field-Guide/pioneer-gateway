//! A sub-agent full width, read-only, with the way back to its parent.

use dioxus::prelude::*;

use super::MessageRow;
use crate::model::{ChatIntent, Row, SessionLog};

#[component]
pub fn SubagentView(log: SessionLog, parent: SessionLog, on_intent: EventHandler<ChatIntent>) -> Element {
    let entry = log.entry.read().clone();
    let parent_entry = parent.entry.read().clone();
    let parent_title = parent_entry.title.clone().unwrap_or_else(|| "New session".into());
    let parent_agent = parent_entry.agent.0.rsplit('/').next().unwrap_or("agent").to_owned();
    let rows = log.rows.read().clone();
    // The card in the parent holds the task and state.
    let card = parent
        .rows
        .read()
        .iter()
        .find_map(|r| match &*r.read() {
            Row::Subagent(s) if s.session_id == entry.session_id => Some(s.clone()),
            _ => None,
        });
    let (task, state) = card.map(|c| (c.task, c.state)).unwrap_or_default();
    let title = entry.title.clone().unwrap_or_else(|| "sub-agent".into());
    // Its own colour (turn 33), the same as in the thread and the list.
    let colour = super::branches::SUB_COLOURS[parent_entry.subagent_colour(entry.session_id.0.as_ref()).unwrap_or(0) as usize % 4];
    rsx! {
        div { class: "subagent-view flex-1 flex flex-col min-h-0 outline-none",
            tabindex: "0",
            // The keys stay here: the Open button that brought us here is gone.
            onmounted: move |e| async move { let _ = e.set_focus(true).await; },
            onkeydown: move |e| {
                if (e.key() == Key::ArrowLeft && e.modifiers().alt()) || e.key() == Key::Escape {
                    e.stop_propagation();
                    on_intent.call(ChatIntent::CloseSubagent);
                }
            },
            div { class: "h-[50px] shrink-0 flex items-center gap-2.5 px-[22px] border-b border-raised text-[13px]",
                button { class: "text-fg-dim cursor-pointer hover:text-fg-strong truncate max-w-[45%] shrink",
                    onclick: move |_| on_intent.call(ChatIntent::CloseSubagent),
                    "← {parent_title}"
                }
                span { class: "text-ghost", "/" }
                span { class: "sub-colour size-2.5 rounded-full shrink-0", style: "background: {colour}" }
                span { class: "text-fg-strong font-semibold whitespace-nowrap", style: "color: {colour}", "{title}" }
                span { class: "px-2 h-5 rounded-full border text-[11px] grid place-items-center whitespace-nowrap shrink-0", style: "border-color: {colour}; color: {colour}", "read-only" }
                span { class: "text-faint text-[11.5px] whitespace-nowrap", "sub-agent of {parent_agent}" }
                span { class: "ml-auto text-[11.5px]",
                    if state == "running" { span { class: "text-blue", "● working" } } else { span { class: "text-faint", "done" } }
                }
            }
            div { class: "flex-1 min-h-0 overflow-y-auto",
                div { class: "w-[860px] max-w-full mx-auto flex flex-col gap-[9px] py-4",
                    div { class: "max-w-[680px] bg-subtask border rounded-[12px] px-[13px] py-[9px]", style: "border-color: {colour}",
                        div { class: "text-purple text-[11.5px] font-semibold mb-0.5", "{parent_agent}" }
                        div { class: "text-fg-strong whitespace-pre-wrap", "{task}" }
                    }
                    WhoRows { rows: rows.clone(), log, name: title.clone(), colour, on_intent }
                }
            }
            div { class: "shrink-0 flex justify-center py-2.5 border-t border-raised",
                button { class: "h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12.5px] cursor-pointer",
                    onclick: move |_| on_intent.call(ChatIntent::CloseSubagent),
                    "← Back to {parent_agent} "
                    span { class: "kbd", "Alt ←" }
                }
            }
        }
    }
}

/// The sub-agent's rows, each with its name and colour.
#[component]
fn WhoRows(rows: Vec<Signal<Row>>, log: SessionLog, name: String, colour: &'static str, on_intent: EventHandler<ChatIntent>) -> Element {
    use_context_provider(|| super::branches::WhoCtx { name: name.clone(), colour });
    rsx! {
        for (i, r) in rows.iter().enumerate() {
            MessageRow { key: "{log.id_at(i)}", row: *r, row_id: log.id_at(i), log, on_intent }
        }
    }
}
