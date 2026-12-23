//! The agent's plan as a checklist, replaced whole on every update, ticking as steps finish.

use agent_client_protocol_schema::v1::PlanEntryStatus;
use dioxus::prelude::*;

use crate::model::Row;

#[component]
pub fn PlanCard(row: ReadSignal<Row>) -> Element {
    let Row::Plan { entries } = &*row.read() else { return rsx! {} };
    let total = entries.len();
    let done = entries.iter().filter(|e| e.status == PlanEntryStatus::Completed).count();
    let pct = if total == 0 { 0 } else { done * 100 / total };
    rsx! {
        div { class: "plan-card card border border-line rounded-[9px] bg-panel px-3.5 py-2.5",
            div { class: "flex items-center gap-2.5 text-[12.5px]",
                span { class: "ki size-5 rounded-[5px] grid place-items-center text-[11px] bg-card text-blue", "☰" }
                span { class: "text-fg-strong font-semibold", "Plan" }
                span { class: "plan-count ml-auto text-faint text-[11.5px]", "{done} of {total} done" }
            }
            div { class: "h-1 rounded bg-line mt-2 mb-1.5 overflow-hidden",
                div { class: "h-full bg-green", style: "width: {pct}%" }
            }
            for (i, e) in entries.iter().enumerate() {
                {
                    let (box_cls, mark, text_cls) = match e.status {
                        PlanEntryStatus::Completed => ("bg-green border-green text-bg", "✓", "line-through text-faint"),
                        PlanEntryStatus::InProgress => ("border-blue text-blue", "•", "text-fg-strong"),
                        _ => ("border-line2 text-transparent", "", "text-fg"),
                    };
                    rsx! {
                        div { key: "{i}", class: "plan-entry flex items-center gap-2.5 py-1 text-[12.5px]",
                            "data-status": "{serde_json::to_value(&e.status).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()}",
                            span { class: "size-4 rounded-[4px] border grid place-items-center text-[10px] shrink-0 {box_cls}", "{mark}" }
                            span { class: "{text_cls}", "{e.content}" }
                        }
                    }
                }
            }
        }
    }
}
