//! End-to-end integration tests for `pioneer-hub-server`:
//! 1. All v1 read endpoints return HTTP 200 and deserialize cleanly into `pioneer-hub-contract` types.
//! 2. Delete `index.sqlite` -> full replay from `seq 0` -> byte-for-byte identical API results
//!    (plus schema-version bump rebuild).
//! 3. Incremental replay for `End` + `Edge` (moving a Story from `0.1.0` to `0.1.1`) and
//!    `Node` + `Edge(Supersedes)` (superseding a Story Plan Doc).

use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use pioneer_hub_contract::{
    ApiEnvelope, Asset, AssetId, AssetKind, AssetTarget, ComponentId, ComponentView,
    CreateStoryRequest, CreateTaskRequest, Decision, Doc, DocContentView, DocId, DocKind,
    DocLocation, DocTarget, EntityKind, EpicId, EpicView, EventPayload, EventRecord, GroundRef,
    HealthView, LineRange, LiveState, Project, ProjectId, Rank, RegisterDocRequest, Relation,
    ReleaseId, ReleaseView, ResolveDecisionRequest, SCHEMA_VERSION, Story, StoryId, StoryKind,
    StoryStage, StoryView, Task, TaskId, TaskKind, TaskStage, UpdateStoryRequest,
    UpdateTaskRequest, VersionMeta, VersionStatus,
};
use pioneer_hub_server::event_log::EventLog;
use pioneer_hub_server::http::{FixedClock, HubState, router, router_with_static};
use pioneer_hub_server::live::LiveProbeConfig;
use pioneer_hub_server::projection::PROJECTION_SCHEMA_VERSION;
use pioneer_hub_server::seed::seed_pioneer_0_1_0;
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const FIXED_TS: &str = "2026-02-02T00:00:00Z";

/// All v1 endpoint URLs exercised for full-surface coverage and byte-for-byte replay checks.
const V1_ENDPOINTS: &[&str] = &[
    "/api/health",
    "/api/live?project=pioneer",
    "/api/projects?project=pioneer",
    "/api/releases?project=pioneer",
    "/api/releases/0.1.0?project=pioneer",
    "/api/releases/0.1.1?project=pioneer",
    "/api/components?project=pioneer",
    "/api/components/plugins?project=pioneer",
    "/api/epics?project=pioneer",
    "/api/epics/epic-plugins?project=pioneer",
    "/api/stories?project=pioneer",
    "/api/stories/story-plugins?project=pioneer",
    "/api/stories/story-usage?project=pioneer",
    "/api/tasks?project=pioneer",
    "/api/decisions?project=pioneer&status=open",
    "/api/docs?project=pioneer",
    "/api/docs/doc-plugins?project=pioneer",
    "/api/docs/doc-ref?project=pioneer",
    "/api/assets?project=pioneer",
];

async fn get_bytes(app: &Router, uri: &str) -> (StatusCode, Vec<u8>) {
    let req = Request::builder()
        .uri(uri)
        .body(Body::empty())
        .expect("valid request");
    let resp = app.clone().oneshot(req).await.expect("oneshot ok");
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes()
        .to_vec();
    (status, bytes)
}

async fn get_json<T: serde::de::DeserializeOwned>(app: &Router, uri: &str) -> ApiEnvelope<T> {
    let (status, bytes) = get_bytes(app, uri).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "GET {uri} returned {status}: {}",
        String::from_utf8_lossy(&bytes)
    );
    let env: ApiEnvelope<T> = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "GET {uri} failed to deserialize into contract type: {e}\nbody: {}",
            String::from_utf8_lossy(&bytes)
        )
    });
    assert_eq!(env.schema_version, SCHEMA_VERSION);
    env
}

fn setup_mock_live_env(root: &std::path::Path) -> LiveProbeConfig {
    let chat_dir = root.join("pioneer-chat");
    let prod_rel = chat_dir.join("releases/r20260201-120000-0123456789");
    let test_rel = chat_dir.join("releases/r20260202-120000-abcdef1234");
    fs::create_dir_all(&prod_rel).unwrap();
    fs::create_dir_all(&test_rel).unwrap();
    fs::write(prod_rel.join("COMMIT"), "0123456789\n").unwrap();
    fs::write(prod_rel.join("SHA256SUMS"), "000  bin/host\n").unwrap();
    fs::write(test_rel.join("COMMIT"), "abcdef1234\n").unwrap();
    fs::write(test_rel.join("SHA256SUMS"), "111  bin/host\n").unwrap();

    fs::create_dir_all(chat_dir.join("prod")).unwrap();
    fs::create_dir_all(chat_dir.join("test")).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&prod_rel, chat_dir.join("prod/current")).unwrap();
        std::os::unix::fs::symlink(&test_rel, chat_dir.join("test/current")).unwrap();
    }

    let instances = root.join("instances");
    fs::create_dir_all(&instances).unwrap();
    fs::write(
        instances.join("prod.env"),
        "PIONEER_CHAT_DEV_FLAGS=flag-alpha\n",
    )
    .unwrap();
    fs::write(
        instances.join("test.env"),
        "PIONEER_CHAT_DEV_FLAGS=flag-alpha,sample-plugin-launcher\n",
    )
    .unwrap();

    let mail_dir = root.join("mailboxes");
    fs::create_dir_all(mail_dir.join("to-core/done")).unwrap();
    fs::create_dir_all(mail_dir.join("to-cli/done")).unwrap();
    fs::write(mail_dir.join("to-core/note-1.md"), "mail").unwrap();
    fs::write(mail_dir.join("to-core/done/archived.md"), "done").unwrap();
    fs::write(mail_dir.join("to-cli/note-2.md"), "mail").unwrap();

    LiveProbeConfig {
        pioneer_chat_dir: chat_dir,
        pioneer_memory_dir: root.join("no-memory"),
        pioneer_config_path: root.join("no-config"),
        editor_instances_dir: instances,
        messaging_dir: mail_dir,
    }
}

#[tokio::test]
async fn all_v1_endpoints_deserialize_and_rebuild_is_byte_for_byte_identical() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let live_cfg = setup_mock_live_env(&dir.path().join("live"));

    // 1. Seed Pioneer 0.1.0 + 0.1.1 dataset into events-0001.jsonl (and verify idempotency).
    let seed_report = seed_pioneer_0_1_0(&data_dir).unwrap();
    assert!(!seed_report.already_seeded);
    assert!(seed_report.events_written > 0);
    let second_seed = seed_pioneer_0_1_0(&data_dir).unwrap();
    assert!(second_seed.already_seeded);
    assert_eq!(second_seed.last_seq, seed_report.last_seq);

    // Also append one Asset event so GET /api/assets returns non-empty typed data.
    let project_dir = data_dir.join("projects/pioneer");
    let log = EventLog::open(&project_dir).unwrap();
    let next_seq = log.last_seq().unwrap() + 1;
    let asset = Asset {
        id: AssetId::new("asset-mockup"),
        project_id: ProjectId::new("pioneer"),
        target: AssetTarget::Story(StoryId::new("story-plugins")),
        kind: AssetKind::Mockup,
        title: "Plugin filter mockup".into(),
        path: "assets/plugin-filter.png".into(),
        sha256: "deadbeef".into(),
        mime_type: Some("image/png".into()),
        bytes: Some(1024),
        created_at: Some(FIXED_TS.into()),
        created_by: Some("test".into()),
        archived_at: None,
        extra: BTreeMap::new(),
    };
    let asset_ev = EventRecord::from_entity(
        next_seq,
        FIXED_TS,
        "test",
        asset.id.as_str(),
        EntityKind::Asset,
        &asset,
    )
    .unwrap();
    log.append(&[asset_ev]).unwrap();

    // 2. Open server -> projects into real SQLite file `<data-dir>/projects/pioneer/index.sqlite`.
    let clock = Arc::new(FixedClock(FIXED_TS.into()));
    let (state, reports) =
        HubState::open_with_options(&data_dir, PROJECTION_SCHEMA_VERSION, live_cfg.clone(), clock.clone())
            .unwrap();
    assert!(reports["pioneer"].rebuilt_from_scratch);
    assert_eq!(reports["pioneer"].last_applied_seq, next_seq);

    // Verify `index.sqlite` exists on disk and starts with the SQLite 3 file magic header.
    let sqlite_path = project_dir.join("index.sqlite");
    assert!(sqlite_path.is_file());
    let magic = fs::read(&sqlite_path).unwrap();
    assert!(
        magic.starts_with(b"SQLite format 3\0"),
        "expected genuine SQLite 3 database header"
    );

    let app = router(state);

    // 3. Verify EVERY v1 endpoint returns HTTP 200 and deserializes cleanly into contract types.
    let health = get_json::<HealthView>(&app, "/api/health").await;
    assert_eq!(health.data.status, "ok");
    assert_eq!(health.data.schema_version, SCHEMA_VERSION);

    let live = get_json::<LiveState>(&app, "/api/live?project=pioneer").await;
    assert_eq!(live.data.services.len(), 2);
    assert_eq!(live.data.total_open_mail, 2);
    assert!(
        live.data
            .flags
            .iter()
            .any(|f| f.name == "sample-plugin-launcher" && f.on_test == Some(true))
    );

    let projects = get_json::<Vec<Project>>(&app, "/api/projects").await;
    assert_eq!(projects.data.len(), 1);
    assert_eq!(projects.data[0].slug, "pioneer");

    let releases = get_json::<Vec<ReleaseView>>(&app, "/api/releases?project=pioneer").await;
    assert_eq!(releases.data.len(), 2);

    let rel_010 = get_json::<ReleaseView>(&app, "/api/releases/0.1.0?project=pioneer").await;
    assert_eq!(rel_010.data.rollup.stories_total, 13);
    assert_eq!(rel_010.data.rollup.tasks_total, 23);
    assert_eq!(rel_010.data.rollup.open_decisions, 6);

    let rel_011 = get_json::<ReleaseView>(&app, "/api/releases/0.1.1?project=pioneer").await;
    assert_eq!(rel_011.data.rollup.stories_total, 1);
    assert_eq!(
        rel_011.data.stories[0].title,
        "Show per-plugin usage metrics in Settings"
    );
    assert_eq!(rel_011.data.stories[0].rank, Rank::Should);

    let components = get_json::<Vec<ComponentView>>(&app, "/api/components?project=pioneer").await;
    assert_eq!(components.data.len(), 5);
    let comp_plugins =
        get_json::<ComponentView>(&app, "/api/components/plugins?project=pioneer").await;
    assert!(comp_plugins.data.arch_doc.is_some());
    assert_eq!(comp_plugins.data.stories.len(), 2);

    let epics = get_json::<Vec<EpicView>>(&app, "/api/epics?project=pioneer").await;
    assert_eq!(epics.data.len(), 5);
    let epic_plugins = get_json::<EpicView>(&app, "/api/epics/epic-plugins?project=pioneer").await;
    assert_eq!(epic_plugins.data.stories.len(), 2);

    let stories = get_json::<Vec<Story>>(&app, "/api/stories?project=pioneer").await;
    assert_eq!(stories.data.len(), 14);

    let story_plugins =
        get_json::<StoryView>(&app, "/api/stories/story-plugins?project=pioneer").await;
    assert_eq!(story_plugins.data.tasks.len(), 2);
    assert!(story_plugins.data.active_plan.is_some());
    assert_eq!(story_plugins.data.assets.len(), 1);
    let flag = story_plugins.data.flag.expect("live flag attached to StoryView");
    assert_eq!(flag.name, "sample-plugin-launcher");
    assert_eq!(flag.on_test, Some(true));
    assert_eq!(flag.on_prod, Some(false));

    let tasks_all = get_json::<Vec<Task>>(&app, "/api/tasks?project=pioneer").await;
    assert_eq!(tasks_all.data.len(), 23);
    let tasks_filtered =
        get_json::<Vec<Task>>(&app, "/api/tasks?project=pioneer&owner=storage&blocked=true").await;
    assert_eq!(tasks_filtered.data.len(), 1);
    assert_eq!(tasks_filtered.data[0].source_ref.as_deref(), Some("ITEM-1"));

    let decisions =
        get_json::<Vec<Decision>>(&app, "/api/decisions?project=pioneer&status=open").await;
    assert_eq!(decisions.data.len(), 6);

    let docs = get_json::<Vec<Doc>>(&app, "/api/docs?project=pioneer").await;
    assert_eq!(docs.data.len(), 7);
    #[cfg(feature = "hub_copyable_ids")]
    {
        for (kind, id) in [
            ("story", stories.data[0].id.as_str()),
            ("task", tasks_all.data[0].id.as_str()),
            ("decision", decisions.data[0].id.as_str()),
            ("doc", docs.data[0].id.as_str()),
        ] {
            let uri = format!("/api/lookup?ref=pioneer/{kind}/{id}");
            let record = get_json::<serde_json::Value>(&app, &uri).await;
            assert_eq!(record.data["project_id"], "pioneer");
            assert_eq!(record.data["id"], id);
            let wrong = uri.replace("pioneer/", "unknown/");
            assert_eq!(get_bytes(&app, &wrong).await.0, StatusCode::NOT_FOUND);
        }
        let bad = get_bytes(&app, "/api/lookup?ref=pioneer/story/").await;
        assert_eq!(bad.0, StatusCode::BAD_REQUEST);
    }
    #[cfg(not(feature = "hub_copyable_ids"))]
    assert_eq!(get_bytes(&app, "/api/lookup?ref=pioneer/story/x").await.0, StatusCode::NOT_FOUND);
    let doc_arch =
        get_json::<DocContentView>(&app, "/api/docs/doc-plugins?project=pioneer").await;
    assert!(
        doc_arch
            .data
            .content_markdown
            .as_deref()
            .is_some_and(|m| m.contains("Plugin System"))
    );
    let doc_ref =
        get_json::<DocContentView>(&app, "/api/docs/doc-ref?project=pioneer").await;
    assert_eq!(
        doc_ref.data.reference_href.as_deref(),
        Some("http://127.0.0.1:8440/sample-checklist.html")
    );

    let assets = get_json::<Vec<Asset>>(&app, "/api/assets?project=pioneer").await;
    assert_eq!(assets.data.len(), 1);
    assert_eq!(assets.data[0].id.as_str(), "asset-mockup");

    // 404 check on missing resource.
    let (status_404, _) = get_bytes(&app, "/api/releases/nonexistent").await;
    assert_eq!(status_404, StatusCode::NOT_FOUND);

    // 4. Snapshot raw response bytes for EVERY endpoint before deleting `index.sqlite`.
    let mut before_bytes: BTreeMap<&str, Vec<u8>> = BTreeMap::new();
    for &uri in V1_ENDPOINTS {
        let (status, bytes) = get_bytes(&app, uri).await;
        assert_eq!(status, StatusCode::OK, "before snapshot failed for {uri}");
        before_bytes.insert(uri, bytes);
    }

    // Drop server state & delete `index.sqlite` (and any WAL/SHM sidecars).
    drop(app);
    for suffix in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let p = project_dir.join(suffix);
        if p.exists() {
            fs::remove_file(p).unwrap();
        }
    }
    assert!(!sqlite_path.exists());

    // 5. Reopen -> full replay from seq 0 -> assert byte-for-byte identical API output!
    let (rebuilt_state, rebuild_reports) = HubState::open_with_options(
        &data_dir,
        PROJECTION_SCHEMA_VERSION,
        live_cfg.clone(),
        clock.clone(),
    )
    .unwrap();
    assert!(rebuild_reports["pioneer"].rebuilt_from_scratch);
    assert_eq!(rebuild_reports["pioneer"].last_applied_seq, next_seq);

    let rebuilt_app = router(rebuilt_state);
    for &uri in V1_ENDPOINTS {
        let (status, after) = get_bytes(&rebuilt_app, uri).await;
        assert_eq!(status, StatusCode::OK, "after rebuild failed for {uri}");
        assert_eq!(
            after, before_bytes[uri],
            "response for {uri} differed after deleting index.sqlite and replaying from seq 0"
        );
    }

    // 6. Schema version change also triggers full rebuild from seq 0 with identical output.
    drop(rebuilt_app);
    let (upgraded_state, upgrade_reports) = HubState::open_with_options(
        &data_dir,
        PROJECTION_SCHEMA_VERSION + 1,
        live_cfg,
        clock,
    )
    .unwrap();
    assert!(upgrade_reports["pioneer"].rebuilt_from_scratch);
    assert_eq!(upgrade_reports["pioneer"].last_applied_seq, next_seq);
    let upgraded_app = router(upgraded_state);
    for &uri in V1_ENDPOINTS {
        let (status, after) = get_bytes(&upgraded_app, uri).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            after, before_bytes[uri],
            "response for {uri} differed after projection_schema_version rebuild"
        );
    }
}

