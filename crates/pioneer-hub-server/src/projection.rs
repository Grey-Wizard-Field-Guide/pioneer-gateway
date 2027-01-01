//! Disposable in-memory projection rebuilt from the project's JSONL segments.
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;

use pioneer_hub_contract::{
    Asset, AssetQuery, AssetTarget, ComponentId, ComponentQuery, ComponentView, DataSet, Decision,
    DecisionId, DecisionQuery, DecisionStatusFilter, DecisionTarget, Doc, DocContentView, DocId,
    DocLocation, DocQuery, DocTarget, EntityKind, EpicId, EpicQuery, EpicView, EventPayload,
    EventRecord, FlagState, GroundRef, ProgressRollup, Project, ProjectId, ProjectQuery, Relation,
    ReleaseId, ReleaseQuery, ReleaseView, Story, StoryId, StoryKind, StoryQuery, StoryView, Task,
    TaskId, TaskQuery, VersionStatus,
};

use crate::error::ServerError;
use crate::event_log::EventLog;
pub const PROJECTION_SCHEMA_VERSION: u32 = 1;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncReport {
    pub rebuilt_from_scratch: bool,
    pub events_applied: usize,
    pub last_applied_seq: u64,
}

/// Backend-agnostic read projection contract.
pub trait ProjectionStore: Send + Sync {
    fn projection_schema_version(&self) -> u32;
    fn last_applied_seq(&self) -> Result<u64, ServerError>;
    fn needs_rebuild(&self) -> Result<bool, ServerError>;
    fn reset(&self) -> Result<(), ServerError>;
    fn apply_events(&self, events: &[EventRecord]) -> Result<u64, ServerError>;
    fn load_dataset(&self) -> Result<DataSet, ServerError>;
    fn sync_from_log(&self, log: &EventLog) -> Result<SyncReport, ServerError>;
}

#[derive(Default, Clone)]
struct Index {
    nodes: BTreeMap<(String, String), Arc<str>>,
    edges: BTreeMap<(String, String), BTreeSet<String>>,
    last: u64,
    version: Option<u32>,
    digest: Sha256,
}
pub struct MemoryProjectionStore {
    version: u32,
    index: Mutex<Index>,
}
impl Default for MemoryProjectionStore {
    fn default() -> Self {
        Self::new(PROJECTION_SCHEMA_VERSION)
    }
}
impl MemoryProjectionStore {
    pub fn new(version: u32) -> Self {
        Self {
            version,
            index: Mutex::default(),
        }
    }
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Index>, ServerError> {
        self.index
            .lock()
            .map_err(|_| ServerError::Projection("projection lock poisoned".into()))
    }
    pub fn active_edges(&self, src: &str, relation: &Relation) -> Result<Vec<String>, ServerError> {
        Ok(self
            .lock()?
            .edges
            .get(&(src.into(), relation.as_str().into()))
            .into_iter()
            .flatten()
            .cloned()
            .collect())
    }
}
impl Index {
    fn apply(&mut self, events: &[EventRecord]) -> Result<(), ServerError> {
        for ev in events {
            if ev.seq != self.last + 1 {
                return Err(ServerError::Projection(format!(
                    "expected seq {}, got {}",
                    self.last + 1,
                    ev.seq
                )));
            }
            apply_single_event(self, ev)?;
            self.digest.update(serde_json::to_vec(ev)?);
            self.last = ev.seq;
        }
        Ok(())
    }
}
impl ProjectionStore for MemoryProjectionStore {
    fn projection_schema_version(&self) -> u32 {
        self.version
    }
    fn last_applied_seq(&self) -> Result<u64, ServerError> {
        Ok(self.lock()?.last)
    }
    fn needs_rebuild(&self) -> Result<bool, ServerError> {
        Ok(self.lock()?.version != Some(self.version))
    }
    fn reset(&self) -> Result<(), ServerError> {
        *self.lock()? = Index {
            version: Some(self.version),
            ..Default::default()
        };
        Ok(())
    }
    fn apply_events(&self, events: &[EventRecord]) -> Result<u64, ServerError> {
        // Publish a complete batch or leave the previous snapshot unchanged.
        let mut current = self.lock()?;
        let mut next = current.clone();
        next.version = Some(self.version);
        next.apply(events)?;
        *current = next;
        Ok(current.last)
    }
    fn sync_from_log(&self, log: &EventLog) -> Result<SyncReport, ServerError> {
        let mut current = self.lock()?;
        let records = log.read_all()?;
        let count = current.last as usize;
        // Compare the prefix too: a replaced log can have the same length.
        let mut digest = Sha256::new();
        for ev in records.iter().take(count) {
            digest.update(serde_json::to_vec(ev)?);
        }
        let rebuilt = current.version != Some(self.version)
            || records.len() < count
            || digest.finalize() != current.digest.clone().finalize();
        let start = if rebuilt { 0 } else { count };
        if rebuilt || start < records.len() {
            let mut next = if rebuilt {
                Index {
                    version: Some(self.version),
                    ..Default::default()
                }
            } else {
                current.clone()
            };
            next.apply(&records[start..])?;
            *current = next;
        }
        Ok(SyncReport {
            rebuilt_from_scratch: rebuilt,
            events_applied: records.len() - start,
            last_applied_seq: current.last,
        })
    }
    fn load_dataset(&self) -> Result<DataSet, ServerError> {
        let mut ds = DataSet::default();
        for ((kind, _), data_json) in &self.lock()?.nodes {
            match kind.as_str() {
                "project" => ds.projects.push(serde_json::from_str(data_json)?),
                "release" => ds.releases.push(serde_json::from_str(data_json)?),
                "component" => ds.components.push(serde_json::from_str(data_json)?),
                "epic" => ds.epics.push(serde_json::from_str(data_json)?),
                "story" => ds.stories.push(serde_json::from_str(data_json)?),
                "task" => ds.tasks.push(serde_json::from_str(data_json)?),
                "decision" => ds.decisions.push(serde_json::from_str(data_json)?),
                "doc" => ds.docs.push(serde_json::from_str(data_json)?),
                "asset" => ds.assets.push(serde_json::from_str(data_json)?),
                other => {
                    return Err(ServerError::Projection(format!(
                        "unknown entity kind in projection: '{other}'"
                    )));
                }
            }
        }

        sort_dataset_canonically(&mut ds);
        Ok(ds)
    }
}
fn apply_single_event(tx: &mut Index, ev: &EventRecord) -> Result<(), ServerError> {
    match &ev.payload {
        EventPayload::Node { id, kind, data, .. } => apply_node_event(tx, id, *kind, data),
        EventPayload::Edge {
            src,
            relation,
            dst,
            meta,
        } => apply_edge_event(tx, src, relation, dst, meta.as_ref()),
        EventPayload::End { src, relation, dst } => apply_end_event(tx, src, relation, dst),
    }
}

