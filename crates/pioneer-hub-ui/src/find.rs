//! Shared release choice and read-only search of the active project snapshot.
use crate::state::{ActiveModal, DrawerTab, HubState};
use dioxus::prelude::*;
use pioneer_hub_contract::{Rank, Story, StoryStage, Task};

// The nav controller observes this signal, replacing only the filter fields of
// the current URL. In particular, never close a drawer just to change release.
pub fn choose_release(mut state: HubState, id: String) {
    state.release_id.set(id);
    state.your_turn_tray.set(None);
}

#[component]
pub fn ReleasePicker(state: HubState) -> Element {
    let bundle = state.bundle.read();
    let current = (state.release_id)();
    let mut show = use_signal(|| false);
    if !cfg!(feature="release_completion") && let [one] = bundle.releases.as_slice() {
        return rsx! {
            span { id:"singleRelease", "data-release":"{one.release.id}",
                title:"Release · {one.release.name}", "{one.release.name}"
            }
        };
    }
    rsx! {
        select {
            id:"releaseSelect", class:"select-pill hub-release-choice", "aria-label":"Release",
            value:"{current}", onchange: move |ev| choose_release(state, ev.value()),
            for item in bundle.releases.iter().filter(|v| !cfg!(feature="release_completion") || show() || v.release.archived_at.is_none() || v.release.id.as_str()==current) {
                option {key:"{item.release.id}",value:"{item.release.id}",
                    selected: current == item.release.id.as_str(), "Release · {item.release.name}"}
            }
            option {value:"all",selected:current=="all","All releases"}
        }
        if cfg!(feature="release_completion") && bundle.releases.iter().any(|v|v.release.archived_at.is_some()){
            button {class:"toggle-btn", "aria-pressed":show(), onclick:move |_| show.toggle(),
                if show() {"Hide completed"} else {"Show completed"}
            }
        }
    }
}

// Search does not set temporary filters. Clear drops the results, so any
// explicit filter choice (including Reveal) remains the user's chosen board.
#[derive(Clone, Copy)]
pub(crate) struct Hidden {
    pub release: bool,
    pub epic: bool,
    pub blocked: bool,
    pub critical: bool,
    pub collapsed: bool,
    pub done: bool,
    pub quiet: bool,
}

impl Hidden {
    pub fn for_story(
        state: HubState,
        story: &Story,
        is_critical: bool,
        already_shown: bool,
    ) -> Self {
        let release = state.release_id.read();
        let epic = state.board_epic.read();
        Self {
            release: release.as_str() != "all" && release.as_str() != story.release_id.as_str(),
            epic: !epic.is_empty() && epic.as_str() != story.epic_id.as_str(),
            blocked: (state.blocked_only)() && story.blocked_reason.is_none(),
            critical: (state.critical_only)() && !is_critical,
            collapsed: (state.group_by_epic)()
                && state
                    .collapsed_epics
                    .read()
                    .contains(story.epic_id.as_str()),
            done: story.stage == StoryStage::Done,
            quiet: !already_shown
                && story.stage != StoryStage::Done
                && matches!(story.rank, Rank::Could | Rank::Wont),
        }
    }

    fn changes(self, state: HubState, story: &Story) -> String {
        let mut items = vec![];
        if self.release {
            items.push(format!("Release → {}", story.release_id));
        }
        if self.epic {
            let b = state.bundle.read();
            let name = b
                .epics
                .iter()
                .find(|v| v.epic.id == story.epic_id)
                .map(|v| v.epic.title.as_str())
                .unwrap_or(story.epic_id.as_str());
            items.push(format!("Epic → {name}"));
        }
        if self.blocked {
            items.push("Blocked only → off".into());
        }
        if self.critical {
            items.push("Critical path only → off".into());
        }
        if self.collapsed {
            items.push("expand Epic".into());
        }
        if self.done {
            items.push("open Done".into());
        }
        if self.quiet {
            items.push(format!(
                "show this {} card",
                crate::graph::rank_label(story.rank)
            ));
        }
        items.join(" · ")
    }

    fn reveal(self, mut state: HubState, story: &Story) {
        if self.release {
            choose_release(state, story.release_id.to_string());
        }
        if self.epic {
            state.board_epic.set(story.epic_id.to_string());
        }
        if self.blocked {
            state.blocked_only.set(false);
        }
        if self.critical {
            state.critical_only.set(false);
        }
        if self.collapsed {
            state.collapsed_epics.write().remove(story.epic_id.as_str());
        }
        if self.done {
            state.modal.set(Some(ActiveModal::Done));
        }
    }
}

