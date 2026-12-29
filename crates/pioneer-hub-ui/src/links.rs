//! One navigation controller for shared URLs, browser traversal and item selection.
use crate::{
    api, dom,
    state::{ActiveModal, ActiveView, DrawerTab, HubState, ReaderItem, TaskFilter},
};
use dioxus::prelude::*;
use std::collections::BTreeMap;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Route {
    project: String,
    view: String,
    release: String,
    epic: String,
    doc: String,
    story: String,
    task: String,
}

fn encode(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for (i, b) in s.bytes().enumerate() {
        if b.is_ascii_alphanumeric() || b == b'-' || (b == b'.' && i + 1 < s.len()) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}
fn decode(s: &str) -> Result<String, String> {
    let mut bytes = Vec::new();
    let mut it = s.bytes();
    while let Some(b) = it.next() {
        bytes.push(if b == b'%' {
            let mut hex = || {
                it.next()
                    .and_then(|v| (v as char).to_digit(16))
                    .ok_or("Invalid percent encoding")
            };
            (hex()? * 16 + hex()?) as u8
        } else {
            b
        });
    }
    let value = String::from_utf8(bytes).map_err(|_| "Invalid text encoding")?;
    if value.trim().is_empty()
        || value.chars().any(char::is_control)
        || value.contains(['/', '\\'])
        || matches!(value.as_str(), "." | "..")
    {
        return Err("Invalid or empty link value".into());
    }
    Ok(value)
}
impl Route {
    fn item(&self) -> bool {
        !self.doc.is_empty() || !self.story.is_empty()
    }
    fn parse(hash: &str) -> Result<Self, String> {
        let raw = hash.trim_start_matches('#').trim_start_matches('?');
        let mut fields = BTreeMap::new();
        if !raw.is_empty() {
            for pair in raw.split('&') {
                let (key, value) = pair.split_once('=').ok_or("Incomplete link")?;
                if fields.insert(key, decode(value)?).is_some() {
                    return Err("Duplicate link key".into());
                }
            }
        }
        if let Some(embed_val) = fields.remove("embed")
            && !matches!(embed_val.as_str(), "0" | "1")
        {
            return Err("Invalid embed flag".into());
        }
        let mut take = |k: &str| fields.remove(k).unwrap_or_default();
        let mut r = Self {
            project: take("project"),
            view: take("view"),
            release: take("release"),
            epic: take("epic"),
            doc: take("doc"),
            story: take("story"),
            task: take("task"),
        };
        if !r.task.is_empty() && r.story.is_empty() {
            return Err("A task link needs its parent story".into());
        }
        if !r.doc.is_empty() && !r.story.is_empty() {
            return Err("Choose one document or story".into());
        }
        if r.item() {
            if r.project.is_empty() || !fields.is_empty() {
                return Err("Item links need a project and recognized keys".into());
            }
            if r.view.is_empty() {
                r.view = if r.doc.is_empty() { "cockpit" } else { "docs" }.into()
            }
            if r.release.is_empty() {
                r.release = "all".into()
            }
        }
        if !r.view.is_empty() {
            let view = ActiveView::from_slug(&r.view).ok_or("Unknown Hub view")?;
            r.view = view.slug().into();
            if r.item() && (view == ActiveView::Docs) == r.doc.is_empty() {
                return Err("This view cannot open that item".into());
            }
        }
        Ok(r)
    }
    fn hash(&self) -> String {
        let mut parts = Vec::new();
        for (key, value) in [
            ("project", &self.project),
            ("view", &self.view),
            ("release", &self.release),
            ("epic", &self.epic),
            ("doc", &self.doc),
            ("story", &self.story),
            ("task", &self.task),
        ] {
            if value.is_empty()
                || (key == "release" && self.view == "priorities")
                || (key == "epic" && (self.view != "cockpit" || !cfg!(feature = "epic-filter")))
            {
                continue;
            }
            parts.push(format!("{key}={}", encode(value)));
        }
        format!("#{}", parts.join("&"))
    }
    fn current(s: HubState) -> Self {
        let mut r = Self {
            project: (s.project_id)(),
            view: (s.view)().slug().into(),
            release: (s.release_id)(),
            epic: (s.board_epic)(),
            ..Default::default()
        };
        if let Some(id) = (s.selected_story_id)() {
            r.story = id;
            r.task = (s.highlight_task_id)().unwrap_or_default();
            if r.view == "docs" {
                r.view = "cockpit".into()
            }
        } else if r.view == "docs"
            && let Some(ReaderItem::Doc(id)) = (s.reader_item)()
        {
            r.doc = id
        }
        r
    }
    fn url(&self) -> String {
        let base = web_sys::window()
            .and_then(|w| w.location().href().ok())
            .unwrap_or_default();
        format!(
            "{}{}",
            base.split('#').next().unwrap_or_default(),
            self.hash()
        )
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Nav {
    pub seq: Signal<u64>,
    pub pending: Signal<bool>,
    pub failure: Signal<Option<String>>,
    pub warning: Signal<String>,
    pub back: Signal<bool>,
    previous: Signal<Option<Route>>,
    seen: Signal<String>,
    pub automatic: Signal<bool>,
    entry_seq: Signal<u64>,
    session: u64,
}
impl Nav {
    pub fn init() -> Self {
        Self {
            seq: use_signal(|| 0),
            pending: use_signal(|| true),
            failure: use_signal(|| None),
            warning: use_signal(String::new),
            back: use_signal(|| false),
            previous: use_signal(|| None),
            seen: use_signal(String::new),
            automatic: use_signal(|| false),
            entry_seq: use_signal(|| 0),
            session: use_hook(|| js_sys::Date::now() as u64),
        }
    }
    pub fn advance(mut self) -> u64 {
        let n = *self.seq.peek() + 1;
        self.seq.set(n);
        n
    }
    // A browser traversal can deliver both events. Deduplicate by entry and
    // fragment, not just URL (two separate visits may have the same URL).
    fn entry(self) -> String {
        web_sys::window()
            .and_then(|w| w.history().ok()?.state().ok()?.as_string())
            .unwrap_or_default()
    }
    fn fingerprint(self) -> String {
        let hash = web_sys::window()
            .and_then(|w| w.location().hash().ok())
            .unwrap_or_default();
        format!("{hash}|{}", self.entry())
    }
    fn mark(mut self, push: bool) {
        let Some(w) = web_sys::window() else { return };
        let Ok(h) = w.history() else { return };
        let prefix = format!("hub-{}:", self.session);
        let prev = self.entry();
        let own = prev.starts_with(&prefix);
        if push || !own {
            let parent = if own && push {
                prev.split('|').next().unwrap_or("")
            } else {
                ""
            };
            let next = *self.entry_seq.peek() + 1;
            self.entry_seq.set(next);
            let id = format!("{prefix}{next}|{parent}");
            let _ = h.replace_state_with_url(&JsValue::from_str(&id), "", None);
        }
        self.back.set(
            self.entry()
                .split_once('|')
                .is_some_and(|(_, parent)| parent.starts_with(&prefix)),
        );
        self.seen.set(self.fingerprint());
    }
    fn write(self, r: &Route, push: bool) {
        let Some(w) = web_sys::window() else { return };
        let Ok(h) = w.history() else { return };
        let hash = r.hash();
        let entry = h.state().unwrap_or_default();
        let result = if push {
            h.push_state_with_url(&entry, "", Some(&hash))
        } else {
            h.replace_state_with_url(&entry, "", Some(&hash))
        };
        if result.is_ok() {
            self.mark(push)
        }
    }
}

pub struct Listeners(Closure<dyn FnMut(web_sys::Event)>);
impl Drop for Listeners {
    fn drop(&mut self) {
        if let Some(w) = web_sys::window() {
            for name in ["hashchange", "popstate"] {
                let _ =
                    w.remove_event_listener_with_callback(name, self.0.as_ref().unchecked_ref());
            }
        }
    }
}
pub fn install(s: HubState) -> Listeners {
    let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
        let Some(w) = web_sys::window() else { return };
        let key = format!(
            "{}|{}",
            w.location().hash().unwrap_or_default(),
            s.nav.entry()
        );
        if *s.nav.seen.peek() != key {
            inbound(s);
        }
    });
    if let Some(w) = web_sys::window() {
        for name in ["hashchange", "popstate"] {
            let _ = w.add_event_listener_with_callback(name, cb.as_ref().unchecked_ref());
        }
    }
    Listeners(cb)
}
pub fn inbound(mut s: HubState) {
    let Some(w) = web_sys::window() else { return };
    let hash = w.location().hash().unwrap_or_default();
    s.nav.seen.set(format!("{}|{}", hash, s.nav.entry()));
    let mut r = match Route::parse(&hash) {
        Ok(r) => r,
        Err(e) => {
            s.nav.advance();
            clear(s);
            fail(s, e);
            return;
        }
    };
    if !r.item() {
        let saved = dom::load_nav_state();
        if r.project.is_empty() {
            r.project = saved.project.unwrap_or_default()
        }
        if r.view.is_empty() {
            r.view = saved.view.unwrap_or_default()
        }
        if !cfg!(feature="release_completion") && r.release.is_empty() {
            r.release = saved.release.unwrap_or_default()
        }
        if r.epic.is_empty() && hash.is_empty() {
            r.epic = dom::board_epic(&r.project, None);
        }
    }
    hydrate(s, r, false, false);
}
fn clear(mut s: HubState) {
    s.nav.pending.set(true);
    s.nav.automatic.set(false);
    s.nav.failure.set(None);
    s.nav.warning.set(String::new());
    s.close_drawer();
    s.modal.set(None);
    s.your_turn_tray.set(None);
    s.reader_item.set(None);
    s.reader_history.write().clear();
    s.reader_doc_content.set(None);
    s.reader_story_detail.set(None);
    s.reader_doc_loading.set(false);
    s.error.set(None);
}
fn fail(mut s: HubState, message: String) {
    s.nav.failure.set(Some(message));
    s.loading.set(false);
    s.nav.pending.set(false);
}
pub fn refresh(s: HubState, project: Option<String>) {
    if s.nav.failure.peek().is_some() || *s.nav.pending.peek() {
        inbound(s);
        return;
    }
    let mut r = Route::current(s);
    let switch = project.is_some_and(|id| {
        if id == r.project {
            return false;
        }
        r = Route {
            epic: dom::board_epic(&id, None),
            project: id,
            view: r.view.clone(),
            ..Default::default()
        };
        true
    });
    hydrate(s, r, switch, !switch);
}
// A foreign reference is resolved only after the user explicitly switches.
// Use the same generation guards as browser navigation for every fetch.
#[cfg(feature = "cockpit_search")]
pub(crate) fn switch_ticket(s: HubState, project: String, task: bool, id: String) {
    let mut r = Route {
        project,
        view: "cockpit".into(),
        release: "all".into(),
        ..Default::default()
    };
    if task {
        r.task = id;
    } else {
        r.story = id;
    }
    hydrate(s, r, true, false);
}

fn hydrate(mut s: HubState, mut r: Route, switch: bool, refresh: bool) {
    if !refresh {
        clear(s);
        if r.project != *s.project_id.peek() {
            s.bundle.set(api::HubBundle::default());
            s.doc_search.set(String::new());
            s.expanded_work_stories.write().clear();
            s.owner_filter.set("all".to_owned());
            s.task_filter.set(TaskFilter::All);
            s.blocked_only.set(false);
            s.critical_only.set(false);
        }
    }
    let seq = s.nav.advance();
    s.loading.set(true);
    dioxus::dioxus_core::spawn_forever(async move {
        let result = async {
            let projects = api::fetch_projects().await?;
            if r.project.is_empty() {
                r.project = projects
                    .first()
                    .ok_or("No projects available")?
                    .id
                    .to_string()
            }
            if let Some(found) = projects
                .iter()
                .find(|p| p.id.as_str() == r.project || p.slug == r.project)
            {
                r.project = found.id.to_string();
            } else {
                return Err("Unknown Hub project".to_string());
            }
            let mut bundle = api::fetch_project_bundle(projects, &r.project).await?;
            #[cfg(feature = "cockpit_search")]
            if switch && !r.task.is_empty() && r.story.is_empty() {
                r.story = bundle
                    .tasks
                    .iter()
                    .find(|t| t.id.as_str() == r.task && t.project_id.as_str() == r.project)
                    .ok_or("Task not found in the selected project")?
                    .story_id
                    .to_string();
            }
            let mut warning = Vec::new();
            if r.release.is_empty() {
                r.release = bundle
                    .releases
                    .iter()
                    .filter(|v| !cfg!(feature="release_completion") || v.release.archived_at.is_none())
                    .min_by_key(|v| if cfg!(feature="release_completion"){v.release.sort_order}else{0})
                    .map(|v| v.release.id.to_string())
                    .unwrap_or("all".into())
            }
            let stale_release = r.release != "all"
                && !bundle
                    .releases
                    .iter()
                    .any(|v| v.release.id.as_str() == r.release);
            if stale_release {
                if !cfg!(feature = "hub_polish") || r.view != "docs" {
                    warning.push("Release unavailable. Showing all releases.");
                }
                r.release = "all".into();
            }
            if !cfg!(feature = "epic-filter") {
                r.epic.clear()
            }
            if !r.epic.is_empty() && !bundle.epics.iter().any(|v| v.epic.id.as_str() == r.epic) {
                warning.push("Epic unavailable. Showing all epics.");
                r.epic.clear();
            }
            let doc = if !r.doc.is_empty() {
                let d = api::fetch_doc_content(&r.project, &r.doc).await?;
                if d.doc.id.as_str() != r.doc || d.doc.project_id.as_str() != r.project {
                    return Err("Document does not belong to this project".into());
                }
                if !bundle.docs.iter().any(|x| x.id == d.doc.id) {
                    bundle.docs.push(d.doc.clone())
                }
                Some(d)
            } else {
                None
            };
            let story = if !r.story.is_empty() {
                let d = api::fetch_story_detail(&r.project, &r.story).await?;
                if d.story.id.as_str() != r.story || d.story.project_id.as_str() != r.project {
                    return Err("Story does not belong to this project".into());
                }
                if !r.task.is_empty()
                    && !d.tasks.iter().any(|t| {
                        t.id.as_str() == r.task
                            && t.story_id == d.story.id
                            && t.project_id == d.story.project_id
                    })
                {
                    return Err("Task not found in this story".into());
                }
                Some(d)
            } else {
                None
            };
            Ok((bundle, doc, story, warning.join(" "), stale_release))
        }
        .await;
        if *s.nav.seq.peek() != seq || s.nav.fingerprint() != *s.nav.seen.peek() {
            return;
        }
        let (bundle, doc, story, notice, stale_release) = match result {
            Ok(x) => x,
            Err(e) => {
                clear(s);
                fail(s, e);
                return;
            }
        };
        s.bundle.set(bundle);
        s.project_id.set(r.project.clone());
        s.view
            .set(ActiveView::from_slug(&r.view).unwrap_or(ActiveView::Cockpit));
        s.release_id.set(r.release.clone());
        s.board_epic.set(r.epic.clone());
        s.nav.warning.set(notice);
        if let Some(d) = doc {
            s.reader_item.set(Some(ReaderItem::Doc(r.doc.clone())));
            s.reader_doc_content.set(Some((r.doc.clone(), Ok(d))));
            s.reader_doc_loading.set(false);
        }
        if let Some(detail) = story {
            s.selected_story_id.set(Some(r.story.clone()));
            s.selected_story_detail.set(Some(detail));
            if !refresh {
                s.drawer_tab.set(DrawerTab::Overview)
            }
            s.highlight_task_id
                .set((!r.task.is_empty()).then(|| r.task.clone()));
            if !refresh {
                focus_task(s)
            }
        }
        s.loading.set(false);
        if !refresh {
            let committed = Route::current(s);
            if switch {
                preference(dom::LS_PROJECT, &r.project);
                preference(dom::LS_RELEASE, &r.release);
                s.nav.write(&committed, true);
            } else if (cfg!(feature = "hub_polish") && stale_release)
                || (!r.item() && s.nav.warning.peek().is_empty())
            {
                s.nav.write(&committed, false);
            } else {
                s.nav.mark(false)
            }
            s.nav.previous.set(Some(committed));
        }
        s.nav.pending.set(false);
    });
}
fn preference(k: &str, v: &str) {
    if let Some(store) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = store.set_item(k, v);
    }
}
pub(crate) fn navigate_embed(
    mut s: HubState,
    project_slug: Option<String>,
    view: Option<ActiveView>,
    story_id: Option<String>,
    doc_id: Option<String>,
) {
    let current_project = s.project_id.peek().clone();
    let target_project = match project_slug {
        Some(slug) => s
            .bundle
            .peek()
            .projects
            .iter()
            .find(|p| p.id.as_str() == slug || p.slug == slug)
            .map(|p| p.id.to_string())
            .unwrap_or(slug),
        None => current_project.clone(),
    };

    let needs_hydrate = target_project != current_project
        || *s.nav.pending.peek()
        || s.nav.failure.peek().is_some()
        || s.bundle.peek().projects.is_empty();

    if needs_hydrate {
        let mut r = Route {
            project: target_project,
            view: view
                .map(|v| v.slug().to_owned())
                .unwrap_or_else(|| {
                    if doc_id.is_some() {
                        "docs".to_owned()
                    } else if story_id.is_some() {
                        "cockpit".to_owned()
                    } else {
                        s.view.peek().slug().to_owned()
                    }
                }),
            release: if story_id.is_some() || doc_id.is_some() {
                "all".to_owned()
            } else {
                String::new()
            },
            doc: doc_id.unwrap_or_default(),
            story: story_id.unwrap_or_default(),
            ..Default::default()
        };
        if r.project.is_empty() {
            r.project = current_project;
        }
        hydrate(s, r, true, false);
        return;
    }

    if let Some(did) = doc_id {
        s.close_drawer();
        s.open_doc_in_reader(did);
    } else if let Some(sid) = story_id {
        if let Some(v) = view {
            s.view.set(v);
        } else if *s.view.peek() == ActiveView::Docs {
            s.view.set(ActiveView::Cockpit);
        }
        s.open_story(sid, DrawerTab::Overview, None);
    } else if let Some(v) = view {
        s.view.set(v);
    }
}

