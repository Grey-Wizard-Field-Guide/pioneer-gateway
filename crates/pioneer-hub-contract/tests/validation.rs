//! Exhaustive tests for every invariant enforced by `DataSet::validate`.

use std::collections::BTreeMap;

use pioneer_hub_contract::*;

fn base_dataset() -> DataSet {
    let p = ProjectId::new("pioneer");
    let r = ReleaseId::new("0.1.0");
    let c = ComponentId::new("editor-gateway");
    let e = EpicId::new("epic-1");
    let s1 = StoryId::new("story-1");
    let s2 = StoryId::new("story-2");
    let arch_doc_id = DocId::new("doc-core");

    DataSet {
        projects: vec![Project {
            id: p.clone(),
            slug: "pioneer".into(),
            name: "Pioneer".into(),
            description: String::new(),
            created_at: None,
            updated_at: None,
            archived_at: None,
            extra: BTreeMap::new(),
        }],
        releases: vec![Release {
            id: r.clone(),
            project_id: p.clone(),
            name: "0.1.0".into(),
            theme: "Launch".into(),
            gates: vec![],
            sort_order: 1,
            target_date: None,
            archived_at: None,
            extra: BTreeMap::new(),
        }],
        components: vec![Component {
            id: c.clone(),
            project_id: p.clone(),
            slug: "editor-gateway".into(),
            name: "Editor & Gateway".into(),
            description: String::new(),
            arch_doc_id: Some(arch_doc_id.clone()),
            archived_at: None,
            extra: BTreeMap::new(),
        }],
        epics: vec![Epic {
            id: e.clone(),
            project_id: p.clone(),
            slug: "gateway".into(),
            title: "Gateway".into(),
            summary: String::new(),
            sort_order: 1,
            archived_at: None,
            extra: BTreeMap::new(),
        }],
        stories: vec![
            Story {
                id: s1.clone(),
                project_id: p.clone(),
                epic_id: e.clone(),
                release_id: r.clone(),
                component_ids: vec![c.clone()],
                title: "Story 1".into(),
                summary: String::new(),
                kind: StoryKind::Feature,
                rank: Rank::Must,
                stage: StoryStage::Building,
                done_when: "Tests pass".into(),
                flag_name: Some("feat-one".into()),
                depends_on: vec![],
                blocked_reason: None,
                sort_order: 1,
                archived_at: None,
                extra: BTreeMap::new(),
            },
            Story {
                id: s2.clone(),
                project_id: p.clone(),
                epic_id: e.clone(),
                release_id: r.clone(),
                component_ids: vec![c.clone()],
                title: "Story 2".into(),
                summary: String::new(),
                kind: StoryKind::Feature,
                rank: Rank::Should,
                stage: StoryStage::Proposed,
                done_when: "Verified".into(),
                flag_name: None,
                depends_on: vec![s1.clone()],
                blocked_reason: None,
                sort_order: 2,
                archived_at: None,
                extra: BTreeMap::new(),
            },
        ],
        tasks: vec![
            Task {
                id: TaskId::new("t1"),
                project_id: p.clone(),
                story_id: s1.clone(),
                title: "Task 1".into(),
                description: String::new(),
                kind: TaskKind::Work,
                stage: TaskStage::Done,
                owner: Some("core".into()),
                depends_on: vec![],
                blocked_reason: None,
                source_ref: Some("ITEM-1".into()),
                sort_order: 1,
                archived_at: None,
                extra: BTreeMap::new(),
            },
            Task {
                id: TaskId::new("t2"),
                project_id: p.clone(),
                story_id: s1.clone(),
                title: "Task 2".into(),
                description: String::new(),
                kind: TaskKind::Work,
                stage: TaskStage::Todo,
                owner: Some("core".into()),
                depends_on: vec![TaskId::new("t1")],
                blocked_reason: None,
                source_ref: None,
                sort_order: 2,
                archived_at: None,
                extra: BTreeMap::new(),
            },
        ],
        decisions: vec![Decision {
            id: DecisionId::new("dec-1"),
            project_id: p.clone(),
            target: DecisionTarget::Story(s1.clone()),
            title: "Ship behind flag?".into(),
            at_stake: "Daily driver stability".into(),
            options: vec![],
            recommendation: Some("yes".into()),
            chosen: None,
            version: VersionMeta {
                status: VersionStatus::Active,
                supersedes: None,
                updated_at: "2026-02-01T00:00:00Z".into(),
                updated_by: "core".into(),
                grounds: vec![],
            },
            source_ref: None,
            archived_at: None,
            extra: BTreeMap::new(),
        }],
        docs: vec![
            Doc {
                id: arch_doc_id,
                project_id: p.clone(),
                target: DocTarget::Component(c.clone()),
                kind: DocKind::Architecture,
                title: "Editor & Gateway Architecture".into(),
                location: DocLocation::File {
                    path: "docs/editor-gateway.md".into(),
                    sha256: "abc123".into(),
                },
                version: VersionMeta {
                    status: VersionStatus::Active,
                    supersedes: None,
                    updated_at: "2026-02-01T00:00:00Z".into(),
                    updated_by: "core".into(),
                    grounds: vec![],
                },
                archived_at: None,
                extra: BTreeMap::new(),
            },
            Doc {
                id: DocId::new("doc-v1"),
                project_id: p.clone(),
                target: DocTarget::Story(s1.clone()),
                kind: DocKind::Plan,
                title: "Story 1 Plan v1".into(),
                location: DocLocation::File {
                    path: "docs/plan-v1.md".into(),
                    sha256: "111".into(),
                },
                version: VersionMeta {
                    status: VersionStatus::Superseded,
                    supersedes: None,
                    updated_at: "2026-01-31T00:00:00Z".into(),
                    updated_by: "core".into(),
                    grounds: vec![],
                },
                archived_at: None,
                extra: BTreeMap::new(),
            },
            Doc {
                id: DocId::new("doc-v2"),
                project_id: p.clone(),
                target: DocTarget::Story(s1.clone()),
                kind: DocKind::Plan,
                title: "Story 1 Plan v2".into(),
                location: DocLocation::File {
                    path: "docs/plan-v2.md".into(),
                    sha256: "222".into(),
                },
                version: VersionMeta {
                    status: VersionStatus::Active,
                    supersedes: Some(DocId::new("doc-v1")),
                    updated_at: "2026-02-01T00:00:00Z".into(),
                    updated_by: "core".into(),
                    grounds: vec![],
                },
                archived_at: None,
                extra: BTreeMap::new(),
            },
        ],
        assets: vec![Asset {
            id: AssetId::new("asset-1"),
            project_id: p,
            target: AssetTarget::Story(s1),
            kind: AssetKind::Screenshot,
            title: "Before screenshot".into(),
            path: "assets/before.png".into(),
            sha256: "feedface".into(),
            mime_type: Some("image/png".into()),
            bytes: Some(1024),
            created_at: None,
            created_by: None,
            archived_at: None,
            extra: BTreeMap::new(),
        }],
    }
}

