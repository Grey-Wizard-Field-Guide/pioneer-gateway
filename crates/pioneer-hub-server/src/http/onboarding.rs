//! Local agent bootstrap. Disabled unless configured with a private creation capability.
use super::*;
use serde_json::{Value, json};

fn setup_result(p: &Project) -> Value {
    let mut out = json!(p);
    if let Some(info) = p.extra.get("bootstrap") {
        out["board_url"] = info["board_url"].clone();
        out["ids"] = info["ids"].clone();
    }
    out
}

fn setup_error(field: &str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"error":field,"code":"invalid_structure"})),
    )
        .into_response()
}
use axum::{Extension, http::HeaderMap};
use pioneer_hub_contract::{Component, Epic, Release};
use sha2::{Digest, Sha256};

impl HubState {
    pub fn enable_project_creation(&mut self, key: String) -> Result<(), ServerError> {
        if key.len() < 32 || !key.bytes().all(|c| c.is_ascii_graphic()) {
            return Err(ServerError::BadRequest("invalid creation key".into()));
        }
        self.creation_key = Some(Arc::new(key));
        Ok(())
    }
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Setup {
    slug: String,
    name: String,
    description: String,
    by: String,
    releases: Vec<Release>,
    epics: Vec<Epic>,
    components: Vec<Component>,
}

pub(super) fn safe(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes()
            .all(|x| x.is_ascii_lowercase() || x.is_ascii_digit() || x == b'-')
}

pub(super) fn authorized(headers: &HeaderMap, key: &str) -> bool {
    capability(headers, key, cfg!(feature = "project_setup"))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= (x ^ y) as usize;
    }
    diff == 0
}

pub(super) fn capability(headers: &HeaderMap, key: &str, browser: bool) -> bool {
    let expected = format!("Bearer {key}");
    (!headers.contains_key(header::ORIGIN)
        || (browser
            && headers
                .get(header::HOST)
                .and_then(|h| h.to_str().ok())
                .is_some_and(|host| {
                    let local = host
                        .split(':')
                        .next()
                        .is_some_and(|s| matches!(s, "127.0.0.1" | "localhost"));
                    local
                        && headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
                            == Some(format!("http://{host}").as_str())
                })))
        && headers
            .get(header::AUTHORIZATION)
            .is_some_and(|v| constant_time_eq(v.as_bytes(), expected.as_bytes()))
}

