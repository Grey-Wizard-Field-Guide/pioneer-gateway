//! `pioneer-hub-ui` — Dioxus 0.7 CSR/WASM Cockpit for Pioneer Hub.
//!
//! 100% live-backed by `GET /api/*` deserialized directly into `pioneer-hub-contract`
//! structs (zero hardcoded sample data). Compiled as a `cdylib`, processed with
//! `wasm-bindgen --target web`, and served directly by `pioneer-hub-server --static-dir`.

mod api;
#[cfg(feature="hub_workflow_clarity")]
mod clarity;
#[cfg(feature="priority_ranking")]
mod priority;
mod attention;
#[cfg(feature="doc_archive")]
mod archive;
mod find;
#[cfg(feature="task_edit")]
mod edit;
#[cfg(feature="readability")]
#[wasm_bindgen(module="/static/access.js")]
extern "C" {
    fn install_access();
}
mod components;
mod dom;
mod embed;
mod graph;
#[cfg(feature="deep_links")]
mod links;
mod markdown;
mod state;

use dioxus::prelude::*;
use wasm_bindgen::prelude::*;

use components::cockpit::CockpitView;
use components::docs::DocsView;
use components::drawer::StoryDrawer;
use components::modals::ModalLayer;
use components::sidebar::Sidebar;
use components::topbar::TopBar;
use components::views::{ComponentsView, ReleasesView, TasksView, WavesView};
use state::{ActiveView, HubState};

/// WASM entrypoint launched automatically by `wasm-bindgen --target web`'s `init()`.
#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();

    embed::apply_embed_class();
    #[cfg(feature="readability")]
    install_access();
    dioxus::LaunchBuilder::new()
        .with_cfg(dioxus::web::Config::new().rootname("app"))
        .launch(App);
}

#[component]
fn App() -> Element {
    let mut state = HubState::init();

    // Initial live fetch + global Escape, blank-canvas click, and embed postMessage bridge.
    use_hook(move || {
        embed::apply_embed_class();
        #[cfg(not(feature="deep_links"))]
        state.refresh(None);
        #[cfg(feature="deep_links")]
        links::inbound(state);
        dom::install_escape_listener(move || {
            state.handle_escape();
        });
        dom::install_blank_canvas_click_listener(move || {
            if state.selected_story_id.read().is_some() {
                state.close_drawer();
            }
        });
    });

    use_hook(move || std::rc::Rc::new(embed::install_bridge(state)));

    let mut last_emitted_context = use_signal(|| (String::new(), String::new()));
    use_effect(move || {
        let project_id = state.project_id.read().clone();
        let view = state.view.read().slug().to_owned();
        if project_id.is_empty() {
            return;
        }
        let project_slug = state
            .bundle
            .read()
            .projects
            .iter()
            .find(|p| p.id.as_str() == project_id || p.slug == project_id)
            .map(|p| p.slug.clone())
            .unwrap_or(project_id);
        let next = (project_slug.clone(), view.clone());
        if *last_emitted_context.peek() != next {
            last_emitted_context.set(next);
            embed::emit_context(&project_slug, &view);
        }
    });

    #[cfg(feature="deep_links")]
    {
        use_hook(move || std::rc::Rc::new(links::install(state)));
        use_effect(move || links::sync(state));
    }
    #[cfg(not(feature="deep_links"))]
    // Persist selected project, top-bar view, and release filter across refreshes (localStorage + URL hash).
    use_effect(move || {
        let project = state.project_id.read().clone();
        let view = state.view.read().slug();
        let release = state.release_id.read().clone();
        if !project.is_empty() {
            dom::save_nav_state(&project, view, &release, &state.board_epic.read());
        }
    });

    let active_view = *state.view.read();
    let error = state.error.read().clone();
    let write_error = state.write_error.read().clone();
    let is_initial_load = *state.loading.read() && state.bundle.read().projects.is_empty();

    #[cfg(feature="deep_links")]
    if let Some(message) = (state.nav.failure)() {
        return rsx! {links::LinkError {state,message}};
    }
    #[cfg(feature="deep_links")]
    let waiting = (state.nav.pending)();
    #[cfg(not(feature="deep_links"))]
    let waiting = false;
    #[cfg(feature="deep_links")]
    let notice = (state.nav.warning)();
    #[cfg(not(feature="deep_links"))]
    let notice = String::new();
    rsx! {
        TopBar { state }

        div { class: "shell",
            Sidebar { state }

            main { class: "main", id: "main",
                if cfg!(feature="readability") && active_view != ActiveView::Docs {
                    h1 { class:"view-heading", "{active_view.label()}" }
                }
                if let Some(err) = error {
                    div { class: "error-banner",
                        span { "API Error: {err}" }
                        button {
                            r#type: "button",
                            class: "btn-ghost",
                            onclick: move |_| {
                                let cur = state.project_id.read().clone();
                                state.refresh(if cur.is_empty() { None } else { Some(cur) });
                            },
                            "Retry"
                        }
                    }
                }

                if !notice.is_empty() {
                    if cfg!(feature="hub_polish") {
                        div { class: "route-notice",
                            span { role: "status", "{notice}" }
                            button {
                                r#type: "button", class: "btn-ghost",
                                onclick: move |_| {
                                    #[cfg(feature="deep_links")]
                                    state.nav.warning.set(String::new());
                                },
                                "Dismiss"
                            }
                        }
                    } else {
                        div { class:"error-banner", role:"status", "{notice}" }
                    }
                }
                if is_initial_load || waiting {
                    div { class: "main-scroll",
                        div { class: "card-panel", style: "max-width:460px;margin:24px auto;text-align:center;",
                            div { style: "font-weight:600;margin-bottom:6px;", "Connecting to Pioneer Hub API…" }
                            div { style: "font-size:12px;color:var(--text-muted);font-family:var(--mono);",
                                "GET /api/projects · /api/live · /api/epics · /api/stories"
                            }
                        }
                    }
                } else {
                    match active_view {
                        ActiveView::Cockpit => rsx! { CockpitView { state } },
                        #[cfg(feature = "priority_ranking")]
                        ActiveView::Priorities => rsx! { priority::Panel { state } },
                        ActiveView::Waves => rsx! { WavesView { state } },
                        ActiveView::Releases => rsx! { ReleasesView { state } },
                        ActiveView::Components => rsx! { ComponentsView { state } },
                        ActiveView::Tasks => rsx! { TasksView { state } },
                        ActiveView::Docs => rsx! { DocsView { state } },
                    }
                }
            }
        }

        StoryDrawer { state }
        ModalLayer { state }

        if let Some(werr) = write_error {
            div { class: "write-toast", role: "alert",
                div { class: "write-toast-body",
                    strong { "Save failed: " }
                    span { "{werr}" }
                }
                button {
                    r#type: "button",
                    class: "write-toast-close",
                    title: "Dismiss",
                    onclick: move |_| state.write_error.set(None),
                    "✕"
                }
            }
        }
    }
}