#[test]
fn valid_base_dataset_passes() {
    let ds = base_dataset();
    let errors = ds.validate();
    assert!(errors.is_empty(), "expected 0 errors, got: {errors:?}");
}

#[test]
fn detects_empty_and_duplicate_ids() {
    let mut ds = base_dataset();
    ds.projects.push(ds.projects[0].clone());
    ds.epics[0].id = EpicId::new("   ");
    let errors = ds.validate();
    assert!(errors.iter().any(|e| matches!(
        e,
        ValidationError::DuplicateId {
            kind: EntityKind::Project,
            id
        } if id == "pioneer"
    )));
    assert!(errors.iter().any(|e| matches!(
        e,
        ValidationError::EmptyId {
            kind: EntityKind::Epic
        }
    )));
}

#[test]
fn detects_missing_foreign_keys() {
    let mut ds = base_dataset();
    ds.stories[0].epic_id = EpicId::new("nonexistent-epic");
    ds.stories[0].release_id = ReleaseId::new("nonexistent-release");
    ds.stories[0].component_ids = vec![ComponentId::new("nonexistent-comp")];
    ds.tasks[0].story_id = StoryId::new("nonexistent-story");
    ds.decisions[0].target = DecisionTarget::Release(ReleaseId::new("ghost-release"));
    ds.docs[0].target = DocTarget::Epic(EpicId::new("ghost-epic"));
    ds.assets[0].target = AssetTarget::Doc(DocId::new("ghost-doc"));

    let errors = ds.validate();
    let missing_fields: Vec<&str> = errors
        .iter()
        .filter_map(|e| match e {
            ValidationError::MissingReference { field, .. } => Some(field.as_str()),
            _ => None,
        })
        .collect();
    assert!(missing_fields.contains(&"epic_id"));
    assert!(missing_fields.contains(&"release_id"));
    assert!(missing_fields.contains(&"component_ids"));
    assert!(missing_fields.contains(&"story_id"));
    assert!(missing_fields.contains(&"target"));
}

#[test]
fn detects_cross_project_references() {
    let mut ds = base_dataset();
    let other_p = ProjectId::new("studio");
    ds.projects.push(Project {
        id: other_p.clone(),
        slug: "studio".into(),
        name: "Studio".into(),
        description: String::new(),
        created_at: None,
        updated_at: None,
        archived_at: None,
        extra: BTreeMap::new(),
    });
    ds.releases.push(Release {
        id: ReleaseId::new("studio-1.0"),
        project_id: other_p.clone(),
        name: "1.0".into(),
        theme: String::new(),
        gates: vec![],
        sort_order: 1,
        target_date: None,
        archived_at: None,
        extra: BTreeMap::new(),
    });
    ds.stories[1].release_id = ReleaseId::new("studio-1.0");
    ds.decisions[0].target = DecisionTarget::Project(other_p.clone());
    ds.assets[0].project_id = other_p;

    let errors = ds.validate();
    let cross_count = errors
        .iter()
        .filter(|e| matches!(e, ValidationError::CrossProjectReference { .. }))
        .count();
    assert_eq!(cross_count, 3, "expected 3 cross-project errors: {errors:?}");
}