pub fn sync(mut s: HubState) {
    if (s.nav.pending)() || (s.nav.failure)().is_some() {
        return;
    }
    let r = Route::current(s);
    let Some(prev) = s.nav.previous.peek().clone() else {
        return;
    };
    if prev == r {
        return;
    }
    if s.nav.fingerprint() != *s.nav.seen.peek() {
        return;
    }
    if prev.view != r.view {
        preference(dom::LS_VIEW, &r.view)
    }
    if prev.release != r.release {
        preference(dom::LS_RELEASE, &r.release)
    }
    if prev.epic != r.epic {
        dom::board_epic(&r.project, Some(&r.epic));
    }
    // A default selection belongs to the existing Docs entry. Pushing a
    // new entry here would trap Back on the default document.
    let automatic = *s.nav.automatic.peek();
    s.nav.automatic.set(false);
    let push = prev.view != r.view
        || !automatic
            && r.item()
            && (prev.doc != r.doc || prev.story != r.story || prev.task != r.task);
    s.nav.write(&r, push);
    s.nav.previous.set(Some(r));
}
pub fn back(mut s: HubState) {
    if *s.nav.back.peek() {
        if let Some(w) = web_sys::window()
            && let Ok(h) = w.history()
        {
            let _ = h.back();
        }
    } else {
        s.close_drawer();
        s.reader_item.set(None);
        s.view.set(ActiveView::Cockpit);
    }
}
pub fn focus_task(s: HubState) {
    let seq = *s.nav.seq.peek();
    let Some(id) = s.highlight_task_id.peek().clone() else {
        return;
    };
    dioxus::dioxus_core::spawn_forever(async move {
        for _ in 0..12 {
            gloo_timers::future::TimeoutFuture::new(25).await;
            if *s.nav.seq.peek() != seq || s.highlight_task_id.peek().as_ref() != Some(&id) {
                return;
            }
            if let Some(el) = web_sys::window()
                .and_then(|w| w.document()?.get_element_by_id(&format!("hub-task-{id}")))
                .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
            {
                let _ = el.focus();
                el.scroll_into_view();
                return;
            }
        }
    });
}
#[component]
pub fn LinkError(mut state: HubState, message: String) -> Element {
    rsx! {
        div {class:"card-panel",role:"alert",
            h2 {"Can’t open this Hub link"}
            p {"{message}"}
            button {class:"btn-ghost",onclick:move |_|inbound(state),"Retry"}
            button {class:"btn-ghost",onclick:move |_|{
                let r=Route{view:"cockpit".into(),..Default::default()};
                state.nav.write(&r,false);
                hydrate(state,r,false,false);
            },"Return to Hub"}
        }
    }
}

