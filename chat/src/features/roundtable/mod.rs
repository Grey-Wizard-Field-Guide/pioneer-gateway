//! Isolated Dioxus workspace pane adapter for the `round-table-2d` prototype feature.
//!
//! Registers [`ROUND_TABLE_PANE`] via the generic [`FeaturePaneDef`] seam. Mounts its scoped
//! stylesheet and `dioxus-flow` views strictly while the prototype flag is enabled.

pub mod api;
pub mod code_maps;
pub mod floor_plan;
pub mod navigator;
pub mod state;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

use dioxus::prelude::*;
use feat_roundtable::{
    RoundTableSettings,
    nav_types::{DeskFilter, Viewpoint, map_path},
};

use crate::features::display_host::{
    FeaturePaneDef, FeaturePaneProps, clear_feature_pane_status, feature_pane_status,
    set_feature_pane_status,
};
use code_maps::MapCanvas;
use floor_plan::RoundTableFloorPlan;
use navigator::{
    bar::ViewpointBar, card::ProjectCard, history::HistoryView, store_line::StoreLine,
    tabs::TabBar,
};
use state::{
    AboutView, CardOpen, Feed, MapsChanged, PaneConfig, Places, RetryTick, RoomChanged,
    SearchOpen, Tabs, Tool, ToolPress, Trace, ask_commits, go_front, handle_sse_msg,
    load_initial_projects,
};

const ROUND_TABLE_CSS: Asset = asset!("/assets/features/proto-round-table-2d.css");

pub const ROUND_TABLE_PANE: FeaturePaneDef = FeaturePaneDef {
    id: "round-table-2d",
    flag: wire::devflags::ROUND_TABLE_2D,
    name: "2D Map Debugger & Round Table",
    glyph: "◎",
    tint: "#7aa2ff",
    change_label: "Change to 2D Map Debugger",
    beside_label: "Open 2D Map Debugger to the right",
    blurb: "Inspect code architecture as a live 2D Round Table floor plan, System/Entity/Grid code maps, and commit history.",
    needs_folder: false,
    folder_pill: false,
    beside: true,
    flag_off_note: "Open 2D Map Debugger panes show a calm placeholder while turned off; turning the prototype back on restores them automatically.",
    status: feature_pane_status,
    render_body: render_roundtable_body,
};

fn render_roundtable_body(props: FeaturePaneProps) -> Element {
    rsx! { RoundTableBody { pane: props.pane } }
}

