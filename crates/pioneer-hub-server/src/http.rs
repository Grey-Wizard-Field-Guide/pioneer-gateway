//! Local-only HTTP/JSON API router serving all Pioneer Hub v1 read endpoints.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use chrono::SecondsFormat;
use pioneer_hub_contract::{
    ApiEnvelope, Asset, AssetKind, AssetQuery, ComponentId, ComponentQuery, ComponentView,
    CreateStoryRequest, CreateTaskRequest, DataSet, Decision, DecisionId, DecisionQuery,
    DecisionStatusFilter, Doc, DocContentView, DocId, DocKind, DocQuery, EntityKind, EpicId,
    EpicQuery, EpicView, EventRecord, HealthView, Project, ProjectId, ProjectQuery,
    Rank, RegisterDocRequest, ReleaseId, ReleaseQuery, ReleaseView, ResolveDecisionRequest,
    SCHEMA_VERSION, Story, StoryId, StoryKind, StoryQuery, StoryStage, StoryView, Task, TaskId,
    TaskKind, TaskQuery, TaskStage, Timestamp, UpdateStoryRequest, UpdateTaskRequest,
    VersionStatus,
};
use serde::Deserialize;
use tower_http::trace::TraceLayer;

use crate::error::ServerError;
use crate::event_log::EventLog;
use crate::live::{LiveProbeConfig, probe_live};
pub use crate::lock::{HubLockGuard, HubLockOwner};
use crate::mutations::{
    PendingFileWrite, build_create_story, build_create_task, build_register_doc,
    build_resolve_decision, build_update_story, build_update_task,
};
use crate::projection::{
    PROJECTION_SCHEMA_VERSION, ProjectionStore, SqliteProjectionStore, SyncReport,
    build_doc_content_view, build_story_view, merge_datasets, query_assets, query_components,
    query_decisions, query_docs, query_epics, query_projects, query_releases, query_stories,
    query_tasks, resolve_project_id, validate_dataset,
};

/// Injectable clock for generating `ApiEnvelope.generated_at` and `LiveState.probed_at`.
pub trait Clock: Send + Sync {
    fn now_rfc3339(&self) -> Timestamp;
}

/// Real wall-clock UTC timestamp generator.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_rfc3339(&self) -> Timestamp {
        chrono::Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
    }
}

/// Deterministic clock returning a fixed timestamp (for byte-for-byte replay tests).
#[derive(Debug, Clone)]
pub struct FixedClock(pub Timestamp);

impl Clock for FixedClock {
    fn now_rfc3339(&self) -> Timestamp {
        self.0.clone()
    }
}

struct ProjectHandle {
    #[cfg(feature="hub_workflow_clarity")]
    workflow: Vec<serde_json::Value>,
    #[cfg(feature="priority_ranking")]
    priorities: Option<priority::Cache>,
    project_dir: PathBuf,
    log: EventLog,
    projection: SqliteProjectionStore,
    dataset: DataSet,
}

/// Per-project container pairing a write-serialization mutex (guaranteeing
/// strictly sequential `seq` numbers under concurrent requests) with a read/write
/// guarded projection + cached dataset snapshot.
struct ProjectEntry {
    write_lock: Mutex<()>,
    inner: RwLock<ProjectHandle>,
}

/// Shared application state holding all per-project event logs, SQLite projections,
/// live probe configuration, clock, and exclusive dual-lock guard.
#[derive(Clone)]
pub struct HubState {
    data_dir: PathBuf,
    lock: Arc<HubLockGuard>,
    projection_schema_version: u32,
    live_config: LiveProbeConfig,
    clock: Arc<dyn Clock>,
    projects: Arc<RwLock<BTreeMap<String, Arc<ProjectEntry>>>>,
    #[cfg(feature="hub_workflow_clarity")]
    workflow: Option<Arc<workflow::Settings>>,
    #[cfg(feature="priority_ranking")]
    ranking: Option<Arc<priority::Config>>,
    creation_key: Option<Arc<String>>,
}

impl HubState {
    /// Open `data_dir`, acquire the exclusive dual-lock (`<root>/.hub.lock` + Unix dir-fd),
    /// discover projects under `<data_dir>/projects/<slug>`,
    /// synchronize each project's disposable `index.sqlite`, and validate its dataset.
    pub fn open(
        data_dir: impl Into<PathBuf>,
        live_config: LiveProbeConfig,
    ) -> Result<(Self, BTreeMap<String, SyncReport>), ServerError> {
        Self::open_with_options(
            data_dir,
            PROJECTION_SCHEMA_VERSION,
            live_config,
            Arc::new(SystemClock),
        )
    }

    /// Open with custom projection schema version and clock (for tests and upgrades),
    /// unconditionally acquiring the exclusive dual-lock for `data_dir`.
    pub fn open_with_options(
        data_dir: impl Into<PathBuf>,
        projection_schema_version: u32,
        live_config: LiveProbeConfig,
        clock: Arc<dyn Clock>,
    ) -> Result<(Self, BTreeMap<String, SyncReport>), ServerError> {
        let data_dir = data_dir.into();
        let owner = HubLockOwner::current(0, "pioneer-hub", Some(clock.now_rfc3339()));
        let lock = HubLockGuard::acquire(&data_dir, Some(owner))?;
        Self::open_with_lock(data_dir, lock, projection_schema_version, live_config, clock)
    }

    /// Open `data_dir` using an already-acquired [`HubLockGuard`] (e.g. from
    /// [`HubState::recover_workflow`]) so workflow recovery and state startup share
    /// one unbroken exclusive lock without self-deadlock.
    pub fn open_with_lock(
        data_dir: impl Into<PathBuf>,
        lock: HubLockGuard,
        projection_schema_version: u32,
        live_config: LiveProbeConfig,
        clock: Arc<dyn Clock>,
    ) -> Result<(Self, BTreeMap<String, SyncReport>), ServerError> {
        let data_dir = data_dir.into();
        let state = Self {
            data_dir,
            lock: Arc::new(lock),
            projection_schema_version,
            live_config,
            clock,
            projects: Arc::new(RwLock::new(BTreeMap::new())),
            #[cfg(feature="priority_ranking")]
            ranking: None,
            #[cfg(feature="hub_workflow_clarity")]
            workflow: None,
            creation_key: None,
        };
        let reports = state.sync_all()?;
        Ok((state, reports))
    }

