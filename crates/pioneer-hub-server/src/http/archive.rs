use super::*;
use pioneer_hub_contract::{DocTarget, VersionStatus::*};
use serde_json::json;
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    project_id: ProjectId,
    status: VersionStatus,
    superseded_by: Option<DocId>,
    reason: Option<String>,
    by: Option<String>,
}
fn tag(view: &DocContentView) -> Result<String, ServerError> {
    Ok(format!(
        "\"{:x}\"",
        Sha256::digest(serde_json::to_vec(view)?)
    ))
}
pub(super) fn reply(state: &HubState, view: DocContentView) -> Result<Response, ServerError> {
    let etag = tag(&view)?;
    Ok((
        [
            (header::ETAG, etag),
            (header::CACHE_CONTROL, "no-store".into()),
        ],
        Json(state.envelope(Some(view.doc.project_id.clone()), view)),
    )
        .into_response())
}
fn conflict(message: &str, current: Option<&Doc>) -> ServerError {
    ServerError::Lifecycle(
        StatusCode::CONFLICT,
        message.into(),
        current.map(|d| d.id.to_string()),
    )
}
pub(super) async fn change(
    State(state): State<HubState>,
    AxumPath(id): AxumPath<String>,
    Query(scope): Query<ScopeParams>,
    headers: axum::http::HeaderMap,
    Json(req): Json<Change>,
) -> Result<Response, ServerError> {
    if [scope.project, scope.project_id]
        .iter()
        .flatten()
        .any(|p| p != req.project_id.as_str())
    {
        return Err(ServerError::BadRequest(
            "Project does not match document scope".into(),
        ));
    }
    // Existing local Hub write model. Reject foreign browser origins even under permissive CORS.
    if let Some(origin) = headers.get(header::ORIGIN) {
        let host = headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default();
        if !matches!(host.split(':').next(), Some("127.0.0.1" | "localhost"))
            || origin.as_bytes() != format!("http://{host}").as_bytes()
        {
            return Ok(StatusCode::FORBIDDEN.into_response());
        }
    }
    let token = headers
        .get(header::IF_MATCH)
        .ok_or_else(|| {
            ServerError::Lifecycle(
                StatusCode::PRECONDITION_REQUIRED,
                "If-Match required".into(),
                None,
            )
        })?
        .to_str()
        .unwrap_or_default();
    if headers.get_all(header::IF_MATCH).iter().count() != 1
        || token.len() != 66
        || !token.starts_with('"')
        || !token.ends_with('"')
        || !token.as_bytes()[1..65].iter().all(u8::is_ascii_hexdigit)
    {
        return Err(ServerError::BadRequest(
            "Expected a single document ETag".into(),
        ));
    }
    let dir = state
        .find_project_entry(&req.project_id)?
        .inner
        .read()
        .map_err(|_| ServerError::Projection("Project unavailable".into()))?
        .project_dir
        .clone();
    let id = DocId::new(&id);
    let (_, dir, ds, ()) = state.commit_project_mutation(&req.project_id, |pid, ds, seq, ts| {
        transition(&req, &id, token, &dir, pid, ds, seq, ts)
    })?;
    reply(
        &state,
        build_doc_content_view(&ds, &id, Some(&dir))
            .ok_or_else(|| ServerError::Projection("Missing committed document".into()))?,
    )
}