fn apply_node_event(
    tx: &mut Index,
    id: &str,
    kind: EntityKind,
    data: &serde_json::Value,
) -> Result<(), ServerError> {
    tx.nodes.insert(
        (kind.to_string(), id.into()),
        serde_json::to_string(data)?.into(),
    );
    // Mirror canonical structural links embedded in the entity node into `edges`.
    match kind {
        EntityKind::Story => {
            let story: Story = serde_json::from_value(data.clone())?;
            sync_node_edges(tx, id, &Relation::BelongsTo, &[story.epic_id.as_str()])?;
            sync_node_edges(tx, id, &Relation::InRelease, &[story.release_id.as_str()])?;
            let comps: Vec<&str> = story
                .component_ids
                .iter()
                .map(ComponentId::as_str)
                .collect();
            sync_node_edges(tx, id, &Relation::Touches, &comps)?;
            let deps: Vec<&str> = story.depends_on.iter().map(StoryId::as_str).collect();
            sync_node_edges(tx, id, &Relation::DependsOn, &deps)?;
        }
        EntityKind::Task => {
            let task: Task = serde_json::from_value(data.clone())?;
            sync_node_edges(tx, id, &Relation::BelongsTo, &[task.story_id.as_str()])?;
            let deps: Vec<&str> = task.depends_on.iter().map(TaskId::as_str).collect();
            sync_node_edges(tx, id, &Relation::DependsOn, &deps)?;
        }
        EntityKind::Doc => {
            let doc: Doc = serde_json::from_value(data.clone())?;
            let targets: Vec<&str> = doc.target.id_str().into_iter().collect();
            sync_node_edges(tx, id, &Relation::AttachedTo, &targets)?;
            let sup: Vec<&str> = doc.version.supersedes.iter().map(DocId::as_str).collect();
            sync_node_edges(tx, id, &Relation::Supersedes, &sup)?;
            if let Some(old_doc_id) = &doc.version.supersedes {
                mark_doc_superseded(tx, old_doc_id.as_str())?;
            }
        }
        EntityKind::Decision => {
            let dec: Decision = serde_json::from_value(data.clone())?;
            sync_node_edges(tx, id, &Relation::AttachedTo, &[dec.target.id_str()])?;
            let sup: Vec<&str> = dec
                .version
                .supersedes
                .iter()
                .map(DecisionId::as_str)
                .collect();
            sync_node_edges(tx, id, &Relation::Supersedes, &sup)?;
            if let Some(old_dec_id) = &dec.version.supersedes {
                mark_decision_superseded(tx, old_dec_id.as_str())?;
            }
        }
        EntityKind::Asset => {
            let asset: Asset = serde_json::from_value(data.clone())?;
            sync_node_edges(tx, id, &Relation::AttachedTo, &[asset.target.id_str()])?;
        }
        EntityKind::Project
        | EntityKind::Release
        | EntityKind::Component
        | EntityKind::Epic => {}
    }

    Ok(())
}