#[tokio::test]
async fn incremental_replay_moves_story_and_supersedes_doc_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let live_cfg = setup_mock_live_env(&dir.path().join("live"));
    let clock = Arc::new(FixedClock(FIXED_TS.into()));

    seed_pioneer_0_1_0(&data_dir).unwrap();

    let (state, initial_reports) = HubState::open_with_options(
        &data_dir,
        PROJECTION_SCHEMA_VERSION,
        live_cfg.clone(),
        clock.clone(),
    )
    .unwrap();
    let initial_seq = initial_reports["pioneer"].last_applied_seq;
    assert!(initial_reports["pioneer"].rebuilt_from_scratch);

    // Second sync with no new events is a no-op incremental sync.
    let noop_reports = state.sync_all().unwrap();
    assert!(!noop_reports["pioneer"].rebuilt_from_scratch);
    assert_eq!(noop_reports["pioneer"].events_applied, 0);

    // 1. Append `End` + `Edge` events moving `story-jobs` from `0.1.0` to `0.1.1`.
    let project_dir = data_dir.join("projects/pioneer");
    let log = EventLog::open(&project_dir).unwrap();
    let move_events = vec![
        EventRecord::end(
            initial_seq + 1,
            "2026-02-02T01:00:00Z",
            "owner",
            "story-jobs",
            Relation::InRelease,
            "0.1.0",
        ),
        EventRecord::edge(
            initial_seq + 2,
            "2026-02-02T01:00:00Z",
            "owner",
            "story-jobs",
            Relation::InRelease,
            "0.1.1",
            None,
        ),
    ];
    log.append(&move_events).unwrap();

    // Incremental replay applies ONLY the 2 new events without rebuilding from scratch!
    let inc_reports = state.sync_all().unwrap();
    assert!(!inc_reports["pioneer"].rebuilt_from_scratch);
    assert_eq!(inc_reports["pioneer"].events_applied, 2);
    assert_eq!(inc_reports["pioneer"].last_applied_seq, initial_seq + 2);

    let app = router(state.clone());
    let rel_010 = get_json::<ReleaseView>(&app, "/api/releases/0.1.0?project=pioneer").await;
    let rel_011 = get_json::<ReleaseView>(&app, "/api/releases/0.1.1?project=pioneer").await;
    assert_eq!(rel_010.data.rollup.stories_total, 12);
    assert_eq!(rel_011.data.rollup.stories_total, 2);
    assert!(
        rel_011
            .data
            .stories
            .iter()
            .any(|s| s.id.as_str() == "story-jobs")
    );
    let moved_story =
        get_json::<StoryView>(&app, "/api/stories/story-jobs?project=pioneer").await;
    assert_eq!(moved_story.data.story.release_id, ReleaseId::new("0.1.1"));

    // 2. Append a new Story Plan Doc (`doc-planv2`) and supersede v1 via `Supersedes` edge.
    fs::write(
        project_dir.join("docs/plans/plugins-v2.md"),
        "# Updated Plan v2\n\nIncludes dropdown + flag rollout.\n",
    )
    .unwrap();
    let doc_v2 = Doc {
        id: DocId::new("doc-planv2"),
        project_id: ProjectId::new("pioneer"),
        target: DocTarget::Story(StoryId::new("story-plugins")),
        kind: DocKind::Plan,
        title: "Plugin Filter & Launcher Plan (v2)".into(),
        location: DocLocation::File {
            path: "docs/plans/plugins-v2.md".into(),
            sha256: "v2sha256".into(),
        },
        version: VersionMeta {
            status: VersionStatus::Active,
            supersedes: None, // Linked via explicit `Supersedes` edge below!
            updated_at: "2026-02-02T02:00:00Z".into(),
            updated_by: "core".into(),
            grounds: vec![],
        },
        archived_at: None,
        extra: BTreeMap::new(),
    };
    let doc_events = vec![
        EventRecord::from_entity(
            initial_seq + 3,
            "2026-02-02T02:00:00Z",
            "core",
            doc_v2.id.as_str(),
            EntityKind::Doc,
            &doc_v2,
        )
        .unwrap(),
        EventRecord::edge(
            initial_seq + 4,
            "2026-02-02T02:00:00Z",
            "core",
            doc_v2.id.as_str(),
            Relation::Supersedes,
            "doc-plan",
            None,
        ),
    ];
    log.append(&doc_events).unwrap();

    let inc_reports_2 = state.sync_all().unwrap();
    assert!(!inc_reports_2["pioneer"].rebuilt_from_scratch);
    assert_eq!(inc_reports_2["pioneer"].events_applied, 2);
    assert_eq!(inc_reports_2["pioneer"].last_applied_seq, initial_seq + 4);

    let old_doc =
        get_json::<DocContentView>(&app, "/api/docs/doc-plan?project=pioneer").await;
    assert_eq!(old_doc.data.doc.version.status, VersionStatus::Superseded);
    assert_eq!(old_doc.data.superseded_by, Some(DocId::new("doc-planv2")));

    let new_doc =
        get_json::<DocContentView>(&app, "/api/docs/doc-planv2?project=pioneer").await;
    assert_eq!(new_doc.data.doc.version.status, VersionStatus::Active);
    assert_eq!(
        new_doc.data.doc.version.supersedes,
        Some(DocId::new("doc-plan"))
    );
    assert!(
        new_doc
            .data
            .content_markdown
            .as_deref()
            .is_some_and(|m| m.contains("Updated Plan v2"))
    );

    let story_view =
        get_json::<StoryView>(&app, "/api/stories/story-plugins?project=pioneer").await;
    assert_eq!(
        story_view.data.active_plan.as_ref().map(|d| d.id.as_str()),
        Some("doc-planv2")
    );
    assert_eq!(story_view.data.docs.len(), 2);

    // 3. Snapshot all endpoints after incremental mutations, delete `index.sqlite`,
    //    and prove a full replay from seq 0 reproduces byte-for-byte identical output!
    let mut after_inc_bytes = BTreeMap::new();
    for &uri in V1_ENDPOINTS {
        let (status, bytes) = get_bytes(&app, uri).await;
        assert_eq!(status, StatusCode::OK);
        after_inc_bytes.insert(uri, bytes);
    }

    drop(app);
    drop(state);
    for suffix in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let p = project_dir.join(suffix);
        if p.exists() {
            fs::remove_file(p).unwrap();
        }
    }

    let (rebuilt_state, rebuild_reports) = HubState::open_with_options(
        &data_dir,
        PROJECTION_SCHEMA_VERSION,
        live_cfg,
        clock,
    )
    .unwrap();
    assert!(rebuild_reports["pioneer"].rebuilt_from_scratch);
    assert_eq!(rebuild_reports["pioneer"].last_applied_seq, initial_seq + 4);

    let rebuilt_app = router(rebuilt_state);
    for &uri in V1_ENDPOINTS {
        let (status, bytes) = get_bytes(&rebuilt_app, uri).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            bytes, after_inc_bytes[uri],
            "post-mutation full rebuild diverged from incremental replay for {uri}"
        );
    }
}

