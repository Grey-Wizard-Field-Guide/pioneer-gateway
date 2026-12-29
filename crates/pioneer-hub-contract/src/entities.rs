//! Canonical flat domain entities, lifecycle enums, and shared provenance types.
//!
//! All 9 entities are stored flat and linked by typed IDs (never hard-deleted;
//! soft-deleted via `archived_at`). Every entity carries a forward-compatible
//! `extra: BTreeMap<String, serde_json::Value>` map.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ids::{
    AssetId, ComponentId, DecisionId, DocId, EntityKind, EpicId, ProjectId, ReleaseId, StoryId,
    TaskId,
};

/// RFC 3339 / ISO-8601 UTC timestamp string (kept dependency-free in the contract crate).
pub type Timestamp = String;

/// Forward-compatible extension map attached to canonical entities.
pub type ExtraMap = BTreeMap<String, serde_json::Value>;

// ---------------------------------------------------------------------------
// Shared Provenance & Versioning
// ---------------------------------------------------------------------------

/// Inclusive 1-based line span within a referenced file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LineRange {
    pub start: u32,
    pub end: u32,
}

/// Evidence/provenance pointer grounding a Doc or Decision in real artifacts.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GroundRef {
    SessionStretch {
        session_id: String,
        start_beat: u64,
        end_beat: u64,
    },
    Commit {
        repo: String,
        sha: String,
    },
    File {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        line_range: Option<LineRange>,
    },
    Url {
        href: String,
    },
    EntityRef {
        kind: EntityKind,
        id: String,
    },
}

/// Lifecycle status of a versioned `Doc` or `Decision`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionStatus {
    #[default]
    Draft,
    Approved,
    Active,
    Superseded,
    Archived,
}

/// Shared versioning and provenance metadata carried by `Doc` and `Decision`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(bound(deserialize = "Id: Deserialize<'de>"))]
pub struct VersionMeta<Id = String> {
    #[serde(default)]
    pub status: VersionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<Id>,
    #[serde(default)]
    pub updated_at: Timestamp,
    #[serde(default)]
    pub updated_by: String,
    #[serde(default)]
    pub grounds: Vec<GroundRef>,
}

impl<Id> Default for VersionMeta<Id> {
    fn default() -> Self {
        Self {
            status: VersionStatus::default(),
            supersedes: None,
            updated_at: String::new(),
            updated_by: String::new(),
            grounds: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Lifecycle, Classification & Attachment Enums
// ---------------------------------------------------------------------------

/// Classification of a `Story`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoryKind {
    #[default]
    Feature,
    Bug,
    Chores,
}

/// MoSCoW release priority rank.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rank {
    #[default]
    Must,
    Should,
    Could,
    Wont,
}

/// Eight release-safety stages protecting daily driving.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoryStage {
    #[default]
    Proposed,
    Ready,
    Approved,
    Building,
    Review,
    OnTest,
    ReadyForProd,
    Done,
}

impl StoryStage {
    /// All 8 stages in pipeline order.
    pub const ALL: [Self; 8] = [
        Self::Proposed,
        Self::Ready,
        Self::Approved,
        Self::Building,
        Self::Review,
        Self::OnTest,
        Self::ReadyForProd,
        Self::Done,
    ];

    /// Returns `true` when the story has reached `Done`.
    pub const fn is_done(self) -> bool {
        matches!(self, Self::Done)
    }

    /// Human-readable display label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Proposed => "Backlog",
            Self::Ready => "Ready",
            Self::Approved => "Approved",
            Self::Building => "Building",
            Self::Review => "Review",
            Self::OnTest => "On Test",
            Self::ReadyForProd => "Ready for Prod",
            Self::Done => "Done",
        }
    }
}

/// Classification of a `Task`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    #[default]
    Work,
    Bug,
    Chore,
}

/// Four agent execution stages for a `Task`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStage {
    #[default]
    Todo,
    Doing,
    Review,
    Done,
}