fn sync_node_edges(
    tx: &mut Index,
    src: &str,
    relation: &Relation,
    dsts: &[&str],
) -> Result<(), ServerError> {
    tx.edges.insert(
        (src.into(), relation.as_str().into()),
        dsts.iter().map(|v| v.to_string()).collect(),
    );
    Ok(())
}
fn apply_edge_event(
    tx: &mut Index,
    src: &str,
    relation: &Relation,
    dst: &str,
    meta: Option<&serde_json::Value>,
) -> Result<(), ServerError> {
    tx.edges
        .entry((src.into(), relation.as_str().into()))
        .or_default()
        .insert(dst.into());
    // Keep materialized entity JSON synchronized with Liminal edge assertions.
    match relation {
        Relation::InRelease => {
            if let Some(mut story) = load_node::<Story>(tx, EntityKind::Story, src)? {
                story.release_id = ReleaseId::new(dst);
                update_node(tx, EntityKind::Story, src, &story)?;
            }
        }
        Relation::BelongsTo => {
            if let Some(mut story) = load_node::<Story>(tx, EntityKind::Story, src)? {
                story.epic_id = EpicId::new(dst);
                update_node(tx, EntityKind::Story, src, &story)?;
            } else if let Some(mut task) = load_node::<Task>(tx, EntityKind::Task, src)? {
                task.story_id = StoryId::new(dst);
                update_node(tx, EntityKind::Task, src, &task)?;
            }
        }
        Relation::Touches => {
            if let Some(mut story) = load_node::<Story>(tx, EntityKind::Story, src)? {
                let cid = ComponentId::new(dst);
                if !story.component_ids.contains(&cid) {
                    story.component_ids.push(cid);
                    update_node(tx, EntityKind::Story, src, &story)?;
                }
            }
        }
        Relation::DependsOn => {
            if let Some(mut story) = load_node::<Story>(tx, EntityKind::Story, src)? {
                let dep = StoryId::new(dst);
                if !story.depends_on.contains(&dep) {
                    story.depends_on.push(dep);
                    update_node(tx, EntityKind::Story, src, &story)?;
                }
            } else if let Some(mut task) = load_node::<Task>(tx, EntityKind::Task, src)? {
                let dep = TaskId::new(dst);
                if !task.depends_on.contains(&dep) {
                    task.depends_on.push(dep);
                    update_node(tx, EntityKind::Task, src, &task)?;
                }
            }
        }
        Relation::Supersedes => {
            if let Some(mut doc) = load_node::<Doc>(tx, EntityKind::Doc, src)? {
                doc.version.supersedes = Some(DocId::new(dst));
                update_node(tx, EntityKind::Doc, src, &doc)?;
                mark_doc_superseded(tx, dst)?;
            } else if let Some(mut dec) = load_node::<Decision>(tx, EntityKind::Decision, src)? {
                dec.version.supersedes = Some(DecisionId::new(dst));
                update_node(tx, EntityKind::Decision, src, &dec)?;
                mark_decision_superseded(tx, dst)?;
            }
        }
        Relation::Grounds => {
            if let Some(meta_val) = meta
                && let Ok(ground) = serde_json::from_value::<GroundRef>(meta_val.clone())
            {
                if let Some(mut doc) = load_node::<Doc>(tx, EntityKind::Doc, src)? {
                    if !doc.version.grounds.contains(&ground) {
                        doc.version.grounds.push(ground);
                        update_node(tx, EntityKind::Doc, src, &doc)?;
                    }
                } else if let Some(mut dec) = load_node::<Decision>(tx, EntityKind::Decision, src)?
                    && !dec.version.grounds.contains(&ground)
                {
                    dec.version.grounds.push(ground);
                    update_node(tx, EntityKind::Decision, src, &dec)?;
                }
            }
        }
        Relation::AttachedTo | Relation::Custom(_) => {}
    }

    Ok(())
}

