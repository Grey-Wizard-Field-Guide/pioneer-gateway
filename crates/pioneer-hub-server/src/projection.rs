//! Disposable SQLite read projection (`<data-dir>/projects/<slug>/index.sqlite`).
//!
//! Designed around a clean [`ProjectionStore`] trait so Pioneer 0.2 can swap
//! SQLite for LanceDB / SLFS behind the exact same replay and query contract.
//!
//! Normal startups replay only events after `last_applied_seq`. Whenever
//! `index.sqlite` is absent or `projection_schema_version` changes, the store
//! resets and replays cleanly from `seq 0`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use pioneer_hub_contract::{
    Asset, AssetQuery, AssetTarget, ComponentId, ComponentQuery, ComponentView, DataSet, Decision,
    DecisionId, DecisionQuery, DecisionStatusFilter, DecisionTarget, Doc, DocContentView, DocId,
    DocLocation, DocQuery, DocTarget, EntityKind, EpicId, EpicQuery, EpicView, EventPayload,
    EventRecord, FlagState, GroundRef, ProgressRollup, Project, ProjectId, ProjectQuery, Relation,
    ReleaseId, ReleaseQuery, ReleaseView, SCHEMA_VERSION, Story, StoryId, StoryKind, StoryQuery,
    StoryView, Task, TaskId, TaskQuery, VersionStatus,
};

use crate::error::ServerError;
use crate::event_log::EventLog;
use crate::sqlite_ffi::{SqlParam, SqliteConn};

/// Bump this constant whenever SQLite tables or projection semantics change.
/// A mismatch automatically triggers a full rebuild from `seq 0`.
pub const PROJECTION_SCHEMA_VERSION: u32 = 1;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS nodes (
    kind       TEXT NOT NULL,
    id         TEXT NOT NULL,
    project_id TEXT NOT NULL,
    data_json  TEXT NOT NULL,
    extra_json TEXT NOT NULL,
    last_seq   INTEGER NOT NULL,
    updated_at TEXT NOT NULL,
    updated_by TEXT NOT NULL,
    PRIMARY KEY (kind, id)
);

CREATE INDEX IF NOT EXISTS idx_nodes_kind_project ON nodes(kind, project_id);
CREATE INDEX IF NOT EXISTS idx_nodes_id ON nodes(id);

CREATE TABLE IF NOT EXISTS edges (
    src         TEXT NOT NULL,
    relation    TEXT NOT NULL,
    dst         TEXT NOT NULL,
    meta_json   TEXT,
    active      INTEGER NOT NULL,
    created_seq INTEGER NOT NULL,
    ended_seq   INTEGER,
    PRIMARY KEY (src, relation, dst)
);

CREATE INDEX IF NOT EXISTS idx_edges_src_rel_active ON edges(src, relation, active);
CREATE INDEX IF NOT EXISTS idx_edges_dst_rel_active ON edges(dst, relation, active);
"#;

/// Summary of a [`ProjectionStore::sync_from_log`] run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncReport {
    pub rebuilt_from_scratch: bool,
    pub events_applied: usize,
    pub last_applied_seq: u64,
}

/// Backend-agnostic read projection contract (SQLite in v1, SLFS/LanceDB in 0.2).
pub trait ProjectionStore: Send + Sync {
    fn projection_schema_version(&self) -> u32;
    fn last_applied_seq(&self) -> Result<u64, ServerError>;
    fn needs_rebuild(&self) -> Result<bool, ServerError>;
    fn reset(&self) -> Result<(), ServerError>;
    fn apply_events(&self, events: &[EventRecord]) -> Result<u64, ServerError>;
    fn load_dataset(&self) -> Result<DataSet, ServerError>;
    fn sync_from_log(&self, log: &EventLog) -> Result<SyncReport, ServerError>;
}

/// Disposable SQLite-backed projection storing materialized `nodes` and `edges`.
pub struct SqliteProjectionStore {
    db_path: PathBuf,
    schema_version: u32,
    conn: Mutex<SqliteConn>,
}

impl SqliteProjectionStore {
    /// Open or create the disposable SQLite projection at `db_path`.
    pub fn open(db_path: impl Into<PathBuf>) -> Result<Self, ServerError> {
        Self::open_with_schema_version(db_path, PROJECTION_SCHEMA_VERSION)
    }