pub(super) async fn create(
    State(state): State<HubState>,
    Extension(key): Extension<Arc<String>>,
    headers: HeaderMap,
    Json(mut raw): Json<Value>,
) -> Result<Response, ServerError> {
    if !authorized(&headers, &key) {
        return Ok(StatusCode::FORBIDDEN.into_response());
    }
    let modern = cfg!(feature = "project_setup");
    let mut token = None;
    if modern {
        let Some(key) = headers
            .get("idempotency-key")
            .and_then(|s| s.to_str().ok())
            .filter(|s| !s.trim().is_empty() && s.len() <= 128)
        else {
            return Ok(setup_error("Idempotency-Key required"));
        };
        token = Some(format!("{:x}", Sha256::digest(key.as_bytes())));
        let Some(pid) = raw["slug"].as_str().map(String::from) else {
            return Ok(setup_error("slug required"));
        };
        if !safe(&pid)
            || matches!(
                pid.as_str(),
                "api" | "assets" | "projects" | "static" | "releases" | "admin" | "new" | "index"
            )
        {
            return Ok(setup_error("invalid or reserved slug"));
        }
        if raw.get("actor").is_some() && raw.get("by").is_none() {
            raw["by"] = raw.as_object_mut().unwrap().remove("actor").unwrap();
        }
        if raw.get("description").is_none() {
            raw["description"] = json!("");
        }
        if let Some(workspace) = raw.as_object_mut().unwrap().remove("workspace") {
            let Some(path) = workspace.as_str() else {
                return Ok(setup_error("workspace must be text"));
            };
            raw["description"] = json!(format!(
                "{}\nWorkspace: {}",
                raw["description"].as_str().unwrap_or_default(),
                path
            ));
        }
        for (kind, id, label) in [
            ("releases", "launch", "name"),
            ("epics", "general", "title"),
            ("components", "general", "name"),
        ] {
            if raw.get(kind).is_none() {
                raw[kind] = json!([{"id":format!("{pid}-{kind}-{id}"),(label):if kind=="releases"{"Launch"}else{"General"}}]);
            }
            let Some(items) = raw[kind].as_array_mut() else {
                return Ok(setup_error(kind));
            };
            if items.is_empty() || items.len() > 128 {
                return Ok(setup_error(kind));
            }
            let mut seen = std::collections::HashSet::new();
            for item in items {
                let Some(id) = item["id"].as_str().map(String::from) else {
                    return Ok(setup_error("child id required"));
                };
                if !safe(&id)
                    || !seen.insert(id.clone())
                    || item.get("project_id").is_some_and(|p| p != &pid)
                    || item[label].as_str().is_none_or(|s| s.trim().is_empty())
                {
                    return Ok(setup_error(kind));
                }
                item["project_id"] = json!(pid);
                if kind != "releases" {
                    if item.get("slug").is_none() {
                        item["slug"] = json!(id);
                    }
                    if !item["slug"].as_str().is_some_and(safe) {
                        return Ok(setup_error("invalid child slug"));
                    }
                }
            }
        }
    }
    let req: Setup = match serde_json::from_value(raw) {
        Ok(v) => v,
        Err(e) => return Ok(setup_error(&e.to_string())),
    };
    if !safe(&req.slug)
        || req.name.trim().is_empty()
        || req.by.trim().is_empty()
        || req.epics.is_empty()
        || req.releases.is_empty()
        || req.components.is_empty()
    {
        if modern {
            return Ok(setup_error("slug, name and actor required"));
        }
        return Err(ServerError::BadRequest(
            "supply a valid project slug, name, actor, releases, epics and components".into(),
        ));
    }
    let pid = ProjectId::new(&req.slug);
    let fingerprint = format!("{:x}", Sha256::digest(serde_json::to_vec(&req)?));
    let now = state.now();
    let mut project = Project {
        id: pid.clone(),
        slug: req.slug.clone(),
        name: req.name.trim().into(),
        description: req.description,
        created_at: Some(now.clone()),
        updated_at: Some(now.clone()),
        archived_at: None,
        extra: BTreeMap::from([("setup_sha256".into(), serde_json::json!(fingerprint))]),
    };
    if let Some(ref hash) = token {
        macro_rules! ids {
            ($items:expr) => {
                $items
                    .iter()
                    .map(|v| (v.id.to_string(), v.id.to_string()))
                    .collect::<BTreeMap<_, _>>()
            };
        }
        project.extra.insert("bootstrap".into(),json!({"key_sha256":hash,"board_url":format!("/#project={}&view=cockpit",req.slug),"ids":{"project":pid,"releases":ids!(req.releases),"epics":ids!(req.epics),"components":ids!(req.components)}}));
    }
    let mut records = vec![EventRecord::from_entity(
        1,
        &now,
        &req.by,
        &req.slug,
        EntityKind::Project,
        &project,
    )?];
    macro_rules! add {
        ($items:expr,$kind:ident,$label:ident) => {
            for item in &$items {
                if item.project_id != pid
                    || !safe(item.id.as_str())
                    || item.archived_at.is_some()
                    || item.$label.trim().is_empty()
                {
                    return Err(ServerError::BadRequest("invalid initial entity".into()));
                }
                records.push(EventRecord::from_entity(
                    records.len() as u64 + 1,
                    &now,
                    &req.by,
                    item.id.as_str(),
                    EntityKind::$kind,
                    item,
                )?);
            }
        };
    }
    add!(req.releases, Release, name);
    add!(req.epics, Epic, title);
    add!(req.components, Component, name);
    let dataset = DataSet {
        projects: vec![project.clone()],
        releases: req.releases,
        epics: req.epics,
        components: req.components,
        ..Default::default()
    };
    if let Err(e) = validate_dataset(&dataset) {
        if modern {
            return Ok(setup_error(&e.to_string()));
        }
        return Err(e);
    }
    let mut registry = state
        .projects
        .write()
        .map_err(|_| ServerError::Projection("registry lock".into()))?;
    for entry in registry.values() {
        let handle = entry
            .inner
            .read()
            .map_err(|_| ServerError::Projection("project lock".into()))?;
        if let Some(hash) = &token
            && handle.dataset.projects.iter().any(|p| {
                p.extra
                    .get("bootstrap")
                    .is_some_and(|b| b["key_sha256"] == *hash)
                    && p.id != pid
            })
        {
            return Ok(StatusCode::CONFLICT.into_response());
        }
        if let Some(old) = handle
            .dataset
            .projects
            .iter()
            .find(|p| p.id == pid || p.slug.eq_ignore_ascii_case(&req.slug))
        {
            if old.extra.get("setup_sha256").and_then(|x| x.as_str()) == Some(&fingerprint)
                && (!modern
                    || old
                        .extra
                        .get("bootstrap")
                        .and_then(|b| b["key_sha256"].as_str())
                        == token.as_deref())
            {
                return Ok(Json(state.envelope(Some(pid), setup_result(old))).into_response());
            }
            return Ok(StatusCode::CONFLICT.into_response());
        }
    }
    let root = state.data_dir.join("projects");
    fs::create_dir_all(&root)?;
    let project_dir = root.join(&req.slug);
    if project_dir.try_exists()? {
        return Ok(StatusCode::CONFLICT.into_response());
    }
    let stage = tempfile::tempdir_in(&state.data_dir)?;
    for sub in ["docs", "assets"] {
        fs::create_dir(stage.path().join(sub))?;
    }
    let open = |dir: &Path| -> Result<ProjectHandle, ServerError> {
        let log = EventLog::open(dir)?;
        let projection = SqliteProjectionStore::open_with_schema_version(
            dir.join("index.sqlite"),
            state.projection_schema_version,
        )?;
        projection.sync_from_log(&log)?;
        let dataset = projection.load_dataset()?;
        validate_dataset(&dataset)?;
        #[cfg(feature="hub_workflow_clarity")]
        if state.workflow.is_some(){workflow::journal::rebuild(dir,&req.slug)?;}
        Ok(ProjectHandle {
            #[cfg(feature="hub_workflow_clarity")]
    workflow: Vec::new(),
            #[cfg(feature="priority_ranking")]
            priorities: None,
            project_dir: dir.into(),
            log,
            projection,
            dataset,
        })
    };
    EventLog::open(stage.path())?.append(&records)?;
    let verified = open(stage.path())?;
    if verified.dataset.projects != dataset.projects
        || verified.dataset.stories.len() != 0
        || verified.dataset.epics.len() != dataset.epics.len()
        || verified.dataset.components.len() != dataset.components.len()
        || verified.dataset.releases.len() != dataset.releases.len()
    {
        return Err(ServerError::Projection("bootstrap replay mismatch".into()));
    }
    drop(verified);
    #[cfg(feature = "project_setup")]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        match renameat_with(CWD, stage.path(), CWD, &project_dir, RenameFlags::NOREPLACE) {
            Ok(()) => {}
            Err(rustix::io::Errno::EXIST) => return Ok(StatusCode::CONFLICT.into_response()),
            Err(e) => return Err(ServerError::Io(e.into())),
        }
    }
    #[cfg(not(feature = "project_setup"))]
    fs::rename(stage.path(), &project_dir)?;
    let handle = open(&project_dir)?;
    #[cfg(feature="priority_ranking")]
    let handle = state.prepare_priorities(handle)?;
    registry.insert(
        req.slug,
        Arc::new(ProjectEntry {
            write_lock: Mutex::new(()),
            inner: RwLock::new(handle),
        }),
    );
    Ok((
        StatusCode::CREATED,
        Json(state.envelope(Some(pid), setup_result(&project))),
    )
        .into_response())
}
