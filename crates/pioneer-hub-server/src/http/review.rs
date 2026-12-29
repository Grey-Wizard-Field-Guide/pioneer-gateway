use super::*;
use pioneer_hub_contract::{DocLocation, mutations::Attestation};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn invalid(s: &str) -> ServerError {
    ServerError::Review(s.into())
}
fn digest(story: &Story) -> Result<String, ServerError> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(story)?)))
}

pub(super) async fn context(
    State(state): State<HubState>,
    AxumPath(id): AxumPath<String>,
    Query(scope): Query<ScopeParams>,
) -> Result<Json<Value>, ServerError> {
    let project = scope.filter().ok_or_else(|| invalid("project required"))?;
    let entry = state.find_project_entry(&ProjectId::new(project))?;
    let handle = entry
        .inner
        .read()
        .map_err(|_| ServerError::Projection("project lock".into()))?;
    let story = handle
        .dataset
        .stories
        .iter()
        .find(|s| s.id.as_str() == id && s.project_id.as_str() == project)
        .ok_or_else(|| ServerError::NotFound("story".into()))?;
    let designs: Vec<_> = handle
        .dataset
        .docs
        .iter()
        .filter_map(|d| {
            let sha256 = design_hash(d, &story.project_id)?;
            Some(json!({"id":d.id,"title":d.title,"sha256":sha256}))
        })
        .collect();
    Ok(Json(
        json!({"story_revision":digest(story)?,"designs":designs}),
    ))
}

pub(super) fn design_hash<'a>(doc: &'a Doc, project: &ProjectId) -> Option<&'a str> {
    if &doc.project_id != project
        || doc.archived_at.is_some()
        || !matches!(
            doc.version.status,
            VersionStatus::Active | VersionStatus::Approved
        )
    {
        return None;
    }
    match &doc.location {
        DocLocation::File { sha256, .. }
            if sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            Some(sha256)
        }
        _ => None,
    }
}

pub(super) fn check(
    ds: &mut DataSet,
    id: &StoryId,
    req: &UpdateStoryRequest,
    input: Option<Value>,
    ts: &Timestamp,
) -> Result<(), ServerError> {
    let Some(story) = ds
        .stories
        .iter_mut()
        .find(|s| &s.id == id && s.project_id == req.project_id)
    else {
        return Err(ServerError::NotFound("story".into()));
    };
    if req.stage != Some(StoryStage::OnTest) || story.stage == StoryStage::OnTest {
        return Ok(());
    }
    let att: Attestation = serde_json::from_value(
        input.ok_or_else(|| invalid("supply independent review attestation with PASS"))?,
    )
    .map_err(|e| invalid(&e.to_string()))?;
    let r = &att.evidence;
    if !att.independent_review || !att.deviations_justified || !att.intent_preserved {
        return Err(invalid(
            "confirm independent review, justified deviations and preserved intent",
        ));
    }
    if [
        &req.by,
        &r.reference,
        &r.skeptic,
        &r.implementer,
        &r.delivery_revision,
        &r.design_revision,
        &r.design_doc_id,
    ]
    .iter()
    .any(|v| v.trim().is_empty())
        || r.verdict != "PASS"
        || r.skeptic.trim().eq_ignore_ascii_case(r.implementer.trim())
    {
        return Err(invalid(
            "attester, independent reviewer PASS, reference and revisions required",
        ));
    }
    if r.no_deviations != r.deviations.is_empty()
        || r.deviations.iter().any(|d| {
            [
                &d.section,
                &d.deviation,
                &d.justification,
                &d.evidence,
                &d.preserved_intent,
            ]
            .iter()
            .any(|v| v.trim().is_empty())
        })
    {
        return Err(invalid(
            "declare no deviations or fully justify each deviation",
        ));
    }
    if req.epic_id.is_some() || req.test_steps.is_some() || req.delivery_notes.is_some() || req.done_when.is_some()
        || req.title.is_some()
        || req.summary.is_some()
        || req.depends_on.is_some()
        || req.release_id.is_some()
        || req.flag_name.is_some()
    {
        return Err(invalid("submit scope changes separately before review"));
    }
    if r.project_id != story.project_id.as_str() || r.story_id != story.id.as_str() {
        return Err(invalid("evidence must identify this project and story"));
    }
    if r.story_revision != digest(story)? {
        return Err(invalid("story changed. Refresh the story and attest again"));
    }
    let hash = ds
        .docs
        .iter()
        .find(|d| d.id.as_str() == r.design_doc_id)
        .and_then(|d| design_hash(d, &story.project_id));
    if hash != Some(r.design_revision.as_str()) {
        return Err(invalid(
            "select an active local design with a matching SHA-256",
        ));
    }
    let receipts = story
        .extra
        .entry("review_receipts".into())
        .or_insert(json!([]))
        .as_array_mut()
        .ok_or_else(|| invalid("invalid history"))?;
    if receipts.iter().any(|old| {
        old["attestation"]["evidence"]["reference"]
            .as_str()
            .map(str::trim)
            == Some(r.reference.trim())
    }) {
        return Err(invalid("PASS reference already used"));
    }
    receipts.push(json!({"from":story.stage,"to":"on_test","by":req.by,"at":ts,"source":"attestation","verified":false,"attestation":att}));
    Ok(())
}