fn apply_end_event(
    tx: &mut Index,
    src: &str,
    relation: &Relation,
    dst: &str,
) -> Result<(), ServerError> {
    if let Some(edges) = tx.edges.get_mut(&(src.into(), relation.as_str().into())) {
        edges.remove(dst);
    }
    match relation {
        Relation::Touches => {
            if let Some(mut story) = load_node::<Story>(tx, EntityKind::Story, src)? {
                let before = story.component_ids.len();
                story.component_ids.retain(|c| c.as_str() != dst);
                if story.component_ids.len() != before {
                    update_node(tx, EntityKind::Story, src, &story)?;
                }
            }
        }
        Relation::DependsOn => {
            if let Some(mut story) = load_node::<Story>(tx, EntityKind::Story, src)? {
                let before = story.depends_on.len();
                story.depends_on.retain(|d| d.as_str() != dst);
                if story.depends_on.len() != before {
                    update_node(tx, EntityKind::Story, src, &story)?;
                }
            } else if let Some(mut task) = load_node::<Task>(tx, EntityKind::Task, src)? {
                let before = task.depends_on.len();
                task.depends_on.retain(|d| d.as_str() != dst);
                if task.depends_on.len() != before {
                    update_node(tx, EntityKind::Task, src, &task)?;
                }
            }
        }
        Relation::Supersedes => {
            if let Some(mut doc) = load_node::<Doc>(tx, EntityKind::Doc, src)?
                && doc.version.supersedes.as_ref().map(DocId::as_str) == Some(dst)
            {
                doc.version.supersedes = None;
                update_node(tx, EntityKind::Doc, src, &doc)?;
            } else if let Some(mut dec) = load_node::<Decision>(tx, EntityKind::Decision, src)?
                && dec.version.supersedes.as_ref().map(DecisionId::as_str) == Some(dst)
            {
                dec.version.supersedes = None;
                update_node(tx, EntityKind::Decision, src, &dec)?;
            }
        }
        Relation::InRelease
        | Relation::BelongsTo
        | Relation::AttachedTo
        | Relation::Grounds
        | Relation::Custom(_) => {}
    }

    Ok(())
}

fn mark_doc_superseded(tx: &mut Index, doc_id: &str) -> Result<(), ServerError> {
    if let Some(mut old_doc) = load_node::<Doc>(tx, EntityKind::Doc, doc_id)?
        && old_doc.version.status != VersionStatus::Superseded
    {
        old_doc.version.status = VersionStatus::Superseded;
        update_node(tx, EntityKind::Doc, doc_id, &old_doc)?;
    }
    Ok(())
}

fn mark_decision_superseded(tx: &mut Index, dec_id: &str) -> Result<(), ServerError> {
    if let Some(mut old_dec) = load_node::<Decision>(tx, EntityKind::Decision, dec_id)?
        && old_dec.version.status != VersionStatus::Superseded
    {
        old_dec.version.status = VersionStatus::Superseded;
        update_node(tx, EntityKind::Decision, dec_id, &old_dec)?;
    }
    Ok(())
}

fn load_node<T: serde::de::DeserializeOwned>(
    tx: &mut Index,
    kind: EntityKind,
    id: &str,
) -> Result<Option<T>, ServerError> {
    tx.nodes
        .get(&(kind.to_string(), id.into()))
        .map(|v| serde_json::from_str(v).map_err(ServerError::from))
        .transpose()
}
fn update_node<T: serde::Serialize>(
    tx: &mut Index,
    kind: EntityKind,
    id: &str,
    entity: &T,
) -> Result<(), ServerError> {
    tx.nodes.insert(
        (kind.to_string(), id.into()),
        serde_json::to_string(entity)?.into(),
    );
    Ok(())
}
/// Keep incremental updates and full replay in the same canonical order.
pub fn sort_dataset_canonically(ds: &mut DataSet) {
    ds.projects.sort_by(|a, b| a.id.cmp(&b.id));
    ds.releases.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| a.id.cmp(&b.id))
    });
    ds.components
        .sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
    ds.epics.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| a.id.cmp(&b.id))
    });
    ds.stories.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| a.id.cmp(&b.id))
    });
    ds.tasks.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| a.id.cmp(&b.id))
    });
    ds.decisions.sort_by(|a, b| a.id.cmp(&b.id));
    ds.docs.sort_by(|a, b| a.id.cmp(&b.id));
    ds.assets.sort_by(|a, b| a.id.cmp(&b.id));
}

// ---------------------------------------------------------------------------
// Query & View Projection Helpers over a Validated DataSet
// ---------------------------------------------------------------------------

/// Query projects matching `ProjectQuery`.
pub fn query_projects(ds: &DataSet, q: &ProjectQuery) -> Vec<Project> {
    ds.projects
        .iter()
        .filter(|p| q.include_archived || p.archived_at.is_none())
        .filter(|p| q.project_id.as_ref().is_none_or(|id| &p.id == id))
        .filter(|p| q.slug.as_ref().is_none_or(|slug| &p.slug == slug))
        .cloned()
        .collect()
}