    /// Update the advisory `.hub-owner.json` metadata (e.g. after binding a listener port
    /// or mounting inside Pioneer Gateway).
    pub fn update_lock_owner(
        &self,
        port: u16,
        instance: impl Into<String>,
    ) -> Result<(), ServerError> {
        let owner = HubLockOwner::current(port, instance, Some(self.now()));
        self.lock.write_owner(&owner)
    }

    /// Root data directory containing `projects/<slug>/`.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Return `(project_id, project_name)` pairs for all loaded projects, sorted by id.
    pub fn project_briefs(&self) -> Vec<(String, String)> {
        let Ok(guard) = self.projects.read() else {
            return Vec::new();
        };
        guard
            .iter()
            .map(|(slug, entry)| {
                let name = entry
                    .inner
                    .read()
                    .ok()
                    .and_then(|h| h.dataset.projects.first().map(|p| p.name.clone()))
                    .unwrap_or_else(|| slug.clone());
                (slug.clone(), name)
            })
            .collect()
    }

    /// Synchronize every project directory under `<data_dir>/projects/` from its event log
    /// into its disposable `index.sqlite` projection.
    ///
    /// Performs incremental replay when `index.sqlite` is intact and matches
    /// `projection_schema_version`, or a full rebuild from `seq 0` whenever
    /// `index.sqlite` was deleted or the schema version changed.
    pub fn sync_all(&self) -> Result<BTreeMap<String, SyncReport>, ServerError> {
        let projects_root = self.data_dir.join("projects");
        let mut discovered_slugs = Vec::new();
        if projects_root.is_dir() {
            for entry in fs::read_dir(&projects_root)? {
                let entry = entry?;
                let path = entry.path();
                if path.is_dir()
                    && let Some(slug) = entry.file_name().to_str()
                {
                    discovered_slugs.push(slug.to_owned());
                }
            }
        }
        discovered_slugs.sort();

        let mut guard = self
            .projects
            .write()
            .map_err(|_| ServerError::Projection("projects lock poisoned".into()))?;

        let mut reports = BTreeMap::new();
        for slug in discovered_slugs {
            let project_dir = projects_root.join(&slug);
            let db_path = project_dir.join("index.sqlite");

            // If index.sqlite was deleted externally while we still held an open handle,
            // reopen it so SQLite creates a fresh file and replays from seq 0.
            let need_reopen = match guard.get(&slug) {
                None => true,
                Some(_) => !db_path.exists(),
            };

            if need_reopen {
                let log = EventLog::open(&project_dir)?;
                let projection = SqliteProjectionStore::open_with_schema_version(
                    &db_path,
                    self.projection_schema_version,
                )?;
                let report = projection.sync_from_log(&log)?;
                let dataset = projection.load_dataset()?;
                validate_dataset(&dataset)?;
                let handle = ProjectHandle {
                    project_dir, log, projection, dataset,
                    #[cfg(feature="priority_ranking")]
                    priorities: None,
                    #[cfg(feature="hub_workflow_clarity")]
    workflow: Vec::new(),
                };
                #[cfg(feature="priority_ranking")]
                let handle = self.prepare_priorities(handle)?;
                guard.insert(slug.clone(),Arc::new(ProjectEntry {
                    write_lock: Mutex::new(()),inner: RwLock::new(handle),
                }));
                reports.insert(slug, report);
            } else if let Some(entry) = guard.get(&slug).cloned() {
                let _write_guard = entry
                    .write_lock
                    .lock()
                    .map_err(|_| ServerError::Projection("project write lock poisoned".into()))?;
                let mut handle = entry
                    .inner
                    .write()
                    .map_err(|_| ServerError::Projection("project state lock poisoned".into()))?;
                let report = handle.projection.sync_from_log(&handle.log)?;
                if report.events_applied > 0 || report.rebuilt_from_scratch {
                    let dataset = handle.projection.load_dataset()?;
                    validate_dataset(&dataset)?;
                    handle.dataset = dataset;
                }
                #[cfg(feature="priority_ranking")]
                if self.ranking.is_some() {
                    handle.sync_priorities(report.events_applied > 0 || report.rebuilt_from_scratch)?;
                }
                reports.insert(slug, report);
            }
        }

        Ok(reports)
    }

    fn now(&self) -> Timestamp {
        self.clock.now_rfc3339()
    }

    /// Snapshot the combined `DataSet` and map of `ProjectId -> project_dir`.
    fn snapshot(&self) -> Result<(DataSet, BTreeMap<ProjectId, PathBuf>), ServerError> {
        let entries: Vec<Arc<ProjectEntry>> = {
            let guard = self
                .projects
                .read()
                .map_err(|_| ServerError::Projection("projects lock poisoned".into()))?;
            guard.values().cloned().collect()
        };

        let mut datasets = Vec::with_capacity(entries.len());
        let mut dirs = BTreeMap::new();
        for entry in entries {
            let handle = entry
                .inner
                .read()
                .map_err(|_| ServerError::Projection("project state lock poisoned".into()))?;
            for p in &handle.dataset.projects {
                dirs.insert(p.id.clone(), handle.project_dir.clone());
            }
            datasets.push(handle.dataset.clone());
        }
        Ok((merge_datasets(datasets), dirs))
    }

    // Scope before expanding relationships. Looking up an ID in the merged
    // dataset first can choose a sibling project's story or attach its tasks.
    fn item_snapshot(&self, project: Option<&str>) -> Result<(DataSet, BTreeMap<ProjectId, PathBuf>), ServerError> {
        if cfg!(feature = "deep_links") && let Some(project) = project {
            let entry = self.find_project_entry(&ProjectId::new(project))?;
            let handle = entry.inner.read()
                .map_err(|_| ServerError::Projection("project state lock poisoned".into()))?;
            let dirs = handle.dataset.projects.iter()
                .map(|p| (p.id.clone(), handle.project_dir.clone())).collect();
            return Ok((handle.dataset.clone(), dirs));
        }
        self.snapshot()
    }