#[tokio::test]
async fn static_dir_serves_spa_bundle_alongside_api_routes() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let static_dir = dir.path().join("dist");
    let live_cfg = setup_mock_live_env(&dir.path().join("live"));

    seed_pioneer_0_1_0(&data_dir).unwrap();
    fs::create_dir_all(&static_dir).unwrap();
    fs::write(static_dir.join("index.html"), "<!doctype html><div id=\"app\"></div>").unwrap();
    fs::write(static_dir.join("app.js"), "console.log('hub');").unwrap();
    fs::write(static_dir.join("app_bg.wasm"), b"\0asm\x01\0\0\0").unwrap();
    fs::write(static_dir.join("styles.css"), "body{background:#1a1b26;}").unwrap();

    let (state, _) = HubState::open(&data_dir, live_cfg).unwrap();
    let app = router_with_static(state, Some(static_dir));

    // Root serves index.html
    let (status, body) = get_bytes(&app, "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("<div id=\"app\">"));

    // Static assets served directly
    let (status, body) = get_bytes(&app, "/app.js").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(String::from_utf8_lossy(&body), "console.log('hub');");

    let (status, body) = get_bytes(&app, "/app_bg.wasm").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..4], b"\0asm");

    // SPA route falls back to index.html
    let (status, body) = get_bytes(&app, "/waves").await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("<div id=\"app\">"));

    // Missing asset returns 404 (not index.html)
    let (status, _) = get_bytes(&app, "/missing.js").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // API endpoints still return JSON, and unknown /api/* returns 404 (not index.html)
    let health = get_json::<HealthView>(&app, "/api/health").await;
    assert_eq!(health.data.status, "ok");

    let (status, _) = get_bytes(&app, "/api/nonexistent").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

async fn send_json_bytes<B: serde::Serialize>(
    app: &Router,
    method: Method,
    uri: &str,
    body: &B,
) -> (StatusCode, Vec<u8>) {
    let payload = serde_json::to_vec(body).expect("serialize request body");
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload))
        .expect("valid request");
    let resp = app.clone().oneshot(req).await.expect("oneshot ok");
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes()
        .to_vec();
    (status, bytes)
}

async fn send_json<B: serde::Serialize, T: serde::de::DeserializeOwned>(
    app: &Router,
    method: Method,
    uri: &str,
    body: &B,
    expected_status: StatusCode,
) -> ApiEnvelope<T> {
    let (status, bytes) = send_json_bytes(app, method.clone(), uri, body).await;
    assert_eq!(
        status,
        expected_status,
        "{method} {uri} returned {status}: {}",
        String::from_utf8_lossy(&bytes)
    );
    let env: ApiEnvelope<T> = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "{method} {uri} failed to deserialize: {e}\nbody: {}",
            String::from_utf8_lossy(&bytes)
        )
    });
    assert_eq!(env.schema_version, SCHEMA_VERSION);
    env
}

fn count_jsonl_lines(path: &std::path::Path) -> usize {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .count()
}

#[tokio::test]
async fn validated_writes_persist_update_queries_and_survive_full_replay_identically() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let live_cfg = setup_mock_live_env(&dir.path().join("live"));
    let clock = Arc::new(FixedClock(FIXED_TS.into()));

    seed_pioneer_0_1_0(&data_dir).unwrap();

    let (state, init_reports) = HubState::open_with_options(
        &data_dir,
        PROJECTION_SCHEMA_VERSION,
        live_cfg.clone(),
        clock.clone(),
    )
    .unwrap();
    let initial_seq = init_reports["pioneer"].last_applied_seq;
    let project_dir = data_dir.join("projects/pioneer");
    let log_file = project_dir.join("events-0001.jsonl");
    let initial_lines = count_jsonl_lines(&log_file);
    assert_eq!(initial_lines as u64, initial_seq);

    let app = router(state.clone());

    // 1. Resolve a decision via POST /api/decisions/{id}/resolve
    let resolved_dec: ApiEnvelope<Decision> = send_json(
        &app,
        Method::POST,
        "/api/decisions/dec-3/resolve",
        &ResolveDecisionRequest {
            project_id: ProjectId::new("pioneer"),
            chosen: Some("keep-must".into()),
            by: "owner".into(),
        },
        StatusCode::OK,
    )
    .await;
    assert_eq!(resolved_dec.data.chosen.as_deref(), Some("keep-must"));
    assert!(!resolved_dec.data.is_open());
    assert_eq!(resolved_dec.data.version.status, VersionStatus::Approved);

    let open_decs =
        get_json::<Vec<Decision>>(&app, "/api/decisions?project=pioneer&status=open").await;
    assert_eq!(open_decs.data.len(), 5);
    assert!(!open_decs.data.iter().any(|d| d.id.as_str() == "dec-3"));

    // 2. Move a Story stage + release (0.1.0 -> 0.1.1) + rank + blocked_reason via PATCH /api/stories/{id}
    let patched_story: ApiEnvelope<StoryView> = send_json(
        &app,
        Method::PATCH,
        "/api/stories/story-jobs",
        &UpdateStoryRequest {
            epic_id:None, delivery_notes:None, test_steps:None,
            project_id: ProjectId::new("pioneer"),
            stage: Some(StoryStage::Building),
            title: None,
            summary: None,
            done_when: None,
            release_id: Some(ReleaseId::new("0.1.1")),
            rank: Some(Rank::Should),
            depends_on: None,
            sort_order: None,
            blocked_reason: Some(Some("Needs scheduler API check".into())),
            try_note: Some(Some("Run jobs panel smoke test".into())),
            flag_name: None,
            by: "owner".into(),
        },
        StatusCode::OK,
    )
    .await;
    assert_eq!(patched_story.data.story.stage, StoryStage::Building);
    assert_eq!(
        patched_story.data.story.release_id,
        ReleaseId::new("0.1.1")
    );
    assert_eq!(patched_story.data.story.rank, Rank::Should);
    assert_eq!(
        patched_story.data.story.blocked_reason.as_deref(),
        Some("Needs scheduler API check")
    );

    // Clear blocked_reason explicitly via null (Some(None))
    let unblocked_story: ApiEnvelope<StoryView> = send_json(
        &app,
        Method::PATCH,
        "/api/stories/story-jobs",
        &UpdateStoryRequest {
            epic_id:None, delivery_notes:None, test_steps:None,
            project_id: ProjectId::new("pioneer"),
            stage: None,
            title: None,
            summary: None,
            done_when: None,
            release_id: None,
            rank: None,
            depends_on: None,
            sort_order: None,
            blocked_reason: Some(None),
            try_note: None,
            flag_name: None,
            by: "owner".into(),
        },
        StatusCode::OK,
    )
    .await;
    assert_eq!(unblocked_story.data.story.blocked_reason, None);
    assert_eq!(unblocked_story.data.story.stage, StoryStage::Building);
    assert_eq!(
        unblocked_story.data.story.release_id,
        ReleaseId::new("0.1.1")
    );

    // Verify Release queries updated immediately
    let rel_010 = get_json::<ReleaseView>(&app, "/api/releases/0.1.0?project=pioneer").await;
    let rel_011 = get_json::<ReleaseView>(&app, "/api/releases/0.1.1?project=pioneer").await;
    assert_eq!(rel_010.data.rollup.stories_total, 12);
    assert_eq!(rel_011.data.rollup.stories_total, 2);
    assert!(
        rel_011
            .data
            .stories
            .iter()
            .any(|s| s.id.as_str() == "story-jobs")
    );

    // 3. Create a brand new Story via POST /api/stories
    let created_story: ApiEnvelope<StoryView> = send_json(
        &app,
        Method::POST,
        "/api/stories",
        &CreateStoryRequest {
            project_id: ProjectId::new("pioneer"),
            id: Some(StoryId::new("story-smoke")),
            epic_id: EpicId::new("epic-core"),
            release_id: ReleaseId::new("0.1.1"),
            component_ids: vec![ComponentId::new("core")],
            kind: StoryKind::Feature,
            rank: Rank::Could,
            title: "Verify live Hub write persistence".into(),
            goal: "Prove POST /api/stories works end-to-end".into(),
            done_when: "Story persists and replays cleanly".into(),
            flag_name: None,
            by: "owner".into(),
        },
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(created_story.data.story.id.as_str(), "story-smoke");

    // 4. Add a Bug Task via POST /api/tasks
    let created_task: ApiEnvelope<Task> = send_json(
        &app,
        Method::POST,
        "/api/tasks",
        &CreateTaskRequest {
            project_id: ProjectId::new("pioneer"),
            story_id: StoryId::new("story-plugins"),
            id: None,
            kind: TaskKind::Bug,
            title: "Fix dropdown keyboard navigation".into(),
            owner: Some("core".into()),
            done_when: "Arrow keys highlight items cleanly".into(),
            source_ref: Some("ITEM-99".into()),
            by: "owner".into(),
        },
        StatusCode::CREATED,
    )
    .await;
    let new_task_id = created_task.data.id.clone();
    assert_eq!(created_task.data.kind, TaskKind::Bug);
    assert_eq!(created_task.data.stage, TaskStage::Todo);
    assert_eq!(created_task.data.owner.as_deref(), Some("core"));

    // 5. Advance Task stage via PATCH /api/tasks/{id}
    let updated_task: ApiEnvelope<Task> = send_json(
        &app,
        Method::PATCH,
        &format!("/api/tasks/{new_task_id}"),
        &UpdateTaskRequest {
            #[cfg(feature = "task_edit")]
            expected_base: None,
            project_id: ProjectId::new("pioneer"),
            stage: Some(TaskStage::Doing),
            title: None,
            description: None,
            owner: None,
            blocked_reason: None,
            by: "owner".into(),
        },
        StatusCode::OK,
    )
    .await;
    assert_eq!(updated_task.data.stage, TaskStage::Doing);
    assert_eq!(updated_task.data.owner.as_deref(), Some("core"));

    // 6. Register a superseding Plan Doc via POST /api/docs
    let created_doc: ApiEnvelope<DocContentView> = send_json(
        &app,
        Method::POST,
        "/api/docs",
        &RegisterDocRequest {
            project_id: ProjectId::new("pioneer"),
            id: Some(DocId::new("doc-planv2")),
            target: DocTarget::Story(StoryId::new("story-plugins")),
            kind: DocKind::Plan,
            title: "Plugin Filter Plan v2".into(),
            summary: "Includes live keyboard nav bugfix".into(),
            location: DocLocation::Reference {
                href: "http://127.0.0.1:8440/plans/plugins-v2.html".into(),
            },
            content_markdown: None,
            grounds: vec![],
            supersedes: Some(DocId::new("doc-plan")),
            by: "core".into(),
        },
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(created_doc.data.doc.version.status, VersionStatus::Active);

    let superseded_old =
        get_json::<DocContentView>(&app, "/api/docs/doc-plan?project=pioneer").await;
    assert_eq!(
        superseded_old.data.doc.version.status,
        VersionStatus::Superseded
    );
    assert_eq!(
        superseded_old.data.superseded_by,
        Some(DocId::new("doc-planv2"))
    );

    // Verify events-0001.jsonl contains the End + Edge events for release move and Supersedes edge
    let log = EventLog::open(&project_dir).unwrap();
    let all_events = log.read_all().unwrap();
    assert!(all_events.len() > initial_lines);
    assert!(all_events.iter().any(|ev| matches!(
        &ev.payload,
        EventPayload::End { src, relation: Relation::InRelease, dst }
        if src == "story-jobs" && dst == "0.1.0"
    )));
    assert!(all_events.iter().any(|ev| matches!(
        &ev.payload,
        EventPayload::Edge { src, relation: Relation::InRelease, dst, .. }
        if src == "story-jobs" && dst == "0.1.1"
    )));
    assert!(all_events.iter().any(|ev| matches!(
        &ev.payload,
        EventPayload::Edge { src, relation: Relation::Supersedes, dst, .. }
        if src == "doc-planv2" && dst == "doc-plan"
    )));

    // Snapshot EVERY endpoint after all writes
    let mut extra_endpoints: Vec<String> = V1_ENDPOINTS.iter().map(|s| (*s).to_owned()).collect();
    extra_endpoints.push("/api/stories/story-jobs?project=pioneer".into());
    extra_endpoints.push("/api/stories/story-smoke?project=pioneer".into());
    extra_endpoints.push("/api/docs/doc-planv2?project=pioneer".into());

    let mut before_replay = BTreeMap::new();
    for uri in &extra_endpoints {
        let (status, bytes) = get_bytes(&app, uri).await;
        assert_eq!(status, StatusCode::OK, "before-replay GET {uri} failed");
        before_replay.insert(uri.clone(), bytes);
    }

    // Delete index.sqlite and rebuild completely from seq 0
    let final_seq = log.last_seq().unwrap();
    drop(app);
    drop(state);
    for suffix in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let p = project_dir.join(suffix);
        if p.exists() {
            fs::remove_file(p).unwrap();
        }
    }

    let (rebuilt_state, rebuild_reports) = HubState::open_with_options(
        &data_dir,
        PROJECTION_SCHEMA_VERSION,
        live_cfg,
        clock,
    )
    .unwrap();
    assert!(rebuild_reports["pioneer"].rebuilt_from_scratch);
    assert_eq!(rebuild_reports["pioneer"].last_applied_seq, final_seq);

    let rebuilt_app = router(rebuilt_state);
    for uri in &extra_endpoints {
        let (status, bytes) = get_bytes(&rebuilt_app, uri).await;
        assert_eq!(status, StatusCode::OK, "after-replay GET {uri} failed");
        assert_eq!(
            bytes, before_replay[uri],
            "response for {uri} diverged after deleting index.sqlite and replaying from seq 0"
        );
    }
}

