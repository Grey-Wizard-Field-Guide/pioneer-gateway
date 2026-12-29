//! Minimal `web-sys` DOM seam for global Escape, blank-canvas click dismissal,
//! task scrollIntoView, and clipboard copy.

use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{Element, KeyboardEvent, MouseEvent, ScrollBehavior, ScrollIntoViewOptions, ScrollLogicalPosition};

const INTERACTIVE_SELECTOR: &str = "#drawerLayer, #modalBackdrop, [data-story-card], [data-open-story], [data-open-ref], [data-choose-dec], button, a, select, option, input, textarea, label, [role='button']";

/// Install a one-time global `keydown` listener for `Escape`.
pub fn install_escape_listener(mut on_escape: impl FnMut() + 'static) {
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    let cb = Closure::<dyn FnMut(KeyboardEvent)>::new(move |ev: KeyboardEvent| {
        if ev.key() == "Escape" && !(cfg!(feature = "deep_links") && ev.default_prevented()) {
            on_escape();
        }
    });
    let _ = doc.add_event_listener_with_callback("keydown", cb.as_ref().unchecked_ref());
    cb.forget();
}

/// Install a one-time global `click` listener that fires `on_blank_click` whenever
/// the user clicks on blank canvas/background outside the drawer, modals, and
/// interactive elements.
pub fn install_blank_canvas_click_listener(mut on_blank_click: impl FnMut() + 'static) {
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    let cb = Closure::<dyn FnMut(MouseEvent)>::new(move |ev: MouseEvent| {
        let Some(target) = ev.target() else {
            return;
        };
        let Ok(el) = target.dyn_into::<Element>() else {
            return;
        };
        let inside_interactive = el
            .closest(INTERACTIVE_SELECTOR)
            .ok()
            .flatten()
            .is_some();
        if !inside_interactive {
            on_blank_click();
        }
    });
    let _ = doc.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
    cb.forget();
}

/// Smoothly scroll a highlighted task row inside the Story Drawer into view.
#[cfg(not(feature="deep_links"))]
pub fn scroll_task_into_view(task_id: &str) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let selector = format!("[data-task-id=\"{task_id}\"]");
    let cb = Closure::<dyn FnMut()>::new(move || {
        let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
            return;
        };
        if let Ok(Some(el)) = doc.query_selector(&selector) {
            let opts = ScrollIntoViewOptions::new();
            opts.set_behavior(ScrollBehavior::Smooth);
            opts.set_block(ScrollLogicalPosition::Center);
            el.scroll_into_view_with_scroll_into_view_options(&opts);
        }
    });
    let _ = window.request_animation_frame(cb.as_ref().unchecked_ref());
    cb.forget();
}

/// Copy text to the browser clipboard (best-effort).
pub fn copy_to_clipboard(text: &str) {
    if let Some(window) = web_sys::window() {
        let clipboard = window.navigator().clipboard();
        let _ = clipboard.write_text(text);
    }
}

/// Reset a scrollable container's vertical scroll offset to the top.
pub fn scroll_element_to_top(element_id: &str) {
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    if let Some(el) = doc.get_element_by_id(element_id) {
        el.set_scroll_top(0);
    }
}

/// Smoothly scroll a Markdown heading anchor inside the Docs reading pane into view.
pub fn scroll_to_heading(heading_id: &str) {
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    if let Some(el) = doc.get_element_by_id(heading_id) {
        let opts = ScrollIntoViewOptions::new();
        opts.set_behavior(ScrollBehavior::Smooth);
        opts.set_block(ScrollLogicalPosition::Start);
        el.scroll_into_view_with_scroll_into_view_options(&opts);
    }
}

/// Persisted top-level navigation state restored across page refreshes.
#[derive(Debug, Clone, Default)]
pub struct SavedNavState {
    pub project: Option<String>,
    pub view: Option<String>,
    pub release: Option<String>,
    pub epic: Option<String>,
}

pub(crate) const LS_PROJECT: &str = "pioneer-hub.project";
pub(crate) const LS_VIEW: &str = "pioneer-hub.view";
pub(crate) const LS_RELEASE: &str = "pioneer-hub.release";

fn parse_hash_params(hash: &str) -> (Option<String>, Option<String>, Option<String>) {
    let mut project = None;
    let mut view = None;
    let mut release = None;
    let raw = hash.trim_start_matches('#').trim_start_matches('?');
    for pair in raw.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        let v = v.trim();
        if v.is_empty() {
            continue;
        }
        match k.trim() {
            "project" => project = Some(v.to_owned()),
            "view" => view = Some(v.to_owned()),
            "release" => release = Some(v.to_owned()),
            _ => {}
        }
    }
    (project, view, release)
}

/// Read persisted navigation state: URL hash wins when present, falling back to `localStorage`.
pub fn load_nav_state() -> SavedNavState {
    let Some(window) = web_sys::window() else {
        return SavedNavState::default();
    };
    let hash = window.location().hash().unwrap_or_default();
    let (h_proj, h_view, h_rel) = parse_hash_params(&hash);
    let storage = window.local_storage().ok().flatten();
    let ls = |key: &str| {
        storage
            .as_ref()
            .and_then(|s| s.get_item(key).ok().flatten())
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    SavedNavState {
        epic: cfg!(feature = "epic-filter").then(|| {
            hash.trim_start_matches('#').split('&')
                .find_map(|param| param.strip_prefix("epic=")).map(str::to_owned)
        }).flatten(),
        project: h_proj.or_else(|| ls(LS_PROJECT)),
        view: h_view.or_else(|| ls(LS_VIEW)),
        release: h_rel.or_else(|| ls(LS_RELEASE)),
    }
}

/// Persist navigation state to both `localStorage` and the URL hash (`history.replaceState`).
#[cfg(not(feature="deep_links"))]
pub fn save_nav_state(project: &str, view: &str, release: &str, epic: &str) {
    let Some(window) = web_sys::window() else {
        return;
    };
    if let Ok(Some(storage)) = window.local_storage() {
        if !project.is_empty() {
            let _ = storage.set_item(LS_PROJECT, project);
        }
        if !view.is_empty() {
            let _ = storage.set_item(LS_VIEW, view);
        }
        if !release.is_empty() {
            let _ = storage.set_item(LS_RELEASE, release);
        }
    }
    let mut parts = Vec::with_capacity(3);
    if !project.is_empty() {
        parts.push(format!("project={project}"));
    }
    if !view.is_empty() {
        parts.push(format!("view={view}"));
    }
    if !release.is_empty() {
        parts.push(format!("release={release}"));
    }
    if cfg!(feature = "epic-filter") && !epic.is_empty() && view == "cockpit" {
        parts.push(format!("epic={epic}"));
    }
    if !parts.is_empty() {
        let new_hash = format!("#{}", parts.join("&"));
        if window.location().hash().ok().as_deref() != Some(new_hash.as_str()) {
            if let Ok(history) = window.history() {
                let _ = history.replace_state_with_url(
                    &wasm_bindgen::JsValue::NULL,
                    "",
                    Some(&new_hash),
                );
            }
        }
    }
}

/// A board preference belongs to one project, independent of the release.
pub fn board_epic(project: &str, selection: Option<&str>) -> String {
    let key = format!("pioneer-hub.board-epic.{project}");
    let storage = web_sys::window().and_then(|w| w.local_storage().ok().flatten());
    if let Some(value) = selection {
        if let Some(store) = storage {
            let _ = store.set_item(&key, value);
        }
        return value.to_owned();
    }
    storage.and_then(|s| s.get_item(&key).ok().flatten()).unwrap_or_default()
}
