//! Modals: Inspect Contract JSON, Done Stories list, and Live Doc Content Viewer.

use dioxus::prelude::*;
use super::ticket::TicketId;
use pioneer_hub_contract::StoryStage;

use crate::components::common::StoryStagePill;
use crate::components::docs::GroundsStrip;
use crate::dom;
use crate::graph::{
    doc_kind_label, doc_kind_pill_class, doc_location_text, doc_summary, format_short_date,
    version_status_label, version_status_pill_class,
};
use crate::markdown::MarkdownBody;
use crate::state::{ActiveModal, DrawerTab, HubState, JsonTab};

#[component]
pub fn ModalLayer(mut state: HubState) -> Element {
    let active = state.modal.read().clone();
    let Some(modal) = active else {
        return rsx! {};
    };

    rsx! {
        div {
            class: "modal-backdrop",
            id: "modalBackdrop",
            onclick: move |_| state.modal.set(None),
            div {
                class: "modal-box",
                id: "modalBox",
                onclick: move |ev| ev.stop_propagation(),
                match modal {
                    #[cfg(feature = "task_edit")]
                    ActiveModal::Edit(id) => rsx! { crate::edit::TaskEditor { key: "{id}", state, id: id.clone() } },
                    ActiveModal::Setup(orientation)=>rsx!{super::workflow::Setup{state,orientation}},
                    ActiveModal::Review(id)=>rsx!{super::workflow::Review{key:"{id}",state,id:id.clone()}},
                    ActiveModal::Json(tab) => rsx! { JsonModalBody { state, tab } },
                    ActiveModal::Done => rsx! { DoneModalBody { state } },
                    ActiveModal::DocViewer(doc_id) => rsx! { DocModalBody { state, doc_id } },
                }
            }
        }
    }
}

#[component]
fn JsonModalBody(mut state: HubState, tab: JsonTab) -> Element {
    let bundle = state.bundle.read();
    let copied = *state.copied_json.read();

    let payload_text = match tab {
        JsonTab::Full => serde_json::json!({
            "schema_version": bundle.schema_version,
            "generated_at": bundle.generated_at,
            "live": bundle.live,
            "projects": bundle.projects,
            "releases": bundle.releases,
            "components": bundle.components,
            "epics": bundle.epics,
            "stories": bundle.stories,
            "tasks": bundle.tasks,
            "decisions": bundle.decisions,
            "docs": bundle.docs,
            "assets": bundle.assets,
        })
        .to_string(),
        JsonTab::Epics => serde_json::to_string_pretty(&bundle.epics).unwrap_or_default(),
        JsonTab::Stories => serde_json::to_string_pretty(&bundle.stories).unwrap_or_default(),
        JsonTab::Tasks => serde_json::to_string_pretty(&bundle.tasks).unwrap_or_default(),
        JsonTab::Decisions => serde_json::to_string_pretty(&bundle.decisions).unwrap_or_default(),
        JsonTab::Components => serde_json::to_string_pretty(&bundle.components).unwrap_or_default(),
        JsonTab::Live => serde_json::to_string_pretty(&bundle.live).unwrap_or_default(),
    };

    let pretty_text = if tab == JsonTab::Full {
        serde_json::from_str::<serde_json::Value>(&payload_text)
            .and_then(|v| serde_json::to_string_pretty(&v))
            .unwrap_or(payload_text)
    } else {
        payload_text
    };

    let tabs = [
        (JsonTab::Full, "Full Snapshot".to_owned()),
        (JsonTab::Epics, format!("Epics ({})", bundle.epics.len())),
        (JsonTab::Stories, format!("Stories ({})", bundle.stories.len())),
        (JsonTab::Tasks, format!("Tasks ({})", bundle.tasks.len())),
        (JsonTab::Decisions, format!("Decisions ({})", bundle.decisions.len())),
        (JsonTab::Components, format!("Components ({})", bundle.components.len())),
        (JsonTab::Live, "Live Probes".to_owned()),
    ];

    let copy_text = pretty_text.clone();
    let summary_pill = format!(
        "{} Epics · {} Stories · {} Tasks · {} Components · {} Decisions",
        bundle.epics.len(),
        bundle.stories.len(),
        bundle.tasks.len(),
        bundle.components.len(),
        bundle.decisions.len(),
    );

    rsx! {
        div { class: "modal-head",
            div { style: "display:flex;align-items:center;gap:8px;flex-wrap:wrap;",
                strong { "pioneer-hub-contract · v{bundle.schema_version} Live Snapshot" }
                span { class: "pill mono", "{summary_pill}" }
            }
            div { style: "display:flex;gap:6px;",
                button {
                    r#type: "button",
                    class: "btn-ghost",
                    id: "btnCopyJson",
                    onclick: move |_| {
                        dom::copy_to_clipboard(&copy_text);
                        state.copied_json.set(true);
                    },
                    if copied { "Copied ✓" } else { "Copy JSON" }
                }
                button {
                    r#type: "button",
                    class: "close-btn",
                    onclick: move |_| state.modal.set(None),
                    "✕"
                }
            }
        }
        div { class: "modal-body",
            div { class: "filters-row",
                for (t_val, lbl) in tabs {
                    button {
                        key: "jt-{lbl}",
                        r#type: "button",
                        class: if tab == t_val { "filter-chip active" } else { "filter-chip" },
                        onclick: move |_| {
                            state.copied_json.set(false);
                            state.modal.set(Some(ActiveModal::Json(t_val)));
                        },
                        "{lbl}"
                    }
                }
            }
            pre { class: "json-pre", "{pretty_text}" }
        }
    }
}

