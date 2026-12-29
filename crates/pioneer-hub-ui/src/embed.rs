//! `?embed=1` presentation mode and same-origin `postMessage` bridge (`hub:navigate` / `hub:context`).

use dioxus::prelude::{ReadableExt, WritableExt};
use serde::Deserialize;
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;
use web_sys::MessageEvent;

#[cfg(not(feature = "deep_links"))]
use crate::state::DrawerTab;
use crate::state::{ActiveView, HubState};

const MAX_ID_LEN: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValidatedNavigate {
    pub project_slug: Option<String>,
    pub view: Option<ActiveView>,
    pub story_id: Option<String>,
    pub doc_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNavigateMessage {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    project_slug: Option<String>,
    #[serde(default)]
    view: Option<String>,
    #[serde(default)]
    story_id: Option<String>,
    #[serde(default)]
    doc_id: Option<String>,
}

pub(crate) fn is_valid_hub_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_ID_LEN
        && !matches!(raw, "." | "..")
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(crate) fn has_embed_flag(search: &str, hash: &str) -> bool {
    let check = |raw: &str| {
        let trimmed = raw.trim_start_matches('#').trim_start_matches('?');
        trimmed
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .any(|(k, v)| k.trim() == "embed" && v.trim() == "1")
    };
    check(search) || check(hash)
}

pub fn is_embed_mode() -> bool {
    let Some(window) = web_sys::window() else {
        return false;
    };
    let search = window.location().search().unwrap_or_default();
    let hash = window.location().hash().unwrap_or_default();
    has_embed_flag(&search, &hash)
}

pub fn apply_embed_class() {
    if !is_embed_mode() {
        return;
    }
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    if let Some(root) = doc.document_element() {
        let _ = root.class_list().add_1("hub-embed");
    }
    if let Some(body) = doc.body() {
        let _ = body.class_list().add_1("hub-embed");
    }
    if let Some(app) = doc.get_element_by_id("app") {
        let _ = app.class_list().add_1("hub-embed");
    }
}

pub(crate) fn parse_navigate_message(raw_json: &str) -> Option<ValidatedNavigate> {
    let msg: RawNavigateMessage = serde_json::from_str(raw_json).ok()?;
    if msg.kind != "hub:navigate" {
        return None;
    }
    if msg.story_id.is_some() && msg.doc_id.is_some() {
        return None;
    }
    let project_slug = match msg.project_slug {
        Some(slug) => {
            if !is_valid_hub_id(&slug) {
                return None;
            }
            Some(slug)
        }
        None => None,
    };
    let story_id = match msg.story_id {
        Some(id) => {
            if !is_valid_hub_id(&id) {
                return None;
            }
            Some(id)
        }
        None => None,
    };
    let doc_id = match msg.doc_id {
        Some(id) => {
            if !is_valid_hub_id(&id) {
                return None;
            }
            Some(id)
        }
        None => None,
    };
    let view = match msg.view {
        Some(slug) => Some(ActiveView::from_slug(&slug)?),
        None => None,
    };
    if doc_id.is_some() && view.is_some_and(|v| v != ActiveView::Docs) {
        return None;
    }
    if story_id.is_some() && view == Some(ActiveView::Docs) {
        return None;
    }
    Some(ValidatedNavigate {
        project_slug,
        view,
        story_id,
        doc_id,
    })
}

pub struct EmbedBridge(Closure<dyn FnMut(MessageEvent)>);

impl Drop for EmbedBridge {
    fn drop(&mut self) {
        if let Some(window) = web_sys::window() {
            let _ = window.remove_event_listener_with_callback(
                "message",
                self.0.as_ref().unchecked_ref(),
            );
        }
    }
}

pub fn install_bridge(state: HubState) -> EmbedBridge {
    let cb = Closure::<dyn FnMut(MessageEvent)>::new(move |ev: MessageEvent| {
        let Some(window) = web_sys::window() else {
            return;
        };
        let Ok(expected_origin) = window.location().origin() else {
            return;
        };
        if expected_origin.is_empty() || expected_origin == "null" {
            return;
        }
        if ev.origin() != expected_origin {
            return;
        }
        let Ok(Some(parent)) = window.parent() else {
            return;
        };
        // Reject top-level self-messages; require an actual enclosing same-origin parent.
        if js_sys::Object::is(parent.as_ref(), window.as_ref()) {
            return;
        }
        let Some(source) = ev.source() else {
            return;
        };
        if !js_sys::Object::is(source.as_ref(), parent.as_ref()) {
            return;
        }
        let Ok(json_js) = js_sys::JSON::stringify(&ev.data()) else {
            return;
        };
        let Some(raw_json) = json_js.as_string() else {
            return;
        };
        let Some(nav) = parse_navigate_message(&raw_json) else {
            return;
        };
        apply_navigate(state, nav);
    });

    if let Some(window) = web_sys::window() {
        let _ =
            window.add_event_listener_with_callback("message", cb.as_ref().unchecked_ref());
    }
    EmbedBridge(cb)
}

#[allow(unused_mut)]
fn apply_navigate(mut state: HubState, nav: ValidatedNavigate) {
    #[cfg(feature = "deep_links")]
    {
        crate::links::navigate_embed(
            state,
            nav.project_slug,
            nav.view,
            nav.story_id,
            nav.doc_id,
        );
    }
    #[cfg(not(feature = "deep_links"))]
    {
        if let Some(slug) = nav.project_slug {
            let cur = state.project_id.peek().clone();
            let resolved = state
                .bundle
                .peek()
                .projects
                .iter()
                .find(|p| p.id.as_str() == slug || p.slug == slug)
                .map(|p| p.id.to_string())
                .unwrap_or(slug);
            if resolved != cur {
                state.close_drawer();
                if let Some(v) = nav.view {
                    state.view.set(v);
                }
                state.refresh(Some(resolved));
                return;
            }
        }
        if let Some(doc_id) = nav.doc_id {
            state.open_doc_in_reader(doc_id);
        } else if let Some(story_id) = nav.story_id {
            if let Some(v) = nav.view {
                state.view.set(v);
            }
            state.open_story(story_id, DrawerTab::Overview, None);
        } else if let Some(v) = nav.view {
            state.view.set(v);
        }
    }
}

/// Emit `{ type: "hub:context", project_slug, view }` to `window.parent` on the exact same origin.
pub fn emit_context(project_slug: &str, view: &str) {
    if project_slug.is_empty() || view.is_empty() {
        return;
    }
    let Some(window) = web_sys::window() else {
        return;
    };
    let Ok(origin) = window.location().origin() else {
        return;
    };
    if origin.is_empty() || origin == "null" {
        return;
    }
    let Ok(Some(parent)) = window.parent() else {
        return;
    };
    if js_sys::Object::is(parent.as_ref(), window.as_ref()) {
        return;
    }
    let obj = js_sys::Object::new();
    let _ = js_sys::Reflect::set(
        &obj,
        &JsValue::from_str("type"),
        &JsValue::from_str("hub:context"),
    );
    let _ = js_sys::Reflect::set(
        &obj,
        &JsValue::from_str("project_slug"),
        &JsValue::from_str(project_slug),
    );
    let _ = js_sys::Reflect::set(
        &obj,
        &JsValue::from_str("view"),
        &JsValue::from_str(view),
    );
    let _ = parent.post_message(&obj, &origin);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_embed_flag_in_search_or_hash() {
        assert!(has_embed_flag("?embed=1", ""));
        assert!(has_embed_flag("?foo=bar&embed=1", "#project=pioneer"));
        assert!(has_embed_flag("", "#project=pioneer&embed=1"));
        assert!(has_embed_flag("", "#embed=1&view=docs"));
        assert!(!has_embed_flag("", "#project=pioneer"));
        assert!(!has_embed_flag("?embed=0", "#project=pioneer"));
        assert!(!has_embed_flag("?embedded=1", ""));
    }

    #[test]
    fn validates_hub_navigate_messages_strictly() {
        let ok = parse_navigate_message(
            r#"{"type":"hub:navigate","project_slug":"pioneer","view":"cockpit","story_id":"story-plugins"}"#,
        )
        .unwrap();
        assert_eq!(ok.project_slug.as_deref(), Some("pioneer"));
        assert_eq!(ok.view, Some(ActiveView::Cockpit));
        assert_eq!(ok.story_id.as_deref(), Some("story-plugins"));
        assert_eq!(ok.doc_id, None);

        let doc_ok = parse_navigate_message(
            r#"{"type":"hub:navigate","project_slug":"pioneer","doc_id":"doc-plugins"}"#,
        )
        .unwrap();
        assert_eq!(doc_ok.doc_id.as_deref(), Some("doc-plugins"));

        // Reject invalid type, traversal, unknown fields, unknown view, or conflicting targets.
        for bad in [
            r#"{"type":"other","view":"cockpit"}"#,
            r#"{"type":"hub:navigate","project_slug":"../etc"}"#,
            r#"{"type":"hub:navigate","story_id":"a/b"}"#,
            r#"{"type":"hub:navigate","doc_id":".."}"#,
            r#"{"type":"hub:navigate","view":"evil"}"#,
            r#"{"type":"hub:navigate","story_id":"s1","doc_id":"d1"}"#,
            r#"{"type":"hub:navigate","view":"tasks","doc_id":"d1"}"#,
            r#"{"type":"hub:navigate","view":"docs","story_id":"s1"}"#,
            r#"{"type":"hub:navigate","extra":"nope"}"#,
        ] {
            assert!(parse_navigate_message(bad).is_none(), "should reject {bad}");
        }
    }
}
