//! Project Card modal contained inside the pane root (`position: absolute; inset: 0`).
//!
//! Watched Folders are strictly read-only (no add/remove folder, no project rename/delete).
//! Opt-in `generate` / `generate again` and `flush` actions are gated by `allow_writes` in
//! Settings -> Advanced -> Prototypes -> 2D Map Debugger & Round Table.

use dioxus::prelude::*;
use feat_roundtable::nav_types::{Door, Repo, Viewpoint};
use serde_json::Value;

use crate::features::roundtable::{
    api,
    state::{CardOpen, Feed, PaneConfig, Places, Tabs, go_front},
};

const DOOR_LEVELS: [(&str, &str); 3] = [
    ("between programs", "the API, the stream, files handed over"),
    ("between desks", "data shared from one crate to another"),
    ("inside one desk", "a crate passing values to its own parts"),
];

const VIEWS: [(&str, Viewpoint); 3] = [
    ("systemview", Viewpoint::SystemView),
    ("entities", Viewpoint::EntityView),
    ("grid", Viewpoint::Grid),
];

#[component]
pub fn ProjectCard(project: String, on_close: EventHandler<()>) -> Element {
    let feed = use_context::<Feed>();
    let cfg = use_context::<PaneConfig>();
    let allow_writes = cfg.0.read().allow_writes;
    let mut error = use_signal(|| None::<String>);
    let mut flushed = use_signal(|| None::<String>);
    let mut show_breaks = use_signal(|| false);
    let mut show_inside = use_signal(|| false);

    let generate = move |(slug, name): (String, String)| {
        spawn(async move {
            match api::trigger_generate(&slug, &name).await {
                Ok(_) => error.set(None),
                Err(e) => error.set(Some(e.display_line())),
            }
        });
    };

    let slug = project.clone();
    let flush = move |_| {
        let slug = slug.clone();
        spawn(async move {
            match api::trigger_flush(&slug).await {
                Ok(text) => {
                    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                    let why = v["why kept"]
                        .as_object()
                        .map(|m| {
                            m.iter()
                                .map(|(k, n)| format!("{n}: {k}"))
                                .collect::<Vec<_>>()
                                .join("; ")
                        })
                        .unwrap_or_default();
                    flushed.set(Some(format!(
                        "moved home {}, kept in buffer {}{}",
                        v["moved"],
                        v["kept"],
                        if why.is_empty() {
                            String::new()
                        } else {
                            format!(" ({why})")
                        }
                    )));
                    error.set(None);
                }
                Err(e) => error.set(Some(e.display_line())),
            }
        });
    };

    let p = feed.open.read().get(&project).cloned();
    let body = match p {
        None => rsx! { p { class: "mdb-empty", "Loading project details for {project}..." } },
        Some(p) => {
            let s = p.store.clone().unwrap_or_default();
            rsx! {
                div { class: "mdb-card-head",
                    div { class: "mdb-card-title",
                        h2 { "{p.name}" }
                        span { class: "mdb-proj-muted", "project:{p.slug}" }
                    }
                    div { class: "mdb-card-actions",
                        button {
                            class: "mdb-btn mdb-close",
                            aria_label: "close the card",
                            title: "close (Escape)",
                            onclick: move |_| on_close.call(()),
                            "×"
                        }
                    }
                }
                if let Some(e) = error.read().clone() {
                    div { class: "mdb-proj-error", role: "alert", "{e}" }
                }
                div { class: "mdb-card-cols",
                    div { class: "mdb-card-col",
                        h4 { class: "mdb-proj-head", "watched folders (read-only)" }
                        if p.folders.is_empty() {
                            p { class: "mdb-empty", "No watched folders reported by the local map service." }
                        }
                        for f in p.folders.clone() {
                            div { key: "{f}", class: "mdb-proj-row mdb-proj-line",
                                code { class: "mdb-proj-path", "{f}" }
                            }
                        }

                        h4 { class: "mdb-proj-head", "repos found" }
                        if p.repos.is_empty() {
                            p { class: "mdb-empty", "No git repos in the watched folders." }
                        }
                        for r in p.repos.clone() {
                            RepoCard {
                                key: "{r.path}",
                                project: p.slug.clone(),
                                repo: r,
                                allow_writes,
                                on_generate: generate,
                            }
                        }

                        h4 { class: "mdb-proj-head", "the store" }
                        dl { class: "mdb-proj-counts",
                            dt { "nodes" } dd { "{s.nodes}" }
                            dt { "links" } dd { "{s.edges}" }
                            dt { "assets" } dd { "{s.assets}" }
                            dt { "embedded" } dd { "{s.embedded} of {s.nodes}" }
                            dt { "in the buffer" } dd { "{s.buffer} instances" }
                            dt { "home" } dd { {s.home.iter().map(|(t, n)| format!("{t} {n}")).collect::<Vec<_>>().join(" · ")} }
                            dt { "not ready for flush" } dd { "{s.not_ready}" }
                            dt { "deleted, kept as history" } dd { "{s.destroyed}" }
                            dt { "rule breaks" } dd { class: if s.breaks > 0 { "mdb-proj-bad" } else { "" }, "{s.breaks}" }
                        }
                        if s.breaks > 0 {
                            button {
                                class: "mdb-btn mdb-btn-small",
                                onclick: move |_| { let v = *show_breaks.peek(); show_breaks.set(!v); },
                                if show_breaks() { "hide the rule breaks" } else { "show the rule breaks" }
                            }
                            if show_breaks() {
                                ul { class: "mdb-proj-breaks",
                                    for (i, b) in s.first_breaks.iter().enumerate() {
                                        li { key: "{i}", "{b}" }
                                    }
                                }
                            }
                        }
                        div { class: "mdb-proj-row",
                            button {
                                class: "mdb-btn",
                                disabled: !allow_writes,
                                title: if allow_writes {
                                    "move ready instances home; the rest stay in the buffer"
                                } else {
                                    "Enable 'Allow map rebuilds and flush' in Settings -> Advanced -> Prototypes -> 2D Map Debugger & Round Table"
                                },
                                onclick: flush,
                                "flush"
                            }
                            if !allow_writes {
                                span { class: "mdb-proj-muted", "Read-only (enable rebuilds/flush in Settings)" }
                            }
                            if let Some(f) = flushed.read().clone() {
                                span { class: "mdb-proj-muted", "{f}" }
                            }
                        }
                    }
                    div { class: "mdb-card-col",
                        h4 { class: "mdb-proj-head", "doors ({s.doors.len()})" }
                        if s.doors.is_empty() {
                            p { class: "mdb-empty", "no doors" }
                        }
                        for (level, what) in DOOR_LEVELS {
                            if s.doors.iter().any(|d| d.level.as_deref() == Some(level)) {
                                {
                                    let these: Vec<Door> = s
                                        .doors
                                        .iter()
                                        .filter(|d| d.level.as_deref() == Some(level))
                                        .cloned()
                                        .collect();
                                    let folded = level == "inside one desk";
                                    let n = these.len();
                                    rsx! {
                                        div { key: "{level}", class: "mdb-proj-row mdb-proj-line",
                                            if folded {
                                                button {
                                                    class: "mdb-link",
                                                    aria_expanded: "{show_inside()}",
                                                    title: "a crate passing values to its own parts",
                                                    onclick: move |_| { let v = *show_inside.peek(); show_inside.set(!v); },
                                                    if show_inside() { "▾ " } else { "▸ " } "{level} ({n})"
                                                }
                                            } else {
                                                strong { "{level} ({n})" }
                                            }
                                            span { class: "mdb-proj-muted", "{what}" }
                                        }
                                        if !folded || show_inside() {
                                            for d in these {
                                                DoorRow { key: "{d.door}", door: d }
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
    };

    rsx! {
        div {
            class: "mdb-card-backdrop",
            onclick: move |_| on_close.call(()),
            onpointerdown: move |e| e.stop_propagation(),
            onwheel: move |e| e.stop_propagation(),
            div {
                class: "mdb-card",
                role: "dialog",
                aria_label: "the project's card",
                onclick: move |e| e.stop_propagation(),
                {body}
            }
        }
    }
}

#[component]
fn RepoCard(
    project: String,
    repo: Repo,
    allow_writes: bool,
    on_generate: EventHandler<(String, String)>,
) -> Element {
    let tabs = use_context::<Tabs>();
    let places = use_context::<Places>();
    let mut card = use_context::<CardOpen>().0;
    let running = repo.job.as_ref().is_some_and(|j| j.state == "running");
    let mut show_log = use_signal(|| false);
    let took = repo.job.as_ref().and_then(|j| j.result.as_ref()).map(|r| {
        let w = &r["written"];
        format!(
            "indexed {} files, {} maps, {} nodes, {} edges; wrote {} nodes, {} edges, {} assets",
            r["files"], r["maps"], r["nodes"], r["edges"], w["nodes"], w["edges"], w["assets"]
        )
    });
    let log = repo.job.as_ref().map(|j| j.log.join("\n")).unwrap_or_default();
    let open = move |vp: Viewpoint, repo_name: String| {
        go_front(tabs, &places, |t| {
            t.viewpoint = vp;
            t.repo = Some(repo_name);
        });
        card.set(false);
    };
    rsx! {
        div { class: "mdb-proj-repo",
            div { class: "mdb-proj-row mdb-proj-line",
                strong { "{repo.name}" }
                span { class: "mdb-proj-muted", if repo.rust { "Rust" } else { "not Rust" } }
                button {
                    class: "mdb-btn mdb-btn-small",
                    disabled: running || !allow_writes,
                    title: if !allow_writes {
                        "Enable 'Allow map rebuilds and flush' in Settings -> Advanced -> Prototypes -> 2D Map Debugger & Round Table"
                    } else {
                        "index the repo, run the generators, and refresh the store"
                    },
                    onclick: {
                        let (s, n) = (project.clone(), repo.name.clone());
                        move |_| on_generate.call((s.clone(), n.clone()))
                    },
                    if running {
                        "generating..."
                    } else if repo.maps.is_empty() {
                        "generate"
                    } else {
                        "generate again"
                    }
                }
            }
            code { class: "mdb-proj-path", "{repo.path}" }
            if let Some(j) = repo.job.clone() {
                div { class: "mdb-proj-job mdb-proj-job-{j.state}",
                    span { "{j.state}" }
                    if j.state == "running" { span { class: "mdb-proj-muted", " · {j.step}" } }
                    if let Some(e) = j.error.clone() { div { class: "mdb-proj-bad", "{e}" } }
                    if let Some(t) = took.clone() { div { class: "mdb-proj-muted", "{t}" } }
                    if !log.is_empty() {
                        button {
                            class: "mdb-link",
                            onclick: move |_| { let v = *show_log.peek(); show_log.set(!v); },
                            if show_log() { "hide the log" } else { "show the log" }
                        }
                        if show_log() {
                            pre { class: "mdb-proj-log", "{log}" }
                        }
                    }
                }
            }
            if repo.commits > 0 {
                button {
                    class: "mdb-link mdb-card-go",
                    onclick: {
                        let mut open = open.clone();
                        let r = repo.name.clone();
                        move |_| open(Viewpoint::History, r.clone())
                    },
                    "{repo.commits} commit" if repo.commits != 1 { "s" } " -> History"
                }
            }
            if !repo.maps.is_empty() {
                div { class: "mdb-proj-row mdb-proj-maps",
                    span { class: "mdb-proj-muted", "maps ->" }
                    for (stem, vp) in VIEWS.iter().filter(|(s, _)| repo.maps.iter().any(|m| m == s)) {
                        button {
                            key: "{stem}",
                            class: "mdb-btn mdb-btn-small",
                            onclick: {
                                let mut open = open.clone();
                                let r = repo.name.clone();
                                let vp = *vp;
                                move |_| open(vp, r.clone())
                            },
                            "{vp.label()}"
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn DoorRow(door: Door) -> Element {
    let d = door;
    let name = if d.name.is_empty() {
        d.title.clone()
    } else {
        d.name.clone()
    };
    rsx! {
        div { class: "mdb-proj-door",
            div { class: "mdb-proj-row mdb-proj-line",
                strong { "{name}" }
                span { class: "mdb-proj-muted", "{d.crossings.len()} crosser" if d.crossings.len() != 1 { "s" } }
            }
            if !d.made.is_empty() { div { class: "mdb-proj-muted", "made: {d.made}" } }
            if !d.what.is_empty() { div { class: "mdb-proj-muted", "{d.what}" } }
            if let Some(f) = d.finding.clone() { div { class: "mdb-proj-bad", "{f}" } }
            ul { class: "mdb-proj-cross",
                for (i, c) in d.crossings.iter().enumerate() {
                    li { key: "{i}", span { class: "mdb-proj-sys", "{c.who}" } " {c.does}" }
                }
            }
        }
    }
}
