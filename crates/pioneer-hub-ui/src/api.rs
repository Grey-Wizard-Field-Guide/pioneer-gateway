//! Live HTTP JSON client for Pioneer Hub `/api/*` endpoints (read + validated writes).
//!
//! Zero hardcoded sample data: every entity and live probe comes straight from
//! `pioneer-hub-server` deserialized into `pioneer-hub-contract` structs.

use gloo_net::http::Request;
use pioneer_hub_contract::{
    ApiEnvelope, Asset, ComponentView, CreateTaskRequest, Decision, Doc, DocContentView, EpicView,
    LiveState, Project, ReleaseView, ResolveDecisionRequest, SCHEMA_VERSION, Story, StoryView,
    Task, UpdateStoryRequest, UpdateTaskRequest,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Complete live snapshot for the active project fetched from `/api/*`.
#[derive(Debug, Clone, PartialEq)]
pub struct HubBundle {
    #[cfg(feature="hub_workflow_clarity")]
    pub workflow: Option<serde_json::Value>,
    pub schema_version: u32,
    pub generated_at: String,
    pub projects: Vec<Project>,
    pub live: LiveState,
    pub releases: Vec<ReleaseView>,
    pub components: Vec<ComponentView>,
    pub epics: Vec<EpicView>,
    pub stories: Vec<Story>,
    pub tasks: Vec<Task>,
    pub decisions: Vec<Decision>,
    pub docs: Vec<Doc>,
    pub assets: Vec<Asset>,
}

impl Default for HubBundle {
    fn default() -> Self {
        Self {
            #[cfg(feature="hub_workflow_clarity")]
            workflow: None,
            schema_version: SCHEMA_VERSION,
            generated_at: String::new(),
            projects: Vec::new(),
            live: LiveState::default(),
            releases: Vec::new(),
            components: Vec::new(),
            epics: Vec::new(),
            stories: Vec::new(),
            tasks: Vec::new(),
            decisions: Vec::new(),
            docs: Vec::new(),
            assets: Vec::new(),
        }
    }
}

fn format_api_error(method: &str, url: &str, status: u16, body: &str) -> String {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(body)
        && let Some(msg) = val.get("error").and_then(|v| v.as_str())
    {
        return format!("HTTP {status}: {msg}");
    }
    if body.trim().is_empty() {
        format!("{method} {url} returned HTTP {status}")
    } else {
        format!("{method} {url} returned HTTP {status}: {body}")
    }
}

async fn decode_envelope<T: DeserializeOwned>(
    method: &str,
    url: &str,
    resp: gloo_net::http::Response,
) -> Result<ApiEnvelope<T>, String> {
    if !resp.ok() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format_api_error(method, url, status, &body));
    }

    let text = resp
        .text()
        .await
        .map_err(|e| format!("{method} {url} body read error: {e}"))?;

    serde_json::from_str::<ApiEnvelope<T>>(&text)
        .map_err(|e| format!("{method} {url} JSON decode error: {e}"))
}

async fn get_envelope<T: DeserializeOwned>(url: &str) -> Result<ApiEnvelope<T>, String> {
    let resp = Request::get(url)
        .send()
        .await
        .map_err(|e| format!("GET {url} failed: {e}"))?;
    decode_envelope("GET", url, resp).await
}

async fn post_envelope<B: Serialize, T: DeserializeOwned>(
    url: &str,
    body: &B,
) -> Result<ApiEnvelope<T>, String> {
    let payload =
        serde_json::to_string(body).map_err(|e| format!("POST {url} encode error: {e}"))?;
    let req = Request::post(url)
        .header("Content-Type", "application/json")
        .body(payload)
        .map_err(|e| format!("POST {url} build error: {e}"))?;
    let resp = req
        .send()
        .await
        .map_err(|e| format!("POST {url} failed: {e}"))?;
    decode_envelope("POST", url, resp).await
}

async fn patch_envelope<B: Serialize, T: DeserializeOwned>(
    url: &str,
    body: &B,
) -> Result<ApiEnvelope<T>, String> {
    let payload =
        serde_json::to_string(body).map_err(|e| format!("PATCH {url} encode error: {e}"))?;
    let req = Request::patch(url)
        .header("Content-Type", "application/json")
        .body(payload)
        .map_err(|e| format!("PATCH {url} build error: {e}"))?;
    let resp = req
        .send()
        .await
        .map_err(|e| format!("PATCH {url} failed: {e}"))?;
    decode_envelope("PATCH", url, resp).await
}

pub(crate) fn encode_param(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "%{b:02X}");
            }
        }
    }
    out
}

