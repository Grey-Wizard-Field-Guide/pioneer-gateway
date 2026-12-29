//! Structural invariant validator and rollup helpers over a complete `DataSet`.
//!
//! Enforces every domain rule from `docs/plans/pioneer-hub-design.md`:
//! - Unique, non-empty IDs per entity collection
//! - Referential integrity (all foreign keys resolve)
//! - Same-project consistency across every reference
//! - `Component.arch_doc_id` points to a same-project `Architecture` doc attached to that component
//! - Every `Story` touches at least one `Component` (with no duplicate component IDs)
//! - At most one active (non-archived) `Chores` Story per `(epic_id, release_id)`
//! - Every `Task.depends_on` stays within the same `story_id`
//! - Acyclicity across `Story.depends_on`, `Task.depends_on`, `Doc.version.supersedes`,
//!   and `Decision.version.supersedes`
//! - At most one active `Plan`/`Spec` `Doc` per `Story`

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::entities::{
    Asset, AssetTarget, Component, Decision, DecisionTarget, Doc, DocKind, DocTarget, Epic,
    GroundRef, Project, Release, Story, StoryKind, Task, VersionStatus,
};
use crate::ids::{
    ComponentId, DecisionId, DocId, EntityKind, EpicId, ProjectId, ReleaseId, StoryId, TaskId,
};
use crate::views::{ComponentView, EpicView, FlagState, ProgressRollup, ReleaseView, StoryView};

/// Flat in-memory snapshot of all 9 canonical Pioneer Hub entity collections.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct DataSet {
    #[serde(default)]
    pub projects: Vec<Project>,
    #[serde(default)]
    pub releases: Vec<Release>,
    #[serde(default)]
    pub components: Vec<Component>,
    #[serde(default)]
    pub epics: Vec<Epic>,
    #[serde(default)]
    pub stories: Vec<Story>,
    #[serde(default)]
    pub tasks: Vec<Task>,
    #[serde(default)]
    pub decisions: Vec<Decision>,
    #[serde(default)]
    pub docs: Vec<Doc>,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

/// Which directed graph contained a cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CycleKind {
    StoryDependsOn,
    TaskDependsOn,
    DocSupersedes,
    DecisionSupersedes,
}

impl fmt::Display for CycleKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::StoryDependsOn => "Story.depends_on",
            Self::TaskDependsOn => "Task.depends_on",
            Self::DocSupersedes => "Doc.version.supersedes",
            Self::DecisionSupersedes => "Decision.version.supersedes",
        };
        f.write_str(s)
    }
}

/// Structured invariant violation returned by [`DataSet::validate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ValidationError {
    EmptyId {
        kind: EntityKind,
    },
    DuplicateId {
        kind: EntityKind,
        id: String,
    },
    MissingReference {
        entity_kind: EntityKind,
        entity_id: String,
        field: String,
        target_kind: EntityKind,
        target_id: String,
    },
    CrossProjectReference {
        entity_kind: EntityKind,
        entity_id: String,
        entity_project: ProjectId,
        field: String,
        target_kind: EntityKind,
        target_id: String,
        target_project: ProjectId,
    },
    InvalidComponentArchDoc {
        component_id: ComponentId,
        doc_id: DocId,
        reason: String,
    },
    StoryMissingComponent {
        story_id: StoryId,
    },
    DuplicateStoryComponent {
        story_id: StoryId,
        component_id: ComponentId,
    },
    EmptyFlagName {
        story_id: StoryId,
    },
    DuplicateChoresStory {
        epic_id: EpicId,
        release_id: ReleaseId,
        story_ids: Vec<StoryId>,
    },
    TaskCrossStoryDependency {
        task_id: TaskId,
        story_id: StoryId,
        depends_on_task_id: TaskId,
        depends_on_story_id: StoryId,
    },
    CycleDetected {
        graph: CycleKind,
        cycle: Vec<String>,
    },
    MultipleActiveStoryPlans {
        story_id: StoryId,
        doc_ids: Vec<DocId>,
    },
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyId { kind } => write!(f, "{kind} has an empty id"),
            Self::DuplicateId { kind, id } => write!(f, "duplicate {kind} id '{id}'"),
            Self::MissingReference {
                entity_kind,
                entity_id,
                field,
                target_kind,
                target_id,
            } => write!(
                f,
                "{entity_kind} '{entity_id}' field '{field}' references missing {target_kind} '{target_id}'"
            ),
            Self::CrossProjectReference {
                entity_kind,
                entity_id,
                entity_project,
                field,
                target_kind,
                target_id,
                target_project,
            } => write!(
                f,
                "{entity_kind} '{entity_id}' (project '{entity_project}') field '{field}' references {target_kind} '{target_id}' in project '{target_project}'"
            ),
            Self::InvalidComponentArchDoc {
                component_id,
                doc_id,
                reason,
            } => write!(
                f,
                "component '{component_id}' arch_doc_id '{doc_id}' is invalid: {reason}"
            ),
            Self::StoryMissingComponent { story_id } => {
                write!(f, "story '{story_id}' must reference at least one component")
            }
            Self::DuplicateStoryComponent {
                story_id,
                component_id,
            } => write!(
                f,
                "story '{story_id}' lists component '{component_id}' more than once"
            ),
            Self::EmptyFlagName { story_id } => {
                write!(f, "story '{story_id}' has an empty or whitespace flag_name")
            }
            Self::DuplicateChoresStory {
                epic_id,
                release_id,
                story_ids,
            } => write!(
                f,
                "epic '{epic_id}' in release '{release_id}' has multiple active Chores stories: {:?}",
                story_ids
            ),
            Self::TaskCrossStoryDependency {
                task_id,
                story_id,
                depends_on_task_id,
                depends_on_story_id,
            } => write!(
                f,
                "task '{task_id}' (story '{story_id}') cannot depend on task '{depends_on_task_id}' in different story '{depends_on_story_id}'"
            ),
            Self::CycleDetected { graph, cycle } => {
                write!(f, "cycle detected in {graph}: {}", cycle.join(" -> "))
            }
            Self::MultipleActiveStoryPlans { story_id, doc_ids } => write!(
                f,
                "story '{story_id}' has multiple active Plan/Spec docs: {:?}",
                doc_ids
            ),
        }
    }
}

