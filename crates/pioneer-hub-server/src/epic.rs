//! Move existing records in one validated event batch. No ID changes or history rewrites.
use crate::{error::ServerError, mutations::build_create_story};
use pioneer_hub_contract::{
    CreateStoryRequest, DataSet, EntityKind, Epic, EpicId, EventRecord, ProjectId, Rank, Relation,
    StoryId, StoryKind, TaskId, TaskKind, Timestamp,
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SplitEpic {
    pub project_id: ProjectId,
    source: EpicId,
    slug: String,
    title: String,
    stories: Vec<StoryId>,
    /// A standalone chore can travel into a new maintenance story.
    chore: Option<TaskId>,
    by: String,
}

pub fn split(
    pid: &ProjectId,
    req: SplitEpic,
    ds: &mut DataSet,
    last: u64,
    ts: &Timestamp,
) -> Result<(Vec<EventRecord>, Epic), ServerError> {
    let bad = |msg: &str| ServerError::BadRequest(msg.into());
    let slug = req.slug;
    if slug.is_empty()
        || slug.len() > 64
        || !slug
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        || req.title.trim().is_empty()
        || req.by.trim().is_empty()
        || req.stories.is_empty()
    {
        return Err(bad("Expected a slug, title, author and stories"));
    }
    let id = EpicId::new(format!("epic-{slug}"));
    if ds.epics.iter().any(|e| e.id == id || e.slug == slug) {
        return Err(bad("Epic already exists"));
    }
    let epic = Epic {
        id,
        project_id: pid.clone(),
        slug,
        title: req.title.trim().into(),
        summary: String::new(),
        sort_order: ds
            .epics
            .iter()
            .map(|e| e.sort_order)
            .max()
            .unwrap_or_default()
            .saturating_add(1),
        archived_at: None,
        extra: Default::default(),
    };
    let by = req.by.as_str();
    let mut events = vec![EventRecord::from_entity(
        last + 1,
        ts,
        by,
        epic.id.as_str(),
        EntityKind::Epic,
        &epic,
    )?];
    ds.epics.push(epic.clone());

    let move_parent =
        |events: &mut Vec<EventRecord>, node: EventRecord, src: &str, old: &str, new: &str| {
            let seq = last + events.len() as u64 + 1;
            events.push(node);
            events.push(EventRecord::end(
                seq + 1,
                ts,
                by,
                src,
                Relation::BelongsTo,
                old,
            ));
            events.push(EventRecord::edge(
                seq + 2,
                ts,
                by,
                src,
                Relation::BelongsTo,
                new,
                None,
            ));
        };
    for sid in req.stories {
        let story = ds
            .stories
            .iter_mut()
            .find(|s| {
                s.id == sid
                    && s.epic_id == req.source
                    && s.project_id == *pid
                    && s.archived_at.is_none()
            })
            .ok_or_else(|| bad("Story missing or no longer in source epic"))?;
        story.epic_id = epic.id.clone();
        let node = EventRecord::from_entity(
            last + events.len() as u64 + 1,
            ts,
            by,
            sid.as_str(),
            EntityKind::Story,
            story,
        )?;
        move_parent(
            &mut events,
            node,
            sid.as_str(),
            req.source.as_str(),
            epic.id.as_str(),
        );
    }
    if let Some(tid) = req.chore {
        let index = ds
            .tasks
            .iter()
            .position(|t| {
                t.id == tid
                    && t.project_id == *pid
                    && t.kind == TaskKind::Chore
                    && t.archived_at.is_none()
            })
            .ok_or_else(|| bad("Expected an active chore"))?;
        let old = ds.tasks[index].story_id.clone();
        let parent = ds
            .stories
            .iter()
            .find(|s| {
                s.id == old
                    && s.epic_id == req.source
                    && s.kind == StoryKind::Chores
                    && s.archived_at.is_none()
            })
            .ok_or_else(|| bad("Chore outside source maintenance story"))?;
        let create = CreateStoryRequest {
            project_id: pid.clone(),
            id: Some(StoryId::new(format!(
                "story-{}-maintenance-{}",
                epic.slug, parent.release_id
            ))),
            epic_id: epic.id.clone(),
            release_id: parent.release_id.clone(),
            component_ids: parent.component_ids.clone(),
            kind: StoryKind::Chores,
            rank: Rank::Should,
            title: format!("{} · Chores & Stability", epic.title),
            goal: format!("Maintain {}", epic.title),
            done_when: "All attached maintenance checks pass.".into(),
            flag_name: None,
            by: by.into(),
        };
        let (new_events, new) =
            build_create_story(pid, create, ds, last + events.len() as u64, ts)?;
        events.extend(new_events);
        let task = &mut ds.tasks[index];
        task.story_id = new.clone();
        task.sort_order = 1;
        let node = EventRecord::from_entity(
            last + events.len() as u64 + 1,
            ts,
            by,
            tid.as_str(),
            EntityKind::Task,
            task,
        )?;
        move_parent(&mut events, node, tid.as_str(), old.as_str(), new.as_str());
    }
    Ok((events, epic))
}