#[tokio::test]
async fn invalid_mutations_return_http_400_and_append_zero_lines() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let live_cfg = setup_mock_live_env(&dir.path().join("live"));
    let clock = Arc::new(FixedClock(FIXED_TS.into()));

    seed_pioneer_0_1_0(&data_dir).unwrap();
    let (state, _) = HubState::open_with_options(
        &data_dir,
        PROJECTION_SCHEMA_VERSION,
        live_cfg,
        clock,
    )
    .unwrap();
    let app = router(state);

    let log_file = data_dir.join("projects/pioneer/events-0001.jsonl");
    let before_content = fs::read_to_string(&log_file).unwrap();
    let before_lines = count_jsonl_lines(&log_file);

    // 1. PATCH story with non-existent release_id -> 400 with structured validation_errors
    let (status, bytes) = send_json_bytes(
        &app,
        Method::PATCH,
        "/api/stories/story-jobs",
        &UpdateStoryRequest {
            epic_id:None, delivery_notes:None, test_steps:None,
            project_id: ProjectId::new("pioneer"),
            stage: None,
            title: None,
            summary: None,
            done_when: None,
            release_id: Some(ReleaseId::new("9.9.9-does-not-exist")),
            rank: None,
            depends_on: None,
            sort_order: None,
            blocked_reason: None,
            try_note: None,
            flag_name: None,
            by: "owner".into(),
        },
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let err_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(err_json["code"], "validation_error");
    assert!(
        err_json["validation_errors"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "expected structured validation_errors array: {err_json}"
    );

    // 2. POST story with empty component_ids -> 400
    let (status, bytes) = send_json_bytes(
        &app,
        Method::POST,
        "/api/stories",
        &CreateStoryRequest {
            project_id: ProjectId::new("pioneer"),
            id: None,
            epic_id: EpicId::new("epic-plugins"),
            release_id: ReleaseId::new("0.1.0"),
            component_ids: vec![],
            kind: StoryKind::Feature,
            rank: Rank::Must,
            title: "Orphan story with no components".into(),
            goal: "Should be rejected".into(),
            done_when: "Never".into(),
            flag_name: None,
            by: "owner".into(),
        },
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let err_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(err_json["code"], "validation_error");
    assert_eq!(
        err_json["validation_errors"][0]["code"],
        "story_missing_component"
    );

    // 3. POST task targeting non-existent story_id -> 400
    let (status, bytes) = send_json_bytes(
        &app,
        Method::POST,
        "/api/tasks",
        &CreateTaskRequest {
            project_id: ProjectId::new("pioneer"),
            story_id: StoryId::new("story-missing"),
            id: None,
            kind: TaskKind::Bug,
            title: "Orphan bug".into(),
            owner: Some("core".into()),
            done_when: "Never".into(),
            source_ref: None,
            by: "owner".into(),
        },
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let err_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(err_json["code"], "validation_error");

    // 4. POST second active Plan doc on a Story without `supersedes` -> 400
    let (status, bytes) = send_json_bytes(
        &app,
        Method::POST,
        "/api/docs",
        &RegisterDocRequest {
            project_id: ProjectId::new("pioneer"),
            id: Some(DocId::new("doc-conflict")),
            target: DocTarget::Story(StoryId::new("story-plugins")),
            kind: DocKind::Plan,
            title: "Conflicting plan".into(),
            summary: String::new(),
            location: DocLocation::Reference {
                href: "http://127.0.0.1:8440/conflict.html".into(),
            },
            content_markdown: None,
            grounds: vec![],
            supersedes: None,
            by: "core".into(),
        },
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let err_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        err_json["validation_errors"][0]["code"],
        "multiple_active_story_plans"
    );

    // Assert ZERO lines appended and file bytes untouched!
    assert_eq!(count_jsonl_lines(&log_file), before_lines);
    assert_eq!(fs::read_to_string(&log_file).unwrap(), before_content);
}

#[tokio::test]
async fn concurrent_writes_preserve_strictly_sequential_seq_numbers() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let live_cfg = setup_mock_live_env(&dir.path().join("live"));
    let clock = Arc::new(FixedClock(FIXED_TS.into()));

    seed_pioneer_0_1_0(&data_dir).unwrap();
    let (state, init_reports) = HubState::open_with_options(
        &data_dir,
        PROJECTION_SCHEMA_VERSION,
        live_cfg,
        clock,
    )
    .unwrap();
    let initial_seq = init_reports["pioneer"].last_applied_seq;
    let app = router(state);

    let mut handles = Vec::new();
    for i in 0..8 {
        let app_c = app.clone();
        handles.push(tokio::spawn(async move {
            send_json::<_, Task>(
                &app_c,
                Method::POST,
                "/api/tasks",
                &CreateTaskRequest {
                    project_id: ProjectId::new("pioneer"),
                    story_id: StoryId::new("story-plugins"),
                    id: Some(TaskId::new(format!("task-c{i}"))),
                    kind: TaskKind::Chore,
                    title: format!("Concurrent task {i}"),
                    owner: Some("core".into()),
                    done_when: "Done".into(),
                    source_ref: None,
                    by: "owner".into(),
                },
                StatusCode::CREATED,
            )
            .await
        }));
    }

    for h in handles {
        h.await.unwrap();
    }

    let log = EventLog::open(data_dir.join("projects/pioneer")).unwrap();
    // `read_all()` enforces strictly sequential seq starting at 1 with zero gaps.
    let all = log.read_all().unwrap();
    assert_eq!(all.len() as u64, initial_seq + 16); // 8 tasks * (Node + Edge)
}

#[tokio::test]
async fn durable_doc_upgrade_writes_file_advances_arch_doc_and_replays_identically() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let live_cfg = setup_mock_live_env(&dir.path().join("live"));
    let clock = Arc::new(FixedClock(FIXED_TS.into()));

    seed_pioneer_0_1_0(&data_dir).unwrap();
    let (state, init_reports) = HubState::open_with_options(
        &data_dir,
        PROJECTION_SCHEMA_VERSION,
        live_cfg.clone(),
        clock.clone(),
    )
    .unwrap();
    let initial_seq = init_reports["pioneer"].last_applied_seq;
    let project_dir = data_dir.join("projects/pioneer");
    let app = router(state.clone());

    let markdown = "# Plugin System Architecture v2\n\n\
                    Durable markdown body written atomically via POST /api/docs.\n";
    let expected_sha256: String = Sha256::digest(markdown.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();

    let expected_grounds = vec![
        GroundRef::File {
            path: "docs/release/sample-plan.toml".into(),
            line_range: Some(LineRange { start: 1, end: 42 }),
        },
        GroundRef::EntityRef {
            kind: EntityKind::Story,
            id: "story-plugins".into(),
        },
        GroundRef::Commit {
            repo: "sample-repo".into(),
            sha: "0123456789".into(),
        },
    ];

    let created: ApiEnvelope<DocContentView> = send_json(
        &app,
        Method::POST,
        "/api/docs",
        &RegisterDocRequest {
            project_id: ProjectId::new("pioneer"),
            id: Some(DocId::new("doc-pluginsv2")),
            target: DocTarget::Component(ComponentId::new("plugins")),
            kind: DocKind::Architecture,
            title: "Plugin System Architecture v2".into(),
            summary: "Durable v2 architecture doc for plugins".into(),
            location: DocLocation::File {
                path: "docs/arch/v2/plugins.md".into(),
                sha256: String::new(),
            },
            content_markdown: Some(markdown.to_owned()),
            grounds: expected_grounds.clone(),
            supersedes: Some(DocId::new("doc-plugins")),
            by: "core".into(),
        },
        StatusCode::CREATED,
    )
    .await;

    // 1. File written on disk (including newly created parent directory) with exact contents.
    let written_path = project_dir.join("docs/arch/v2/plugins.md");
    assert!(written_path.is_file());
    assert_eq!(fs::read_to_string(&written_path).unwrap(), markdown);

    // 2. Real lowercase hex sha256 computed and stored in DocLocation::File.
    assert_eq!(
        created.data.doc.location,
        DocLocation::File {
            path: "docs/arch/v2/plugins.md".into(),
            sha256: expected_sha256.clone(),
        }
    );
    assert_eq!(created.data.content_markdown.as_deref(), Some(markdown));
    assert_eq!(created.data.doc.version.grounds, expected_grounds);
    assert_eq!(created.data.doc.version.status, VersionStatus::Active);

    // 3. GET /api/docs/{id} returns content_markdown + grounds + sha256.
    let fetched =
        get_json::<DocContentView>(&app, "/api/docs/doc-pluginsv2?project=pioneer").await;
    assert_eq!(fetched.data.content_markdown.as_deref(), Some(markdown));
    assert_eq!(fetched.data.doc.version.grounds, expected_grounds);
    assert_eq!(
        fetched.data.doc.location,
        DocLocation::File {
            path: "docs/arch/v2/plugins.md".into(),
            sha256: expected_sha256,
        }
    );

    // 4. Previous architecture doc marked Superseded and points to new doc.
    let old_doc =
        get_json::<DocContentView>(&app, "/api/docs/doc-plugins?project=pioneer").await;
    assert_eq!(old_doc.data.doc.version.status, VersionStatus::Superseded);
    assert_eq!(
        old_doc.data.superseded_by,
        Some(DocId::new("doc-pluginsv2"))
    );

    // 5. Component("plugins").arch_doc_id advanced atomically to the new doc.
    let comp_plugins =
        get_json::<ComponentView>(&app, "/api/components/plugins?project=pioneer").await;
    assert_eq!(
        comp_plugins.data.component.arch_doc_id,
        Some(DocId::new("doc-pluginsv2"))
    );
    assert_eq!(
        comp_plugins.data.arch_doc.as_ref().map(|d| d.id.as_str()),
        Some("doc-pluginsv2")
    );

    // 6. Verify event log contains Grounds edge for EntityRef and updated Component Node.
    let log = EventLog::open(&project_dir).unwrap();
    let all_events = log.read_all().unwrap();
    assert_eq!(all_events.len() as u64, initial_seq + 5); // Doc Node + AttachedTo + Supersedes + Grounds(EntityRef) + Component Node
    assert!(all_events.iter().any(|ev| matches!(
        &ev.payload,
        EventPayload::Edge { src, relation: Relation::Grounds, dst, .. }
        if src == "doc-pluginsv2" && dst == "story-plugins"
    )));
    assert!(all_events.iter().any(|ev| matches!(
        &ev.payload,
        EventPayload::Node { id, kind: EntityKind::Component, data, .. }
        if id == "plugins" && data["arch_doc_id"] == "doc-pluginsv2"
    )));

    // 7. Snapshot every endpoint, delete index.sqlite, rebuild from seq 0 -> byte-for-byte identical!
    let mut endpoints: Vec<String> = V1_ENDPOINTS.iter().map(|s| (*s).to_owned()).collect();
    endpoints.push("/api/docs/doc-pluginsv2?project=pioneer".into());

    let mut before_replay = BTreeMap::new();
    for uri in &endpoints {
        let (status, bytes) = get_bytes(&app, uri).await;
        assert_eq!(status, StatusCode::OK, "before-replay GET {uri} failed");
        before_replay.insert(uri.clone(), bytes);
    }

    let final_seq = log.last_seq().unwrap();
    drop(app);
    drop(state);
    for suffix in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let p = project_dir.join(suffix);
        if p.exists() {
            fs::remove_file(p).unwrap();
        }
    }

    let (rebuilt_state, rebuild_reports) = HubState::open_with_options(
        &data_dir,
        PROJECTION_SCHEMA_VERSION,
        live_cfg,
        clock,
    )
    .unwrap();
    assert!(rebuild_reports["pioneer"].rebuilt_from_scratch);
    assert_eq!(rebuild_reports["pioneer"].last_applied_seq, final_seq);

    let rebuilt_app = router(rebuilt_state);
    for uri in &endpoints {
        let (status, bytes) = get_bytes(&rebuilt_app, uri).await;
        assert_eq!(status, StatusCode::OK, "after-replay GET {uri} failed");
        assert_eq!(
            bytes, before_replay[uri],
            "response for {uri} diverged after deleting index.sqlite and replaying from seq 0"
        );
    }
}

#[tokio::test]
async fn register_doc_rejects_path_traversal_and_validation_failures_before_writing_files() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let live_cfg = setup_mock_live_env(&dir.path().join("live"));
    let clock = Arc::new(FixedClock(FIXED_TS.into()));

    seed_pioneer_0_1_0(&data_dir).unwrap();
    let (state, _) = HubState::open_with_options(
        &data_dir,
        PROJECTION_SCHEMA_VERSION,
        live_cfg,
        clock,
    )
    .unwrap();
    let app = router(state);

    let project_dir = data_dir.join("projects/pioneer");
    let log_file = project_dir.join("events-0001.jsonl");
    let before_content = fs::read_to_string(&log_file).unwrap();
    let before_lines = count_jsonl_lines(&log_file);

    // 1. Path traversal `../escape.md`, absolute path, empty path -> HTTP 400, writes nothing.
    let escape_target = data_dir.join("projects/escape.md");
    let abs_target = dir.path().join("abs-escape.md");
    let bad_paths = [
        "../escape.md",
        "docs/../../escape.md",
        abs_target.to_str().unwrap(),
        "",
        "   ",
        ".",
    ];
    for (idx, bad_path) in bad_paths.iter().enumerate() {
        let (status, bytes) = send_json_bytes(
            &app,
            Method::POST,
            "/api/docs",
            &RegisterDocRequest {
                project_id: ProjectId::new("pioneer"),
                id: Some(DocId::new(format!("doc-bad{idx}"))),
                target: DocTarget::Component(ComponentId::new("plugins")),
                kind: DocKind::Architecture,
                title: format!("Bad path {idx}"),
                summary: String::new(),
                location: DocLocation::File {
                    path: (*bad_path).to_owned(),
                    sha256: String::new(),
                },
                content_markdown: Some("# Should never be written\n".into()),
                grounds: vec![],
                supersedes: None,
                by: "core".into(),
            },
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "expected HTTP 400 for path '{bad_path}', got {status}: {}",
            String::from_utf8_lossy(&bytes)
        );
    }
    assert!(!escape_target.exists());
    assert!(!abs_target.exists());

    // 2. DataSet::validate() failure (second active Plan on Story without supersedes)
    //    must reject BEFORE writing the valid relative file on disk!
    let never_written = project_dir.join("docs/plans/never-written.md");
    let (status, bytes) = send_json_bytes(
        &app,
        Method::POST,
        "/api/docs",
        &RegisterDocRequest {
            project_id: ProjectId::new("pioneer"),
            id: Some(DocId::new("doc-conflictfile")),
            target: DocTarget::Story(StoryId::new("story-plugins")),
            kind: DocKind::Plan,
            title: "Conflicting file plan".into(),
            summary: String::new(),
            location: DocLocation::File {
                path: "docs/plans/never-written.md".into(),
                sha256: String::new(),
            },
            content_markdown: Some("# Must not be written when validation fails\n".into()),
            grounds: vec![],
            supersedes: None,
            by: "core".into(),
        },
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let err_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(err_json["code"], "validation_error");
    assert_eq!(
        err_json["validation_errors"][0]["code"],
        "multiple_active_story_plans"
    );
    assert!(
        !never_written.exists(),
        "file must not be written when DataSet::validate() fails"
    );

    // Zero events appended!
    assert_eq!(count_jsonl_lines(&log_file), before_lines);
    assert_eq!(fs::read_to_string(&log_file).unwrap(), before_content);
}

#[tokio::test]
async fn patch_story_and_task_text_fields_persist_through_log_projection_and_full_replay() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let live_cfg = setup_mock_live_env(&dir.path().join("live"));
    let clock = Arc::new(FixedClock(FIXED_TS.into()));

    seed_pioneer_0_1_0(&data_dir).unwrap();
    let (state, _) = HubState::open_with_options(
        &data_dir,
        PROJECTION_SCHEMA_VERSION,
        live_cfg.clone(),
        clock.clone(),
    )
    .unwrap();
    let app = router(state.clone());

    let project_dir = data_dir.join("projects/pioneer");
    let log_file = project_dir.join("events-0001.jsonl");
    let before_lines = count_jsonl_lines(&log_file);

    // 1. Empty/whitespace-only title rejected with HTTP 400 and appends zero events.
    let (status, _) = send_json_bytes(
        &app,
        Method::PATCH,
        "/api/stories/story-plugins",
        &serde_json::json!({
            "project_id": "pioneer",
            "title": "   ",
            "by": "owner"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let initial_story =
        get_json::<StoryView>(&app, "/api/stories/story-plugins?project=pioneer").await;
    let target_task_id = initial_story.data.tasks[0].id.clone();

    let (status, _) = send_json_bytes(
        &app,
        Method::PATCH,
        &format!("/api/tasks/{target_task_id}"),
        &serde_json::json!({
            "project_id": "pioneer",
            "title": "\t\n ",
            "by": "owner"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(count_jsonl_lines(&log_file), before_lines);

    // 2. PATCH story title, summary, and done_when (with surrounding whitespace trimmed).
    let patched_story: ApiEnvelope<StoryView> = send_json(
        &app,
        Method::PATCH,
        "/api/stories/story-plugins",
        &UpdateStoryRequest {
            epic_id:None, delivery_notes:None, test_steps:None,
            project_id: ProjectId::new("pioneer"),
            stage: None,
            title: Some("  Edited Plugin Story Title  ".into()),
            summary: Some("  Updated story summary text  ".into()),
            done_when: Some("  Updated story done_when criteria  ".into()),
            release_id: None,
            rank: None,
            depends_on: None,
            sort_order: None,
            blocked_reason: None,
            try_note: None,
            flag_name: None,
            by: "owner".into(),
        },
        StatusCode::OK,
    )
    .await;
    assert_eq!(patched_story.data.story.title, "Edited Plugin Story Title");
    assert_eq!(patched_story.data.story.summary, "Updated story summary text");
    assert_eq!(
        patched_story.data.story.done_when,
        "Updated story done_when criteria"
    );

    // 3. PATCH task title and description (with surrounding whitespace trimmed).
    let patched_task: ApiEnvelope<Task> = send_json(
        &app,
        Method::PATCH,
        &format!("/api/tasks/{target_task_id}"),
        &UpdateTaskRequest {
            #[cfg(feature = "task_edit")]
            expected_base: None,
            project_id: ProjectId::new("pioneer"),
            stage: None,
            title: Some("  Edited Task Title  ".into()),
            description: Some("  Updated task description text  ".into()),
            owner: None,
            blocked_reason: None,
            by: "owner".into(),
        },
        StatusCode::OK,
    )
    .await;
    assert_eq!(patched_task.data.title, "Edited Task Title");
    assert_eq!(
        patched_task.data.description,
        "Updated task description text"
    );

    // 4. Verify events appended to events-0001.jsonl (2 Node events: Story + Task).
    let log = EventLog::open(&project_dir).unwrap();
    let all_events = log.read_all().unwrap();
    assert_eq!(all_events.len(), before_lines + 2);
    assert!(all_events.iter().any(|ev| matches!(
        &ev.payload,
        EventPayload::Node { id, kind: EntityKind::Story, data, .. }
        if id == "story-plugins"
            && data["title"] == "Edited Plugin Story Title"
            && data["summary"] == "Updated story summary text"
            && data["done_when"] == "Updated story done_when criteria"
    )));
    assert!(all_events.iter().any(|ev| matches!(
        &ev.payload,
        EventPayload::Node { id, kind: EntityKind::Task, data, .. }
        if id == target_task_id.as_str()
            && data["title"] == "Edited Task Title"
            && data["description"] == "Updated task description text"
    )));

    // 5. Verify SQLite projection queries before full replay.
    let before_story =
        get_json::<StoryView>(&app, "/api/stories/story-plugins?project=pioneer").await;
    assert_eq!(before_story.data.story.title, "Edited Plugin Story Title");
    assert_eq!(before_story.data.story.summary, "Updated story summary text");
    assert_eq!(
        before_story.data.story.done_when,
        "Updated story done_when criteria"
    );
    let before_task = before_story
        .data
        .tasks
        .iter()
        .find(|t| t.id == target_task_id)
        .expect("updated task in StoryView");
    assert_eq!(before_task.title, "Edited Task Title");
    assert_eq!(before_task.description, "Updated task description text");

    // 6. Delete index.sqlite and rebuild completely from seq 0 -> full replay preserves all edits!
    let final_seq = log.last_seq().unwrap();
    drop(app);
    drop(state);
    for suffix in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let p = project_dir.join(suffix);
        if p.exists() {
            fs::remove_file(p).unwrap();
        }
    }

    let (rebuilt_state, rebuild_reports) = HubState::open_with_options(
        &data_dir,
        PROJECTION_SCHEMA_VERSION,
        live_cfg,
        clock,
    )
    .unwrap();
    assert!(rebuild_reports["pioneer"].rebuilt_from_scratch);
    assert_eq!(rebuild_reports["pioneer"].last_applied_seq, final_seq);

    let rebuilt_app = router(rebuilt_state);
    let replayed_story =
        get_json::<StoryView>(&rebuilt_app, "/api/stories/story-plugins?project=pioneer").await;
    assert_eq!(replayed_story.data.story.title, "Edited Plugin Story Title");
    assert_eq!(replayed_story.data.story.summary, "Updated story summary text");
    assert_eq!(
        replayed_story.data.story.done_when,
        "Updated story done_when criteria"
    );
    let replayed_tasks = get_json::<Vec<Task>>(&rebuilt_app, "/api/tasks?project=pioneer").await;
    let replayed_task = replayed_tasks
        .data
        .iter()
        .find(|t| t.id == target_task_id)
        .expect("updated task in GET /api/tasks after replay");
    assert_eq!(replayed_task.title, "Edited Task Title");
    assert_eq!(replayed_task.description, "Updated task description text");
}

#[tokio::test]
async fn patch_story_ready_stage_depends_on_sort_order_and_cycle_rejection() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let project_dir = data_dir.join("projects/pioneer");
    let live_cfg = setup_mock_live_env(&dir.path().join("live"));
    let clock = Arc::new(FixedClock(FIXED_TS.into()));

    seed_pioneer_0_1_0(&data_dir).unwrap();
    let (state, _) = HubState::open_with_options(
        &data_dir,
        PROJECTION_SCHEMA_VERSION,
        live_cfg.clone(),
        clock.clone(),
    )
    .unwrap();
    let app = router(state.clone());

    let log_file = project_dir.join("events-0001.jsonl");
    let initial_lines = count_jsonl_lines(&log_file);

    // 1. PATCH story-bundle:
    //    - move stage to Ready
    //    - update sort_order to 77
    //    - update depends_on from [story-module, story-retry]
    //      to [story-module, story-naming] (1 removed, 1 added)
    let patched: ApiEnvelope<StoryView> = send_json(
        &app,
        Method::PATCH,
        "/api/stories/story-bundle",
        &UpdateStoryRequest {
            epic_id:None, delivery_notes:None, test_steps:None,
            project_id: ProjectId::new("pioneer"),
            stage: Some(StoryStage::Ready),
            title: None,
            summary: None,
            done_when: None,
            release_id: None,
            rank: None,
            depends_on: Some(vec![
                StoryId::new("story-module"),
                StoryId::new("story-naming"),
            ]),
            sort_order: Some(77),
            blocked_reason: None,
            try_note: None,
            flag_name: None,
            by: "owner".into(),
        },
        StatusCode::OK,
    )
    .await;
    assert_eq!(patched.data.story.stage, StoryStage::Ready);
    assert_eq!(patched.data.story.sort_order, 77);
    assert_eq!(
        patched.data.story.depends_on,
        vec![StoryId::new("story-module"), StoryId::new("story-naming"),]
    );

    // Query filtering by stage=ready returns the updated story
    let ready_stories =
        get_json::<Vec<Story>>(&app, "/api/stories?project=pioneer&stage=ready").await;
    assert_eq!(ready_stories.data.len(), 1);
    assert_eq!(ready_stories.data[0].id.as_str(), "story-bundle");

    // Verify exact events appended: 1 Node + 1 End(DependsOn) + 1 Edge(DependsOn) = 3 events
    let log = EventLog::open(&project_dir).unwrap();
    let all_events = log.read_all().unwrap();
    assert_eq!(all_events.len(), initial_lines + 3);
    assert!(all_events.iter().any(|ev| matches!(
        &ev.payload,
        EventPayload::Node { id, kind: EntityKind::Story, data, .. }
        if id == "story-bundle"
            && data["stage"] == "ready"
            && data["sort_order"] == 77
    )));
    assert!(all_events.iter().any(|ev| matches!(
        &ev.payload,
        EventPayload::End { src, relation: Relation::DependsOn, dst }
        if src == "story-bundle" && dst == "story-retry"
    )));
    assert!(all_events.iter().any(|ev| matches!(
        &ev.payload,
        EventPayload::Edge { src, relation: Relation::DependsOn, dst, .. }
        if src == "story-bundle" && dst == "story-naming"
    )));

    let lines_after_valid = count_jsonl_lines(&log_file);
    let log_snapshot_before_invalid = fs::read_to_string(&log_file).unwrap();

    // 2. Cycle injection (story-module -> story-bundle -> story-module)
    //    must return HTTP 400 and leave the event log untouched.
    let (status, bytes) = send_json_bytes(
        &app,
        Method::PATCH,
        "/api/stories/story-module",
        &UpdateStoryRequest {
            epic_id:None, delivery_notes:None, test_steps:None,
            project_id: ProjectId::new("pioneer"),
            stage: None,
            title: None,
            summary: None,
            done_when: None,
            release_id: None,
            rank: None,
            depends_on: Some(vec![StoryId::new("story-bundle")]),
            sort_order: None,
            blocked_reason: None,
            try_note: None,
            flag_name: None,
            by: "owner".into(),
        },
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let err_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(err_json["code"], "validation_error");
    assert!(
        err_json["validation_errors"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|e| e["code"] == "cycle_detected")),
        "expected cycle_detected validation error: {err_json}"
    );
    assert_eq!(count_jsonl_lines(&log_file), lines_after_valid);

    // 3. Self-dependency cycle also rejected with HTTP 400
    let (status, bytes) = send_json_bytes(
        &app,
        Method::PATCH,
        "/api/stories/story-module",
        &UpdateStoryRequest {
            epic_id:None, delivery_notes:None, test_steps:None,
            project_id: ProjectId::new("pioneer"),
            stage: None,
            title: None,
            summary: None,
            done_when: None,
            release_id: None,
            rank: None,
            depends_on: Some(vec![StoryId::new("story-module")]),
            sort_order: None,
            blocked_reason: None,
            try_note: None,
            flag_name: None,
            by: "owner".into(),
        },
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let err_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(err_json["code"], "validation_error");

    // 4. Missing FK in depends_on also rejected with HTTP 400
    let (status, bytes) = send_json_bytes(
        &app,
        Method::PATCH,
        "/api/stories/story-module",
        &UpdateStoryRequest {
            epic_id:None, delivery_notes:None, test_steps:None,
            project_id: ProjectId::new("pioneer"),
            stage: None,
            title: None,
            summary: None,
            done_when: None,
            release_id: None,
            rank: None,
            depends_on: Some(vec![StoryId::new("story-missing")]),
            sort_order: None,
            blocked_reason: None,
            try_note: None,
            flag_name: None,
            by: "owner".into(),
        },
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let err_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(err_json["code"], "validation_error");
    assert_eq!(
        fs::read_to_string(&log_file).unwrap(),
        log_snapshot_before_invalid
    );

    // 5. Snapshot responses before delete-SQLite + full replay
    let (s1, before_stories_bytes) = get_bytes(&app, "/api/stories?project=pioneer").await;
    assert_eq!(s1, StatusCode::OK);
    let (s2, before_story_view_bytes) =
        get_bytes(&app, "/api/stories/story-bundle?project=pioneer").await;
    assert_eq!(s2, StatusCode::OK);

    let final_seq = log.last_seq().unwrap();
    drop(app);
    drop(state);
    for suffix in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let p = project_dir.join(suffix);
        if p.exists() {
            fs::remove_file(p).unwrap();
        }
    }

    let (rebuilt_state, rebuild_reports) = HubState::open_with_options(
        &data_dir,
        PROJECTION_SCHEMA_VERSION,
        live_cfg,
        clock,
    )
    .unwrap();
    assert!(rebuild_reports["pioneer"].rebuilt_from_scratch);
    assert_eq!(rebuild_reports["pioneer"].last_applied_seq, final_seq);

    let rebuilt_app = router(rebuilt_state);
    let (s3, after_stories_bytes) = get_bytes(&rebuilt_app, "/api/stories?project=pioneer").await;
    assert_eq!(s3, StatusCode::OK);
    let (s4, after_story_view_bytes) =
        get_bytes(&rebuilt_app, "/api/stories/story-bundle?project=pioneer").await;
    assert_eq!(s4, StatusCode::OK);

    // Byte-for-byte identical after delete-SQLite + full replay!
    assert_eq!(before_stories_bytes, after_stories_bytes);
    assert_eq!(before_story_view_bytes, after_story_view_bytes);

    let replayed_view: ApiEnvelope<StoryView> =
        serde_json::from_slice(&after_story_view_bytes).unwrap();
    assert_eq!(replayed_view.data.story.stage, StoryStage::Ready);
    assert_eq!(replayed_view.data.story.sort_order, 77);
    assert_eq!(
        replayed_view.data.story.depends_on,
        vec![StoryId::new("story-module"), StoryId::new("story-naming"),]
    );
}

#[tokio::test]
async fn project_creation_is_gated_isolated_and_replayable() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let live = setup_mock_live_env(&dir.path().join("live"));
    seed_pioneer_0_1_0(&data).unwrap();
    let (mut state, _) = HubState::open(&data, live.clone()).unwrap();
    let body = serde_json::json!({
        "slug":"studio", "name":"Studio", "description":"Production", "by":"owner",
        "releases":[{"id":"launch","name":"Launch","project_id":"studio"}],
        "epics":[{"id":"articles","slug":"articles","title":"Articles","project_id":"studio"}],
        "components":[{"id":"writing","slug":"writing","name":"Writing","project_id":"studio"}]
    });
    let path = "/api/projects";
    let (code,_) = send_json_bytes(&router(state.clone()), Method::POST, path, &body).await;
    assert_eq!(code, StatusCode::METHOD_NOT_ALLOWED);
    let key = "x".repeat(32);
    state.enable_project_creation(key.clone()).unwrap();
    let app = router(state);
    let (code,_) = send_json_bytes(&app, Method::POST, path, &body).await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    let create = |data: &serde_json::Value| {
        app.clone().oneshot(Request::post(path)
            .header("idempotency-key","studio")
            .header(header::CONTENT_TYPE,"application/json")
            .header(header::AUTHORIZATION,format!("Bearer {key}"))
            .body(Body::from(data.to_string())).unwrap())
    };
    for bad in ["/slug", "/epics/0/project_id"] {
        let mut invalid = body.clone();
        *invalid.pointer_mut(bad).unwrap() = serde_json::json!("../bad");
        assert_eq!(create(&invalid).await.unwrap().status(),if cfg!(feature="project_setup"){StatusCode::UNPROCESSABLE_ENTITY}else{StatusCode::BAD_REQUEST});
        assert!(!data.join("projects/studio").exists());
    }
    let (first, second) = tokio::join!(create(&body),create(&body));
    let mut statuses = [first.unwrap().status(),second.unwrap().status()];
    statuses.sort();
    assert_eq!(statuses,[StatusCode::OK,StatusCode::CREATED]);
    let mut conflict = body.clone();
    conflict["name"] = serde_json::json!("Other");
    assert_eq!(create(&conflict).await.unwrap().status(), StatusCode::CONFLICT);
    let list: ApiEnvelope<Vec<Project>> = get_json(&app,path).await;
    assert_eq!(list.data.len(),2);
    #[cfg(feature = "deep_links")]
    {
        // Same local story ID in two projects. Each response must expand only
        // the requested project's tasks, even when their parent IDs collide.
        let sid = "story-plugins";
        let story = serde_json::json!({"id":sid,"title":"Studio copy","project_id":"studio",
            "component_ids":["writing"],"goal":"Edit","done_when":"Edited","epic_id":"articles","release_id":"launch","kind":"feature","rank":"should","by":"owner"});
        let (code, bytes) = send_json_bytes(&app, Method::POST, "/api/stories", &story).await;
        assert_eq!(code, StatusCode::CREATED, "{}", String::from_utf8_lossy(&bytes));
        let task = serde_json::json!({"id":"task-studio","project_id":"studio","story_id":sid,
            "title":"Editorial task","done_when":"Edited","kind":"work","by":"owner"});
        assert_eq!(send_json_bytes(&app, Method::POST, "/api/tasks", &task).await.0, StatusCode::CREATED);
        for project in ["studio", "pioneer"] {
            let url = format!("/api/stories/{sid}?project={project}");
            let view = get_json::<StoryView>(&app, &url).await.data;
            assert_eq!(view.story.project_id.as_str(), project);
            assert!(view.tasks.iter().all(|t| t.project_id.as_str() == project));
            assert_eq!(view.tasks.iter().any(|t| t.id.as_str() == "task-studio"), project == "studio");
        }
    }
    drop(app);
    let reopened = router(HubState::open(&data,live).unwrap().0);
    let epics: ApiEnvelope<Vec<EpicView>> = get_json(&reopened,"/api/epics?project=studio").await;
    assert_eq!(epics.data.len(),1);
    #[cfg(not(feature = "deep_links"))]
    assert_eq!(count_jsonl_lines(&data.join("projects/studio/events-0001.jsonl")),4);
}

#[tokio::test]
async fn epic_split_is_opt_in_and_replays_without_partial_moves() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("data");
    seed_pioneer_0_1_0(&root).unwrap();
    let live = setup_mock_live_env(&dir.path().join("live"));
    let open = |version| {
        let (mut state, _) = HubState::open_with_options(
            &root, version, live.clone(), Arc::new(FixedClock(FIXED_TS.into())),
        ).unwrap();
        state.enable_project_creation("k".repeat(32)).unwrap();
        router(state)
    };
    let app = open(PROJECTION_SCHEMA_VERSION);
    let log = root.join("projects/pioneer/events-0001.jsonl");
    let before = count_jsonl_lines(&log);
    let mut req = serde_json::json!({
        "project_id": "pioneer", "source": "epic-plugins", "slug": "hub",
        "title": "Pioneer Hub", "by": "test",
        "stories": ["story-plugins", "missing"]
    });
    let path = "/api/epics";
    let (status, _) = send_json_bytes(&app, Method::POST, path, &req).await;
    assert_eq!(count_jsonl_lines(&log), before);
    if !cfg!(feature = "epic-filter") {
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        return;
    }
    assert_eq!(status, StatusCode::FORBIDDEN);
    let submit = |data: &serde_json::Value| {
        app.clone().oneshot(Request::post(path)
            .header(header::CONTENT_TYPE,"application/json")
            .header(header::AUTHORIZATION,format!("Bearer {}", "k".repeat(32)))
            .body(Body::from(data.to_string())).unwrap())
    };
    assert_eq!(submit(&req).await.unwrap().status(),StatusCode::BAD_REQUEST);
    assert_eq!(count_jsonl_lines(&log),before);
    req["stories"] = serde_json::json!(["story-plugins"]);
    assert_eq!(submit(&req).await.unwrap().status(),StatusCode::CREATED);
    assert_eq!(submit(&req).await.unwrap().status(),StatusCode::BAD_REQUEST);
    assert_eq!(count_jsonl_lines(&log), before + 4);
    drop(app);
    let replay = open(PROJECTION_SCHEMA_VERSION + 1);
    let view: ApiEnvelope<StoryView> = get_json(&replay, "/api/stories/story-plugins?project=pioneer").await;
    assert_eq!(view.data.story.epic_id.as_str(), "epic-hub");
}

#[tokio::test]
async fn review_gate_checks_every_entry_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let live = setup_mock_live_env(&dir.path().join("live"));
    seed_pioneer_0_1_0(&data).unwrap();
    let app = router(HubState::open(&data, live).unwrap().0);
    let path = "/api/stories/story-plugins";
    let log = data.join("projects/pioneer/events-0001.jsonl");
    for origin in [
        "proposed",
        "ready",
        "approved",
        "building",
        "review",
        "ready_for_prod",
        "done",
    ] {
        let body = serde_json::json!({"project_id":"pioneer","by":"fixture","stage":origin});
        assert_eq!(
            send_json_bytes(&app, Method::PATCH, path, &body).await.0,
            StatusCode::OK
        );
        let before = std::fs::read(&log).unwrap();
        let attempt = serde_json::json!({"project_id":"pioneer","by":"fixture","stage":"on_test","title":"must not partially apply"});
        let (code, response) = send_json_bytes(&app, Method::PATCH, path, &attempt).await;
        if cfg!(feature = "skeptic_gate") {
            assert_eq!(code, StatusCode::BAD_REQUEST);
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&response).unwrap()["code"],
                "skeptic_review_required"
            );
            assert_eq!(std::fs::read(&log).unwrap(), before);
        } else {
            assert_eq!(code, StatusCode::OK);
        }
    }
}