    /// Resolve a `ProjectId` (by directory slug, project `id`, or project `slug`) to its entry.
    fn find_project_entry(&self, project_id: &ProjectId) -> Result<Arc<ProjectEntry>, ServerError> {
        let guard = self
            .projects
            .read()
            .map_err(|_| ServerError::Projection("projects lock poisoned".into()))?;

        if let Some(entry) = guard.get(project_id.as_str()) {
            return Ok(Arc::clone(entry));
        }
        for entry in guard.values() {
            let handle = entry
                .inner
                .read()
                .map_err(|_| ServerError::Projection("project state lock poisoned".into()))?;
            if handle
                .dataset
                .projects
                .iter()
                .any(|p| &p.id == project_id || p.slug == project_id.as_str())
            {
                return Ok(Arc::clone(entry));
            }
        }
        Err(ServerError::NotFound(format!(
            "project '{}' not found",
            project_id
        )))
    }

    /// Atomically validate, append to `events-*.jsonl`, and incrementally project
    /// a per-project mutation under that project's write mutex.
    ///
    /// Validation runs strictly BEFORE any disk write: an invalid mutation returns
    /// HTTP 400 (`ServerError::Validation`) leaving the event log and `index.sqlite` untouched.
    fn commit_project_mutation<F, R>(
        &self,
        requested_project: &ProjectId,
        build: F,
    ) -> Result<(ProjectId, PathBuf, DataSet, R), ServerError>
    where
        F: FnOnce(
            &ProjectId,
            &mut DataSet,
            u64,
            &Timestamp,
        ) -> Result<(Vec<EventRecord>, R), ServerError>,
    {
        self.commit_project_mutation_with_files(requested_project, |pid, ds, last_seq, ts| {
            let (events, result) = build(pid, ds, last_seq, ts)?;
            Ok((events, Vec::new(), result))
        })
    }

    /// Atomically validate, write any staged doc files, append to `events-*.jsonl`,
    /// and incrementally project a per-project mutation under that project's write mutex.
    ///
    /// Validation runs strictly BEFORE any file write or event append: an invalid
    /// mutation returns HTTP 400 (`ServerError::Validation` or `ServerError::BadRequest`)
    /// leaving files, the event log, and `index.sqlite` untouched.
    fn commit_project_mutation_with_files<F, R>(
        &self,
        requested_project: &ProjectId,
        build: F,
    ) -> Result<(ProjectId, PathBuf, DataSet, R), ServerError>
    where
        F: FnOnce(
            &ProjectId,
            &mut DataSet,
            u64,
            &Timestamp,
        ) -> Result<(Vec<EventRecord>, Vec<PendingFileWrite>, R), ServerError>,
    {
        let entry = self.find_project_entry(requested_project)?;
        let _write_guard = entry
            .write_lock
            .lock()
            .map_err(|_| ServerError::Projection("project write lock poisoned".into()))?;

        let (canonical_project_id, project_dir, mut candidate_ds, last_seq) = {
            let handle = entry
                .inner
                .read()
                .map_err(|_| ServerError::Projection("project state lock poisoned".into()))?;
            let canonical_id = handle
                .dataset
                .projects
                .iter()
                .find(|p| &p.id == requested_project || p.slug == requested_project.as_str())
                .or_else(|| handle.dataset.projects.first())
                .map(|p| p.id.clone())
                .unwrap_or_else(|| requested_project.clone());
            #[cfg(feature="hub_workflow_clarity")]
    if self.workflow.is_some(){workflow::journal::ready(&handle.project_dir)?;}
            let last_seq = handle.log.last_seq()?;
            (
                canonical_id,
                handle.project_dir.clone(),
                handle.dataset.clone(),
                last_seq,
            )
        };

        let ts = self.now();
        let (events, pending_files, result) =
            build(&canonical_project_id, &mut candidate_ds, last_seq, &ts)?;

        #[cfg(feature="hub_workflow_clarity")]
        if self.workflow.is_some() {
            let h=entry.inner.read().map_err(|_|ServerError::Projection("Workflow lock".into()))?;
            workflow::guard_retired(&h,&candidate_ds)?;
        }
        // Enforce every domain invariant BEFORE writing any file, event log, or SQLite.
        validate_dataset(&candidate_ds)?;

        for file in pending_files {
            let dest = project_dir.join(&file.relative_path);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            if cfg!(any(feature="diagrams",feature="skeptic_gate")) {
                use std::io::Write;
                let mut tmp=tempfile::NamedTempFile::new_in(dest.parent().unwrap())?;
                tmp.write_all(&file.content)?;
                tmp.as_file().sync_all()?;
                tmp.persist_noclobber(&dest).map_err(|_|ServerError::BadRequest("revision path already exists".into()))?;
            }else{fs::write(&dest,file.content)?;}
        }

        let final_dataset = if events.is_empty() {
            candidate_ds
        } else {
            let mut handle = entry
                .inner
                .write()
                .map_err(|_| ServerError::Projection("project state lock poisoned".into()))?;
            handle.log.append(&events)?;
            handle.projection.apply_events(&events)?;
            let refreshed = handle.projection.load_dataset()?;
            handle.dataset = refreshed.clone();
            #[cfg(feature="priority_ranking")]
            if self.ranking.is_some() {
                handle.advance_priorities(&events);
            }
            refreshed
        };

        Ok((canonical_project_id, project_dir, final_dataset, result))
    }

    fn envelope<T>(&self, project_id: Option<ProjectId>, data: T) -> ApiEnvelope<T> {
        ApiEnvelope::new(self.now(), project_id, data)
    }
}

/// In-process helper using the default Hub port.
pub fn router(state: HubState) -> Router {
    router_with_static(state, None)
}

/// In-process helper using the default Hub port alongside an
/// optional static web bundle directory (mounted at `/` with SPA fallback to
/// `index.html`, while keeping `/api/*` strictly on JSON handlers).
pub fn router_with_static(state: HubState, static_dir: Option<PathBuf>) -> Router {
    router_on_port(state, static_dir, 8450)
}

