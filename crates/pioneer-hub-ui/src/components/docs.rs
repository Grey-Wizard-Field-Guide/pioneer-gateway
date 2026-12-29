//! View 6: Split-Pane Docs & Map Reader + Automatic Work Appendix (`Epics -> Stories -> Tasks`).
//!
//! - Left collapsible tree rail (~286px) with unmistakable 3-level hierarchy:
//!   Top-level group bands (`Living Architecture`, `Active Plans & Charters`,
//!   `Legacy Reference (:8440)`, and automatic `Work Appendix`) -> Nested target/Epic
//!   sub-group micro-bands -> Indented rows with vertical guide lines, live search
//!   (matching docs, epics, stories, tasks & `R#` refs), `Show superseded (N)` and
//!   quiet `Show done (N)` toggles (both OFF by default).
//! - Right full-height reading pane with unified `ReaderItem` (`Doc`, `Epic`, `Story`, `Task`),
//!   in-pane `← Back` history stack, calm Epic/Story/Task dossiers, interactive 8-stage Story
//!   strip, live Feature Flag, inline Active Plan Markdown, interactive Decisions & Task stage
//!   cycling, collapsible "On this page" TOC, `:8440` Reference cards, and clickable Grounds strip.

use std::collections::{BTreeMap, HashSet};

use dioxus::prelude::*;
use super::ticket::TicketId;
use pioneer_hub_contract::{
    Decision, DecisionTarget, Doc, DocKind, DocLocation, DocTarget, EntityKind, Epic, FlagState,
    GroundRef, Story, StoryStage, Task, TaskKind, TaskStage, UpdateStoryRequest, VersionStatus,
};

use crate::api::HubBundle;
use crate::components::common::{DecisionBriefCard, RefText, StoryStagePill, TaskStagePill};
use crate::dom;
use crate::graph::{
    decision_story_id, default_doc_id, doc_external_href, doc_kind_label, doc_kind_pill_class,
    doc_location_text, doc_summary, doc_target_label, doc_version_chain, epic_color,
    epic_owners_label, epic_short, find_latest_doc_in_chain, format_short_date,
    is_doc_superseded_or_archived, rank_label, story_active_plan_doc, story_rank_word,
    story_stage_dot_class, story_try_note, task_done_when, task_kind_label, task_stage_dot_class,
    truncate_chars, version_status_dot_class, version_status_label, version_status_pill_class,
};
use crate::markdown::{MarkdownBody, TocHeading, extract_headings};
use crate::state::{ActiveView, DrawerTab, HubState, ReaderItem};

#[derive(Clone, Copy, PartialEq, Eq)]
enum TopGroup {
    Architecture,
    Plans,
    Reference,
}

impl TopGroup {
    const ALL: [Self; 3] = [Self::Architecture, Self::Plans, Self::Reference];

    fn key(self) -> &'static str {
        match self {
            Self::Architecture => "grp-arch",
            Self::Plans => "grp-plans",
            Self::Reference => "grp-ref",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Architecture => "Living Architecture",
            Self::Plans => "Active Plans & Charters",
            Self::Reference => "Legacy Reference (:8440)",
        }
    }

    fn for_doc(doc: &Doc) -> Self {
        match doc.kind {
            DocKind::Architecture => Self::Architecture,
            DocKind::Plan | DocKind::Spec => Self::Plans,
            DocKind::Reference => Self::Reference,
        }
    }
}

#[derive(Clone, PartialEq)]
struct RailRow {
    doc: Doc,
    indented_superseded: bool,
    sub_label: String,
}

#[derive(Clone, PartialEq)]
struct SubGroupBucket {
    key: String,
    label: String,
    rows: Vec<RailRow>,
}

#[derive(Clone, PartialEq)]
struct WorkStoryNode {
    story: Story,
    tasks: Vec<Task>,
    total_tasks: usize,
    done_tasks: usize,
    auto_expand_tasks: bool,
}

#[derive(Clone, PartialEq)]
struct WorkEpicNode {
    epic: Epic,
    stories: Vec<WorkStoryNode>,
}

struct WorkAppendixTree {
    epics: Vec<WorkEpicNode>,
    visible_stories: usize,
    done_stories_in_release: usize,
    search_hits: usize,
}

fn subgroup_for_doc(group: TopGroup, doc: &Doc) -> Option<(u8, String, String)> {
    if let Some(custom) = doc
        .extra
        .get("subgroup")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some((
            0,
            format!("{}-sub-{}", group.key(), custom.to_ascii_lowercase()),
            custom.to_owned(),
        ));
    }

    match group {
        TopGroup::Architecture => {
            let (ord, slug, label) = match &doc.target {
                DocTarget::Project(_) => (0, "project", "Project"),
                DocTarget::Component(_) => (1, "components", "Components"),
                DocTarget::Epic(_) => (2, "epics", "Epics"),
                DocTarget::Story(_) => (3, "stories", "Stories"),
                DocTarget::Reference => (4, "reference", "Reference"),
            };
            Some((ord, format!("{}-sub-{slug}", group.key()), label.to_owned()))
        }
        TopGroup::Plans => {
            let (ord, slug, label) = match &doc.target {
                DocTarget::Project(_) => (0, "project", "Project & Charters"),
                DocTarget::Epic(_) => (1, "epics", "Epic Plans"),
                DocTarget::Story(_) => (2, "stories", "Story Plans"),
                DocTarget::Component(_) => (3, "components", "Component Specs"),
                DocTarget::Reference => (4, "reference", "Reference"),
            };
            Some((ord, format!("{}-sub-{slug}", group.key()), label.to_owned()))
        }
        TopGroup::Reference => None,
    }
}

fn concise_target_sub_label(doc: &Doc, bundle: &HubBundle) -> String {
    match &doc.target {
        DocTarget::Project(pid) => bundle
            .projects
            .iter()
            .find(|p| &p.id == pid)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| pid.as_str().to_owned()),
        DocTarget::Component(cid) => bundle
            .components
            .iter()
            .find(|cv| &cv.component.id == cid)
            .map(|cv| cv.component.name.clone())
            .unwrap_or_else(|| cid.as_str().to_owned()),
        DocTarget::Epic(eid) => bundle
            .epics
            .iter()
            .find(|ev| &ev.epic.id == eid)
            .map(|ev| ev.epic.title.clone())
            .unwrap_or_else(|| eid.as_str().to_owned()),
        DocTarget::Story(sid) => bundle
            .stories
            .iter()
            .find(|s| &s.id == sid)
            .map(|s| truncate_chars(&s.title, 34))
            .unwrap_or_else(|| sid.as_str().to_owned()),
        DocTarget::Reference => "External :8440 library".to_owned(),
    }
}

fn doc_matches_query(doc: &Doc, bundle: &HubBundle, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    let target_lbl = doc_target_label(doc, bundle).to_ascii_lowercase();
    let loc = doc_location_text(doc).to_ascii_lowercase();
    let kind = doc_kind_label(doc.kind).to_ascii_lowercase();
    let summary = doc_summary(doc)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let status = version_status_label(doc.version.status).to_ascii_lowercase();

    doc.title.to_ascii_lowercase().contains(query_lower)
        || doc.id.as_str().to_ascii_lowercase().contains(query_lower)
        || summary.contains(query_lower)
        || target_lbl.contains(query_lower)
        || loc.contains(query_lower)
        || kind.contains(query_lower)
        || status.contains(query_lower)
        || doc
            .version
            .updated_by
            .to_ascii_lowercase()
            .contains(query_lower)
}

fn epic_matches_query(epic: &Epic, bundle: &HubBundle, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    let owners = epic_owners_label(epic, bundle).to_ascii_lowercase();
    epic.title.to_ascii_lowercase().contains(query_lower)
        || epic.id.as_str().to_ascii_lowercase().contains(query_lower)
        || epic.slug.to_ascii_lowercase().contains(query_lower)
        || epic.summary.to_ascii_lowercase().contains(query_lower)
        || owners.contains(query_lower)
}

fn story_matches_query(story: &Story, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    story.title.to_ascii_lowercase().contains(query_lower)
        || story.id.as_str().to_ascii_lowercase().contains(query_lower)
        || story.summary.to_ascii_lowercase().contains(query_lower)
        || story.stage.label().to_ascii_lowercase().contains(query_lower)
        || story
            .release_id
            .as_str()
            .to_ascii_lowercase()
            .contains(query_lower)
}

fn task_matches_query(task: &Task, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    task.title.to_ascii_lowercase().contains(query_lower)
        || task.id.as_str().to_ascii_lowercase().contains(query_lower)
        || task
            .source_ref
            .as_deref()
            .is_some_and(|sr| sr.to_ascii_lowercase().contains(query_lower))
        || task
            .owner
            .as_deref()
            .is_some_and(|o| o.to_ascii_lowercase().contains(query_lower))
        || task.stage.label().to_ascii_lowercase().contains(query_lower)
}

fn build_work_appendix(
    bundle: &HubBundle,
    release_id: &str,
    show_done: bool,
    query_lower: &str,
) -> WorkAppendixTree {
    let release_stories: Vec<&Story> = bundle
        .stories
        .iter()
        .filter(|s| release_id == "all" || s.release_id.as_str() == release_id)
        .collect();

    let done_stories_in_release = release_stories.iter().filter(|s| s.stage.is_done()).count();

    let mut sorted_epics: Vec<&Epic> = bundle.epics.iter().map(|ev| &ev.epic).collect();
    sorted_epics.sort_by(|a, b| a.sort_order.cmp(&b.sort_order).then_with(|| a.id.cmp(&b.id)));

    let mut epics_out = Vec::new();
    let mut visible_stories = 0usize;
    let mut search_hits = 0usize;

    for epic in sorted_epics {
        let epic_hit = !query_lower.is_empty() && epic_matches_query(epic, bundle, query_lower);

        let mut epic_stories: Vec<&Story> = release_stories
            .iter()
            .copied()
            .filter(|s| s.epic_id == epic.id && (show_done || !s.stage.is_done()))
            .collect();
        epic_stories.sort_by(|a, b| {
            a.sort_order
                .cmp(&b.sort_order)
                .then_with(|| a.rank.cmp(&b.rank))
                .then_with(|| a.id.cmp(&b.id))
        });

        let mut story_nodes = Vec::new();
        for s in epic_stories {
            let mut all_tasks: Vec<Task> = bundle
                .tasks
                .iter()
                .filter(|t| t.story_id == s.id)
                .cloned()
                .collect();
            all_tasks.sort_by(|a, b| a.sort_order.cmp(&b.sort_order).then_with(|| a.id.cmp(&b.id)));

            let total_tasks = all_tasks.len();
            let done_tasks = all_tasks.iter().filter(|t| t.stage.is_done()).count();

            if query_lower.is_empty() {
                story_nodes.push(WorkStoryNode {
                    story: s.clone(),
                    tasks: all_tasks,
                    total_tasks,
                    done_tasks,
                    auto_expand_tasks: false,
                });
            } else {
                let story_hit = story_matches_query(s, query_lower);
                let matching_tasks: Vec<Task> = all_tasks
                    .iter()
                    .filter(|t| task_matches_query(t, query_lower))
                    .cloned()
                    .collect();

                if epic_hit || story_hit || !matching_tasks.is_empty() {
                    if story_hit {
                        search_hits += 1;
                    }
                    search_hits += matching_tasks.len();

                    let auto_expand_tasks = !matching_tasks.is_empty();
                    let display_tasks = if !matching_tasks.is_empty() && !story_hit && !epic_hit {
                        matching_tasks
                    } else {
                        all_tasks
                    };

                    story_nodes.push(WorkStoryNode {
                        story: s.clone(),
                        tasks: display_tasks,
                        total_tasks,
                        done_tasks,
                        auto_expand_tasks,
                    });
                }
            }
        }

        if epic_hit {
            search_hits += 1;
        }

        let include_epic = if !query_lower.is_empty() {
            epic_hit || !story_nodes.is_empty()
        } else if release_id == "all" {
            !story_nodes.is_empty() || done_stories_in_release == 0
        } else {
            !story_nodes.is_empty()
        };

        if include_epic {
            visible_stories += story_nodes.len();
            epics_out.push(WorkEpicNode {
                epic: epic.clone(),
                stories: story_nodes,
            });
        }
    }

    WorkAppendixTree {
        epics: epics_out,
        visible_stories,
        done_stories_in_release,
        search_hits,
    }
}

/// Arrange docs within a list so that when `show_superseded` is ON, older superseded
/// versions appear indented directly beneath the active doc that supersedes them.
fn arrange_rows(
    docs: &[Doc],
    bundle: &HubBundle,
    show_superseded: bool,
    query_lower: &str,
) -> Vec<RailRow> {
    let mut active_docs: Vec<&Doc> = docs
        .iter()
        .filter(|d| !is_doc_superseded_or_archived(d))
        .collect();
    active_docs.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.id.cmp(&b.id)));

    let mut old_docs: Vec<&Doc> = docs
        .iter()
        .filter(|d| is_doc_superseded_or_archived(d))
        .collect();
    old_docs.sort_by(|a, b| {
        b.version
            .updated_at
            .cmp(&a.version.updated_at)
            .then_with(|| a.title.cmp(&b.title))
    });

    let mut rows = Vec::new();
    let mut placed_old: HashSet<String> = HashSet::new();

    for active in active_docs {
        let mut child_olds: Vec<&Doc> = Vec::new();
        if show_superseded {
            let mut cur_prev = active.version.supersedes.clone();
            let mut guard = HashSet::new();
            while let Some(prev_id) = cur_prev {
                if !guard.insert(prev_id.as_str().to_owned()) {
                    break;
                }
                if let Some(found) = old_docs.iter().copied().find(|d| d.id == prev_id) {
                    if doc_matches_query(found, bundle, query_lower) {
                        child_olds.push(found);
                    }
                    placed_old.insert(found.id.as_str().to_owned());
                    cur_prev = found.version.supersedes.clone();
                } else {
                    break;
                }
            }
        }

        let active_matches = doc_matches_query(active, bundle, query_lower);
        if active_matches || !child_olds.is_empty() {
            rows.push(RailRow {
                doc: active.clone(),
                indented_superseded: false,
                sub_label: concise_target_sub_label(active, bundle),
            });
            for old in child_olds {
                rows.push(RailRow {
                    doc: old.clone(),
                    indented_superseded: true,
                    sub_label: concise_target_sub_label(old, bundle),
                });
            }
        }
    }

    if show_superseded {
        for old in old_docs {
            if !placed_old.contains(old.id.as_str()) && doc_matches_query(old, bundle, query_lower)
            {
                rows.push(RailRow {
                    doc: old.clone(),
                    indented_superseded: true,
                    sub_label: concise_target_sub_label(old, bundle),
                });
            }
        }
    }

    rows
}

