//! JSON round-trip and forward-compatibility tests for entities, events, views, and queries.

use std::collections::BTreeMap;

use pioneer_hub_contract::*;
use serde_json::json;

fn assert_json_roundtrip<T>(value: &T) -> String
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let raw = serde_json::to_string_pretty(value).expect("serialize");
    let decoded: T = serde_json::from_str(&raw).expect("deserialize");
    assert_eq!(&decoded, value);
    raw
}

#[test]
fn roundtrip_all_nine_canonical_entities() {
    let mut extra = BTreeMap::new();
    extra.insert("future_field".into(), json!({"nested": [1, 2, 3]}));

    let project = Project {
        id: ProjectId::new("pioneer"),
        slug: "pioneer".into(),
        name: "Demo Workspace".into(),
        description: "Sample local-first workspace project".into(),
        created_at: Some("2026-01-15T00:00:00Z".into()),
        updated_at: Some("2026-02-01T12:00:00Z".into()),
        archived_at: None,
        extra: extra.clone(),
    };
    assert_json_roundtrip(&project);

    let release = Release {
        id: ReleaseId::new("0.1.0"),
        project_id: project.id.clone(),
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
                description: "End-to-end smoke check".into(),
                passed: false,
                passed_at: None,
            },
        ],
        sort_order: 1,
        target_date: Some("2026-02-20".into()),
        archived_at: None,
        extra: BTreeMap::new(),
    };
    assert_json_roundtrip(&release);

    let component = Component {
        id: ComponentId::new("storage"),
        project_id: project.id.clone(),
        slug: "storage".into(),
        name: "Storage Layer".into(),
        description: "Event store, indexing, and client".into(),
        arch_doc_id: Some(DocId::new("doc-storage")),
        archived_at: None,
        extra: BTreeMap::new(),
    };
    assert_json_roundtrip(&component);

    let epic = Epic {
        id: EpicId::new("epic-storage"),
        project_id: project.id.clone(),
        slug: "storage".into(),
        title: "Storage & Reliability".into(),
        summary: "Durable storage, retry queues, and recovery".into(),
        sort_order: 1,
        archived_at: None,
        extra: BTreeMap::new(),
    };
    assert_json_roundtrip(&epic);

    let story = Story {
        id: StoryId::new("story-retry"),
        project_id: project.id.clone(),
        epic_id: epic.id.clone(),
        release_id: release.id.clone(),
        component_ids: vec![component.id.clone()],
        title: "Retry indexing when worker is unreachable".into(),
        summary: "Indexing becomes the last retriable queue stage".into(),
        kind: StoryKind::Feature,
        rank: Rank::Must,
        stage: StoryStage::OnTest,
        done_when: "Unreachable worker leaves items queued and retries on recovery".into(),
        flag_name: Some("queue-index-retry".into()),
        depends_on: vec![],
        blocked_reason: Some("Waiting on review".into()),
        sort_order: 1,
        archived_at: None,
        extra: extra.clone(),
    };
    let story_json = assert_json_roundtrip(&story);
    assert!(story_json.contains("\"on_test\""));
    assert!(story_json.contains("\"future_field\""));

    let task = Task {
        id: TaskId::new("task-1"),
        project_id: project.id.clone(),
        story_id: story.id.clone(),
        title: "Move indexing to final queue stage".into(),
        description: "Ensure missing entries retry on next pass".into(),
        kind: TaskKind::Work,
        stage: TaskStage::Doing,
        owner: Some("storage".into()),
        depends_on: vec![],
        blocked_reason: None,
        source_ref: Some("ITEM-1".into()),
        sort_order: 1,
        archived_at: None,
        extra: BTreeMap::new(),
    };
    assert_json_roundtrip(&task);

    let grounds = vec![
        GroundRef::SessionStretch {
            session_id: "sess-42".into(),
            start_beat: 10,
            end_beat: 24,
        },
        GroundRef::Commit {
            repo: "sample-repo".into(),
            sha: "0123456789".into(),
        },
        GroundRef::File {
            path: "docs/plans/sample-design.md".into(),
            line_range: Some(LineRange { start: 23, end: 55 }),
        },
        GroundRef::Url {
            href: "http://127.0.0.1:8440/sample-queue-retry.html".into(),
        },
        GroundRef::EntityRef {
            kind: EntityKind::Story,
            id: story.id.to_string(),
        },
    ];

    let decision = Decision {
        id: DecisionId::new("dec-1"),
        project_id: project.id.clone(),
        target: DecisionTarget::Story(story.id.clone()),
        title: "Make indexing the queue's final retriable stage?".into(),
        at_stake: "Pending items remain unindexed when worker is unreachable".into(),
        options: vec![
            DecisionOption {
                key: "yes".into(),
                label: "Index last and retry".into(),
                detail: "Avoids blocking writes when worker is offline".into(),
            },
            DecisionOption {
                key: "defer".into(),
                label: "Defer to 0.1.1".into(),
                detail: "Leaves initial installs hitting retry gaps".into(),
            },
        ],
        recommendation: Some("yes".into()),
        chosen: None,
        version: VersionMeta {
            status: VersionStatus::Active,
            supersedes: None,
            updated_at: "2026-02-01T10:00:00Z".into(),
            updated_by: "storage".into(),
            grounds: grounds.clone(),
        },
        source_ref: Some("ITEM-1".into()),
        archived_at: None,
        extra: BTreeMap::new(),
    };
    assert!(decision.is_open());
    assert_json_roundtrip(&decision);

    let doc = Doc {
        id: DocId::new("doc-storage"),
        project_id: project.id.clone(),
        target: DocTarget::Component(component.id.clone()),
        kind: DocKind::Architecture,
        title: "Storage Layer Architecture".into(),
        location: DocLocation::File {
            path: "docs/storage.md".into(),
            sha256: "e3b0c44298fc1c149afbf4c8996fb924".into(),
        },
        version: VersionMeta {
            status: VersionStatus::Active,
            supersedes: None,
            updated_at: "2026-02-01T10:00:00Z".into(),
            updated_by: "storage".into(),
            grounds,
        },
        archived_at: None,
        extra: BTreeMap::new(),
    };
    assert_json_roundtrip(&doc);

    let ref_doc = Doc {
        id: DocId::new("doc-ref"),
        project_id: project.id.clone(),
        target: DocTarget::Reference,
        kind: DocKind::Reference,
        title: "Queue Retry Reference".into(),
        location: DocLocation::Reference {
            href: "http://127.0.0.1:8440/sample-queue-retry.html".into(),
        },
        version: VersionMeta::default(),
        archived_at: None,
        extra: BTreeMap::new(),
    };
    let ref_json = assert_json_roundtrip(&ref_doc);
    assert!(ref_json.contains("\"kind\": \"reference\""));

    let asset = Asset {
        id: AssetId::new("asset-diagram-1"),
        project_id: project.id.clone(),
        target: AssetTarget::Doc(doc.id.clone()),
        kind: AssetKind::Diagram,
        title: "Queue Pipeline".into(),
        path: "assets/queue-pipeline.svg".into(),
        sha256: "deadbeef0123456789".into(),
        mime_type: Some("image/svg+xml".into()),
        bytes: Some(4096),
        created_at: Some("2026-02-01T10:00:00Z".into()),
        created_by: Some("storage".into()),
        archived_at: None,
        extra: BTreeMap::new(),
    };
    assert_json_roundtrip(&asset);
}