/// Query aggregated `ReleaseView`s matching `ReleaseQuery`.
pub fn query_releases(ds: &DataSet, q: &ReleaseQuery) -> Vec<ReleaseView> {
    ds.releases
        .iter()
        .filter(|r| q.include_archived || r.archived_at.is_none())
        .filter(|r| q.project_id.as_ref().is_none_or(|pid| &r.project_id == pid))
        .filter_map(|r| ds.release_view(&r.id))
        .collect()
}

/// Query aggregated `ComponentView`s matching `ComponentQuery`.
pub fn query_components(ds: &DataSet, q: &ComponentQuery) -> Vec<ComponentView> {
    ds.components
        .iter()
        .filter(|c| q.include_archived || c.archived_at.is_none())
        .filter(|c| q.project_id.as_ref().is_none_or(|pid| &c.project_id == pid))
        .filter_map(|c| ds.component_view(&c.id))
        .collect()
}

/// Query aggregated `EpicView`s matching `EpicQuery`.
///
/// When `q.release_id` is supplied, returns Epics that have at least one
/// non-archived Story in that Release, with stories/decisions/rollup scoped to it.
pub fn query_epics(ds: &DataSet, q: &EpicQuery) -> Vec<EpicView> {
    ds.epics
        .iter()
        .filter(|e| q.include_archived || e.archived_at.is_none())
        .filter(|e| q.project_id.as_ref().is_none_or(|pid| &e.project_id == pid))
        .filter_map(|e| match &q.release_id {
            None => ds.epic_view(&e.id),
            Some(rid) => epic_view_for_release(ds, &e.id, rid),
        })
        .collect()
}

fn epic_view_for_release(
    ds: &DataSet,
    epic_id: &EpicId,
    release_id: &ReleaseId,
) -> Option<EpicView> {
    let epic = ds.epics.iter().find(|e| &e.id == epic_id)?.clone();
    let stories: Vec<&Story> = ds
        .stories
        .iter()
        .filter(|s| {
            &s.epic_id == epic_id
                && &s.release_id == release_id
                && s.archived_at.is_none()
        })
        .collect();
    if stories.is_empty() {
        return None;
    }
    let story_ids: HashSet<&StoryId> = stories.iter().map(|s| &s.id).collect();
    let chores_story_ids = stories
        .iter()
        .filter(|s| s.kind == StoryKind::Chores)
        .map(|s| s.id.clone())
        .collect();
    let tasks: Vec<&Task> = ds
        .tasks
        .iter()
        .filter(|t| story_ids.contains(&t.story_id) && t.archived_at.is_none())
        .collect();
    let decisions: Vec<Decision> = ds
        .decisions
        .iter()
        .filter(|d| {
            d.archived_at.is_none()
                && match &d.target {
                    DecisionTarget::Epic(eid) => eid == epic_id,
                    DecisionTarget::Story(sid) => story_ids.contains(sid),
                    _ => false,
                }
        })
        .cloned()
        .collect();
    let open_decisions = decisions.iter().filter(|d| d.is_open()).count() as u32;
    let rollup = ProgressRollup::from_items(&stories, &tasks, open_decisions);
    let docs = ds
        .docs
        .iter()
        .filter(|d| d.archived_at.is_none() && d.target == DocTarget::Epic(epic_id.clone()))
        .cloned()
        .collect();
    let assets = ds
        .assets
        .iter()
        .filter(|a| a.archived_at.is_none() && a.target == AssetTarget::Epic(epic_id.clone()))
        .cloned()
        .collect();

    Some(EpicView {
        epic,
        rollup,
        stories: stories.into_iter().cloned().collect(),
        chores_story_ids,
        decisions,
        docs,
        assets,
    })
}

/// Query Stories matching `StoryQuery`.
pub fn query_stories(ds: &DataSet, q: &StoryQuery) -> Vec<Story> {
    ds.stories
        .iter()
        .filter(|s| q.include_archived || s.archived_at.is_none())
        .filter(|s| q.project_id.as_ref().is_none_or(|pid| &s.project_id == pid))
        .filter(|s| {
            q.release_id
                .as_ref()
                .is_none_or(|rid| &s.release_id == rid)
        })
        .filter(|s| q.epic_id.as_ref().is_none_or(|eid| &s.epic_id == eid))
        .filter(|s| {
            q.component_id
                .as_ref()
                .is_none_or(|cid| s.component_ids.contains(cid))
        })
        .filter(|s| q.kind.is_none_or(|k| s.kind == k))
        .filter(|s| q.rank.is_none_or(|r| s.rank == r))
        .filter(|s| q.stage.is_none_or(|st| s.stage == st))
        .filter(|s| q.blocked.is_none_or(|b| s.blocked_reason.is_some() == b))
        .filter(|s| q.has_flag.is_none_or(|hf| s.flag_name.is_some() == hf))
        .cloned()
        .collect()
}

