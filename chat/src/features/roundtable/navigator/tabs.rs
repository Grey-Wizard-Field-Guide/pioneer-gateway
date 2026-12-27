//! Project tab bar with status dots, close buttons, closed-project re-opener, semantic search,
//! and the Project Card toggle.

use dioxus::prelude::*;
use feat_roundtable::nav_types::{Dot, Summary, dot};

use super::search::Search;
use crate::features::roundtable::state::{
    CardOpen, Feed, PaneConfig, Places, Tab, Tabs, ask_project, close_tab, go,
};

#[component]
pub fn TabBar() -> Element {
    let tabs = use_context::<Tabs>();
    let feed = use_context::<Feed>();
    let mut card = use_context::<CardOpen>().0;
    let mut menu = use_signal(|| false);
    let front = tabs.front.read().clone();
    let open = tabs.open.read().clone();
    rsx! {
        nav { class: "mdb-tabbar",
            div { class: "mdb-tabs", role: "tablist",
                for t in open {
                    {
                        let slug = t.slug.clone();
                        let name = feed
                            .projects
                            .read()
                            .iter()
                            .find(|s| s.slug == slug)
                            .map(|s| s.name.clone())
                            .unwrap_or_else(|| slug.clone());
                        let p = feed.open.read().get(&slug).cloned();
                        let repo = t
                            .repo
                            .clone()
                            .or_else(|| p.as_ref().and_then(|p| p.repos.first()).map(|r| r.name.clone()));
                        let making = repo.is_some_and(|r| {
                            feed.commits
                                .read()
                                .get(&(slug.clone(), r))
                                .is_some_and(|cs| {
                                    cs.iter()
                                        .any(|c| c.job.as_ref().is_some_and(|j| j.state == "running"))
                                })
                        });
                        let d = match p.as_ref().map(dot).unwrap_or(Dot::Idle) {
                            Dot::Idle if making => Dot::Working,
                            d => d,
                        };
                        rsx! {
                            TabButton {
                                key: "{slug}",
                                slug: slug.clone(),
                                name,
                                dot: d,
                                front: front.as_deref() == Some(slug.as_str()),
                            }
                        }
                    }
                }
                div { class: "mdb-new",
                    button {
                        class: if menu() { "mdb-btn mdb-plus mdb-btn-on" } else { "mdb-btn mdb-plus" },
                        title: "reopen a closed project",
                        aria_label: "open project tab",
                        onclick: move |_| { let v = *menu.peek(); menu.set(!v); },
                        "+"
                    }
                    if menu() {
                        ReopenMenu { on_close: move |_| menu.set(false) }
                    }
                }
            }
            div { class: "mdb-tabbar-right",
                if let Some(slug) = front {
                    Search { key: "{slug}", project: slug.clone() }
                    button {
                        class: if card() { "mdb-btn mdb-btn-on mdb-card-btn" } else { "mdb-btn mdb-card-btn" },
                        onclick: move |_| { let v = *card.peek(); card.set(!v); },
                        "the project's card"
                    }
                }
            }
        }
    }
}

#[component]
fn TabButton(slug: String, name: String, dot: Dot, front: bool) -> Element {
    let tabs = use_context::<Tabs>();
    let places = use_context::<Places>();
    let s2 = slug.clone();
    let p2 = places.clone();
    rsx! {
        div {
            class: if front { "mdb-tab mdb-tab-front" } else { "mdb-tab" },
            role: "tab",
            aria_selected: front,
            onclick: move |_| {
                let s = slug.clone();
                go(tabs, &places, |_, f| *f = Some(s));
            },
            span { class: dot.class(), title: dot.words() }
            span { class: "mdb-tab-name", "{name}" }
            button {
                class: "mdb-tab-close",
                aria_label: "close the tab {name}",
                title: "close the tab (the project is kept)",
                onclick: move |e| {
                    e.stop_propagation();
                    close_tab(tabs, &p2, &s2);
                },
                "×"
            }
        }
    }
}

#[component]
fn ReopenMenu(on_close: EventHandler<()>) -> Element {
    let feed = use_context::<Feed>();
    let tabs = use_context::<Tabs>();
    let places = use_context::<Places>();
    let cfg = use_context::<PaneConfig>();
    let open_slugs: Vec<String> = tabs.open.read().iter().map(|t| t.slug.clone()).collect();
    let closed: Vec<Summary> = feed
        .projects
        .read()
        .iter()
        .filter(|s| !open_slugs.contains(&s.slug))
        .cloned()
        .collect();

    let open_tab = move |slug: String| {
        let vp = cfg.0.peek().initial_viewpoint();
        go(tabs, &places, |open, front| {
            if !open.iter().any(|t| t.slug == slug) {
                open.push(Tab::new(&slug, vp));
            }
            *front = Some(slug.clone());
        });
        ask_project(feed, slug, None);
        on_close.call(());
    };

    rsx! {
        div { class: "mdb-newmenu", role: "menu",
            h4 { class: "mdb-proj-head", "closed projects" }
            if closed.is_empty() {
                p { class: "mdb-empty", "Every indexed project is already open." }
            }
            for s in closed {
                button {
                    key: "{s.slug}",
                    class: "mdb-proj-item",
                    onclick: {
                        let o = open_tab.clone();
                        let slug = s.slug.clone();
                        move |_| o(slug.clone())
                    },
                    span { "{s.name}" }
                    span { class: "mdb-proj-muted", "{s.folders.len()} folder" if s.folders.len() != 1 { "s" } }
                }
            }
            p { class: "mdb-empty", "Adding or removing projects is managed on the local map service." }
        }
    }
}