#[tokio::test]
async fn component_setup_is_authorized_atomic_and_preserves_story_identity() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("data");
    seed_pioneer_0_1_0(&root).unwrap();
    let live = setup_mock_live_env(&dir.path().join("live"));
    let open = |version| {
        let (mut state, _) = HubState::open_with_options(
            &root,
            version,
            live.clone(),
            Arc::new(FixedClock(FIXED_TS.into())),
        )
        .unwrap();
        state.enable_project_creation("k".repeat(32)).unwrap();
        router(state)
    };
    let app = open(PROJECTION_SCHEMA_VERSION);
    let path = "/api/components";
    let log = root.join("projects/pioneer/events-0001.jsonl");
    let before = std::fs::read(&log).unwrap();
    let req = serde_json::json!({"project_id":"pioneer","slug":"hub","name":"Hub","by":"manager",
        "stories":["story-plugins"],"replace_component_id":"core"});
    let denied = send_json_bytes(&app, Method::POST, path, &req).await.0;
    if !cfg!(feature = "component_setup") {
        assert_eq!(denied, StatusCode::METHOD_NOT_ALLOWED);
        return;
    }
    assert_eq!(denied, StatusCode::FORBIDDEN);
    let submit = |data: &serde_json::Value| {
        app.clone().oneshot(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {}", "k".repeat(32)))
                .body(Body::from(data.to_string()))
                .unwrap(),
        )
    };
    for (key, value) in [
        ("stories", serde_json::json!(["story-plugins", "missing"])),
        (
            "stories",
            serde_json::json!(["story-plugins", "story-plugins"]),
        ),
        ("slug", serde_json::json!("../bad")),
        ("replace_component_id", serde_json::json!("other")),
    ] {
        let mut invalid = req.clone();
        invalid[key] = value;
        assert_eq!(
            submit(&invalid).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(std::fs::read(&log).unwrap(), before);
    }
    let url = "/api/stories/story-plugins?project=pioneer";
    let mut expected = get_json::<StoryView>(&app, url).await.data.story;
    expected.component_ids = vec![ComponentId::new("plugins"), ComponentId::new("hub")];
    assert_eq!(submit(&req).await.unwrap().status(), StatusCode::CREATED);
    let written = std::fs::read(&log).unwrap();
    assert_eq!(submit(&req).await.unwrap().status(), StatusCode::CONFLICT);
    assert_eq!(std::fs::read(&log).unwrap(), written);
    assert_eq!(get_json::<StoryView>(&app, url).await.data.story, expected);
    drop(app);
    let replay = open(PROJECTION_SCHEMA_VERSION + 1);
    assert_eq!(
        get_json::<StoryView>(&replay, url).await.data.story,
        expected
    );
    let view = get_json::<ComponentView>(&replay, "/api/components/hub?project=pioneer").await;
    assert_eq!(view.data.stories, vec![expected]);
}