#[component]
fn RoundTableBody(pane: String) -> Element {
    let pane_id = pane;
    let cfg = use_context_provider(|| PaneConfig(Signal::new(RoundTableSettings::default())));
    let tabs = use_context_provider(|| Tabs {
        open: Signal::new(Vec::new()),
        front: Signal::new(None),
    });
    let feed = use_context_provider(|| Feed {
        projects: Signal::new(Vec::new()),
        open: Signal::new(BTreeMap::new()),
        commits: Signal::new(BTreeMap::new()),
        maps: Signal::new(Vec::new()),
        service_error: Signal::new(None),
        stream_note: Signal::new(None),
    });
    let changed = use_context_provider(|| MapsChanged(Signal::new((0, None))));
    let room = use_context_provider(|| RoomChanged(Signal::new((0, String::new(), String::new()))));
    let tools = use_context_provider(|| ToolPress(Signal::new((0, Tool::None))));
    let trace = use_context_provider(|| Trace(Signal::new(true)));
    let about = use_context_provider(|| AboutView(Signal::new(None))).0;
    let mut card = use_context_provider(|| CardOpen(Signal::new(false))).0;
    let mut search_open = use_context_provider(|| SearchOpen(Signal::new(false))).0;
    let mut retry = use_context_provider(|| RetryTick(Signal::new(0))).0;
    let places = use_context_provider(|| Places::new(dioxus::core::current_scope_id()));
    let mut escape_tick = use_signal(|| 0u64);

    // Subscribe to the shared page-wide SSE stream and load initial project list.
    let sse_started = use_hook(|| Rc::new(Cell::new(false)));
    let sse_sub_id = use_hook(|| {
        let rt = dioxus::core::Runtime::current();
        let scope = dioxus::core::current_scope_id();
        let started = sse_started.clone();
        api::subscribe_sse(Rc::new(move |msg| {
            let started = started.clone();
            rt.in_scope(scope, || {
                handle_sse_msg(msg, feed, tabs, cfg, changed, room, &started);
            });
        }))
    });
    use_effect(move || {
        let _tick = *retry.read();
        load_initial_projects(feed, tabs, cfg);
    });
    {
        let pane_id_drop = pane_id.clone();
        use_drop(move || {
            api::unsubscribe_sse(sse_sub_id);
            clear_feature_pane_status(&pane_id_drop);
        });
    }

    // Close project card when switching active project tab.
    use_effect(move || {
        let _front = tabs.front.read();
        if *card.peek() {
            card.set(false);
        }
    });

    // Fetch commit history lazily when a project tab comes into view.
    let asked = use_hook(|| {
        Rc::new(std::cell::RefCell::new(
            std::collections::HashSet::<(String, String)>::new(),
        ))
    });
    use_effect(move || {
        let Some(slug) = tabs.front.read().clone() else {
            return;
        };
        let Some(tab) = tabs
            .open
            .read()
            .iter()
            .find(|t| t.slug == slug)
            .cloned()
        else {
            return;
        };
        let repo = tab.repo.clone().or_else(|| {
            feed.open
                .read()
                .get(&slug)
                .and_then(|p| p.repos.first())
                .map(|r| r.name.clone())
        });
        let Some(repo) = repo else { return };
        if !feed
            .commits
            .read()
            .contains_key(&(slug.clone(), repo.clone()))
            && asked.borrow_mut().insert((slug.clone(), repo.clone()))
        {
            ask_commits(feed, slug, repo);
        }
    });

    // Publish live human-readable status into DisplayMountHost for display snapshots.
    {
        let pane_id_status = pane_id.clone();
        use_effect(move || {
            let err = feed.service_error.read().clone();
            let port = cfg.0.read().service_port;
            let (title_suffix, status_line) = if let Some(e) = err {
                if e.is_unrecognised() {
                    (
                        "Unrecognised".to_owned(),
                        format!("Unrecognised service on port {port}"),
                    )
                } else {
                    (
                        "Offline".to_owned(),
                        format!("Map service offline (port {port})"),
                    )
                }
            } else {
                let front = tabs.front.read().clone();
                match front.as_ref().and_then(|s| {
                    tabs.open
                        .read()
                        .iter()
                        .find(|t| &t.slug == s)
                        .map(|t| (t.viewpoint.label(), t.slug.clone()))
                }) {
                    Some((vp, slug)) => (slug, vp.to_owned()),
                    None => (String::new(), "Ready".to_owned()),
                }
            };
            set_feature_pane_status(&pane_id_status, &title_suffix, &status_line);
        });
    }

    let front_slug = tabs.front.read().clone();
    let tab = front_slug
        .as_ref()
        .and_then(|k| tabs.open.read().iter().find(|t| &t.slug == k).cloned());
    let project = front_slug
        .as_ref()
        .and_then(|s| feed.open.read().get(s).cloned());
    let service_error = feed.service_error.read().clone();
    let stream_note = feed.stream_note.read().clone();
    let port = cfg.0.read().service_port;
    let mounts = *places.mounts.read();

    let on_keydown = {
        let places = places.clone();
        move |e: KeyboardEvent| {
            let mods = e.modifiers();
            if mods.ctrl() || mods.meta() || mods.alt() {
                return;
            }
            // Escape stops propagation ONLY when closing a local overlay or clearing local selection.
            if e.key() == Key::Escape {
                if *card.peek() {
                    e.stop_propagation();
                    card.set(false);
                    return;
                }
                if *search_open.peek() {
                    e.stop_propagation();
                    search_open.set(false);
                    return;
                }
                let n = *escape_tick.peek();
                escape_tick.set(n + 1);
                return;
            }
            if is_typing_in_editable() {
                return;
            }
            match e.key() {
                Key::Character(ref ch) => match ch.as_str() {
                    "f" => {
                        e.stop_propagation();
                        tools.press(Tool::Fit);
                    }
                    "t" => {
                        e.stop_propagation();
                        let mut t = trace.0;
                        let now = *t.peek();
                        t.set(!now);
                    }
                    "1" | "2" | "3" | "4" | "5" => {
                        e.stop_propagation();
                        let idx = ch.parse::<usize>().unwrap_or(1).saturating_sub(1);
                        if let Some(&vp) = Viewpoint::ALL.get(idx) {
                            go_front(tabs, &places, |t| t.viewpoint = vp);
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    };

    let note = |text: String| rsx! { p { class: "mdb-empty mdb-view-note", "{text}" } };

    let view: Element = if let Some(err) = service_error.clone() {
        let title = if err.is_unrecognised() {
            format!("Port {port} is not running the map debugger service")
        } else {
            format!("Map service is not running on port {port}")
        };
        let detail = if err.is_unrecognised() {
            "Another local service answered on this port without the expected spike-service header. Check the Local map service port in Settings -> Advanced -> Prototypes -> 2D Map Debugger & Round Table."
        } else {
            "Start your local map debugger service on 127.0.0.1 or change the port in Settings -> Advanced -> Prototypes -> 2D Map Debugger & Round Table."
        };
        rsx! {
            div { class: "rt-offline-card", role: "status",
                h3 { "{title}" }
                p { "{detail}" }
                div { class: "rt-offline-actions",
                    button {
                        class: "mdb-btn",
                        onclick: move |_| {
                            let n = *retry.peek();
                            retry.set(n + 1);
                            api::reconnect_sse();
                        },
                        "Retry"
                    }
                }
            }
        }
    } else {
        match (&tab, &front_slug) {
            (None, _) => note("Loading indexed projects...".into()),
            (Some(tab), Some(slug)) => {
                let repo = tab.repo.clone().or_else(|| {
                    project
                        .as_ref()
                        .and_then(|p| p.repos.first())
                        .map(|r| r.name.clone())
                });
                let repo_known = project
                    .as_ref()
                    .and_then(|p| p.repos.iter().find(|r| Some(&r.name) == repo.as_ref()).cloned());
                match (tab.viewpoint, &project, repo_known) {
                    (Viewpoint::FloorPlan, _, _) => {
                        let (p1, p2) = (places.clone(), places.clone());
                        rsx! {
                            RoundTableFloorPlan {
                                project: slug.clone(),
                                repo: repo.clone(),
                                commit: tab.commit.clone(),
                                open: Callback::new(move |v: Viewpoint| {
                                    go_front(tabs, &p1, |t| t.viewpoint = v);
                                }),
                                place: places.get(tab, Viewpoint::FloorPlan),
                                open_desk: Callback::new(move |(v, f): (Viewpoint, DeskFilter)| {
                                    go_front(tabs, &p2, |t| {
                                        t.viewpoint = v;
                                        t.desk = Some(f);
                                    });
                                }),
                            }
                        }
                    }
                    (_, None, _) => note(format!("Loading {slug}...")),
                    (_, Some(_), None) => {
                        note("No repository found in this project's watched folders.".into())
                    }
                    (Viewpoint::History, Some(_), Some(r)) => rsx! {
                        HistoryView {
                            key: "{slug}|{r.name}",
                            project: slug.clone(),
                            repo: r.name.clone(),
                            desk: tab.desk.clone(),
                        }
                    },
                    (vp, Some(_), Some(r)) => {
                        let commit = tab.commit.clone();
                        let at = commit.as_ref().map(|sha| {
                            feed.commits
                                .read()
                                .get(&(slug.clone(), r.name.clone()))
                                .and_then(|l| l.iter().find(|c| &c.sha == sha).cloned())
                        });
                        let maps = match &at {
                            None => r.maps.clone(),
                            Some(Some(c)) => c.maps.clone(),
                            Some(None) => Vec::new(),
                        };
                        let stem = vp.stem().unwrap_or_default();
                        if matches!(at, Some(None)) {
                            note("Loading commit details...".into())
                        } else if !maps.iter().any(|m| m == stem) {
                            note(if commit.is_some() {
                                "No maps at this commit yet: build them in History.".into()
                            } else {
                                "No maps yet for this repository.".into()
                            })
                        } else {
                            let path =
                                map_path(slug, &r.name, commit.as_deref(), vp).unwrap_or_default();
                            let place = places.get(tab, vp);
                            let desk = tab.desk.as_ref().and_then(|d| d.light(vp));
                            let lit = tab
                                .desk
                                .as_ref()
                                .map(|d| d.piece.clone())
                                .unwrap_or_default();
                            let k = format!("{slug}|{vp:?}|{path}|{mounts}|{lit}");
                            rsx! {
                                for k in std::iter::once(k) {
                                    div { key: "{k}", class: "mdb-slot",
                                        MapCanvas {
                                            path: path.clone(),
                                            place,
                                            about,
                                            desk: desk.clone(),
                                            escape_tick,
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => note("Select a project tab to inspect its architecture.".into()),
        }
    };

    rsx! {
        div {
            "data-proto-round-table-2d": "yes",
            "data-takes-space": "yes",
            tabindex: "0",
            onkeydown: on_keydown,
            document::Stylesheet { href: ROUND_TABLE_CSS }
            div { class: "mdb-shell",
                TabBar {}
                if let Some(msg) = stream_note {
                    div { class: "mdb-banner mdb-warn", role: "status", "{msg}" }
                }
                ViewpointBar {}
                div { class: "mdb-view", {view} }
                if let (true, Some(s)) = (card(), front_slug.clone()) {
                    ProjectCard { key: "{s}", project: s, on_close: move |_| card.set(false) }
                }
                if let Some(s) = front_slug {
                    StoreLine { project: s }
                }
            }
        }
    }
}

fn is_typing_in_editable() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        use wasm_bindgen::JsCast;
        let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
            return false;
        };
        let Some(el) = doc.active_element() else {
            return false;
        };
        let tag = el.tag_name();
        if matches!(tag.as_str(), "INPUT" | "TEXTAREA" | "SELECT") {
            return true;
        }
        el.dyn_ref::<web_sys::HtmlElement>()
            .is_some_and(|h| h.is_content_editable())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        false
    }
}