impl std::error::Error for ValidationError {}

impl DataSet {
    /// Validate every structural invariant across all entities in this `DataSet`.
    ///
    /// Returns an empty `Vec` when the dataset is completely valid.
    pub fn validate(&self) -> Vec<ValidationError> {
        let mut errors = Vec::new();

        // 1. Index entities and check non-empty & unique IDs.
        let projects = index_entities(
            &self.projects,
            EntityKind::Project,
            |p| &p.id,
            &mut errors,
        );
        let releases = index_entities(
            &self.releases,
            EntityKind::Release,
            |r| &r.id,
            &mut errors,
        );
        let components = index_entities(
            &self.components,
            EntityKind::Component,
            |c| &c.id,
            &mut errors,
        );
        let epics = index_entities(&self.epics, EntityKind::Epic, |e| &e.id, &mut errors);
        let stories = index_entities(&self.stories, EntityKind::Story, |s| &s.id, &mut errors);
        let tasks = index_entities(&self.tasks, EntityKind::Task, |t| &t.id, &mut errors);
        let decisions = index_entities(
            &self.decisions,
            EntityKind::Decision,
            |d| &d.id,
            &mut errors,
        );
        let docs = index_entities(&self.docs, EntityKind::Doc, |d| &d.id, &mut errors);
        let _assets = index_entities(&self.assets, EntityKind::Asset, |a| &a.id, &mut errors);

        // 2. Releases
        for r in &self.releases {
            check_project_fk(
                &projects,
                EntityKind::Release,
                r.id.as_str(),
                &r.project_id,
                &mut errors,
            );
        }

        // 3. Components (including arch_doc_id)
        for c in &self.components {
            check_project_fk(
                &projects,
                EntityKind::Component,
                c.id.as_str(),
                &c.project_id,
                &mut errors,
            );
            if let Some(doc_id) = &c.arch_doc_id {
                match docs.get(doc_id) {
                    None => errors.push(ValidationError::MissingReference {
                        entity_kind: EntityKind::Component,
                        entity_id: c.id.to_string(),
                        field: "arch_doc_id".into(),
                        target_kind: EntityKind::Doc,
                        target_id: doc_id.to_string(),
                    }),
                    Some(doc) => {
                        if doc.project_id != c.project_id {
                            errors.push(ValidationError::CrossProjectReference {
                                entity_kind: EntityKind::Component,
                                entity_id: c.id.to_string(),
                                entity_project: c.project_id.clone(),
                                field: "arch_doc_id".into(),
                                target_kind: EntityKind::Doc,
                                target_id: doc_id.to_string(),
                                target_project: doc.project_id.clone(),
                            });
                        }
                        if doc.kind != DocKind::Architecture {
                            errors.push(ValidationError::InvalidComponentArchDoc {
                                component_id: c.id.clone(),
                                doc_id: doc_id.clone(),
                                reason: format!("expected kind 'architecture', got {:?}", doc.kind),
                            });
                        }
                        if doc.target != DocTarget::Component(c.id.clone()) {
                            errors.push(ValidationError::InvalidComponentArchDoc {
                                component_id: c.id.clone(),
                                doc_id: doc_id.clone(),
                                reason: "doc target must point to this component".into(),
                            });
                        }
                    }
                }
            }
        }

        // 4. Epics
        for e in &self.epics {
            check_project_fk(
                &projects,
                EntityKind::Epic,
                e.id.as_str(),
                &e.project_id,
                &mut errors,
            );
        }

        // 5. Stories
        let mut chores_by_pair: BTreeMap<(EpicId, ReleaseId), Vec<StoryId>> = BTreeMap::new();
        for s in &self.stories {
            check_project_fk(
                &projects,
                EntityKind::Story,
                s.id.as_str(),
                &s.project_id,
                &mut errors,
            );

            // epic_id
            match epics.get(&s.epic_id) {
                None => errors.push(ValidationError::MissingReference {
                    entity_kind: EntityKind::Story,
                    entity_id: s.id.to_string(),
                    field: "epic_id".into(),
                    target_kind: EntityKind::Epic,
                    target_id: s.epic_id.to_string(),
                }),
                Some(epic) if epic.project_id != s.project_id => {
                    errors.push(ValidationError::CrossProjectReference {
                        entity_kind: EntityKind::Story,
                        entity_id: s.id.to_string(),
                        entity_project: s.project_id.clone(),
                        field: "epic_id".into(),
                        target_kind: EntityKind::Epic,
                        target_id: s.epic_id.to_string(),
                        target_project: epic.project_id.clone(),
                    });
                }
                _ => {}
            }

            // release_id
            match releases.get(&s.release_id) {
                None => errors.push(ValidationError::MissingReference {
                    entity_kind: EntityKind::Story,
                    entity_id: s.id.to_string(),
                    field: "release_id".into(),
                    target_kind: EntityKind::Release,
                    target_id: s.release_id.to_string(),
                }),
                Some(rel) if rel.project_id != s.project_id => {
                    errors.push(ValidationError::CrossProjectReference {
                        entity_kind: EntityKind::Story,
                        entity_id: s.id.to_string(),
                        entity_project: s.project_id.clone(),
                        field: "release_id".into(),
                        target_kind: EntityKind::Release,
                        target_id: s.release_id.to_string(),
                        target_project: rel.project_id.clone(),
                    });
                }
                _ => {}
            }

            // component_ids (>= 1, valid FK, same project, no duplicates)
            if s.component_ids.is_empty() {
                errors.push(ValidationError::StoryMissingComponent {
                    story_id: s.id.clone(),
                });
            }
            let mut seen_components = HashSet::new();
            for cid in &s.component_ids {
                if !seen_components.insert(cid) {
                    errors.push(ValidationError::DuplicateStoryComponent {
                        story_id: s.id.clone(),
                        component_id: cid.clone(),
                    });
                }
                match components.get(cid) {
                    None => errors.push(ValidationError::MissingReference {
                        entity_kind: EntityKind::Story,
                        entity_id: s.id.to_string(),
                        field: "component_ids".into(),
                        target_kind: EntityKind::Component,
                        target_id: cid.to_string(),
                    }),
                    Some(comp) if comp.project_id != s.project_id => {
                        errors.push(ValidationError::CrossProjectReference {
                            entity_kind: EntityKind::Story,
                            entity_id: s.id.to_string(),
                            entity_project: s.project_id.clone(),
                            field: "component_ids".into(),
                            target_kind: EntityKind::Component,
                            target_id: cid.to_string(),
                            target_project: comp.project_id.clone(),
                        });
                    }
                    _ => {}
                }
            }

            // flag_name non-empty if present
            if let Some(flag) = &s.flag_name
                && flag.trim().is_empty()
            {
                errors.push(ValidationError::EmptyFlagName {
                    story_id: s.id.clone(),
                });
            }

            // depends_on (Story IDs only, same project)
            for dep_id in &s.depends_on {
                match stories.get(dep_id) {
                    None => errors.push(ValidationError::MissingReference {
                        entity_kind: EntityKind::Story,
                        entity_id: s.id.to_string(),
                        field: "depends_on".into(),
                        target_kind: EntityKind::Story,
                        target_id: dep_id.to_string(),
                    }),
                    Some(dep) if dep.project_id != s.project_id => {
                        errors.push(ValidationError::CrossProjectReference {
                            entity_kind: EntityKind::Story,
                            entity_id: s.id.to_string(),
                            entity_project: s.project_id.clone(),
                            field: "depends_on".into(),
                            target_kind: EntityKind::Story,
                            target_id: dep_id.to_string(),
                            target_project: dep.project_id.clone(),
                        });
                    }
                    _ => {}
                }
            }

            // Track active Chores stories per (epic_id, release_id)
            if s.kind == StoryKind::Chores && s.archived_at.is_none() {
                chores_by_pair
                    .entry((s.epic_id.clone(), s.release_id.clone()))
                    .or_default()
                    .push(s.id.clone());
            }
        }

        for ((epic_id, release_id), story_ids) in chores_by_pair {
            if story_ids.len() > 1 {
                errors.push(ValidationError::DuplicateChoresStory {
                    epic_id,
                    release_id,
                    story_ids,
                });
            }
        }

        // 6. Tasks
        for t in &self.tasks {
            check_project_fk(
                &projects,
                EntityKind::Task,
                t.id.as_str(),
                &t.project_id,
                &mut errors,
            );

            match stories.get(&t.story_id) {
                None => errors.push(ValidationError::MissingReference {
                    entity_kind: EntityKind::Task,
                    entity_id: t.id.to_string(),
                    field: "story_id".into(),
                    target_kind: EntityKind::Story,
                    target_id: t.story_id.to_string(),
                }),
                Some(story) if story.project_id != t.project_id => {
                    errors.push(ValidationError::CrossProjectReference {
                        entity_kind: EntityKind::Task,
                        entity_id: t.id.to_string(),
                        entity_project: t.project_id.clone(),
                        field: "story_id".into(),
                        target_kind: EntityKind::Story,
                        target_id: t.story_id.to_string(),
                        target_project: story.project_id.clone(),
                    });
                }
                _ => {}
            }

            for dep_id in &t.depends_on {
                match tasks.get(dep_id) {
                    None => errors.push(ValidationError::MissingReference {
                        entity_kind: EntityKind::Task,
                        entity_id: t.id.to_string(),
                        field: "depends_on".into(),
                        target_kind: EntityKind::Task,
                        target_id: dep_id.to_string(),
                    }),
                    Some(dep) => {
                        if dep.project_id != t.project_id {
                            errors.push(ValidationError::CrossProjectReference {
                                entity_kind: EntityKind::Task,
                                entity_id: t.id.to_string(),
                                entity_project: t.project_id.clone(),
                                field: "depends_on".into(),
                                target_kind: EntityKind::Task,
                                target_id: dep_id.to_string(),
                                target_project: dep.project_id.clone(),
                            });
                        }
                        if dep.story_id != t.story_id {
                            errors.push(ValidationError::TaskCrossStoryDependency {
                                task_id: t.id.clone(),
                                story_id: t.story_id.clone(),
                                depends_on_task_id: dep.id.clone(),
                                depends_on_story_id: dep.story_id.clone(),
                            });
                        }
                    }
                }
            }
        }

        // 7. Decisions
        for d in &self.decisions {
            check_project_fk(
                &projects,
                EntityKind::Decision,
                d.id.as_str(),
                &d.project_id,
                &mut errors,
            );

            match &d.target {
                DecisionTarget::Project(pid) => {
                    if !projects.contains_key(pid) {
                        errors.push(ValidationError::MissingReference {
                            entity_kind: EntityKind::Decision,
                            entity_id: d.id.to_string(),
                            field: "target".into(),
                            target_kind: EntityKind::Project,
                            target_id: pid.to_string(),
                        });
                    } else if pid != &d.project_id {
                        errors.push(ValidationError::CrossProjectReference {
                            entity_kind: EntityKind::Decision,
                            entity_id: d.id.to_string(),
                            entity_project: d.project_id.clone(),
                            field: "target".into(),
                            target_kind: EntityKind::Project,
                            target_id: pid.to_string(),
                            target_project: pid.clone(),
                        });
                    }
                }
                DecisionTarget::Release(rid) => match releases.get(rid) {
                    None => errors.push(ValidationError::MissingReference {
                        entity_kind: EntityKind::Decision,
                        entity_id: d.id.to_string(),
                        field: "target".into(),
                        target_kind: EntityKind::Release,
                        target_id: rid.to_string(),
                    }),
                    Some(rel) if rel.project_id != d.project_id => {
                        errors.push(ValidationError::CrossProjectReference {
                            entity_kind: EntityKind::Decision,
                            entity_id: d.id.to_string(),
                            entity_project: d.project_id.clone(),
                            field: "target".into(),
                            target_kind: EntityKind::Release,
                            target_id: rid.to_string(),
                            target_project: rel.project_id.clone(),
                        });
                    }
                    _ => {}
                },
                DecisionTarget::Epic(eid) => match epics.get(eid) {
                    None => errors.push(ValidationError::MissingReference {
                        entity_kind: EntityKind::Decision,
                        entity_id: d.id.to_string(),
                        field: "target".into(),
                        target_kind: EntityKind::Epic,
                        target_id: eid.to_string(),
                    }),
                    Some(epic) if epic.project_id != d.project_id => {
                        errors.push(ValidationError::CrossProjectReference {
                            entity_kind: EntityKind::Decision,
                            entity_id: d.id.to_string(),
                            entity_project: d.project_id.clone(),
                            field: "target".into(),
                            target_kind: EntityKind::Epic,
                            target_id: eid.to_string(),
                            target_project: epic.project_id.clone(),
                        });
                    }
                    _ => {}
                },
                DecisionTarget::Story(sid) => match stories.get(sid) {
                    None => errors.push(ValidationError::MissingReference {
                        entity_kind: EntityKind::Decision,
                        entity_id: d.id.to_string(),
                        field: "target".into(),
                        target_kind: EntityKind::Story,
                        target_id: sid.to_string(),
                    }),
                    Some(story) if story.project_id != d.project_id => {
                        errors.push(ValidationError::CrossProjectReference {
                            entity_kind: EntityKind::Decision,
                            entity_id: d.id.to_string(),
                            entity_project: d.project_id.clone(),
                            field: "target".into(),
                            target_kind: EntityKind::Story,
                            target_id: sid.to_string(),
                            target_project: story.project_id.clone(),
                        });
                    }
                    _ => {}
                },
            }

            if let Some(prev_id) = &d.version.supersedes {
                match decisions.get(prev_id) {
                    None => errors.push(ValidationError::MissingReference {
                        entity_kind: EntityKind::Decision,
                        entity_id: d.id.to_string(),
                        field: "version.supersedes".into(),
                        target_kind: EntityKind::Decision,
                        target_id: prev_id.to_string(),
                    }),
                    Some(prev) if prev.project_id != d.project_id => {
                        errors.push(ValidationError::CrossProjectReference {
                            entity_kind: EntityKind::Decision,
                            entity_id: d.id.to_string(),
                            entity_project: d.project_id.clone(),
                            field: "version.supersedes".into(),
                            target_kind: EntityKind::Decision,
                            target_id: prev_id.to_string(),
                            target_project: prev.project_id.clone(),
                        });
                    }
                    _ => {}
                }
            }
        }

        // 8. Docs + at most one active Plan/Spec per Story
        let mut active_story_plans: BTreeMap<StoryId, Vec<DocId>> = BTreeMap::new();
        for doc in &self.docs {
            check_project_fk(
                &projects,
                EntityKind::Doc,
                doc.id.as_str(),
                &doc.project_id,
                &mut errors,
            );

            match &doc.target {
                DocTarget::Project(pid) => {
                    if !projects.contains_key(pid) {
                        errors.push(ValidationError::MissingReference {
                            entity_kind: EntityKind::Doc,
                            entity_id: doc.id.to_string(),
                            field: "target".into(),
                            target_kind: EntityKind::Project,
                            target_id: pid.to_string(),
                        });
                    } else if pid != &doc.project_id {
                        errors.push(ValidationError::CrossProjectReference {
                            entity_kind: EntityKind::Doc,
                            entity_id: doc.id.to_string(),
                            entity_project: doc.project_id.clone(),
                            field: "target".into(),
                            target_kind: EntityKind::Project,
                            target_id: pid.to_string(),
                            target_project: pid.clone(),
                        });
                    }
                }
                DocTarget::Component(cid) => match components.get(cid) {
                    None => errors.push(ValidationError::MissingReference {
                        entity_kind: EntityKind::Doc,
                        entity_id: doc.id.to_string(),
                        field: "target".into(),
                        target_kind: EntityKind::Component,
                        target_id: cid.to_string(),
                    }),
                    Some(comp) if comp.project_id != doc.project_id => {
                        errors.push(ValidationError::CrossProjectReference {
                            entity_kind: EntityKind::Doc,
                            entity_id: doc.id.to_string(),
                            entity_project: doc.project_id.clone(),
                            field: "target".into(),
                            target_kind: EntityKind::Component,
                            target_id: cid.to_string(),
                            target_project: comp.project_id.clone(),
                        });
                    }
                    _ => {}
                },
                DocTarget::Epic(eid) => match epics.get(eid) {
                    None => errors.push(ValidationError::MissingReference {
                        entity_kind: EntityKind::Doc,
                        entity_id: doc.id.to_string(),
                        field: "target".into(),
                        target_kind: EntityKind::Epic,
                        target_id: eid.to_string(),
                    }),
                    Some(epic) if epic.project_id != doc.project_id => {
                        errors.push(ValidationError::CrossProjectReference {
                            entity_kind: EntityKind::Doc,
                            entity_id: doc.id.to_string(),
                            entity_project: doc.project_id.clone(),
                            field: "target".into(),
                            target_kind: EntityKind::Epic,
                            target_id: eid.to_string(),
                            target_project: epic.project_id.clone(),
                        });
                    }
                    _ => {}
                },
                DocTarget::Story(sid) => {
                    match stories.get(sid) {
                        None => errors.push(ValidationError::MissingReference {
                            entity_kind: EntityKind::Doc,
                            entity_id: doc.id.to_string(),
                            field: "target".into(),
                            target_kind: EntityKind::Story,
                            target_id: sid.to_string(),
                        }),
                        Some(story) if story.project_id != doc.project_id => {
                            errors.push(ValidationError::CrossProjectReference {
                                entity_kind: EntityKind::Doc,
                                entity_id: doc.id.to_string(),
                                entity_project: doc.project_id.clone(),
                                field: "target".into(),
                                target_kind: EntityKind::Story,
                                target_id: sid.to_string(),
                                target_project: story.project_id.clone(),
                            });
                        }
                        _ => {}
                    }

                    if doc.archived_at.is_none()
                        && doc.kind.is_story_plan_or_spec()
                        && doc.version.status == VersionStatus::Active
                    {
                        active_story_plans
                            .entry(sid.clone())
                            .or_default()
                            .push(doc.id.clone());
                    }
                }
                DocTarget::Reference => {}
            }

            if let Some(prev_id) = &doc.version.supersedes {
                match docs.get(prev_id) {
                    None => errors.push(ValidationError::MissingReference {
                        entity_kind: EntityKind::Doc,
                        entity_id: doc.id.to_string(),
                        field: "version.supersedes".into(),
                        target_kind: EntityKind::Doc,
                        target_id: prev_id.to_string(),
                    }),
                    Some(prev) if prev.project_id != doc.project_id => {
                        errors.push(ValidationError::CrossProjectReference {
                            entity_kind: EntityKind::Doc,
                            entity_id: doc.id.to_string(),
                            entity_project: doc.project_id.clone(),
                            field: "version.supersedes".into(),
                            target_kind: EntityKind::Doc,
                            target_id: prev_id.to_string(),
                            target_project: prev.project_id.clone(),
                        });
                    }
                    _ => {}
                }
            }
        }

        for (story_id, doc_ids) in active_story_plans {
            if doc_ids.len() > 1 {
                errors.push(ValidationError::MultipleActiveStoryPlans { story_id, doc_ids });
            }
        }

        // 9. Assets
        for asset in &self.assets {
            check_project_fk(
                &projects,
                EntityKind::Asset,
                asset.id.as_str(),
                &asset.project_id,
                &mut errors,
            );

            match &asset.target {
                AssetTarget::Component(cid) => match components.get(cid) {
                    None => errors.push(ValidationError::MissingReference {
                        entity_kind: EntityKind::Asset,
                        entity_id: asset.id.to_string(),
                        field: "target".into(),
                        target_kind: EntityKind::Component,
                        target_id: cid.to_string(),
                    }),
                    Some(comp) if comp.project_id != asset.project_id => {
                        errors.push(ValidationError::CrossProjectReference {
                            entity_kind: EntityKind::Asset,
                            entity_id: asset.id.to_string(),
                            entity_project: asset.project_id.clone(),
                            field: "target".into(),
                            target_kind: EntityKind::Component,
                            target_id: cid.to_string(),
                            target_project: comp.project_id.clone(),
                        });
                    }
                    _ => {}
                },
                AssetTarget::Epic(eid) => match epics.get(eid) {
                    None => errors.push(ValidationError::MissingReference {
                        entity_kind: EntityKind::Asset,
                        entity_id: asset.id.to_string(),
                        field: "target".into(),
                        target_kind: EntityKind::Epic,
                        target_id: eid.to_string(),
                    }),
                    Some(epic) if epic.project_id != asset.project_id => {
                        errors.push(ValidationError::CrossProjectReference {
                            entity_kind: EntityKind::Asset,
                            entity_id: asset.id.to_string(),
                            entity_project: asset.project_id.clone(),
                            field: "target".into(),
                            target_kind: EntityKind::Epic,
                            target_id: eid.to_string(),
                            target_project: epic.project_id.clone(),
                        });
                    }
                    _ => {}
                },
                AssetTarget::Story(sid) => match stories.get(sid) {
                    None => errors.push(ValidationError::MissingReference {
                        entity_kind: EntityKind::Asset,
                        entity_id: asset.id.to_string(),
                        field: "target".into(),
                        target_kind: EntityKind::Story,
                        target_id: sid.to_string(),
                    }),
                    Some(story) if story.project_id != asset.project_id => {
                        errors.push(ValidationError::CrossProjectReference {
                            entity_kind: EntityKind::Asset,
                            entity_id: asset.id.to_string(),
                            entity_project: asset.project_id.clone(),
                            field: "target".into(),
                            target_kind: EntityKind::Story,
                            target_id: sid.to_string(),
                            target_project: story.project_id.clone(),
                        });
                    }
                    _ => {}
                },
                AssetTarget::Doc(did) => match docs.get(did) {
                    None => errors.push(ValidationError::MissingReference {
                        entity_kind: EntityKind::Asset,
                        entity_id: asset.id.to_string(),
                        field: "target".into(),
                        target_kind: EntityKind::Doc,
                        target_id: did.to_string(),
                    }),
                    Some(doc) if doc.project_id != asset.project_id => {
                        errors.push(ValidationError::CrossProjectReference {
                            entity_kind: EntityKind::Asset,
                            entity_id: asset.id.to_string(),
                            entity_project: asset.project_id.clone(),
                            field: "target".into(),
                            target_kind: EntityKind::Doc,
                            target_id: did.to_string(),
                            target_project: doc.project_id.clone(),
                        });
                    }
                    _ => {}
                },
            }
        }

        // 10. Acyclicity checks across Story.depends_on, Task.depends_on,
        //     Doc.version.supersedes, and Decision.version.supersedes.
        let story_graph: BTreeMap<&str, Vec<&str>> = self
            .stories
            .iter()
            .map(|s| {
                (
                    s.id.as_str(),
                    s.depends_on.iter().map(StoryId::as_str).collect(),
                )
            })
            .collect();
        detect_cycles(&story_graph, CycleKind::StoryDependsOn, &mut errors);

        let task_graph: BTreeMap<&str, Vec<&str>> = self
            .tasks
            .iter()
            .map(|t| {
                (
                    t.id.as_str(),
                    t.depends_on.iter().map(TaskId::as_str).collect(),
                )
            })
            .collect();
        detect_cycles(&task_graph, CycleKind::TaskDependsOn, &mut errors);

        let doc_supersedes_graph: BTreeMap<&str, Vec<&str>> = self
            .docs
            .iter()
            .map(|d| {
                (
                    d.id.as_str(),
                    d.version.supersedes.iter().map(DocId::as_str).collect(),
                )
            })
            .collect();
        detect_cycles(&doc_supersedes_graph, CycleKind::DocSupersedes, &mut errors);

        let decision_supersedes_graph: BTreeMap<&str, Vec<&str>> = self
            .decisions
            .iter()
            .map(|d| {
                (
                    d.id.as_str(),
                    d.version
                        .supersedes
                        .iter()
                        .map(DecisionId::as_str)
                        .collect(),
                )
            })
            .collect();
        detect_cycles(
            &decision_supersedes_graph,
            CycleKind::DecisionSupersedes,
            &mut errors,
        );

        errors
    }

