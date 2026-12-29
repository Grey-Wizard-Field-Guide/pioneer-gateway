use super::*;
use serde_json::{Value, json};

pub fn resolve(ds: &DataSet, p: &Project) -> Result<Option<String>, String> {
    let Some(mut id) = p.extra.get("orientation_root").and_then(Value::as_str) else {
        return Ok(None);
    };
    for _ in 0..=ds.docs.len() {
        let local = |d: &&Doc| d.project_id == p.id && d.archived_at.is_none();
        let d = ds
            .docs
            .iter()
            .filter(local)
            .find(|d| d.id.as_str() == id)
            .ok_or("Start here document unavailable")?;
        let mut next = ds
            .docs
            .iter()
            .filter(local)
            .filter(|x| x.version.supersedes.as_ref() == Some(&d.id));
        if let Some(child) = next.next() {
            if next.next().is_some() {
                return Err("Multiple successors. Choose a Start here document.".into());
            }
            id = child.id.as_str();
        } else if d.version.status == VersionStatus::Active {
            return Ok(Some(id.to_string()));
        } else {
            return Err("Start here has no active successor".into());
        }
    }
    Err("Cycle in Start here revisions".into())
}

pub fn decorate(out: &mut Value, ds: &DataSet, p: &Project) {
    match resolve(ds, p) {
        Ok(Some(id)) => {
            out["start_here_doc_id"] = json!(id);
            if out.get("id").is_some() {
                out["extra"]["start_here_doc_id"] = json!(id);
            }
        }
        Err(e) => {
            out["start_here_error"] = json!(e);
            if out.get("id").is_some() {
                out["extra"]["start_here_error"] = json!(e);
            }
        }
        _ => {}
    }
}

#[derive(Deserialize)]
pub(super) struct Change {
    by: String,
    start_here_doc_id: Value,
}
pub(super) async fn set(
    State(state): State<HubState>,
    AxumPath(slug): AxumPath<String>,
    headers: axum::http::HeaderMap,
    Json(change): Json<Change>,
) -> Result<Response, ServerError> {
    if !state
        .creation_key
        .as_ref()
        .is_some_and(|key| onboarding::capability(&headers, key, true))
    {
        return Ok(StatusCode::FORBIDDEN.into_response());
    }
    if change.by.trim().is_empty() {
        return Err(ServerError::BadRequest("by required".into()));
    }
    let (pid, _, ds, ()) =
        state.commit_project_mutation(&ProjectId::new(slug), |pid, ds, seq, ts| {
            let idx = ds
                .projects
                .iter()
                .position(|p| &p.id == pid)
                .ok_or_else(|| ServerError::NotFound("project".into()))?;
            let mut p = ds.projects[idx].clone();
            if change.start_here_doc_id.is_null() {
                p.extra.remove("orientation_root");
            } else {
                let id = change.start_here_doc_id.as_str().ok_or_else(|| {
                    ServerError::BadRequest("expected document ID or null".into())
                })?;
                p.extra.insert("orientation_root".into(), json!(id));
                if resolve(ds, &p).map_err(ServerError::BadRequest)?.is_none() {
                    return Err(ServerError::BadRequest("select an active document".into()));
                }
            }
            p.updated_at = Some(ts.clone());
            ds.projects[idx] = p.clone();
            Ok((
                vec![EventRecord::from_entity(
                    seq + 1,
                    ts,
                    &change.by,
                    pid.as_str(),
                    EntityKind::Project,
                    &p,
                )?],
                (),
            ))
        })?;
    let p = ds.projects.iter().find(|p| p.id == pid).unwrap();
    let mut out = json!(p);
    decorate(&mut out, &ds, p);
    Ok(Json(state.envelope(Some(pid), out)).into_response())
}