    /// Open with an explicit schema version (useful for testing schema-version rebuilds).
    pub fn open_with_schema_version(
        db_path: impl Into<PathBuf>,
        schema_version: u32,
    ) -> Result<Self, ServerError> {
        let db_path = db_path.into();
        let conn = SqliteConn::open(&db_path)?;
        Ok(Self {
            db_path,
            schema_version,
            conn: Mutex::new(conn),
        })
    }

    /// Path to `index.sqlite` on disk.
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Query active edges matching `(src, relation)` directly from SQLite (for inspection/tests).
    pub fn active_edges(&self, src: &str, relation: &Relation) -> Result<Vec<String>, ServerError> {
        let conn = self.lock_conn()?;
        conn.query_map(
            "SELECT dst FROM edges WHERE src = ?1 AND relation = ?2 AND active = 1 ORDER BY dst ASC",
            &[SqlParam::Text(src), SqlParam::Text(relation.as_str())],
            |row| row.get_string(0),
        )
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, SqliteConn>, ServerError> {
        self.conn
            .lock()
            .map_err(|_| ServerError::Projection("sqlite connection mutex poisoned".into()))
    }
}

impl ProjectionStore for SqliteProjectionStore {
    fn projection_schema_version(&self) -> u32 {
        self.schema_version
    }

    fn last_applied_seq(&self) -> Result<u64, ServerError> {
        let conn = self.lock_conn()?;
        if !meta_table_exists(&conn)? {
            return Ok(0);
        }
        let val = get_meta(&conn, "last_applied_seq")?;
        match val {
            None => Ok(0),
            Some(s) => s.parse::<u64>().map_err(|e| {
                ServerError::Projection(format!("invalid last_applied_seq '{s}': {e}"))
            }),
        }
    }

    fn needs_rebuild(&self) -> Result<bool, ServerError> {
        let conn = self.lock_conn()?;
        if !meta_table_exists(&conn)? {
            return Ok(true);
        }
        let stored_ver = get_meta(&conn, "projection_schema_version")?;
        let expected = self.schema_version.to_string();
        Ok(stored_ver.as_deref() != Some(expected.as_str()))
    }

    fn reset(&self) -> Result<(), ServerError> {
        let conn = self.lock_conn()?;
        reset_schema(&conn, self.schema_version)
    }

    fn apply_events(&self, events: &[EventRecord]) -> Result<u64, ServerError> {
        if events.is_empty() {
            return self.last_applied_seq();
        }
        let conn = self.lock_conn()?;
        conn.with_transaction(|tx| {
            let current = get_meta(tx, "last_applied_seq")?
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let mut last = current;

            for ev in events {
                if ev.seq <= last {
                    return Err(ServerError::Projection(format!(
                        "event seq {} already applied (last_applied_seq={last})",
                        ev.seq
                    )));
                }
                if ev.seq != last + 1 {
                    return Err(ServerError::Projection(format!(
                        "event seq gap during projection: expected {}, got {}",
                        last + 1,
                        ev.seq
                    )));
                }
                apply_single_event(tx, ev)?;
                last = ev.seq;
            }

            set_meta(tx, "last_applied_seq", &last.to_string())?;
            Ok(last)
        })
    }