fn matches_words(q: &str, id: &str, title: &str, reference: Option<&str>) -> bool {
    let text = format!("{id} {title} {}", reference.unwrap_or_default()).to_lowercase();
    q.split_whitespace().all(|word| text.contains(word))
}

#[component]
pub fn Results(
    state: HubState,
    mut query: Signal<String>,
    mut revealed: Signal<String>,
) -> Element {
    let bundle = state.bundle.read();
    let project = state.project_id.read();
    let input = query.read().trim().to_owned();
    let parts: Vec<_> = input.split('/').collect();
    let scoped = match parts.as_slice() {
        [slug, kind, id]
            if matches!(*kind, "task" | "story") && !id.is_empty() && !slug.is_empty() =>
        {
            Some((*slug, *kind, *id))
        }
        _ => None,
    };
    if let Some((slug, kind, id)) = scoped
        && slug != project.as_str()
    {
        let known = bundle.projects.iter().any(|p| p.id.as_str() == slug);
        let _target = slug.to_owned();
        let _record = id.to_owned();
        let _task = kind == "task";
        return rsx! {
            div { class:"hub-results",
                article {role:"status",
                    if known {
                        p {"This reference belongs to {slug}. Switch to open the {kind} there."}
                        button {class:"btn-ghost",onclick:move |_|{
                            #[cfg(feature="cockpit_search")]
                            crate::links::switch_ticket(state,_target.clone(),_task,_record.clone());
                        },"Switch project"}
                    } else {p{"Unknown project. Check the project name in the reference."}}
                }
            }
        };
    }
    let words = input.to_lowercase();
    let matches = |kind: &str, id: &str, title: &str, reference: Option<&str>| {
        if let Some((_, k, key)) = scoped {
            kind == k && id == key
        } else {
            matches_words(&words, id, title, reference)
        }
    };
    let mut results: Vec<(&Story, Option<&Task>)> = Vec::new();
    for story in &bundle.stories {
        if matches("story", story.id.as_str(), &story.title, None) {
            results.push((story, None));
        }
        for task in bundle.tasks.iter().filter(|t| t.story_id == story.id) {
            if matches(
                "task",
                task.id.as_str(),
                &task.title,
                task.source_ref.as_deref(),
            ) {
                results.push((story, Some(task)));
            }
        }
    }
    let graph = state.graph_for_filtered();
    rsx! {
        section {class:"hub-results", "aria-label":"Ticket search results",
            p {role:"status",
                if results.is_empty() {"No matching stories or tasks in this project. Try an ID or part of the title."}
                else {"{results.len()} matches across all releases, including Done"}
            }
            for (story,task) in results {
                {
                    let sid = story.id.to_string();
                    let tid = task.map(|t| t.id.to_string());
                    let kind = if task.is_some() {"task"} else {"story"};
                    let id = tid.as_deref().unwrap_or(&sid).to_owned();
                    let title = task.map(|t|t.title.as_str()).unwrap_or(&story.title);
                    let scoped_story = format!("{}/{sid}",project.as_str());
                    let hidden = Hidden::for_story(state, story, graph.is_critical(&sid), *revealed.read()==scoped_story);
                    let changes = hidden.changes(state,story);
                    let reveal = story.clone();
                    let reveal_task = tid.clone();
                    let reveal_label = if hidden.release {format!("Reveal in {}",story.release_id)} else {"Reveal".to_owned()};
                    rsx!{
                        article {key:"{kind}-{id}","data-match-id":"{id}",
                            div {class:"match-ref","{kind} · {id} · {story.release_id} · {story.stage.label()}"}
                            h3 {"{title}"}
                            if task.is_some() {p {"Parent story · {story.title}"}}
                            if !changes.is_empty() {p {class:"match-hidden","Hidden · Reveal — {changes}"}}
                            button {class:"btn-ghost", onclick:move |_|state.open_story(sid.clone(),DrawerTab::Overview,tid.clone()), "Open {kind}"}
                            if !changes.is_empty() {
                                button {class:"btn-ghost",onclick:move |_|{
                                    query.set(String::new());
                                    state.open_story(reveal.id.to_string(), DrawerTab::Overview, reveal_task.clone());
                                    if hidden.quiet { revealed.set(scoped_story.clone()); }
                                    hidden.reveal(state,&reveal);
                                },"{reveal_label}"}
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn word_order_title_and_source_ref() {
        assert!(matches_words(
            "reader docs",
            "task-docs",
            "Fix Reader",
            None
        ));
        assert!(matches_words("item-5", "task", "Rename", Some("ITEM-5")));
        assert!(!matches_words("release name", "task", "Rename", None));
    }
}