#[test]
fn serde_defaults_allow_minimal_forward_compatible_json() {
    // Omitted optional/default fields AND unknown top-level future fields must deserialize cleanly.
    let raw = r#"{
        "id": "story-min",
        "project_id": "pioneer",
        "epic_id": "epic-1",
        "release_id": "0.1.0",
        "title": "Minimal Story",
        "brand_new_future_column": 42
    }"#;
    let story: Story = serde_json::from_str(raw).expect("minimal story deserializes");
    assert_eq!(story.kind, StoryKind::Feature);
    assert_eq!(story.rank, Rank::Must);
    assert_eq!(story.stage, StoryStage::Proposed);
    assert!(story.component_ids.is_empty());
    assert!(story.archived_at.is_none());
    assert!(story.extra.is_empty());

    assert_eq!(StoryStage::ALL.len(), 8);
    assert_eq!(StoryStage::ALL[0], StoryStage::Proposed);
    assert_eq!(StoryStage::ALL[1], StoryStage::Ready);
    assert_eq!(StoryStage::ALL[2], StoryStage::Approved);
    assert_eq!(StoryStage::Proposed.label(), "Backlog");
    assert_eq!(StoryStage::Ready.label(), "Ready");
    assert_eq!(
        serde_json::to_string(&StoryStage::Proposed).unwrap(),
        "\"proposed\""
    );
    assert_eq!(
        serde_json::to_string(&StoryStage::Ready).unwrap(),
        "\"ready\""
    );
    assert_eq!(
        serde_json::from_str::<StoryStage>("\"ready\"").unwrap(),
        StoryStage::Ready
    );
    assert_eq!(TaskStage::ALL.len(), 4);
}

#[test]
fn roundtrip_event_records_and_relations() {
    let all_relations = vec![
        (Relation::BelongsTo, "\"belongs_to\""),
        (Relation::InRelease, "\"in_release\""),
        (Relation::Touches, "\"touches\""),
        (Relation::DependsOn, "\"depends_on\""),
        (Relation::AttachedTo, "\"attached_to\""),
        (Relation::Supersedes, "\"supersedes\""),
        (Relation::Grounds, "\"grounds\""),
        (Relation::Custom("verifies".into()), "\"verifies\""),
    ];

    for (rel, expected_json) in all_relations {
        let serialized = serde_json::to_string(&rel).unwrap();
        assert_eq!(serialized, expected_json);
        let decoded: Relation = serde_json::from_str(&serialized).unwrap();
        assert_eq!(decoded, rel);
    }

    let node_ev = EventRecord::node(
        1,
        "2026-02-01T12:00:00Z",
        "core",
        "story-1",
        EntityKind::Story,
        json!({"title": "Hello"}),
    );
    assert_eq!(node_ev.schema_version, SCHEMA_VERSION);
    let node_line = assert_json_roundtrip(&node_ev);
    assert!(node_line.contains("\"op\": \"node\""));

    let edge_ev = EventRecord::edge(
        2,
        "2026-02-01T12:00:01Z",
        "core",
        "story-1",
        Relation::InRelease,
        "0.1.0",
        Some(json!({"reason": "initial assignment"})),
    );
    let edge_line = assert_json_roundtrip(&edge_ev);
    assert!(edge_line.contains("\"op\": \"edge\""));
    assert!(edge_line.contains("\"in_release\""));

    let end_ev = EventRecord::end(
        3,
        "2026-02-01T12:00:02Z",
        "core",
        "story-1",
        Relation::InRelease,
        "0.1.0",
    );
    let end_line = assert_json_roundtrip(&end_ev);
    assert!(end_line.contains("\"op\": \"end\""));
}

