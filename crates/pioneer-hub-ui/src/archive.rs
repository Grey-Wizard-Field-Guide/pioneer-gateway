use crate::{
    api::encode_param,
    state::{HubState, ReaderItem},
};
use dioxus::prelude::*;
use gloo_net::http::Request;
use pioneer_hub_contract::{ApiEnvelope, Doc, DocContentView, VersionStatus::*};
use serde_json::{Value, json};

type Failure = (String, Option<String>);
fn network(_: impl std::fmt::Display) -> Failure {
    (
        "Could not verify the change. Reload to check the document.".into(),
        None,
    )
}
async fn change(doc: &Doc) -> Result<DocContentView, Failure> {
    let url = crate::api::hub_api_url(&format!(
        "api/docs/{}?project={}",
        encode_param(doc.id.as_str()),
        encode_param(doc.project_id.as_str())
    ));
    let read = Request::get(&url).send().await.map_err(network)?;
    let token = read
        .headers()
        .get("etag")
        .ok_or_else(|| network("missing"))?;
    let current = read
        .json::<ApiEnvelope<DocContentView>>()
        .await
        .map_err(network)?;
    if current.data.doc != *doc {
        return Err(("Document changed. Reload before trying again.".into(), None));
    }
    let body = json!({"project_id":doc.project_id,"status":if doc.version.status==Active{"archived"}else{"active"}});
    let response = Request::patch(&url)
        .header("If-Match", &token)
        .json(&body)
        .map_err(network)?
        .send()
        .await
        .map_err(network)?;
    if !response.ok() {
        let v = response.json::<Value>().await.map_err(network)?;
        return Err((
            v["error"]
                .as_str()
                .unwrap_or("Could not save. Try again.")
                .into(),
            v["current_doc_id"].as_str().map(String::from),
        ));
    }
    Ok(response
        .json::<ApiEnvelope<DocContentView>>()
        .await
        .map_err(network)?
        .data)
}
fn reading_position() -> i32 {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id("readerScroll"))
        .map_or(0, |e| e.scroll_top())
}

fn focus_action(offset: i32) {
    spawn(async move {
        gloo_timers::future::TimeoutFuture::new(0).await;
        if let Some(el) = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.get_element_by_id("docLifecycleAction"))
        {
            use wasm_bindgen::JsCast;
            if let Some(button) = el.dyn_ref::<web_sys::HtmlElement>() {
                let _ = button.focus();
                if let Some(reader) = el
                    .owner_document()
                    .and_then(|d| d.get_element_by_id("readerScroll"))
                {
                    reader.set_scroll_top(offset);
                }
            }
        }
    });
}
#[component]
pub fn Controls(mut state: HubState, doc: Doc) -> Element {
    let mut offset = use_signal(|| 0);
    let mut confirm = use_signal(|| false);
    let mut pending = use_signal(|| false);
    let mut message = use_signal(String::new);
    let mut current = use_signal(|| None::<String>);
    let active = doc.version.status == Active;
    if doc.archived_at.is_some() || !matches!(doc.version.status, Active | Archived | Superseded) {
        return rsx! {};
    }
    let project = state
        .bundle
        .read()
        .projects
        .iter()
        .find(|p| p.id == doc.project_id)
        .map(|p| p.name.clone())
        .unwrap_or_else(|| doc.project_id.to_string());
    let target = doc.clone();
    let mut save = move || {
        if pending() {
            return;
        }
        pending.set(true);
        message.set(String::new());
        current.set(None);
        let target = target.clone();
        spawn(async move {
            let result = change(&target).await;
            if *state.project_id.peek() != target.project_id.as_str()
                || !matches!(&*state.reader_item.peek(),Some(ReaderItem::Doc(id)) if id==target.id.as_str())
            {
                return;
            }
            pending.set(false);
            confirm.set(false);
            match result {
                Ok(view) => {
                    if let Some(d) = state
                        .bundle
                        .write()
                        .docs
                        .iter_mut()
                        .find(|d| d.project_id == target.project_id && d.id == target.id)
                    {
                        *d = view.doc.clone()
                    }
                    state
                        .reader_doc_content
                        .set(Some((target.id.to_string(), Ok(view))));
                    message.set(
                        if active {
                            "Removed from active docs."
                        } else {
                            "Restored to active docs."
                        }
                        .into(),
                    );
                }
                Err((why, next)) => {
                    message.set(why);
                    current.set(next)
                }
            }
            focus_action(offset());
        });
    };
    let mut restore = save.clone();
    let mut cancel = move || {
        if !pending() {
            confirm.set(false);
            focus_action(offset());
        }
    };
    let reason = doc
        .extra
        .get("doc_lifecycle")
        .and_then(|v| v["reason"].as_str())
        .unwrap_or("");
    rsx! {
        div { class: "doc-lifecycle",
            onkeydown: move |e| if confirm() && e.key()==Key::Escape {
                e.prevent_default();
                e.stop_propagation();
                cancel();
            },
            if doc.version.status==Archived {
                span { class: "archive-label", "Archived · {doc.version.updated_at} · {doc.version.updated_by} {reason}" }
            }
            button {
                class: "btn-compact", id: "docLifecycleAction", disabled: pending() || confirm(),
                onclick: move |_| {
                    offset.set(reading_position());
                    if active {
                        message.set(String::new());
                        confirm.set(true);
                    } else {
                        restore()
                    }
                },
                if active { "Archive" } else { "Restore" }
            }
            if confirm() {
                section { class: "archive-confirm", role: "group", "aria-labelledby": "archiveQuestion",
                    strong { id: "archiveQuestion", "Archive “{doc.title}”?" }
                    p { "It will leave the active list for everyone in {project}. Links and history will still work. You can restore it here." }
                    button {
                        class: "btn-compact", disabled: pending(),
                        onmounted: move |ev| async move { let _=ev.data().set_focus(true).await; },
                        onclick: move |_| cancel(), "Cancel"
                    }
                    button { class: "btn-compact", disabled: pending(), onclick: move |_| save(), "Archive document" }
                }
            }
            span { role: "status", if pending() { "Saving…" } else { "{message}" } }
            if let Some(id)=current() {
                button { class: "btn-compact", onclick: move |_| state.select_doc(id.clone()), "Open current document" }
            }
        }
    }
}