#[tokio::test]
async fn release_setup_requires_authorization_and_survives_replay() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("data");
    seed_pioneer_0_1_0(&root).unwrap();
    let live = setup_mock_live_env(&dir.path().join("live"));
    let open = |version| {
        let (mut state, _) = HubState::open_with_options(
            &root,
            version,
            live.clone(),
            Arc::new(FixedClock(FIXED_TS.into())),
        )
        .unwrap();
        state.enable_project_creation("k".repeat(32)).unwrap();
        router(state)
    };
    let app = open(PROJECTION_SCHEMA_VERSION);
    let path = "/api/releases";
    let log = root.join("projects/pioneer/events-0001.jsonl");
    let before = std::fs::read(&log).unwrap();
    let req = serde_json::json!({"project_id":"pioneer","id":"0.2.0","name":"0.2.0","by":"manager"});
    let denied = send_json_bytes(&app, Method::POST, path, &req).await.0;
    if !cfg!(feature = "release_setup") {
        assert_eq!(denied, StatusCode::METHOD_NOT_ALLOWED);
        return;
    }
    assert_eq!(denied, StatusCode::FORBIDDEN);
    let submit = |data: &serde_json::Value| {
        app.clone().oneshot(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {}", "k".repeat(32)))
                .body(Body::from(data.to_string()))
                .unwrap(),
        )
    };
    for invalid in ["", "../x", ".2", "1..2", "a/b"] {
        let mut bad = req.clone();
        bad["id"] = invalid.into();
        assert_eq!(submit(&bad).await.unwrap().status(), StatusCode::BAD_REQUEST);
    }
    assert_eq!(std::fs::read(&log).unwrap(), before);
    assert_eq!(submit(&req).await.unwrap().status(), StatusCode::CREATED);
    let after = std::fs::read(&log).unwrap();
    assert_eq!(submit(&req).await.unwrap().status(), StatusCode::CONFLICT);
    assert_eq!(std::fs::read(&log).unwrap(), after);
    drop(app);
    let reopened = open(PROJECTION_SCHEMA_VERSION + 1);
    let view = get_json::<ReleaseView>(&reopened, "/api/releases/0.2.0?project=pioneer").await;
    assert_eq!(view.data.release.name, "0.2.0");
}

