//! Semantic search ("search by meaning") in the tab bar for the active project.

use dioxus::prelude::*;
use feat_roundtable::nav_types::{Found, ViewPlace, viewpoint_of};

use crate::features::roundtable::{
    api,
    state::{Feed, Places, SearchOpen, Tabs, go},
};

#[component]
pub fn Search(project: String) -> Element {
    let feed = use_context::<Feed>();
    let tabs = use_context::<Tabs>();
    let places = use_context::<Places>();
    let mut search_open = use_context::<SearchOpen>().0;
    let mut question = use_signal(String::new);
    let mut found = use_signal(|| None::<Result<Found, String>>);
    let mut searching = use_signal(|| false);

    // Sync local dropdown visibility with pane Escape handler.
    use_effect(move || {
        if !*search_open.read() && found.peek().is_some() {
            found.set(None);
        }
    });

    let name = feed
        .projects
        .read()
        .iter()
        .find(|s| s.slug == project)
        .map(|s| s.name.clone())
        .unwrap_or_else(|| project.clone());

    let search = {
        let project = project.clone();
        move || {
            let q = question.peek().trim().to_string();
            if q.is_empty() || *searching.peek() {
                return;
            }
            searching.set(true);
            let project = project.clone();
            spawn(async move {
                let got = api::search_project(&project, &q)
                    .await
                    .map_err(|e| e.display_line());
                found.set(Some(got));
                search_open.set(true);
                searching.set(false);
            });
        }
    };

    let open = {
        let (project, places) = (project.clone(), places.clone());
        move |(view, node): (String, String)| {
            let Some(vp) = viewpoint_of(&view) else { return };
            let slug = project.clone();
            go(tabs, &places, |open, front| {
                if let Some(t) = open.iter_mut().find(|t| t.slug == slug) {
                    t.viewpoint = vp;
                    t.commit = None;
                }
                *front = Some(slug.clone());
            });
            let Some(tab) = tabs.open.peek().iter().find(|t| t.slug == project).cloned() else {
                return;
            };
            let mut place = places.get(&tab, vp);
            place.set(ViewPlace {
                selected: Some(node),
                viewport: None,
                reveal: true,
            });
            let mut mounts = places.mounts;
            let n = *mounts.peek();
            mounts.set(n + 1);
            found.set(None);
            search_open.set(false);
        }
    };

    rsx! {
        div { class: "mdb-search",
            input {
                class: "mdb-input mdb-search-input",
                r#type: "search",
                aria_label: "search {name} by meaning",
                placeholder: "search {name} by meaning...",
                value: "{question}",
                oninput: move |e| question.set(e.value()),
                onkeydown: {
                    let mut search = search.clone();
                    move |e: KeyboardEvent| match e.key() {
                        Key::Enter => search(),
                        Key::Escape => {
                            if found.peek().is_some() {
                                e.stop_propagation();
                                found.set(None);
                                search_open.set(false);
                            }
                        }
                        _ => {}
                    }
                },
            }
            if searching() {
                span { class: "mdb-proj-muted mdb-search-busy", "searching..." }
            }
            if let Some(f) = found.read().clone() {
                div { class: "mdb-search-results", role: "listbox",
                    div { class: "mdb-detail-head",
                        match &f {
                            Ok(f) => rsx! { p { class: "mdb-proj-muted", "the {f.results.len()} nearest of {f.searched} things to \"{f.question}\"" } },
                            Err(e) => rsx! { p { class: "mdb-proj-bad", "search: {e}" } },
                        }
                        button {
                            class: "mdb-btn mdb-close",
                            aria_label: "close",
                            onclick: move |_| { found.set(None); search_open.set(false); },
                            "×"
                        }
                    }
                    if let Ok(f) = f {
                        ol { class: "mdb-proj-hits",
                            for h in f.results.clone() {
                                li { key: "{h.id}",
                                    button {
                                        class: "mdb-proj-hit",
                                        title: "{h.text}",
                                        disabled: h.map.is_none() || h.view.as_deref().and_then(viewpoint_of).is_none(),
                                        onclick: {
                                            let (v, id) = (h.view.clone(), h.map_node.clone());
                                            let mut open = open.clone();
                                            move |_| {
                                                if let (Some(v), Some(id)) = (v.clone(), id.clone()) {
                                                    open((v, id));
                                                }
                                            }
                                        },
                                        span { class: "mdb-proj-hit-title", "{h.title}" }
                                        span { class: "mdb-proj-hit-kind", "{h.kind}" }
                                        span { class: "mdb-proj-muted mdb-proj-hit-where",
                                            match h.view.clone() {
                                                Some(v) => format!("on the {v}"),
                                                None => "not on a map".to_string(),
                                            }
                                            if h.alike > 0 { " · and {h.alike} more like it" }
                                        }
                                        span { class: "mdb-proj-muted mdb-proj-hit-score", "{h.score:.2}" }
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
