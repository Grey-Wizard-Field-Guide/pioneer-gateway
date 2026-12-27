//! Viewpoint switcher bar, repo/commit pickers, desk filter chip, and canvas controls.

use dioxus::prelude::*;
use feat_roundtable::nav_types::{Viewpoint, made};

use crate::features::roundtable::state::{
    AboutView, Feed, Places, Tabs, Tool, ToolPress, Trace, go_front,
};

#[component]
pub fn ViewpointBar() -> Element {
    let tabs = use_context::<Tabs>();
    let places = use_context::<Places>();
    let feed = use_context::<Feed>();
    let front = tabs.front.read().clone();
    let tab = front
        .as_ref()
        .and_then(|k| tabs.open.read().iter().find(|t| &t.slug == k).cloned());
    let Some(tab) = tab else {
        return rsx! { div { class: "mdb-vbar" } };
    };
    let slug = tab.slug.clone();
    let project = feed.open.read().get(&slug).cloned();
    let repos: Vec<String> = project
        .as_ref()
        .map(|p| p.repos.iter().map(|r| r.name.clone()).collect())
        .unwrap_or_default();
    let repo = tab.repo.clone().or_else(|| repos.first().cloned());
    let on_map = tab.viewpoint.stem().is_some() && repo.is_some();

    rsx! {
        div { class: "mdb-vbar",
            div { class: "mdb-vps", role: "tablist",
                for (i, vp) in Viewpoint::ALL.into_iter().enumerate() {
                    button {
                        key: "{vp:?}",
                        class: if vp == tab.viewpoint { "mdb-vp mdb-vp-on" } else { "mdb-vp" },
                        role: "tab",
                        title: "{vp.label()} ({i + 1})",
                        aria_selected: vp == tab.viewpoint,
                        onclick: {
                            let places = places.clone();
                            move |_| go_front(tabs, &places, |t| t.viewpoint = vp)
                        },
                        "{vp.label()}"
                    }
                }
            }
            if repos.len() > 1 {
                label { class: "mdb-at",
                    span { class: "mdb-proj-muted", "repo: " }
                    select {
                        class: "mdb-picker mdb-picker-small",
                        aria_label: "repo",
                        onchange: {
                            let places = places.clone();
                            move |e: FormEvent| {
                                let r = e.value();
                                go_front(tabs, &places, |t| {
                                    t.repo = Some(r);
                                    t.commit = None;
                                });
                            }
                        },
                        for r in repos.clone() {
                            option { key: "{r}", value: "{r}", selected: Some(&r) == repo.as_ref(), "{r}" }
                        }
                    }
                }
            }
            if let Some(r) = repo.clone() {
                CommitPicker {
                    project: slug.clone(),
                    repo: r,
                    commit: tab.commit.clone(),
                    on_pick: {
                        let places = places.clone();
                        move |c: Option<String>| go_front(tabs, &places, |t| t.commit = c)
                    },
                }
            }
            if let Some(d) = tab.desk.clone() {
                span { class: "mdb-desk-chip", title: "opened from desk {d.piece}: its pieces lit, the rest dimmed",
                    span { class: "mdb-proj-muted", "desk: " }
                    b { "{d.name}" }
                    button {
                        class: "mdb-desk-chip-x",
                        aria_label: "take the desk filter off",
                        title: "take the desk filter off",
                        onclick: {
                            let places = places.clone();
                            move |_| go_front(tabs, &places, |t| t.desk = None)
                        },
                        "×"
                    }
                }
            }
            if on_map {
                CanvasTools {}
            }
        }
    }
}

#[component]
fn CanvasTools() -> Element {
    let tools = use_context::<ToolPress>();
    let mut trace = use_context::<Trace>().0;
    let about = use_context::<AboutView>().0;
    let mut about_open = use_signal(|| false);
    let about_now = about.read().clone();
    rsx! {
        div { class: "mdb-vbar-tools",
            button {
                class: if about_open() { "mdb-btn mdb-btn-on" } else { "mdb-btn" },
                title: "the map's title and its note",
                onclick: move |_| { let v = *about_open.peek(); about_open.set(!v); },
                "about this view"
            }
            button {
                class: if *trace.read() { "mdb-btn mdb-btn-on" } else { "mdb-btn" },
                title: "selecting a node traces its producers and consumers (t)",
                onclick: move |_| { let now = *trace.peek(); trace.set(!now); },
                if *trace.read() { "trace: on" } else { "trace: off" }
            }
            button { class: "mdb-btn", onclick: move |_| tools.press(Tool::Relayout), "re-layout" }
            button { class: "mdb-btn", title: "frame the whole map (f)", onclick: move |_| tools.press(Tool::Fit), "fit" }
        }
        if about_open() {
            div { class: "mdb-about", role: "dialog", aria_label: "about this view",
                div { class: "mdb-detail-head",
                    h3 { class: "mdb-about-title",
                        {about_now.as_ref().map(|a| a.title.clone()).unwrap_or_else(|| "the map is still loading".into())}
                    }
                    button { class: "mdb-btn mdb-close", aria_label: "close", onclick: move |_| about_open.set(false), "×" }
                }
                if let Some(n) = about_now.as_ref().and_then(|a| a.note.clone()) {
                    p { class: "mdb-about-note", "{n}" }
                }
            }
        }
    }
}

#[component]
pub fn CommitPicker(
    project: String,
    repo: String,
    commit: Option<String>,
    on_pick: EventHandler<Option<String>>,
) -> Element {
    let feed = use_context::<Feed>();
    let list = feed
        .commits
        .read()
        .get(&(project.clone(), repo.clone()))
        .cloned()
        .unwrap_or_default();
    let head = list.first().map(|c| c.short.clone());
    let offered: Vec<(String, String, String)> = made(&list)
        .into_iter()
        .map(|c| (c.sha.clone(), c.short.clone(), c.subject.clone()))
        .collect();
    let picked = commit.clone().unwrap_or_default();
    let unknown = commit
        .as_ref()
        .is_some_and(|c| !offered.iter().any(|o| &o.0 == c));
    rsx! {
        label { class: "mdb-at",
            span { class: "mdb-proj-muted", "at: " }
            select {
                class: "mdb-picker mdb-picker-small mdb-at-pick",
                aria_label: "at commit",
                onchange: move |e: FormEvent| {
                    let v = e.value();
                    on_pick.call((!v.is_empty()).then_some(v));
                },
                option { value: "", selected: commit.is_none(),
                    "head"
                    if let Some(h) = head.clone() { " · {h}" }
                }
                for (sha, short, subject) in offered {
                    option { key: "{sha}", value: "{sha}", selected: sha == picked, "{short} · {subject}" }
                }
                if unknown {
                    option { value: "{picked}", selected: true, disabled: true,
                        {format!("{} (maps not made)", &picked[..picked.len().min(7)])}
                    }
                }
            }
        }
    }
}