#[component]
fn DoneModalBody(mut state: HubState) -> Element {
    let current_release = state.release_id.read().clone();
    let done_stories: Vec<_> = state
        .board_stories()
        .into_iter()
        .filter(|s| s.stage == StoryStage::Done)
        .collect();

    rsx! {
        div { class: "modal-head",
            strong { "Done Stories — Release {current_release} ({done_stories.len()})" }
            button {
                r#type: "button",
                class: "close-btn",
                onclick: move |_| state.modal.set(None),
                "✕"
            }
        }
        div { class: "modal-body",
            if done_stories.is_empty() {
                div { class: "card-panel", style: "color:var(--text-dim);text-align:center;padding:24px;",
                    div { style: "font-weight:600;color:var(--text);margin-bottom:4px;",
                        "0 Stories completed in {current_release} yet"
                    }
                    div { style: "font-size:12px;",
                        "The board omits the "
                        code { "Done" }
                        " column to keep active flow wide. Stories promoted past "
                        code { "Ready for Prod" }
                        " appear here."
                    }
                }
            } else {
                for s in done_stories {
                    {
                        let sid = s.id.as_str().to_owned();
                        rsx! {
                            div {
                                key: "done-{sid}",
                                class: "comp-story-item",
                                style: "margin-bottom:6px;",
                                onclick: move |_| state.open_story(sid.clone(), DrawerTab::Overview, None),
                                if cfg!(feature = "hub_copyable_ids") { TicketId { project: s.project_id.to_string(), kind: "story", id: s.id.to_string() } }
                                span { "{s.title}" }
                                StoryStagePill { stage: s.stage }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn DocModalBody(mut state: HubState, doc_id: String) -> Element {
    let content = state.active_doc_content.read().clone();
    let open_id = doc_id.clone();

    rsx! {
        div { class: "modal-head",
            div { style: "display:flex;align-items:center;gap:8px;min-width:0;flex-wrap:wrap;",
                strong { style: "overflow:hidden;text-overflow:ellipsis;",
                    match &content {
                        Some(Ok(view)) => view.doc.title.clone(),
                        _ => format!("Document: {doc_id}"),
                    }
                }
                if let Some(Ok(ref view)) = content {
                    if cfg!(feature = "hub_copyable_ids") { TicketId { key: "ref-{view.doc.project_id}-{view.doc.id}", project: view.doc.project_id.to_string(), kind: "doc", id: view.doc.id.to_string() } }
                    span { class: "pill {version_status_pill_class(view.doc.version.status)}",
                        span { class: "dot" }
                        "{version_status_label(view.doc.version.status)}"
                    }
                    span { class: "pill {doc_kind_pill_class(view.doc.kind)}",
                        "{doc_kind_label(view.doc.kind)}"
                    }
                }
            }
            div { style: "display:flex;align-items:center;gap:6px;flex-shrink:0;",
                button {
                    r#type: "button",
                    class: "btn-compact primary",
                    onclick: move |_| state.open_doc_in_reader(open_id.clone()),
                    "Open in Docs →"
                }
                button {
                    r#type: "button",
                    class: "close-btn",
                    onclick: move |_| state.modal.set(None),
                    "✕"
                }
            }
        }
        div { class: "modal-body doc-modal-body",
            match content {
                None => rsx! {
                    div { style: "padding:24px;text-align:center;color:var(--text-muted);",
                        "Loading document…"
                    }
                },
                Some(Err(err)) => rsx! {
                    div { class: "card-panel", style: "border-color:rgba(247,118,142,0.5);color:#ffb4c2;",
                        "{err}"
                    }
                },
                Some(Ok(view)) => {
                    let loc = doc_location_text(&view.doc);
                    let updated = format_short_date(&view.doc.version.updated_at);
                    let updated_by = if view.doc.version.updated_by.trim().is_empty() {
                        "unknown".to_owned()
                    } else {
                        view.doc.version.updated_by.clone()
                    };
                    let summary = doc_summary(&view.doc);
                    rsx! {
                        div { class: "doc-meta-row", style: "margin-bottom:14px;padding-bottom:10px;border-bottom:1px solid var(--border-soft);",
                            span {
                                "Updated "
                                strong { "{updated}" }
                                " by "
                                code { class: "meta-inline-code", "{updated_by}" }
                            }
                            span { class: "meta-sep", "·" }
                            span { class: "meta-path", "{loc}" }
                            if let Some(ref sup) = view.superseded_by {
                                {
                                    let sup_id = sup.as_str().to_owned();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "pill amber mono",
                                            style: "cursor:pointer;",
                                            onclick: move |_| state.open_doc_in_reader(sup_id.clone()),
                                            "Superseded → Jump to current"
                                        }
                                    }
                                }
                            }
                        }

                        if let Some(ref md) = view.content_markdown {
                            MarkdownBody {
                                state,
                                content: md.clone(),
                                id_prefix: "modal-".to_owned(),
                            }
                        } else if let Some(ref href) = view.reference_href {
                            div { class: "legacy-card", style: "margin-bottom:12px;",
                                div { class: "legacy-top",
                                    div { style: "min-width:0;flex:1;",
                                        span { class: "pill cyan", style: "margin-bottom:6px;", "Legacy Reference · :8440" }
                                        div { class: "legacy-url-pill", "{href}" }
                                    }
                                    if crate::markdown::is_safe_http_href(href) {
                                        a {
                                            class: "btn-primary-8440",
                                            href: "{href}",
                                            target: "_blank",
                                            rel: "noopener noreferrer",
                                            "Open Reference (:8440) ↗"
                                        }
                                    }
                                }
                                if let Some(ref s) = summary {
                                    p { class: "legacy-summary", "{s}" }
                                }
                            }
                        } else {
                            div { class: "card-panel", style: "color:var(--text-muted);",
                                "No markdown body stored on disk for "
                                code { "{loc}" }
                                "."
                            }
                        }

                        if !view.doc.version.grounds.is_empty() {
                            GroundsStrip { state, grounds: view.doc.version.grounds }
                        }
                    }
                }
            }
        }
    }
}