#[tokio::test]
async fn task_owner_null_clear_requires_task_edit() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    seed_pioneer_0_1_0(&data_dir).unwrap();
    let (state, _) = HubState::open_with_options(
        &data_dir,
        PROJECTION_SCHEMA_VERSION,
        setup_mock_live_env(&dir.path().join("live")),
        Arc::new(FixedClock(FIXED_TS.into())),
    )
    .unwrap();
    let app = router(state);
    let tasks = get_json::<Vec<Task>>(&app, "/api/tasks?project=pioneer").await;
    let path = format!("/api/tasks/{}", tasks.data[0].id);
    let cases = [
        (serde_json::json!({"owner": "alice"}), Some("alice")),
        (serde_json::json!({"title": "Only title changed"}), Some("alice")),
        (
            serde_json::json!({"owner": null}),
            if cfg!(feature = "task_edit") { None } else { Some("alice") },
        ),
        (serde_json::json!({"owner": "bob"}), Some("bob")),
        (serde_json::json!({"owner": ""}), None),
    ];
    for (mut body, expected) in cases {
        body["project_id"] = "pioneer".into();
        body["by"] = "owner".into();
        let result: ApiEnvelope<Task> =
            send_json(&app, Method::PATCH, &path, &body, StatusCode::OK).await;
        assert_eq!(result.data.owner.as_deref(), expected);
    }
}

#[cfg(feature = "task_edit")]
#[tokio::test]
async fn task_edit_merges_only_submitted_fields_and_replays_without_lost_updates() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let live = setup_mock_live_env(&dir.path().join("live"));
    let clock = Arc::new(FixedClock(FIXED_TS.into()));
    seed_pioneer_0_1_0(&data_dir).unwrap();
    let (state, _) = HubState::open_with_options(
        &data_dir, PROJECTION_SCHEMA_VERSION, live.clone(), clock.clone(),
    ).unwrap();
    let app = router(state);
    let uri = "/api/tasks?project=pioneer";
    let tasks = get_json::<Vec<Task>>(&app, uri).await;
    let before = &tasks.data[0];
    let path = format!("/api/tasks/{}", before.id);
    let other: ApiEnvelope<Task> = send_json(
        &app, Method::PATCH, &path,
        &json!({"project_id":"pioneer","by":"another-agent","stage":"review","owner":"other"}),
        StatusCode::OK,
    ).await;
    let body = json!({
        "project_id":"pioneer","by":"owner","title":"Renamed without changing progress",
        "expected_base":{"title":before.title}
    });
    let saved: ApiEnvelope<Task> =
        send_json(&app, Method::PATCH, &path, &body, StatusCode::OK).await;
    let mut expected = other.data;
    expected.title = "Renamed without changing progress".to_owned();
    assert_eq!(saved.data, expected);

    let project = data_dir.join("projects/pioneer");
    let log_file = project.join("events-0001.jsonl");
    let written = fs::read(&log_file).unwrap();
    for (attempt, status) in [
        (body, StatusCode::CONFLICT),
        (json!({"project_id":"pioneer","owner":null,"expected_base":{"owner":"stale"}}), StatusCode::CONFLICT),
        (json!({"project_id":"pioneer","title":"x","expected_base":{}}), StatusCode::BAD_REQUEST),
        (json!({"project_id":"pioneer","owner":null,"expected_base":{"owner":"other","title":"x"}}), StatusCode::BAD_REQUEST),
        (json!({"project_id":"pioneer","stage":"done","owner":null,"expected_base":{"owner":"other"}}), StatusCode::BAD_REQUEST),
    ] {
        let (actual, bytes) = send_json_bytes(&app, Method::PATCH, &path, &attempt).await;
        assert_eq!(actual, status);
        if status == StatusCode::CONFLICT {
            assert_eq!(serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["code"], "task_edit_conflict");
        }
        assert_eq!(fs::read(&log_file).unwrap(), written);
    }
    let cleared: ApiEnvelope<Task> = send_json(
        &app, Method::PATCH, &path,
        &json!({"project_id":"pioneer","by":"owner","owner":null,"blocked_reason":null,
            "expected_base":{"owner":"other","blocked_reason":before.blocked_reason}}),
        StatusCode::OK,
    ).await;
    expected.owner = None;
    expected.blocked_reason = None;
    assert_eq!(cleared.data, expected);
    drop(app);
    for name in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let p = project.join(name);
        if p.exists() {
            fs::remove_file(p).unwrap();
        }
    }
    let (rebuilt, _) =
        HubState::open_with_options(&data_dir, PROJECTION_SCHEMA_VERSION, live, clock).unwrap();
    let replay = get_json::<Vec<Task>>(&router(rebuilt), uri).await;
    assert_eq!(replay.data.iter().find(|t| t.id == expected.id), Some(&expected));
}