/// Build a `StoryView` enriched with optional live `FlagState`.
pub fn build_story_view(
    ds: &DataSet,
    story_id: &StoryId,
    live_flags: &[FlagState],
) -> Option<StoryView> {
    let story = ds.stories.iter().find(|s| &s.id == story_id)?;
    let flag = story.flag_name.as_ref().map(|flag_name| {
        live_flags
            .iter()
            .find(|f| f.name == *flag_name)
            .cloned()
            .unwrap_or_else(|| FlagState {
                name: flag_name.clone(),
                on_test: None,
                on_prod: None,
                source: None,
            })
    });
    ds.story_view(story_id, flag)
}

/// Query Tasks matching `TaskQuery`.
pub fn query_tasks(ds: &DataSet, q: &TaskQuery) -> Vec<Task> {
    let story_map: std::collections::HashMap<&StoryId, &Story> =
        ds.stories.iter().map(|s| (&s.id, s)).collect();

    ds.tasks
        .iter()
        .filter(|t| q.include_archived || t.archived_at.is_none())
        .filter(|t| q.project_id.as_ref().is_none_or(|pid| &t.project_id == pid))
        .filter(|t| q.story_id.as_ref().is_none_or(|sid| &t.story_id == sid))
        .filter(|t| {
            q.epic_id.as_ref().is_none_or(|eid| {
                story_map
                    .get(&t.story_id)
                    .is_some_and(|s| &s.epic_id == eid)
            })
        })
        .filter(|t| {
            q.release_id.as_ref().is_none_or(|rid| {
                story_map
                    .get(&t.story_id)
                    .is_some_and(|s| &s.release_id == rid)
            })
        })
        .filter(|t| {
            q.owner.as_ref().is_none_or(|owner| {
                t.owner
                    .as_deref()
                    .is_some_and(|o| o.eq_ignore_ascii_case(owner))
            })
        })
        .filter(|t| q.stage.is_none_or(|st| t.stage == st))
        .filter(|t| q.kind.is_none_or(|k| t.kind == k))
        .filter(|t| q.blocked.is_none_or(|b| t.blocked_reason.is_some() == b))
        .filter(|t| {
            q.source_ref.as_ref().is_none_or(|sr| {
                t.source_ref
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(sr))
            })
        })
        .cloned()
        .collect()
}

/// Query Decisions matching `DecisionQuery`.
pub fn query_decisions(ds: &DataSet, q: &DecisionQuery) -> Vec<Decision> {
    ds.decisions
        .iter()
        .filter(|d| q.include_archived || d.archived_at.is_none())
        .filter(|d| q.project_id.as_ref().is_none_or(|pid| &d.project_id == pid))
        .filter(|d| match q.status {
            None => true,
            Some(DecisionStatusFilter::Open) => d.is_open(),
            Some(DecisionStatusFilter::Resolved) => d.chosen.is_some(),
            Some(DecisionStatusFilter::Draft) => d.version.status == VersionStatus::Draft,
            Some(DecisionStatusFilter::Approved) => d.version.status == VersionStatus::Approved,
            Some(DecisionStatusFilter::Active) => d.version.status == VersionStatus::Active,
            Some(DecisionStatusFilter::Superseded) => d.version.status == VersionStatus::Superseded,
            Some(DecisionStatusFilter::Archived) => d.version.status == VersionStatus::Archived,
        })
        .filter(|d| q.target_kind.is_none_or(|tk| d.target.entity_kind() == tk))
        .filter(|d| {
            q.target_id
                .as_deref()
                .is_none_or(|tid| d.target.id_str() == tid)
        })
        .cloned()
        .collect()
}

/// Query Docs matching `DocQuery`.
pub fn query_docs(ds: &DataSet, q: &DocQuery) -> Vec<Doc> {
    ds.docs
        .iter()
        .filter(|d| q.include_archived || d.archived_at.is_none())
        .filter(|d| q.project_id.as_ref().is_none_or(|pid| &d.project_id == pid))
        .filter(|d| q.kind.is_none_or(|k| d.kind == k))
        .filter(|d| q.status.is_none_or(|st| d.version.status == st))
        .filter(|d| {
            q.target_kind
                .is_none_or(|tk| d.target.entity_kind() == Some(tk))
        })
        .filter(|d| {
            q.target_id
                .as_deref()
                .is_none_or(|tid| d.target.id_str() == Some(tid))
        })
        .filter(|d| !q.active_only || d.version.status == VersionStatus::Active)
        .cloned()
        .collect()
}

