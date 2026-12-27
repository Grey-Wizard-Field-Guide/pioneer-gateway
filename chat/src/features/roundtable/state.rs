//! Per-pane state and shared context providers for the 2D Map Debugger & Round Table pane.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use dioxus::prelude::*;
use feat_roundtable::{
    RoundTableSettings,
    nav_types::{About, Commit, DeskFilter, Project, Summary, ViewPlace, Viewpoint},
};
use serde::Deserialize;

use super::api::{self, ApiError, SseMsg};

#[derive(Clone, Copy)]
pub struct Tabs {
    pub open: Signal<Vec<Tab>>,
    pub front: Signal<Option<String>>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Tab {
    pub slug: String,
    pub viewpoint: Viewpoint,
    pub repo: Option<String>,
    pub commit: Option<String>,
    pub places: BTreeMap<Viewpoint, ViewPlace>,
    pub desk: Option<DeskFilter>,
}

impl Tab {
    pub fn new(slug: &str, default_vp: Viewpoint) -> Self {
        Self {
            slug: slug.to_owned(),
            viewpoint: default_vp,
            repo: None,
            commit: None,
            places: BTreeMap::new(),
            desk: None,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Feed {
    pub projects: Signal<Vec<Summary>>,
    pub open: Signal<BTreeMap<String, Project>>,
    pub commits: Signal<BTreeMap<(String, String), Vec<Commit>>>,
    pub maps: Signal<Vec<String>>,
    pub service_error: Signal<Option<ApiError>>,
    pub stream_note: Signal<Option<String>>,
}

#[derive(Clone, Copy)]
pub struct MapsChanged(pub Signal<(u64, Option<String>)>);

#[derive(Clone, Copy)]
pub struct RoomChanged(pub Signal<(u64, String, String)>);

impl RoomChanged {
    pub fn names(slug: &str, repo: &str, project: &str, of: &str) -> bool {
        (slug.is_empty() || slug == project) && (repo.is_empty() || repo == of)
    }
}

#[derive(Clone, Copy)]
pub struct ToolPress(pub Signal<(u64, Tool)>);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tool {
    None,
    Fit,
    Relayout,
}

impl ToolPress {
    pub fn press(mut self, tool: Tool) {
        let n = self.0.peek().0;
        self.0.set((n + 1, tool));
    }
}

#[derive(Clone, Copy)]
pub struct Trace(pub Signal<bool>);

#[derive(Clone, Copy)]
pub struct CardOpen(pub Signal<bool>);

#[derive(Clone, Copy)]
pub struct SearchOpen(pub Signal<bool>);

#[derive(Clone, Copy)]
pub struct AboutView(pub Signal<Option<About>>);

#[derive(Clone, Copy)]
pub struct PaneConfig(pub Signal<RoundTableSettings>);

/// Signalled when the user clicks Retry on an offline/error card.
#[derive(Clone, Copy)]
pub struct RetryTick(pub Signal<u64>);

#[derive(Clone)]
pub struct Places {
    live: Rc<RefCell<HashMap<(String, Viewpoint), Signal<ViewPlace>>>>,
    owner: ScopeId,
    pub mounts: Signal<u64>,
    previous: Signal<Option<String>>,
}

impl Places {
    pub fn new(owner: ScopeId) -> Self {
        Self {
            live: Rc::new(RefCell::new(HashMap::new())),
            owner,
            mounts: Signal::new(0),
            previous: Signal::new(None),
        }
    }

    pub fn get(&self, tab: &Tab, vp: Viewpoint) -> Signal<ViewPlace> {
        *self
            .live
            .borrow_mut()
            .entry((tab.slug.clone(), vp))
            .or_insert_with(|| {
                Signal::new_in_scope(
                    tab.places.get(&vp).cloned().unwrap_or_default(),
                    self.owner,
                )
            })
    }

    fn remember(&self, tabs: &mut [Tab]) {
        for ((slug, vp), sig) in self.live.borrow().iter() {
            if let Some(t) = tabs.iter_mut().find(|t| &t.slug == slug) {
                let now = sig.peek().clone();
                if t.places.get(vp) != Some(&now) {
                    t.places.insert(*vp, now);
                }
            }
        }
    }
}

pub fn go(tabs: Tabs, places: &Places, change: impl FnOnce(&mut Vec<Tab>, &mut Option<String>)) {
    let (mut open, mut front) = (tabs.open, tabs.front);
    let mut o = open.peek().clone();
    let mut f = front.peek().clone();
    places.remember(&mut o);
    let before: Vec<(String, Option<String>, Option<String>)> = o
        .iter()
        .map(|t| (t.slug.clone(), t.repo.clone(), t.commit.clone()))
        .collect();
    change(&mut o, &mut f);
    drop_moved_filters(&before, &mut o);
    if *open.peek() != o {
        open.set(o);
    }
    if *front.peek() != f {
        let mut previous = places.previous;
        previous.set(front.peek().clone());
        front.set(f);
    }
}

fn drop_moved_filters(before: &[(String, Option<String>, Option<String>)], tabs: &mut [Tab]) {
    let same_commit = |a: &Option<String>, b: &Option<String>| match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.starts_with(b.as_str()) || b.starts_with(a.as_str()),
        _ => false,
    };
    for t in tabs.iter_mut().filter(|t| t.desk.is_some()) {
        if let Some((_, repo, commit)) = before.iter().find(|(s, _, _)| s == &t.slug)
            && (repo != &t.repo || !same_commit(commit, &t.commit))
        {
            t.desk = None;
        }
    }
}

pub fn close_tab(tabs: Tabs, places: &Places, slug: &str) {
    let previous = places.previous.peek().clone();
    go(tabs, places, |open, front| {
        let at = open.iter().position(|t| t.slug == slug);
        open.retain(|t| t.slug != slug);
        if front.as_deref() == Some(slug) {
            *front = previous
                .filter(|p| p != slug && open.iter().any(|t| t.slug == *p))
                .or_else(|| {
                    at.and_then(|i| open.get(i).or_else(|| open.last()))
                        .map(|t| t.slug.clone())
                });
        }
    });
}

pub fn go_front(tabs: Tabs, places: &Places, edit: impl FnOnce(&mut Tab)) {
    go(tabs, places, |open, front| {
        if let Some(t) = front
            .as_ref()
            .and_then(|k| open.iter_mut().find(|t| &t.slug == k))
        {
            edit(t);
        }
    });
}

pub fn ask_commits(mut feed: Feed, slug: String, repo: String) {
    spawn(async move {
        match api::fetch_commits(&slug, &repo).await {
            Ok(c) => {
                if feed.commits.peek().get(&(slug.clone(), repo.clone())) != Some(&c) {
                    feed.commits.with_mut(|m| {
                        m.insert((slug, repo), c);
                    });
                }
            }
            Err(e) if e.is_offline() || e.is_unrecognised() => {
                feed.service_error.set(Some(e));
            }
            Err(_) => {}
        }
    });
}

pub fn ask_project(mut feed: Feed, slug: String, repo: Option<String>) {
    spawn(async move {
        match api::fetch_project(&slug).await {
            Ok(p) => {
                if let Some(r) = repo.or_else(|| p.repos.first().map(|r| r.name.clone())) {
                    ask_commits(feed, slug.clone(), r);
                }
                if feed.open.peek().get(&slug) != Some(&p) {
                    feed.open.with_mut(|m| {
                        m.insert(slug, p);
                    });
                }
                if feed.service_error.peek().is_some() {
                    feed.service_error.set(None);
                }
            }
            Err(e) => {
                feed.service_error.set(Some(e));
            }
        }
    });
}

pub fn load_initial_projects(
    mut feed: Feed,
    mut tabs: Tabs,
    cfg: PaneConfig,
) {
    spawn(async move {
        if let Ok(settings) = api::fetch_settings().await {
            let mut c = cfg.0;
            c.set(settings);
        }
        match api::fetch_projects().await {
            Ok(list) => {
                feed.service_error.set(None);
                feed.projects.set(list.clone());
                if tabs.open.peek().is_empty() && !list.is_empty() {
                    let vp = cfg.0.peek().initial_viewpoint();
                    let opened: Vec<Tab> = list.iter().map(|s| Tab::new(&s.slug, vp)).collect();
                    let front = opened.first().map(|t| t.slug.clone());
                    tabs.open.set(opened);
                    tabs.front.set(front);
                }
                for t in tabs.open.peek().iter() {
                    ask_project(feed, t.slug.clone(), t.repo.clone());
                }
            }
            Err(e) => {
                feed.service_error.set(Some(e));
            }
        }
    });
}

#[derive(Deserialize)]
struct CommitsEvent {
    project: String,
    repo: String,
    commits: Vec<Commit>,
}

#[derive(Deserialize)]
struct RoomEvent {
    project: String,
    repo: String,
}

fn nudge_room(room: RoomChanged, slug: String, repo: String) {
    let mut sig = room.0;
    let n = sig.peek().0;
    sig.set((n + 1, slug, repo));
}

fn bump_maps(changed: MapsChanged, slug: Option<String>) {
    let mut sig = changed.0;
    let n = sig.peek().0;
    sig.set((n + 1, slug));
}

pub fn handle_sse_msg(
    msg: SseMsg,
    mut feed: Feed,
    mut tabs: Tabs,
    cfg: PaneConfig,
    changed: MapsChanged,
    room: RoomChanged,
    started: &Cell<bool>,
) {
    match msg {
        SseMsg::Connected => {
            feed.stream_note.set(None);
        }
        SseMsg::Error(err) => {
            if err.is_too_many_streams() {
                feed.stream_note
                    .set(Some("Live updates paused (maximum streams reached).".into()));
            } else if err.is_offline() || err.is_unrecognised() {
                feed.service_error.set(Some(err));
            }
        }
        SseMsg::Event { name, data } => match name.as_str() {
            "projects" => {
                let Ok(list) = serde_json::from_str::<Vec<Summary>>(&data) else {
                    return;
                };
                if *feed.projects.peek() != list {
                    feed.projects.set(list.clone());
                }
                let was_err = feed.service_error.peek().is_some();
                if was_err {
                    feed.service_error.set(None);
                }
                let first = !started.get();
                if first {
                    started.set(true);
                    if tabs.open.peek().is_empty() && !list.is_empty() {
                        let vp = cfg.0.peek().initial_viewpoint();
                        let opened: Vec<Tab> =
                            list.iter().map(|s| Tab::new(&s.slug, vp)).collect();
                        let front = opened.first().map(|t| t.slug.clone());
                        tabs.open.set(opened);
                        tabs.front.set(front);
                    }
                }
                let gone = |t: &Tab| !list.iter().any(|x| x.slug == t.slug);
                if tabs.open.peek().iter().any(gone) {
                    let front = tabs.front.peek().clone();
                    let open: Vec<Tab> = tabs
                        .open
                        .peek()
                        .iter()
                        .filter(|t| !gone(t))
                        .cloned()
                        .collect();
                    if front
                        .as_ref()
                        .is_some_and(|k| !open.iter().any(|t| &t.slug == k))
                    {
                        tabs.front.set(open.first().map(|t| t.slug.clone()));
                    }
                    tabs.open.set(open);
                }
                if first || was_err {
                    for t in tabs.open.peek().iter() {
                        ask_project(feed, t.slug.clone(), t.repo.clone());
                    }
                }
                if was_err {
                    nudge_room(room, String::new(), String::new());
                }
            }
            "maps" => {
                if let Ok(m) = serde_json::from_str::<Vec<String>>(&data) {
                    if *feed.maps.peek() != m {
                        feed.maps.set(m);
                    }
                    bump_maps(changed, None);
                }
            }
            "project" => {
                let Ok(p) = serde_json::from_str::<Project>(&data) else {
                    return;
                };
                let was_running = |slug: &str, repo: &str| {
                    feed.open.peek().get(slug).is_some_and(|old| {
                        old.repos.iter().any(|r| {
                            r.name == repo
                                && r.job.as_ref().is_some_and(|j| j.state == "running")
                        })
                    })
                };
                if p.repos.iter().any(|r| {
                    r.job.as_ref().is_some_and(|j| j.state != "running")
                        && was_running(&p.slug, &r.name)
                }) {
                    bump_maps(changed, Some(p.slug.clone()));
                }
                let open = tabs.open.peek().iter().any(|t| t.slug == p.slug);
                if open && feed.open.peek().get(&p.slug) != Some(&p) {
                    feed.open.with_mut(|m| {
                        m.insert(p.slug.clone(), p);
                    });
                }
            }
            "room" => {
                if let Ok(r) = serde_json::from_str::<RoomEvent>(&data) {
                    nudge_room(room, r.project, r.repo);
                }
            }
            "commits" => {
                let Ok(c) = serde_json::from_str::<CommitsEvent>(&data) else {
                    return;
                };
                let key = (c.project, c.repo);
                if feed.commits.peek().get(&key) != Some(&c.commits) {
                    let slug = key.0.clone();
                    feed.commits.with_mut(|m| {
                        m.insert(key, c.commits);
                    });
                    bump_maps(changed, Some(slug));
                }
            }
            _ => {}
        },
    }
}