impl TaskStage {
    /// All 4 stages in pipeline order.
    pub const ALL: [Self; 4] = [Self::Todo, Self::Doing, Self::Review, Self::Done];

    /// Returns `true` when the task has reached `Done`.
    pub const fn is_done(self) -> bool {
        matches!(self, Self::Done)
    }

    /// Human-readable display label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Todo => "Todo",
            Self::Doing => "Doing",
            Self::Review => "Review",
            Self::Done => "Done",
        }
    }

    /// Cycle to the next execution stage (`Todo` -> `Doing` -> `Review` -> `Done` -> `Todo`).
    pub const fn next(self) -> Self {
        match self {
            Self::Todo => Self::Doing,
            Self::Doing => Self::Review,
            Self::Review => Self::Done,
            Self::Done => Self::Todo,
        }
    }
}

/// Entity that a `Decision` ("Your Turn") attaches to and unblocks.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum DecisionTarget {
    Project(ProjectId),
    Release(ReleaseId),
    Epic(EpicId),
    Story(StoryId),
}

impl DecisionTarget {
    pub fn entity_kind(&self) -> EntityKind {
        match self {
            Self::Project(_) => EntityKind::Project,
            Self::Release(_) => EntityKind::Release,
            Self::Epic(_) => EntityKind::Epic,
            Self::Story(_) => EntityKind::Story,
        }
    }

    pub fn id_str(&self) -> &str {
        match self {
            Self::Project(id) => id.as_str(),
            Self::Release(id) => id.as_str(),
            Self::Epic(id) => id.as_str(),
            Self::Story(id) => id.as_str(),
        }
    }
}

/// Entity (or standalone reference library) that a `Doc` attaches to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum DocTarget {
    Project(ProjectId),
    Component(ComponentId),
    Epic(EpicId),
    Story(StoryId),
    Reference,
}

impl DocTarget {
    pub fn entity_kind(&self) -> Option<EntityKind> {
        match self {
            Self::Project(_) => Some(EntityKind::Project),
            Self::Component(_) => Some(EntityKind::Component),
            Self::Epic(_) => Some(EntityKind::Epic),
            Self::Story(_) => Some(EntityKind::Story),
            Self::Reference => None,
        }
    }

    pub fn id_str(&self) -> Option<&str> {
        match self {
            Self::Project(id) => Some(id.as_str()),
            Self::Component(id) => Some(id.as_str()),
            Self::Epic(id) => Some(id.as_str()),
            Self::Story(id) => Some(id.as_str()),
            Self::Reference => None,
        }
    }
}

/// Classification of a `Doc`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocKind {
    #[default]
    Plan,
    Spec,
    Architecture,
    Reference,
}

impl DocKind {
    /// Returns `true` for kinds subject to the "at most one active Plan/Spec per Story" rule.
    pub const fn is_story_plan_or_spec(self) -> bool {
        matches!(self, Self::Plan | Self::Spec)
    }
}

/// Where a `Doc`'s body lives (local file with sha256 or external/legacy reference link).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DocLocation {
    File {
        path: String,
        #[serde(default)]
        sha256: String,
    },
    Reference { href: String },
}

/// Entity that an `Asset` attaches to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum AssetTarget {
    Component(ComponentId),
    Epic(EpicId),
    Story(StoryId),
    Doc(DocId),
}

impl AssetTarget {
    pub fn entity_kind(&self) -> EntityKind {
        match self {
            Self::Component(_) => EntityKind::Component,
            Self::Epic(_) => EntityKind::Epic,
            Self::Story(_) => EntityKind::Story,
            Self::Doc(_) => EntityKind::Doc,
        }
    }

    pub fn id_str(&self) -> &str {
        match self {
            Self::Component(id) => id.as_str(),
            Self::Epic(id) => id.as_str(),
            Self::Story(id) => id.as_str(),
            Self::Doc(id) => id.as_str(),
        }
    }
}

