//! Left navigation sidebar: all 6 views, live counters, API hint, and Inspect Contract JSON.

use dioxus::prelude::*;
use pioneer_hub_contract::StoryStage;

use crate::graph::is_doc_superseded_or_archived;
use crate::state::{ActiveModal, ActiveView, HubState, JsonTab};

#[component]
pub fn Sidebar(mut state: HubState) -> Element {
    let bundle = state.bundle.read();
    let stories = state.filtered_stories();
    let graph = state.graph_for_filtered();
    let active_view = *state.view.read();
    let current_release = state.release_id.read().clone();

    let board = if cfg!(feature = "hub_polish") {
        state.board_stories()
    } else {
        stories.clone()
    };
    let epic = state.board_epic.read();
    let (open_decs, blocked) = if cfg!(feature = "hub_polish") {
        let decisions = crate::attention::decisions(&bundle, &board, &current_release, &epic);
        (
            decisions.iter().filter(|d| d.is_open()).count(),
            crate::attention::blocked(&bundle, &current_release, &epic).len(),
        )
    } else {
        (bundle.decisions.iter().filter(|d| d.is_open()).count(), 0)
    };
    let on_test_count = board
        .iter()
        .filter(|s| s.stage == StoryStage::OnTest)
        .count();
    let story_ids: std::collections::HashSet<&str> =
        stories.iter().map(|s| s.id.as_str()).collect();
    let all_tasks_count = bundle
        .tasks
        .iter()
        .filter(|t| story_ids.contains(t.story_id.as_str()))
        .count();
    let comps_count = bundle.components.len();
    let active_docs_count = bundle
        .docs
        .iter()
        .filter(|d| !is_doc_superseded_or_archived(d))
        .count();
    let superseded_docs_count = bundle.docs.len().saturating_sub(active_docs_count);
    let max_wave = graph.max_wave();

    let cockpit_count = open_decs + on_test_count + blocked;
    let wave_count = if max_wave > 0 {
        format!("{max_wave}w")
    } else {
        "0".to_owned()
    };

    let nav_items = [
        (
            ActiveView::Cockpit,
            cockpit_count.to_string(),
            cockpit_count > 0,
        ),
        #[cfg(feature = "priority_ranking")]
        (ActiveView::Priorities, String::new(), false),
        (ActiveView::Waves, wave_count, false),
        (ActiveView::Releases, stories.len().to_string(), false),
        (ActiveView::Components, comps_count.to_string(), false),
        (ActiveView::Tasks, all_tasks_count.to_string(), false),
        (ActiveView::Docs, active_docs_count.to_string(), false),
    ];

    let api_endpoint = match active_view {
        ActiveView::Cockpit => "GET /api/epics + decisions".to_owned(),
        #[cfg(feature = "priority_ranking")]
        ActiveView::Priorities => "GET /api/priorities".to_owned(),
        ActiveView::Waves => "GET /api/stories?order=wave".to_owned(),
        ActiveView::Releases => format!("GET /api/releases/{current_release}"),
        ActiveView::Components => "GET /api/components".to_owned(),
        ActiveView::Tasks => format!("GET /api/tasks?release={current_release}"),
        ActiveView::Docs => format!("{active_docs_count} active · {superseded_docs_count} old"),
    };

    rsx! {
        nav { class: "sidebar", id: "sidebar",
            div { class: "nav-group-label", "Views" }
            for (nav_view, count_str, is_warn) in nav_items {
                {
                    let is_active = active_view == nav_view;
                    let cls = if is_active { "nav-item active" } else { "nav-item" };
                    let cnt_cls = if is_warn { "nav-count warn" } else { "nav-count" };
                    rsx! {
                        button {
                            key: "{nav_view.label()}",
                            r#type: "button",
                            class: "{cls}",
                            onclick: move |_| {
                                #[cfg(feature="deep_links")]
                                {
                                    if *state.nav.pending.peek(){return}
                                    state.close_drawer();
                                    state.nav.advance();
                                    state.reader_doc_loading.set(false);
                                    state.loading.set(false);
                                }
                                state.view.set(nav_view);
                            },
                            span { class: "nav-label",
                                span { class: "nav-icon", "{nav_view.icon()}" }
                                "{nav_view.label()}"
                            }
                            if !count_str.is_empty() { span { class: "{cnt_cls}", "{count_str}" } }
                        }
                    }
                }
            }
            div { class: "sidebar-footer",
                div { class: "api-hint", title: "{api_endpoint}", "{api_endpoint}" }
                button {
                    r#type: "button",
                    class: "btn-ghost",
                    id: "btnInspectJson",
                    onclick: move |_| {
                        state.copied_json.set(false);
                        state.modal.set(Some(ActiveModal::Json(JsonTab::Full)));
                    },
                    "Inspect Contract JSON"
                }
            }
        }
    }
}
