//! Synthetic `0.1.0` sample dataset test mapping 23 items across
//! `Epics -> Stories -> Tasks`, plus Components and open Decisions.

use std::collections::{BTreeMap, BTreeSet};

use pioneer_hub_contract::*;

#[allow(clippy::too_many_arguments)]
fn mk_story(
    id: &str,
    epic: &str,
    components: &[&str],
    title: &str,
    stage: StoryStage,
    flag_name: Option<&str>,
    depends_on: &[&str],
    blocked_reason: Option<&str>,
    sort_order: i32,
) -> Story {
    Story {
        id: StoryId::new(id),
        project_id: ProjectId::new("pioneer"),
        epic_id: EpicId::new(epic),
        release_id: ReleaseId::new("0.1.0"),
        component_ids: components.iter().map(|c| ComponentId::new(*c)).collect(),
        title: title.into(),
        summary: String::new(),
        kind: StoryKind::Feature,
        rank: Rank::Must,
        stage,
        done_when: format!("All Must tasks under {id} verified for 0.1.0"),
        flag_name: flag_name.map(str::to_owned),
        depends_on: depends_on.iter().map(|d| StoryId::new(*d)).collect(),
        blocked_reason: blocked_reason.map(str::to_owned),
        sort_order,
        archived_at: None,
        extra: BTreeMap::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn mk_task(
    id: &str,
    story: &str,
    source_ref: &str,
    title: &str,
    owner: &str,
    stage: TaskStage,
    depends_on: &[&str],
    blocked_reason: Option<&str>,
    sort_order: i32,
) -> Task {
    Task {
        id: TaskId::new(id),
        project_id: ProjectId::new("pioneer"),
        story_id: StoryId::new(story),
        title: title.into(),
        description: String::new(),
        kind: TaskKind::Work,
        stage,
        owner: Some(owner.into()),
        depends_on: depends_on.iter().map(|d| TaskId::new(*d)).collect(),
        blocked_reason: blocked_reason.map(str::to_owned),
        source_ref: Some(source_ref.into()),
        sort_order,
        archived_at: None,
        extra: BTreeMap::new(),
    }
}

fn mk_decision(
    id: &str,
    story: &str,
    source_ref: &str,
    title: &str,
    at_stake: &str,
    recommendation: &str,
) -> Decision {
    Decision {
        id: DecisionId::new(id),
        project_id: ProjectId::new("pioneer"),
        target: DecisionTarget::Story(StoryId::new(story)),
        title: title.into(),
        at_stake: at_stake.into(),
        options: vec![],
        recommendation: Some(recommendation.into()),
        chosen: None,
        version: VersionMeta {
            status: VersionStatus::Active,
            supersedes: None,
            updated_at: "2026-02-01T10:00:00Z".into(),
            updated_by: "hub-import".into(),
            grounds: vec![GroundRef::File {
                path: "docs/release/sample-plan.toml".into(),
                line_range: None,
            }],
        },
        source_ref: Some(source_ref.into()),
        archived_at: None,
        extra: BTreeMap::new(),
    }
}

fn build_0_1_0_dataset() -> DataSet {
    let p = ProjectId::new("pioneer");
    let component_specs = [
        ("core", "Core Engine"),
        ("storage", "Storage Layer"),
        ("cli", "CLI & Packaging"),
        ("plugins", "Plugin System"),
        ("docs", "Docs & Distribution"),
    ];

    let mut components = Vec::new();
    let mut docs = Vec::new();
    for (slug, name) in component_specs {
        let cid = ComponentId::new(slug);
        let doc_id = DocId::new(format!("doc-{slug}"));
        components.push(Component {
            id: cid.clone(),
            project_id: p.clone(),
            slug: slug.into(),
            name: name.into(),
            description: format!("Living architecture boundary for {name}"),
            arch_doc_id: Some(doc_id.clone()),
            archived_at: None,
            extra: BTreeMap::new(),
        });
        docs.push(Doc {
            id: doc_id,
            project_id: p.clone(),
            target: DocTarget::Component(cid),
            kind: DocKind::Architecture,
            title: format!("{name} Architecture"),
            location: DocLocation::File {
                path: format!("docs/arch/{slug}.md"),
                sha256: format!("sha256-{slug}"),
            },
            version: VersionMeta {
                status: VersionStatus::Active,
                supersedes: None,
                updated_at: "2026-02-01T10:00:00Z".into(),
                updated_by: "hub-import".into(),
                grounds: vec![],
            },
            archived_at: None,
            extra: BTreeMap::new(),
        });
    }

    let epics = vec![
        Epic {
            id: EpicId::new("epic-storage"),
            project_id: p.clone(),
            slug: "storage".into(),
            title: "Storage & Reliability".into(),
            summary: "Retry queues, modular packaging, and fresh-install checks".into(),
            sort_order: 1,
            archived_at: None,
            extra: BTreeMap::new(),
        },
        Epic {
            id: EpicId::new("epic-targets"),
            project_id: p.clone(),
            slug: "targets".into(),
            title: "Target Environments".into(),
            summary: "Desktop, laptop, and hardware acceleration verification".into(),
            sort_order: 2,
            archived_at: None,
            extra: BTreeMap::new(),
        },
        Epic {
            id: EpicId::new("epic-plugins"),
            project_id: p.clone(),
            slug: "plugins".into(),
            title: "Plugin Workflow & UX".into(),
            summary: "Scalable plugin filter and launcher parity".into(),
            sort_order: 3,
            archived_at: None,
            extra: BTreeMap::new(),
        },
        Epic {
            id: EpicId::new("epic-core"),
            project_id: p.clone(),
            slug: "core".into(),
            title: "Core Operations & Jobs".into(),
            summary: "Unified scheduled and background job visibility".into(),
            sort_order: 4,
            archived_at: None,
            extra: BTreeMap::new(),
        },
        Epic {
            id: EpicId::new("epic-launch"),
            project_id: p.clone(),
            slug: "launch".into(),
            title: "Documentation & Launch".into(),
            summary: "Naming, release pins, licensing, clean install, and publication".into(),
            sort_order: 5,
            archived_at: None,
            extra: BTreeMap::new(),
        },
    ];

    let stories = vec![
        mk_story(
            "story-retry",
            "epic-storage",
            &["storage", "core", "cli"],
            "Offline-safe first install & queue retry",
            StoryStage::Proposed,
            None,
            &[],
            Some("Waiting on review for ITEM-1 and ITEM-2"),
            1,
        ),
        mk_story(
            "story-module",
            "epic-storage",
            &["storage"],
            "Standalone storage package layout",
            StoryStage::Proposed,
            None,
            &[],
            None,
            2,
        ),
        mk_story(
            "story-bundle",
            "epic-storage",
            &["storage", "cli"],
            "Storage notices, clean-install & upgrade checks",
            StoryStage::Proposed,
            None,
            &["story-module", "story-retry"],
            None,
            3,
        ),
        mk_story(
            "story-plugins",
            "epic-plugins",
            &["plugins", "core"],
            "Scalable plugin filter & launcher option",
            StoryStage::Proposed,
            Some("sample-plugin-launcher"),
            &[],
            None,
            4,
        ),
        mk_story(
            "story-jobs",
            "epic-core",
            &["core"],
            "Unified background & scheduled job management",
            StoryStage::Proposed,
            None,
            &[],
            Some("Waiting on priority confirmation (ITEM-10)"),
            5,
        ),
        mk_story(
            "story-naming",
            "epic-launch",
            &["docs", "core", "storage", "cli"],
            "Finalize sample product name & docs sweep",
            StoryStage::Proposed,
            None,
            &[],
            Some("Waiting on final naming choice"),
            6,
        ),
        mk_story(
            "story-pin",
            "epic-launch",
            &["core", "cli"],
            "Final release candidate pin",
            StoryStage::Proposed,
            None,
            &["story-retry", "story-plugins", "story-jobs", "story-naming"],
            None,
            7,
        ),
        mk_story(
            "story-desktop",
            "epic-targets",
            &["cli"],
            "Desktop target provisioning & verification",
            StoryStage::Proposed,
            None,
            &["story-bundle", "story-pin"],
            Some("Waiting on test host selection (ITEM-13)"),
            8,
        ),
        mk_story(
            "story-laptop",
            "epic-targets",
            &["cli", "core", "storage"],
            "Laptop target build & clean-install verification",
            StoryStage::Proposed,
            None,
            &["story-module", "story-bundle", "story-pin"],
            None,
            9,
        ),
        mk_story(
            "story-accel",
            "epic-targets",
            &["cli", "storage"],
            "Hardware acceleration matrix verification",
            StoryStage::Proposed,
            None,
            &["story-bundle"],
            None,
            10,
        ),
        mk_story(
            "story-license",
            "epic-launch",
            &["docs", "cli"],
            "License files & repository setup",
            StoryStage::Proposed,
            None,
            &["story-naming"],
            Some("Waiting on distribution checklist sign-off (ITEM-19)"),
            11,
        ),
        mk_story(
            "story-install",
            "epic-launch",
            &["cli"],
            "Clean-machine end-to-end install rehearsal",
            StoryStage::Proposed,
            None,
            &["story-bundle", "story-pin"],
            Some("Held pending release pin (ITEM-21)"),
            12,
        ),
        mk_story(
            "story-publish",
            "epic-launch",
            &["docs", "cli"],
            "Artifact hygiene scan & publish 0.1.0",
            StoryStage::Proposed,
            None,
            &[
                "story-install",
                "story-license",
                "story-desktop",
                "story-laptop",
                "story-accel",
                "story-bundle",
            ],
            None,
            13,
        ),
    ];

    let tasks = vec![
        mk_task(
            "task-1",
            "story-retry",
            "ITEM-1",
            "Move indexing to final queue stage and retry",
            "storage",
            TaskStage::Todo,
            &[],
            Some("Waiting on decision"),
            1,
        ),
        mk_task(
            "task-2",
            "story-retry",
            "ITEM-2",
            "Explain optional external services clearly on first run",
            "cli",
            TaskStage::Todo,
            &[],
            None,
            2,
        ),
        mk_task(
            "task-3",
            "story-module",
            "ITEM-3",
            "Extract storage library into clean standalone module",
            "storage",
            TaskStage::Todo,
            &[],
            None,
            1,
        ),
        mk_task(
            "task-4",
            "story-bundle",
            "ITEM-4",
            "Verify storage manifest and notice files",
            "storage",
            TaskStage::Todo,
            &[],
            None,
            1,
        ),
        mk_task(
            "task-5",
            "story-bundle",
            "ITEM-5",
            "Generate third-party license notices",
            "storage",
            TaskStage::Todo,
            &[],
            None,
            2,
        ),
        mk_task(
            "task-6",
            "story-bundle",
            "ITEM-6",
            "Verify clean install and restart on empty directory",
            "cli",
            TaskStage::Todo,
            &[],
            None,
            3,
        ),
        mk_task(
            "task-7",
            "story-bundle",
            "ITEM-7",
            "Verify upgrade from previous release preserves data",
            "cli",
            TaskStage::Todo,
            &[],
            None,
            4,
        ),
        mk_task(
            "task-8",
            "story-plugins",
            "ITEM-8",
            "Build scalable plugin filter dropdown",
            "core",
            TaskStage::Todo,
            &[],
            None,
            1,
        ),
        mk_task(
            "task-9",
            "story-plugins",
            "ITEM-9",
            "Add plugin launcher option behind feature flag",
            "core",
            TaskStage::Todo,
            &["task-8"],
            Some("Held pending plugin filter"),
            2,
        ),
        mk_task(
            "task-10",
            "story-jobs",
            "ITEM-10",
            "Surface scheduled and background jobs with controls",
            "core",
            TaskStage::Todo,
            &[],
            Some("Waiting on decision"),
            1,
        ),
        mk_task(
            "task-11",
            "story-naming",
            "ITEM-11",
            "Apply final product name consistently across docs",
            "core",
            TaskStage::Todo,
            &[],
            None,
            1,
        ),
        mk_task(
            "task-12",
            "story-pin",
            "ITEM-12",
            "Tag and pin final release candidate",
            "cli",
            TaskStage::Todo,
            &[],
            None,
            1,
        ),
        mk_task(
            "task-13",
            "story-desktop",
            "ITEM-13",
            "Provision clean desktop test host",
            "cli",
            TaskStage::Todo,
            &[],
            None,
            1,
        ),
        mk_task(
            "task-14",
            "story-desktop",
            "ITEM-14",
            "Run desktop installer and smoke suite",
            "cli",
            TaskStage::Todo,
            &["task-13"],
            None,
            2,
        ),
        mk_task(
            "task-15",
            "story-laptop",
            "ITEM-15",
            "Build laptop core binary",
            "core",
            TaskStage::Todo,
            &[],
            None,
            1,
        ),
        mk_task(
            "task-16",
            "story-laptop",
            "ITEM-16",
            "Build laptop storage binary",
            "storage",
            TaskStage::Todo,
            &[],
            None,
            2,
        ),
        mk_task(
            "task-17",
            "story-laptop",
            "ITEM-17",
            "Verify laptop install and restart",
            "cli",
            TaskStage::Todo,
            &["task-15", "task-16"],
            None,
            3,
        ),
        mk_task(
            "task-18",
            "story-accel",
            "ITEM-18",
            "Verify hardware acceleration fallback paths",
            "cli",
            TaskStage::Todo,
            &[],
            None,
            1,
        ),
        mk_task(
            "task-19",
            "story-license",
            "ITEM-19",
            "Confirm license headers and distribution scope",
            "docs",
            TaskStage::Todo,
            &[],
            Some("Waiting on decision"),
            1,
        ),
        mk_task(
            "task-20",
            "story-license",
            "ITEM-20",
            "Prepare public release repository metadata",
            "cli",
            TaskStage::Todo,
            &["task-19"],
            None,
            2,
        ),
        mk_task(
            "task-21",
            "story-install",
            "ITEM-21",
            "Complete full clean-machine install walkthrough",
            "cli",
            TaskStage::Todo,
            &[],
            None,
            1,
        ),
        mk_task(
            "task-22",
            "story-publish",
            "ITEM-22",
            "Run artifact hygiene scan on release bundle",
            "cli",
            TaskStage::Todo,
            &[],
            None,
            1,
        ),
        mk_task(
            "task-23",
            "story-publish",
            "ITEM-23",
            "Publish signed 0.1.0 release artifacts",
            "cli",
            TaskStage::Todo,
            &["task-22"],
            None,
            2,
        ),
    ];

    let decisions = vec![
        mk_decision(
            "dec-1",
            "story-retry",
            "ITEM-2",
            "Optional services on first run: default behavior",
            "Fresh install starts offline; users need clear guidance",
            "Connect nothing by default and link directly to Settings",
        ),
        mk_decision(
            "dec-2",
            "story-retry",
            "ITEM-1",
            "Queue behavior when indexing worker is offline",
            "Offline workers could strand pending entries without retry",
            "Make indexing the final stage and retry automatically",
        ),
        mk_decision(
            "dec-3",
            "story-jobs",
            "ITEM-10",
            "Keep job management panel in 0.1.0",
            "Background jobs need a single place to inspect and stop",
            "Keep as Must for 0.1.0",
        ),
        mk_decision(
            "dec-4",
            "story-naming",
            "ITEM-11",
            "Confirm final display name before release",
            "Affects repository URL and installer documentation",
            "Finalize name before running the docs sweep",
        ),
        mk_decision(
            "dec-5",
            "story-desktop",
            "ITEM-13",
            "Choose test host for desktop verification",
            "Desktop verification (ITEM-14) requires a clean host",
            "Select host environment and provision test runner",
        ),
        mk_decision(
            "dec-6",
            "story-license",
            "ITEM-19",
            "Confirm license notice and artifact checklist",
            "All published binaries must carry accurate notices",
            "Verify Apache-2.0 notices and checksums before release",
        ),
    ];

    DataSet {
        projects: vec![Project {
            id: p.clone(),
            slug: "pioneer".into(),
            name: "Demo Project".into(),
            description: "Sample local-first workspace project".into(),
            created_at: Some("2026-01-15T00:00:00Z".into()),
            updated_at: Some("2026-02-01T10:00:00Z".into()),
            archived_at: None,
            extra: BTreeMap::new(),
        }],
        releases: vec![Release {
            id: ReleaseId::new("0.1.0"),
            project_id: p,
            name: "0.1.0".into(),
            theme: "Initial sample release".into(),
            gates: vec![
                ReleaseGate {
                    name: "alpha.1".into(),
                    description: "Clean-install verification".into(),
                    passed: true,
                    passed_at: Some("2026-02-01T09:00:00Z".into()),
                },
                ReleaseGate {
                    name: "beta.1".into(),
                    description: "End-to-end platform sign-off".into(),
                    passed: false,
                    passed_at: None,
                },
                ReleaseGate {
                    name: "0.1.0".into(),
                    description: "Hygiene scan passed and published".into(),
                    passed: false,
                    passed_at: None,
                },
            ],
            sort_order: 1,
            target_date: None,
            archived_at: None,
            extra: BTreeMap::new(),
        }],
        components,
        epics,
        stories,
        tasks,
        decisions,
        docs,
        assets: vec![],
    }
}

#[test]
fn burndown_0_1_0_open_musts_validate_and_rollup_cleanly() {
    let ds = build_0_1_0_dataset();

    // 1. Structural validation must pass with zero errors.
    let errors = ds.validate();
    assert!(errors.is_empty(), "expected 0 validation errors, got: {errors:#?}");

    // 2. All 23 sample items are accounted for.
    let expected_musts: BTreeSet<String> = (1..=23).map(|i| format!("ITEM-{i}")).collect();
    let actual_musts: BTreeSet<String> = ds
        .tasks
        .iter()
        .filter_map(|t| t.source_ref.clone())
        .collect();
    assert_eq!(actual_musts, expected_musts);
    assert_eq!(ds.tasks.len(), 23);

    // 3. Release rollup aggregates all 13 Stories, 23 Tasks, and 6 open Decisions.
    let rel_view = ds
        .release_view(&ReleaseId::new("0.1.0"))
        .expect("0.1.0 release view");
    assert_eq!(rel_view.rollup.stories_total, 13);
    assert_eq!(rel_view.rollup.stories_done, 0);
    assert_eq!(rel_view.rollup.tasks_total, 23);
    assert_eq!(rel_view.rollup.tasks_done, 0);
    assert_eq!(rel_view.rollup.open_decisions, 6);
    assert_eq!(rel_view.rollup.stories_by_rank.get(&Rank::Must), Some(&13));

    // 4. Sum of Epic rollups equals the Release rollup exactly (every Story belongs to 1 Epic).
    let mut epic_stories = 0;
    let mut epic_tasks = 0;
    let mut epic_decisions = 0;
    for epic in &ds.epics {
        let ev = ds.epic_view(&epic.id).expect("epic view");
        assert!(ev.rollup.stories_total >= 1);
        assert!(ev.rollup.tasks_total >= 1);
        epic_stories += ev.rollup.stories_total;
        epic_tasks += ev.rollup.tasks_total;
        epic_decisions += ev.rollup.open_decisions;
    }
    assert_eq!(epic_stories, rel_view.rollup.stories_total);
    assert_eq!(epic_tasks, rel_view.rollup.tasks_total);
    assert_eq!(epic_decisions, rel_view.rollup.open_decisions);

    // 5. Component views resolve living architecture docs and Story subsets.
    for comp in &ds.components {
        let cv = ds.component_view(&comp.id).expect("component view");
        assert!(cv.arch_doc.is_some());
        assert!(cv.rollup.stories_total >= 1);
    }

    // 6. Story detail view preserves Task order and attaches live flag state.
    let plugin_story = ds
        .story_view(
            &StoryId::new("story-plugins"),
            Some(FlagState {
                name: "sample-plugin-launcher".into(),
                on_test: Some(false),
                on_prod: Some(false),
                source: Some("deploy/instances/test.env".into()),
            }),
        )
        .expect("plugin story view");
    assert_eq!(plugin_story.tasks.len(), 2);
    assert_eq!(plugin_story.tasks[0].source_ref.as_deref(), Some("ITEM-8"));
    assert_eq!(plugin_story.tasks[1].source_ref.as_deref(), Some("ITEM-9"));
    assert_eq!(
        plugin_story.flag.as_ref().map(|f| f.name.as_str()),
        Some("sample-plugin-launcher")
    );

    // 7. Full dataset round-trips losslessly through JSON.
    let json = serde_json::to_string(&ds).expect("serialize 0.1.0 dataset");
    let decoded: DataSet = serde_json::from_str(&json).expect("deserialize 0.1.0 dataset");
    assert_eq!(decoded, ds);
    assert!(decoded.validate().is_empty());
}