#[path = "cases/archive.rs"]
mod archive;

#[cfg(feature = "skeptic_gate")]
#[tokio::test]
async fn on_test_requires_independent_review_and_replays_the_receipt() {
    check_stage_receipts(false).await;
}

#[cfg(feature="hub_workflow_clarity")]
#[tokio::test]
async fn workflow_preserves_review_gate_and_protects_outcomes() {
    check_stage_receipts(true).await;
}

#[cfg(feature="skeptic_gate")]
async fn check_stage_receipts(clarity:bool) {
    use serde_json::{Value, json};
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let live = setup_mock_live_env(&dir.path().join("live"));
    seed_pioneer_0_1_0(&data).unwrap();
    let project = data.join("projects/pioneer");
    let log = project.join("events-0001.jsonl");
    let open = || {
        let state = HubState::open(&data,live.clone()).unwrap().0;
        #[cfg(feature="hub_workflow_clarity")]
        let state = if clarity {
            let mut enabled=state;
            enabled.enable_workflow(None).unwrap();
            enabled
        } else { state };
        router(state)
    };
    let app = open();
    let id = "story-plugins";
    let path = format!("/api/stories/{id}");
    if clarity {
        let before=fs::read(&log).unwrap();
        for field in ["goal","summary","try_note","delivery_notes","test_steps"] {
            let body=json!({"project_id":"pioneer","by":"fixture",(field):field});
            let (code,_)=send_json_bytes(&app,Method::PATCH,&path,&body).await;
            assert_eq!(code,StatusCode::OK);
        }
        assert_ne!(fs::read(&log).unwrap(),before);
    }
    let reviewers = ["qa-reviewer", "peer-reviewer"];
    for reviewer in reviewers {
        let review = json!({"project_id":"pioneer","by":"fixture","stage":"review"});
        assert_eq!(send_json_bytes(&app, Method::PATCH, &path, &review).await.0, StatusCode::OK);
        let (status, bytes) = get_bytes(&app, &format!("{path}/review?project=pioneer")).await;
        assert_eq!(status, StatusCode::OK);
        let context: Value = serde_json::from_slice(&bytes).unwrap();
        let design = &context["designs"][0];
        let patch = json!({
            "project_id":"pioneer", "stage":"on_test", "by":"fixture",
            "skeptic_review":{
                "independent_review":true, "intent_preserved":true, "deviations_justified":true,
                "evidence":{
                    "project_id":"pioneer", "story_id":id, "story_revision":context["story_revision"],
                    "skeptic":reviewer, "implementer":"fixture-builder", "verdict":"PASS",
                    "reference":format!("fixture-{reviewer}"), "delivery_revision":"fixture-build",
                    "design_doc_id":design["id"], "design_revision":design["sha256"],
                    "no_deviations":true, "deviations":[]
                }
            }
        });
        let before = fs::read(&log).unwrap();
        for (field, bad) in [
            ("skeptic", "   "),
            ("implementer", reviewer),
            ("verdict", "BLOCK"),
            ("story_revision", "stale"),
            ("design_revision", "stale"),
        ] {
            let mut invalid = patch.clone();
            invalid["skeptic_review"]["evidence"][field] = json!(bad);
            let (code, body) = send_json_bytes(&app, Method::PATCH, &path, &invalid).await;
            assert_eq!(code, StatusCode::BAD_REQUEST, "{field}");
            assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["code"], "skeptic_review_required");
            assert_eq!(fs::read(&log).unwrap(), before);
        }
        let (code, body) = send_json_bytes(&app, Method::PATCH, &path, &patch).await;
        assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    }
    drop(app);
    for file in ["index.sqlite", "index.sqlite-shm", "index.sqlite-wal"] {
        let path = project.join(file);
        if path.exists() {
            fs::remove_file(path).unwrap();
        }
    }
    let app = open();
    let result: ApiEnvelope<StoryView> = get_json(&app, &format!("{path}?project=pioneer")).await;
    assert_eq!(result.data.story.stage, StoryStage::OnTest);
    let receipts = result.data.story.extra["review_receipts"].as_array().unwrap();
    assert_eq!(receipts.len(), reviewers.len());
    for (receipt, reviewer) in receipts.iter().zip(reviewers) {
        assert_eq!(receipt["attestation"]["evidence"]["skeptic"], reviewer);
        assert_eq!(receipt["verified"], false);
    }
}

#[tokio::test]
async fn release_patch_is_scoped_authorized_and_replays_in_order() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("data");
    seed_pioneer_0_1_0(&root).unwrap();
    let live = setup_mock_live_env(&dir.path().join("live"));
    let open = |enabled: bool| {
        let (mut state, _) = HubState::open_with_options(
            &root,
            PROJECTION_SCHEMA_VERSION,
            live.clone(),
            Arc::new(FixedClock(FIXED_TS.into())),
        )
        .unwrap();
        if enabled {
            state.enable_project_creation("k".repeat(32)).unwrap();
        }
        router(state)
    };
    let path = "/api/releases/0.1.1";
    let list = "/api/releases?project=pioneer";
    let patch = json!({"project_id":"pioneer","name":"Preview","theme":"Testing","sort_order":-1,"by":"manager"});
    let project = root.join("projects/pioneer");
    let log = project.join("events-0001.jsonl");
    let before = fs::read(&log).unwrap();
    assert_eq!(
        send_json_bytes(&open(false), Method::PATCH, path, &patch)
            .await
            .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    let app = open(true);
    let denied = send_json_bytes(&app, Method::PATCH, path, &patch).await.0;
    if !cfg!(feature = "release_setup") {
        assert_eq!(denied, StatusCode::METHOD_NOT_ALLOWED);
        return;
    }
    assert_eq!(denied, StatusCode::FORBIDDEN);
    let send = |url: &str, data: &serde_json::Value, key: &str, foreign: bool| {
        let mut req = Request::patch(url)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {key}"));
        if foreign {
            req = req.header(header::ORIGIN, "https://example.org");
        }
        app.clone()
            .oneshot(req.body(Body::from(data.to_string())).unwrap())
    };
    let key = &"k".repeat(32);
    assert_eq!(
        send(path, &patch, "wrong", false).await.unwrap().status(),
        403
    );
    assert_eq!(send(path, &patch, key, true).await.unwrap().status(), 403);
    assert_eq!(
        send("/api/releases/missing", &patch, key, false)
            .await
            .unwrap()
            .status(),
        404
    );
    for (field, value, code) in [
        ("project_id", "missing", 404),
        ("by", " ", 400),
        ("name", " ", 400),
        ("gates", "x", 400),
    ] {
        let mut bad = patch.clone();
        bad[field] = value.into();
        assert_eq!(send(path, &bad, key, false).await.unwrap().status(), code);
    }
    let empty = json!({"project_id":"pioneer","by":"manager"});
    assert_eq!(send(path, &empty, key, false).await.unwrap().status(), 400);
    assert_eq!(fs::read(&log).unwrap(), before);
    let mut expected = get_json::<ReleaseView>(&app, "/api/releases/0.1.1?project=pioneer")
        .await
        .data
        .release;
    expected.name = "Preview".into();
    expected.theme = "Testing".into();
    expected.sort_order = -1;
    let res = send(path, &patch, key, false).await.unwrap();
    assert_eq!(res.status(), 200);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["data"],
        json!(expected)
    );
    let after = fs::read(&log).unwrap();
    assert_eq!(send(path, &patch, key, false).await.unwrap().status(), 400);
    let duplicate = json!({"project_id":"pioneer","by":"manager","name":" PREVIEW "});
    assert_eq!(
        send("/api/releases/0.1.0", &duplicate, key, false)
            .await
            .unwrap()
            .status(),
        409
    );
    assert_eq!(fs::read(&log).unwrap(), after);
    let updated = get_json::<Vec<ReleaseView>>(&app, list).await.data;
    assert_eq!(updated[0].release, expected);
    drop(app);
    for file in ["index.sqlite", "index.sqlite-shm", "index.sqlite-wal"] {
        let file = project.join(file);
        if file.exists() {
            fs::remove_file(file).unwrap();
        }
    }
    let replay = get_json::<Vec<ReleaseView>>(&open(true), list).await.data;
    assert_eq!(json!(updated), json!(replay));
    assert_eq!(fs::read(log).unwrap(), after);
}

#[path = "cases/origin.rs"]
mod origin;
#[path = "cases/embedded.rs"]
mod embedded;
#[cfg(feature = "release_completion")]
#[tokio::test]
async fn complete_reopen_and_move_epic_after_replay() {
    use serde_json::{Value, json};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    seed_pioneer_0_1_0(&root).unwrap();
    let live = setup_mock_live_env(&tmp.path().join("live"));
    let open = || router(HubState::open(&root, live.clone()).unwrap().0);
    let app = open();
    let project = root.join("projects/pioneer");
    let story = "/api/stories/story-plugins";
    let patch = |id: &str| json!({"project_id":"pioneer","by":"test","epic_id":id});
    for id in ["missing", "foreign/epic"] {
        assert_eq!(
            send_json_bytes(&app, Method::PATCH, story, &patch(id))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        send_json_bytes(&app, Method::PATCH, story, &patch("epic-storage"))
            .await
            .0,
        StatusCode::OK
    );
    let status = |complete: bool, host: &str, origin: Option<&str>| {
        let mut b = Request::post("/api/releases/0.1.0/status")
            .header("host", host)
            .header("content-type", "application/json")
            .extension(axum::extract::ConnectInfo(
                "127.0.0.1:45678".parse::<std::net::SocketAddr>().unwrap(),
            ));
        if let Some(v) = origin {
            b = b.header("origin", v);
        }
        b.body(Body::from(
            json!({"project_id":"pioneer","by":"test","completed":complete}).to_string(),
        ))
        .unwrap()
    };
    let host = "127.0.0.1:8450";
    let log = project.join("events-0001.jsonl");
    let before = fs::read(&log).unwrap();
    for req in [
        status(true, "foreign:8450", None),
        status(true, host, Some("https://evil.example")),
    ] {
        assert_eq!(app.clone().oneshot(req).await.unwrap().status(), 403);
    }
    assert_eq!(fs::read(&log).unwrap(), before);
    for mime in [None, Some("text/plain"), Some("application/x-www-form-urlencoded")] {
        let mut req = status(true, host, None);
        req.headers_mut().remove(header::CONTENT_TYPE);
        if let Some(value) = mime {
            req.headers_mut().insert(header::CONTENT_TYPE, value.parse().unwrap());
        }
        assert_eq!(app.clone().oneshot(req).await.unwrap().status(), 415);
    }
    for mark in ['\u{061c}', '\u{200e}', '\u{202e}', '\u{2067}'] {
        let mut req = status(true, host, None);
        *req.body_mut() = Body::from(json!({
            "project_id":"pioneer","completed":true,"by":format!("test{mark}")
        }).to_string());
        assert_eq!(app.clone().oneshot(req).await.unwrap().status(), 400);
    }
    assert_eq!(fs::read(&log).unwrap(), before);
    async fn read(app: &Router, path: &str) -> Value {
        let (code, b) = get_bytes(app, path).await;
        assert_eq!(code, 200);
        serde_json::from_slice::<Value>(&b).unwrap()["data"].take()
    }
    let stories = read(&app, "/api/stories?project=pioneer").await;
    let list = "/api/releases?project=pioneer&include_archived=true";
    let original = read(&app, list).await;
    drop(app);
    for complete in [true, false] {
        let app = open();
        assert_eq!(
            app.clone()
                .oneshot(status(complete, host, None))
                .await
                .unwrap()
                .status(),
            200
        );
        let expected = read(&app, list).await;
        assert_eq!(expected != original, complete);
        drop(app);
        for suffix in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
            let f = project.join(suffix);
            if f.exists() {
                fs::remove_file(f).unwrap()
            }
        }
        let cold = open();
        assert_eq!(read(&cold, list).await, expected);
        assert_eq!(read(&cold, "/api/stories?project=pioneer").await, stories);
        assert_eq!(read(&cold, story).await["story"]["epic_id"], "epic-storage");
        assert!(fs::read(&log).unwrap().starts_with(&before));
    }
}