/// Build a resolved `DocContentView` for `GET /api/docs/{id}`.
pub fn build_doc_content_view(
    ds: &DataSet,
    doc_id: &DocId,
    project_dir: Option<&Path>,
) -> Option<DocContentView> {
    let doc = ds.docs.iter().find(|d| &d.id == doc_id)?.clone();

    let (content_markdown, reference_href) = match &doc.location {
        DocLocation::File { path, .. } => {
            let md = project_dir.and_then(|dir| read_safe_relative_file(dir, path));
            (md, None)
        }
        DocLocation::Reference { href } => (None, Some(href.clone())),
    };

    let superseded_by = ds
        .docs
        .iter()
        .filter(|other| {
            other.archived_at.is_none() && other.version.supersedes.as_ref() == Some(doc_id)
        })
        .min_by_key(|other| {
            let active_rank = u8::from(other.version.status != VersionStatus::Active);
            (active_rank, other.id.as_str())
        })
        .map(|other| other.id.clone());

    let assets = ds
        .assets
        .iter()
        .filter(|a| a.archived_at.is_none() && a.target == AssetTarget::Doc(doc_id.clone()))
        .cloned()
        .collect();

    Some(DocContentView {
        doc,
        content_markdown,
        reference_href,
        superseded_by,
        assets,
    })
}

/// Query Assets matching `AssetQuery`.
pub fn query_assets(ds: &DataSet, q: &AssetQuery) -> Vec<Asset> {
    ds.assets
        .iter()
        .filter(|a| q.include_archived || a.archived_at.is_none())
        .filter(|a| q.project_id.as_ref().is_none_or(|pid| &a.project_id == pid))
        .filter(|a| q.kind.is_none_or(|k| a.kind == k))
        .filter(|a| q.target_kind.is_none_or(|tk| a.target.entity_kind() == tk))
        .filter(|a| {
            q.target_id
                .as_deref()
                .is_none_or(|tid| a.target.id_str() == tid)
        })
        .cloned()
        .collect()
}

/// Read a relative file inside `base_dir`, refusing path traversal (`..`, absolute paths,
/// or symlinks resolving outside `base_dir`).
fn read_safe_relative_file(base_dir: &Path, rel: &str) -> Option<String> {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return None;
    }
    for comp in rel_path.components() {
        if matches!(
            comp,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        ) {
            return None;
        }
    }
    let canon_base = std::fs::canonicalize(base_dir).ok()?;
    let canon_full = std::fs::canonicalize(base_dir.join(rel_path)).ok()?;
    if !canon_full.starts_with(&canon_base) || !canon_full.is_file() {
        return None;
    }
    std::fs::read_to_string(canon_full).ok()
}

/// Resolve a `ProjectId` from an optional project filter string (matching either `slug` or `id`).
pub fn resolve_project_id(ds: &DataSet, filter: Option<&str>) -> Option<ProjectId> {
    let f = filter?;
    ds.projects
        .iter()
        .find(|p| p.slug == f || p.id.as_str() == f)
        .map(|p| p.id.clone())
        .or_else(|| Some(ProjectId::new(f)))
}

/// Keep a `DataSet` valid by ensuring all invariants pass (returns detailed error if violated).
pub fn validate_dataset(ds: &DataSet) -> Result<(), ServerError> {
    let errs = ds.validate();
    if errs.is_empty() {
        Ok(())
    } else {
        Err(ServerError::Validation(errs))
    }
}