    fn load_dataset(&self) -> Result<DataSet, ServerError> {
        let conn = self.lock_conn()?;
        if !meta_table_exists(&conn)? {
            return Ok(DataSet::default());
        }

        let rows: Vec<(String, String)> = conn.query_map(
            "SELECT kind, data_json FROM nodes ORDER BY kind ASC, id ASC",
            &[],
            |row| Ok((row.get_string(0)?, row.get_string(1)?)),
        )?;

        let mut ds = DataSet::default();
        for (kind, data_json) in rows {
            match kind.as_str() {
                "project" => ds.projects.push(serde_json::from_str(&data_json)?),
                "release" => ds.releases.push(serde_json::from_str(&data_json)?),
                "component" => ds.components.push(serde_json::from_str(&data_json)?),
                "epic" => ds.epics.push(serde_json::from_str(&data_json)?),
                "story" => ds.stories.push(serde_json::from_str(&data_json)?),
                "task" => ds.tasks.push(serde_json::from_str(&data_json)?),
                "decision" => ds.decisions.push(serde_json::from_str(&data_json)?),
                "doc" => ds.docs.push(serde_json::from_str(&data_json)?),
                "asset" => ds.assets.push(serde_json::from_str(&data_json)?),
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

    fn sync_from_log(&self, log: &EventLog) -> Result<SyncReport, ServerError> {
        let log_last = log.last_seq()?;
        let mut rebuilt = false;

        let needs = self.needs_rebuild()? || self.last_applied_seq()? > log_last;
        if needs {
            self.reset()?;
            rebuilt = true;
        }

        let start_seq = self.last_applied_seq()?;
        let pending = log.read_after(start_seq)?;
        let applied_count = pending.len();
        let last_applied_seq = if pending.is_empty() {
            start_seq
        } else {
            self.apply_events(&pending)?
        };

        Ok(SyncReport {
            rebuilt_from_scratch: rebuilt,
            events_applied: applied_count,
            last_applied_seq,
        })
    }
}

fn meta_table_exists(conn: &SqliteConn) -> Result<bool, ServerError> {
    let found = conn.query_row_opt(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'meta'",
        &[],
        |row| row.get_string(0),
    )?;
    Ok(found.is_some())
}

fn get_meta(conn: &SqliteConn, key: &str) -> Result<Option<String>, ServerError> {
    conn.query_row_opt(
        "SELECT value FROM meta WHERE key = ?1",
        &[SqlParam::Text(key)],
        |row| row.get_string(0),
    )
}

fn set_meta(conn: &SqliteConn, key: &str, value: &str) -> Result<(), ServerError> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        &[SqlParam::Text(key), SqlParam::Text(value)],
    )
}

fn reset_schema(conn: &SqliteConn, schema_version: u32) -> Result<(), ServerError> {
    conn.with_transaction(|tx| {
        tx.execute_batch(
            "DROP TABLE IF EXISTS edges; DROP TABLE IF EXISTS nodes; DROP TABLE IF EXISTS meta;",
        )?;
        tx.execute_batch(SCHEMA_SQL)?;
        set_meta(tx, "projection_schema_version", &schema_version.to_string())?;
        set_meta(tx, "contract_schema_version", &SCHEMA_VERSION.to_string())?;
        set_meta(tx, "last_applied_seq", "0")?;
        Ok(())
    })
}

fn apply_single_event(tx: &SqliteConn, ev: &EventRecord) -> Result<(), ServerError> {
    match &ev.payload {
        EventPayload::Node {
            id,
            kind,
            data,
            extra,
        } => apply_node_event(tx, ev, id, *kind, data, extra),
        EventPayload::Edge {
            src,
            relation,
            dst,
            meta,
        } => apply_edge_event(tx, ev, src, relation, dst, meta.as_ref()),
        EventPayload::End { src, relation, dst } => apply_end_event(tx, ev, src, relation, dst),
    }
}

fn apply_node_event(
    tx: &SqliteConn,
    ev: &EventRecord,
    id: &str,
    kind: EntityKind,
    data: &serde_json::Value,
    extra: &pioneer_hub_contract::ExtraMap,
) -> Result<(), ServerError> {
    let project_id = if kind == EntityKind::Project {
        id.to_owned()
    } else {
        data.get("project_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };

    let data_json = serde_json::to_string(data)?;
    let extra_json = serde_json::to_string(extra)?;
    let kind_str = kind.to_string();
    let seq_i64 = i64::try_from(ev.seq)
        .map_err(|_| ServerError::Projection("seq overflow".into()))?;

    tx.execute(
        "INSERT INTO nodes (kind, id, project_id, data_json, extra_json, last_seq, updated_at, updated_by) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
         ON CONFLICT(kind, id) DO UPDATE SET \
           project_id = excluded.project_id, \
           data_json  = excluded.data_json, \
           extra_json = excluded.extra_json, \
           last_seq   = excluded.last_seq, \
           updated_at = excluded.updated_at, \
           updated_by = excluded.updated_by",
        &[
            SqlParam::Text(&kind_str),
            SqlParam::Text(id),
            SqlParam::Text(&project_id),
            SqlParam::Text(&data_json),
            SqlParam::Text(&extra_json),
            SqlParam::Int(seq_i64),
            SqlParam::Text(&ev.ts),
            SqlParam::Text(&ev.by),
        ],
    )?;

    // Mirror canonical structural links embedded in the entity node into `edges`.
    match kind {
        EntityKind::Story => {
            let story: Story = serde_json::from_value(data.clone())?;
            sync_node_edges(tx, id, &Relation::BelongsTo, &[story.epic_id.as_str()], seq_i64)?;
            sync_node_edges(tx, id, &Relation::InRelease, &[story.release_id.as_str()], seq_i64)?;
            let comps: Vec<&str> = story.component_ids.iter().map(ComponentId::as_str).collect();
            sync_node_edges(tx, id, &Relation::Touches, &comps, seq_i64)?;
            let deps: Vec<&str> = story.depends_on.iter().map(StoryId::as_str).collect();
            sync_node_edges(tx, id, &Relation::DependsOn, &deps, seq_i64)?;
        }
        EntityKind::Task => {
            let task: Task = serde_json::from_value(data.clone())?;
            sync_node_edges(tx, id, &Relation::BelongsTo, &[task.story_id.as_str()], seq_i64)?;
            let deps: Vec<&str> = task.depends_on.iter().map(TaskId::as_str).collect();
            sync_node_edges(tx, id, &Relation::DependsOn, &deps, seq_i64)?;
        }
        EntityKind::Doc => {
            let doc: Doc = serde_json::from_value(data.clone())?;
            let targets: Vec<&str> = doc.target.id_str().into_iter().collect();
            sync_node_edges(tx, id, &Relation::AttachedTo, &targets, seq_i64)?;
            let sup: Vec<&str> = doc.version.supersedes.iter().map(DocId::as_str).collect();
            sync_node_edges(tx, id, &Relation::Supersedes, &sup, seq_i64)?;
            if let Some(old_doc_id) = &doc.version.supersedes {
                mark_doc_superseded(tx, old_doc_id.as_str(), seq_i64, &ev.ts, &ev.by)?;
            }
        }
        EntityKind::Decision => {
            let dec: Decision = serde_json::from_value(data.clone())?;
            sync_node_edges(tx, id, &Relation::AttachedTo, &[dec.target.id_str()], seq_i64)?;
            let sup: Vec<&str> = dec
                .version
                .supersedes
                .iter()
                .map(DecisionId::as_str)
                .collect();
            sync_node_edges(tx, id, &Relation::Supersedes, &sup, seq_i64)?;
            if let Some(old_dec_id) = &dec.version.supersedes {
                mark_decision_superseded(tx, old_dec_id.as_str(), seq_i64, &ev.ts, &ev.by)?;
            }
        }
        EntityKind::Asset => {
            let asset: Asset = serde_json::from_value(data.clone())?;
            sync_node_edges(tx, id, &Relation::AttachedTo, &[asset.target.id_str()], seq_i64)?;
        }
        EntityKind::Project
        | EntityKind::Release
        | EntityKind::Component
        | EntityKind::Epic => {}
    }

    Ok(())
}

fn sync_node_edges(
    tx: &SqliteConn,
    src: &str,
    relation: &Relation,
    dsts: &[&str],
    seq_i64: i64,
) -> Result<(), ServerError> {
    let rel_str = relation.as_str();
    let keep: HashSet<&str> = dsts.iter().copied().collect();

    // End any previously active edges for (src, relation) not in `keep`.
    let existing: Vec<String> = tx.query_map(
        "SELECT dst FROM edges WHERE src = ?1 AND relation = ?2 AND active = 1",
        &[SqlParam::Text(src), SqlParam::Text(rel_str)],
        |row| row.get_string(0),
    )?;
    for old_dst in existing {
        if !keep.contains(old_dst.as_str()) {
            tx.execute(
                "UPDATE edges SET active = 0, ended_seq = ?4 WHERE src = ?1 AND relation = ?2 AND dst = ?3",
                &[
                    SqlParam::Text(src),
                    SqlParam::Text(rel_str),
                    SqlParam::Text(&old_dst),
                    SqlParam::Int(seq_i64),
                ],
            )?;
        }
    }

    for &dst in dsts {
        upsert_active_edge(tx, src, rel_str, dst, None, seq_i64)?;
    }
    Ok(())
}

fn upsert_active_edge(
    tx: &SqliteConn,
    src: &str,
    rel_str: &str,
    dst: &str,
    meta_json: Option<&str>,
    seq_i64: i64,
) -> Result<(), ServerError> {
    tx.execute(
        "INSERT INTO edges (src, relation, dst, meta_json, active, created_seq, ended_seq) \
         VALUES (?1, ?2, ?3, ?4, 1, ?5, NULL) \
         ON CONFLICT(src, relation, dst) DO UPDATE SET \
           meta_json   = COALESCE(excluded.meta_json, edges.meta_json), \
           active      = 1, \
           created_seq = excluded.created_seq, \
           ended_seq   = NULL",
        &[
            SqlParam::Text(src),
            SqlParam::Text(rel_str),
            SqlParam::Text(dst),
            SqlParam::opt_text(meta_json),
            SqlParam::Int(seq_i64),
        ],
    )
}

fn apply_edge_event(
    tx: &SqliteConn,
    ev: &EventRecord,
    src: &str,
    relation: &Relation,
    dst: &str,
    meta: Option<&serde_json::Value>,
) -> Result<(), ServerError> {
    let seq_i64 = i64::try_from(ev.seq)
        .map_err(|_| ServerError::Projection("seq overflow".into()))?;
    let meta_json = meta.map(serde_json::to_string).transpose()?;
    upsert_active_edge(tx, src, relation.as_str(), dst, meta_json.as_deref(), seq_i64)?;

    // Keep materialized entity JSON synchronized with Liminal edge assertions.
    match relation {
        Relation::InRelease => {
            if let Some(mut story) = load_node::<Story>(tx, EntityKind::Story, src)? {
                story.release_id = ReleaseId::new(dst);
                update_node(tx, EntityKind::Story, src, &story, seq_i64, &ev.ts, &ev.by)?;
            }
        }
        Relation::BelongsTo => {
            if let Some(mut story) = load_node::<Story>(tx, EntityKind::Story, src)? {
                story.epic_id = EpicId::new(dst);
                update_node(tx, EntityKind::Story, src, &story, seq_i64, &ev.ts, &ev.by)?;
            } else if let Some(mut task) = load_node::<Task>(tx, EntityKind::Task, src)? {
                task.story_id = StoryId::new(dst);
                update_node(tx, EntityKind::Task, src, &task, seq_i64, &ev.ts, &ev.by)?;
            }
        }
        Relation::Touches => {
            if let Some(mut story) = load_node::<Story>(tx, EntityKind::Story, src)? {
                let cid = ComponentId::new(dst);
                if !story.component_ids.contains(&cid) {
                    story.component_ids.push(cid);
                    update_node(tx, EntityKind::Story, src, &story, seq_i64, &ev.ts, &ev.by)?;
                }
            }
        }
        Relation::DependsOn => {
            if let Some(mut story) = load_node::<Story>(tx, EntityKind::Story, src)? {
                let dep = StoryId::new(dst);
                if !story.depends_on.contains(&dep) {
                    story.depends_on.push(dep);
                    update_node(tx, EntityKind::Story, src, &story, seq_i64, &ev.ts, &ev.by)?;
                }
            } else if let Some(mut task) = load_node::<Task>(tx, EntityKind::Task, src)? {
                let dep = TaskId::new(dst);
                if !task.depends_on.contains(&dep) {
                    task.depends_on.push(dep);
                    update_node(tx, EntityKind::Task, src, &task, seq_i64, &ev.ts, &ev.by)?;
                }
            }
        }
        Relation::Supersedes => {
            if let Some(mut doc) = load_node::<Doc>(tx, EntityKind::Doc, src)? {
                doc.version.supersedes = Some(DocId::new(dst));
                update_node(tx, EntityKind::Doc, src, &doc, seq_i64, &ev.ts, &ev.by)?;
                mark_doc_superseded(tx, dst, seq_i64, &ev.ts, &ev.by)?;
            } else if let Some(mut dec) = load_node::<Decision>(tx, EntityKind::Decision, src)? {
                dec.version.supersedes = Some(DecisionId::new(dst));
                update_node(tx, EntityKind::Decision, src, &dec, seq_i64, &ev.ts, &ev.by)?;
                mark_decision_superseded(tx, dst, seq_i64, &ev.ts, &ev.by)?;
            }
        }
        Relation::Grounds => {
            if let Some(meta_val) = meta
                && let Ok(ground) = serde_json::from_value::<GroundRef>(meta_val.clone())
            {
                if let Some(mut doc) = load_node::<Doc>(tx, EntityKind::Doc, src)? {
                    if !doc.version.grounds.contains(&ground) {
                        doc.version.grounds.push(ground);
                        update_node(tx, EntityKind::Doc, src, &doc, seq_i64, &ev.ts, &ev.by)?;
                    }
                } else if let Some(mut dec) = load_node::<Decision>(tx, EntityKind::Decision, src)?
                    && !dec.version.grounds.contains(&ground)
                {
                    dec.version.grounds.push(ground);
                    update_node(tx, EntityKind::Decision, src, &dec, seq_i64, &ev.ts, &ev.by)?;
                }
            }
        }
        Relation::AttachedTo | Relation::Custom(_) => {}
    }

    Ok(())
}

fn apply_end_event(
    tx: &SqliteConn,
    ev: &EventRecord,
    src: &str,
    relation: &Relation,
    dst: &str,
) -> Result<(), ServerError> {
    let seq_i64 = i64::try_from(ev.seq)
        .map_err(|_| ServerError::Projection("seq overflow".into()))?;

    tx.execute(
        "INSERT INTO edges (src, relation, dst, meta_json, active, created_seq, ended_seq) \
         VALUES (?1, ?2, ?3, NULL, 0, ?4, ?4) \
         ON CONFLICT(src, relation, dst) DO UPDATE SET \
           active    = 0, \
           ended_seq = excluded.ended_seq",
        &[
            SqlParam::Text(src),
            SqlParam::Text(relation.as_str()),
            SqlParam::Text(dst),
            SqlParam::Int(seq_i64),
        ],
    )?;

    match relation {
        Relation::Touches => {
            if let Some(mut story) = load_node::<Story>(tx, EntityKind::Story, src)? {
                let before = story.component_ids.len();
                story.component_ids.retain(|c| c.as_str() != dst);
                if story.component_ids.len() != before {
                    update_node(tx, EntityKind::Story, src, &story, seq_i64, &ev.ts, &ev.by)?;
                }
            }
        }
        Relation::DependsOn => {
            if let Some(mut story) = load_node::<Story>(tx, EntityKind::Story, src)? {
                let before = story.depends_on.len();
                story.depends_on.retain(|d| d.as_str() != dst);
                if story.depends_on.len() != before {
                    update_node(tx, EntityKind::Story, src, &story, seq_i64, &ev.ts, &ev.by)?;
                }
            } else if let Some(mut task) = load_node::<Task>(tx, EntityKind::Task, src)? {
                let before = task.depends_on.len();
                task.depends_on.retain(|d| d.as_str() != dst);
                if task.depends_on.len() != before {
                    update_node(tx, EntityKind::Task, src, &task, seq_i64, &ev.ts, &ev.by)?;
                }
            }
        }
        Relation::Supersedes => {
            if let Some(mut doc) = load_node::<Doc>(tx, EntityKind::Doc, src)?
                && doc.version.supersedes.as_ref().map(DocId::as_str) == Some(dst)
            {
                doc.version.supersedes = None;
                update_node(tx, EntityKind::Doc, src, &doc, seq_i64, &ev.ts, &ev.by)?;
            } else if let Some(mut dec) = load_node::<Decision>(tx, EntityKind::Decision, src)?
                && dec.version.supersedes.as_ref().map(DecisionId::as_str) == Some(dst)
            {
                dec.version.supersedes = None;
                update_node(tx, EntityKind::Decision, src, &dec, seq_i64, &ev.ts, &ev.by)?;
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

fn mark_doc_superseded(
    tx: &SqliteConn,
    doc_id: &str,
    seq_i64: i64,
    ts: &str,
    by: &str,
) -> Result<(), ServerError> {
    if let Some(mut old_doc) = load_node::<Doc>(tx, EntityKind::Doc, doc_id)?
        && old_doc.version.status != VersionStatus::Superseded
    {
        old_doc.version.status = VersionStatus::Superseded;
        update_node(tx, EntityKind::Doc, doc_id, &old_doc, seq_i64, ts, by)?;
    }
    Ok(())
}

fn mark_decision_superseded(
    tx: &SqliteConn,
    dec_id: &str,
    seq_i64: i64,
    ts: &str,
    by: &str,
) -> Result<(), ServerError> {
    if let Some(mut old_dec) = load_node::<Decision>(tx, EntityKind::Decision, dec_id)?
        && old_dec.version.status != VersionStatus::Superseded
    {
        old_dec.version.status = VersionStatus::Superseded;
        update_node(tx, EntityKind::Decision, dec_id, &old_dec, seq_i64, ts, by)?;
    }
    Ok(())
}

fn load_node<T: serde::de::DeserializeOwned>(
    tx: &SqliteConn,
    kind: EntityKind,
    id: &str,
) -> Result<Option<T>, ServerError> {
    let kind_str = kind.to_string();
    let json_opt = tx.query_row_opt(
        "SELECT data_json FROM nodes WHERE kind = ?1 AND id = ?2",
        &[SqlParam::Text(&kind_str), SqlParam::Text(id)],
        |row| row.get_string(0),
    )?;
    match json_opt {
        None => Ok(None),
        Some(json) => Ok(Some(serde_json::from_str(&json)?)),
    }
}

fn update_node<T: serde::Serialize>(
    tx: &SqliteConn,
    kind: EntityKind,
    id: &str,
    entity: &T,
    seq_i64: i64,
    ts: &str,
    by: &str,
) -> Result<(), ServerError> {
    let kind_str = kind.to_string();
    let data_json = serde_json::to_string(entity)?;
    tx.execute(
        "UPDATE nodes SET data_json = ?3, last_seq = ?4, updated_at = ?5, updated_by = ?6 \
         WHERE kind = ?1 AND id = ?2",
        &[
            SqlParam::Text(&kind_str),
            SqlParam::Text(id),
            SqlParam::Text(&data_json),
            SqlParam::Int(seq_i64),
            SqlParam::Text(ts),
            SqlParam::Text(by),
        ],
    )
}

/// Deterministically sort every collection in a `DataSet` so incremental replay
/// and full rebuild from `seq 0` always yield byte-for-byte identical views.
pub fn sort_dataset_canonically(ds: &mut DataSet) {
    ds.projects.sort_by(|a, b| a.id.cmp(&b.id));
    ds.releases
        .sort_by(|a, b| a.sort_order.cmp(&b.sort_order).then_with(|| a.id.cmp(&b.id)));
    ds.components
        .sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
    ds.epics
        .sort_by(|a, b| a.sort_order.cmp(&b.sort_order).then_with(|| a.id.cmp(&b.id)));
    ds.stories
        .sort_by(|a, b| a.sort_order.cmp(&b.sort_order).then_with(|| a.id.cmp(&b.id)));
    ds.tasks
        .sort_by(|a, b| a.sort_order.cmp(&b.sort_order).then_with(|| a.id.cmp(&b.id)));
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
            &s.epic_id == epic_id && &s.release_id == release_id && s.archived_at.is_none()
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
        .filter(|s| q.release_id.as_ref().is_none_or(|rid| &s.release_id == rid))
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
        .filter(|d| {
            q.target_kind
                .is_none_or(|tk| d.target.entity_kind() == tk)
        })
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
            other.archived_at.is_none()
                && other.version.supersedes.as_ref() == Some(doc_id)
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
        .filter(|a| {
            q.target_kind
                .is_none_or(|tk| a.target.entity_kind() == tk)
        })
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
            std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_)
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
        events.push(EventRecord::from_entity(seq, ts, by, p.id.as_str(), EntityKind::Project, p)?);
        seq += 1;
    }
    for r in &ds.releases {
        events.push(EventRecord::from_entity(seq, ts, by, r.id.as_str(), EntityKind::Release, r)?);
        seq += 1;
    }
    for d in &ds.docs {
        events.push(EventRecord::from_entity(seq, ts, by, d.id.as_str(), EntityKind::Doc, d)?);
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
        events.push(EventRecord::from_entity(seq, ts, by, e.id.as_str(), EntityKind::Epic, e)?);
        seq += 1;
    }
    for s in &ds.stories {
        events.push(EventRecord::from_entity(seq, ts, by, s.id.as_str(), EntityKind::Story, s)?);
        seq += 1;
    }
    for t in &ds.tasks {
        events.push(EventRecord::from_entity(seq, ts, by, t.id.as_str(), EntityKind::Task, t)?);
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
        events.push(EventRecord::from_entity(seq, ts, by, a.id.as_str(), EntityKind::Asset, a)?);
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