    /// Build a rolled-up `ReleaseView` for a given `ReleaseId`.
    pub fn release_view(&self, release_id: &ReleaseId) -> Option<ReleaseView> {
        let release = self.releases.iter().find(|r| &r.id == release_id)?.clone();
        let stories: Vec<&Story> = self
            .stories
            .iter()
            .filter(|s| &s.release_id == release_id && s.archived_at.is_none())
            .collect();
        let story_ids: HashSet<&StoryId> = stories.iter().map(|s| &s.id).collect();
        let tasks: Vec<&Task> = self
            .tasks
            .iter()
            .filter(|t| story_ids.contains(&t.story_id) && t.archived_at.is_none())
            .collect();
        let decisions: Vec<Decision> = self
            .decisions
            .iter()
            .filter(|d| {
                d.archived_at.is_none()
                    && match &d.target {
                        DecisionTarget::Release(rid) => rid == release_id,
                        DecisionTarget::Story(sid) => story_ids.contains(sid),
                        _ => false,
                    }
            })
            .cloned()
            .collect();
        let open_decisions = decisions.iter().filter(|d| d.is_open()).count() as u32;
        let rollup = ProgressRollup::from_items(&stories, &tasks, open_decisions);

        Some(ReleaseView {
            release,
            rollup,
            stories: stories.into_iter().cloned().collect(),
            decisions,
        })
    }