#[component]
pub fn Conflict(mut state: HubState, story: pioneer_hub_contract::Story) -> Element {
    let view = (state.view)();
    let board = view == ActiveView::Cockpit;
    let release = (state.release_id)();
    let epic = (state.board_epic)();
    let mut reasons = vec![];
    let wrong_release = view.slug() != "priorities" && release != "all" && release != story.release_id.as_str();
    let wrong_epic = board && !epic.is_empty() && epic != story.epic_id.as_str();
    let done = board && story.stage == pioneer_hub_contract::StoryStage::Done;
    let blocked = board && (state.blocked_only)() && story.blocked_reason.is_none();
    let critical = board
        && (state.critical_only)()
        && !state.graph_for_filtered().is_critical(story.id.as_str());
    let collapsed = board
        && (state.group_by_epic)()
        && state
            .collapsed_epics
            .read()
            .contains(story.epic_id.as_str());
    let filters = view == ActiveView::Tasks
        && ((state.task_filter)() != TaskFilter::All || (state.owner_filter)() != "all");
    if wrong_release {
        reasons.push(format!("in release {}", story.release_id))
    }
    if wrong_epic {
        reasons.push(format!("in epic {}", story.epic_id))
    }
    if done {
        reasons.push("in Done".into())
    }
    if blocked {
        reasons.push("outside Blocked only".into())
    }
    if critical {
        reasons.push("outside Critical path".into())
    }
    if collapsed {
        reasons.push("in a collapsed group".into())
    }
    if filters {
        reasons.push("task filters active".into())
    }
    if reasons.is_empty() {
        return rsx! {};
    }
    let message = reasons.join(" · ");
    let key = format!(
        "{}/{}/{release}/{epic}/{message}",
        story.project_id, story.id
    );
    rsx! {
        ConflictNotice{key:"{key}",message,on_reveal:move |_|{
                if wrong_release{crate::find::choose_release(state,story.release_id.to_string());}
                if wrong_epic{state.board_epic.set(story.epic_id.to_string());}
                if collapsed{state.collapsed_epics.write().remove(story.epic_id.as_str());}
                if critical{state.critical_only.set(false)}
                if blocked{state.blocked_only.set(false)}
                if filters{state.task_filter.set(TaskFilter::All);state.owner_filter.set("all".to_owned())}
                if done{state.modal.set(Some(ActiveModal::Done))}
        }}
    }
}

