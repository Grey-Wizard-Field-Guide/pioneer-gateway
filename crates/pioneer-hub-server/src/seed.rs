//! Seed helper initializing a sample project event log (`5` Epics, `13` `0.1.0` Stories,
//! `1` `0.1.1` Story, `23` Tasks, `5` Components, `6` Decisions, `7` Docs) for
//! development demos and automated tests.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use pioneer_hub_contract::{
    Component, ComponentId, DataSet, Decision, DecisionId, DecisionTarget, Doc, DocId, DocKind,
    DocLocation, DocTarget, Epic, EpicId, GroundRef, Project, ProjectId, Rank, Release,
    ReleaseGate, ReleaseId, Story, StoryId, StoryKind, StoryStage, Task, TaskId, TaskKind,
    TaskStage, VersionMeta, VersionStatus,
};
use sha2::{Digest, Sha256};

use crate::error::ServerError;
use crate::event_log::EventLog;
use crate::projection::{dataset_to_events, validate_dataset};

const SEED_TS: &str = "2026-02-01T10:00:00Z";
const SEED_BY: &str = "hub-seed";

/// Outcome of calling [`seed_pioneer_0_1_0`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeedReport {
    pub project_dir: PathBuf,
    pub already_seeded: bool,
    pub events_written: usize,
    pub last_seq: u64,
}

/// Build the validated synthetic sample `0.1.0` + `0.1.1` dataset in memory.
pub fn build_pioneer_0_1_0_dataset() -> DataSet {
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
        let markdown = component_arch_markdown(slug, name);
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
                sha256: sha256_hex(markdown.as_bytes()),
            },
            version: VersionMeta {
                status: VersionStatus::Active,
                supersedes: None,
                updated_at: SEED_TS.into(),
                updated_by: SEED_BY.into(),
                grounds: vec![],
            },
            archived_at: None,
            extra: BTreeMap::new(),
        });
    }

    // Add an external reference doc for the sample release checklist.
    docs.push(Doc {
        id: DocId::new("doc-ref"),
        project_id: p.clone(),
        target: DocTarget::Reference,
        kind: DocKind::Reference,
        title: "Sample Release Checklist".into(),
        location: DocLocation::Reference {
            href: "http://127.0.0.1:8440/sample-checklist.html".into(),
        },
        version: VersionMeta {
            status: VersionStatus::Active,
            supersedes: None,
            updated_at: SEED_TS.into(),
            updated_by: SEED_BY.into(),
            grounds: vec![GroundRef::File {
                path: "docs/release/sample-plan.toml".into(),
                line_range: None,
            }],
        },
        archived_at: None,
        extra: BTreeMap::new(),
    });

    // Add an active Plan doc on the plugins story.
    let plugins_plan_md = plugins_plan_markdown();
    docs.push(Doc {
        id: DocId::new("doc-plan"),
        project_id: p.clone(),
        target: DocTarget::Story(StoryId::new("story-plugins")),
        kind: DocKind::Plan,
        title: "Plugin Filter & Launcher Plan".into(),
        location: DocLocation::File {
            path: "docs/plans/plugins.md".into(),
            sha256: sha256_hex(plugins_plan_md.as_bytes()),
        },
        version: VersionMeta {
            status: VersionStatus::Active,
            supersedes: None,
            updated_at: SEED_TS.into(),
            updated_by: SEED_BY.into(),
            grounds: vec![GroundRef::File {
                path: "docs/release/sample-plan.toml".into(),
                line_range: None,
            }],
        },
        archived_at: None,
        extra: BTreeMap::new(),
    });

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
            summary: "Scalable plugin filter, launcher parity, and usage visibility".into(),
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
            "0.1.0",
            &["storage", "core", "cli"],
            "Offline-safe first install & queue retry",
            Rank::Must,
            StoryStage::Proposed,
            None,
            &[],
            Some("Waiting on review for ITEM-1 and ITEM-2"),
            1,
        ),
        mk_story(
            "story-module",
            "epic-storage",
            "0.1.0",
            &["storage"],
            "Standalone storage package layout",
            Rank::Must,
            StoryStage::Proposed,
            None,
            &[],
            None,
            2,
        ),
        mk_story(
            "story-bundle",
            "epic-storage",
            "0.1.0",
            &["storage", "cli"],
            "Storage notices, clean-install & upgrade checks",
            Rank::Must,
            StoryStage::Proposed,
            None,
            &["story-module", "story-retry"],
            None,
            3,
        ),
        mk_story(
            "story-plugins",
            "epic-plugins",
            "0.1.0",
            &["plugins", "core"],
            "Scalable plugin filter & launcher option",
            Rank::Must,
            StoryStage::Proposed,
            Some("sample-plugin-launcher"),
            &[],
            None,
            4,
        ),
        mk_story(
            "story-jobs",
            "epic-core",
            "0.1.0",
            &["core"],
            "Unified background & scheduled job management",
            Rank::Must,
            StoryStage::Proposed,
            None,
            &[],
            Some("Waiting on priority confirmation (ITEM-10)"),
            5,
        ),
        mk_story(
            "story-naming",
            "epic-launch",
            "0.1.0",
            &["docs", "core", "storage", "cli"],
            "Finalize sample product name & docs sweep",
            Rank::Must,
            StoryStage::Proposed,
            None,
            &[],
            Some("Waiting on final naming choice"),
            6,
        ),
        mk_story(
            "story-pin",
            "epic-launch",
            "0.1.0",
            &["core", "cli"],
            "Final release candidate pin",
            Rank::Must,
            StoryStage::Proposed,
            None,
            &["story-retry", "story-plugins", "story-jobs", "story-naming"],
            None,
            7,
        ),
        mk_story(
            "story-desktop",
            "epic-targets",
            "0.1.0",
            &["cli"],
            "Desktop target provisioning & verification",
            Rank::Must,
            StoryStage::Proposed,
            None,
            &["story-bundle", "story-pin"],
            Some("Waiting on test host selection (ITEM-13)"),
            8,
        ),
        mk_story(
            "story-laptop",
            "epic-targets",
            "0.1.0",
            &["cli", "core", "storage"],
            "Laptop target build & clean-install verification",
            Rank::Must,
            StoryStage::Proposed,
            None,
            &["story-module", "story-bundle", "story-pin"],
            None,
            9,
        ),
        mk_story(
            "story-accel",
            "epic-targets",
            "0.1.0",
            &["cli", "storage"],
            "Hardware acceleration matrix verification",
            Rank::Must,
            StoryStage::Proposed,
            None,
            &["story-bundle"],
            None,
            10,
        ),
        mk_story(
            "story-license",
            "epic-launch",
            "0.1.0",
            &["docs", "cli"],
            "License files & repository setup",
            Rank::Must,
            StoryStage::Proposed,
            None,
            &["story-naming"],
            Some("Waiting on distribution checklist sign-off (ITEM-19)"),
            11,
        ),
        mk_story(
            "story-install",
            "epic-launch",
            "0.1.0",
            &["cli"],
            "Clean-machine end-to-end install rehearsal",
            Rank::Must,
            StoryStage::Proposed,
            None,
            &["story-bundle", "story-pin"],
            Some("Held pending release pin (ITEM-21)"),
            12,
        ),
        mk_story(
            "story-publish",
            "epic-launch",
            "0.1.0",
            &["docs", "cli"],
            "Artifact hygiene scan & publish 0.1.0",
            Rank::Must,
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
        mk_story(
            "story-usage",
            "epic-plugins",
            "0.1.1",
            &["plugins", "core"],
            "Show per-plugin usage metrics in Settings",
            Rank::Should,
            StoryStage::Proposed,
            Some("plugin-usage-panel"),
            &[],
            None,
            14,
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
            description: "Sample local-first workspace project for testing and demos".into(),
            created_at: Some("2026-01-15T00:00:00Z".into()),
            updated_at: Some(SEED_TS.into()),
            archived_at: None,
            extra: BTreeMap::new(),
        }],
        releases: vec![
            Release {
                id: ReleaseId::new("0.1.0"),
                project_id: p.clone(),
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
            },
            Release {
                id: ReleaseId::new("0.1.1"),
                project_id: p,
                name: "0.1.1".into(),
                theme: "Follow-up polish release".into(),
                gates: vec![ReleaseGate {
                    name: "0.1.1".into(),
                    description: "Follow-on polish release verified on test".into(),
                    passed: false,
                    passed_at: None,
                }],
                sort_order: 2,
                target_date: None,
                archived_at: None,
                extra: BTreeMap::new(),
            },
        ],
        components,
        epics,
        stories,
        tasks,
        decisions,
        docs,
        assets: vec![],
    }
}

