//! Create a work area and optionally classify an explicit list of existing stories.
use super::*;
use pioneer_hub_contract::{Component, Relation};
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Create {
    project_id: ProjectId,
    slug: String,
    name: String,
    #[serde(default)]
    description: String,
    by: String,
    #[serde(default)]
    stories: Vec<StoryId>,
    replace_component_id: Option<ComponentId>,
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
    if !onboarding::safe(&req.slug)
        || req.name.trim().is_empty()
        || req.by.trim().is_empty()
        || req.stories.len() > 256
        || (req.replace_component_id.is_some() && req.stories.is_empty())
    {
        return Err(ServerError::BadRequest("Supply a safe slug, name, actor and at most 256 story IDs. Replacement requires explicit stories.".into()));
    }
    let (pid, _, _, created) =
        state.commit_project_mutation(&req.project_id, |pid, ds, seq, ts| {
            let id = ComponentId::new(&req.slug);
            if ds.components.iter().any(|c| {
                c.id == id
                    || c.slug == req.slug
                    || c.name.trim().eq_ignore_ascii_case(req.name.trim())
            }) {
                return Ok((vec![], None));
            }
            if let Some(old) = &req.replace_component_id
                && !ds
                    .components
                    .iter()
                    .any(|c| &c.id == old && c.project_id == *pid && c.archived_at.is_none())
            {
                return Err(ServerError::BadRequest("Unknown existing component".into()));
            }
            let component = Component {
                id: id.clone(),
                project_id: pid.clone(),
                slug: req.slug.clone(),
                name: req.name.trim().to_owned(),
                description: req.description.trim().to_owned(),
                arch_doc_id: None,
                archived_at: None,
                extra: Default::default(),
            };
            let by = req.by.trim();
            let mut events = vec![EventRecord::from_entity(
                seq + 1,
                ts,
                by,
                id.as_str(),
                EntityKind::Component,
                &component,
            )?];
            let mut seen = HashSet::new();
            for sid in &req.stories {
                if !seen.insert(sid) {
                    return Err(ServerError::BadRequest("Duplicate story ID".into()));
                }
                let story = ds
                    .stories
                    .iter_mut()
                    .find(|s| &s.project_id == pid && &s.id == sid && s.archived_at.is_none())
                    .ok_or_else(|| {
                        ServerError::BadRequest(format!("Unknown story {sid} in this project"))
                    })?;
                if let Some(old) = &req.replace_component_id {
                    if !story.component_ids.contains(old) {
                        return Err(ServerError::BadRequest(format!(
                            "Story {sid} no longer touches {old}"
                        )));
                    }
                    story.component_ids.retain(|cid| cid != old);
                }
                story.component_ids.push(id.clone());
                events.push(EventRecord::from_entity(
                    seq + events.len() as u64 + 1,
                    ts,
                    by,
                    sid.as_str(),
                    EntityKind::Story,
                    story,
                )?);
                if let Some(old) = &req.replace_component_id {
                    events.push(EventRecord::end(
                        seq + events.len() as u64 + 1,
                        ts,
                        by,
                        sid.as_str(),
                        Relation::Touches,
                        old.as_str(),
                    ));
                }
                events.push(EventRecord::edge(
                    seq + events.len() as u64 + 1,
                    ts,
                    by,
                    sid.as_str(),
                    Relation::Touches,
                    id.as_str(),
                    None,
                ));
            }
            ds.components.push(component.clone());
            Ok((events, Some(component)))
        })?;
    match created {
        Some(component) => Ok((
            StatusCode::CREATED,
            Json(state.envelope(Some(pid), component)),
        )
            .into_response()),
        None => Ok((
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error":"Component already exists"})),
        )
            .into_response()),
    }
}