fn build_core_router(state: HubState, static_dir: Option<PathBuf>) -> (Router, bool, bool) {
    let projects = get(get_projects);
    let projects = if let Some(key) = state.creation_key.clone() {
        projects.post(onboarding::create).layer(axum::Extension(key))
    } else { projects };
    let epics = get(get_epics);
    #[cfg(feature = "epic-filter")]
    let epics = if state.creation_key.is_some() {
        epics.post(post_epic)
    } else {
        epics
    };
    let releases = get(get_releases);
    let release = get(get_release_by_id);
    #[cfg(feature = "release_setup")]
    let release = if state.creation_key.is_some() {
        release.patch(releases::update)
    } else {
        release
    };
    #[cfg(feature = "release_setup")]
    let releases = if state.creation_key.is_some() {
        releases.post(releases::create)
    } else {
        releases
    };
    let components = get(get_components);
    #[cfg(feature = "component_setup")]
    let components = if state.creation_key.is_some() {
        components.post(components::create)
    } else {
        components
    };
    let api = Router::new()
        .route("/api/health", get(get_health))
        .route("/api/live", get(get_live))
        .route("/api/projects", projects)
        .route("/api/releases", releases)
        .route("/api/releases/{id}", release)
        .route("/api/components", components)
        .route("/api/components/{id}", get(get_component_by_id))
        .route("/api/epics", epics)
        .route("/api/epics/{id}", get(get_epic_by_id))
        .route("/api/stories", get(get_stories))
        .route("/api/stories/{id}", get(get_story_by_id).patch(patch_story))
        .route("/api/tasks", get(get_tasks).post(post_task))
        .route("/api/tasks/{id}", patch(patch_task))
        .route("/api/decisions", get(get_decisions))
        .route("/api/decisions/{id}/resolve", post(post_resolve_decision))
        .route("/api/docs", get(get_docs).post(post_doc))
        .route("/api/docs/{id}", get(get_doc_by_id))
        .route("/api/assets", get(get_assets));
    #[cfg(feature="release_completion")]
    let api=api.route("/api/releases/{id}/status",post(releases::status));
    #[cfg(feature = "hub_copyable_ids")]
    let api = api.route("/api/lookup", get(lookup_ticket));
    let api=if cfg!(feature="start_here"){api.route("/api/projects/{slug}/start-here",patch(orientation::set))}else{api};
    let api=if cfg!(feature="skeptic_gate"){api.route("/api/stories/{id}/review",get(review::context))}else{api};
    #[cfg(feature="diagrams")]
    let api=api.route("/api/assets",post(figures::upload)).route("/api/assets/{id}/content",get(figures::content)).route("/api/docs/{id}/export",get(figures::export));
    #[cfg(feature="doc_archive")]
    let api = api.route("/api/docs/{id}", patch(archive::change));
    #[cfg(feature="priority_ranking")]
    let api = if state.ranking.is_some() { priority::routes(api) } else { api };
    #[cfg(feature="priority_ranking")]
    let enabled = state.ranking.is_some();
    #[cfg(not(feature="priority_ranking"))]
    let enabled = false;
    #[cfg(feature="hub_workflow_clarity")]
    let clarity=state.workflow.is_some();
    #[cfg(not(feature="hub_workflow_clarity"))]
    let clarity=false;
    #[cfg(feature="hub_workflow_clarity")]
    let api=if clarity{workflow::routes(api)}else{api.route("/api/stories",post(post_story))};
    #[cfg(not(feature="hub_workflow_clarity"))]
    let api=api.route("/api/stories",post(post_story));
    let api = api.with_state(state);

    let app = match static_dir {
        Some(dir) => {
            let root = Arc::new(dir);
            api.fallback(move |method: Method, uri: Uri| {
                let root = Arc::clone(&root);
                async move { serve_static_spa(root.as_path(), method, uri).await }
            })
        }
        None => api,
    };

    (app, enabled, clarity)
}

/// Composable router for in-process embedding inside Pioneer Gateway.
///
/// Deliberately does NOT attach `origin::guard` (zero `Access-Control-*` headers,
/// no `OPTIONS` 204 preflight handler, and zero redirects). The host Gateway adapter
/// owns all browser Origin / `Sec-Fetch-Site` / loopback / framing / CSP enforcement,
/// while route-specific figure sandbox headers (`figures::content`) remain intact.
pub fn embedded_router(state: HubState, static_dir: Option<PathBuf>) -> Router {
    let (app, _, _) = build_core_router(state, static_dir);
    app.layer(TraceLayer::new_for_http())
}

/// Serve both API and static routes under the actual listener's origin policy.
pub fn router_on_port(state: HubState, static_dir: Option<PathBuf>, port: u16) -> Router {
    let (app, enabled, clarity) = build_core_router(state, static_dir);

    app.layer(axum::middleware::from_fn_with_state(
        origin::Loopback::new(port, enabled, clarity),
        origin::guard,
    ))
    .layer(TraceLayer::new_for_http())
}

async fn serve_static_spa(static_dir: &Path, method: Method, uri: Uri) -> Response {
    let is_head = match method {
        Method::GET => false,
        Method::HEAD => true,
        _ => return StatusCode::METHOD_NOT_ALLOWED.into_response(),
    };

    let raw_path = uri.path().trim_start_matches('/');

    // Never shadow missing `/api/*` endpoints with `index.html`.
    if raw_path == "api" || raw_path.starts_with("api/") {
        return (StatusCode::NOT_FOUND, "API route not found").into_response();
    }

    let Ok(canon_root) = fs::canonicalize(static_dir) else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };

    if let Some(rel) = sanitize_static_rel_path(raw_path) {
        let candidate = if rel.as_os_str().is_empty() {
            static_dir.join("index.html")
        } else {
            static_dir.join(&rel)
        };
        if let Some(safe_path) = resolve_contained_static_file(&canon_root, &candidate) {
            return read_static_file_response(&safe_path, is_head).await;
        }
    } else {
        // Explicit path traversal attempt: never fall back to `index.html`.
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }

    // SPA fallback: for client-side routes without a file extension, serve `index.html`.
    let looks_like_asset = raw_path
        .rsplit('/')
        .next()
        .is_some_and(|seg| seg.contains('.'));
    if !looks_like_asset {
        let index = static_dir.join("index.html");
        if let Some(safe_index) = resolve_contained_static_file(&canon_root, &index) {
            return read_static_file_response(&safe_index, is_head).await;
        }
    }

    (StatusCode::NOT_FOUND, "not found").into_response()
}

fn resolve_contained_static_file(canon_root: &Path, candidate: &Path) -> Option<PathBuf> {
    let canon = fs::canonicalize(candidate).ok()?;
    if !canon.starts_with(canon_root) || !canon.is_file() {
        return None;
    }
    Some(canon)
}

fn sanitize_static_rel_path(raw: &str) -> Option<PathBuf> {
    let mut clean = PathBuf::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." || seg.contains('\\') || seg.contains('\0') {
            return None;
        }
        clean.push(seg);
    }
    Some(clean)
}

