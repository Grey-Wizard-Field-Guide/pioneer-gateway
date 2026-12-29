use crate::state::{ActiveView, DrawerTab, HubState};
use dioxus::prelude::*;
use std::collections::HashSet;

use crate::api::HubBundle;
use pioneer_hub_contract::{Decision, Story, Task};

pub fn decisions<'a>(
    bundle: &'a HubBundle,
    all_release_stories: &[Story],
    current_release: &str,
    board_epic: &str,
) -> Vec<&'a Decision> {
    bundle
        .decisions
        .iter()
        .filter(|d| {
            use pioneer_hub_contract::DecisionTarget;
            if cfg!(feature = "readability") {
                return match &d.target {
                    DecisionTarget::Release(id) => {
                        board_epic.is_empty()
                            && (current_release == "all" || current_release == id.as_str())
                    }
                    DecisionTarget::Story(id) => all_release_stories.iter().any(|s| s.id == *id),
                    DecisionTarget::Epic(id) => {
                        (board_epic.is_empty() || id.as_str() == board_epic)
                            && all_release_stories.iter().any(|s| s.epic_id == *id)
                    }
                    DecisionTarget::Project(_) => board_epic.is_empty() && current_release == "all",
                };
            }
            board_epic.is_empty()
                || match &d.target {
                    DecisionTarget::Epic(id) => id.as_str() == board_epic,
                    DecisionTarget::Story(id) => all_release_stories.iter().any(|s| s.id == *id),
                    _ => false,
                }
        })
        .collect()
}

pub fn blocked<'a>(data: &'a HubBundle, release: &str, epic: &str) -> Vec<&'a Task> {
    let parents: HashSet<_> = data
        .stories
        .iter()
        .filter(|s| {
            (release == "all" || release == s.release_id.as_str())
                && (epic.is_empty() || epic == s.epic_id.as_str())
        })
        .map(|s| &s.id)
        .collect();
    data.tasks
        .iter()
        .filter(|t| {
            parents.contains(&t.story_id) && !t.stage.is_done() && t.blocked_reason.is_some()
        })
        .collect()
}

/// Count individual outstanding tasks even when the parent is Ready.
#[component]
pub fn Blocked(state: HubState, release: String) -> Element {
    let mut expanded = use_signal(|| false);
    let data = state.bundle.read();
    let epic = if (state.view)() == ActiveView::Cockpit {
        (state.board_epic)()
    } else {
        String::new()
    };
    let waiting = blocked(&data, &release, &epic);
    let count = waiting.len();
    if count == 0 {
        return rsx! {span{class:"blocked-none","0 blocked tasks"}};
    }
    rsx! {
     button{class:"yt-chip blocked-count","aria-expanded":expanded(),onclick:move |_|expanded.toggle(),"{count} blocked tasks ▾"}
     if expanded(){
      section{class:"blocked-list","aria-label":"Blocked tasks",
       for task in waiting{
        {
         let sid=task.story_id.to_string();
         let tid=task.id.to_string();
         let owner=task.owner.as_deref().unwrap_or("Unassigned");
         let reason=task.blocked_reason.as_deref().unwrap_or_default();
         rsx!{button{key:"{task.id}", "data-blocked-task":"{task.id}", onclick:move |_|{
           expanded.set(false);state.open_story(sid.clone(),DrawerTab::Overview,Some(tid.clone()))
         },strong{"{task.title}"} span{"{reason}"} small{"{task.id} · Assigned to {owner} · Approver not recorded"}}}
        }
       }
      }
     }
    }
}
