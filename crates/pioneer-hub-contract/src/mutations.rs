//! Typed write/mutation request payloads for Pioneer Hub v2 HTTP endpoints.
//!
//! Shared between `pioneer-hub-server` (Axum JSON extractors) and
//! `pioneer-hub-ui` / agent clients.

use serde::{Deserialize, Deserializer, Serialize};

use crate::entities::{
    DocKind, DocLocation, DocTarget, GroundRef, Rank, StoryKind, StoryStage, TaskKind, TaskStage,
};
use crate::ids::{ComponentId, DocId, EpicId, ProjectId, ReleaseId, StoryId, TaskId};

/// Deserialize a tri-state JSON patch field (`Option<Option<T>>`):
/// - field absent -> `#[serde(default)]` yields `None` (leave unchanged)
/// - field `null` -> `Some(None)` (explicitly clear)
/// - field `"value"` -> `Some(Some(value))` (explicitly set)
fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

/// Request body for `POST /api/decisions/{id}/resolve`.
///
/// When `chosen` is `None` or blank/whitespace, the decision is re-opened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveDecisionRequest {
    pub project_id: ProjectId,
    #[serde(default)]
    pub chosen: Option<String>,
    #[serde(default)]
    pub by: String,
}

/// Request body for `PATCH /api/stories/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateStoryRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epic_id: Option<EpicId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_steps: Option<Vec<String>>,
    pub project_id: ProjectId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<StoryStage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_when: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_id: Option<ReleaseId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rank: Option<Rank>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<Vec<StoryId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_order: Option<i32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    pub blocked_reason: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    pub try_note: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    pub flag_name: Option<Option<String>>,
    #[serde(default)]
    pub by: String,
}

/// Request body for `POST /api/stories`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateStoryRequest {
    pub project_id: ProjectId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<StoryId>,
    pub epic_id: EpicId,
    pub release_id: ReleaseId,
    #[serde(default)]
    pub component_ids: Vec<ComponentId>,
    #[serde(default)]
    pub kind: StoryKind,
    #[serde(default)]
    pub rank: Rank,
    pub title: String,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub done_when: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag_name: Option<String>,
    #[serde(default)]
    pub by: String,
}

/// Request body for `POST /api/tasks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateTaskRequest {
    pub project_id: ProjectId,
    pub story_id: StoryId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<TaskId>,
    #[serde(default)]
    pub kind: TaskKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default)]
    pub done_when: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    #[serde(default)]
    pub by: String,
}

