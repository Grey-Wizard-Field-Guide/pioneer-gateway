use crate::state::HubState;
use dioxus::prelude::*;
use gloo_net::http::Request;
use serde_json::{Value, json};
async fn send(req: gloo_net::http::RequestBuilder, body: Value) -> Result<Value, String> {
    let res = req
        .json(&body)
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.ok() {
        let msg = match res.status() {
            403 => "Access denied. Check your project capability.".into(),
            409 => "Project slug or request key already used.".into(),
            _ => res
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v["error"].as_str().map(str::to_owned))
                .unwrap_or_else(|| format!("Request failed ({})", res.status())),
        };
        return Err(msg);
    }
    res.json().await.map_err(|e| e.to_string())
}
#[component]
pub fn Setup(mut state: HubState, orientation: bool) -> Element {
    let mut name = use_signal(String::new);
    let mut slug = use_signal(move || {
        if !orientation {
            return String::new();
        }
        let current = state.active_project_id();
        state
            .bundle
            .read()
            .projects
            .iter()
            .find(|p| p.id == current)
            .and_then(|p| p.extra.get("start_here_doc_id"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    });
    let mut actor = use_signal(String::new);
    let mut secret = use_signal(String::new);
    let mut error = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let project = state.active_project_id().to_string();
    let bundle = state.bundle.read();
    let title = if orientation {
        "Set Start here"
    } else {
        "Create a project"
    };
    let submit = if orientation {
        "Save selection"
    } else {
        "Create and open"
    };
    let disabled = busy()
        || actor().trim().is_empty()
        || secret().is_empty()
        || (!orientation && (name().trim().is_empty() || slug().is_empty()));
    rsx! {
        div { class: "modal-body hub-form",
            if cfg!(feature="readability"){button{class:"close-btn form-close","aria-label":"Close",onclick:move |_|state.modal.set(None),"×"}}
            h2 { "{title}" }
            if orientation {
                label {
                    "Orientation document"
                    select {
                        value: "{slug}",
                        onchange: move | e | slug
                                .set(e.value()),
                        option { value: "", "Clear designation" }
                        for doc in bundle
                            .docs
                            .iter()
                            .filter(|d| d.version.status == pioneer_hub_contract::VersionStatus::Active)
                        {
                            option { value: "{doc.id}", selected: doc.id.as_str() == slug(), "{doc.title}" }
                        }
                    }
                }
            } else {
                label {
                    "Project name"
                    input {
                        id: "newName",
                        value: "{name}",
                        oninput: move |e| name.set(e.value()),
                    }
                }
                label {
                    "Project slug"
                    input {
                        id: "newSlug",
                        placeholder: "lowercase-words",
                        value: "{slug}",
                        oninput: move |e| slug.set(e.value()),
                    }
                }
                p {
                    "Starts with Launch, a General epic and a General component. Epics describe lasting capabilities. Components describe work areas."
                }
            }
            label {
                "Your name"
                input {
                    id: "setupActor",
                    value: "{actor}",
                    oninput: move |e| actor.set(e.value()),
                }
            }
            label {
                if cfg!(feature="readability"){"Hub setup key · provided by your local administrator"}else{"Project capability"}
                input {
                    id: "setupKey",
                    r#type: "password",
                    autocomplete: "off",
                    oninput: move | e |
                            secret.set(e.value()),
                }
            }
            if !error().is_empty() {
                p { role: "alert", "{error}" }
            }
            div {
                button { disabled: busy(), onclick: move |_| state.modal.set(None), "Cancel" }
                button {
                    id: "setupSubmit",
                    disabled,
                    onclick: move |_| {
                        let project = project.clone();
                        busy.set(true);
                        spawn(async move {
                            let (request, data, target) = if orientation {
                                (
                                    Request::patch(&crate::api::hub_api_url(&format!(
                                        "api/projects/{}/start-here",
                                        crate::api::encode_param(&project)
                                    ))),
                                    json!(
                                        { "by" : actor(), "start_here_doc_id" : if slug().is_empty() {
                                        None } else { Some(slug()) } }
                                    ),
                                    project,
                                )
                            } else {
                                (
                                    Request::post(&crate::api::hub_api_url("api/projects"))
                                        .header("Idempotency-Key", &format!("board-{}", slug())),
                                    json!({ "name" : name(), "slug" : slug(), "by" : actor() }),
                                    slug(),
                                )
                            };
                            let result = send(
                                    request.header("Authorization", &format!("Bearer {}", secret())),
                                    data,
                                )
                                .await;
                            busy.set(false);
                            match result {
                                Err(e) => error.set(e),
                                Ok(_) => {
                                    state.close_drawer();
                                    if !orientation {
                                        state.view.set(crate::state::ActiveView::Cockpit);
                                    }
                                    state.modal.set(None);
                                    state.refresh(Some(target));
                                }
                            }
                        });
                    },
                    "{submit}"
                }
            }
        }
    }
}
#[component]
pub fn Review(mut state: HubState, id: String) -> Element {
    let mut actor = use_signal(String::new);
    let mut confirmed = use_signal(|| false);
    let mut error = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let project = state.active_project_id().to_string();
    let url = crate::api::hub_api_url(&format!(
        "api/stories/{}/review?project={}",
        crate::api::encode_param(&id),
        crate::api::encode_param(&project),
    ));
    let record = use_resource(move || {
        let url = url.clone();
        async move {
            Request::get(&url)
                .send()
                .await
                .ok()?
                .json::<Value>()
                .await
                .ok()
        }
    });
    let context = record.read().clone().flatten().unwrap_or_default();
    let mut inputs = use_signal(|| json!({}));
    let mut choice = use_signal(String::new);
    let mut deviations = use_signal(Vec::<Value>::new);
    let fields = [
        ("implementer", "Implemented by"),
        ("skeptic", "Independent reviewer"),
        ("reference", "PASS reference (mail or document)"),
        ("delivery_revision", "Delivery revision"),
    ];
    let detail_fields = [
        ("section", "Design section"),
        ("deviation", "What changed"),
        ("justification", "Justification"),
        ("evidence", "Evidence reference"),
        ("preserved_intent", "How the original intent is preserved"),
    ];
    let mut r = inputs();
    let designs = context["designs"].as_array().cloned().unwrap_or_default();
    let design = designs.iter().find(|d| d["id"] == r["design_doc_id"]);
    let hash = design
        .and_then(|d| d["sha256"].as_str())
        .unwrap_or_default()
        .to_owned();
    let complete = |v: &Value| v.as_str().is_some_and(|s| !s.trim().is_empty());
    let ready = complete(&context["story_revision"])
        && !hash.is_empty()
        && fields.iter().all(|(key, _)| complete(&r[*key]))
        && !r["implementer"]
            .as_str()
            .unwrap()
            .trim()
            .eq_ignore_ascii_case(r["skeptic"].as_str().unwrap().trim())
        && (choice() == "none"
            || (choice() == "some"
                && !deviations.read().is_empty()
                && deviations
                    .read()
                    .iter()
                    .all(|d| detail_fields.iter().all(|(key, _)| complete(&d[*key])))));
    r["project_id"] = json!(project);
    r["story_id"] = json!(id);
    r["story_revision"] = context["story_revision"].clone();
    r["verdict"] = json!("PASS");
    r["design_revision"] = json!(hash);
    r["no_deviations"] = json!(choice() == "none");
    r["deviations"] = json!(deviations());
    rsx! {
        div {class:"modal-body hub-form",
            if cfg!(feature="readability"){button{class:"close-btn form-close","aria-label":"Close",onclick:move |_|state.modal.set(None),"×"}}
            h2{"Independent review before On Test"}
            p{"{id} · Hub records your declaration. It does not authenticate the reviewer."}
            if record.read().is_none(){
                p{role:"status","Loading project designs…"}
            }else if designs.is_empty(){
                p{role:"alert","No active local design with a revision available. Check the project and reopen this form."}
            }
            fieldset {class:"review-inputs",disabled:busy(),
                label{"Attested by"
                    input{id:"attester",value:"{actor}",oninput:move|e|{actor.set(e.value());confirmed.set(false);}}
                }
                for (key,label) in fields{
                    label{key:"{key}","{label}"
                        input{id:"review-{key}",value:r[key].as_str().unwrap_or_default().to_owned(),
                            oninput:move|e|{inputs.write()[key]=json!(e.value());confirmed.set(false);}
                        }
                    }
                }
                label{"Original settled design"
                    select{id:"review-design",onchange:move|e|{inputs.write()["design_doc_id"]=json!(e.value());confirmed.set(false);},
                        option{value:"","Choose a project document"}
                        for d in designs.iter(){
                            option{value:d["id"].as_str().unwrap_or_default().to_owned(),
                                {format!("{} · {}",d["title"].as_str().unwrap_or_default(),d["id"].as_str().unwrap_or_default())}
                            }
                        }
                    }
                }
                if !hash.is_empty(){if cfg!(feature="readability"){ details{class:"full",summary{"Design checksum"} code{"{hash}"}} }else{small{class:"full","Design SHA-256 · {hash}"}}}
                label{class:"full","Deviations from the design"
                    select{id:"review-deviations",onchange:move|e|{
                        choice.set(e.value());confirmed.set(false);
                        deviations.set(if e.value()=="some"{vec![json!({})]}else{vec![]});
                    },
                        option{value:"","Choose one"}
                        option{value:"none","No deviations"}
                        option{value:"some","Document deviations"}
                    }
                }
                for (idx,item) in deviations().into_iter().enumerate(){
                    fieldset{class:"review-inputs full",key:"dev-{idx}",
                        legend{"Deviation {idx+1}"}
                        for (key,label) in detail_fields{
                            label{key:"{key}","{label}"
                                input{id:"dev-{idx}-{key}",value:item[key].as_str().unwrap_or_default().to_owned(),
                                    oninput:move|e|{deviations.write()[idx][key]=json!(e.value());confirmed.set(false);}
                                }
                            }
                        }
                        if deviations.read().len()>1{
                            button{onclick:move |_|{deviations.write().remove(idx);confirmed.set(false);},"Remove deviation"}
                        }
                    }
                }
                if choice()=="some"{
                    button{onclick:move |_|{deviations.write().push(json!({}));confirmed.set(false);},"Add deviation"}
                }
                label{class:"full",
                    input{r#type:"checkbox",id:"attestation",checked:confirmed(),onchange:move|e|confirmed.set(e.checked())}
                    "I confirm an independent reviewer passed this delivery against the original settled design and acceptance criteria. Every deviation has documented justification and preserves the original intent."
                }
            }
            if !error().is_empty() {
                p { role: "alert", "{error}" }
            }
            div {
                button { disabled: busy(), onclick: move |_| state.modal.set(None), "Cancel" }
                button {
                    id: "confirmReview",
                    disabled: busy() ||! ready ||! confirmed() || actor().trim()
                            .is_empty(),
                    onclick: move |_| {
                        let id = id.clone();
                        let project = project.clone();
                        let data = json!(
                            { "by" : actor(), "project_id" : project, "stage" : "on_test",
                            "skeptic_review" : { "evidence" : r, "independent_review" : confirmed(),
                            "deviations_justified" : confirmed(), "intent_preserved" : confirmed() } }
                        );
                        busy.set(true);
                        spawn(async move {
                            let result = send(
                                    Request::patch(&crate::api::hub_api_url(&format!(
                                        "api/stories/{}",
                                        crate::api::encode_param(&id)
                                    ))),
                                    data,
                                )
                                .await;
                            busy.set(false);
                            match result {
                                Err(e) => {
                                    confirmed.set(false);
                                    error.set(e)
                                }
                                Ok(v) => {
                                    if let Ok(detail) = serde_json::from_value::<
                                        pioneer_hub_contract::StoryView,
                                    >(v["data"].clone()) {
                                        if state.selected_story_id.read().as_ref() == Some(&id) {
                                            state.selected_story_detail.set(Some(detail.clone()));
                                        }
                                        state.reader_story_detail.set(Some((id, detail)));
                                    }
                                    state.modal.set(None);
                                    state.refresh(Some(project));
                                }
                            }
                        });
                    },
                    "Move to On Test"
                }
            }
        }
    }
}

#[component]
pub fn History(receipts: Value) -> Element {
    rsx! {
        details { class: "hub-history",
            summary { "Review attestations" }
            for row in receipts.as_array().into_iter().flatten().rev() {
                {
                    let r = &row["attestation"]["evidence"];
                    let field = |v: &Value| v.as_str().unwrap_or_default().to_owned();
                    rsx! {
                        article {
                            strong { {format!("{} attested on {}", field(&row["by"]), field(&row["at"]))} }
                            p {
                                {
                                    format!(
                                        "{} → On Test · {} PASS · {}",
                                        field(&row["from"]),
                                        field(&r["skeptic"]),
                                        field(&r["reference"]),
                                    )
                                }
                            }
                            p {
                                {
                                    format!(
                                        "Delivery {} by {}",
                                        field(&r["delivery_revision"]),
                                        field(&r["implementer"]),
                                    )
                                }
                            }
                            p {
                                {
                                    format!(
                                        "Design {} · {}",
                                        field(&r["design_doc_id"]),
                                        field(&r["design_revision"]),
                                    )
                                }
                            }
                            if r["no_deviations"] == true {
                                p { "No deviations" }
                            }
                            for change in r["deviations"].as_array().into_iter().flatten() {
                                p {
                                    {
                                        format!(
                                            "{} · {}. {}. Preserved intent — {}. Evidence — {}",
                                            field(&change["section"]),
                                            field(&change["deviation"]),
                                            field(&change["justification"]),
                                            field(&change["preserved_intent"]),
                                            field(&change["evidence"]),
                                        )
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
