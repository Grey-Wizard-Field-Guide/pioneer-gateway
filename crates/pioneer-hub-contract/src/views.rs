//! Aggregated HTTP/JSON response views shared between server and UI.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::SCHEMA_VERSION;
use crate::entities::{
    Asset, Component, Decision, Doc, Epic, Rank, Release, Story, StoryStage, Task, TaskStage,
    Timestamp,
};
use crate::ids::{DocId, ProjectId, StoryId};

/// Standard JSON envelope wrapping every API response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiEnvelope<T> {
    pub schema_version: u32,
    pub generated_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    pub data: T,
}

impl<T> ApiEnvelope<T> {
    /// Wrap a response payload with the current `SCHEMA_VERSION`.
    pub fn new(generated_at: impl Into<Timestamp>, project_id: Option<ProjectId>, data: T) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            generated_at: generated_at.into(),
            project_id,
            data,
        }
    }
}

/// Response body for `GET /api/health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthView {
    pub status: String,
    pub schema_version: u32,
}

/// Live feature-flag on/off state read directly from Test and Prod settings files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlagState {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_test: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_prod: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Live release identity for a running service instance (e.g. Editor or Memory on prod/test).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceReleaseInfo {
    pub service: String,
    pub env: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default)]
    pub healthy: bool,
}

/// Open-mail count for one Pioneer Messaging mailbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailboxSummary {
    pub mailbox: String,
    pub open_count: u32,
}

/// Live machine reality returned by `GET /api/live`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveState {
    #[serde(default)]
    pub services: Vec<ServiceReleaseInfo>,
    #[serde(default)]
    pub flags: Vec<FlagState>,
    #[serde(default)]
    pub mail: Vec<MailboxSummary>,
    #[serde(default)]
    pub total_open_mail: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probed_at: Option<Timestamp>,
}

/// Rolled-up Story, Task, and Decision progress counts for any axis.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressRollup {
    #[serde(default)]
    pub stories_total: u32,
    #[serde(default)]
    pub stories_done: u32,
    #[serde(default)]
    pub stories_blocked: u32,
    #[serde(default)]
    pub stories_by_stage: BTreeMap<StoryStage, u32>,
    #[serde(default)]
    pub stories_by_rank: BTreeMap<Rank, u32>,
    #[serde(default)]
    pub tasks_total: u32,
    #[serde(default)]
    pub tasks_done: u32,
    #[serde(default)]
    pub tasks_blocked: u32,
    #[serde(default)]
    pub tasks_by_stage: BTreeMap<TaskStage, u32>,
    #[serde(default)]
    pub open_decisions: u32,
}

impl ProgressRollup {
    /// Compute a `ProgressRollup` over non-archived stories, tasks, and open decisions.
    pub fn from_items(stories: &[&Story], tasks: &[&Task], open_decisions: u32) -> Self {
        let mut rollup = Self {
            open_decisions,
            ..Self::default()
        };

        for story in stories {
            if story.archived_at.is_some() {
                continue;
            }
            rollup.stories_total += 1;
            if story.stage.is_done() {
                rollup.stories_done += 1;
            }
            if story.blocked_reason.is_some() {
                rollup.stories_blocked += 1;
            }
            *rollup.stories_by_stage.entry(story.stage).or_insert(0) += 1;
            *rollup.stories_by_rank.entry(story.rank).or_insert(0) += 1;
        }

        for task in tasks {
            if task.archived_at.is_some() {
                continue;
            }
            rollup.tasks_total += 1;
            if task.stage.is_done() {
                rollup.tasks_done += 1;
            }
            if task.blocked_reason.is_some() {
                rollup.tasks_blocked += 1;
            }
            *rollup.tasks_by_stage.entry(task.stage).or_insert(0) += 1;
        }

        rollup
    }
}

/// Aggregated view for `GET /api/releases` and `GET /api/releases/{id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReleaseView {
    pub release: Release,
    #[serde(default)]
    pub rollup: ProgressRollup,
    #[serde(default)]
    pub stories: Vec<Story>,
    #[serde(default)]
    pub decisions: Vec<Decision>,
}

/// Aggregated view for `GET /api/components` and `GET /api/components/{id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComponentView {
    pub component: Component,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch_doc: Option<Doc>,
    #[serde(default)]
    pub rollup: ProgressRollup,
    #[serde(default)]
    pub stories: Vec<Story>,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

/// Aggregated view for `GET /api/epics` and `GET /api/epics/{id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EpicView {
    pub epic: Epic,
    #[serde(default)]
    pub rollup: ProgressRollup,
    #[serde(default)]
    pub stories: Vec<Story>,
    #[serde(default)]
    pub chores_story_ids: Vec<StoryId>,
    #[serde(default)]
    pub decisions: Vec<Decision>,
    #[serde(default)]
    pub docs: Vec<Doc>,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

/// Aggregated detail view for `GET /api/stories/{id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoryView {
    pub story: Story,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag: Option<FlagState>,
    #[serde(default)]
    pub rollup: ProgressRollup,
    #[serde(default)]
    pub tasks: Vec<Task>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_plan: Option<Doc>,
    #[serde(default)]
    pub docs: Vec<Doc>,
    #[serde(default)]
    pub decisions: Vec<Decision>,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

/// Resolved document view for `GET /api/docs/{id}` (file markdown or legacy `:8440` link).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocContentView {
    pub doc: Doc,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_markdown: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_href: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<DocId>,
    #[serde(default)]
    pub assets: Vec<Asset>,
}