/// Resolve a relative Hub API path (e.g. `api/projects`) against a document `baseURI`,
/// returning a root-relative path under the active mount prefix (e.g.
/// `/features/pioneer-hub-preview/hub/api/projects` or `/api/projects`).
pub fn resolve_hub_api_url(base_uri: &str, path: &str) -> String {
    let rel = path.trim_start_matches("./").trim_start_matches('/');
    let without_frag = base_uri.split('#').next().unwrap_or("");
    let without_query = without_frag.split('?').next().unwrap_or("");
    let pathname = if let Some(idx) = without_query.find("://") {
        let after_scheme = &without_query[idx + 3..];
        match after_scheme.find('/') {
            Some(slash) => &after_scheme[slash..],
            None => "/",
        }
    } else if without_query.starts_with('/') {
        without_query
    } else {
        "/"
    };
    let dir = match pathname.rfind('/') {
        Some(last_slash) => &pathname[..=last_slash],
        None => "/",
    };
    format!("{dir}{rel}")
}

/// Resolve a Hub API path relative to `window.document.baseURI`.
pub fn hub_api_url(path: &str) -> String {
    let base = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.base_uri().ok().flatten())
        .unwrap_or_default();
    if base.is_empty() {
        resolve_hub_api_url("/", path)
    } else {
        resolve_hub_api_url(&base, path)
    }
}

/// Fetch all projects from `GET <base>/api/projects`.
pub async fn fetch_projects() -> Result<Vec<Project>, String> {
    let env: ApiEnvelope<Vec<Project>> = get_envelope(&hub_api_url("api/projects")).await?;
    Ok(env.data)
}

/// Fetch the full live read snapshot for a project from `<base>/api/*`.
pub async fn fetch_project_bundle(
    projects: Vec<Project>,
    project_id: &str,
) -> Result<HubBundle, String> {
    let p = encode_param(project_id);

    let live_env: ApiEnvelope<LiveState> =
        get_envelope(&hub_api_url(&format!("api/live?project={p}"))).await?;
    let releases_env: ApiEnvelope<Vec<ReleaseView>> = get_envelope(&hub_api_url(&format!(
        "api/releases?project={p}{}",
        if cfg!(feature = "release_completion") {
            "&include_archived=true"
        } else {
            ""
        }
    )))
    .await?;
    let components_env: ApiEnvelope<Vec<ComponentView>> =
        get_envelope(&hub_api_url(&format!("api/components?project={p}"))).await?;
    let epics_env: ApiEnvelope<Vec<EpicView>> =
        get_envelope(&hub_api_url(&format!("api/epics?project={p}"))).await?;
    let stories_env: ApiEnvelope<Vec<Story>> =
        get_envelope(&hub_api_url(&format!("api/stories?project={p}"))).await?;
    let tasks_env: ApiEnvelope<Vec<Task>> =
        get_envelope(&hub_api_url(&format!("api/tasks?project={p}"))).await?;
    let decisions_env: ApiEnvelope<Vec<Decision>> =
        get_envelope(&hub_api_url(&format!("api/decisions?project={p}"))).await?;
    let docs_env: ApiEnvelope<Vec<Doc>> =
        get_envelope(&hub_api_url(&format!("api/docs?project={p}"))).await?;
    let assets_env: ApiEnvelope<Vec<Asset>> =
        get_envelope(&hub_api_url(&format!("api/assets?project={p}"))).await?;

    #[cfg(feature="hub_workflow_clarity")]
    let workflow=match Request::get(&hub_api_url(&format!("api/workflow?project={p}"))).send().await.map_err(|e|e.to_string())? {
        r if r.status()==404=>None,
        r if r.ok()=>Some(r.json::<ApiEnvelope<serde_json::Value>>().await.map_err(|e|e.to_string())?.data),
        _=>return Err("Workflow unavailable. Refresh before making changes.".into())
    };
    Ok(HubBundle {
        #[cfg(feature="hub_workflow_clarity")]
        workflow,
        schema_version: live_env.schema_version,
        generated_at: live_env.generated_at,
        projects,
        live: live_env.data,
        releases: releases_env.data,
        components: components_env.data,
        epics: epics_env.data,
        stories: stories_env.data,
        tasks: tasks_env.data,
        decisions: decisions_env.data,
        docs: docs_env.data,
        assets: assets_env.data,
    })
}

