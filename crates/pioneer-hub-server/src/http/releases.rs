//! Authorized creation of a release within one existing project.
use super::*;
use pioneer_hub_contract::Release;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Create {
    project_id: ProjectId,
    id: String,
    name: String,
    #[serde(default)]
    theme: String,
    by: String,
}

pub(super) async fn create(
    State(state): State<HubState>,
    headers: axum::http::HeaderMap,
    Json(req): Json<Create>,
) -> Result<Response, ServerError> {
    if !state
        .creation_key
        .as_ref()
        .is_some_and(|key| onboarding::authorized(&headers, key))
    {
        return Ok(StatusCode::FORBIDDEN.into_response());
    }
    if req.id.len() > 80
        || !req.id.split('.').all(onboarding::safe)
        || req.name.trim().is_empty()
        || req.by.trim().is_empty()
    {
        return Err(ServerError::BadRequest(
            "Supply a release ID (such as 0.2.0), name and actor".into(),
        ));
    }
    let (pid, _, _, result) =
        state.commit_project_mutation(&req.project_id, |pid, ds, seq, ts| {
            let id = ReleaseId::new(&req.id);
            if ds
                .releases
                .iter()
                .any(|r| r.id == id || r.name.trim().eq_ignore_ascii_case(req.name.trim()))
            {
                return Ok((vec![], None));
            }
            let sort_order = ds
                .releases
                .iter()
                .map(|r| r.sort_order)
                .max()
                .unwrap_or(0)
                .checked_add(1)
                .ok_or_else(|| ServerError::BadRequest("Release order exhausted".into()))?;
            let release = Release {
                id,
                project_id: pid.clone(),
                name: req.name.trim().into(),
                theme: req.theme.trim().into(),
                gates: vec![],
                sort_order,
                target_date: None,
                archived_at: None,
                extra: Default::default(),
            };
            let event = EventRecord::from_entity(
                seq + 1,
                ts,
                req.by.trim(),
                release.id.as_str(),
                EntityKind::Release,
                &release,
            )?;
            ds.releases.push(release.clone());
            Ok((vec![event], Some(release)))
        })?;
    match result {
        Some(release) => Ok((
            StatusCode::CREATED,
            Json(state.envelope(Some(pid), release)),
        )
            .into_response()),
        None => Ok((
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error":"Release already exists"})),
        )
            .into_response()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    project_id: ProjectId,
    name: Option<String>,
    theme: Option<String>,
    sort_order: Option<i32>,
    by: String,
}

pub(super) async fn update(
    State(state): State<HubState>,
    AxumPath(id): AxumPath<String>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ServerError> {
    if !state
        .creation_key
        .as_ref()
        .is_some_and(|key| onboarding::authorized(&headers, key))
    {
        return Ok(StatusCode::FORBIDDEN.into_response());
    }
    let req: Update = serde_json::from_slice(&body)
        .map_err(|_| ServerError::BadRequest("Invalid release patch".into()))?;
    if req.by.trim().is_empty()
        || req.name.as_ref().is_some_and(|s| s.trim().is_empty())
        || (req.name.is_none() && req.theme.is_none() && req.sort_order.is_none())
    {
        return Err(ServerError::BadRequest(
            "Supply an actor and a release change. Names cannot be blank.".into(),
        ));
    }
    let (pid, _, _, result) =
        state.commit_project_mutation(&req.project_id, |pid, ds, seq, ts| {
            let index = ds
                .releases
                .iter()
                .position(|r| r.project_id == *pid && r.id.as_str() == id)
                .ok_or_else(|| ServerError::NotFound("release".into()))?;
            if let Some(name) = &req.name {
                if ds.releases.iter().any(|r| {
                    r.project_id == *pid
                        && r.id.as_str() != id
                        && r.name.trim().eq_ignore_ascii_case(name.trim())
                }) {
                    return Ok((vec![], None));
                }
            }
            let release = &mut ds.releases[index];
            let prior = release.clone();
            if let Some(name) = req.name {
                release.name = name.trim().into();
            }
            if let Some(theme) = req.theme {
                release.theme = theme.trim().into();
            }
            if let Some(order) = req.sort_order {
                release.sort_order = order;
            }
            if *release == prior {
                return Err(ServerError::BadRequest("Release unchanged".into()));
            }
            let event = EventRecord::from_entity(
                seq + 1,
                ts,
                req.by.trim(),
                release.id.as_str(),
                EntityKind::Release,
                release,
            )?;
            Ok((vec![event], Some(release.clone())))
        })?;
    match result {
        Some(release) => Ok(Json(state.envelope(Some(pid), release)).into_response()),
        None => Ok((
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error":"Release name already exists"})),
        )
            .into_response()),
    }
}

#[cfg(feature = "release_completion")]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Status {
    project_id: ProjectId,
    completed: bool,
    by: String,
}

#[cfg(feature = "release_completion")]
pub(super) async fn status(
    State(state): State<HubState>,
    AxumPath(id): AxumPath<String>,
    req: axum::extract::Request,
) -> Result<Response, ServerError> {
    if !priority::access::local_request(req.extensions().get(), req.headers(), true) {
        return Ok(StatusCode::FORBIDDEN.into_response());
    }
    if !req.headers().contains_key(header::ORIGIN)
        && !priority::access::one(req.headers(), "content-type")
            .and_then(|v| v.split(';').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
    {
        return Ok(StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response());
    }
    let body = axum::body::to_bytes(req.into_body(), 8192).await
        .map_err(|_| ServerError::BadRequest("Invalid status body".into()))?;
    let input: Status = serde_json::from_slice(&body)
        .map_err(|_| ServerError::BadRequest("Provide project_id, completed and by".into()))?;
    let actor = input.by.trim();
    if actor.is_empty() || actor.len() > 128 || input.by.chars().any(|c| {
        c.is_control() || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }) {
        return Err(ServerError::BadRequest("Provide a release editor".into()));
    }
    let (pid, _, _, result) = state.commit_project_mutation(&input.project_id, |pid, ds, seq, ts| {
        let r = ds.releases.iter_mut().find(|r| r.project_id==*pid && r.id.as_str()==id)
            .ok_or_else(|| ServerError::NotFound("release".into()))?;
        if r.archived_at.is_some()==input.completed {
            return Err(ServerError::BadRequest("Release status unchanged".into()));
        }
        r.archived_at = input.completed.then(|| ts.clone());
        let event = EventRecord::from_entity(seq+1,ts,actor,r.id.as_str(),EntityKind::Release,r)?;
        Ok((vec![event],r.clone()))
    })?;
    Ok(Json(state.envelope(Some(pid),result)).into_response())
}