    /// Build a rolled-up `EpicView` for a given `EpicId`.
    pub fn epic_view(&self, epic_id: &EpicId) -> Option<EpicView> {
        let epic = self.epics.iter().find(|e| &e.id == epic_id)?.clone();
        let stories: Vec<&Story> = self
            .stories
            .iter()
            .filter(|s| &s.epic_id == epic_id && s.archived_at.is_none())
            .collect();
        let story_ids: HashSet<&StoryId> = stories.iter().map(|s| &s.id).collect();
        let chores_story_ids = stories
            .iter()
            .filter(|s| s.kind == StoryKind::Chores)
            .map(|s| s.id.clone())
            .collect();
        let tasks: Vec<&Task> = self
            .tasks
            .iter()
            .filter(|t| story_ids.contains(&t.story_id) && t.archived_at.is_none())
            .collect();
        let decisions: Vec<Decision> = self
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
        let docs = self
            .docs
            .iter()
            .filter(|d| d.archived_at.is_none() && d.target == DocTarget::Epic(epic_id.clone()))
            .cloned()
            .collect();
        let assets = self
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

    /// Build a rolled-up `ComponentView` for a given `ComponentId`.
    pub fn component_view(&self, component_id: &ComponentId) -> Option<ComponentView> {
        let component = self
            .components
            .iter()
            .find(|c| &c.id == component_id)?
            .clone();
        let arch_doc = component
            .arch_doc_id
            .as_ref()
            .and_then(|did| self.docs.iter().find(|d| &d.id == did).cloned());
        let stories: Vec<&Story> = self
            .stories
            .iter()
            .filter(|s| s.archived_at.is_none() && s.component_ids.contains(component_id))
            .collect();
        let story_ids: HashSet<&StoryId> = stories.iter().map(|s| &s.id).collect();
        let tasks: Vec<&Task> = self
            .tasks
            .iter()
            .filter(|t| story_ids.contains(&t.story_id) && t.archived_at.is_none())
            .collect();
        let open_decisions = self
            .decisions
            .iter()
            .filter(|d| {
                d.is_open()
                    && matches!(&d.target, DecisionTarget::Story(sid) if story_ids.contains(sid))
            })
            .count() as u32;
        let rollup = ProgressRollup::from_items(&stories, &tasks, open_decisions);
        let assets = self
            .assets
            .iter()
            .filter(|a| {
                a.archived_at.is_none() && a.target == AssetTarget::Component(component_id.clone())
            })
            .cloned()
            .collect();

        Some(ComponentView {
            component,
            arch_doc,
            rollup,
            stories: stories.into_iter().cloned().collect(),
            assets,
        })
    }

    /// Build a detailed `StoryView` for a given `StoryId`.
    pub fn story_view(&self, story_id: &StoryId, flag: Option<FlagState>) -> Option<StoryView> {
        let story = self.stories.iter().find(|s| &s.id == story_id)?.clone();
        let mut tasks: Vec<&Task> = self
            .tasks
            .iter()
            .filter(|t| &t.story_id == story_id && t.archived_at.is_none())
            .collect();
        tasks.sort_by_key(|t| (t.sort_order, t.id.as_str()));

        let docs: Vec<Doc> = self
            .docs
            .iter()
            .filter(|d| {
                if d.archived_at.is_some() {
                    return false;
                }
                if d.target == DocTarget::Story(story_id.clone()) {
                    return true;
                }
                d.version.status == VersionStatus::Active
                    && d.version.grounds.iter().any(|g| {
                        matches!(
                            g,
                            GroundRef::EntityRef {
                                kind: EntityKind::Story,
                                id
                            } if id == story_id.as_str()
                        )
                    })
            })
            .cloned()
            .collect();
        let active_plan = docs
            .iter()
            .find(|d| {
                d.target == DocTarget::Story(story_id.clone())
                    && d.kind.is_story_plan_or_spec()
                    && d.version.status == VersionStatus::Active
            })
            .cloned();
        let decisions: Vec<Decision> = self
            .decisions
            .iter()
            .filter(|d| {
                d.archived_at.is_none() && d.target == DecisionTarget::Story(story_id.clone())
            })
            .cloned()
            .collect();
        let open_decisions = decisions.iter().filter(|d| d.is_open()).count() as u32;
        let rollup = ProgressRollup::from_items(&[&story], &tasks, open_decisions);
        let assets = self
            .assets
            .iter()
            .filter(|a| a.archived_at.is_none() && a.target == AssetTarget::Story(story_id.clone()))
            .cloned()
            .collect();

        Some(StoryView {
            story,
            flag,
            rollup,
            tasks: tasks.into_iter().cloned().collect(),
            active_plan,
            docs,
            decisions,
            assets,
        })
    }
}

fn index_entities<'a, T, Id>(
    items: &'a [T],
    kind: EntityKind,
    id_fn: impl Fn(&'a T) -> &'a Id,
    errors: &mut Vec<ValidationError>,
) -> HashMap<&'a Id, &'a T>
where
    Id: Eq + std::hash::Hash + AsRef<str>,
{
    let mut map = HashMap::with_capacity(items.len());
    for item in items {
        let id = id_fn(item);
        if id.as_ref().trim().is_empty() {
            errors.push(ValidationError::EmptyId { kind });
            continue;
        }
        if map.insert(id, item).is_some() {
            errors.push(ValidationError::DuplicateId {
                kind,
                id: id.as_ref().to_owned(),
            });
        }
    }
    map
}

fn check_project_fk(
    projects: &HashMap<&ProjectId, &Project>,
    entity_kind: EntityKind,
    entity_id: &str,
    project_id: &ProjectId,
    errors: &mut Vec<ValidationError>,
) {
    if !projects.contains_key(project_id) {
        errors.push(ValidationError::MissingReference {
            entity_kind,
            entity_id: entity_id.to_owned(),
            field: "project_id".into(),
            target_kind: EntityKind::Project,
            target_id: project_id.to_string(),
        });
    }
}

/// Deterministic three-color DFS cycle detector for a directed graph.
fn detect_cycles(
    adj: &BTreeMap<&str, Vec<&str>>,
    graph: CycleKind,
    errors: &mut Vec<ValidationError>,
) {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Color {
        White,
        Gray,
        Black,
    }

    let mut color: HashMap<&str, Color> = adj.keys().map(|&k| (k, Color::White)).collect();
    let mut stack: Vec<&str> = Vec::new();
    let mut reported: BTreeSet<Vec<String>> = BTreeSet::new();

    fn dfs<'a>(
        node: &'a str,
        adj: &BTreeMap<&'a str, Vec<&'a str>>,
        color: &mut HashMap<&'a str, Color>,
        stack: &mut Vec<&'a str>,
        reported: &mut BTreeSet<Vec<String>>,
        graph: CycleKind,
        errors: &mut Vec<ValidationError>,
    ) {
        color.insert(node, Color::Gray);
        stack.push(node);

        if let Some(neighbors) = adj.get(node) {
            for &next in neighbors {
                match color.get(next).copied() {
                    Some(Color::White) => {
                        dfs(next, adj, color, stack, reported, graph, errors);
                    }
                    Some(Color::Gray) => {
                        if let Some(pos) = stack.iter().position(|&n| n == next) {
                            let mut cycle: Vec<String> =
                                stack[pos..].iter().map(|s| (*s).to_owned()).collect();
                            cycle.push(next.to_owned());
                            // Canonicalize cycle rotation for deduplication.
                            let body = &cycle[..cycle.len() - 1];
                            let min_idx = body
                                .iter()
                                .enumerate()
                                .min_by(|a, b| a.1.cmp(b.1))
                                .map(|(i, _)| i)
                                .unwrap_or(0);
                            let mut canonical = Vec::with_capacity(body.len());
                            canonical.extend_from_slice(&body[min_idx..]);
                            canonical.extend_from_slice(&body[..min_idx]);
                            if reported.insert(canonical) {
                                errors.push(ValidationError::CycleDetected { graph, cycle });
                            }
                        }
                    }
                    // Black (already finished) or missing target (already reported as MissingReference).
                    Some(Color::Black) | None => {}
                }
            }
        }

        stack.pop();
        color.insert(node, Color::Black);
    }

    for &node in adj.keys() {
        if color.get(node).copied() == Some(Color::White) {
            dfs(
                node,
                adj,
                &mut color,
                &mut stack,
                &mut reported,
                graph,
                errors,
            );
        }
    }
}