#[component]
fn ConflictNotice(message: String, on_reveal: EventHandler<()>) -> Element {
    let mut dismissed = use_signal(|| false);
    if dismissed() {
        return rsx! {};
    }
    rsx! {
        div{class:"hub-conflict",role:"status","{message} "
            button{class:"btn-ghost",onclick:move |_|on_reveal.call(()),"Reveal"}
            button{class:"btn-ghost",onclick:move |_|dismissed.set(true),"Dismiss"}
        }
    }
}
#[component]
pub fn CopyLink(state: HubState, task: Option<String>) -> Element {
    let mut r = Route::current(state);
    if !r.item() {
        return rsx! {};
    }
    if !r.story.is_empty() {
        r.task = task.unwrap_or_default()
    }
    let url = r.url();
    rsx! {crate::components::ticket::CopyControl{key:"{url}",reference:url.clone(),display:String::new(),kind:"link"}}
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_links() {
        for t in [
            "doc=x",
            "project=p&doc=x&story=y",
            "project=p&doc=x&view=tasks",
            "project=p&view=docs&story=s",
            "project=p&task=x",
            "project=p&doc=%FF",
            "project=p&doc=%ZZ",
            "project=p&doc=x&doc=y",
            "project=p&doc=",
            "project=p&doc=%2E%2E",
            "project=p&doc=x&bad=y",
            "project=p&doc=a%2Fb",
        ] {
            assert!(Route::parse(t).is_err(), "{t}");
        }
    }
    #[cfg(feature = "priority_ranking")]
    #[test]
    fn priorities_omit_board_filters() {
        let mut route = Route::parse("#project=pioneer&view=priorities").unwrap();
        route.release = "0.1.2".into();
        route.epic = "example".into();
        assert_eq!(route.hash(), "#project=pioneer&view=priorities");
        assert_eq!(Route::parse(&route.hash()).unwrap().view, "priorities");
    }
    #[test]
    fn chat_safe_roundtrip() {
        let r = Route {
            doc: "ß %+#&()' _.".into(),
            project: "p".into(),
            view: "docs".into(),
            release: "0.2.0".into(),
            ..Default::default()
        };
        assert!(r.hash().ends_with("%5F%2E"));
        assert_eq!(Route::parse(&r.hash()).unwrap(), r);
        for view in ["tasks", "components", "waves", "cockpit", "releases"] {
            let r = Route::parse(&format!("#project=p&view={view}&story=s&task=t")).unwrap();
            assert_eq!(r, Route::parse(&r.hash()).unwrap());
        }
        assert_eq!(Route::parse("#project=p&doc=x").unwrap().view, "docs");
    }
}