/// Request body for `PATCH /api/tasks/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateTaskRequest {
    pub project_id: ProjectId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<TaskStage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[cfg(not(feature = "task_edit"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[cfg(feature = "task_edit")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    pub owner: Option<Option<String>>,
    /// Original values for exactly the editable fields in this PATCH.
    /// Legacy callers can omit the map. Null means the original value was unset.
    #[cfg(feature = "task_edit")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_base: Option<std::collections::BTreeMap<String, Option<String>>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    pub blocked_reason: Option<Option<String>>,
    #[serde(default)]
    pub by: String,
}

/// Request body for `POST /api/docs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterDocRequest {
    pub project_id: ProjectId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<DocId>,
    pub target: DocTarget,
    #[serde(default)]
    pub kind: DocKind,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    pub location: DocLocation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_markdown: Option<String>,
    #[serde(default)]
    pub grounds: Vec<GroundRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<DocId>,
    #[serde(default)]
    pub by: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_story_double_option_distinguishes_absent_null_and_some() {
        // Absent -> None
        let absent: UpdateStoryRequest =
            serde_json::from_str(r#"{"project_id":"pioneer","by":"owner"}"#).unwrap();
        assert_eq!(absent.blocked_reason, None);
        assert_eq!(absent.try_note, None);
        assert_eq!(absent.flag_name, None);

        // Explicit null -> Some(None)
        let cleared: UpdateStoryRequest = serde_json::from_str(
            r#"{"project_id":"pioneer","blocked_reason":null,"try_note":null,"flag_name":null,"by":"owner"}"#,
        )
        .unwrap();
        assert_eq!(cleared.blocked_reason, Some(None));
        assert_eq!(cleared.try_note, Some(None));
        assert_eq!(cleared.flag_name, Some(None));

        // Roundtrip serialized explicit null back to Some(None)
        let json = serde_json::to_string(&cleared).unwrap();
        assert!(json.contains("\"blocked_reason\":null"));
        let roundtrip: UpdateStoryRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip, cleared);

        // Explicit string -> Some(Some("..."))
        let set: UpdateStoryRequest = serde_json::from_str(
            r#"{"project_id":"pioneer","blocked_reason":"Waiting on dependency","by":"owner"}"#,
        )
        .unwrap();
        assert_eq!(
            set.blocked_reason,
            Some(Some("Waiting on dependency".to_owned()))
        );
        assert_eq!(set.try_note, None);
    }

    #[test]
    fn resolve_decision_handles_chosen_null_empty_and_omitted() {
        let resolved: ResolveDecisionRequest =
            serde_json::from_str(r#"{"project_id":"pioneer","chosen":"opt-a","by":"owner"}"#)
                .unwrap();
        assert_eq!(resolved.chosen.as_deref(), Some("opt-a"));

        let reopen_null: ResolveDecisionRequest =
            serde_json::from_str(r#"{"project_id":"pioneer","chosen":null,"by":"owner"}"#).unwrap();
        assert_eq!(reopen_null.chosen, None);

        let reopen_omitted: ResolveDecisionRequest =
            serde_json::from_str(r#"{"project_id":"pioneer","by":"owner"}"#).unwrap();
        assert_eq!(reopen_omitted.chosen, None);
    }

    #[test]
    fn mutation_requests_roundtrip_json() {
        let create_story = CreateStoryRequest {
            project_id: ProjectId::new("pioneer"),
            id: None,
            epic_id: EpicId::new("epic-plugins"),
            release_id: ReleaseId::new("0.1.0"),
            component_ids: vec![ComponentId::new("plugins")],
            kind: StoryKind::Feature,
            rank: Rank::Should,
            title: "Test story".into(),
            goal: "Verify creation".into(),
            done_when: "Tests pass".into(),
            flag_name: Some("test-flag".into()),
            by: "owner".into(),
        };
        let s_rt: CreateStoryRequest =
            serde_json::from_str(&serde_json::to_string(&create_story).unwrap()).unwrap();
        assert_eq!(s_rt, create_story);

        let create_task = CreateTaskRequest {
            project_id: ProjectId::new("pioneer"),
            story_id: StoryId::new("story-plugins"),
            id: None,
            kind: TaskKind::Bug,
            title: "Fix dropdown flicker".into(),
            owner: Some("core".into()),
            done_when: "No flicker on reopen".into(),
            source_ref: Some("ITEM-99".into()),
            by: "owner".into(),
        };
        let t_rt: CreateTaskRequest =
            serde_json::from_str(&serde_json::to_string(&create_task).unwrap()).unwrap();
        assert_eq!(t_rt, create_task);

        let update_task = UpdateTaskRequest {
            project_id: ProjectId::new("pioneer"),
            stage: Some(TaskStage::Doing),
            title: Some("Fix dropdown flicker cleanly".into()),
            description: Some("Verified across all browsers".into()),
            #[cfg(not(feature = "task_edit"))]
            owner: Some("memory".into()),
            #[cfg(feature = "task_edit")]
            owner: Some(Some("memory".into())),
            #[cfg(feature = "task_edit")]
            expected_base: None,
            blocked_reason: Some(None),
            by: "owner".into(),
        };
        let ut_rt: UpdateTaskRequest =
            serde_json::from_str(&serde_json::to_string(&update_task).unwrap()).unwrap();
        assert_eq!(ut_rt, update_task);

        // Verify omitted optional fields default to None and are skipped when None.
        let minimal_story_patch: UpdateStoryRequest =
            serde_json::from_str(r#"{"project_id":"pioneer","by":"owner"}"#).unwrap();
        assert_eq!(minimal_story_patch.title, None);
        assert_eq!(minimal_story_patch.summary, None);
        assert_eq!(minimal_story_patch.done_when, None);
        assert_eq!(minimal_story_patch.depends_on, None);
        assert_eq!(minimal_story_patch.sort_order, None);
        let minimal_story_json = serde_json::to_string(&minimal_story_patch).unwrap();
        assert!(!minimal_story_json.contains("title"));
        assert!(!minimal_story_json.contains("summary"));
        assert!(!minimal_story_json.contains("done_when"));
        assert!(!minimal_story_json.contains("depends_on"));
        assert!(!minimal_story_json.contains("sort_order"));

        let ordered_dep_patch: UpdateStoryRequest = serde_json::from_str(
            r#"{"project_id":"pioneer","stage":"ready","depends_on":["story-a","story-b"],"sort_order":42,"by":"owner"}"#,
        )
        .unwrap();
        assert_eq!(ordered_dep_patch.stage, Some(StoryStage::Ready));
        assert_eq!(
            ordered_dep_patch.depends_on,
            Some(vec![StoryId::new("story-a"), StoryId::new("story-b")])
        );
        assert_eq!(ordered_dep_patch.sort_order, Some(42));
        let ordered_dep_rt: UpdateStoryRequest =
            serde_json::from_str(&serde_json::to_string(&ordered_dep_patch).unwrap()).unwrap();
        assert_eq!(ordered_dep_rt, ordered_dep_patch);

        let minimal_task_patch: UpdateTaskRequest =
            serde_json::from_str(r#"{"project_id":"pioneer","by":"owner"}"#).unwrap();
        assert_eq!(minimal_task_patch.title, None);
        assert_eq!(minimal_task_patch.description, None);
        let minimal_task_json = serde_json::to_string(&minimal_task_patch).unwrap();
        assert!(!minimal_task_json.contains("title"));
        assert!(!minimal_task_json.contains("description"));

        let reg_doc = RegisterDocRequest {
            project_id: ProjectId::new("pioneer"),
            id: Some(DocId::new("doc-v2")),
            target: DocTarget::Story(StoryId::new("story-plugins")),
            kind: DocKind::Plan,
            title: "Plan v2".into(),
            summary: "Updated plan".into(),
            location: DocLocation::Reference {
                href: "http://127.0.0.1:8440/plans/v2.html".into(),
            },
            content_markdown: None,
            grounds: vec![GroundRef::File {
                path: "docs/plans/v2.md".into(),
                line_range: None,
            }],
            supersedes: Some(DocId::new("doc-v1")),
            by: "core".into(),
        };
        let d_rt: RegisterDocRequest =
            serde_json::from_str(&serde_json::to_string(&reg_doc).unwrap()).unwrap();
        assert_eq!(d_rt, reg_doc);

        // Verify omitted optional fields (`content_markdown`, `grounds`, `sha256`) default cleanly
        let minimal_doc: RegisterDocRequest = serde_json::from_str(
            r#"{"project_id":"pioneer","target":{"kind":"component","id":"agents"},"kind":"architecture","title":"Agents Arch","location":{"kind":"file","path":"docs/arch/agents-v2.md"}}"#,
        )
        .unwrap();
        assert_eq!(minimal_doc.content_markdown, None);
        assert!(minimal_doc.grounds.is_empty());
        assert_eq!(
            minimal_doc.location,
            DocLocation::File {
                path: "docs/arch/agents-v2.md".into(),
                sha256: String::new(),
            }
        );
    }
}

/// Evidence declared by the attester. Hub checks scope and revisions, not identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewPass {
    pub project_id: String,
    pub story_id: String,
    pub story_revision: String,
    pub implementer: String,
    pub skeptic: String,
    pub verdict: String,
    pub reference: String,
    pub delivery_revision: String,
    pub design_doc_id: String,
    pub design_revision: String,
    pub no_deviations: bool,
    pub deviations: Vec<Deviation>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deviation {
    pub section: String,
    pub deviation: String,
    pub justification: String,
    pub evidence: String,
    pub preserved_intent: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attestation {
    pub evidence: ReviewPass,
    pub independent_review: bool,
    pub deviations_justified: bool,
    pub intent_preserved: bool,
}

#[cfg(all(feature = "task_edit", test))]
#[test]
fn task_owner_patch_distinguishes_absent_clear_and_value() {
    use serde_json::json;
    for (input, expected) in [
        (json!({}), None),
        (json!({"owner": null}), Some(None)),
        (json!({"owner": ""}), Some(Some(String::new()))),
        (json!({"owner": "alice"}), Some(Some("alice".into()))),
    ] {
        let mut payload = input;
        payload["project_id"] = json!("pioneer");
        payload["by"] = json!("owner");
        let patch: UpdateTaskRequest = serde_json::from_value(payload.clone()).unwrap();
        assert_eq!(patch.owner, expected);
        assert_eq!(serde_json::to_value(patch).unwrap(), payload);
    }
}
