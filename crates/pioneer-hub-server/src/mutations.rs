//! Validated event-building helpers for Pioneer Hub v2 write endpoints.
//!
//! Each builder mutates a candidate in-memory `DataSet` and returns the exact
//! Liminal `EventRecord` batch (`Node`, `Edge`, `End`) to persist once
//! `DataSet::validate()` succeeds.

use std::collections::{BTreeMap, HashSet};
use std::path::{Component as PathComponent, Path, PathBuf};

use pioneer_hub_contract::{
    CreateStoryRequest, CreateTaskRequest, DataSet, DecisionId, Doc, DocId, DocKind, DocLocation,
    DocTarget, EntityKind, EventRecord, GroundRef, ProjectId, RegisterDocRequest, Relation,
    ResolveDecisionRequest, Story, StoryId, StoryStage, Task, TaskId, TaskStage, Timestamp,
    UpdateStoryRequest, UpdateTaskRequest, VersionMeta, VersionStatus,
};
use sha2::{Digest, Sha256};

use crate::error::ServerError;

/// A validated relative file write inside `<project_dir>` to execute only AFTER
/// `DataSet::validate()` succeeds and before appending events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFileWrite {
    pub relative_path: PathBuf,
    pub content: Vec<u8>,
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

/// Strictly allow only `http://` or `https://` external link addresses.
fn validate_safe_external_href(raw: &str, field: &str) -> Result<String, ServerError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ServerError::BadRequest(format!(
            "{field} must not be empty"
        )));
    }
    if trimmed.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace()) {
        return Err(ServerError::BadRequest(format!(
            "{field} must not contain whitespace or control characters"
        )));
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(ServerError::BadRequest(format!(
            "{field} must use an http:// or https:// address"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_safe_relative_path(raw: &str) -> Result<PathBuf, ServerError> {
    if raw.is_empty() || raw.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "doc file path must not be empty".into(),
        ));
    }
    if raw.contains('\0') || raw.contains('\\') || raw.ends_with('/') {
        return Err(ServerError::BadRequest(format!(
            "invalid doc file path '{raw}'"
        )));
    }
    let rel = Path::new(raw);
    if rel.is_absolute() {
        return Err(ServerError::BadRequest(format!(
            "doc file path must be relative: '{raw}'"
        )));
    }
    let mut clean = PathBuf::new();
    let mut has_normal = false;
    for comp in rel.components() {
        match comp {
            PathComponent::Normal(seg) => {
                has_normal = true;
                clean.push(seg);
            }
            PathComponent::CurDir => {}
            PathComponent::ParentDir | PathComponent::RootDir | PathComponent::Prefix(_) => {
                return Err(ServerError::BadRequest(format!(
                    "doc file path must not escape project directory: '{raw}'"
                )));
            }
        }
    }
    if !has_normal {
        return Err(ServerError::BadRequest(format!(
            "doc file path must name a file: '{raw}'"
        )));
    }
    if cfg!(any(feature="diagrams",feature="skeptic_gate")) && !clean.starts_with("docs"){return Err(ServerError::BadRequest("use a new docs/ path".into()))}
    Ok(clean)
}

fn normalize_by(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "owner".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn normalize_opt_text(raw: Option<String>) -> Option<String> {
    raw.and_then(|s| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

fn slugify(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 40 {
            break;
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "item".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn unique_id<F>(prefix: &str, title: &str, exists: F) -> String
where
    F: Fn(&str) -> bool,
{
    let base = format!("{prefix}-{}", slugify(title));
    if !exists(&base) {
        return base;
    }
    let mut n = 2u32;
    loop {
        let candidate = format!("{base}-{n}");
        if !exists(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Apply `POST /api/decisions/{id}/resolve` to a candidate `DataSet` and emit events.
pub fn build_resolve_decision(
    project_id: &ProjectId,
    decision_id: &DecisionId,
    req: ResolveDecisionRequest,
    ds: &mut DataSet,
    last_seq: u64,
    ts: &Timestamp,
) -> Result<(Vec<EventRecord>, DecisionId), ServerError> {
    let by = normalize_by(&req.by);
    let dec = ds
        .decisions
        .iter_mut()
        .find(|d| &d.id == decision_id && &d.project_id == project_id)
        .ok_or_else(|| ServerError::NotFound(format!("decision '{decision_id}' not found")))?;

    let chosen = normalize_opt_text(req.chosen);
    dec.chosen = chosen.clone();
    dec.version.status = if chosen.is_some() {
        VersionStatus::Approved
    } else {
        VersionStatus::Active
    };
    dec.version.updated_at = ts.clone();
    dec.version.updated_by = by.clone();

    let ev = EventRecord::from_entity(
        last_seq + 1,
        ts,
        &by,
        dec.id.as_str(),
        EntityKind::Decision,
        dec,
    )?;

    Ok((vec![ev], decision_id.clone()))
}

/// Apply `POST /api/stories` to a candidate `DataSet` and emit events.
pub fn build_create_story(
    project_id: &ProjectId,
    req: CreateStoryRequest,
    ds: &mut DataSet,
    last_seq: u64,
    ts: &Timestamp,
) -> Result<(Vec<EventRecord>, StoryId), ServerError> {
    let title = req.title.trim();
    if title.is_empty() {
        return Err(ServerError::BadRequest(
            "story title must not be empty".into(),
        ));
    }
    let by = normalize_by(&req.by);

    let story_id = match req.id {
        Some(id) => id,
        None => StoryId::new(unique_id("story", title, |cand| {
            ds.stories.iter().any(|s| s.id.as_str() == cand)
        })),
    };

    let next_sort = ds
        .stories
        .iter()
        .filter(|s| s.epic_id == req.epic_id && s.release_id == req.release_id)
        .map(|s| s.sort_order)
        .max()
        .unwrap_or(0)
        + 1;

    let story = Story {
        id: story_id.clone(),
        project_id: project_id.clone(),
        epic_id: req.epic_id,
        release_id: req.release_id,
        component_ids: req.component_ids,
        title: title.to_owned(),
        summary: req.goal.trim().to_owned(),
        kind: req.kind,
        rank: req.rank,
        stage: StoryStage::Proposed,
        done_when: req.done_when.trim().to_owned(),
        flag_name: req.flag_name,
        depends_on: Vec::new(),
        blocked_reason: None,
        sort_order: next_sort,
        archived_at: None,
        extra: BTreeMap::new(),
    };

    let mut seq = last_seq + 1;
    let mut events = Vec::with_capacity(3 + story.component_ids.len());
    events.push(EventRecord::from_entity(
        seq,
        ts,
        &by,
        story.id.as_str(),
        EntityKind::Story,
        &story,
    )?);
    seq += 1;

    events.push(EventRecord::edge(
        seq,
        ts,
        &by,
        story.id.as_str(),
        Relation::BelongsTo,
        story.epic_id.as_str(),
        None,
    ));
    seq += 1;

    events.push(EventRecord::edge(
        seq,
        ts,
        &by,
        story.id.as_str(),
        Relation::InRelease,
        story.release_id.as_str(),
        None,
    ));
    seq += 1;

    for cid in &story.component_ids {
        events.push(EventRecord::edge(
            seq,
            ts,
            &by,
            story.id.as_str(),
            Relation::Touches,
            cid.as_str(),
            None,
        ));
        seq += 1;
    }

    ds.stories.push(story);
    Ok((events, story_id))
}

/// Apply `PATCH /api/stories/{id}` to a candidate `DataSet` and emit events
/// (`Node`, plus `End` + `Edge` when `release_id` or `depends_on` changes).
pub fn build_update_story(
    project_id: &ProjectId,
    story_id: &StoryId,
    req: UpdateStoryRequest,
    ds: &mut DataSet,
    last_seq: u64,
    ts: &Timestamp,
) -> Result<(Vec<EventRecord>, StoryId), ServerError> {
    let by = normalize_by(&req.by);
    let story = ds
        .stories
        .iter_mut()
        .find(|s| &s.id == story_id && &s.project_id == project_id)
        .ok_or_else(|| ServerError::NotFound(format!("story '{story_id}' not found")))?;

    let old_epic=story.epic_id.clone();
    if let Some(epic)=req.epic_id {
        if !ds.epics.iter().any(|e| e.id==epic && &e.project_id==project_id && e.archived_at.is_none()){
            return Err(ServerError::BadRequest("Unknown epic in this project".into()));
        }
        story.epic_id=epic;
    }
    for text in req.summary.iter().chain(req.delivery_notes.iter()).chain(req.try_note.iter().flatten()).chain(req.test_steps.iter().flatten()){
        if text.chars().any(|c| (c.is_control() && c!='\n' && c!='\r' && c!='\t') || matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')){
            return Err(ServerError::BadRequest("Invalid text direction or control character".into()));
        }
    }
    if let Some(notes)=req.delivery_notes {story.extra.insert("delivery_notes".into(),serde_json::json!(notes));}
    if let Some(steps)=req.test_steps {story.extra.insert("test_steps".into(),serde_json::json!(steps));}
    let old_release_id = story.release_id.clone();
    let old_depends_on = story.depends_on.clone();
    let mut deps_patched = false;
    let mut removed_deps: Vec<StoryId> = Vec::new();
    let mut added_deps: Vec<StoryId> = Vec::new();

    if let Some(title) = req.title {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Err(ServerError::BadRequest(
                "story title must not be empty".into(),
            ));
        }
        story.title = trimmed.to_owned();
    }
    if let Some(summary) = req.summary {
        story.summary = summary.trim().to_owned();
    }
    if let Some(done_when) = req.done_when {
        story.done_when = done_when.trim().to_owned();
    }
    if let Some(stage) = req.stage {
        story.stage = stage;
    }
    if let Some(release_id) = req.release_id {
        story.release_id = release_id;
    }
    if let Some(rank) = req.rank {
        story.rank = rank;
    }
    if let Some(ord) = req.sort_order {
        story.sort_order = ord;
    }
    if let Some(new_deps) = req.depends_on {
        deps_patched = true;
        let mut deduped = Vec::with_capacity(new_deps.len());
        let mut new_set = HashSet::with_capacity(new_deps.len());
        for dep in new_deps {
            if new_set.insert(dep.clone()) {
                deduped.push(dep);
            }
        }

        let mut old_set = HashSet::with_capacity(old_depends_on.len());
        for old_dep in &old_depends_on {
            if old_set.insert(old_dep.clone()) && !new_set.contains(old_dep) {
                removed_deps.push(old_dep.clone());
            }
        }
        for new_dep in &deduped {
            if !old_set.contains(new_dep) {
                added_deps.push(new_dep.clone());
            }
        }
        story.depends_on = deduped;
    }
    if let Some(blocked_opt) = req.blocked_reason {
        story.blocked_reason = normalize_opt_text(blocked_opt);
    }
    if let Some(try_opt) = req.try_note {
        match normalize_opt_text(try_opt) {
            Some(note) => {
                story
                    .extra
                    .insert("try_note".into(), serde_json::Value::String(note));
            }
            None => {
                story.extra.remove("try_note");
            }
        }
    }
    if let Some(flag_opt) = req.flag_name {
        story.flag_name = flag_opt;
    }

    let release_changed = story.release_id != old_release_id;
    let new_release_id = story.release_id.clone();

    let mut seq = last_seq + 1;
    let mut events = Vec::with_capacity(
        1 + usize::from(release_changed) * 2 + removed_deps.len() + added_deps.len(),
    );
    events.push(EventRecord::from_entity(
        seq,
        ts,
        &by,
        story.id.as_str(),
        EntityKind::Story,
        story,
    )?);
    seq += 1;

    if old_epic!=story.epic_id {
        events.push(EventRecord::end(seq,ts,&by,story_id.as_str(),Relation::BelongsTo,old_epic.as_str()));
        seq+=1;
        events.push(EventRecord::edge(seq,ts,&by,story_id.as_str(),Relation::BelongsTo,story.epic_id.as_str(),None));
        seq+=1;
    }
    if release_changed {
        events.push(EventRecord::end(
            seq,
            ts,
            &by,
            story_id.as_str(),
            Relation::InRelease,
            old_release_id.as_str(),
        ));
        seq += 1;
        events.push(EventRecord::edge(
            seq,
            ts,
            &by,
            story_id.as_str(),
            Relation::InRelease,
            new_release_id.as_str(),
            None,
        ));
        seq += 1;
    }

    for old_dep in &removed_deps {
        events.push(EventRecord::end(
            seq,
            ts,
            &by,
            story_id.as_str(),
            Relation::DependsOn,
            old_dep.as_str(),
        ));
        seq += 1;
    }

    for new_dep in &added_deps {
        events.push(EventRecord::edge(
            seq,
            ts,
            &by,
            story_id.as_str(),
            Relation::DependsOn,
            new_dep.as_str(),
            None,
        ));
        seq += 1;
    }

    if deps_patched {
        let errs = ds.validate();
        if !errs.is_empty() {
            return Err(ServerError::Validation(errs));
        }
    }

    Ok((events, story_id.clone()))
}

/// Apply `POST /api/tasks` to a candidate `DataSet` and emit events.
pub fn build_create_task(
    project_id: &ProjectId,
    req: CreateTaskRequest,
    ds: &mut DataSet,
    last_seq: u64,
    ts: &Timestamp,
) -> Result<(Vec<EventRecord>, TaskId), ServerError> {
    let title = req.title.trim();
    if title.is_empty() {
        return Err(ServerError::BadRequest(
            "task title must not be empty".into(),
        ));
    }
    let by = normalize_by(&req.by);

    let task_id = match req.id {
        Some(id) => id,
        None => TaskId::new(unique_id("task", title, |cand| {
            ds.tasks.iter().any(|t| t.id.as_str() == cand)
        })),
    };

    let next_sort = ds
        .tasks
        .iter()
        .filter(|t| t.story_id == req.story_id)
        .map(|t| t.sort_order)
        .max()
        .unwrap_or(0)
        + 1;

    let task = Task {
        id: task_id.clone(),
        project_id: project_id.clone(),
        story_id: req.story_id,
        title: title.to_owned(),
        description: req.done_when.trim().to_owned(),
        kind: req.kind,
        stage: TaskStage::Todo,
        owner: normalize_opt_text(req.owner),
        depends_on: Vec::new(),
        blocked_reason: None,
        source_ref: normalize_opt_text(req.source_ref),
        sort_order: next_sort,
        archived_at: None,
        extra: BTreeMap::new(),
    };

    let events = vec![
        EventRecord::from_entity(
            last_seq + 1,
            ts,
            &by,
            task.id.as_str(),
            EntityKind::Task,
            &task,
        )?,
        EventRecord::edge(
            last_seq + 2,
            ts,
            &by,
            task.id.as_str(),
            Relation::BelongsTo,
            task.story_id.as_str(),
            None,
        ),
    ];

    ds.tasks.push(task);
    Ok((events, task_id))
}

/// Called within commit_project_mutation on the current project snapshot.
/// Only compare the fields in the edit. A stage advance or unrelated text
/// change while the form was open must survive the merge.
#[cfg(feature = "task_edit")]
fn check_edit_base(task: &Task, req: &UpdateTaskRequest) -> Result<(), ServerError> {
    let Some(base) = &req.expected_base else {
        return Ok(());
    };
    let fields = [
        ("title", req.title.is_some(), Some(task.title.as_str())),
        ("description", req.description.is_some(), Some(task.description.as_str())),
        ("owner", req.owner.is_some(), task.owner.as_deref()),
        ("blocked_reason", req.blocked_reason.is_some(), task.blocked_reason.as_deref()),
    ];
    if req.stage.is_some()
        || base.is_empty()
        || fields.iter().filter(|(_, changed, _)| *changed).count() != base.len()
        || fields.iter().any(|(key, changed, _)| base.contains_key(*key) != *changed)
    {
        return Err(ServerError::BadRequest(
            "expected_base must match the submitted edit fields. Change stage separately.".into(),
        ));
    }
    for (key, changed, actual) in fields {
        if changed && base[key].as_deref() != actual {
            return Err(ServerError::TaskConflict(key));
        }
    }
    Ok(())
}

/// Apply `PATCH /api/tasks/{id}` to a candidate `DataSet` and emit events.
pub fn build_update_task(
    project_id: &ProjectId,
    task_id: &TaskId,
    req: UpdateTaskRequest,
    ds: &mut DataSet,
    last_seq: u64,
    ts: &Timestamp,
) -> Result<(Vec<EventRecord>, TaskId), ServerError> {
    let by = normalize_by(&req.by);
    let task = ds
        .tasks
        .iter_mut()
        .find(|t| &t.id == task_id && &t.project_id == project_id)
        .ok_or_else(|| ServerError::NotFound(format!("task '{task_id}' not found")))?;

    #[cfg(feature = "task_edit")]
    check_edit_base(task, &req)?;

    if let Some(title) = req.title {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Err(ServerError::BadRequest(
                "task title must not be empty".into(),
            ));
        }
        task.title = trimmed.to_owned();
    }
    if let Some(description) = req.description {
        task.description = description.trim().to_owned();
    }
    if let Some(stage) = req.stage {
        task.stage = stage;
    }
    if let Some(owner) = req.owner {
        #[cfg(not(feature = "task_edit"))]
        let owner = Some(owner);
        task.owner = normalize_opt_text(owner);
    }
    if let Some(blocked_opt) = req.blocked_reason {
        task.blocked_reason = normalize_opt_text(blocked_opt);
    }

    let ev = EventRecord::from_entity(
        last_seq + 1,
        ts,
        &by,
        task.id.as_str(),
        EntityKind::Task,
        task,
    )?;

    Ok((vec![ev], task_id.clone()))
}

/// Apply `POST /api/docs` to a candidate `DataSet` and emit events
/// (`Node(Doc)`, optional `Edge(AttachedTo)`, `Edge(Supersedes)`, `Edge(Grounds)` for
/// entity grounds, and updated `Node(Component)` when advancing an architecture doc).
pub fn build_register_doc(
    project_id: &ProjectId,
    req: RegisterDocRequest,
    ds: &mut DataSet,
    last_seq: u64,
    ts: &Timestamp,
) -> Result<(Vec<EventRecord>, Vec<PendingFileWrite>, DocId), ServerError> {
    let title = req.title.trim();
    if title.is_empty() {
        return Err(ServerError::BadRequest(
            "doc title must not be empty".into(),
        ));
    }
    let by = normalize_by(&req.by);

    let mut pending_files = Vec::new();
    let location = match (req.location, req.content_markdown) {
        (DocLocation::File { path, .. }, Some(md)) => {
            let clean_rel = validate_safe_relative_path(&path)?;
            let normalized_path = clean_rel.to_string_lossy().into_owned();
            let sha256 = sha256_hex(md.as_bytes());
            pending_files.push(PendingFileWrite {
                relative_path: clean_rel,
                content: md.into_bytes(),
            });
            DocLocation::File {
                path: normalized_path,
                sha256,
            }
        }
        (DocLocation::File { path, sha256 }, None) => {
            let clean_rel = validate_safe_relative_path(&path)?;
            DocLocation::File {
                path: clean_rel.to_string_lossy().into_owned(),
                sha256,
            }
        }
        (DocLocation::Reference { .. }, Some(_)) => {
            return Err(ServerError::BadRequest(
                "content_markdown requires a file doc location".into(),
            ));
        }
        (DocLocation::Reference { href }, None) => {
            let safe_href = validate_safe_external_href(&href, "reference doc href")?;
            DocLocation::Reference { href: safe_href }
        }
    };

    let mut clean_grounds = Vec::with_capacity(req.grounds.len());
    for g in req.grounds {
        match g {
            GroundRef::Url { href } => {
                let safe_href = validate_safe_external_href(&href, "grounds url href")?;
                clean_grounds.push(GroundRef::Url { href: safe_href });
            }
            other => clean_grounds.push(other),
        }
    }

    let doc_id = match req.id {
        Some(id) => id,
        None => DocId::new(unique_id("doc", title, |cand| {
            ds.docs.iter().any(|d| d.id.as_str() == cand)
        })),
    };

    let mut extra = BTreeMap::new();
    let summary = req.summary.trim();
    if !summary.is_empty() {
        extra.insert(
            "summary".into(),
            serde_json::Value::String(summary.to_owned()),
        );
    }

    // Mirror projection's `mark_doc_superseded` so validation sees the superseded
    // previous doc BEFORE writing to disk.
    if let Some(ref old_doc_id) = req.supersedes
        && let Some(old_doc) = ds
            .docs
            .iter_mut()
            .find(|d| &d.id == old_doc_id && &d.project_id == project_id)
    {
        old_doc.version.status = VersionStatus::Superseded;
    }

    let doc = Doc {
        id: doc_id.clone(),
        project_id: project_id.clone(),
        target: req.target,
        kind: req.kind,
        title: title.to_owned(),
        location,
        version: VersionMeta {
            status: VersionStatus::Active,
            supersedes: req.supersedes,
            updated_at: ts.clone(),
            updated_by: by.clone(),
            grounds: clean_grounds,
        },
        archived_at: None,
        extra,
    };

    // If registering a Component Architecture doc that supersedes the component's
    // current arch_doc_id (or sets the first one when none exists), advance
    // `component.arch_doc_id` in the same atomic event batch.
    let mut updated_component = None;
    if doc.kind == DocKind::Architecture
        && let DocTarget::Component(ref comp_id) = doc.target
        && let Some(comp) = ds
            .components
            .iter_mut()
            .find(|c| &c.id == comp_id && &c.project_id == project_id)
        && (doc.version.supersedes == comp.arch_doc_id || comp.arch_doc_id.is_none())
    {
        comp.arch_doc_id = Some(doc_id.clone());
        updated_component = Some(comp.clone());
    }

    let mut seq = last_seq + 1;
    let mut events = Vec::with_capacity(4 + doc.version.grounds.len());
    events.push(EventRecord::from_entity(
        seq,
        ts,
        &by,
        doc.id.as_str(),
        EntityKind::Doc,
        &doc,
    )?);
    seq += 1;

    if let Some(target_id) = doc.target.id_str() {
        events.push(EventRecord::edge(
            seq,
            ts,
            &by,
            doc.id.as_str(),
            Relation::AttachedTo,
            target_id,
            None,
        ));
        seq += 1;
    }

    if let Some(ref old_doc_id) = doc.version.supersedes {
        events.push(EventRecord::edge(
            seq,
            ts,
            &by,
            doc.id.as_str(),
            Relation::Supersedes,
            old_doc_id.as_str(),
            None,
        ));
        seq += 1;
    }

    for ground in &doc.version.grounds {
        if let GroundRef::EntityRef { id: entity_id, .. } = ground
            && !entity_id.trim().is_empty()
        {
            events.push(EventRecord::edge(
                seq,
                ts,
                &by,
                doc.id.as_str(),
                Relation::Grounds,
                entity_id.as_str(),
                Some(serde_json::to_value(ground)?),
            ));
            seq += 1;
        }
    }

    if let Some(comp) = updated_component {
        events.push(EventRecord::from_entity(
            seq,
            ts,
            &by,
            comp.id.as_str(),
            EntityKind::Component,
            &comp,
        )?);
    }

    ds.docs.push(doc);
    Ok((events, pending_files, doc_id))
}