#[test]
fn roundtrip_views_and_queries() {
    let live = ApiEnvelope::new(
        "2026-02-01T12:05:00Z",
        Some(ProjectId::new("pioneer")),
        LiveState {
            services: vec![ServiceReleaseInfo {
                service: "editor".into(),
                env: "prod".into(),
                release: Some("r20260201-120000-0123456789".into()),
                commit: Some("0123456789".into()),
                healthy: true,
            }],
            flags: vec![FlagState {
                name: "sample-feature".into(),
                on_test: Some(true),
                on_prod: Some(true),
                source: Some("deploy/instances/prod.env".into()),
            }],
            mail: vec![MailboxSummary {
                mailbox: "core".into(),
                open_count: 2,
            }],
            total_open_mail: 2,
            probed_at: Some("2026-02-01T12:04:59Z".into()),
        },
    );
    assert_eq!(live.schema_version, SCHEMA_VERSION);
    assert_json_roundtrip(&live);

    let doc_view = DocContentView {
        doc: Doc {
            id: DocId::new("doc-1"),
            project_id: ProjectId::new("pioneer"),
            target: DocTarget::Reference,
            kind: DocKind::Reference,
            title: "Design".into(),
            location: DocLocation::Reference {
                href: "http://127.0.0.1:8440/design.html".into(),
            },
            version: VersionMeta::default(),
            archived_at: None,
            extra: BTreeMap::new(),
        },
        content_markdown: Some("# Pioneer Hub".into()),
        reference_href: Some("http://127.0.0.1:8440/design.html".into()),
        superseded_by: None,
        assets: vec![],
    };
    assert_json_roundtrip(&doc_view);

    // Every query filter supports project_id and round-trips cleanly.
    let pid = Some(ProjectId::new("pioneer"));
    assert_json_roundtrip(&LiveQuery {
        project_id: pid.clone(),
    });
    assert_json_roundtrip(&ProjectQuery {
        project_id: pid.clone(),
        slug: Some("pioneer".into()),
        include_archived: false,
    });
    assert_json_roundtrip(&ReleaseQuery {
        project_id: pid.clone(),
        include_archived: false,
    });
    assert_json_roundtrip(&ComponentQuery {
        project_id: pid.clone(),
        include_archived: false,
    });
    assert_json_roundtrip(&EpicQuery {
        project_id: pid.clone(),
        release_id: Some(ReleaseId::new("0.1.0")),
        include_archived: false,
    });
    assert_json_roundtrip(&StoryQuery {
        project_id: pid.clone(),
        release_id: Some(ReleaseId::new("0.1.0")),
        epic_id: Some(EpicId::new("epic-1")),
        component_id: Some(ComponentId::new("core")),
        kind: Some(StoryKind::Feature),
        rank: Some(Rank::Must),
        stage: Some(StoryStage::Building),
        blocked: Some(false),
        has_flag: Some(true),
        include_archived: false,
    });
    assert_json_roundtrip(&TaskQuery {
        project_id: pid.clone(),
        story_id: None,
        epic_id: None,
        release_id: Some(ReleaseId::new("0.1.0")),
        owner: Some("core".into()),
        stage: Some(TaskStage::Doing),
        kind: Some(TaskKind::Bug),
        blocked: Some(true),
        source_ref: Some("ITEM-3".into()),
        include_archived: false,
    });
    assert_json_roundtrip(&DecisionQuery {
        project_id: pid.clone(),
        status: Some(DecisionStatusFilter::Open),
        target_kind: Some(EntityKind::Story),
        target_id: Some("story-1".into()),
        include_archived: false,
    });
    assert_json_roundtrip(&DocQuery {
        project_id: pid.clone(),
        kind: Some(DocKind::Plan),
        status: Some(VersionStatus::Active),
        target_kind: Some(EntityKind::Story),
        target_id: None,
        active_only: true,
        include_archived: false,
    });
    assert_json_roundtrip(&AssetQuery {
        project_id: pid,
        kind: Some(AssetKind::Screenshot),
        target_kind: Some(EntityKind::Story),
        target_id: Some("story-1".into()),
        include_archived: false,
    });
}