async fn read_static_file_response(path: &Path, is_head: bool) -> Response {
    match tokio::fs::read(path).await {
        Ok(bytes) => {
            let mime = content_type_for_path(path);
            let cache_control = if path.extension().and_then(|e| e.to_str()) == Some("html") {
                "no-cache"
            } else {
                "public, max-age=300"
            };
            let len = bytes.len();
            let body = if is_head {
                Body::empty()
            } else {
                Body::from(bytes)
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime)
                .header(header::CONTENT_LENGTH, len)
                .header(header::CACHE_CONTROL, cache_control)
                .body(body)
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Err(_) => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

fn content_type_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("ico") => "image/x-icon",
        Some("txt" | "md") => "text/plain; charset=utf-8",
        Some("map") => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

// ---------------------------------------------------------------------------
// HTTP Query Parameter Structs (avoiding serde_urlencoded #[serde(flatten)] quirks)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct ScopeParams {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
}

impl ScopeParams {
    fn filter(&self) -> Option<&str> {
        self.project.as_deref().or(self.project_id.as_deref())
    }
}

#[derive(Debug, Default, Deserialize)]
struct ProjectsParams {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    include_archived: bool,
}

#[derive(Debug, Default, Deserialize)]
struct ListParams {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    include_archived: bool,
}

#[derive(Debug, Default, Deserialize)]
struct EpicsParams {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    release_id: Option<ReleaseId>,
    #[serde(default)]
    include_archived: bool,
}

#[derive(Debug, Default, Deserialize)]
struct StoriesParams {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    release_id: Option<ReleaseId>,
    #[serde(default)]
    epic_id: Option<EpicId>,
    #[serde(default)]
    component_id: Option<ComponentId>,
    #[serde(default)]
    kind: Option<StoryKind>,
    #[serde(default)]
    rank: Option<Rank>,
    #[serde(default)]
    stage: Option<StoryStage>,
    #[serde(default)]
    blocked: Option<bool>,
    #[serde(default)]
    has_flag: Option<bool>,
    #[serde(default)]
    include_archived: bool,
}

#[derive(Debug, Default, Deserialize)]
struct TasksParams {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    story_id: Option<StoryId>,
    #[serde(default)]
    epic_id: Option<EpicId>,
    #[serde(default)]
    release_id: Option<ReleaseId>,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    stage: Option<TaskStage>,
    #[serde(default)]
    kind: Option<TaskKind>,
    #[serde(default)]
    blocked: Option<bool>,
    #[serde(default)]
    source_ref: Option<String>,
    #[serde(default)]
    include_archived: bool,
}

#[derive(Debug, Default, Deserialize)]
struct DecisionsParams {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    status: Option<DecisionStatusFilter>,
    #[serde(default)]
    target_kind: Option<EntityKind>,
    #[serde(default)]
    target_id: Option<String>,
    #[serde(default)]
    include_archived: bool,
}

#[derive(Debug, Default, Deserialize)]
struct DocsParams {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    kind: Option<DocKind>,
    #[serde(default)]
    status: Option<VersionStatus>,
    #[serde(default)]
    target_kind: Option<EntityKind>,
    #[serde(default)]
    target_id: Option<String>,
    #[serde(default)]
    active_only: bool,
    #[serde(default)]
    include_archived: bool,
}

#[derive(Debug, Default, Deserialize)]
struct AssetsParams {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    kind: Option<AssetKind>,
    #[serde(default)]
    target_kind: Option<EntityKind>,
    #[serde(default)]
    target_id: Option<String>,
    #[serde(default)]
    include_archived: bool,
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

async fn get_health(State(state): State<HubState>) -> Json<ApiEnvelope<HealthView>> {
    let view = HealthView {
        status: "ok".into(),
        schema_version: SCHEMA_VERSION,
    };
    Json(state.envelope(None, view))
}

async fn get_live(
    State(state): State<HubState>,
    Query(scope): Query<ScopeParams>,
) -> Result<Json<ApiEnvelope<serde_json::Value>>, ServerError> {
    let (ds, _) = state.snapshot()?;
    let project_id = resolve_project_id(&ds, scope.filter());
    let live = probe_live(&state.live_config, state.now());
    let mut out=serde_json::to_value(live)?;
    if cfg!(feature="start_here") && let Some(p)=ds.projects.iter().find(|p|Some(&p.id)==project_id.as_ref()){orientation::decorate(&mut out,&ds,p);}
    Ok(Json(state.envelope(project_id, out)))
}

async fn get_projects(
    State(state): State<HubState>,
    Query(params): Query<ProjectsParams>,
) -> Result<Json<ApiEnvelope<Vec<serde_json::Value>>>, ServerError> {
    let (ds, _) = state.snapshot()?;
    let filter = params.project.as_deref().or(params.project_id.as_deref());
    let project_id = resolve_project_id(&ds, filter);
    let q = ProjectQuery {
        project_id: project_id.clone(),
        slug: params.slug,
        include_archived: params.include_archived,
    };
    let projects = query_projects(&ds, &q);
    let mut out=Vec::new();
    for p in projects {
        let mut item=serde_json::to_value(&p)?;
        if cfg!(feature="start_here"){orientation::decorate(&mut item,&ds,&p);}
        out.push(item);
    }
    Ok(Json(state.envelope(project_id, out)))
}

// A local ID can appear in several projects. Build scoped views before
// expanding story/task relationships so local IDs cannot cross project boundaries.
fn scoped_datasets(scoped: bool, state: &HubState, filter: Option<&str>) -> Result<Vec<DataSet>, ServerError> {
    if !scoped {
        return Ok(vec![state.snapshot()?.0]);
    }
    let entries = match filter {
        Some(project) => vec![state.find_project_entry(&ProjectId::new(project))?],
        None => state.projects.read()
            .map_err(|_| ServerError::Projection("projects lock poisoned".into()))?
            .values().cloned().collect(),
    };
    entries.into_iter().map(|entry| {
        let handle = entry.inner.read()
            .map_err(|_| ServerError::Projection("project lock poisoned".into()))?;
        Ok(handle.dataset.clone())
    }).collect()
}

async fn get_releases(
    State(state): State<HubState>,
    Query(params): Query<ListParams>,
) -> Result<Json<ApiEnvelope<Vec<ReleaseView>>>, ServerError> {
    let filter = params.project.as_deref().or(params.project_id.as_deref());
    let mut releases = Vec::new();
    let mut project_id = None;
    for ds in scoped_datasets(cfg!(feature = "release_setup"), &state, filter)? {
        project_id = resolve_project_id(&ds, filter);
        let q = ReleaseQuery {
            project_id: project_id.clone(),
            include_archived: params.include_archived,
        };
        let mut rows = query_releases(&ds, &q);
        if cfg!(feature = "release_setup") {
            rows.sort_by_key(|row| row.release.sort_order);
        }
        releases.extend(rows);
    }
    Ok(Json(state.envelope(project_id, releases)))
}

async fn get_release_by_id(
    State(state): State<HubState>,
    AxumPath(id): AxumPath<String>,
    Query(scope): Query<ScopeParams>,
) -> Result<Json<ApiEnvelope<ReleaseView>>, ServerError> {
    let datasets = scoped_datasets(cfg!(feature = "release_setup"), &state, scope.filter())?;
    let mut matches = datasets.iter().filter_map(|ds| {
        let filter = resolve_project_id(ds, scope.filter());
        ds.release_view(&ReleaseId::new(&id))
            .filter(|v| filter.as_ref().is_none_or(|pid| &v.release.project_id == pid))
    });
    let view = matches.next()
        .ok_or_else(|| ServerError::NotFound(format!("release '{id}' not found")))?;
    if matches.next().is_some() {
        return Err(ServerError::BadRequest("Specify project for an ambiguous release ID".into()));
    }
    let pid = Some(view.release.project_id.clone());
    Ok(Json(state.envelope(pid, view)))
}

async fn get_components(
    State(state): State<HubState>,
    Query(params): Query<ListParams>,
) -> Result<Json<ApiEnvelope<Vec<ComponentView>>>, ServerError> {
    let filter = params.project.as_deref().or(params.project_id.as_deref());
    let mut components = Vec::new();
    let mut project_id = None;
    for ds in scoped_datasets(cfg!(feature = "component_setup"), &state, filter)? {
        project_id = resolve_project_id(&ds, filter);
        let q = ComponentQuery {
            project_id: project_id.clone(),
            include_archived: params.include_archived,
        };
        components.extend(query_components(&ds, &q));
    }
    Ok(Json(state.envelope(project_id, components)))
}

async fn get_component_by_id(
    State(state): State<HubState>,
    AxumPath(id): AxumPath<String>,
    Query(scope): Query<ScopeParams>,
) -> Result<Json<ApiEnvelope<ComponentView>>, ServerError> {
    let datasets = scoped_datasets(cfg!(feature = "component_setup"), &state, scope.filter())?;
    let mut matches = datasets.iter().filter_map(|ds| {
        let filter = resolve_project_id(ds, scope.filter());
        ds.component_view(&ComponentId::new(&id))
            .filter(|v| filter.as_ref().is_none_or(|pid| &v.component.project_id == pid))
    });
    let view = matches.next()
        .ok_or_else(|| ServerError::NotFound(format!("component '{id}' not found")))?;
    if matches.next().is_some() {
        return Err(ServerError::BadRequest("Specify project for an ambiguous component ID".into()));
    }
    let pid = Some(view.component.project_id.clone());
    Ok(Json(state.envelope(pid, view)))
}

async fn get_epics(
    State(state): State<HubState>,
    Query(params): Query<EpicsParams>,
) -> Result<Json<ApiEnvelope<Vec<EpicView>>>, ServerError> {
    let (ds, _) = state.snapshot()?;
    let filter = params.project.as_deref().or(params.project_id.as_deref());
    let project_id = resolve_project_id(&ds, filter);
    let q = EpicQuery {
        project_id: project_id.clone(),
        release_id: params.release_id,
        include_archived: params.include_archived,
    };
    let epics = query_epics(&ds, &q);
    Ok(Json(state.envelope(project_id, epics)))
}

async fn get_epic_by_id(
    State(state): State<HubState>,
    AxumPath(id): AxumPath<String>,
    Query(scope): Query<ScopeParams>,
) -> Result<Json<ApiEnvelope<EpicView>>, ServerError> {
    let (ds, _) = state.snapshot()?;
    let project_filter = resolve_project_id(&ds, scope.filter());
    let view = ds
        .epic_view(&EpicId::new(&id))
        .filter(|v| {
            project_filter
                .as_ref()
                .is_none_or(|pid| &v.epic.project_id == pid)
        })
        .ok_or_else(|| ServerError::NotFound(format!("epic '{id}' not found")))?;
    let pid = Some(view.epic.project_id.clone());
    Ok(Json(state.envelope(pid, view)))
}

async fn get_stories(
    State(state): State<HubState>,
    Query(params): Query<StoriesParams>,
) -> Result<Json<ApiEnvelope<Vec<Story>>>, ServerError> {
    let (ds, _) = state.snapshot()?;
    let filter = params.project.as_deref().or(params.project_id.as_deref());
    let project_id = resolve_project_id(&ds, filter);
    let q = StoryQuery {
        project_id: project_id.clone(),
        release_id: params.release_id,
        epic_id: params.epic_id,
        component_id: params.component_id,
        kind: params.kind,
        rank: params.rank,
        stage: params.stage,
        blocked: params.blocked,
        has_flag: params.has_flag,
        include_archived: params.include_archived,
    };
    let stories = query_stories(&ds, &q);
    Ok(Json(state.envelope(project_id, stories)))
}

#[cfg(feature = "hub_copyable_ids")]
#[derive(Deserialize)]
struct TicketQuery {
    #[serde(rename = "ref")]
    reference: String,
}

#[cfg(feature = "hub_copyable_ids")]
async fn lookup_ticket(
    State(state): State<HubState>,
    Query(query): Query<TicketQuery>,
) -> Result<Json<ApiEnvelope<serde_json::Value>>, ServerError> {
    let invalid = || ServerError::BadRequest("expected project/kind/id".into());
    let mut parts = query.reference.splitn(3, '/');
    let mut next = || parts.next().filter(|s| !s.is_empty()).ok_or_else(invalid);
    let pid = ProjectId::new(next()?);
    let kind = next()?;
    let id = next()?;
    let entry = state.find_project_entry(&pid)?;
    let handle = entry
        .inner
        .read()
        .map_err(|_| ServerError::Projection("project state lock poisoned".into()))?;
    // IDs may repeat in other projects. Never fall back to a global match.
    macro_rules! find_record {
        ($collection:ident) => {
            handle.dataset.$collection.iter()
                .find(|v| v.project_id == pid && v.id.as_str() == id && v.archived_at.is_none())
                .map(serde_json::to_value)
                .transpose()?
        };
    }
    let record = match kind {
        "story" => find_record!(stories),
        "task" => find_record!(tasks),
        "decision" => find_record!(decisions),
        "doc" => find_record!(docs),
        _ => return Err(invalid()),
    }
    .ok_or_else(|| ServerError::NotFound(format!("{} not found", query.reference)))?;
    Ok(Json(state.envelope(Some(pid), record)))
}

async fn get_story_by_id(
    State(state): State<HubState>,
    AxumPath(id): AxumPath<String>,
    Query(scope): Query<ScopeParams>,
) -> Result<Json<ApiEnvelope<StoryView>>, ServerError> {
    let (ds, _) = state.item_snapshot(scope.filter())?;
    let project_filter = resolve_project_id(&ds, scope.filter());
    let live = probe_live(&state.live_config, state.now());
    let view = build_story_view(&ds, &StoryId::new(&id), &live.flags)
        .filter(|v| {
            project_filter
                .as_ref()
                .is_none_or(|pid| &v.story.project_id == pid)
        })
        .ok_or_else(|| ServerError::NotFound(format!("story '{id}' not found")))?;
    let pid = Some(view.story.project_id.clone());
    Ok(Json(state.envelope(pid, view)))
}

async fn get_tasks(
    State(state): State<HubState>,
    Query(params): Query<TasksParams>,
) -> Result<Json<ApiEnvelope<Vec<Task>>>, ServerError> {
    let (ds, _) = state.snapshot()?;
    let filter = params.project.as_deref().or(params.project_id.as_deref());
    let project_id = resolve_project_id(&ds, filter);
    let q = TaskQuery {
        project_id: project_id.clone(),
        story_id: params.story_id,
        epic_id: params.epic_id,
        release_id: params.release_id,
        owner: params.owner,
        stage: params.stage,
        kind: params.kind,
        blocked: params.blocked,
        source_ref: params.source_ref,
        include_archived: params.include_archived,
    };
    let tasks = query_tasks(&ds, &q);
    Ok(Json(state.envelope(project_id, tasks)))
}

async fn get_decisions(
    State(state): State<HubState>,
    Query(params): Query<DecisionsParams>,
) -> Result<Json<ApiEnvelope<Vec<Decision>>>, ServerError> {
    let (ds, _) = state.snapshot()?;
    let filter = params.project.as_deref().or(params.project_id.as_deref());
    let project_id = resolve_project_id(&ds, filter);
    let q = DecisionQuery {
        project_id: project_id.clone(),
        status: params.status,
        target_kind: params.target_kind,
        target_id: params.target_id,
        include_archived: params.include_archived,
    };
    let decisions = query_decisions(&ds, &q);
    Ok(Json(state.envelope(project_id, decisions)))
}

async fn get_docs(
    State(state): State<HubState>,
    Query(params): Query<DocsParams>,
) -> Result<Json<ApiEnvelope<Vec<Doc>>>, ServerError> {
    let (ds, _) = state.snapshot()?;
    let filter = params.project.as_deref().or(params.project_id.as_deref());
    let project_id = resolve_project_id(&ds, filter);
    let q = DocQuery {
        project_id: project_id.clone(),
        kind: params.kind,
        status: params.status,
        target_kind: params.target_kind,
        target_id: params.target_id,
        active_only: params.active_only,
        include_archived: params.include_archived,
    };
    let docs = query_docs(&ds, &q);
    Ok(Json(state.envelope(project_id, docs)))
}

async fn get_doc_by_id(
    State(state): State<HubState>,
    AxumPath(id): AxumPath<String>,
    Query(scope): Query<ScopeParams>,
) -> Result<Response, ServerError> {
    let (mut ds, dirs) = state.item_snapshot(scope.filter())?;
    let project_filter = resolve_project_id(&ds, scope.filter());
    if cfg!(feature="start_here") && scope.filter().is_some(){
        ds.docs.retain(|d|Some(&d.project_id)==project_filter.as_ref());
    }
    let doc_id = DocId::new(&id);
    let doc_project_id = ds
        .docs
        .iter()
        .find(|d| d.id == doc_id)
        .map(|d| d.project_id.clone())
        .ok_or_else(|| ServerError::NotFound(format!("doc '{id}' not found")))?;

    if let Some(pid) = &project_filter
        && pid != &doc_project_id
    {
        return Err(ServerError::NotFound(format!("doc '{id}' not found")));
    }

    let project_dir = dirs.get(&doc_project_id).map(PathBuf::as_path);
    let view = build_doc_content_view(&ds, &doc_id, project_dir)
        .ok_or_else(|| ServerError::NotFound(format!("doc '{id}' not found")))?;
    #[cfg(feature="doc_archive")]
    return archive::reply(&state, view);
    #[cfg(not(feature="doc_archive"))]
    Ok(Json(state.envelope(Some(doc_project_id), view)).into_response())
}

async fn get_assets(
    State(state): State<HubState>,
    Query(params): Query<AssetsParams>,
) -> Result<Json<ApiEnvelope<Vec<Asset>>>, ServerError> {
    let (ds, _) = state.snapshot()?;
    let filter = params.project.as_deref().or(params.project_id.as_deref());
    let project_id = resolve_project_id(&ds, filter);
    let q = AssetQuery {
        project_id: project_id.clone(),
        kind: params.kind,
        target_kind: params.target_kind,
        target_id: params.target_id,
        include_archived: params.include_archived,
    };
    let assets = query_assets(&ds, &q);
    Ok(Json(state.envelope(project_id, assets)))
}

// ---------------------------------------------------------------------------
// v2 Validated Write Handlers
// ---------------------------------------------------------------------------

async fn post_resolve_decision(
    State(state): State<HubState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<ResolveDecisionRequest>,
) -> Result<Json<ApiEnvelope<Decision>>, ServerError> {
    let project_id = req.project_id.clone();
    let decision_id = DecisionId::new(&id);
    let (canonical_pid, _, ds, resolved_id) =
        state.commit_project_mutation(&project_id, |pid, ds, last_seq, ts| {
            build_resolve_decision(pid, &decision_id, req, ds, last_seq, ts)
        })?;

    let updated = ds
        .decisions
        .into_iter()
        .find(|d| d.id == resolved_id)
        .ok_or_else(|| ServerError::Projection("resolved decision missing after commit".into()))?;
    Ok(Json(state.envelope(Some(canonical_pid), updated)))
}

async fn post_story(
    State(state): State<HubState>,
    Json(req): Json<CreateStoryRequest>,
) -> Result<(StatusCode, Json<ApiEnvelope<StoryView>>), ServerError> {
    let project_id = req.project_id.clone();
    let (canonical_pid, _, ds, created_id) =
        state.commit_project_mutation(&project_id, |pid, ds, last_seq, ts| {
            build_create_story(pid, req, ds, last_seq, ts)
        })?;

    let live = probe_live(&state.live_config, state.now());
    let view = build_story_view(&ds, &created_id, &live.flags)
        .ok_or_else(|| ServerError::Projection("created story missing after commit".into()))?;
    Ok((
        StatusCode::CREATED,
        Json(state.envelope(Some(canonical_pid), view)),
    ))
}

async fn patch_story(
    State(state): State<HubState>,
    AxumPath(id): AxumPath<String>,
    Json(mut raw): Json<serde_json::Value>,
) -> Result<Json<ApiEnvelope<StoryView>>, ServerError> {
    if let Some(obj)=raw.as_object_mut(){
        if let Some(goal)=obj.remove("goal"){
            if obj.get("summary").is_some_and(|v|v!=&goal){
                return Err(ServerError::BadRequest("goal and summary disagree".into()));
            }
            obj.insert("summary".into(),goal);
        }
        if let Some(steps)=obj.get_mut("test_steps") {
            if steps.is_string(){*steps=serde_json::json!([steps.clone()]);}
        }
        for field in ["summary","test_steps","delivery_notes","epic_id"]{
            if obj.get(field).is_some_and(|v|v.is_null()){
                return Err(ServerError::BadRequest(format!("Invalid {field}")));
            }
        }
    }
    let attestation=raw.as_object_mut().and_then(|v|v.remove("skeptic_review"));
    let req:UpdateStoryRequest=serde_json::from_value(raw).map_err(|e|ServerError::BadRequest(e.to_string()))?;
    let project_id = req.project_id.clone();
    let story_id = StoryId::new(&id);
    let (canonical_pid, _, ds, updated_id) =
        state.commit_project_mutation(&project_id, |pid, ds, last_seq, ts| {
            if cfg!(feature="skeptic_gate"){review::check(ds,&story_id,&req,attestation,ts)?;}
            build_update_story(pid, &story_id, req, ds, last_seq, ts)
        })?;

    let live = probe_live(&state.live_config, state.now());
    let view = build_story_view(&ds, &updated_id, &live.flags)
        .ok_or_else(|| ServerError::Projection("updated story missing after commit".into()))?;
    Ok(Json(state.envelope(Some(canonical_pid), view)))
}

async fn post_task(
    State(state): State<HubState>,
    Json(req): Json<CreateTaskRequest>,
) -> Result<(StatusCode, Json<ApiEnvelope<Task>>), ServerError> {
    let project_id = req.project_id.clone();
    let (canonical_pid, _, ds, created_id) =
        state.commit_project_mutation(&project_id, |pid, ds, last_seq, ts| {
            build_create_task(pid, req, ds, last_seq, ts)
        })?;

    let task = ds
        .tasks
        .into_iter()
        .find(|t| t.id == created_id)
        .ok_or_else(|| ServerError::Projection("created task missing after commit".into()))?;
    Ok((
        StatusCode::CREATED,
        Json(state.envelope(Some(canonical_pid), task)),
    ))
}

async fn patch_task(
    State(state): State<HubState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateTaskRequest>,
) -> Result<Json<ApiEnvelope<Task>>, ServerError> {
    let project_id = req.project_id.clone();
    let task_id = TaskId::new(&id);
    let (canonical_pid, _, ds, updated_id) =
        state.commit_project_mutation(&project_id, |pid, ds, last_seq, ts| {
            build_update_task(pid, &task_id, req, ds, last_seq, ts)
        })?;

    let task = ds
        .tasks
        .into_iter()
        .find(|t| t.id == updated_id)
        .ok_or_else(|| ServerError::Projection("updated task missing after commit".into()))?;
    Ok(Json(state.envelope(Some(canonical_pid), task)))
}

async fn post_doc(
    State(state): State<HubState>,
    Json(req): Json<RegisterDocRequest>,
) -> Result<(StatusCode, Json<ApiEnvelope<DocContentView>>), ServerError> {
    let project_id = req.project_id.clone();
    let (canonical_pid, project_dir, ds, created_id) =
        state.commit_project_mutation_with_files(&project_id, |pid, ds, last_seq, ts| {
            #[cfg(feature="diagrams")]
            figures::check(ds,&req)?;
            build_register_doc(pid, req, ds, last_seq, ts)
        })?;

    let view = build_doc_content_view(&ds, &created_id, Some(&project_dir))
        .ok_or_else(|| ServerError::Projection("created doc missing after commit".into()))?;
    Ok((
        StatusCode::CREATED,
        Json(state.envelope(Some(canonical_pid), view)),
    ))
}

#[cfg(feature="doc_archive")]
mod archive;
mod onboarding;
mod origin;
#[cfg(feature="priority_ranking")]
mod priority;
#[cfg(feature = "component_setup")]
mod components;
#[cfg(feature = "release_setup")]
mod releases;
mod orientation;
mod review;
#[cfg(feature="diagrams")]
mod figures;
#[cfg(feature = "epic-filter")]
async fn post_epic(
    State(state): State<HubState>,
    headers: axum::http::HeaderMap,
    Json(req): Json<crate::epic::SplitEpic>,
) -> Result<Response, ServerError> {
    if !state.creation_key.as_ref().is_some_and(|key| onboarding::authorized(&headers, key)) {
        return Ok(StatusCode::FORBIDDEN.into_response());
    }
    let project = req.project_id.clone();
    let (pid, _, _, epic) = state.commit_project_mutation(&project, |pid, ds, seq, ts| {
        crate::epic::split(pid, req, ds, seq, ts)
    })?;
    Ok((StatusCode::CREATED, Json(state.envelope(Some(pid), epic))).into_response())
}

#[cfg(feature="hub_workflow_clarity")]
mod workflow;