/// Initialize `<data_dir>/projects/pioneer/events-0001.jsonl` (and starter markdown
/// docs on disk) with the validated synthetic sample `0.1.0` + `0.1.1` dataset.
///
/// Idempotent: if events already exist in `<data_dir>/projects/pioneer/`, does not
/// overwrite or duplicate them.
pub fn seed_pioneer_0_1_0(data_dir: &Path) -> Result<SeedReport, ServerError> {
    let project_dir = data_dir.join("projects").join("pioneer");
    fs::create_dir_all(project_dir.join("docs/arch"))?;
    fs::create_dir_all(project_dir.join("docs/plans"))?;
    fs::create_dir_all(project_dir.join("assets"))?;

    let log = EventLog::open(&project_dir)?;
    let existing_seq = log.last_seq()?;
    if existing_seq > 0 {
        return Ok(SeedReport {
            project_dir,
            already_seeded: true,
            events_written: 0,
            last_seq: existing_seq,
        });
    }

    let ds = build_pioneer_0_1_0_dataset();
    validate_dataset(&ds)?;

    // Write starter markdown files for seeded DocLocation::File entries.
    for comp in &ds.components {
        let md = component_arch_markdown(&comp.slug, &comp.name);
        fs::write(project_dir.join(format!("docs/arch/{}.md", comp.slug)), md)?;
    }
    fs::write(
        project_dir.join("docs/plans/plugins.md"),
        plugins_plan_markdown(),
    )?;

    let events = dataset_to_events(&ds, 1, SEED_TS, SEED_BY)?;
    let count = events.len();
    let last_seq = log.append(&events)?;

    Ok(SeedReport {
        project_dir,
        already_seeded: false,
        events_written: count,
        last_seq,
    })
}

fn component_arch_markdown(slug: &str, name: &str) -> String {
    format!("# {name}\n\nLiving architecture boundary for component `{slug}`.\n")
}

fn plugins_plan_markdown() -> String {
    "# Plugin Filter & Launcher Plan\n\n\
     1. Build scalable plugin dropdown filter with check marks.\n\
     2. Add plugin launcher target behind development flag `sample-plugin-launcher`.\n"
        .into()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn mk_story(
    id: &str,
    epic: &str,
    release: &str,
    components: &[&str],
    title: &str,
    rank: Rank,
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
        release_id: ReleaseId::new(release),
        component_ids: components.iter().map(|c| ComponentId::new(*c)).collect(),
        title: title.into(),
        summary: String::new(),
        kind: StoryKind::Feature,
        rank,
        stage,
        done_when: format!("All tasks under {id} verified for {release}"),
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
            updated_at: SEED_TS.into(),
            updated_by: SEED_BY.into(),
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
