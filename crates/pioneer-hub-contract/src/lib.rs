//! `pioneer-hub-contract` — pure Rust domain model, event log schema,
//! HTTP/JSON views, query filters, and structural invariant validator.

pub mod entities;
pub mod events;
pub mod ids;
pub mod mutations;
pub mod queries;
pub mod validate;
pub mod views;

/// Current wire and event-log schema version.
pub const SCHEMA_VERSION: u32 = 1;

pub use entities::{
    Asset, AssetKind, AssetTarget, Component, Decision, DecisionOption, DecisionTarget, Doc,
    DocKind, DocLocation, DocTarget, Epic, ExtraMap, GroundRef, LineRange, Project, Rank, Release,
    ReleaseGate, Story, StoryKind, StoryStage, Task, TaskKind, TaskStage, Timestamp, VersionMeta,
    VersionStatus,
};
pub use events::{EventPayload, EventRecord, Relation};
pub use ids::{
    AssetId, ComponentId, DecisionId, DocId, EntityKind, EpicId, ProjectId, ReleaseId, StoryId,
    TaskId,
};
pub use mutations::{
    CreateStoryRequest, CreateTaskRequest, RegisterDocRequest, ResolveDecisionRequest,
    UpdateStoryRequest, UpdateTaskRequest,
};
pub use queries::{
    AssetQuery, ComponentQuery, DecisionQuery, DecisionStatusFilter, DocQuery, EpicQuery,
    LiveQuery, ProjectQuery, ReleaseQuery, StoryQuery, TaskQuery,
};
pub use validate::{CycleKind, DataSet, ValidationError};
pub use views::{
    ApiEnvelope, ComponentView, DocContentView, EpicView, FlagState, HealthView, LiveState,
    MailboxSummary, ProgressRollup, ReleaseView, ServiceReleaseInfo, StoryView,
};
pub mod figure;