/// Convert a complete `DataSet` into a canonical sequence of Liminal `EventRecord`s
/// (`node` events for all 9 entity collections, plus `edge` events for typed relations).
pub fn dataset_to_events(
    ds: &DataSet,
    start_seq: u64,
    ts: &str,
    by: &str,
) -> Result<Vec<EventRecord>, ServerError> {
    let mut seq = start_seq;
    let mut events = Vec::new();

    for p in &ds.projects {
        events.push(EventRecord::from_entity(
            seq,
            ts,
            by,
            p.id.as_str(),
            EntityKind::Project,
            p,
        )?);
        seq += 1;
    }
    for r in &ds.releases {
        events.push(EventRecord::from_entity(
            seq,
            ts,
            by,
            r.id.as_str(),
            EntityKind::Release,
            r,
        )?);
        seq += 1;
    }
    for d in &ds.docs {
        events.push(EventRecord::from_entity(
            seq,
            ts,
            by,
            d.id.as_str(),
            EntityKind::Doc,
            d,
        )?);
        seq += 1;
    }
    for c in &ds.components {
        events.push(EventRecord::from_entity(
            seq,
            ts,
            by,
            c.id.as_str(),
            EntityKind::Component,
            c,
        )?);
        seq += 1;
    }
    for e in &ds.epics {
        events.push(EventRecord::from_entity(
            seq,
            ts,
            by,
            e.id.as_str(),
            EntityKind::Epic,
            e,
        )?);
        seq += 1;
    }
    for s in &ds.stories {
        events.push(EventRecord::from_entity(
            seq,
            ts,
            by,
            s.id.as_str(),
            EntityKind::Story,
            s,
        )?);
        seq += 1;
    }
    for t in &ds.tasks {
        events.push(EventRecord::from_entity(
            seq,
            ts,
            by,
            t.id.as_str(),
            EntityKind::Task,
            t,
        )?);
        seq += 1;
    }
    for dec in &ds.decisions {
        events.push(EventRecord::from_entity(
            seq,
            ts,
            by,
            dec.id.as_str(),
            EntityKind::Decision,
            dec,
        )?);
        seq += 1;
    }
    for a in &ds.assets {
        events.push(EventRecord::from_entity(
            seq,
            ts,
            by,
            a.id.as_str(),
            EntityKind::Asset,
            a,
        )?);
        seq += 1;
    }

    // Emit explicit Liminal edges for clear auditability in the JSONL stream.
    for s in &ds.stories {
        events.push(EventRecord::edge(
            seq,
            ts,
            by,
            s.id.as_str(),
            Relation::BelongsTo,
            s.epic_id.as_str(),
            None,
        ));
        seq += 1;
        events.push(EventRecord::edge(
            seq,
            ts,
            by,
            s.id.as_str(),
            Relation::InRelease,
            s.release_id.as_str(),
            None,
        ));
        seq += 1;
        for cid in &s.component_ids {
            events.push(EventRecord::edge(
                seq,
                ts,
                by,
                s.id.as_str(),
                Relation::Touches,
                cid.as_str(),
                None,
            ));
            seq += 1;
        }
        for dep in &s.depends_on {
            events.push(EventRecord::edge(
                seq,
                ts,
                by,
                s.id.as_str(),
                Relation::DependsOn,
                dep.as_str(),
                None,
            ));
            seq += 1;
        }
    }

    for t in &ds.tasks {
        events.push(EventRecord::edge(
            seq,
            ts,
            by,
            t.id.as_str(),
            Relation::BelongsTo,
            t.story_id.as_str(),
            None,
        ));
        seq += 1;
        for dep in &t.depends_on {
            events.push(EventRecord::edge(
                seq,
                ts,
                by,
                t.id.as_str(),
                Relation::DependsOn,
                dep.as_str(),
                None,
            ));
            seq += 1;
        }
    }

    Ok(events)
}

/// Merge multiple per-project `DataSet`s into a single combined `DataSet`.
pub fn merge_datasets(datasets: impl IntoIterator<Item = DataSet>) -> DataSet {
    let mut merged = DataSet::default();
    for mut ds in datasets {
        merged.projects.append(&mut ds.projects);
        merged.releases.append(&mut ds.releases);
        merged.components.append(&mut ds.components);
        merged.epics.append(&mut ds.epics);
        merged.stories.append(&mut ds.stories);
        merged.tasks.append(&mut ds.tasks);
        merged.decisions.append(&mut ds.decisions);
        merged.docs.append(&mut ds.docs);
        merged.assets.append(&mut ds.assets);
    }
    sort_dataset_canonically(&mut merged);
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn read_safe_relative_file_rejects_symlinks_escaping_project_dir() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("hub-proj-sym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let proj_dir = root.join("project");
        let docs_dir = proj_dir.join("docs");
        let outside = root.join("outside.txt");
        std::fs::create_dir_all(&docs_dir).unwrap();
        std::fs::write(docs_dir.join("ok.md"), "# Safe Doc\n").unwrap();
        std::fs::write(&outside, "secret-outside-content").unwrap();
        symlink(&outside, docs_dir.join("escape.md")).unwrap();

        assert_eq!(
            read_safe_relative_file(&proj_dir, "docs/ok.md").as_deref(),
            Some("# Safe Doc\n")
        );
        assert_eq!(
            read_safe_relative_file(&proj_dir, "docs/escape.md"),
            None,
            "symlinks resolving outside the project directory must be refused"
        );
        assert_eq!(read_safe_relative_file(&proj_dir, "../outside.txt"), None);

        let _ = std::fs::remove_dir_all(&root);
    }
}
