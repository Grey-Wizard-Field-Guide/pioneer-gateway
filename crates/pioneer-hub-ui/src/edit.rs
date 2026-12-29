//! One task editor for board drawers and the project task list.
use crate::api;
use crate::state::{ActiveModal, HubState};
use dioxus::prelude::*;
use pioneer_hub_contract::{Task, TaskKind, UpdateTaskRequest};
use std::collections::BTreeMap;

#[component]
pub fn EditButton(mut state: HubState, id: String) -> Element {
    rsx! {
        button {
            class: "btn-ghost",
            r#type: "button",
            "data-edit-task": "{id}",
            "aria-label": "Edit {id}",
            onkeydown: move |ev| ev.stop_propagation(),
            onclick: move |ev| {
                ev.stop_propagation();
                state.modal.set(Some(ActiveModal::Edit(id.clone())));
            },
            "Edit"
        }
    }
}

fn snapshot(state: HubState, id: &str) -> Option<Task> {
    let project = state.project_id.peek();
    let detail = state.selected_story_detail.peek();
    let bundle = state.bundle.peek();
    detail
        .iter()
        .flat_map(|s| s.tasks.iter())
        .chain(bundle.tasks.iter())
        .find(|t| t.project_id.as_str() == project.as_str() && t.id.as_str() == id)
        .cloned()
}

const LABELS: [&str; 4] = ["Title", "Description", "Owner", "Blocker"];
const KEYS: [&str; 4] = ["title", "description", "owner", "blocked_reason"];
const IDS: [&str; 4] = ["editTitle", "editDescription", "editOwner", "editBlocker"];

fn fields(t: &Task) -> [Option<String>; 4] {
    [
        Some(t.title.clone()),
        Some(t.description.clone()),
        t.owner.clone(),
        t.blocked_reason.clone(),
    ]
}

fn inputs(t: &Task) -> [String; 4] {
    fields(t).map(Option::unwrap_or_default)
}

fn patch(base: &Task, draft: &[String; 4]) -> UpdateTaskRequest {
    let mut expected = BTreeMap::new();
    let original = fields(base);
    let mut change = |i: usize| {
        if draft[i] == original[i].as_deref().unwrap_or_default() {
            return None;
        }
        expected.insert(KEYS[i].to_owned(), original[i].clone());
        Some(draft[i].trim().to_owned())
    };
    UpdateTaskRequest {
        project_id: base.project_id.clone(),
        title: change(0),
        description: change(1),
        owner: change(2).map(|v| (!v.is_empty()).then_some(v)),
        blocked_reason: change(3).map(|v| (!v.is_empty()).then_some(v)),
        expected_base: Some(expected),
        stage: None,
        by: "owner".into(),
    }
}

// Keep a stale draft visible for comparison. Untouched fields adopt newer values,
// so an explicit second save can never write stale unrelated text.
fn rebase(base: &Task, draft: &mut [String; 4], latest: &Task) {
    let old = inputs(base);
    for (i, value) in inputs(latest).into_iter().enumerate() {
        if draft[i] == old[i] {
            draft[i] = value;
        }
    }
}

#[component]
pub fn TaskEditor(mut state: HubState, id: String) -> Element {
    let original = use_hook(|| snapshot(state, &id));
    let Some(task) = original else {
        return rsx! { div { class: "modal-head", role: "alert",
            "Task unavailable. Close and refresh the project."
            button { class: "btn-ghost", onclick: move |_| state.modal.set(None), "Close" }
        }};
    };
    rsx! { EditForm { state, task } }
}