fn reader_item_label(item: &ReaderItem, bundle: &HubBundle) -> String {
    match item {
        ReaderItem::Doc(id) => bundle
            .docs
            .iter()
            .find(|d| d.id.as_str() == id)
            .map(|d| d.title.clone())
            .unwrap_or_else(|| id.clone()),
        ReaderItem::Epic(id) => bundle
            .epics
            .iter()
            .find(|ev| ev.epic.id.as_str() == id)
            .map(|ev| ev.epic.title.clone())
            .unwrap_or_else(|| id.clone()),
        ReaderItem::Story(id) => bundle
            .stories
            .iter()
            .find(|s| s.id.as_str() == id)
            .map(|s| s.title.clone())
            .unwrap_or_else(|| id.clone()),
        ReaderItem::Task { task_id, .. } => bundle
            .tasks
            .iter()
            .find(|t| t.id.as_str() == task_id)
            .map(|t| match &t.source_ref {
                Some(sr) => format!("{sr} · {}", t.title),
                None => t.title.clone(),
            })
            .unwrap_or_else(|| task_id.clone()),
    }
}

#[component]
pub fn DocsView(mut state: HubState) -> Element {
    let mut tree_open = use_signal(|| false);
    let mut outline_open = use_signal(|| false);
    use_effect(move || {
        let _item = state.reader_item.read();
        tree_open.set(false);
        outline_open.set(false);
    });
    let mut copied_sha = use_signal(|| false);
    let mut copied_url = use_signal(|| false);

    // Auto-select the default doc (or first epic if no docs) when opening `Docs & Map`
    // with no valid ReaderItem selected, and ensure live doc/plan markdown is loaded.
    use_effect(move || {
        let bundle = state.bundle.read();
        let cur_item = state.reader_item.read().clone();
        let valid_item = match &cur_item {
            Some(ReaderItem::Doc(id)) => bundle.docs.iter().any(|d| d.id.as_str() == id),
            Some(ReaderItem::Epic(id)) => bundle.epics.iter().any(|ev| ev.epic.id.as_str() == id),
            Some(ReaderItem::Story(id)) => bundle.stories.iter().any(|s| s.id.as_str() == id),
            Some(ReaderItem::Task { story_id, task_id }) => bundle
                .tasks
                .iter()
                .any(|t| t.id.as_str() == task_id && t.story_id.as_str() == story_id),
            None => false,
        };

        if !valid_item {
            if let Some(default_id) = default_doc_id(&bundle.docs) {
                drop(bundle);
                state.select_reader_item_initial(ReaderItem::Doc(default_id));
            } else if let Some(first_epic) = bundle.epics.first() {
                let eid = first_epic.epic.id.as_str().to_owned();
                drop(bundle);
                state.select_reader_item_initial(ReaderItem::Epic(eid));
            }
        } else if let Some(ReaderItem::Doc(id)) = cur_item {
            let already_loaded = state
                .reader_doc_content
                .read()
                .as_ref()
                .is_some_and(|(cid, _)| cid == &id);
            let is_loading = *state.reader_doc_loading.read();
            if !already_loaded && !is_loading {
                drop(bundle);
                state.ensure_reader_doc_loaded(id);
            }
        } else if let Some(ReaderItem::Story(sid)) = cur_item {
            let plan_id = state
                .reader_story_detail
                .read()
                .as_ref()
                .and_then(|(dsid, d)| {
                    if dsid == &sid {
                        d.active_plan.as_ref().map(|p| p.id.as_str().to_owned())
                    } else {
                        None
                    }
                })
                .or_else(|| {
                    story_active_plan_doc(&sid, &bundle.docs).map(|d| d.id.as_str().to_owned())
                });
            if let Some(pid) = plan_id {
                let already_loaded = state
                    .reader_doc_content
                    .read()
                    .as_ref()
                    .is_some_and(|(cid, _)| cid == &pid);
                let is_loading = *state.reader_doc_loading.read();
                if !already_loaded && !is_loading {
                    drop(bundle);
                    state.ensure_reader_doc_loaded(pid);
                }
            }
        }
    });

    let bundle = state.bundle.read();
    let search_raw = state.doc_search.read().clone();
    let query_lower = search_raw.trim().to_ascii_lowercase();
    let show_superseded = *state.show_superseded_docs.read();
    let show_done_work = *state.show_done_work.read();
    let collapsed_groups = state.collapsed_doc_groups.read().clone();
    let expanded_stories = state.expanded_work_stories.read().clone();
    let current_release = state.release_id.read().clone();
    let cur_item = state.reader_item.read().clone();
    let toc_collapsed = *state.toc_collapsed.read();

    let superseded_total = bundle
        .docs
        .iter()
        .filter(|d| is_doc_superseded_or_archived(d))
        .count();

    struct GroupView {
        group: TopGroup,
        total_count: usize,
        subgroups: Vec<SubGroupBucket>,
        direct_rows: Vec<RailRow>,
    }

    let mut groups_data: Vec<GroupView> = Vec::new();
    let mut total_docs_visible = 0usize;

    for group in TopGroup::ALL {
        let group_docs: Vec<Doc> = bundle
            .docs
            .iter()
            .filter(|d| TopGroup::for_doc(d) == group)
            .cloned()
            .collect();

        let has_subgroups = group_docs
            .iter()
            .any(|d| subgroup_for_doc(group, d).is_some());

        if has_subgroups {
            let mut bucket_map: Vec<(u8, String, String, Vec<Doc>)> = Vec::new();
            for d in group_docs {
                let (ord, key, label) = subgroup_for_doc(group, &d).unwrap_or_else(|| {
                    (9, format!("{}-sub-other", group.key()), "General".to_owned())
                });
                if let Some(existing) = bucket_map.iter_mut().find(|(_, k, _, _)| k == &key) {
                    existing.3.push(d);
                } else {
                    bucket_map.push((ord, key, label, vec![d]));
                }
            }
            bucket_map.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));

            let mut subgroups = Vec::new();
            let mut g_count = 0usize;
            for (_, key, label, sub_docs) in bucket_map {
                let rows = arrange_rows(&sub_docs, &bundle, show_superseded, &query_lower);
                if !rows.is_empty() {
                    g_count += rows.len();
                    subgroups.push(SubGroupBucket { key, label, rows });
                }
            }
            total_docs_visible += g_count;
            if g_count > 0 || query_lower.is_empty() {
                groups_data.push(GroupView {
                    group,
                    total_count: g_count,
                    subgroups,
                    direct_rows: Vec::new(),
                });
            }
        } else {
            let direct_rows = arrange_rows(&group_docs, &bundle, show_superseded, &query_lower);
            let g_count = direct_rows.len();
            total_docs_visible += g_count;
            if g_count > 0 || query_lower.is_empty() {
                groups_data.push(GroupView {
                    group,
                    total_count: g_count,
                    subgroups: Vec::new(),
                    direct_rows,
                });
            }
        }
    }

    let work_tree = build_work_appendix(&bundle, &current_release, show_done_work, &query_lower);
    let total_search_matches = total_docs_visible + work_tree.search_hits;
    let nothing_visible = if !query_lower.is_empty() {
        total_search_matches == 0
    } else {
        total_docs_visible == 0 && bundle.epics.is_empty() && bundle.stories.is_empty()
    };

    // Determine "On this page" TOC headings (for Doc view OR Story view with inline Active Plan)
    let (toc_headings, toc_id_prefix): (Vec<TocHeading>, String) = match &cur_item {
        Some(ReaderItem::Doc(did)) => {
            let md = state
                .reader_doc_content
                .read()
                .as_ref()
                .and_then(|(cid, res)| {
                    if cid == did {
                        res.as_ref().ok().and_then(|v| {
                            let body = v.content_markdown.as_deref()?;
                            Some(extract_headings(display_body(body, &v.doc.title)))
                        })
                    } else {
                        None
                    }
                });
            (
                md.unwrap_or_default(),
                String::new(),
            )
        }
        Some(ReaderItem::Story(sid)) => {
            let plan_id = state
                .reader_story_detail
                .read()
                .as_ref()
                .and_then(|(dsid, d)| {
                    if dsid == sid {
                        d.active_plan.as_ref().map(|p| p.id.as_str().to_owned())
                    } else {
                        None
                    }
                })
                .or_else(|| {
                    story_active_plan_doc(sid, &bundle.docs).map(|d| d.id.as_str().to_owned())
                });
            let md = plan_id.and_then(|pid| {
                state
                    .reader_doc_content
                    .read()
                    .as_ref()
                    .and_then(|(cid, res)| {
                        if cid == &pid {
                            res.as_ref().ok().and_then(|v| v.content_markdown.clone())
                        } else {
                            None
                        }
                    })
            });
            (
                md.as_deref().map(extract_headings).unwrap_or_default(),
                "plan-".to_owned(),
            )
        }
        _ => (Vec::new(), String::new()),
    };

    let has_toc = !toc_headings.is_empty();

    let match_hint = if !query_lower.is_empty() {
        let word = if total_search_matches == 1 {
            "match"
        } else {
            "matches"
        };
        format!("{total_search_matches} {word}")
    } else {
        String::new()
    };

    let toggle_group = move |key: String| {
        let mut set = state.collapsed_doc_groups.write();
        if set.contains(&key) {
            set.remove(&key);
        } else {
            set.insert(key);
        }
    };

    let toggle_story_expand = move |story_id: String| {
        let mut set = state.expanded_work_stories.write();
        if set.contains(&story_id) {
            set.remove(&story_id);
        } else {
            set.insert(story_id);
        }
    };

    let work_group_key = "grp-work".to_owned();
    let work_collapsed = query_lower.is_empty() && collapsed_groups.contains(&work_group_key);
    let work_chevron = if work_collapsed { "▸" } else { "▾" };
    let show_work_group = !query_lower.is_empty() && (!work_tree.epics.is_empty())
        || query_lower.is_empty();
    let release_badge_label = if current_release == "all" {
        "All".to_owned()
    } else {
        current_release.clone()
    };

    rsx! {
        div { class: "docs-workspace",
            if cfg!(feature="readability") {
                nav { class: "reading-switch", "aria-label": "Reader tools",
                    button { id:"docTreeToggle", class:"btn-compact", "aria-controls":"docsRail",
                        "aria-expanded": tree_open(),
                        onclick:move |_| { outline_open.set(false); tree_open.toggle(); },
                        if tree_open() { "Close documents" } else { "Documents & work" }
                    }
                    if has_toc {
                        button { id:"outlineToggle", class:"btn-compact", "aria-controls":"tocRail",
                            "aria-expanded": outline_open(),
                            onclick:move |_| { tree_open.set(false); outline_open.toggle(); },
                            if outline_open() { "Close outline" } else { "On this page" }
                        }
                    }
                }
            }
            // ==================== LEFT DOCS & WORK APPENDIX TREE RAIL ====================
            aside { class: "docs-rail", id: "docsRail", "data-visible": tree_open().to_string(), "aria-label": "Document and work navigation",
                div { class: "rail-controls",
                    div { class: "search-wrap",
                        span { class: "search-icon", "⌕" }
                        input {
                            r#type: "text",
                            id: "docSearch",
                            class: "search-input",
                            placeholder: "Filter docs, epics, stories, R#…",
                            autocomplete: "off",
                            value: "{search_raw}",
                            oninput: move |ev| state.doc_search.set(ev.value()),
                        }
                        if !search_raw.is_empty() {
                            button {
                                r#type: "button",
                                class: "search-clear visible",
                                title: "Clear search",
                                onclick: move |_| state.doc_search.set(String::new()),
                                "×"
                            }
                        }
                    }

                    div { class: "rail-toggle-row",
                        button {
                            r#type: "button",
                            class: if show_superseded { "toggle-label on" } else { "toggle-label" },
                            role: "switch",
                            "aria-checked": if show_superseded { "true" } else { "false" },
                            onclick: move |_| state.show_superseded_docs.set(!show_superseded),
                            span { class: "toggle-switch" }
                            span {
                                if cfg!(feature="doc_archive") { "Show superseded & archived " } else { "Show superseded " }
                                span { class: "toggle-count", "({superseded_total})" }
                            }
                        }
                        if !match_hint.is_empty() {
                            span { class: "rail-match-hint", "{match_hint}" }
                        }
                    }
                }

                div { class: "rail-tree", id: "railTree",
                    if nothing_visible {
                        div { class: "empty-search",
                            if !query_lower.is_empty() {
                                "No docs or work items match "
                                strong { "\"{search_raw}\"" }
                                "."
                                br {}
                                if (!show_superseded && superseded_total > 0)
                                    || (!show_done_work && work_tree.done_stories_in_release > 0)
                                {
                                    div { style: "margin-top:8px;display:flex;gap:6px;justify-content:center;flex-wrap:wrap;",
                                        if !show_superseded && superseded_total > 0 {
                                            button {
                                                r#type: "button",
                                                class: "toc-toggle-btn",
                                                onclick: move |_| state.show_superseded_docs.set(true),
                                                if cfg!(feature="doc_archive") { "Show superseded & archived ({superseded_total})" } else { "Show superseded ({superseded_total})" }
                                            }
                                        }
                                        if !show_done_work && work_tree.done_stories_in_release > 0 {
                                            button {
                                                r#type: "button",
                                                class: "toc-toggle-btn",
                                                onclick: move |_| state.show_done_work.set(true),
                                                "Show done ({work_tree.done_stories_in_release})"
                                            }
                                        }
                                    }
                                } else {
                                    "Try another keyword, target, or R# reference."
                                }
                            } else {
                                "No documents or work items registered for this project yet."
                            }
                        }
                    } else {
                        // 1..3: Document Groups
                        for gv in groups_data {
                            {
                                let g_key = gv.group.key().to_owned();
                                let g_label = gv.group.label();
                                let is_collapsed = query_lower.is_empty() && collapsed_groups.contains(&g_key);
                                let chevron = if is_collapsed { "▸" } else { "▾" };
                                let g_toggle_key = g_key.clone();
                                let mut toggle_fn = toggle_group;

                                rsx! {
                                    div {
                                        key: "{g_key}",
                                        class: if is_collapsed { "tree-group collapsed" } else { "tree-group" },
                                        button {
                                            r#type: "button",
                                            class: "tree-group-header",
                                            "aria-expanded": if is_collapsed { "false" } else { "true" },
                                            onclick: move |_| toggle_fn(g_toggle_key.clone()),
                                            span { class: "tree-group-left",
                                                span { class: "tree-chevron", "{chevron}" }
                                                span { class: "tree-group-title", "{g_label}" }
                                            }
                                            span { class: "tree-group-count", "{gv.total_count}" }
                                        }

                                        if !is_collapsed {
                                            div { class: "tree-group-items",
                                                if gv.total_count == 0 {
                                                    div { class: "tree-group-empty", "No active documents" }
                                                } else if !gv.subgroups.is_empty() {
                                                    for sg in gv.subgroups {
                                                        {
                                                            let sg_key = sg.key.clone();
                                                            let sg_collapsed = query_lower.is_empty() && collapsed_groups.contains(&sg_key);
                                                            let sg_chev = if sg_collapsed { "▸" } else { "▾" };
                                                            let sg_toggle_key = sg_key.clone();
                                                            let mut sg_toggle_fn = toggle_group;

                                                            rsx! {
                                                                div { key: "{sg_key}", class: "tree-subgroup",
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "tree-subgroup-header",
                                                                        "aria-expanded": if sg_collapsed { "false" } else { "true" },
                                                                        onclick: move |_| sg_toggle_fn(sg_toggle_key.clone()),
                                                                        span { class: "tree-subgroup-left",
                                                                            span { class: "tree-sub-chevron", "{sg_chev}" }
                                                                            span { class: "tree-subgroup-title", "{sg.label}" }
                                                                        }
                                                                        span { class: "tree-subgroup-count", "{sg.rows.len()}" }
                                                                    }
                                                                    if !sg_collapsed {
                                                                        div { class: "tree-guide-list",
                                                                            for row in sg.rows {
                                                                                {
                                                                                    let rkey = format!("dr-{}", row.doc.id);
                                                                                    let is_act = matches!(
                                                                                        cur_item.as_ref(),
                                                                                        Some(ReaderItem::Doc(did)) if did == row.doc.id.as_str()
                                                                                    );
                                                                                    rsx! {
                                                                                        DocRailRow {
                                                                                            key: "{rkey}",
                                                                                            state,
                                                                                            row,
                                                                                            is_active: is_act,
                                                                                            on_pick: move |_| {
                                                                                                copied_sha.set(false);
                                                                                                copied_url.set(false);
                                                                                            },
                                                                                        }
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                } else {
                                                    div { class: "tree-guide-list direct",
                                                        for row in gv.direct_rows {
                                                            {
                                                                let rkey = format!("dr-{}", row.doc.id);
                                                                let is_act = matches!(
                                                                    cur_item.as_ref(),
                                                                    Some(ReaderItem::Doc(did)) if did == row.doc.id.as_str()
                                                                );
                                                                rsx! {
                                                                    DocRailRow {
                                                                        key: "{rkey}",
                                                                        state,
                                                                        row,
                                                                        is_active: is_act,
                                                                        on_pick: move |_| {
                                                                            copied_sha.set(false);
                                                                            copied_url.set(false);
                                                                        },
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // 4: Automatic Project-Agnostic Work Appendix (`Epics -> Stories -> Tasks`)
                        if show_work_group {
                            {
                                let mut work_toggle_fn = toggle_group;
                                let w_key = work_group_key.clone();
                                rsx! {
                                    div {
                                        class: if work_collapsed { "tree-group collapsed" } else { "tree-group" },
                                        button {
                                            r#type: "button",
                                            class: "tree-group-header",
                                            "aria-expanded": if work_collapsed { "false" } else { "true" },
                                            onclick: move |_| work_toggle_fn(w_key.clone()),
                                            span { class: "tree-group-left",
                                                span { class: "tree-chevron", "{work_chevron}" }
                                                span { class: "tree-group-title", "Work Appendix" }
                                            }
                                            span { class: "tree-group-count", "{work_tree.visible_stories}" }
                                        }

                                        if !work_collapsed {
                                            div { class: "tree-group-items",
                                                // Quiet `Show done` toggle + active release indicator
                                                div { class: "work-appendix-bar",
                                                    button {
                                                        r#type: "button",
                                                        class: if show_done_work { "toggle-label compact on" } else { "toggle-label compact" },
                                                        role: "switch",
                                                        "aria-checked": if show_done_work { "true" } else { "false" },
                                                        title: "Include completed Stories in the Work Appendix",
                                                        onclick: move |_| state.show_done_work.set(!show_done_work),
                                                        span { class: "toggle-switch" }
                                                        span {
                                                            "Show done "
                                                            span { class: "toggle-count", "({work_tree.done_stories_in_release})" }
                                                        }
                                                    }
                                                    span { class: "work-rel-tag", title: "Filtered by top-bar Release selector",
                                                        "{release_badge_label}"
                                                    }
                                                }

                                                if work_tree.epics.is_empty() {
                                                    div { class: "tree-group-empty",
                                                        if !show_done_work && work_tree.done_stories_in_release > 0 {
                                                            "All {work_tree.done_stories_in_release} stories here are Done. Toggle Show done to inspect."
                                                        } else {
                                                            "No stories in this release."
                                                        }
                                                    }
                                                } else {
                                                    for epic_node in work_tree.epics {
                                                        {
                                                            let eid = epic_node.epic.id.as_str().to_owned();
                                                            let epic_key = format!("work-epic-{eid}");
                                                            let epic_collapsed = query_lower.is_empty() && collapsed_groups.contains(&epic_key);
                                                            let epic_chev = if epic_collapsed { "▸" } else { "▾" };
                                                            let epic_active = matches!(
                                                                cur_item.as_ref(),
                                                                Some(ReaderItem::Epic(cur_eid)) if cur_eid == &eid
                                                            );
                                                            let epic_hdr_cls = if epic_active {
                                                                "work-epic-header active"
                                                            } else {
                                                                "work-epic-header"
                                                            };
                                                            let toggle_ek = epic_key.clone();
                                                            let mut ep_toggle_fn = toggle_group;
                                                            let open_eid = eid.clone();
                                                            let story_count = epic_node.stories.len();

                                                            rsx! {
                                                                div { key: "we-{eid}", class: "tree-subgroup",
                                                                    div { class: "{epic_hdr_cls}",
                                                                        button {
                                                                            r#type: "button",
                                                                            class: "work-epic-chevron-btn",
                                                                            "aria-expanded": if epic_collapsed { "false" } else { "true" },
                                                                            title: if epic_collapsed { "Expand Epic" } else { "Collapse Epic" },
                                                                            onclick: move |_| ep_toggle_fn(toggle_ek.clone()),
                                                                            "{epic_chev}"
                                                                        }
                                                                        button {
                                                                            r#type: "button",
                                                                            class: "work-epic-title-btn",
                                                                            title: "Open Epic: {epic_node.epic.title}",
                                                                            onclick: move |_| {
                                                                                copied_sha.set(false);
                                                                                copied_url.set(false);
                                                                                state.select_reader_item(ReaderItem::Epic(open_eid.clone()));
                                                                            },
                                                                            "{epic_node.epic.title}"
                                                                        }
                                                                        span { class: "tree-subgroup-count", "{story_count}" }
                                                                    }

                                                                    if !epic_collapsed {
                                                                        div { class: "tree-guide-list",
                                                                            if epic_node.stories.is_empty() {
                                                                                div { class: "tree-group-empty", "No active stories" }
                                                                            } else {
                                                                                for snode in epic_node.stories {
                                                                                    {
                                                                                        let sid = snode.story.id.as_str().to_owned();
                                                                                        let has_tasks = !snode.tasks.is_empty();
                                                                                        let is_story_expanded = snode.auto_expand_tasks
                                                                                            || expanded_stories.contains(&sid);
                                                                                        let story_chev = if is_story_expanded { "▾" } else { "▸" };
                                                                                        let is_story_active = matches!(
                                                                                            cur_item.as_ref(),
                                                                                            Some(ReaderItem::Story(cur_sid)) if cur_sid == &sid
                                                                                        );
                                                                                        let srow_cls = if is_story_active {
                                                                                            "work-story-row active"
                                                                                        } else {
                                                                                            "work-story-row"
                                                                                        };
                                                                                        let sdot_cls = story_stage_dot_class(snode.story.stage);
                                                                                        let sstage_lbl = snode.story.stage.label();
                                                                                        let is_blocked = snode.story.blocked_reason.is_some();
                                                                                        let exp_sid = sid.clone();
                                                                                        let open_sid = sid.clone();
                                                                                        let mut st_toggle_fn = toggle_story_expand;

                                                                                        rsx! {
                                                                                            div { key: "ws-{sid}", class: "work-story-node",
                                                                                                div { class: "{srow_cls}",
                                                                                                    if has_tasks {
                                                                                                        button {
                                                                                                            r#type: "button",
                                                                                                            class: "work-story-chevron-btn",
                                                                                                            "aria-expanded": if is_story_expanded { "true" } else { "false" },
                                                                                                            title: if is_story_expanded { "Hide tasks" } else { "Show tasks ({snode.total_tasks})" },
                                                                                                            onclick: move |_| st_toggle_fn(exp_sid.clone()),
                                                                                                            "{story_chev}"
                                                                                                        }
                                                                                                    } else {
                                                                                                        span { class: "work-story-chevron-spacer", "·" }
                                                                                                    }
                                                                                                    button {
                                                                                                        r#type: "button",
                                                                                                        class: "work-story-btn",
                                                                                                        title: "{snode.story.title} ({sstage_lbl})",
                                                                                                        onclick: move |_| {
                                                                                                            copied_sha.set(false);
                                                                                                            copied_url.set(false);
                                                                                                            state.select_reader_item(ReaderItem::Story(open_sid.clone()));
                                                                                                        },
                                                                                                        span { class: "work-story-title", "{snode.story.title}" }
                                                                                                        span { class: "work-story-meta",
                                                                                                            span { class: "work-stage-dot {sdot_cls}" }
                                                                                                            span { class: "work-stage-text", "{sstage_lbl}" }
                                                                                                            if snode.total_tasks > 0 {
                                                                                                                span { class: "work-task-prog", "· {snode.done_tasks}/{snode.total_tasks}" }
                                                                                                            }
                                                                                                            if is_blocked {
                                                                                                                span { class: "work-blocked-tag", "blocked" }
                                                                                                            }
                                                                                                        }
                                                                                                    }
                                                                                                }

                                                                                                if is_story_expanded && has_tasks {
                                                                                                    div { class: "tree-guide-list work-task-list",
                                                                                                        for task in snode.tasks {
                                                                                                            {
                                                                                                                let tid = task.id.as_str().to_owned();
                                                                                                                let task_sid = sid.clone();
                                                                                                                let is_task_active = matches!(
                                                                                                                    cur_item.as_ref(),
                                                                                                                    Some(ReaderItem::Task { task_id, .. }) if task_id == &tid
                                                                                                                );
                                                                                                                let trow_cls = if is_task_active {
                                                                                                                    "work-task-row active"
                                                                                                                } else {
                                                                                                                    "work-task-row"
                                                                                                                };
                                                                                                                let tdot_cls = task_stage_dot_class(task.stage);
                                                                                                                let tstage_lbl = task.stage.label();

                                                                                                                rsx! {
                                                                                                                    button {
                                                                                                                        key: "wt-{tid}",
                                                                                                                        r#type: "button",
                                                                                                                        class: "{trow_cls}",
                                                                                                                        title: "{task.title} ({tstage_lbl})",
                                                                                                                        onclick: move |_| {
                                                                                                                            copied_sha.set(false);
                                                                                                                            copied_url.set(false);
                                                                                                                            state.select_reader_item(ReaderItem::Task {
                                                                                                                                story_id: task_sid.clone(),
                                                                                                                                task_id: tid.clone(),
                                                                                                                            });
                                                                                                                        },
                                                                                                                        span { class: "work-stage-dot {tdot_cls}", title: "{tstage_lbl}" }
                                                                                                                        if let Some(ref sr) = task.source_ref {
                                                                                                                            span { class: "work-task-ref", "{sr}" }
                                                                                                                        }
                                                                                                                        span { class: "work-task-title", "{task.title}" }
                                                                                                                    }
                                                                                                                }
                                                                                                            }
                                                                                                        }
                                                                                                    }
                                                                                                }
                                                                                            }
                                                                                        }
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // ==================== RIGHT FULL-HEIGHT READING PANE ====================
            section { class: "reader-shell", "aria-label": "Document and work reader",
                div { class: "reader-scroll", id: "readerScroll",
                    match cur_item {
                        Some(ReaderItem::Doc(doc_id)) => rsx! {
                            DocReaderView {
                                state,
                                doc_id,
                                has_toc,
                                copied_sha,
                                copied_url,
                            }
                        },
                        Some(ReaderItem::Epic(epic_id)) => rsx! {
                            EpicReaderView { state, epic_id }
                        },
                        Some(ReaderItem::Story(story_id)) => rsx! {
                            StoryReaderView { state, story_id, has_toc }
                        },
                        Some(ReaderItem::Task { story_id, task_id }) => rsx! {
                            TaskReaderView { state, story_id, task_id }
                        },
                        None => rsx! {
                            div { class: "reader-empty",
                                div { style: "font-size:15px;font-weight:600;color:var(--text-bright);margin-bottom:6px;",
                                    "Select a document or work item to read"
                                }
                                div { style: "font-size:13px;color:var(--text-muted);",
                                    "Choose any living architecture doc, active plan, legacy reference, or Work Appendix epic/story/task from the tree rail."
                                }
                            }
                        },
                    }
                }

                // ==================== COLLAPSIBLE "ON THIS PAGE" TOC ====================
                if has_toc {
                    aside {
                        class: if toc_collapsed { "toc-rail collapsed" } else { "toc-rail" },
                        id: "tocRail", "data-visible": outline_open().to_string(),
                        "aria-label": "On this page",
                        div { class: "toc-heading", "On this page" }
                        nav { class: "toc-list",
                            for h in toc_headings {
                                {
                                    let target_id = format!("{toc_id_prefix}{}", h.id);
                                    let lvl_cls = match h.level {
                                        1 => "toc-link level-1",
                                        2 => "toc-link level-2",
                                        3 => "toc-link level-3",
                                        _ => "toc-link level-4",
                                    };
                                    rsx! {
                                        button {
                                            key: "toc-{target_id}",
                                            r#type: "button",
                                            class: "{lvl_cls}",
                                            onclick: move |_| { outline_open.set(false); dom::scroll_to_heading(&target_id); },
                                            "{h.text}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Shared `← Back` button driven by `HubState::reader_history`.
#[component]
fn ReaderBackButton(state: HubState) -> Element {
    #[cfg(feature="deep_links")]
    if (state.nav.back)(){
        return rsx!{button{class:"back-btn reader-back-btn",onclick:move |_|crate::links::back(state),"← Back"}};
    }
    let history = state.reader_history.read();
    let Some(prev) = history.last() else {
        return rsx! {};
    };
    let bundle = state.bundle.read();
    let tip = format!("Back to: {}", reader_item_label(prev, &bundle));

    rsx! {
        button {
            r#type: "button",
            class: "back-btn reader-back-btn",
            title: "{tip}",
            onclick: move |_| state.reader_navigate_back(),
            "← Back"
        }
    }
}

// ===========================================================================
// RIGHT-PANE VIEW 1: Document Reader (`ReaderItem::Doc`)
// ===========================================================================

#[component]
fn DocReaderView(
    mut state: HubState,
    doc_id: String,
    has_toc: bool,
    mut copied_sha: Signal<bool>,
    mut copied_url: Signal<bool>,
) -> Element {
    let bundle = state.bundle.read();
    let toc_collapsed = *state.toc_collapsed.read();
    let selected_doc = bundle
        .docs
        .iter()
        .find(|d| d.id.as_str() == doc_id)
        .cloned();

    let Some(doc) = selected_doc else {
        return rsx! {
            div { class: "reader-empty",
                div { style: "font-size:15px;font-weight:600;color:var(--text-bright);margin-bottom:6px;",
                    "Document not found"
                }
                div { style: "font-size:13px;color:var(--text-muted);",
                    "This document is not present in the active project."
                }
            }
        };
    };

    let reader_loading = *state.reader_doc_loading.read();
    let reader_result = state
        .reader_doc_content
        .read()
        .as_ref()
        .and_then(|(cid, res)| {
            if cid == &doc_id {
                Some(res.clone())
            } else {
                None
            }
        });
    let loaded_view = match &reader_result {
        Some(Ok(v)) => Some(v.clone()),
        _ => None,
    };

    let active_doc = loaded_view
        .as_ref()
        .map(|v| v.doc.clone())
        .unwrap_or(doc);
    let group = TopGroup::for_doc(&active_doc);
    let subgroup_lbl = subgroup_for_doc(group, &active_doc)
        .map(|(_, _, lbl)| lbl)
        .unwrap_or_else(|| doc_kind_label(active_doc.kind).to_owned());

    let explicit_sup_by = loaded_view
        .as_ref()
        .and_then(|v| v.superseded_by.as_ref())
        .map(|id| id.as_str());
    let latest_successor =
        find_latest_doc_in_chain(active_doc.id.as_str(), &bundle.docs, explicit_sup_by);
    let version_chain = doc_version_chain(&active_doc, &bundle.docs, explicit_sup_by);

    let status_lbl = version_status_label(active_doc.version.status);
    let status_cls = version_status_pill_class(active_doc.version.status);
    let kind_lbl = doc_kind_label(active_doc.kind);
    let kind_cls = doc_kind_pill_class(active_doc.kind);
    let updated_date = format_short_date(&active_doc.version.updated_at);
    let updated_by = if active_doc.version.updated_by.trim().is_empty() {
        "unknown".to_owned()
    } else {
        active_doc.version.updated_by.clone()
    };
    let target_lbl = doc_target_label(&active_doc, &bundle);
    let doc_target = active_doc.target.clone();
    let target_clickable = !matches!(doc_target, DocTarget::Reference);
    let target_tip = match &doc_target {
        DocTarget::Story(_) => "Open this Story in the Docs & Map reader",
        DocTarget::Epic(_) => "Open this Epic in the Docs & Map reader",
        DocTarget::Component(_) => "Jump to Components view",
        DocTarget::Project(_) => "Jump to Releases view",
        DocTarget::Reference => "External legacy reference library",
    };

    let board_jump_story_id = match &doc_target {
        DocTarget::Story(sid) => Some(sid.as_str().to_owned()),
        _ => None,
    };

    let file_meta = match &active_doc.location {
        DocLocation::File { path, sha256 } => Some((path.clone(), sha256.clone())),
        DocLocation::Reference { .. } => None,
    };

    let is_reference_doc = matches!(active_doc.location, DocLocation::Reference { .. })
        || (loaded_view
            .as_ref()
            .is_some_and(|v| v.content_markdown.is_none() && v.reference_href.is_some()));
    let ref_href = loaded_view
        .as_ref()
        .and_then(|v| v.reference_href.clone())
        .or_else(|| doc_external_href(&active_doc));

    let retry_doc_id = active_doc.id.as_str().to_owned();
    let doc_grounds = active_doc.version.grounds.clone();
    let doc_summary_opt = doc_summary(&active_doc);

    rsx! {
        article { class: "reader-inner",
            div { class: "reader-crumb-row",
                div { class: "reader-crumb-left",
                    ReaderBackButton { state }
                    div { class: "crumbs",
                        span { "Docs & Map" }
                        span { class: "crumb-sep", "/" }
                        span { "{group.label()}" }
                        span { class: "crumb-sep", "/" }
                        span { class: "crumb-current", "{subgroup_lbl}" }
                    }
                }
                div { class: "reader-crumb-actions",
                    if let Some(bsid) = board_jump_story_id {
                        button {
                            r#type: "button",
                            class: "board-jump-btn",
                            title: "Jump to this Story on the Cockpit board",
                            onclick: move |_| state.open_story_on_board(bsid.clone(), None),
                            "Open on Board →"
                        }
                    }
                    if has_toc {
                        button {
                            r#type: "button",
                            class: "toc-toggle-btn",
                            "aria-controls":"tocRail",
                            "aria-expanded":!toc_collapsed,
                            onclick: move |_| state.toc_collapsed.set(!toc_collapsed),
                            if toc_collapsed { "Show outline" } else { "Hide outline" }
                        }
                    }
                }
            }

            if active_doc.version.status == VersionStatus::Superseded || latest_successor.is_some() {
                div { class: "superseded-banner", role: "alert",
                    div { class: "superseded-banner-text",
                        span { class: "superseded-banner-icon", "⚠" }
                        div {
                            if let Some(ref cur) = latest_successor {
                                if cfg!(feature="readability") {
                                    strong { "Superseded · {active_doc.id}" }
                                    if let Some(next) = crate::graph::find_doc_successor(active_doc.id.as_str(), &bundle.docs, explicit_sup_by) {
                                        div { "Replaced by {next.id} · {next.version.updated_at} · {next.version.updated_by}" }
                                    }
                                    div { "Current · {cur.id}" }
                                } else {
                                strong { "Superseded by {cur.title}" }
                                " — replaced on {format_short_date(&cur.version.updated_at)} by "
                                code { "{cur.version.updated_by}" }
                                ". You are reading a historical snapshot."
                                }
                            } else {
                                if cfg!(feature="readability") { code { "{active_doc.id} · " } }
                                strong { "Superseded document" }
                                " — this document has been marked superseded."
                            }
                        }
                    }
                    if let Some(ref cur) = latest_successor {
                        {
                            let cur_id = cur.id.as_str().to_owned();
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "superseded-jump-btn",
                                    onclick: move |_| {
                                        copied_sha.set(false);
                                        copied_url.set(false);
                                        state.select_doc(cur_id.clone());
                                    },
                                    "Jump to current →"
                                }
                            }
                        }
                    }
                }
            } else if !cfg!(feature="doc_archive") && active_doc.version.status == VersionStatus::Archived {
                div { class: "archived-banner", role: "status",
                    span { "Archived document — kept for historical reference." }
                }
            }

            if cfg!(feature="readability") {
                ReadingHeader { key:"{active_doc.project_id}/{active_doc.id}", state, doc:active_doc.clone(), chain:version_chain.clone() }
            } else {
            header { class: "doc-header",
                div { class: "doc-title-row",
                    {
                        #[cfg(feature="deep_links")]
                        let links = rsx! { crate::links::CopyLink { state } };
                        #[cfg(not(feature="deep_links"))]
                        let links = rsx! {};
                        links
                    }
                    if cfg!(feature = "hub_copyable_ids") { TicketId { key: "ref-{active_doc.project_id}-{active_doc.id}", project: active_doc.project_id.to_string(), kind: "doc", id: active_doc.id.to_string() } }
                    h1 { class: "doc-title", "{active_doc.title}" }
                    if cfg!(feature="diagrams") {
                        {
                            let export_href = crate::api::hub_api_url(&format!(
                                "api/docs/{}/export?project={}",
                                crate::api::encode_param(active_doc.id.as_str()),
                                crate::api::encode_param(active_doc.project_id.as_str()),
                            ));
                            rsx! {
                                a { class:"pill", href:"{export_href}", download:"hub-document.html", "Save offline" }
                            }
                        }
                    }
                    div { class: "doc-badges",
                        span { class: "pill {status_cls}",
                            span { class: "dot" }
                            "{status_lbl}"
                        }
                        span { class: "pill {kind_cls}", "{kind_lbl}" }
                    }
                }

                div { class: "doc-meta-row",
                    span {
                        "Updated "
                        strong { "{updated_date}" }
                        " by "
                        code { class: "meta-inline-code", "{updated_by}" }
                    }
                    if let Some((ref path, ref sha)) = file_meta {
                        span { class: "meta-sep", "·" }
                        span { class: "meta-path", title: "{path}", "{path}" }
                        if !sha.is_empty() {
                            {
                                let short_sha: String = sha.chars().take(8).collect();
                                let full_sha = sha.clone();
                                let is_copied = *copied_sha.read();
                                rsx! {
                                    span { class: "meta-sep", "·" }
                                    button {
                                        r#type: "button",
                                        class: "meta-hash",
                                        title: "Click to copy full SHA-256: {full_sha}",
                                        onclick: move |_| {
                                            dom::copy_to_clipboard(&full_sha);
                                            copied_sha.set(true);
                                        },
                                        if is_copied {
                                            "sha256: copied ✓"
                                        } else {
                                            "sha256: {short_sha}…"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    span { class: "meta-sep", "·" }
                    if target_clickable {
                        button {
                            r#type: "button",
                            class: "target-pill",
                            title: "{target_tip}",
                            onclick: move |_| {
                                navigate_to_doc_target(state, &doc_target);
                            },
                            span { "{target_lbl}" }
                            span { "↗" }
                        }
                    } else {
                        span { class: "pill cyan", "{target_lbl}" }
                    }
                }

                if version_chain.len() > 1 {
                    div { class: "version-strip",
                        span { class: "version-strip-label", "Version chain" }
                        for (idx, v_doc) in version_chain.iter().enumerate() {
                            {
                                let vid = v_doc.id.as_str().to_owned();
                                let is_sel = vid == active_doc.id.as_str();
                                let is_cur = !is_doc_superseded_or_archived(v_doc);
                                let v_cls = if is_sel {
                                    if is_cur {
                                        "ver-pill selected-current"
                                    } else {
                                        "ver-pill selected-superseded"
                                    }
                                } else {
                                    "ver-pill"
                                };
                                let rel_tag = if idx == 0 && is_cur {
                                    "Current"
                                } else if v_doc.version.supersedes.as_ref() == Some(&active_doc.id) {
                                    "Superseded by"
                                } else if active_doc.version.supersedes.as_ref() == Some(&v_doc.id) {
                                    "Supersedes"
                                } else {
                                    version_status_label(v_doc.version.status)
                                };
                                let v_date = format_short_date(&v_doc.version.updated_at);
                                let v_title = truncate_chars(&v_doc.title, 26);

                                rsx! {
                                    span {
                                        key: "vp-{vid}",
                                        style: "display:inline-flex;align-items:center;gap:7px;",
                                        if idx > 0 {
                                            span { class: "ver-arrow", "←" }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "{v_cls}",
                                            title: "{v_doc.title} ({version_status_label(v_doc.version.status)} · {v_date})",
                                            onclick: move |_| {
                                                copied_sha.set(false);
                                                copied_url.set(false);
                                                state.select_doc(vid.clone());
                                            },
                                            span { "{rel_tag}" }
                                            span { class: "ver-pill-sep", "·" }
                                            span { "{v_title}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            }
            if is_reference_doc {
                div { class: "legacy-card",
                    div { class: "legacy-top",
                        div { style: "min-width:0;flex:1;",
                            span { class: "pill cyan", style: "margin-bottom:8px;", "Legacy Reference · :8440" }
                            h2 { style: "margin:4px 0 0;font-size:18px;color:var(--text-bright);",
                                "{active_doc.title}"
                            }
                            if let Some(ref href) = ref_href {
                                div { class: "legacy-url-pill", "{href}" }
                            }
                        }
                        if let Some(ref href) = ref_href {
                            {
                                let copy_href = href.clone();
                                let is_url_copied = *copied_url.read();
                                let safe_external = crate::markdown::is_safe_http_href(href);
                                rsx! {
                                    div { style: "display:flex;gap:8px;align-items:center;flex-wrap:wrap;",
                                        if safe_external {
                                            a {
                                                class: "btn-primary-8440",
                                                href: "{href}",
                                                target: "_blank",
                                                rel: "noopener noreferrer",
                                                "Open Reference (:8440) ↗"
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "toc-toggle-btn",
                                            style: "padding:8px 11px;",
                                            onclick: move |_| {
                                                dom::copy_to_clipboard(&copy_href);
                                                copied_url.set(true);
                                            },
                                            if is_url_copied { "Copied ✓" } else { "Copy URL" }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if let Some(ref summary) = doc_summary_opt {
                        p { class: "legacy-summary", "{summary}" }
                    } else {
                        p { class: "legacy-summary",
                            "Curated reference link hosted on the untouched legacy :8440 documentation server. Open it directly in a new tab while keeping full version & provenance links inside Pioneer Hub."
                        }
                    }

                    div { class: "legacy-meta-grid",
                        div { class: "legacy-meta-box",
                            div { class: "legacy-meta-k", "Target" }
                            div { class: "legacy-meta-v", "{target_lbl}" }
                        }
                        div { class: "legacy-meta-box",
                            div { class: "legacy-meta-k", "Updated" }
                            div { class: "legacy-meta-v", "{updated_date}" }
                        }
                        div { class: "legacy-meta-box",
                            div { class: "legacy-meta-k", "Maintained By" }
                            div { class: "legacy-meta-v", "{updated_by}" }
                        }
                    }
                }
            } else if reader_loading && loaded_view.is_none() {
                div { class: "reader-status-card", "Loading document content…" }
            } else if let Some(Err(ref err)) = reader_result {
                div { class: "reader-error-card",
                    div { style: "margin-bottom:8px;", "Could not load document: {err}" }
                    button {
                        r#type: "button",
                        class: "btn-compact",
                        onclick: move |_| state.ensure_reader_doc_loaded(retry_doc_id.clone()),
                        "Retry"
                    }
                }
            } else if let Some(ref view) = loaded_view {
                if let Some(ref md) = view.content_markdown {
                    MarkdownBody { state, content: display_body(md, &active_doc.title).to_owned() }
                } else {
                    div { class: "reader-status-card",
                        "No markdown body stored on disk for "
                        code { "{doc_location_text(&active_doc)}" }
                        "."
                    }
                }
            } else {
                div { class: "reader-status-card", "Loading document content…" }
            }

            if !cfg!(feature="readability") { GroundsStrip { state, grounds: doc_grounds } }
        }
    }
}

// ===========================================================================
// RIGHT-PANE VIEW 2: Epic Dossier (`ReaderItem::Epic`)
// ===========================================================================

#[component]
fn EpicReaderView(state: HubState, epic_id: String) -> Element {
    let bundle = state.bundle.read();
    let current_release = state.release_id.read().clone();

    let Some(epic_view) = bundle
        .epics
        .iter()
        .find(|ev| ev.epic.id.as_str() == epic_id)
        .cloned()
    else {
        return rsx! {
            div { class: "reader-empty",
                div { style: "font-size:15px;font-weight:600;color:var(--text-bright);margin-bottom:6px;",
                    "Epic not found"
                }
            }
        };
    };

    let epic = &epic_view.epic;
    let color = epic_color(epic);
    let short_lbl = epic_short(epic);
    let owners = epic_owners_label(epic, &bundle);

    let mut all_stories: Vec<Story> = bundle
        .stories
        .iter()
        .filter(|s| s.epic_id == epic.id)
        .cloned()
        .collect();
    all_stories.sort_by(|a, b| {
        a.release_id
            .cmp(&b.release_id)
            .then_with(|| a.sort_order.cmp(&b.sort_order))
            .then_with(|| a.rank.cmp(&b.rank))
            .then_with(|| a.id.cmp(&b.id))
    });

    let stories_done = all_stories.iter().filter(|s| s.stage.is_done()).count();
    let stories_blocked = all_stories
        .iter()
        .filter(|s| s.blocked_reason.is_some())
        .count();

    let story_id_set: HashSet<&str> = all_stories.iter().map(|s| s.id.as_str()).collect();
    let total_tasks = bundle
        .tasks
        .iter()
        .filter(|t| story_id_set.contains(t.story_id.as_str()))
        .count();
    let done_tasks = bundle
        .tasks
        .iter()
        .filter(|t| story_id_set.contains(t.story_id.as_str()) && t.stage.is_done())
        .count();

    // Release breakdown across all releases touched by this Epic
    let mut release_order: Vec<(String, String)> = bundle
        .releases
        .iter()
        .map(|rv| (rv.release.id.as_str().to_owned(), rv.release.name.clone()))
        .collect();
    for s in &all_stories {
        if !release_order
            .iter()
            .any(|(rid, _)| rid == s.release_id.as_str())
        {
            release_order.push((
                s.release_id.as_str().to_owned(),
                s.release_id.as_str().to_owned(),
            ));
        }
    }

    struct ReleaseSummaryRow {
        id: String,
        name: String,
        total_stories: usize,
        done_stories: usize,
        blocked_stories: usize,
        total_tasks: usize,
        done_tasks: usize,
        stage_counts: BTreeMap<StoryStage, usize>,
        is_active_filter: bool,
    }

    let mut release_rows = Vec::new();
    for (rid, rname) in release_order {
        let r_stories: Vec<&Story> = all_stories
            .iter()
            .filter(|s| s.release_id.as_str() == rid)
            .collect();
        if r_stories.is_empty() {
            continue;
        }
        let r_sids: HashSet<&str> = r_stories.iter().map(|s| s.id.as_str()).collect();
        let mut stage_counts = BTreeMap::new();
        let mut r_done = 0usize;
        let mut r_blocked = 0usize;
        for s in &r_stories {
            *stage_counts.entry(s.stage).or_insert(0) += 1;
            if s.stage.is_done() {
                r_done += 1;
            }
            if s.blocked_reason.is_some() {
                r_blocked += 1;
            }
        }
        let r_tasks_total = bundle
            .tasks
            .iter()
            .filter(|t| r_sids.contains(t.story_id.as_str()))
            .count();
        let r_tasks_done = bundle
            .tasks
            .iter()
            .filter(|t| r_sids.contains(t.story_id.as_str()) && t.stage.is_done())
            .count();

        release_rows.push(ReleaseSummaryRow {
            is_active_filter: current_release != "all" && current_release == rid,
            id: rid,
            name: rname,
            total_stories: r_stories.len(),
            done_stories: r_done,
            blocked_stories: r_blocked,
            total_tasks: r_tasks_total,
            done_tasks: r_tasks_done,
            stage_counts,
        });
    }

    let epic_docs: Vec<Doc> = bundle
        .docs
        .iter()
        .filter(|d| matches!(&d.target, DocTarget::Epic(eid) if eid == &epic.id))
        .cloned()
        .collect();

    let epic_decisions: Vec<Decision> = bundle
        .decisions
        .iter()
        .filter(|d| matches!(&d.target, DecisionTarget::Epic(eid) if eid == &epic.id))
        .cloned()
        .collect();

    let open_epic_decs = epic_decisions.iter().filter(|d| d.is_open()).count();

    rsx! {
        article { class: "reader-inner",
            div { class: "reader-crumb-row",
                div { class: "reader-crumb-left",
                    ReaderBackButton { state }
                    div { class: "crumbs",
                        span { "Docs & Map" }
                        span { class: "crumb-sep", "/" }
                        span { "Work Appendix" }
                        span { class: "crumb-sep", "/" }
                        span { class: "crumb-current", "{epic.title}" }
                    }
                }
                div { class: "reader-crumb-actions",
                    button {
                        r#type: "button",
                        class: "board-jump-btn",
                        title: "Jump to Cockpit grouped by Epic",
                        onclick: move |_| state.open_epic_on_board(epic_id.clone()),
                        "Open on Board →"
                    }
                }
            }

            header { class: "doc-header",
                div { class: "doc-title-row",
                    h1 { class: "doc-title", "{epic.title}" }
                    div { class: "doc-badges",
                        span {
                            class: "epic-pill",
                            style: "color:{color};background:{color}18;border-color:{color}44;font-size:11px;padding:2px 9px;",
                            "Epic · {short_lbl}"
                        }
                    }
                }

                div { class: "doc-meta-row",
                    span {
                        "Owner: "
                        strong { "{owners}" }
                    }
                    span { class: "meta-sep", "·" }
                    span { class: "pill", "{stories_done}/{all_stories.len()} stories done" }
                    span { class: "pill", "{done_tasks}/{total_tasks} tasks done" }
                    if stories_blocked > 0 {
                        span { class: "pill red", "{stories_blocked} blocked" }
                    }
                    if open_epic_decs > 0 {
                        span { class: "pill amber", "{open_epic_decs} open decision(s)" }
                    }
                }

                if !epic.summary.trim().is_empty() {
                    div { class: "work-goal-callout",
                        div { class: "work-callout-k", "Goal" }
                        div { class: "work-callout-v",
                            RefText { state, text: epic.summary.clone() }
                        }
                    }
                }
            }

            // Release Breakdown Summary
            if !release_rows.is_empty() {
                section { class: "work-section",
                    div { class: "work-section-head",
                        h2 { class: "work-section-title", "Release Breakdown" }
                        span { class: "work-section-sub", "{release_rows.len()} release(s)" }
                    }
                    div { class: "release-breakdown-grid",
                        for rrow in release_rows {
                            {
                                let card_cls = if rrow.is_active_filter {
                                    "release-breakdown-card active-filter"
                                } else {
                                    "release-breakdown-card"
                                };
                                rsx! {
                                    div { key: "rb-{rrow.id}", class: "{card_cls}",
                                        div { class: "rb-top",
                                            span { class: "pill mono blue", "{rrow.name}" }
                                            span { class: "rb-ratio", "{rrow.done_stories}/{rrow.total_stories} stories" }
                                        }
                                        div { class: "rb-tasks",
                                            "{rrow.done_tasks}/{rrow.total_tasks} tasks done"
                                            if rrow.blocked_stories > 0 {
                                                span { style: "color:var(--red);margin-left:6px;", "· {rrow.blocked_stories} blocked" }
                                            }
                                        }
                                        div { class: "rb-stages",
                                            for (st, cnt) in rrow.stage_counts {
                                                span { key: "rbs-{rrow.id}-{st.label()}", class: "rb-stage-chip",
                                                    span { class: "work-stage-dot {story_stage_dot_class(st)}" }
                                                    "{st.label()} {cnt}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Clickable Stories List
            section { class: "work-section",
                div { class: "work-section-head",
                    h2 { class: "work-section-title", "Stories ({all_stories.len()})" }
                    if current_release != "all" {
                        span { class: "work-section-sub", "Showing all releases in this Epic (active filter: {current_release})" }
                    }
                }
                if all_stories.is_empty() {
                    div { class: "reader-status-card", "No stories linked to this Epic yet." }
                } else {
                    div { class: "work-list",
                        for st in all_stories {
                            {
                                let sid = st.id.as_str().to_owned();
                                let st_tasks: Vec<&Task> = bundle
                                    .tasks
                                    .iter()
                                    .filter(|t| t.story_id == st.id)
                                    .collect();
                                let st_done = st_tasks.iter().filter(|t| t.stage.is_done()).count();
                                let rank_lbl = rank_label(st.rank);
                                let rel_lbl = st.release_id.as_str().to_owned();
                                let is_other_rel =
                                    current_release != "all" && current_release != rel_lbl;
                                let item_cls = if is_other_rel {
                                    "work-list-card muted-rel"
                                } else {
                                    "work-list-card"
                                };

                                rsx! {
                                    button {
                                        key: "es-{sid}",
                                        r#type: "button",
                                        class: "{item_cls}",
                                        onclick: move |_| {
                                            state.select_reader_item(ReaderItem::Story(sid.clone()));
                                        },
                                        div { class: "work-list-card-top",
                                            span { class: "work-list-card-title", "{st.title}" }
                                            div { class: "work-list-card-pills",
                                                span { class: "pill mono", "{rel_lbl}" }
                                                span { class: "pill amber", "{rank_lbl}" }
                                                StoryStagePill { stage: st.stage }
                                            }
                                        }
                                        div { class: "work-list-card-foot",
                                            span { class: "work-list-card-meta",
                                                "{st_done}/{st_tasks.len()} tasks done"
                                            }
                                            if let Some(ref br) = st.blocked_reason {
                                                span { class: "work-list-card-blocked",
                                                    "⚠ Blocked: {truncate_chars(br, 64)}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Epic-Targeted Docs
            if !epic_docs.is_empty() {
                section { class: "work-section",
                    div { class: "work-section-head",
                        h2 { class: "work-section-title", "Epic Documents ({epic_docs.len()})" }
                    }
                    div { class: "work-list",
                        for doc in epic_docs {
                            {
                                let did = doc.id.as_str().to_owned();
                                let st_cls = version_status_pill_class(doc.version.status);
                                let st_lbl = version_status_label(doc.version.status);
                                let k_cls = doc_kind_pill_class(doc.kind);
                                let k_lbl = doc_kind_label(doc.kind);
                                let loc = doc_location_text(&doc);
                                rsx! {
                                    button {
                                        key: "ed-{did}",
                                        r#type: "button",
                                        class: "work-list-card",
                                        onclick: move |_| state.select_doc(did.clone()),
                                        div { class: "work-list-card-top",
                                            span { class: "work-list-card-title", "{doc.title}" }
                                            div { class: "work-list-card-pills",
                                                span { class: "pill {st_cls}", "{st_lbl}" }
                                                span { class: "pill {k_cls}", "{k_lbl}" }
                                            }
                                        }
                                        div { class: "work-list-card-foot",
                                            span { class: "meta-path", "{loc}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Epic-Targeted Decisions
            if !epic_decisions.is_empty() {
                section { class: "work-section",
                    div { class: "work-section-head",
                        h2 { class: "work-section-title", "Epic Decisions ({epic_decisions.len()})" }
                    }
                    div { class: "work-decisions-stack",
                        for dec in epic_decisions {
                            DecisionBriefCard { key: "edec-{dec.id}", state, decision: dec }
                        }
                    }
                }
            }
        }
    }
}

// ===========================================================================
// RIGHT-PANE VIEW 3: Continuous Story Reader (`ReaderItem::Story`)
// ===========================================================================

#[component]
fn StoryReaderView(mut state: HubState, story_id: String, has_toc: bool) -> Element {
    let bundle = state.bundle.read();
    let saving = *state.saving.read();
    let toc_collapsed = *state.toc_collapsed.read();

    let detail = state
        .reader_story_detail
        .read()
        .as_ref()
        .and_then(|(sid, d)| if sid == &story_id { Some(d.clone()) } else { None });

    let story = detail
        .as_ref()
        .map(|d| d.story.clone())
        .or_else(|| {
            bundle
                .stories
                .iter()
                .find(|s| s.id.as_str() == story_id)
                .cloned()
        });

    let Some(s) = story else {
        return rsx! {
            div { class: "reader-empty",
                div { style: "font-size:15px;font-weight:600;color:var(--text-bright);margin-bottom:6px;",
                    "Story not found"
                }
            }
        };
    };

    let epic = bundle
        .epics
        .iter()
        .find(|ev| ev.epic.id == s.epic_id)
        .map(|ev| ev.epic.clone());
    let epic_col = epic
        .as_ref()
        .map(epic_color)
        .unwrap_or_else(|| "#7aa2f7".to_owned());
    let epic_title = epic
        .as_ref()
        .map(|e| e.title.clone())
        .unwrap_or_else(|| s.epic_id.as_str().to_owned());
    let epic_id_str = s.epic_id.as_str().to_owned();

    let graph = state.graph_for_filtered();
    let is_crit = graph.is_critical(s.id.as_str());
    let rank_word = story_rank_word(&s);
    let try_note = story_try_note(&s);
    let stage_idx = StoryStage::ALL
        .iter()
        .position(|st| *st == s.stage)
        .unwrap_or(0);
    let cur_stage = s.stage;

    // Story's single live Feature Flag
    let live_flag: Option<FlagState> = detail
        .as_ref()
        .and_then(|d| d.flag.clone())
        .or_else(|| {
            s.flag_name.as_ref().map(|fname| {
                bundle
                    .live
                    .flags
                    .iter()
                    .find(|f| f.name == *fname)
                    .cloned()
                    .unwrap_or(FlagState {
                        name: fname.clone(),
                        on_test: None,
                        on_prod: None,
                        source: None,
                    })
            })
        });

    // Components with optional arch doc link
    let components_meta: Vec<(String, String, Option<String>)> = s
        .component_ids
        .iter()
        .map(|cid| {
            bundle
                .components
                .iter()
                .find(|cv| &cv.component.id == cid)
                .map(|cv| {
                    let doc_id = cv
                        .arch_doc
                        .as_ref()
                        .map(|d| d.id.as_str().to_owned())
                        .or_else(|| {
                            cv.component
                                .arch_doc_id
                                .as_ref()
                                .map(|id| id.as_str().to_owned())
                        });
                    (cid.as_str().to_owned(), cv.component.name.clone(), doc_id)
                })
                .unwrap_or_else(|| (cid.as_str().to_owned(), cid.as_str().to_owned(), None))
        })
        .collect();

    // Active Plan doc + loaded markdown
    let active_plan: Option<Doc> = detail
        .as_ref()
        .and_then(|d| d.active_plan.clone())
        .or_else(|| story_active_plan_doc(&story_id, &bundle.docs).cloned());

    let plan_doc_id = active_plan.as_ref().map(|d| d.id.as_str().to_owned());
    let plan_loading = *state.reader_doc_loading.read();
    let plan_result = plan_doc_id.as_ref().and_then(|pid| {
        state
            .reader_doc_content
            .read()
            .as_ref()
            .and_then(|(cid, res)| if cid == pid { Some(res.clone()) } else { None })
    });

    // Other docs attached to this Story (excluding the active plan already rendered inline)
    let other_story_docs: Vec<Doc> = bundle
        .docs
        .iter()
        .filter(|d| {
            matches!(&d.target, DocTarget::Story(sid) if sid == &s.id)
                && plan_doc_id.as_deref() != Some(d.id.as_str())
        })
        .cloned()
        .collect();

    // Decisions attached to this Story
    let decisions: Vec<Decision> = detail
        .as_ref()
        .map(|d| d.decisions.clone())
        .unwrap_or_else(|| {
            bundle
                .decisions
                .iter()
                .filter(|d| decision_story_id(d) == Some(s.id.as_str()))
                .cloned()
                .collect()
        });

    // Tasks underneath
    let mut tasks: Vec<Task> = detail
        .as_ref()
        .map(|d| d.tasks.clone())
        .unwrap_or_else(|| {
            bundle
                .tasks
                .iter()
                .filter(|t| t.story_id == s.id)
                .cloned()
                .collect()
        });
    tasks.sort_by(|a, b| a.sort_order.cmp(&b.sort_order).then_with(|| a.id.cmp(&b.id)));
    let done_tasks = tasks.iter().filter(|t| t.stage.is_done()).count();

    let board_sid = story_id.clone();
    let crumb_eid = epic_id_str.clone();
    let badge_eid = epic_id_str.clone();

    rsx! {
        article { class: "reader-inner",
            // Breadcrumb & Header actions
            div { class: "reader-crumb-row",
                div { class: "reader-crumb-left",
                    ReaderBackButton { state }
                    div { class: "crumbs",
                        span { "Docs & Map" }
                        span { class: "crumb-sep", "/" }
                        span { "Work Appendix" }
                        span { class: "crumb-sep", "/" }
                        button {
                            r#type: "button",
                            class: "crumb-link",
                            onclick: move |_| {
                                state.select_reader_item(ReaderItem::Epic(crumb_eid.clone()));
                            },
                            "{epic_title}"
                        }
                        span { class: "crumb-sep", "/" }
                        span { class: "crumb-current", "Story" }
                    }
                }
                div { class: "reader-crumb-actions",
                    button {
                        r#type: "button",
                        class: "board-jump-btn",
                        title: "Jump to Cockpit with this Story Drawer open",
                        onclick: move |_| state.open_story_on_board(board_sid.clone(), None),
                        "Open on Board →"
                    }
                    if has_toc {
                        button {
                            r#type: "button",
                            class: "toc-toggle-btn",
                            "aria-controls":"tocRail",
                            "aria-expanded":!toc_collapsed,
                            onclick: move |_| state.toc_collapsed.set(!toc_collapsed),
                            if toc_collapsed { "Show outline" } else { "Hide outline" }
                        }
                    }
                }
            }

            // Story Header + 7-Stage Strip + Blocked Banner + Feature Flag
            header { class: "doc-header",
                div { class: "doc-title-row",
                    if cfg!(feature = "hub_copyable_ids") { TicketId { key: "ref-{s.project_id}-{s.id}", project: s.project_id.to_string(), kind: "story", id: s.id.to_string() } }
                    h1 { class: "doc-title", "{s.title}" }
                    div { class: "doc-badges",
                        StoryStagePill { stage: s.stage }
                    }
                }

                div { class: "doc-meta-row",
                    button {
                        r#type: "button",
                        class: "epic-pill clickable-pill",
                        style: "color:{epic_col};background:{epic_col}18;border-color:{epic_col}44;",
                        title: "Open Epic: {epic_title}",
                        onclick: move |_| {
                            state.select_reader_item(ReaderItem::Epic(badge_eid.clone()));
                        },
                        "{epic_title}"
                    }
                    span { class: "pill mono", "Release · {s.release_id}" }
                    span { class: "pill amber", "{rank_word}" }
                    if is_crit {
                        span { class: "pill crit", "⚡ Critical Path" }
                    }
                    for (cid, cname, arch_did) in components_meta {
                        if let Some(did) = arch_did {
                            button {
                                key: "sc-{cid}",
                                r#type: "button",
                                class: "pill blue clickable-pill",
                                title: "Open {cname} architecture doc",
                                onclick: move |_| state.select_doc(did.clone()),
                                "{cname} ↗"
                            }
                        } else {
                            span { key: "sc-{cid}", class: "pill blue", "{cname}" }
                        }
                    }
                }

                // Interactive 8-stage strip
                div {
                    class: "stage-strip reader-stage-strip",
                    title: "Click any stage to move this Story immediately",
                    for (idx, st) in StoryStage::ALL.iter().enumerate() {
                        {
                            let target_stage = *st;
                            let step_cls = if idx < stage_idx {
                                "stage-step stage-step-btn passed"
                            } else if idx == stage_idx {
                                "stage-step stage-step-btn current"
                            } else {
                                "stage-step stage-step-btn"
                            };
                            let click_sid = story_id.clone();
                            rsx! {
                                button {
                                    key: "rst-{idx}",
                                    r#type: "button",
                                    class: "{step_cls}",
                                    disabled: saving,
                                    title: "Move to {target_stage.label()}",
                                    onclick: move |_| {
                                        if target_stage != cur_stage {
                                            state.update_story(
                                                click_sid.clone(),
                                                UpdateStoryRequest {
                                                    epic_id:None, delivery_notes:None, test_steps:None,
                                                    project_id: state.active_project_id(),
                                                    stage: Some(target_stage),
                                                    title: None,
                                                    summary: None,
                                                    done_when: None,
                                                    release_id: None,
                                                    rank: None,
                                                    depends_on: None,
                                                    sort_order: None,
                                                    blocked_reason: None,
                                                    try_note: None,
                                                    flag_name: None,
                                                    by: "owner".to_owned(),
                                                },
                                            );
                                        }
                                    },
                                    "{target_stage.label()}"
                                }
                            }
                        }
                    }
                }

                // Inline Blocked Banner
                if let Some(ref reason) = s.blocked_reason {
                    div { class: "reader-blocked-banner", role: "alert",
                        strong { "Blocked by: " }
                        span {
                            RefText { state, text: reason.clone() }
                        }
                    }
                }

                // Story's single live Feature Flag
                div { class: "reader-flag-strip",
                    span { class: "reader-flag-k", "Feature Flag" }
                    if let Some(ref fl) = live_flag {
                        {
                            let test_cls = if fl.on_test == Some(true) { "pill green" } else { "pill" };
                            let prod_cls = if fl.on_prod == Some(true) { "pill green" } else { "pill" };
                            let test_lbl = if fl.on_test == Some(true) { "Test: ON" } else { "Test: OFF" };
                            let prod_lbl = if fl.on_prod == Some(true) { "Prod: ON" } else { "Prod: OFF" };
                            let src_lbl = fl.source.as_deref().unwrap_or("default OFF");
                            rsx! {
                                span { class: "pill mono purple", "⚑ {fl.name}" }
                                span { class: "{test_cls}", "{test_lbl}" }
                                span { class: "{prod_cls}", "{prod_lbl}" }
                                span { class: "reader-flag-src", "({src_lbl})" }
                            }
                        }
                    } else {
                        span { class: "reader-flag-none", "No feature flag required for this Story" }
                    }
                }
            }

            // Goal, Done When, Try Note
            section { class: "work-section",
                div { class: "story-brief-card",
                    if !s.summary.trim().is_empty() {
                        div { class: "story-brief-block",
                            div { class: "work-callout-k", "Goal" }
                            div { class: "story-brief-text",
                                RefText { state, text: s.summary.clone() }
                            }
                        }
                    }
                    if !s.done_when.trim().is_empty() {
                        div { class: "story-brief-block done-when",
                            div { class: "work-callout-k", "Done when" }
                            div { class: "story-brief-text",
                                RefText { state, text: s.done_when.clone() }
                            }
                        }
                    }
                    if let Some(ref tn) = try_note {
                        div { class: "story-brief-block try-note",
                            div { class: "work-callout-k", "Try note" }
                            div { class: "story-brief-text",
                                RefText { state, text: tn.clone() }
                            }
                        }
                    }
                }
            }

            // Active Plan Markdown rendered inline
            if let Some(plan_doc) = active_plan {
                {
                    let open_plan_id = plan_doc.id.as_str().to_owned();
                    let retry_plan_id = plan_doc.id.as_str().to_owned();
                    let plan_status_cls = version_status_pill_class(plan_doc.version.status);
                    let plan_status_lbl = version_status_label(plan_doc.version.status);
                    let plan_date = format_short_date(&plan_doc.version.updated_at);
                    let plan_chain_len = doc_version_chain(&plan_doc, &bundle.docs, None).len();
                    let open_btn_lbl = if plan_chain_len > 1 {
                        format!("Open full Doc & version chain ({plan_chain_len}) →")
                    } else {
                        "Open full Doc →".to_owned()
                    };

                    rsx! {
                        section { class: "work-section",
                            div { class: "story-plan-box",
                                div { class: "story-plan-head",
                                    div { class: "story-plan-title-wrap",
                                        span { class: "pill purple", "{doc_kind_label(plan_doc.kind)}" }
                                        span { class: "story-plan-title", "{plan_doc.title}" }
                                        span { class: "pill {plan_status_cls}", "{plan_status_lbl}" }
                                        span { class: "story-plan-date", "Updated {plan_date}" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "toc-toggle-btn",
                                        onclick: move |_| state.select_doc(open_plan_id.clone()),
                                        "{open_btn_lbl}"
                                    }
                                }
                                div { class: "story-plan-body",
                                    if let Some(Ok(ref view)) = plan_result {
                                        if let Some(ref md) = view.content_markdown {
                                            MarkdownBody {
                                                state,
                                                content: md.clone(),
                                                id_prefix: "plan-".to_owned(),
                                            }
                                        } else {
                                            div { class: "reader-status-card",
                                                "No markdown body stored on disk for "
                                                code { "{doc_location_text(&plan_doc)}" }
                                                "."
                                            }
                                        }
                                    } else if let Some(Err(ref err)) = plan_result {
                                        div { class: "reader-error-card",
                                            div { style: "margin-bottom:8px;", "Could not load plan: {err}" }
                                            button {
                                                r#type: "button",
                                                class: "btn-compact",
                                                onclick: move |_| state.ensure_reader_doc_loaded(retry_plan_id.clone()),
                                                "Retry"
                                            }
                                        }
                                    } else if plan_loading {
                                        div { class: "reader-status-card", "Loading active plan…" }
                                    } else {
                                        div { class: "reader-status-card", "Loading active plan…" }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if !other_story_docs.is_empty() {
                section { class: "work-section",
                    div { class: "work-section-head",
                        h2 { class: "work-section-title", "Other Story Documents ({other_story_docs.len()})" }
                    }
                    div { class: "grounds-pills",
                        for od in other_story_docs {
                            {
                                let odid = od.id.as_str().to_owned();
                                let st_lbl = version_status_label(od.version.status);
                                rsx! {
                                    button {
                                        key: "osd-{odid}",
                                        r#type: "button",
                                        class: "ground-pill entity clickable",
                                        onclick: move |_| state.select_doc(odid.clone()),
                                        span { class: "ground-kind", "{st_lbl}" }
                                        span { "{od.title} ↗" }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Linked Decisions (interactive via DecisionBriefCard)
            if !decisions.is_empty() {
                section { class: "work-section",
                    div { class: "work-section-head",
                        h2 { class: "work-section-title", "Linked Decisions ({decisions.len()})" }
                    }
                    div { class: "work-decisions-stack",
                        for dec in decisions {
                            DecisionBriefCard { key: "sdec-{dec.id}", state, decision: dec }
                        }
                    }
                }
            }

            // Tasks Underneath
            section { class: "work-section",
                div { class: "work-section-head",
                    h2 { class: "work-section-title", "Tasks Underneath ({tasks.len()})" }
                    span { class: "work-section-sub", "{done_tasks}/{tasks.len()} done · click stage pill to advance" }
                }
                if tasks.is_empty() {
                    div { class: "reader-status-card", "No tasks recorded under this Story yet." }
                } else {
                    div { class: "work-list",
                        for t in tasks {
                            {
                                let tid = t.id.as_str().to_owned();
                                let open_tid = tid.clone();
                                let open_sid = story_id.clone();
                                let cycle_tid = tid.clone();
                                let tstage = t.stage;
                                let next_lbl = tstage.next().label();
                                let kind_lbl = task_kind_label(t.kind);
                                let kind_cls = if t.kind == TaskKind::Bug { "pill red" } else { "pill" };
                                let owner_lbl = t.owner.as_deref().unwrap_or("unassigned");

                                rsx! {
                                    div {
                                        key: "stask-{tid}",
                                        class: "work-list-card clickable-div",
                                        onclick: move |_| {
                                            state.select_reader_item(ReaderItem::Task {
                                                story_id: open_sid.clone(),
                                                task_id: open_tid.clone(),
                                            });
                                        },
                                        div { class: "work-list-card-top",
                                            div { class: "work-list-card-title",
                                                if let Some(ref sr) = t.source_ref {
                                                    span { class: "pill mono", style: "margin-right:6px;", "{sr}" }
                                                }
                                                RefText { state, text: t.title.clone() }
                                            }
                                            div { class: "work-list-card-pills",
                                                span { class: "{kind_cls}", "{kind_lbl}" }
                                                button {
                                                    r#type: "button",
                                                    class: "pill-btn",
                                                    disabled: saving,
                                                    title: "Click to advance stage → {next_lbl}",
                                                    onclick: move |ev| {
                                                        ev.stop_propagation();
                                                        state.cycle_task_stage(cycle_tid.clone(), tstage);
                                                    },
                                                    TaskStagePill { stage: tstage }
                                                }
                                            }
                                        }
                                        div { class: "work-list-card-foot",
                                            span { class: "work-list-card-meta", "Owner: {owner_lbl}" }
                                            if let Some(ref br) = t.blocked_reason {
                                                span { class: "work-list-card-blocked",
                                                    "⚠ {truncate_chars(br, 64)}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

// ===========================================================================
// RIGHT-PANE VIEW 4: Task Dossier (`ReaderItem::Task`)
// ===========================================================================

#[component]
fn TaskReaderView(state: HubState, story_id: String, task_id: String) -> Element {
    let bundle = state.bundle.read();
    let saving = *state.saving.read();

    let Some(task) = bundle
        .tasks
        .iter()
        .find(|t| t.id.as_str() == task_id)
        .cloned()
    else {
        return rsx! {
            div { class: "reader-empty",
                div { style: "font-size:15px;font-weight:600;color:var(--text-bright);margin-bottom:6px;",
                    "Task not found"
                }
            }
        };
    };

    let effective_sid = if !story_id.is_empty() {
        story_id.clone()
    } else {
        task.story_id.as_str().to_owned()
    };

    let parent_story = bundle
        .stories
        .iter()
        .find(|s| s.id.as_str() == effective_sid)
        .cloned();
    let parent_epic = parent_story.as_ref().and_then(|s| {
        bundle
            .epics
            .iter()
            .find(|ev| ev.epic.id == s.epic_id)
            .map(|ev| ev.epic.clone())
    });

    let epic_title = parent_epic
        .as_ref()
        .map(|e| e.title.clone())
        .unwrap_or_else(|| "Epic".to_owned());
    let epic_id_opt = parent_epic.as_ref().map(|e| e.id.as_str().to_owned());
    let story_title = parent_story
        .as_ref()
        .map(|s| s.title.clone())
        .unwrap_or_else(|| effective_sid.clone());

    let kind_lbl = task_kind_label(task.kind);
    let kind_cls = if task.kind == TaskKind::Bug {
        "pill red"
    } else if task.kind == TaskKind::Chore {
        "pill amber"
    } else {
        "pill blue"
    };
    let owner_lbl = task.owner.as_deref().unwrap_or("unassigned").to_owned();
    let done_when_opt = task_done_when(&task);
    let next_stage_lbl = task.stage.next().label();

    // Dependent tasks resolved from bundle
    let dep_tasks: Vec<Task> = task
        .depends_on
        .iter()
        .filter_map(|did| bundle.tasks.iter().find(|t| &t.id == did).cloned())
        .collect();

    // Sibling tasks under the same parent Story
    let mut siblings: Vec<Task> = bundle
        .tasks
        .iter()
        .filter(|t| t.story_id.as_str() == effective_sid)
        .cloned()
        .collect();
    siblings.sort_by(|a, b| a.sort_order.cmp(&b.sort_order).then_with(|| a.id.cmp(&b.id)));

    let crumb_sid = effective_sid.clone();
    let top_parent_sid = effective_sid.clone();
    let bottom_parent_sid = effective_sid.clone();
    let board_sid = effective_sid.clone();
    let board_tid = task_id.clone();
    let cycle_tid = task_id.clone();
    let cur_stage = task.stage;

    rsx! {
        article { class: "reader-inner",
            // Breadcrumbs + Actions
            div { class: "reader-crumb-row",
                div { class: "reader-crumb-left",
                    ReaderBackButton { state }
                    div { class: "crumbs",
                        span { "Docs & Map" }
                        span { class: "crumb-sep", "/" }
                        span { "Work Appendix" }
                        if let Some(eid) = epic_id_opt {
                            span { class: "crumb-sep", "/" }
                            button {
                                r#type: "button",
                                class: "crumb-link",
                                onclick: move |_| state.select_reader_item(ReaderItem::Epic(eid.clone())),
                                "{truncate_chars(&epic_title, 28)}"
                            }
                        }
                        span { class: "crumb-sep", "/" }
                        button {
                            r#type: "button",
                            class: "crumb-link",
                            onclick: move |_| state.select_reader_item(ReaderItem::Story(crumb_sid.clone())),
                            "{truncate_chars(&story_title, 32)}"
                        }
                        span { class: "crumb-sep", "/" }
                        span { class: "crumb-current",
                            if let Some(ref sr) = task.source_ref { "{sr}" } else { "Task" }
                        }
                    }
                }
                div { class: "reader-crumb-actions",
                    button {
                        r#type: "button",
                        class: "toc-toggle-btn",
                        onclick: move |_| state.select_reader_item(ReaderItem::Story(top_parent_sid.clone())),
                        "View Parent Story"
                    }
                    button {
                        r#type: "button",
                        class: "board-jump-btn",
                        title: "Jump to Cockpit with parent Story Drawer and this Task highlighted",
                        onclick: move |_| {
                            state.open_story_on_board(board_sid.clone(), Some(board_tid.clone()));
                        },
                        "Open on Board →"
                    }
                }
            }

            // Task Header
            header { class: "doc-header",
                div { class: "doc-title-row",
                    if cfg!(feature = "hub_copyable_ids") { TicketId { key: "ref-{task.project_id}-{task.id}", project: task.project_id.to_string(), kind: "task", id: task.id.to_string() } }
                    h1 { class: "doc-title",
                        RefText { state, text: task.title.clone() }
                    }
                    div { class: "doc-badges",
                        button {
                            r#type: "button",
                            class: "pill-btn",
                            disabled: saving,
                            title: "Click to cycle stage → {next_stage_lbl}",
                            onclick: move |_| state.cycle_task_stage(cycle_tid.clone(), cur_stage),
                            TaskStagePill { stage: cur_stage }
                        }
                    }
                }

                div { class: "doc-meta-row",
                    if let Some(ref sr) = task.source_ref {
                        span { class: "pill mono purple", "{sr}" }
                    }
                    span { class: "{kind_cls}", "{kind_lbl}" }
                    span { class: "pill", "Owner: {owner_lbl}" }
                    span { class: "meta-sep", "·" }
                    span { style: "font-size:12px;color:var(--text-muted);",
                        "Click stage pill to cycle Todo → Doing → Review → Done"
                    }
                }

                // Interactive 4-stage Task progress strip
                div { class: "task-stage-track", title: "Click any stage to move this Task immediately",
                    for st in TaskStage::ALL {
                        {
                            let is_cur = st == cur_stage;
                            let is_passed = st < cur_stage;
                            let cls = if is_cur {
                                "stage-step stage-step-btn current"
                            } else if is_passed {
                                "stage-step stage-step-btn passed"
                            } else {
                                "stage-step stage-step-btn"
                            };
                            let step_tid = task_id.clone();
                            rsx! {
                                button {
                                    key: "ts-{st.label()}",
                                    r#type: "button",
                                    class: "{cls}",
                                    disabled: saving,
                                    title: "Move task to {st.label()}",
                                    onclick: move |_| {
                                        if st != cur_stage {
                                            state.set_task_stage(step_tid.clone(), st);
                                        }
                                    },
                                    "{st.label()}"
                                }
                            }
                        }
                    }
                }

                if let Some(ref reason) = task.blocked_reason {
                    div { class: "reader-blocked-banner", role: "alert",
                        strong { "Blocked by: " }
                        span {
                            RefText { state, text: reason.clone() }
                        }
                    }
                }
            }

            // Done When & Dependencies
            section { class: "work-section",
                div { class: "story-brief-card",
                    div { class: "story-brief-block done-when",
                        div { class: "work-callout-k", "Done when" }
                        div { class: "story-brief-text",
                            if let Some(ref dw) = done_when_opt {
                                RefText { state, text: dw.clone() }
                            } else {
                                span { style: "color:var(--text-muted);font-style:italic;",
                                    "No specific done-when criteria recorded on this task."
                                }
                            }
                        }
                    }

                    if !dep_tasks.is_empty() {
                        div { class: "story-brief-block",
                            div { class: "work-callout-k", "Depends on" }
                            div { class: "grounds-pills",
                                for dt in dep_tasks {
                                    {
                                        let d_tid = dt.id.as_str().to_owned();
                                        let d_sid = dt.story_id.as_str().to_owned();
                                        let d_lbl = match &dt.source_ref {
                                            Some(sr) => format!("{sr} · {}", truncate_chars(&dt.title, 36)),
                                            None => truncate_chars(&dt.title, 40),
                                        };
                                        rsx! {
                                            button {
                                                key: "dep-{d_tid}",
                                                r#type: "button",
                                                class: "ground-pill entity clickable",
                                                onclick: move |_| {
                                                    state.select_reader_item(ReaderItem::Task {
                                                        story_id: d_sid.clone(),
                                                        task_id: d_tid.clone(),
                                                    });
                                                },
                                                span { class: "ground-kind", "{dt.stage.label()}" }
                                                span { "{d_lbl} ↗" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Sibling Tasks under Parent Story
            section { class: "work-section",
                div { class: "work-section-head",
                    h2 { class: "work-section-title", "Sibling Tasks ({siblings.len()})" }
                    button {
                        r#type: "button",
                        class: "link-inline",
                        onclick: move |_| {
                            state.select_reader_item(ReaderItem::Story(bottom_parent_sid.clone()));
                        },
                        "View Parent Story: {truncate_chars(&story_title, 42)} →"
                    }
                }
                div { class: "work-list",
                    for sib in siblings {
                        {
                            let sib_tid = sib.id.as_str().to_owned();
                            let sib_sid = effective_sid.clone();
                            let is_self = sib_tid == task_id;
                            let card_cls = if is_self {
                                "work-list-card current-sibling"
                            } else {
                                "work-list-card clickable-div"
                            };
                            let sib_stage = sib.stage;
                            let sib_cycle_tid = sib_tid.clone();
                            let sib_open_tid = sib_tid.clone();
                            let sib_next = sib_stage.next().label();

                            rsx! {
                                div {
                                    key: "sib-{sib_tid}",
                                    class: "{card_cls}",
                                    onclick: move |_| {
                                        if !is_self {
                                            state.select_reader_item(ReaderItem::Task {
                                                story_id: sib_sid.clone(),
                                                task_id: sib_open_tid.clone(),
                                            });
                                        }
                                    },
                                    div { class: "work-list-card-top",
                                        div { class: "work-list-card-title",
                                            if let Some(ref sr) = sib.source_ref {
                                                span { class: "pill mono", style: "margin-right:6px;", "{sr}" }
                                            }
                                            span { "{sib.title}" }
                                            if is_self {
                                                span { class: "pill cyan", style: "margin-left:7px;", "Current" }
                                            }
                                        }
                                        div { class: "work-list-card-pills",
                                            button {
                                                r#type: "button",
                                                class: "pill-btn",
                                                disabled: saving,
                                                title: "Click to advance stage → {sib_next}",
                                                onclick: move |ev| {
                                                    ev.stop_propagation();
                                                    state.cycle_task_stage(sib_cycle_tid.clone(), sib_stage);
                                                },
                                                TaskStagePill { stage: sib_stage }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn DocRailRow(
    state: HubState,
    row: RailRow,
    is_active: bool,
    on_pick: EventHandler<()>,
) -> Element {
    let doc = row.doc;
    let did = doc.id.as_str().to_owned();
    let status = doc.version.status;
    let status_lbl = version_status_label(status);
    let dot_cls = version_status_dot_class(status);

    let mut row_cls = String::from("doc-row");
    if is_active {
        row_cls.push_str(" active");
    }
    if row.indented_superseded {
        row_cls.push_str(" superseded-row");
    }

    let link = rsx! {
        button {
            r#type: "button",
            class: if cfg!(feature = "hub_copyable_ids") { "doc-row-link" } else { row_cls.as_str() },
            "data-doc-id": "{did}",
            "aria-current": if is_active { "page" } else { "false" },
            title: "{doc.title} ({status_lbl})",
            onclick: move |_| {
                on_pick.call(());
                state.select_doc(did.clone());
            },
            span { class: "status-dot {dot_cls}", title: "{status_lbl}" }
            span { class: "doc-row-body",
                span { class: "doc-row-top",
                    span { class: "doc-row-title", "{doc.title}" }
                    if cfg!(feature="doc_archive") && status == VersionStatus::Archived {
                        span { class:"doc-ver-mini arch", "Archived" }
                    } else if cfg!(feature="doc_archive") && status == VersionStatus::Superseded {
                        span { class:"doc-ver-mini sup", "Superseded" }
                    } else if doc.kind == DocKind::Reference {
                        span { class: "doc-ext-mini", ":8440 ↗" }
                    } else if status == VersionStatus::Superseded {
                        span { class: "doc-ver-mini sup", "old" }
                    } else if status == VersionStatus::Archived {
                        span { class: "doc-ver-mini arch", "arch" }
                    } else if doc.version.supersedes.is_some() {
                        span { class: "doc-ver-mini", "current" }
                    }
                }
                span { class: "doc-row-sub",
                    span { class: "doc-row-sub-text", "{row.sub_label}" }
                    if status == VersionStatus::Draft {
                        span { class: "doc-row-draft-tag", "· Draft" }
                    }
                }
            }
        }
    };
    if !cfg!(feature = "hub_copyable_ids") { return link; }
    rsx! {
        div { class: "{row_cls} ticket-doc-row",
            {link}
            TicketId { project: doc.project_id.to_string(), kind: "doc", id: doc.id.to_string() }
        }
    }
}

/// Reusable Provenance & Grounds footer strip with clickable `EntityRef` jumps.
#[component]
pub fn GroundsStrip(state: HubState, grounds: Vec<GroundRef>) -> Element {
    let bundle = state.bundle.read();

    rsx! {
        footer { class: "grounds-footer",
            div { class: "grounds-head",
                span { class: "grounds-title", "✦ Provenance & Grounds" }
                if !grounds.is_empty() {
                    span { class: "grounds-sub", "{grounds.len()} source pointer(s)" }
                }
            }

            if grounds.is_empty() {
                div { class: "grounds-empty", "No provenance grounds recorded on this version." }
            } else {
                div { class: "grounds-pills",
                    for (idx, ground) in grounds.into_iter().enumerate() {
                        match ground {
                            GroundRef::File { path, line_range } => {
                                let display = match line_range {
                                    Some(r) => format!("{path}#L{}-L{}", r.start, r.end),
                                    None => path.clone(),
                                };
                                let copy_val = display.clone();
                                rsx! {
                                    button {
                                        key: "g-{idx}",
                                        r#type: "button",
                                        class: "ground-pill file",
                                        title: "Click to copy file path: {display}",
                                        onclick: move |_| dom::copy_to_clipboard(&copy_val),
                                        span { class: "ground-kind", "file" }
                                        span { "{display}" }
                                    }
                                }
                            }
                            GroundRef::Commit { repo, sha } => {
                                let short_sha: String = sha.chars().take(8).collect();
                                let copy_val = sha.clone();
                                rsx! {
                                    button {
                                        key: "g-{idx}",
                                        r#type: "button",
                                        class: "ground-pill commit",
                                        title: "Click to copy commit SHA: {repo}@{sha}",
                                        onclick: move |_| dom::copy_to_clipboard(&copy_val),
                                        span { class: "ground-kind", "commit" }
                                        span { "{repo}@{short_sha}" }
                                    }
                                }
                            }
                            GroundRef::Url { href } => {
                                let label = truncate_chars(&href, 48);
                                if crate::markdown::is_safe_http_href(&href) {
                                    rsx! {
                                        a {
                                            key: "g-{idx}",
                                            class: "ground-pill url",
                                            href: "{href}",
                                            target: "_blank",
                                            rel: "noopener noreferrer",
                                            title: "{href}",
                                            span { class: "ground-kind", "url" }
                                            span { "{label} ↗" }
                                        }
                                    }
                                } else {
                                    rsx! {
                                        span {
                                            key: "g-{idx}",
                                            class: "ground-pill url",
                                            title: "Blocked non-http(s) link",
                                            span { class: "ground-kind", "url" }
                                            span { "{label}" }
                                        }
                                    }
                                }
                            }
                            GroundRef::SessionStretch {
                                session_id,
                                start_beat,
                                end_beat,
                            } => {
                                let short_sid = truncate_chars(&session_id, 18);
                                rsx! {
                                    span {
                                        key: "g-{idx}",
                                        class: "ground-pill session",
                                        title: "Session {session_id} beats {start_beat}..{end_beat}",
                                        span { class: "ground-kind", "session" }
                                        span { "{short_sid}[{start_beat}..{end_beat}]" }
                                    }
                                }
                            }
                            GroundRef::EntityRef { kind, id } => {
                                let display_name = resolve_entity_display(&bundle, kind, &id);
                                let nav_id = id.clone();
                                let kind_str = kind.to_string();
                                let is_nav = matches!(
                                    kind,
                                    EntityKind::Story
                                        | EntityKind::Component
                                        | EntityKind::Doc
                                        | EntityKind::Epic
                                        | EntityKind::Release
                                        | EntityKind::Task
                                        | EntityKind::Decision
                                );
                                if is_nav {
                                    rsx! {
                                        button {
                                            key: "g-{idx}",
                                            r#type: "button",
                                            class: "ground-pill entity clickable",
                                            title: "Open {kind_str}: {display_name}",
                                            onclick: move |_| {
                                                navigate_to_entity(state, kind, &nav_id);
                                            },
                                            span { class: "ground-kind", "{kind_str}" }
                                            span { "{display_name} ↗" }
                                        }
                                    }
                                } else {
                                    rsx! {
                                        span {
                                            key: "g-{idx}",
                                            class: "ground-pill entity",
                                            span { class: "ground-kind", "{kind_str}" }
                                            span { "{display_name}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn resolve_entity_display(bundle: &HubBundle, kind: EntityKind, id: &str) -> String {
    match kind {
        EntityKind::Story => bundle
            .stories
            .iter()
            .find(|s| s.id.as_str() == id)
            .map(|s| truncate_chars(&s.title, 34))
            .unwrap_or_else(|| id.to_owned()),
        EntityKind::Component => bundle
            .components
            .iter()
            .find(|cv| cv.component.id.as_str() == id)
            .map(|cv| cv.component.name.clone())
            .unwrap_or_else(|| id.to_owned()),
        EntityKind::Doc => bundle
            .docs
            .iter()
            .find(|d| d.id.as_str() == id)
            .map(|d| truncate_chars(&d.title, 34))
            .unwrap_or_else(|| id.to_owned()),
        EntityKind::Epic => bundle
            .epics
            .iter()
            .find(|ev| ev.epic.id.as_str() == id)
            .map(|ev| ev.epic.title.clone())
            .unwrap_or_else(|| id.to_owned()),
        EntityKind::Release => bundle
            .releases
            .iter()
            .find(|rv| rv.release.id.as_str() == id)
            .map(|rv| rv.release.name.clone())
            .unwrap_or_else(|| id.to_owned()),
        EntityKind::Task => bundle
            .tasks
            .iter()
            .find(|t| t.id.as_str() == id)
            .map(|t| {
                t.source_ref
                    .clone()
                    .unwrap_or_else(|| truncate_chars(&t.title, 28))
            })
            .unwrap_or_else(|| id.to_owned()),
        EntityKind::Decision => bundle
            .decisions
            .iter()
            .find(|d| d.id.as_str() == id)
            .map(|d| {
                d.source_ref
                    .clone()
                    .unwrap_or_else(|| truncate_chars(&d.title, 28))
            })
            .unwrap_or_else(|| id.to_owned()),
        EntityKind::Project => bundle
            .projects
            .iter()
            .find(|p| p.id.as_str() == id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| id.to_owned()),
        EntityKind::Asset => bundle
            .assets
            .iter()
            .find(|a| a.id.as_str() == id)
            .map(|a| a.title.clone())
            .unwrap_or_else(|| id.to_owned()),
    }
}

fn navigate_to_doc_target(mut state: HubState, target: &DocTarget) {
    match target {
        DocTarget::Story(sid) => {
            state.select_reader_item(ReaderItem::Story(sid.as_str().to_owned()));
        }
        DocTarget::Epic(eid) => {
            state.select_reader_item(ReaderItem::Epic(eid.as_str().to_owned()));
        }
        DocTarget::Component(_) => {
            state.modal.set(None);
            state.close_drawer();
            state.view.set(ActiveView::Components);
        }
        DocTarget::Project(_) => {
            state.modal.set(None);
            state.close_drawer();
            state.view.set(ActiveView::Releases);
        }
        DocTarget::Reference => {}
    }
}

fn navigate_to_entity(mut state: HubState, kind: EntityKind, id: &str) {
    let in_docs_reader = *state.view.read() == ActiveView::Docs && state.modal.read().is_none();

    match kind {
        EntityKind::Story => {
            if in_docs_reader {
                state.select_reader_item(ReaderItem::Story(id.to_owned()));
            } else {
                state.modal.set(None);
                state.view.set(ActiveView::Cockpit);
                state.open_story(id.to_owned(), DrawerTab::Overview, None);
            }
        }
        EntityKind::Epic => {
            if in_docs_reader {
                state.select_reader_item(ReaderItem::Epic(id.to_owned()));
            } else {
                state.modal.set(None);
                state.close_drawer();
                state.view.set(ActiveView::Cockpit);
            }
        }
        EntityKind::Task => {
            let story_id = state
                .bundle
                .read()
                .tasks
                .iter()
                .find(|t| t.id.as_str() == id)
                .map(|t| t.story_id.as_str().to_owned());
            if let Some(sid) = story_id {
                if in_docs_reader {
                    state.select_reader_item(ReaderItem::Task {
                        story_id: sid,
                        task_id: id.to_owned(),
                    });
                } else {
                    state.modal.set(None);
                    state.view.set(ActiveView::Cockpit);
                    state.open_story(sid, DrawerTab::Overview, Some(id.to_owned()));
                }
            }
        }
        EntityKind::Doc => {
            if in_docs_reader {
                state.select_doc(id.to_owned());
            } else {
                state.open_doc_in_reader(id.to_owned());
            }
        }
        EntityKind::Decision => {
            let target = state
                .bundle
                .read()
                .decisions
                .iter()
                .find(|d| d.id.as_str() == id)
                .map(|d| d.target.clone());
            match target {
                Some(DecisionTarget::Story(sid)) => {
                    if in_docs_reader {
                        state.select_reader_item(ReaderItem::Story(sid.as_str().to_owned()));
                    } else {
                        state.modal.set(None);
                        state.view.set(ActiveView::Cockpit);
                        state.open_story(sid.as_str().to_owned(), DrawerTab::Decisions, None);
                    }
                }
                Some(DecisionTarget::Epic(eid)) => {
                    if in_docs_reader {
                        state.select_reader_item(ReaderItem::Epic(eid.as_str().to_owned()));
                    } else {
                        state.modal.set(None);
                        state.close_drawer();
                        state.view.set(ActiveView::Cockpit);
                    }
                }
                _ => {}
            }
        }
        EntityKind::Component => {
            state.modal.set(None);
            state.close_drawer();
            state.view.set(ActiveView::Components);
        }
        EntityKind::Release => {
            state.modal.set(None);
            state.close_drawer();
            let exists = state
                .bundle
                .read()
                .releases
                .iter()
                .any(|rv| rv.release.id.as_str() == id);
            if exists {
                state.release_id.set(id.to_owned());
            }
            state.view.set(ActiveView::Releases);
        }
        EntityKind::Project | EntityKind::Asset => {}
    }
}

/// Revision navigation stays out of the prose until the reader asks for it.
// Only the compact reader repeats the title. Keep the source and embedded plans intact.
fn display_body<'a>(body: &'a str, title: &str) -> &'a str {
    if cfg!(feature = "hub_polish") { reader_body(body, title) } else { body }
}

fn reader_body<'a>(body: &'a str, title: &str) -> &'a str {
    let start = body.trim_start_matches(['\r', '\n']);
    let (line, rest) = start.split_once('\n').unwrap_or((start, ""));
    if let Some(heading) = line.strip_prefix("# ")
        && heading.trim().to_lowercase() == title.trim().to_lowercase()
    {
        return rest;
    }
    body
}

#[test]
fn only_matching_leading_title_is_redundant() {
    assert_eq!(reader_body("\r\n#  Sample PROJECT  \r\n## Next", " Sample Project "), "## Next");
    for text in ["# Another", "## Title", "Intro\n# Title", "    # Title", "#Title"] {
        assert_eq!(reader_body(text, "Title"), text);
    }
}

#[component]
fn ReadingHeader(mut state: HubState, doc: Doc, chain: Vec<Doc>) -> Element {
    let mut history = use_signal(|| false);
    let mut details = use_signal(|| false);
    let mut filter = use_signal(String::new);
    let mut trigger = use_signal(|| None::<std::rc::Rc<MountedData>>);
    let close_history = use_callback(move |_: ()| {
        history.set(false);
        filter.set(String::new());
        if let Some(button) = trigger.peek().clone() {
            spawn(async move { let _ = button.set_focus(true).await; });
        }
    });
    let query = filter().trim().to_lowercase();
    let id = doc.id.as_str();
    let revision = id.rsplit('-').next().filter(|tail| {
        tail.strip_prefix('v').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    }).unwrap_or(id);
    let date = format_short_date(&doc.version.updated_at);
    let status = if doc.version.status == VersionStatus::Active { "Current" } else { version_status_label(doc.version.status) };
    let older = chain.len().saturating_sub(1);
    let target_label = doc_target_label(&doc, &state.bundle.read());
    let target = doc.target.clone();
    let rows: Vec<_> = chain.iter().filter(|entry| {
        query.is_empty() || format!("{} {} {} {}", entry.id, entry.title, entry.version.updated_at, entry.version.updated_by).to_lowercase().contains(&query)
    }).collect();
    rsx! {
        header { class:"doc-header reading-header",
            h1 { class:"doc-title", "{doc.title}" }
            div { class:"reading-actions",
                {
                    #[cfg(feature="doc_archive")]
                    let controls = rsx!{ crate::archive::Controls { state, doc:doc.clone() } };
                    #[cfg(not(feature="doc_archive"))]
                    let controls = rsx!{};
                    controls
                }
                span { class:"reading-version", "{status} · {revision} · {date}" }
                if chain.len() > 1 {
                    button { id:"revisionHistory", class:"btn-compact", "aria-expanded":history(),
                        onmounted:move |ev| trigger.set(Some(ev.data())),
                        onclick:move |_| {
                            if history() { close_history.call(()) } else { details.set(false); history.set(true); }
                        },
                        if history() { "Close history" }
                        else if doc.version.status == VersionStatus::Active { "History · {older} older" }
                        else { "History · {chain.len()}" }
                    }
                }
                button { class:"btn-compact reader-details", "aria-expanded":details(),
                    onclick:move |_| { history.set(false); details.toggle(); },
                    if details() { "Hide details" } else { "Details" }
                }
                if cfg!(feature="hub_copyable_ids") {
                    TicketId { project:doc.project_id.to_string(), kind:"doc", id:doc.id.to_string() }
                }
                {
                    #[cfg(feature="deep_links")]
                    let links = rsx! { crate::links::CopyLink { state } };
                    #[cfg(not(feature="deep_links"))]
                    let links = rsx! {};
                    links
                }
            }
            if history() {
                section { class:"revision-panel", "aria-label":"Revision history",
                    onkeydown:move |e| if e.key()==Key::Escape { e.prevent_default(); e.stop_propagation(); close_history.call(()); },
                    input { class:"search-input", placeholder:"Filter by date, author or revision", "aria-label":"Filter history",
                        value:"{filter}", oninput:move |ev| filter.set(ev.value()),
                        onmounted:move |ev| async move { let _=ev.set_focus(true).await; }
                    }
                    div { class:"revision-list",
                        if rows.is_empty() { span { role:"status", "No matching revisions" } }
                        for rev in rows {
                            {
                                let rid = rev.id.to_string();
                                let selected = rev.id == doc.id;
                                let day = format_short_date(&rev.version.updated_at);
                                rsx! {
                                    button { key:"{rev.id}", class:"revision-row", "aria-current":selected,
                                        onclick:move |_| {
                                            close_history.call(());
                                            if !selected { state.select_doc(rid.clone()); }
                                        },
                                        strong { "{rev.id}" }
                                        span { "{day} · {rev.version.updated_by} · {version_status_label(rev.version.status)}" }
                                    }
                                }
                            }
                        }
                    }
                }
            } else if details() {
                section { class:"reading-info", "aria-label":"Document details",
                    div { "{doc_kind_label(doc.kind)} · {doc.version.updated_by} · {doc.version.updated_at}" }
                    code { "{doc.id}" }
                    if let DocLocation::File { path, sha256 } = &doc.location {
                        code { "{path}" }
                        if !sha256.is_empty() {
                            div { class:"reading-actions",
                                span { "SHA-256" }
                                super::ticket::CopyControl { reference:sha256.clone(), display:sha256.chars().take(12).collect::<String>(), kind:"hash" }
                            }
                        }
                    }
                    div { class:"reading-actions",
                        if !matches!(target, DocTarget::Reference) {
                            button { class:"target-pill", onclick:move |_| navigate_to_doc_target(state, &target), "{target_label} ↗" }
                        }
                        if cfg!(feature="diagrams") {
                            {
                                let export_href = crate::api::hub_api_url(&format!(
                                    "api/docs/{}/export?project={}",
                                    crate::api::encode_param(doc.id.as_str()),
                                    crate::api::encode_param(doc.project_id.as_str()),
                                ));
                                rsx! {
                                    a { class:"pill", href:"{export_href}", download:"hub-document.html", "Save offline" }
                                }
                            }
                        }
                    }
                    GroundsStrip { state, grounds: doc.version.grounds.clone() }
                }
            }
        }
    }
}