// Called under the project's write lock. The log appends the replacement and
// retirement together and the normal projection applies both on replay.
fn transition(
    req: &Change,
    id: &DocId,
    token: &str,
    dir: &Path,
    pid: &ProjectId,
    ds: &mut DataSet,
    seq: u64,
    ts: &Timestamp,
) -> Result<(Vec<EventRecord>, ()), ServerError> {
    let by = req
        .by
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Hub editor");
    let i = ds
        .docs
        .iter()
        .position(|d| &d.id == id && d.project_id == *pid && d.archived_at.is_none())
        .ok_or_else(|| ServerError::NotFound("Document unavailable".into()))?;
    let view = build_doc_content_view(ds, id, Some(dir))
        .ok_or_else(|| ServerError::NotFound("Document unavailable".into()))?;
    if tag(&view)? != token {
        return Err(ServerError::Lifecycle(
            StatusCode::PRECONDITION_FAILED,
            "Document changed. Reload before trying again.".into(),
            None,
        ));
    }
    let doc = &ds.docs[i];
    let old = doc.version.status;
    if !matches!(req.status, Active | Archived | Superseded)
        || (req.status != Superseded && req.superseded_by.is_some())
    {
        return Err(ServerError::BadRequest(
            "Invalid document status or replacement".into(),
        ));
    }
    if old == req.status && view.superseded_by == req.superseded_by {
        return Ok((vec![], ()));
    }
    if !matches!(
        (old, req.status),
        (Active, Archived | Superseded) | (Archived | Superseded, Active)
    ) {
        return Err(conflict("Invalid status transition", None));
    }
    if old == Active {
        let project = ds
            .projects
            .iter()
            .find(|p| p.id == *pid)
            .ok_or_else(|| ServerError::NotFound("Project".into()))?;
        if orientation::resolve(ds, project)
            .map_err(|e| conflict(&e, None))?
            .as_deref()
            == Some(id.as_str())
            || project
                .extra
                .get("start_here_doc_id")
                .and_then(|v| v.as_str())
                == Some(id.as_str())
        {
            return Err(conflict("Choose another Start Here document first", None));
        }
    }
    let local = |d: &&Doc| d.project_id == *pid && d.archived_at.is_none();
    if req.status == Active
        && matches!(doc.target, DocTarget::Story(_))
        && doc.kind.is_story_plan_or_spec()
    {
        if let Some(other) = ds.docs.iter().filter(local).find(|d| {
            d.target == doc.target && d.kind.is_story_plan_or_spec() && d.version.status == Active
        }) {
            return Err(conflict(
                "A plan or spec is already active for this story.",
                Some(other),
            ));
        }
    }
    if let Some(other) = ds
        .docs
        .iter()
        .filter(local)
        .find(|d| d.version.supersedes.as_ref() == Some(id))
    {
        let mut head = other;
        for _ in 0..ds.docs.len() {
            let Some(next) = ds
                .docs
                .iter()
                .filter(local)
                .find(|d| d.version.supersedes.as_ref() == Some(&head.id))
            else {
                break;
            };
            head = next;
        }
        return Err(conflict(
            "This document has a replacement.",
            (head.version.status == Active).then_some(head),
        ));
    }
    let mut events = vec![];
    if let Some(next) = &req.superseded_by {
        let j = ds
            .docs
            .iter()
            .position(|d| d.project_id == *pid && d.id == *next && d.archived_at.is_none())
            .ok_or_else(|| ServerError::BadRequest("Replacement unavailable".into()))?;
        let successor = &ds.docs[j];
        if successor.version.status != Active
            || successor.version.supersedes.is_some()
            || ds
                .docs
                .iter()
                .any(|d| d.version.supersedes.as_ref() == Some(next))
        {
            return Err(conflict("Choose an active, unlinked replacement.", None));
        }
        let mut cursor = Some(id);
        for _ in 0..=ds.docs.len() {
            let Some(c) = cursor else { break };
            if c == next {
                return Err(conflict("Circular replacement", None));
            }
            cursor = ds
                .docs
                .iter()
                .find(|d| d.id == *c)
                .and_then(|d| d.version.supersedes.as_ref());
        }
        if cursor.is_some() {
            return Err(conflict("Invalid revision chain", None));
        }
        let child = &mut ds.docs[j];
        child.version.supersedes = Some(id.clone());
        child.version.updated_at = ts.clone();
        child.version.updated_by = by.into();
        events.push(EventRecord::from_entity(
            seq + 1,
            ts,
            by,
            next.as_str(),
            EntityKind::Doc,
            child,
        )?);
    }
    let d = &mut ds.docs[i];
    d.version.status = req.status;
    d.version.updated_at = ts.clone();
    d.version.updated_by = by.into();
    let n = seq + 1 + events.len() as u64;
    d.extra.insert("doc_lifecycle".into(),json!({"seq":n,"from":old,"to":req.status,"at":ts,"by":by,"reason":req.reason,"superseded_by":req.superseded_by}));
    events.push(EventRecord::from_entity(
        n,
        ts,
        by,
        id.as_str(),
        EntityKind::Doc,
        d,
    )?);
    Ok((events, ()))
}