/// Fetch live enriched Story detail (including live feature flag state) from `GET <base>/api/stories/{id}`.
pub async fn fetch_story_detail(project_id: &str, story_id: &str) -> Result<StoryView, String> {
    let p = encode_param(project_id);
    let sid = encode_param(story_id);
    let env: ApiEnvelope<StoryView> =
        get_envelope(&hub_api_url(&format!("api/stories/{sid}?project={p}"))).await?;
    Ok(env.data)
}

/// Fetch resolved doc content (markdown body or legacy `:8440` href) from `GET <base>/api/docs/{id}`.
pub async fn fetch_doc_content(project_id: &str, doc_id: &str) -> Result<DocContentView, String> {
    let p = encode_param(project_id);
    let did = encode_param(doc_id);
    let env: ApiEnvelope<DocContentView> =
        get_envelope(&hub_api_url(&format!("api/docs/{did}?project={p}"))).await?;
    Ok(env.data)
}

/// Resolve (or re-open when `chosen` is `None`) a Decision via `POST <base>/api/decisions/{id}/resolve`.
pub async fn resolve_decision(
    decision_id: &str,
    req: &ResolveDecisionRequest,
) -> Result<Decision, String> {
    let did = encode_param(decision_id);
    let env: ApiEnvelope<Decision> =
        post_envelope(&hub_api_url(&format!("api/decisions/{did}/resolve")), req).await?;
    Ok(env.data)
}

/// Update a Story's stage, release, rank, blocked reason, try note, or flag via `PATCH <base>/api/stories/{id}`.
pub async fn update_story(story_id: &str, req: &UpdateStoryRequest) -> Result<StoryView, String> {
    let sid = encode_param(story_id);
    let env: ApiEnvelope<StoryView> =
        patch_envelope(&hub_api_url(&format!("api/stories/{sid}")), req).await?;
    Ok(env.data)
}

/// Create a new Task or Bug under a Story via `POST <base>/api/tasks`.
pub async fn create_task(req: &CreateTaskRequest) -> Result<Task, String> {
    let env: ApiEnvelope<Task> = post_envelope(&hub_api_url("api/tasks"), req).await?;
    Ok(env.data)
}

/// Update a Task's stage, owner, or blocked reason via `PATCH <base>/api/tasks/{id}`.
pub async fn update_task(task_id: &str, req: &UpdateTaskRequest) -> Result<Task, String> {
    let tid = encode_param(task_id);
    let env: ApiEnvelope<Task> =
        patch_envelope(&hub_api_url(&format!("api/tasks/{tid}")), req).await?;
    Ok(env.data)
}

impl HubBundle {
 pub fn clarity(&self)->bool{
    #[cfg(feature="hub_workflow_clarity")]
    return self.workflow.is_some();
    #[cfg(not(feature="hub_workflow_clarity"))]
    false
 }
 pub fn workflow_status(&self,_id:&str)->Option<&str>{
    #[cfg(feature="hub_workflow_clarity")]
    return self.workflow.as_ref()?["stories"][_id]["status"].as_str();
    #[cfg(not(feature="hub_workflow_clarity"))]
    None
 }
}

pub async fn release_status(project:String,id:String,completed:bool)->Result<(),String>{
    let _:ApiEnvelope<serde_json::Value>=post_envelope(&hub_api_url(&format!("api/releases/{}/status",encode_param(&id))),&serde_json::json!({"project_id":project,"completed":completed,"by":"Local browser"})).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::resolve_hub_api_url;

    #[test]
    fn resolves_under_gateway_preview_prefix_and_standalone_root() {
        assert_eq!(
            resolve_hub_api_url(
                "http://127.0.0.1:8318/features/pioneer-hub-preview/hub/",
                "api/projects"
            ),
            "/features/pioneer-hub-preview/hub/api/projects"
        );
        assert_eq!(
            resolve_hub_api_url(
                "http://127.0.0.1:8318/features/pioneer-hub-preview/hub/?embed=1#project=pioneer",
                "api/stories/s1?project=pioneer"
            ),
            "/features/pioneer-hub-preview/hub/api/stories/s1?project=pioneer"
        );
        assert_eq!(
            resolve_hub_api_url(
                "http://127.0.0.1:8318/features/pioneer-hub-preview/hub/index.html",
                "api/live?project=pioneer"
            ),
            "/features/pioneer-hub-preview/hub/api/live?project=pioneer"
        );
        assert_eq!(
            resolve_hub_api_url("http://127.0.0.1:8491/", "api/projects"),
            concat!("/", "api/projects")
        );
        assert_eq!(
            resolve_hub_api_url("http://127.0.0.1:8491", "api/projects"),
            concat!("/", "api/projects")
        );
    }
}
