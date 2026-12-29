//! Reactive Dioxus signal state & navigation helpers for Pioneer Hub UI.

use std::collections::HashSet;

use dioxus::prelude::*;
use pioneer_hub_contract::{
    DocContentView, ProjectId, ResolveDecisionRequest, Story, StoryView, TaskStage,
    UpdateStoryRequest, UpdateTaskRequest,
};

use crate::api::{self, HubBundle};
use crate::dom;
use crate::graph::{
    RefMap, StoryGraph, build_ref_map, is_doc_superseded_or_archived, story_active_plan_doc,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveView {
    Cockpit,
    #[cfg(feature = "priority_ranking")]
    Priorities,
    Waves,
    Releases,
    Components,
    Tasks,
    Docs,
}

impl ActiveView {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cockpit => "Cockpit",
            #[cfg(feature = "priority_ranking")]
            Self::Priorities => "Priorities",
            Self::Waves => "Waves",
            Self::Releases => "Releases",
            Self::Components => "Components",
            Self::Tasks => "Tasks & Bugs",
            Self::Docs => "Docs & Map",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Cockpit => "▦",
            #[cfg(feature = "priority_ranking")]
            Self::Priorities => "≣",
            Self::Waves => "⇢",
            Self::Releases => "◎",
            Self::Components => "❖",
            Self::Tasks => "☰",
            Self::Docs => "▤",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Cockpit => "cockpit",
            #[cfg(feature = "priority_ranking")]
            Self::Priorities => "priorities",
            Self::Waves => "waves",
            Self::Releases => "releases",
            Self::Components => "components",
            Self::Tasks => "tasks",
            Self::Docs => "docs",
        }
    }

    pub fn from_slug(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "cockpit" => Some(Self::Cockpit),
            #[cfg(feature = "priority_ranking")]
            "priorities" => Some(Self::Priorities),
            "waves" => Some(Self::Waves),
            "releases" => Some(Self::Releases),
            "components" => Some(Self::Components),
            "tasks" => Some(Self::Tasks),
            "docs" => Some(Self::Docs),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YourTurnTray {
    Decide,
    Go,
    Try,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawerTab {
    Overview,
    Sequence,
    Decisions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrawerHistoryEntry {
    pub story_id: String,
    pub tab: DrawerTab,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaveRowMode {
    Epic,
    Owner,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskFilter {
    All,
    InFlight,
    Bugs,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonTab {
    Full,
    Epics,
    Stories,
    Tasks,
    Decisions,
    Components,
    Live,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveModal {
    #[cfg(feature = "task_edit")]
    Edit(String),
    Setup(bool),
    Review(String),
    Json(JsonTab),
    Done,
    DocViewer(String),
}

/// Unified selection inside the split-pane `Docs & Map` reader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReaderItem {
    Doc(String),
    Epic(String),
    Story(String),
    Task { story_id: String, task_id: String },
}

/// Shared copyable handle of all Dioxus signals for the Pioneer Hub application.
#[derive(Clone, Copy, PartialEq)]
pub struct HubState {
    #[cfg(feature="deep_links")]
    pub nav: crate::links::Nav,
    pub bundle: Signal<HubBundle>,
    pub loading: Signal<bool>,
    pub error: Signal<Option<String>>,
    pub write_error: Signal<Option<String>>,
    pub saving: Signal<bool>,

    pub view: Signal<ActiveView>,
    pub project_id: Signal<String>,
    pub release_id: Signal<String>,

    pub your_turn_tray: Signal<Option<YourTurnTray>>,
    pub board_epic: Signal<String>,
    pub group_by_epic: Signal<bool>,
    pub blocked_only: Signal<bool>,
    pub critical_only: Signal<bool>,
    pub collapsed_epics: Signal<HashSet<String>>,

    pub selected_story_id: Signal<Option<String>>,
    pub selected_story_detail: Signal<Option<StoryView>>,
    pub hovered_story_id: Signal<Option<String>>,
    pub drawer_tab: Signal<DrawerTab>,
    pub drawer_history: Signal<Vec<DrawerHistoryEntry>>,
    pub highlight_task_id: Signal<Option<String>>,

    pub wave_row_mode: Signal<WaveRowMode>,
    pub task_filter: Signal<TaskFilter>,
    pub owner_filter: Signal<String>,

    pub reader_item: Signal<Option<ReaderItem>>,
    pub reader_history: Signal<Vec<ReaderItem>>,
    pub reader_doc_content: Signal<Option<(String, Result<DocContentView, String>)>>,
    pub reader_doc_loading: Signal<bool>,
    pub reader_story_detail: Signal<Option<(String, StoryView)>>,
    pub doc_search: Signal<String>,
    pub show_superseded_docs: Signal<bool>,
    pub show_done_work: Signal<bool>,
    pub collapsed_doc_groups: Signal<HashSet<String>>,
    pub expanded_work_stories: Signal<HashSet<String>>,
    pub toc_collapsed: Signal<bool>,

    pub modal: Signal<Option<ActiveModal>>,
    pub active_doc_content: Signal<Option<Result<DocContentView, String>>>,
    pub copied_json: Signal<bool>,
}

impl HubState {
    pub fn init() -> Self {
        let saved = dom::load_nav_state();
        let initial_view = saved
            .view
            .as_deref()
            .and_then(ActiveView::from_slug)
            .unwrap_or(ActiveView::Cockpit);
        let initial_project = saved.project.unwrap_or_default();
        let initial_release = saved.release.unwrap_or_default();
        let initial_epic = saved.epic.unwrap_or_default();
        Self {
            #[cfg(feature="deep_links")]
            nav: crate::links::Nav::init(),
            bundle: use_signal(HubBundle::default),
            loading: use_signal(|| true),
            error: use_signal(|| None),
            write_error: use_signal(|| None),
            saving: use_signal(|| false),
            view: use_signal(move || initial_view),
            project_id: use_signal(move || initial_project),
            release_id: use_signal(move || initial_release),
            your_turn_tray: use_signal(|| None),
            board_epic: use_signal(move || initial_epic),
            group_by_epic: use_signal(|| false),
            blocked_only: use_signal(|| false),
            critical_only: use_signal(|| false),
            collapsed_epics: use_signal(HashSet::new),
            selected_story_id: use_signal(|| None),
            selected_story_detail: use_signal(|| None),
            hovered_story_id: use_signal(|| None),
            drawer_tab: use_signal(|| DrawerTab::Overview),
            drawer_history: use_signal(Vec::new),
            highlight_task_id: use_signal(|| None),
            wave_row_mode: use_signal(|| WaveRowMode::Epic),
            task_filter: use_signal(|| TaskFilter::All),
            owner_filter: use_signal(|| "all".to_owned()),
            reader_item: use_signal(|| None),
            reader_history: use_signal(Vec::new),
            reader_doc_content: use_signal(|| None),
            reader_doc_loading: use_signal(|| false),
            reader_story_detail: use_signal(|| None),
            doc_search: use_signal(String::new),
            show_superseded_docs: use_signal(|| false),
            show_done_work: use_signal(|| false),
            collapsed_doc_groups: use_signal(HashSet::new),
            expanded_work_stories: use_signal(HashSet::new),
            toc_collapsed: use_signal(|| false),
            modal: use_signal(|| None),
            active_doc_content: use_signal(|| None),
            copied_json: use_signal(|| false),
        }
    }

    /// Fetch projects & active project bundle from `/api/*`.
    #[cfg(feature="deep_links")]
    pub fn refresh(self, target_project: Option<String>) {
        crate::links::refresh(self,target_project)
    }
    #[cfg(not(feature="deep_links"))]
    pub fn refresh(mut self, target_project: Option<String>) {
        self.loading.set(true);
        self.error.set(None);
        dioxus::dioxus_core::spawn_forever(async move {
            match api::fetch_projects().await {
                Ok(projects) => {
                    let chosen_project = target_project
                        .filter(|p| !p.is_empty())
                        .or_else(|| {
                            let cur = self.project_id.read().clone();
                            if !cur.is_empty() && projects.iter().any(|p| p.id.as_str() == cur) {
                                Some(cur)
                            } else {
                                None
                            }
                        })
                        .or_else(|| projects.first().map(|p| p.id.as_str().to_owned()))
                        .unwrap_or_else(|| "pioneer".to_owned());

                    let prev_project = self.project_id.read().clone();
                    let project_switched = !prev_project.is_empty() && prev_project != chosen_project;
                    self.project_id.set(chosen_project.clone());

                    match api::fetch_project_bundle(projects, &chosen_project).await {
                        Ok(bundle) => {
                            if cfg!(feature = "epic-filter") {
                                let current = self.board_epic.read().clone();
                                let saved = if project_switched || current.is_empty() {
                                    crate::dom::board_epic(&chosen_project, None)
                                } else {
                                    current
                                };
                                let valid = bundle.epics.iter().any(|e| e.epic.id.as_str() == saved);
                                let selection = if valid { saved } else { String::new() };
                                crate::dom::board_epic(&chosen_project, Some(&selection));
                                self.board_epic.set(selection);
                            }
                            if project_switched {
                                self.reader_item.set(None);
                                self.reader_history.write().clear();
                                self.reader_doc_content.set(None);
                                self.reader_doc_loading.set(false);
                                self.reader_story_detail.set(None);
                                self.expanded_work_stories.write().clear();
                            }
                            let cur_rel = self.release_id.read().clone();
                            let valid_rel = cur_rel == "all"
                                || bundle
                                    .releases
                                    .iter()
                                    .any(|rv| rv.release.id.as_str() == cur_rel);
                            if cur_rel.is_empty() || !valid_rel {
                                if let Some(first_rel) = bundle.releases.first() {
                                    self.release_id.set(first_rel.release.id.as_str().to_owned());
                                } else {
                                    self.release_id.set("all".to_owned());
                                }
                            }

                            // Keep selected reader item valid for the loaded project & refresh its live body
                            let cur_item = self.reader_item.read().clone();
                            let item_still_exists = match &cur_item {
                                Some(ReaderItem::Doc(did)) => {
                                    bundle.docs.iter().any(|d| d.id.as_str() == did)
                                }
                                Some(ReaderItem::Epic(eid)) => {
                                    bundle.epics.iter().any(|ev| ev.epic.id.as_str() == eid)
                                }
                                Some(ReaderItem::Story(sid)) => {
                                    bundle.stories.iter().any(|s| s.id.as_str() == sid)
                                }
                                Some(ReaderItem::Task { story_id, task_id }) => bundle
                                    .tasks
                                    .iter()
                                    .any(|t| t.id.as_str() == task_id && t.story_id.as_str() == story_id),
                                None => false,
                            };

                            let story_plan_id = match &cur_item {
                                Some(ReaderItem::Story(sid)) if item_still_exists => {
                                    story_active_plan_doc(sid, &bundle.docs)
                                        .map(|d| d.id.as_str().to_owned())
                                }
                                _ => None,
                            };

                            self.bundle.set(bundle);
                            self.loading.set(false);

                            if let Some(item) = cur_item {
                                if item_still_exists {
                                    match item {
                                        ReaderItem::Doc(did) => {
                                            self.load_reader_doc(chosen_project.clone(), did);
                                        }
                                        ReaderItem::Story(sid) => {
                                            self.load_reader_story_detail(
                                                chosen_project.clone(),
                                                sid,
                                            );
                                            if let Some(plan_id) = story_plan_id {
                                                self.load_reader_doc(
                                                    chosen_project.clone(),
                                                    plan_id,
                                                );
                                            }
                                        }
                                        ReaderItem::Epic(_) | ReaderItem::Task { .. } => {}
                                    }
                                } else {
                                    self.reader_item.set(None);
                                    self.reader_history.write().clear();
                                    self.reader_doc_content.set(None);
                                    self.reader_doc_loading.set(false);
                                    self.reader_story_detail.set(None);
                                    self.expanded_work_stories.write().clear();
                                }
                            }

                            // Refresh open Story detail if drawer is currently open
                            if let Some(sid) = self.selected_story_id.read().clone() {
                                self.load_story_detail(chosen_project, sid);
                            }
                        }
                        Err(e) => {
                            self.error.set(Some(e));
                            self.loading.set(false);
                        }
                    }
                }
                Err(e) => {
                    self.error.set(Some(e));
                    self.loading.set(false);
                }
            }
        });
    }

    fn load_story_detail(mut self, project: String, story_id: String) {
        #[cfg(feature="deep_links")]
        let seq=*self.nav.seq.peek();
        spawn(async move {
            #[cfg(feature="deep_links")]
            if *self.nav.seq.peek()!=seq{return}
            let result=api::fetch_story_detail(&project,&story_id).await;
            #[cfg(feature="deep_links")]
            if *self.nav.seq.peek()!=seq{return}
            if let Ok(detail) = result
                && self.selected_story_id.read().as_deref() == Some(story_id.as_str())
            {
                self.selected_story_detail.set(Some(detail));
            }
        });
    }

    pub fn active_project_id(&self) -> ProjectId {
        let cur = self.project_id.read().clone();
        if cur.is_empty() {
            ProjectId::new("pioneer")
        } else {
            ProjectId::new(cur)
        }
    }

    /// Resolve (or re-open when `chosen` is `None`) a Decision via `POST /api/decisions/{id}/resolve`.
    pub fn resolve_decision(mut self, decision_id: String, chosen: Option<String>) {
        let project_id = self.active_project_id();
        let refresh_pid = project_id.as_str().to_owned();
        let req = ResolveDecisionRequest {
            project_id,
            chosen,
            by: "owner".to_owned(),
        };
        self.saving.set(true);
        self.write_error.set(None);
        spawn(async move {
            match api::resolve_decision(&decision_id, &req).await {
                Ok(_) => {
                    self.saving.set(false);
                    self.refresh(Some(refresh_pid));
                }
                Err(e) => {
                    self.saving.set(false);
                    self.write_error.set(Some(e));
                }
            }
        });
    }

    /// Update a Story's stage, release, rank, blocked reason, try note, or flag via `PATCH /api/stories/{id}`.
    pub fn update_story(mut self, story_id: String, req: UpdateStoryRequest) {
        if !self.bundle.read().clarity() && cfg!(feature="skeptic_gate") && req.stage==Some(pioneer_hub_contract::StoryStage::OnTest){
            self.modal.set(Some(ActiveModal::Review(story_id)));
            return;
        }
        let refresh_pid = req.project_id.as_str().to_owned();
        self.saving.set(true);
        self.write_error.set(None);
        spawn(async move {
            match api::update_story(&story_id, &req).await {
                Ok(updated_view) => {
                    if self.selected_story_id.read().as_deref() == Some(story_id.as_str()) {
                        self.selected_story_detail.set(Some(updated_view.clone()));
                    }
                    if matches!(
                        self.reader_item.read().as_ref(),
                        Some(ReaderItem::Story(cur)) if cur == &story_id
                    ) {
                        self.reader_story_detail
                            .set(Some((story_id.clone(), updated_view)));
                    }
                    self.saving.set(false);
                    self.refresh(Some(refresh_pid));
                }
                Err(e) => {
                    self.saving.set(false);
                    self.write_error.set(Some(e));
                }
            }
        });
    }

    /// Advance/cycle a Task's stage (`Todo` -> `Doing` -> `Review` -> `Done` -> `Todo`) via `PATCH /api/tasks/{id}`.
    pub fn cycle_task_stage(self, task_id: String, current_stage: TaskStage) {
        self.set_task_stage(task_id, current_stage.next());
    }

    /// Set a Task's stage directly via `PATCH /api/tasks/{id}`.
    pub fn set_task_stage(mut self, task_id: String, next_stage: TaskStage) {
        let project_id = self.active_project_id();
        let refresh_pid = project_id.as_str().to_owned();
        let req = UpdateTaskRequest {
            #[cfg(feature = "task_edit")]
            expected_base: None,
            project_id,
            stage: Some(next_stage),
            title: None,
            description: None,
            owner: None,
            blocked_reason: None,
            by: "owner".to_owned(),
        };
        self.saving.set(true);
        self.write_error.set(None);
        spawn(async move {
            match api::update_task(&task_id, &req).await {
                Ok(_) => {
                    self.saving.set(false);
                    self.refresh(Some(refresh_pid));
                }
                Err(e) => {
                    self.saving.set(false);
                    self.write_error.set(Some(e));
                }
            }
        });
    }

    pub fn filtered_stories(&self) -> Vec<Story> {
        let b = self.bundle.read();
        let rel = self.release_id.read();
        b.stories
            .iter()
            .filter(|s| rel.as_str() == "all" || s.release_id.as_str() == rel.as_str())
            .cloned()
            .collect()
    }

    pub fn set_board_epic(mut self, value: String) {
        if cfg!(feature = "epic-filter") {
            crate::dom::board_epic(&self.project_id.read(), Some(&value));
            self.collapsed_epics.write().remove(&value);
            self.board_epic.set(value);
            self.close_drawer();
            self.your_turn_tray.set(None);
        }
    }

    pub fn board_stories(&self) -> Vec<Story> {
        let mut stories = self.filtered_stories();
        let epic = self.board_epic.read();
        if !epic.is_empty() {
            stories.retain(|s| s.epic_id.as_str() == epic.as_str());
        }
        stories
    }

    pub fn graph_for_filtered(&self) -> StoryGraph {
        let stories = self.filtered_stories();
        let b = self.bundle.read();
        StoryGraph::compute(&stories, &b.tasks)
    }

    pub fn ref_map(&self) -> RefMap {
        let b = self.bundle.read();
        build_ref_map(&b)
    }

    pub fn active_trace_story_id(&self) -> Option<String> {
        self.selected_story_id
            .read()
            .clone()
            .or_else(|| self.hovered_story_id.read().clone())
    }

    pub fn open_story(mut self, story_id: String, tab: DrawerTab, task_id: Option<String>) {
        let exists = self
            .bundle
            .read()
            .stories
            .iter()
            .any(|s| s.id.as_str() == story_id);
        if !exists {
            return;
        }
        self.modal.set(None);

        #[cfg(feature="deep_links")]
        {
            self.nav.advance();
            self.loading.set(false);
            if *self.view.peek()==ActiveView::Docs{self.view.set(ActiveView::Cockpit);}
        }
        #[cfg(not(feature="deep_links"))]
        let prev = self.selected_story_id.read().clone();
        #[cfg(not(feature="deep_links"))]
        if let Some(prev_id) = prev
            && prev_id != story_id
        {
            let prev_tab = *self.drawer_tab.read();
            self.drawer_history.write().push(DrawerHistoryEntry {
                story_id: prev_id,
                tab: prev_tab,
            });
        }

        self.selected_story_id.set(Some(story_id.clone()));
        self.selected_story_detail.set(None);
        self.hovered_story_id.set(None);
        self.drawer_tab.set(tab);
        self.highlight_task_id.set(task_id.clone());

        let project = self.project_id.read().clone();
        self.load_story_detail(project, story_id);

        #[cfg(feature="deep_links")]
        crate::links::focus_task(self);
        #[cfg(not(feature="deep_links"))]
        if let Some(tid) = task_id {
            dom::scroll_task_into_view(&tid);
        }
    }

    pub fn open_ref(self, ref_code: &str) {
        let map = self.ref_map();
        if let Some(entry) = map.get(&ref_code.to_ascii_uppercase()) {
            let in_docs_reader =
                *self.view.read() == ActiveView::Docs && self.modal.read().is_none();
            if in_docs_reader {
                if let Some(ref tid) = entry.task_id {
                    self.select_reader_item(ReaderItem::Task {
                        story_id: entry.story_id.clone(),
                        task_id: tid.clone(),
                    });
                } else {
                    self.select_reader_item(ReaderItem::Story(entry.story_id.clone()));
                }
            } else {
                self.open_story(
                    entry.story_id.clone(),
                    DrawerTab::Overview,
                    entry.task_id.clone(),
                );
            }
        }
    }

    #[cfg(not(feature="deep_links"))]
    pub fn navigate_back(mut self) {
        let prev = self.drawer_history.write().pop();
        if let Some(entry) = prev {
            let sid = entry.story_id.clone();
            self.selected_story_id.set(Some(sid.clone()));
            self.selected_story_detail.set(None);
            self.drawer_tab.set(entry.tab);
            self.highlight_task_id.set(None);
            self.hovered_story_id.set(None);
            let project = self.project_id.read().clone();
            self.load_story_detail(project, sid);
        }
    }

    pub fn close_drawer(mut self) {
        #[cfg(feature="deep_links")]
        if self.selected_story_id.peek().is_some(){self.nav.advance(); self.loading.set(false);}
        self.selected_story_id.set(None);
        self.selected_story_detail.set(None);
        self.hovered_story_id.set(None);
        self.drawer_history.write().clear();
        self.highlight_task_id.set(None);
    }

    /// Return the document ID expected by the active `ReaderItem` (either the selected Doc
    /// itself or the active Plan doc for a selected Story).
    pub fn active_reader_doc_id(&self) -> Option<String> {
        let cur = self.reader_item.read().clone()?;
        match cur {
            ReaderItem::Doc(did) => Some(did),
            ReaderItem::Story(sid) => {
                if let Some((detail_sid, detail)) = self.reader_story_detail.read().as_ref()
                    && detail_sid == &sid
                    && let Some(ref plan) = detail.active_plan
                {
                    return Some(plan.id.as_str().to_owned());
                }
                let bundle = self.bundle.read();
                story_active_plan_doc(&sid, &bundle.docs).map(|d| d.id.as_str().to_owned())
            }
            ReaderItem::Epic(_) | ReaderItem::Task { .. } => None,
        }
    }

    fn load_reader_doc(mut self, project: String, doc_id: String) {
        self.reader_doc_loading.set(true);
        #[cfg(feature="deep_links")]
        let seq=*self.nav.seq.peek();
        spawn(async move {
            let res = api::fetch_doc_content(&project, &doc_id).await;
            #[cfg(feature="deep_links")]
            if *self.nav.seq.peek()!=seq{return}
            if self.active_reader_doc_id().as_deref() == Some(doc_id.as_str()) {
                self.reader_doc_content.set(Some((doc_id, res)));
                self.reader_doc_loading.set(false);
            }
        });
    }

    fn load_reader_story_detail(mut self, project: String, story_id: String) {
        #[cfg(feature="deep_links")]
        let seq=*self.nav.seq.peek();
        spawn(async move {
            #[cfg(feature="deep_links")]
            if *self.nav.seq.peek()!=seq{return}
            let result=api::fetch_story_detail(&project,&story_id).await;
            #[cfg(feature="deep_links")]
            if *self.nav.seq.peek()!=seq{return}
            if let Ok(detail) = result
                && matches!(
                    self.reader_item.read().as_ref(),
                    Some(ReaderItem::Story(cur)) if cur == &story_id
                )
            {
                let plan_id = detail
                    .active_plan
                    .as_ref()
                    .map(|d| d.id.as_str().to_owned());
                self.reader_story_detail.set(Some((story_id, detail)));
                if let Some(pid) = plan_id {
                    let already_loaded = self
                        .reader_doc_content
                        .read()
                        .as_ref()
                        .is_some_and(|(cid, _)| cid == &pid);
                    if !already_loaded && !*self.reader_doc_loading.read() {
                        self.load_reader_doc(project, pid);
                    }
                }
            }
        });
    }

    /// Ensure the given doc ID is fetched into `reader_doc_content` without touching history.
    pub fn ensure_reader_doc_loaded(self, doc_id: String) {
        let project = self.project_id.read().clone();
        self.load_reader_doc(project, doc_id);
    }

    fn apply_reader_item(mut self, item: ReaderItem, push_history: bool) {
        #[cfg(feature="deep_links")]
        {
            self.nav.automatic.set(!push_history);
            match &item {
                ReaderItem::Story(id)=>return self.open_story(id.clone(), DrawerTab::Overview,None),
                ReaderItem::Task{story_id,task_id}=>return self.open_story(story_id.clone(),DrawerTab::Overview,Some(task_id.clone())),
                _=>{}
            }
            self.nav.advance();
            self.loading.set(false);
        }
        if push_history && !cfg!(feature="deep_links") {
            let prev = self.reader_item.read().clone();
            if let Some(prev_item) = prev
                && prev_item != item
            {
                self.reader_history.write().push(prev_item);
            }
        }

        // Ensure the target item is visible in the left rail where helpful
        match &item {
            ReaderItem::Doc(doc_id) => {
                let is_superseded = self
                    .bundle
                    .read()
                    .docs
                    .iter()
                    .find(|d| d.id.as_str() == doc_id)
                    .is_some_and(is_doc_superseded_or_archived);
                if !cfg!(feature="doc_archive") && is_superseded && !*self.show_superseded_docs.read() {
                    self.show_superseded_docs.set(true);
                }
            }
            ReaderItem::Epic(_) => {
                self.collapsed_doc_groups.write().remove("grp-work");
            }
            ReaderItem::Story(story_id) => {
                let story_meta = self
                    .bundle
                    .read()
                    .stories
                    .iter()
                    .find(|s| s.id.as_str() == story_id)
                    .map(|s| (s.epic_id.as_str().to_owned(), s.stage.is_done()));
                if let Some((epic_id, is_done)) = story_meta {
                    if is_done && !*self.show_done_work.read() {
                        self.show_done_work.set(true);
                    }
                    let mut collapsed = self.collapsed_doc_groups.write();
                    collapsed.remove("grp-work");
                    collapsed.remove(&format!("work-epic-{epic_id}"));
                }
            }
            ReaderItem::Task { story_id, .. } => {
                let story_meta = self
                    .bundle
                    .read()
                    .stories
                    .iter()
                    .find(|s| s.id.as_str() == story_id)
                    .map(|s| (s.epic_id.as_str().to_owned(), s.stage.is_done()));
                if let Some((epic_id, is_done)) = story_meta {
                    if is_done && !*self.show_done_work.read() {
                        self.show_done_work.set(true);
                    }
                    let mut collapsed = self.collapsed_doc_groups.write();
                    collapsed.remove("grp-work");
                    collapsed.remove(&format!("work-epic-{epic_id}"));
                }
                self.expanded_work_stories.write().insert(story_id.clone());
            }
        }

        self.reader_item.set(Some(item.clone()));
        dom::scroll_element_to_top("readerScroll");

        let project = self.project_id.read().clone();
        match item {
            ReaderItem::Doc(doc_id) => {
                self.load_reader_doc(project, doc_id);
            }
            ReaderItem::Story(story_id) => {
                let plan_id = story_active_plan_doc(&story_id, &self.bundle.read().docs)
                    .map(|d| d.id.as_str().to_owned());
                if let Some(pid) = plan_id {
                    self.load_reader_doc(project.clone(), pid);
                } else {
                    self.reader_doc_loading.set(false);
                }
                self.load_reader_story_detail(project, story_id);
            }
            ReaderItem::Epic(_) | ReaderItem::Task { .. } => {
                self.reader_doc_loading.set(false);
            }
        }
    }

    /// Navigate inside `Docs & Map` (pushing the previous `ReaderItem` onto `reader_history`).
    pub fn select_reader_item(self, item: ReaderItem) {
        self.apply_reader_item(item, true);
    }

    /// Set the initial `ReaderItem` without recording a history step.
    pub fn select_reader_item_initial(self, item: ReaderItem) {
        self.apply_reader_item(item, false);
    }

    /// Step back to the previous item inside `Docs & Map`.
    pub fn reader_navigate_back(mut self) {
        let prev = self.reader_history.write().pop();
        if let Some(item) = prev {
            self.apply_reader_item(item, false);
        }
    }

    /// Select a document inside the split-pane Docs & Map reader and fetch its live content.
    pub fn select_doc(self, doc_id: String) {
        self.select_reader_item(ReaderItem::Doc(doc_id));
    }

    /// Navigate straight to `Docs & Map` with `doc_id` loaded in the reading pane.
    pub fn open_doc_in_reader(mut self, doc_id: String) {
        self.modal.set(None);
        self.close_drawer();
        self.view.set(ActiveView::Docs);
        self.select_doc(doc_id);
    }

    /// Jump from `Docs & Map` out to the Cockpit board with the Story Drawer open.
    pub fn open_story_on_board(mut self, story_id: String, task_id: Option<String>) {
        let story_rel = self
            .bundle
            .read()
            .stories
            .iter()
            .find(|s| s.id.as_str() == story_id)
            .map(|s| (s.release_id.to_string(), s.epic_id.to_string()));
        if let Some((s_rel, epic)) = story_rel {
            if !self.board_epic.read().is_empty() {
                self.set_board_epic(epic);
            }
            let cur_rel = self.release_id.read().clone();
            if cur_rel != "all" && cur_rel != s_rel {
                self.release_id.set(s_rel);
            }
        }
        self.modal.set(None);
        self.view.set(ActiveView::Cockpit);
        self.open_story(story_id, DrawerTab::Overview, task_id);
    }

    /// Jump from `Docs & Map` out to the Cockpit board grouped by Epic.
    pub fn open_epic_on_board(mut self, epic_id: String) {
        self.set_board_epic(epic_id);
        self.modal.set(None);
        self.close_drawer();
        self.group_by_epic.set(true);
        self.view.set(ActiveView::Cockpit);
    }

    pub fn open_doc_modal(mut self, doc_id: String) {
        if cfg!(feature="deep_links"){return self.open_doc_in_reader(doc_id)}
        self.modal.set(Some(ActiveModal::DocViewer(doc_id.clone())));
        self.active_doc_content.set(None);
        let project = self.project_id.read().clone();
        spawn(async move {
            let res = api::fetch_doc_content(&project, &doc_id).await;
            self.active_doc_content.set(Some(res));
        });
    }

    pub fn handle_escape(mut self) {
        if self.modal.read().is_some() {
            self.modal.set(None);
        } else if self.selected_story_id.read().is_some() {
            self.close_drawer();
        } else if self.your_turn_tray.read().is_some() {
            self.your_turn_tray.set(None);
        }
    }
}