#[test]
fn validates_component_arch_doc_rules() {
    let mut ds = base_dataset();
    // Point arch_doc_id to a Plan doc attached to a Story instead of Architecture on Component.
    ds.components[0].arch_doc_id = Some(DocId::new("doc-v2"));
    let errors = ds.validate();
    let arch_errors: Vec<_> = errors
        .iter()
        .filter(|e| matches!(e, ValidationError::InvalidComponentArchDoc { .. }))
        .collect();
    assert_eq!(arch_errors.len(), 2, "expected kind + target mismatch: {errors:?}");
}

#[test]
fn story_requires_at_least_one_component_and_no_duplicates() {
    let mut ds = base_dataset();
    ds.stories[0].component_ids.clear();
    ds.stories[1].component_ids = vec![
        ComponentId::new("editor-gateway"),
        ComponentId::new("editor-gateway"),
    ];
    ds.stories[0].flag_name = Some("   ".into());

    let errors = ds.validate();
    assert!(errors.iter().any(|e| matches!(
        e,
        ValidationError::StoryMissingComponent { story_id } if story_id.as_str() == "story-1"
    )));
    assert!(errors.iter().any(|e| matches!(
        e,
        ValidationError::DuplicateStoryComponent { story_id, .. } if story_id.as_str() == "story-2"
    )));
    assert!(errors.iter().any(|e| matches!(
        e,
        ValidationError::EmptyFlagName { story_id } if story_id.as_str() == "story-1"
    )));
}

#[test]
fn at_most_one_active_chores_story_per_epic_and_release() {
    let mut ds = base_dataset();
    ds.releases.push(Release {
        id: ReleaseId::new("0.1.1"),
        project_id: ProjectId::new("pioneer"),
        name: "0.1.1".into(),
        theme: "Follow-ups".into(),
        gates: vec![],
        sort_order: 2,
        target_date: None,
        archived_at: None,
        extra: BTreeMap::new(),
    });

    let mk_chores = |id: &str, rel: &str, archived: Option<&str>| Story {
        id: StoryId::new(id),
        project_id: ProjectId::new("pioneer"),
        epic_id: EpicId::new("epic-1"),
        release_id: ReleaseId::new(rel),
        component_ids: vec![ComponentId::new("editor-gateway")],
        title: "Chores & Stability".into(),
        summary: String::new(),
        kind: StoryKind::Chores,
        rank: Rank::Should,
        stage: StoryStage::Building,
        done_when: String::new(),
        flag_name: None,
        depends_on: vec![],
        blocked_reason: None,
        sort_order: 99,
        archived_at: archived.map(str::to_owned),
        extra: BTreeMap::new(),
    };

    // Passing: 1 active in 0.1.0, 1 archived in 0.1.0, 1 active in 0.1.1.
    ds.stories.push(mk_chores("chores-1", "0.1.0", None));
    ds.stories
        .push(mk_chores("chores-old", "0.1.0", Some("2026-01-20T00:00:00Z")));
    ds.stories.push(mk_chores("chores-next", "0.1.1", None));
    assert!(ds.validate().is_empty());

    // Failing: second active Chores story for same (epic-1, 0.1.0).
    ds.stories.push(mk_chores("chores-2", "0.1.0", None));
    let errors = ds.validate();
    assert!(errors.iter().any(|e| matches!(
        e,
        ValidationError::DuplicateChoresStory {
            epic_id,
            release_id,
            story_ids
        } if epic_id.as_str() == "epic-1"
            && release_id.as_str() == "0.1.0"
            && story_ids.len() == 2
    )));
}

#[test]
fn task_depends_on_must_stay_within_same_story() {
    let mut ds = base_dataset();
    ds.tasks.push(Task {
        id: TaskId::new("t-other-story"),
        project_id: ProjectId::new("pioneer"),
        story_id: StoryId::new("story-2"),
        title: "Task in Story 2".into(),
        description: String::new(),
        kind: TaskKind::Work,
        stage: TaskStage::Todo,
        owner: Some("core".into()),
        depends_on: vec![TaskId::new("t1")], // t1 belongs to story-1!
        blocked_reason: None,
        source_ref: None,
        sort_order: 1,
        archived_at: None,
        extra: BTreeMap::new(),
    });

    let errors = ds.validate();
    assert!(errors.iter().any(|e| matches!(
        e,
        ValidationError::TaskCrossStoryDependency {
            task_id,
            story_id,
            depends_on_task_id,
            depends_on_story_id
        } if task_id.as_str() == "t-other-story"
            && story_id.as_str() == "story-2"
            && depends_on_task_id.as_str() == "t1"
            && depends_on_story_id.as_str() == "story-1"
    )));
}

