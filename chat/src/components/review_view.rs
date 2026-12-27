//! Review a session's changes: every file it changed with its diff, decided one by one. Accept
//! keeps it; Reject puts the file back as it was before the agent first touched it; any file opens
//! in the person's editor.

use agent_client_protocol_schema::v1::SessionId;
use dioxus::prelude::*;
use wire::{FileDecision, Review};

use super::{AgentIcon, DiffView, FileLink};
use crate::model::ChatIntent;

#[component]
pub fn ReviewView(
    review: Review,
    title: String,
    folder_name: String,
    on_intent: EventHandler<ChatIntent>,
    /// Who changed what: each edit card's path and its sub-agent, or `None` for the
    /// supervisor, whose icon `agent` is.
    #[props(default)] changes: Vec<(String, Option<(String, &'static str)>)>,
    #[props(default)] agent: Option<(wire::AgentKind, String)>,
) -> Element {
    let mut sel = use_signal(|| 0usize);
    // File heat: the same heat as Code's and Git's, for the session's folder, while open.
    let mut heat = use_signal(|| None::<wire::FolderHeat>);
    let heat_mode = crate::heat::use_heat_mode();
    {
        let call = try_use_context::<super::widgets::GitCall>();
        let folder = review.folder.clone();
        use_future(move || {
            let call = call.clone();
            let folder = folder.clone();
            async move {
                let Some(call) = call else { return };
                if folder.is_empty() {
                    return;
                }
                loop {
                    if let Ok(h) = super::widgets::ask_within::<wire::FolderHeat>(&call, wire::GitRequest::Heat { folder: folder.clone() }, 6000).await {
                        if heat.peek().as_ref() != Some(&h) {
                            heat.set(Some(h));
                        }
                    }
                    crate::clock::sleep_ms(3000).await;
                }
            }
        });
    }
    let heat_of = heat().map(|h| crate::heat::by_abs(&h, heat_mode())).unwrap_or_default();
    let files = review.files.clone();
    let n = files.len();
    let i = sel().min(n.saturating_sub(1));
    let session_id = SessionId::new(review.session_id.clone());
    let (ta, tr) = files.iter().fold((0, 0), |(a, r), f| {
        let (x, y) = wire::diff::counts(f.before.as_deref().unwrap_or(""), f.after.as_deref().unwrap_or(""));
        (a + x, r + y)
    });
    let decided = files.iter().filter(|f| f.decision != FileDecision::Undecided).count();
    let current = files.get(i).cloned();
    let decide = {
        let session_id = session_id.clone();
        move |path: String, accept: bool| on_intent.call(ChatIntent::ReviewDecide { session_id: session_id.clone(), path, accept })
    };
    let decide_k = decide.clone();
    let cur_k = current.clone();
    let all_files = files.clone();
    let decide_all = decide.clone();
    rsx! {
        div { class: "fixed inset-0 bg-bg/70 grid place-items-center z-30",
            onclick: move |_| on_intent.call(ChatIntent::CloseReview),
            div { "data-dialog": "review", "data-display-unscaled": "yes", class: "review-view w-[1200px] max-w-[96vw] h-[82vh] flex flex-col rounded-xl border border-line2 bg-bg overflow-hidden outline-none",
                tabindex: "0",
                onmounted: move |e| async move { let _ = e.set_focus(true).await; },
                onclick: move |e| e.stop_propagation(),
                onkeydown: move |e| {
                    let path = cur_k.as_ref().map(|f| f.path.clone());
                    match e.key() {
                        Key::Escape => { e.stop_propagation(); on_intent.call(ChatIntent::CloseReview) }
                        Key::ArrowDown => { e.prevent_default(); if n > 0 { sel.set((i + 1).min(n - 1)); } }
                        Key::ArrowUp => { e.prevent_default(); sel.set(i.saturating_sub(1)); }
                        Key::Character(c) if c == "a" || c == "A" => if let Some(p) = path { decide_k(p, true) },
                        Key::Character(c) if c == "r" || c == "R" => if let Some(p) = path { decide_k(p, false) },
                        Key::Character(c) if c == "o" || c == "O" => if let Some(p) = path { on_intent.call(ChatIntent::OpenInEditor { path: p }) },
                        _ => {}
                    }
                },
                div { class: "flex items-center gap-3 h-[52px] px-5 border-b border-line",
                    AgentIcon { kind: crate::agents::reviewer(), size: 18 }
                    span { class: "text-fg-strong font-semibold text-[15px]", "Review changes" }
                    span { class: "text-faint text-[12px] truncate", "{title} · {folder_name} · {n} files" }
                    span { class: "text-green text-[12px]", "+{ta}" }
                    span { class: "text-red text-[12px]", "−{tr}" }
                    span { class: "ml-auto" }
                    button { class: "h-7 px-3 rounded-[7px] border border-red/50 bg-red/10 text-red text-[12px] cursor-pointer",
                        onclick: {
                            let all = all_files.clone(); let d = decide_all.clone();
                            move |_| for f in all.iter().filter(|f| f.decision == FileDecision::Undecided) { d(f.path.clone(), false) }
                        },
                        "Reject all"
                    }
                    button { class: "h-7 px-3 rounded-[7px] border border-green/50 bg-green/10 text-green text-[12px] cursor-pointer",
                        onclick: {
                            let all = all_files.clone(); let d = decide_all.clone();
                            move |_| for f in all.iter().filter(|f| f.decision == FileDecision::Undecided) { d(f.path.clone(), true) }
                        },
                        "Accept all"
                    }
                    span { class: "w-1" }
                    super::chat_actions::CloseX { on_close: move |_| on_intent.call(ChatIntent::CloseReview), push: String::new() }
                }
                div { class: "flex flex-1 min-h-0",
                    div { class: "w-[300px] shrink-0 border-r border-line overflow-y-auto px-2 py-3",
                        div { class: "review-heat-bar px-2 pb-2", crate::heat::HeatSwitch { mode: heat_mode } }
                        div { class: "flex px-2 pb-2 text-faint text-[11px] font-semibold tracking-widest whitespace-nowrap gap-2",
                            "CHANGED IN THIS SESSION"
                            span { class: "ml-auto", "{decided} OF {n} DECIDED" }
                        }
                        if files.is_empty() { div { class: "px-2 py-2 text-faint text-[12px]", "No file changed yet." } }
                        for (k, f) in files.iter().enumerate() {
                            {
                                let (a, r) = wire::diff::counts(f.before.as_deref().unwrap_or(""), f.after.as_deref().unwrap_or(""));
                                let (mark, mcls, note) = match f.decision {
                                    FileDecision::Accepted => ("✓", "bg-green/20 text-green", "accepted"),
                                    FileDecision::Rejected => ("✕", "bg-red/20 text-red", "rejected · restored"),
                                    FileDecision::Undecided => ("•", "bg-yellow/15 text-yellow", if f.before.is_none() { "new file · to decide" } else { "to decide" }),
                                };
                                let on = k == i;
                                let mut owners: Vec<Option<(String, &'static str)>> = Vec::new();
                                for (p, w) in changes.iter() {
                                    if super::branches::same_file(p, &f.path, &f.display) && !owners.contains(w) {
                                        owners.push(w.clone());
                                    }
                                }
                                let agent = agent.clone();
                                let hot = heat_of.get(&f.path).copied().unwrap_or(0.0);
                                let (h_lines, h_level) = crate::heat::attrs(hot);
                                rsx! {
                                    div { key: "{f.path}", "data-file": "{f.display}", "data-heat": "{h_lines}", "data-heat-level": "{h_level}",
                                        class: if on { "review-file relative flex gap-2.5 px-2 py-1.5 rounded-[7px] bg-raised shadow-[inset_2px_0_0_var(--color-blue)] cursor-pointer" } else { "review-file relative flex gap-2.5 px-2 py-1.5 rounded-[7px] cursor-pointer hover:bg-raised" },
                                        onclick: move |_| sel.set(k),
                                        crate::heat::HeatBack { lines: hot }
                                        span { class: "relative z-[1] size-4 rounded-[4px] grid place-items-center text-[10px] mt-0.5 shrink-0 {mcls}", "{mark}" }
                                        div { class: "relative z-[1] min-w-0 flex-1",
                                            div { class: if f.decision == FileDecision::Rejected { "review-name font-mono text-[12px] text-faint line-through truncate" } else { "review-name font-mono text-[12px] text-fg-strong truncate" }, "{f.display}" }
                                            div { class: "flex items-center gap-1.5 flex-wrap",
                                                span { class: "text-faint text-[11px]", "{note}" }
                                                for w in owners {
                                                    match (w, agent.clone()) {
                                                        (None, Some((kind, name))) => rsx! {
                                                            span { class: "who-changed inline-flex items-center gap-1 h-5 px-1.5 rounded-full border border-line2 text-fg-dim text-[11px]", "data-who": "supervisor",
                                                                super::AgentIcon { kind, size: 11 } "{name}"
                                                            }
                                                        },
                                                        (Some((name, colour)), _) => rsx! {
                                                            span { class: "who-changed inline-flex items-center gap-1 h-5 px-1.5 rounded-full border border-line2 text-fg-dim text-[11px]", "data-who": "{name}",
                                                                span { class: "size-2 rounded-full", style: "background: {colour}" } "{name}"
                                                            }
                                                        },
                                                        _ => rsx! {},
                                                    }
                                                }
                                            }
                                        }
                                        span { class: "relative z-[1] text-[11.5px] shrink-0", span { class: "text-green", "+{a} " } span { class: "text-red", "−{r}" } }
                                    }
                                }
                            }
                        }
                        div { class: "mt-4 mx-2 pt-3 border-t border-line text-faint text-[11px] flex flex-col gap-1.5",
                            span { span { class: "kbd", "↑" } " " span { class: "kbd", "↓" } " file" }
                            span { span { class: "kbd", "A" } " accept · " span { class: "kbd", "R" } " reject · " span { class: "kbd", "O" } " open in editor" }
                        }
                    }
                    div { class: "flex-1 min-w-0 flex flex-col",
                        if let Some(f) = current {
                            {
                                let (a, r) = wire::diff::counts(f.before.as_deref().unwrap_or(""), f.after.as_deref().unwrap_or(""));
                                let (p1, p2, p3) = (f.path.clone(), f.path.clone(), f.path.clone());
                                let (d1, d2) = (decide.clone(), decide.clone());
                                rsx! {
                                    div { class: "flex items-center gap-2.5 h-12 px-4 border-b border-line",
                                        FileLink { session_id: review.session_id.clone(), path: f.path.clone(), label: f.display.clone(),
                                            class: "font-mono text-[12.5px] text-fg-strong", on_intent }
                                        span { class: "text-green text-[12px]", "+{a}" }
                                        span { class: "text-red text-[12px]", "−{r}" }
                                        span { class: "ml-auto" }
                                        button { class: "h-7 px-2.5 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer",
                                            onclick: move |_| on_intent.call(ChatIntent::OpenInEditor { path: p1.clone() }),
                                            "Open in editor " span { class: "kbd", "O" }
                                        }
                                        button { class: "review-reject h-7 px-2.5 rounded-[7px] border border-red/50 bg-red/10 text-red text-[12px] cursor-pointer",
                                            onclick: move |_| d1(p2.clone(), false),
                                            "Reject " span { class: "kbd", "R" }
                                        }
                                        button { class: "review-accept h-7 px-2.5 rounded-[7px] border border-green/50 bg-green/10 text-green text-[12px] cursor-pointer",
                                            onclick: move |_| d2(p3.clone(), true),
                                            "Accept " span { class: "kbd", "A" }
                                        }
                                    }
                                    div { class: "flex-1 overflow-auto",
                                        DiffView { old: f.before.clone(), new: f.after.clone().unwrap_or_default(), two_columns: true }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
