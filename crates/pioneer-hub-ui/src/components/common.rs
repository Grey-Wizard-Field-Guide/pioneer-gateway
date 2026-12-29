//! Shared UI primitives: clickable R# cross-references, stage pills,
//! decision brief cards, and Story cards with traffic-light dependency tracing.

use std::collections::HashSet;

use dioxus::prelude::*;
use super::ticket::TicketId;
use pioneer_hub_contract::{Decision, Story, StoryStage, TaskStage};

use crate::graph::{
    StoryGraph, TextSeg, TurnKind, component_short, decision_story_id, decision_turn_kind,
    epic_color, epic_short, format_grounds, split_ref_segments, stage_pill_class,
    story_card_readiness, story_rank_word, task_stage_pill_class, truncate_chars,
};
use crate::state::{ActiveView, DrawerTab, HubState, ReaderItem};

/// Render plain text with inline clickable `R#` cross-reference pills & hover tooltips.
#[component]
pub fn RefText(state: HubState, text: String) -> Element {
    let ref_map = state.ref_map();
    let segments = split_ref_segments(&text);

    rsx! {
        for (idx, seg) in segments.into_iter().enumerate() {
            match seg {
                TextSeg::Plain(s) => rsx! {
                    span { key: "p-{idx}", "{s}" }
                },
                TextSeg::Ref(code) => {
                    let key = code.to_ascii_uppercase();
                    if let Some(entry) = ref_map.get(&key) {
                        let tip = entry.tooltip();
                        let click_code = entry.ref_code.clone();
                        rsx! {
                            button {
                                key: "r-{idx}",
                                r#type: "button",
                                class: "ref-pill",
                                "data-open-ref": "{click_code}",
                                title: "{tip}",
                                onclick: move |ev| {
                                    ev.stop_propagation();
                                    state.open_ref(&click_code);
                                },
                                "{code}"
                            }
                        }
                    } else {
                        rsx! {
                            span { key: "u-{idx}", "{code}" }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn StoryStagePill(stage: StoryStage) -> Element {
    let cls = stage_pill_class(stage);
    let label = stage.label();
    rsx! {
        span { class: "pill {cls}", "{label}" }
    }
}

#[component]
pub fn TaskStagePill(stage: TaskStage) -> Element {
    let cls = task_stage_pill_class(stage);
    let label = stage.label();
    rsx! {
        span { class: "pill {cls}", "{label}" }
    }
}

#[component]
pub fn DecisionBriefCard(state: HubState, decision: Decision) -> Element {
    let bundle = state.bundle.read();
    let turn_kind = decision_turn_kind(&decision, &bundle);
    let story = decision_story_id(&decision)
        .and_then(|sid| bundle.stories.iter().find(|s| s.id.as_str() == sid))
        .cloned();
    let grounds_str = format_grounds(&decision.version.grounds);
    let is_resolved = decision.chosen.is_some();
    let card_cls = if is_resolved {
        "brief-card resolved"
    } else {
        "brief-card"
    };
    let kind_cls = match turn_kind {
        TurnKind::Go => "cyan",
        TurnKind::Decide => "amber",
    };
    let kind_lbl = match turn_kind {
        TurnKind::Go => "Owner Go",
        TurnKind::Decide => "Decision",
    };
    let lean = decision
        .recommendation
        .clone()
        .unwrap_or_else(|| "—".to_owned());
    let dec_id = decision.id.as_str().to_owned();
    let saving = *state.saving.read();

    rsx! {
        div { class: "{card_cls}",
            if cfg!(feature = "hub_copyable_ids") { TicketId { key: "ref-{decision.project_id}-{decision.id}", project: decision.project_id.to_string(), kind: "decision", id: decision.id.to_string() } }
            div { class: "brief-meta",
                div { style: "display:flex;gap:5px;align-items:center;",
                    if let Some(ref sr) = decision.source_ref {
                        RefText { state, text: sr.clone() }
                    } else {
                        span { class: "pill mono", "{decision.id}" }
                    }
                    span { class: "pill {kind_cls}", "{kind_lbl}" }
                }
                if is_resolved {
                    span { class: "pill green", "✓ Ruled" }
                } else {
                    span { class: "pill amber", "Needs You" }
                }
            }
            div { class: "brief-q",
                RefText { state, text: decision.title.clone() }
            }
            if !decision.at_stake.is_empty() {
                div { class: "brief-row",
                    strong { "Stakes" }
                    RefText { state, text: decision.at_stake.clone() }
                }
            }
            div { class: "brief-lean",
                strong { "Lean: " }
                RefText { state, text: lean }
            }
            if !decision.options.is_empty() {
                div { class: "brief-opts",
                    for opt in decision.options.iter() {
                        {
                            let chosen_match = decision.chosen.as_deref() == Some(opt.key.as_str())
                                || decision.chosen.as_deref() == Some(opt.label.as_str());
                            let opt_cls = if chosen_match { "btn-opt chosen" } else { "btn-opt" };
                            let prefix = if chosen_match { "✓ " } else { "" };
                            let click_dec_id = dec_id.clone();
                            let next_choice = if chosen_match {
                                None
                            } else {
                                Some(opt.key.clone())
                            };
                            let tip = if chosen_match {
                                format!("{} (click to re-open)", opt.detail)
                            } else if opt.detail.is_empty() {
                                format!("Choose '{}'", opt.label)
                            } else {
                                opt.detail.clone()
                            };
                            rsx! {
                                button {
                                    key: "{opt.key}",
                                    r#type: "button",
                                    class: "{opt_cls}",
                                    "data-choose-dec": "{dec_id}",
                                    disabled: saving,
                                    title: "{tip}",
                                    onclick: move |ev| {
                                        ev.stop_propagation();
                                        state.resolve_decision(click_dec_id.clone(), next_choice.clone());
                                    },
                                    "{prefix}{opt.label}"
                                }
                            }
                        }
                    }
                }
            } else {
                div { class: "brief-opts",
                    if let Some(ref chosen_val) = decision.chosen {
                        {
                            let reopen_id = dec_id.clone();
                            let chosen_short = truncate_chars(chosen_val, 52);
                            rsx! {
                                span { class: "btn-opt chosen", style: "cursor:default;", "✓ {chosen_short}" }
                                button {
                                    r#type: "button",
                                    class: "btn-opt",
                                    "data-choose-dec": "{dec_id}",
                                    disabled: saving,
                                    title: "Re-open this decision",
                                    onclick: move |ev| {
                                        ev.stop_propagation();
                                        state.resolve_decision(reopen_id.clone(), None);
                                    },
                                    "↺ Re-open"
                                }
                            }
                        }
                    } else {
                        {
                            let approve_id = dec_id.clone();
                            let rec_choice = decision
                                .recommendation
                                .clone()
                                .filter(|r| !r.trim().is_empty())
                                .unwrap_or_else(|| "approved".to_owned());
                            let approve_lbl = match turn_kind {
                                TurnKind::Go => "✓ Approve Go",
                                TurnKind::Decide => "✓ Approve Recommendation",
                            };
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "btn-opt",
                                    "data-choose-dec": "{dec_id}",
                                    disabled: saving,
                                    title: "Record decision via POST /api/decisions/{dec_id}/resolve",
                                    onclick: move |ev| {
                                        ev.stop_propagation();
                                        state.resolve_decision(approve_id.clone(), Some(rec_choice.clone()));
                                    },
                                    "{approve_lbl}"
                                }
                            }
                        }
                    }
                }
            }
            div { class: "brief-grounds",
                span {
                    strong { "Grounds: " }
                    code { style: "font-family:var(--mono);font-size:10.5px;", "{grounds_str}" }
                }
                if let Some(st) = story {
                    {
                        let sid = st.id.as_str().to_owned();
                        let short_title = truncate_chars(&st.title, 32);
                        let in_docs = *state.view.read() == ActiveView::Docs
                            && state.modal.read().is_none();
                        let already_on_story = in_docs
                            && matches!(
                                state.reader_item.read().as_ref(),
                                Some(ReaderItem::Story(cur)) if cur == &sid
                            );
                        if !already_on_story {
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "link-inline",
                                    "data-open-story": "{sid}",
                                    onclick: move |ev| {
                                        ev.stop_propagation();
                                        if in_docs {
                                            state.select_reader_item(ReaderItem::Story(sid.clone()));
                                        } else {
                                            state.open_story(sid.clone(), DrawerTab::Overview, None);
                                        }
                                    },
                                    "Story: {short_title} →"
                                }
                            }
                        } else {
                            rsx! {}
                        }
                    }
                }
            }
        }
    }
}

/// Kanban / Waves Story card.
///
/// Rules strictly enforced:
/// - ZERO feature flags and ZERO estimates/sizes on board cards.
/// - `Try this → open` badge strictly on `On Test` cards.
/// - Red `Blocked by:` banner on blocked cards.
/// - Glowing 2px red border (`#ff4d4d`) on critical-path cards ONLY.
/// - Traffic-light dependency tracing: Yellow (`#e0af68`) = waits on, Green (`#9ece6a`) = unblocks.
#[component]
pub fn StoryCard(
    mut state: HubState,
    story: Story,
    graph: StoryGraph,
    #[props(default = false)] show_after_names: bool,
    #[props(default = None)] col_rank: Option<usize>,
    #[props(default = false)] is_top_pick: bool,
    #[props(default = false)] muted_blocked: bool,
) -> Element {
    let bundle = state.bundle.read();
    let epic = bundle
        .epics
        .iter()
        .find(|ev| ev.epic.id == story.epic_id)
        .map(|ev| ev.epic.clone());
    let epic_col = epic
        .as_ref()
        .map(epic_color)
        .unwrap_or_else(|| "#7aa2f7".to_owned());
    let epic_lbl = epic
        .as_ref()
        .map(epic_short)
        .unwrap_or_else(|| story.epic_id.as_str().to_owned());

    let tasks: Vec<_> = bundle
        .tasks
        .iter()
        .filter(|t| t.story_id == story.id)
        .collect();
    let done_tasks = tasks.iter().filter(|t| t.stage.is_done()).count();
    let doing_tasks = tasks
        .iter()
        .filter(|t| t.stage == TaskStage::Doing)
        .count();

    let sid = story.id.as_str().to_owned();
    let pred_ids = graph.preds_of(&sid).to_vec();
    let dep_ids = graph.deps_of(&sid).to_vec();
    let is_crit = graph.is_critical(&sid);

    let trace_id = state.active_trace_story_id();
    let mut trace_cls = "";
    let mut trace_badge: Option<(&'static str, &'static str)> = None;
    if let Some(ref tid) = trace_id {
        let ancestors = graph.ancestors(tid);
        let direct_deps: HashSet<&str> = graph.deps_of(tid).iter().map(String::as_str).collect();
        if tid == &sid {
            trace_cls = "trace-selected";
            trace_badge = Some(("sel", "Focused"));
        } else if ancestors.contains(&sid) {
            trace_cls = "trace-pred";
            trace_badge = Some(("pred", "← Waits on"));
        } else if direct_deps.contains(sid.as_str()) {
            trace_cls = "trace-dep";
            trace_badge = Some(("dep", "Unblocks →"));
        } else {
            trace_cls = "trace-dimmed";
        }
    }

    let crit_cls = if is_crit { "critical-path" } else { "" };
    let top_pick_cls = if is_top_pick { "top-pick" } else { "" };
    let blocked_muted_cls = if muted_blocked { "card-blocked-muted" } else { "" };
    let readiness = story_card_readiness(&sid, &bundle.docs, tasks.len());
    let moscow_cls = if story.stage == StoryStage::Proposed {
        "must-prop"
    } else {
        "must-ruled"
    };
    let rank_word = story_rank_word(&story);

    let comp_labels: Vec<String> = story
        .component_ids
        .iter()
        .map(|cid| {
            bundle
                .components
                .iter()
                .find(|cv| &cv.component.id == cid)
                .map(|cv| component_short(&cv.component))
                .unwrap_or_else(|| cid.as_str().to_owned())
        })
        .collect();

    let after_links: Vec<(String, String, String)> = if show_after_names {
        pred_ids
            .iter()
            .map(|pid| {
                let ps = bundle.stories.iter().find(|s| s.id.as_str() == pid);
                let label = ps
                    .map(|s| s.title.split_whitespace().take(4).collect::<Vec<_>>().join(" "))
                    .unwrap_or_else(|| pid.clone());
                let tip = ps
                    .map(|s| format!("Jump to {} ({})", s.title, s.stage.label()))
                    .unwrap_or_else(|| pid.clone());
                (pid.clone(), label, tip)
            })
            .collect()
    } else {
        Vec::new()
    };

    let active_suffix = if doing_tasks > 0 {
        format!(" · {doing_tasks} active")
    } else {
        String::new()
    };
    let task_prog_text = format!("{done_tasks}/{} tasks{active_suffix}", tasks.len());

    let click_sid = sid.clone();
    let hover_sid = sid.clone();
    let leave_sid = sid.clone();

    rsx! {
        article {
            class: "story-card {top_pick_cls} {crit_cls} {blocked_muted_cls} {trace_cls}",
            "data-story-card": "{sid}",
            onclick: move |_| {
                state.open_story(click_sid.clone(), DrawerTab::Overview, None);
            },
            onmouseenter: move |_| {
                if state.selected_story_id.read().is_none() {
                    state.hovered_story_id.set(Some(hover_sid.clone()));
                }
            },
            onmouseleave: move |_| {
                if state.selected_story_id.read().is_none()
                    && state.hovered_story_id.read().as_deref() == Some(leave_sid.as_str())
                {
                    state.hovered_story_id.set(None);
                }
            },
            if let Some((tag_cls, tag_lbl)) = trace_badge {
                span { class: "trace-tag {tag_cls}", "{tag_lbl}" }
            }
            div { class: "card-top",
                div { class: "card-top-left",
                    if let Some(rank_n) = col_rank {
                        span {
                            class: if is_top_pick { "rank-badge top-pick" } else { "rank-badge" },
                            title: if is_top_pick { "Top unblocked priority in column" } else { "Column priority rank" },
                            "#{rank_n}"
                        }
                    }
                    span {
                        class: "epic-pill",
                        style: "color:{epic_col};background:{epic_col}18;border-color:{epic_col}44;",
                        "{epic_lbl}"
                    }
                }
                span { class: "moscow-word {moscow_cls}", "{rank_word}" }
            }
            div { class: "card-title", title: "{story.title}", "{story.title}" }
            if cfg!(feature = "hub_copyable_ids") { TicketId { key: "ref-{story.project_id}-{story.id}", project: story.project_id.to_string(), kind: "story", id: story.id.to_string() } }
            div { class: "card-readiness-row",
                if let Some(label)=bundle.workflow_status(story.id.as_str()){
                    span { class:"readiness-pill", "{label}" }
                } else {span { class: "readiness-pill {readiness.css_class}", "{readiness.label}" }}
            }
            if let Some(ref reason) = story.blocked_reason {
                div { class: "card-blocked",
                    "Blocked by: "
                    span {
                        RefText { state, text: reason.clone() }
                    }
                }
            }
            if story.stage == StoryStage::OnTest {
                div { class: "card-try-badge", "Try this → open" }
            }
            if !bundle.clarity() && show_after_names && !after_links.is_empty() {
                div { class: "wave-after",
                    span { "after:" }
                    for (idx, (pid, label, tip)) in after_links.into_iter().enumerate() {
                        span { key: "aft-{pid}", style: "display:inline-flex;align-items:center;gap:4px;",
                            if idx > 0 {
                                span { class: "wave-after-sep", "·" }
                            }
                            button {
                                r#type: "button",
                                class: "wave-after-link",
                                "data-open-story": "{pid}",
                                title: "{tip}",
                                onclick: move |ev| {
                                    ev.stop_propagation();
                                    state.open_story(pid.clone(), DrawerTab::Overview, None);
                                },
                                "{label}"
                            }
                        }
                    }
                }
            } else if !bundle.clarity() && (!pred_ids.is_empty() || !dep_ids.is_empty()) {
                div { class: "card-deps",
                    if !pred_ids.is_empty() {
                        span { class: "dep-w", "waits on {pred_ids.len()}" }
                    }
                    if !pred_ids.is_empty() && !dep_ids.is_empty() {
                        span { "·" }
                    }
                    if !dep_ids.is_empty() {
                        span { class: "dep-u", "unblocks {dep_ids.len()}" }
                    }
                }
            }
            div { class: "card-foot",
                span { class: "task-prog", "{task_prog_text}" }
                div { class: "comp-tags",
                    for (idx, clbl) in comp_labels.into_iter().enumerate() {
                        span { key: "c-{idx}", class: "comp-tag", "{clbl}" }
                    }
                }
            }
        }
    }
}