#[component]
fn EditForm(mut state: HubState, task: Task) -> Element {
    let mut base = use_signal(|| task.clone());
    let mut draft = use_signal(|| inputs(&task));
    let mut saving = use_signal(|| false);
    let mut message = use_signal(String::new);
    let mut conflict = use_signal(|| None::<Task>);

    let record = base();
    let values = draft();
    let stage = record.stage.label();
    let kind = if record.kind == TaskKind::Bug {
        "bug"
    } else {
        "task"
    };
    let busy = saving();
    let unchanged = inputs(&record) == values;
    let pending_conflict = conflict().is_some();
    let submit = move |ev: FormEvent| {
        ev.prevent_default();
        if saving() || conflict().is_some() {
            return;
        }
        let prior = base();
        let form = draft();
        if form[0].trim().is_empty() {
            message.set("Enter a title before saving.".into());
            return;
        }
        if inputs(&prior) == form {
            return;
        }
        saving.set(true);
        message.set(String::new());
        spawn(async move {
            let update = patch(&prior, &form);
            match api::update_task(prior.id.as_str(), &update).await {
                Ok(_) => {
                    if state.project_id.peek().as_str() == prior.project_id.as_str() {
                        state.modal.set(None);
                        state.refresh(None);
                    }
                }
                Err(error) if error.starts_with("HTTP 409:") => {
                    let current =
                        api::fetch_story_detail(prior.project_id.as_str(), prior.story_id.as_str())
                            .await
                            .ok()
                            .and_then(|s| {
                                s.tasks
                                    .into_iter()
                                    .find(|t| t.id == prior.id && t.project_id == prior.project_id)
                            });
                    if let Some(latest) = current {
                        conflict.set(Some(latest));
                    } else {
                        message.set(
                            "Task changed. Could not load the latest values. Retry to compare."
                                .into(),
                        );
                    }
                }
                Err(error) => {
                    let detail = if error.starts_with("HTTP 400:") {
                        error
                            .trim_start_matches("HTTP 400: ")
                            .trim_start_matches("bad request: ")
                    } else {
                        "Check the connection and retry."
                    };
                    message.set(format!("Could not save changes. {detail}"));
                }
            }
            saving.set(false);
        });
    };

    rsx! {
        style { {include_str!("edit.css")} }
        div { class: "modal-head",
            strong { id: "editHeading", "Edit {kind}" }
            button { class:"close-btn", r#type:"button", "aria-label":"Close editor", disabled:busy,
                onclick:move |_|state.modal.set(None), "✕" }
        }
        form { id: "editTaskForm", class:"modal-body", "aria-labelledby":"editHeading", onsubmit: submit,
            div { class:"edit-meta",
                code { "{record.id}" }
                span { "Stage · {stage} (read only)" }
            }
            for i in 0..4 {
                label { key:"{i}", r#for:IDS[i], "{LABELS[i]}"
                    if i >= 2 { small { " · Leave blank to clear" } }
                    if i == 1 || i == 3 {
                        textarea { id: IDS[i], rows: if i == 1 { "3" } else { "2" },
                            disabled:busy, value:values[i].clone(),
                            oninput: move |ev| draft.write()[i] = ev.value() }
                    } else {
                        input { id: IDS[i], r#type:"text", disabled:busy, value:values[i].clone(),
                            oninput: move |ev| draft.write()[i] = ev.value() }
                    }
                }
            }
            if !message().is_empty() {
                div { role:"alert", "{message}" }
            }
            if let Some(latest) = conflict() {
                div { role:"alert", class:"edit-compare",
                    strong { "Another edit was saved. Compare the latest values with your draft." }
                    for (i,value) in inputs(&latest).into_iter().enumerate() {
                        if inputs(&record)[i] != value {
                            div { b { "{LABELS[i]} now · " } if value.is_empty() { "Empty" } else { "{value}" } }
                        }
                    }
                    small { "Keep your edits to review them before saving again, or load the latest values." }
                    div { class:"edit-actions",
                        button { class:"btn-ghost", r#type:"button", onclick: move |_| {
                            if let Some(current) = conflict.take() {
                                draft.set(inputs(&current));
                                base.set(current);
                            }
                        }, "Load latest" }
                        button { class:"btn-ghost", r#type:"button", onclick: move |_| {
                            if let Some(current) = conflict.take() {
                                rebase(&base(), &mut draft.write(), &current);
                                base.set(current);
                            }
                        }, "Keep my edits" }
                    }
                }
            }
            div { class:"edit-actions",
                button { r#type:"button", class:"btn-ghost", disabled:busy,
                    onclick:move |_|state.modal.set(None), "Cancel" }
                button { r#type:"submit", class:"btn-ghost", id:"saveTaskEdits", disabled:busy || unchanged || pending_conflict,
                    if busy { "Saving…" } else { "Save changes" }
                }
            }
        }
    }
}