#[test]
fn detects_cycles_in_story_task_doc_and_decision_graphs() {
    // Story cycle (story-1 -> story-2 -> story-1)
    let mut ds = base_dataset();
    ds.stories[0].depends_on.push(StoryId::new("story-2"));
    let errors = ds.validate();
    assert!(errors.iter().any(|e| matches!(
        e,
        ValidationError::CycleDetected {
            graph: CycleKind::StoryDependsOn,
            ..
        }
    )));

    // Task self-cycle (t1 -> t1)
    let mut ds = base_dataset();
    ds.tasks[0].depends_on.push(TaskId::new("t1"));
    let errors = ds.validate();
    assert!(errors.iter().any(|e| matches!(
        e,
        ValidationError::CycleDetected {
            graph: CycleKind::TaskDependsOn,
            ..
        }
    )));

    // Doc supersedes cycle (doc-v1 <-> doc-v2)
    let mut ds = base_dataset();
    ds.docs[1].version.supersedes = Some(DocId::new("doc-v2"));
    let errors = ds.validate();
    assert!(errors.iter().any(|e| matches!(
        e,
        ValidationError::CycleDetected {
            graph: CycleKind::DocSupersedes,
            ..
        }
    )));

    // Decision supersedes cycle (dec-1 -> dec-2 -> dec-1)
    let mut ds = base_dataset();
    ds.decisions.push(Decision {
        id: DecisionId::new("dec-2"),
        project_id: ProjectId::new("pioneer"),
        target: DecisionTarget::Story(StoryId::new("story-1")),
        title: "Follow-up decision".into(),
        at_stake: String::new(),
        options: vec![],
        recommendation: None,
        chosen: None,
        version: VersionMeta {
            status: VersionStatus::Active,
            supersedes: Some(DecisionId::new("dec-1")),
            updated_at: "2026-02-01T01:00:00Z".into(),
            updated_by: "core".into(),
            grounds: vec![],
        },
        source_ref: None,
        archived_at: None,
        extra: BTreeMap::new(),
    });
    ds.decisions[0].version.supersedes = Some(DecisionId::new("dec-2"));
    let errors = ds.validate();
    assert!(errors.iter().any(|e| matches!(
        e,
        ValidationError::CycleDetected {
            graph: CycleKind::DecisionSupersedes,
            ..
        }
    )));
}

#[test]
fn at_most_one_active_plan_or_spec_per_story() {
    let mut ds = base_dataset();
    // Adding a Draft Spec and an Active Reference doc to story-1 is allowed.
    ds.docs.push(Doc {
        id: DocId::new("doc-draft"),
        project_id: ProjectId::new("pioneer"),
        target: DocTarget::Story(StoryId::new("story-1")),
        kind: DocKind::Spec,
        title: "Draft Spec".into(),
        location: DocLocation::File {
            path: "docs/spec-draft.md".into(),
            sha256: "333".into(),
        },
        version: VersionMeta {
            status: VersionStatus::Draft,
            supersedes: None,
            updated_at: "2026-02-01T00:00:00Z".into(),
            updated_by: "core".into(),
            grounds: vec![],
        },
        archived_at: None,
        extra: BTreeMap::new(),
    });
    ds.docs.push(Doc {
        id: DocId::new("doc-ref"),
        project_id: ProjectId::new("pioneer"),
        target: DocTarget::Story(StoryId::new("story-1")),
        kind: DocKind::Reference,
        title: "Related legacy doc".into(),
        location: DocLocation::Reference {
            href: "http://127.0.0.1:8440/legacy.html".into(),
        },
        version: VersionMeta {
            status: VersionStatus::Active,
            supersedes: None,
            updated_at: "2026-02-01T00:00:00Z".into(),
            updated_by: "core".into(),
            grounds: vec![],
        },
        archived_at: None,
        extra: BTreeMap::new(),
    });
    assert!(ds.validate().is_empty());

    // Activating the Spec while doc-v2 is Active violates the invariant.
    ds.docs
        .iter_mut()
        .find(|d| d.id.as_str() == "doc-draft")
        .unwrap()
        .version
        .status = VersionStatus::Active;

    let errors = ds.validate();
    assert!(errors.iter().any(|e| matches!(
        e,
        ValidationError::MultipleActiveStoryPlans { story_id, doc_ids }
            if story_id.as_str() == "story-1" && doc_ids.len() == 2
    )));
}