/// Classification of an `Asset`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    #[default]
    Screenshot,
    Mockup,
    Diagram,
    Artifact,
}

// ---------------------------------------------------------------------------
// Supporting Value Structs
// ---------------------------------------------------------------------------

/// A named milestone gate on a `Release` (e.g. `alpha.3`, `beta.1`, `0.1.0`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseGate {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passed_at: Option<Timestamp>,
}

/// A selectable option presented on a `Decision`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionOption {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub detail: String,
}

// ---------------------------------------------------------------------------
// The 9 Canonical Flat Entities
// ---------------------------------------------------------------------------

/// 1. Top-level isolation & filter axis (`pioneer`, `studio`, etc.).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: ExtraMap,
}

/// 2. Shipping container (`0.1.0`, `0.1.1`, `0.2`, `later`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Release {
    pub id: ReleaseId,
    pub project_id: ProjectId,
    pub name: String,
    #[serde(default)]
    pub theme: String,
    #[serde(default)]
    pub gates: Vec<ReleaseGate>,
    #[serde(default)]
    pub sort_order: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: ExtraMap,
}

/// 3. Architectural area owning one living architecture/functional doc.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Component {
    pub id: ComponentId,
    pub project_id: ProjectId,
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch_doc_id: Option<DocId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: ExtraMap,
}

/// 4. Strategic capability spanning one or more Releases.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Epic {
    pub id: EpicId,
    pub project_id: ProjectId,
    pub slug: String,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub sort_order: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: ExtraMap,
}

/// 5. The human-facing unit of value intersecting Epic, Release, and Components.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Story {
    pub id: StoryId,
    pub project_id: ProjectId,
    pub epic_id: EpicId,
    pub release_id: ReleaseId,
    #[serde(default)]
    pub component_ids: Vec<ComponentId>,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub kind: StoryKind,
    #[serde(default)]
    pub rank: Rank,
    #[serde(default)]
    pub stage: StoryStage,
    #[serde(default)]
    pub done_when: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag_name: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<StoryId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    #[serde(default)]
    pub sort_order: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: ExtraMap,
}

/// 6. Single-session execution unit under one Story.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: TaskId,
    pub project_id: ProjectId,
    pub story_id: StoryId,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub kind: TaskKind,
    #[serde(default)]
    pub stage: TaskStage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<TaskId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    #[serde(default)]
    pub sort_order: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: ExtraMap,
}

/// 7. "Your Turn" owner decision attached to Project, Release, Epic, or Story.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub id: DecisionId,
    pub project_id: ProjectId,
    pub target: DecisionTarget,
    pub title: String,
    #[serde(default)]
    pub at_stake: String,
    #[serde(default)]
    pub options: Vec<DecisionOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen: Option<String>,
    #[serde(default)]
    pub version: VersionMeta<DecisionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: ExtraMap,
}

impl Decision {
    /// Returns `true` when this decision is open for the owner ("Your Turn").
    pub fn is_open(&self) -> bool {
        self.archived_at.is_none()
            && self.chosen.is_none()
            && !matches!(
                self.version.status,
                VersionStatus::Superseded | VersionStatus::Archived
            )
    }
}

/// 8. Plan, Spec, Architecture, or Reference link document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Doc {
    pub id: DocId,
    pub project_id: ProjectId,
    pub target: DocTarget,
    #[serde(default)]
    pub kind: DocKind,
    pub title: String,
    pub location: DocLocation,
    #[serde(default)]
    pub version: VersionMeta<DocId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: ExtraMap,
}

/// 9. Typed attachment (screenshot, mockup, diagram, artifact) stored on disk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Asset {
    pub id: AssetId,
    pub project_id: ProjectId,
    pub target: AssetTarget,
    #[serde(default)]
    pub kind: AssetKind,
    pub title: String,
    pub path: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: ExtraMap,
}
