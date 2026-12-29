//! View 1: Cockpit (default Kanban-first board with slim Your Turn strip,
//! thin filter toolbar without hover legend, 7 active columns or Epic swimlanes,
//! unblocked-first per-column ranking with Waiting / Blocked divider, and Done footer strip).

use std::collections::HashSet;

use dioxus::prelude::*;
use pioneer_hub_contract::{Rank, Story, StoryStage};

use crate::components::common::{DecisionBriefCard, RefText, StoryCard};
use crate::graph::{
    BOARD_STAGES, TurnKind, decision_story_id, decision_turn_kind, epic_color,
    partition_column_stories, story_try_note, truncate_chars,
};
use crate::state::{ActiveModal, DrawerTab, HubState, YourTurnTray};

#[component]
pub fn CockpitView(mut state: HubState) -> Element {
    let mut query = use_signal(String::new);
    let mut revealed = use_signal(String::new);
    let mut more = use_signal(|| false);
    let searching = cfg!(feature="cockpit_search") && !query.read().trim().is_empty();
    let compact = cfg!(any(feature="readability", feature="release_filter", feature="cockpit_search"));
    let bundle = state.bundle.read();
    let mut all_release_stories = state.board_stories();
    all_release_stories.retain(|s|bundle.workflow_status(s.id.as_str())!=Some("Retired"));
    let blocked=|s:&Story|bundle.workflow_status(s.id.as_str()).map_or(s.blocked_reason.is_some(),|v|v=="Blocked");
    let partition=|items:Vec<Story>, all:&[Story],graph:&crate::graph::StoryGraph|{
        if !bundle.clarity(){return partition_column_stories(items,all,graph)}
        let (yes,no)=items.into_iter().partition(|x|!blocked(x));
        (crate::graph::sort_column_stories(yes,graph),crate::graph::sort_column_stories(no,graph))
    };
    let board_epic = state.board_epic.read().clone();
    let graph = state.graph_for_filtered();
    let current_release = state.release_id.read().clone();

    let group_by_epic = *state.group_by_epic.read();
    let blocked_only = *state.blocked_only.read();
    let critical_only = *state.critical_only.read();
    let extra_count = u8::from(group_by_epic) + u8::from(blocked_only) + u8::from(critical_only);
    let tray = *state.your_turn_tray.read();
    let collapsed = state.collapsed_epics.read().clone();

    let done_count = all_release_stories
        .iter()
        .filter(|s| s.stage == StoryStage::Done)
        .count();

    let visible: Vec<Story> = all_release_stories
        .iter()
        .filter(|s| s.stage != StoryStage::Done)
        .filter(|s| !blocked_only || blocked(s))
        .filter(|s| !critical_only || graph.is_critical(s.id.as_str()))
        .cloned()
        .collect();

    // Only show a lower-priority card after an explicit search Reveal.
    let pinned = revealed.read().clone();
    let is_revealed = |s: &Story| !pinned.is_empty() && pinned == format!("{}/{}",s.project_id,s.id);
    let card_stories: Vec<Story> = visible
        .iter()
        .filter(|s| is_revealed(s) || matches!(s.rank, Rank::Must | Rank::Should))
        .cloned()
        .collect();
    let quiet_stories: Vec<Story> = visible
        .iter()
        .filter(|s| !is_revealed(s) && matches!(s.rank, Rank::Could | Rank::Wont))
        .cloned()
        .collect();

    let focused_story_title = state.selected_story_id.read().as_ref().and_then(|sid| {
        bundle
            .stories
            .iter()
            .find(|s| s.id.as_str() == sid)
            .map(|s| truncate_chars(&s.title, 34))
    });

    // Your Turn strip counts
    let decisions: Vec<_> = crate::attention::decisions(
        &bundle, &all_release_stories, &current_release, &board_epic,
    );
    let open_decs_total = decisions.iter().filter(|d| d.is_open()).count();
    let decide_list: Vec<_> = decisions.iter().copied()
        .filter(|d| decision_turn_kind(d, &bundle) == TurnKind::Decide)
        .cloned()
        .collect();
    let go_list: Vec<_> = decisions.iter().copied()
        .filter(|d| decision_turn_kind(d, &bundle) == TurnKind::Go)
        .cloned()
        .collect();
    let open_decide_count = decide_list.iter().filter(|d| d.is_open()).count();
    let open_go_count = go_list.iter().filter(|d| d.is_open()).count();
    let on_test_stories: Vec<Story> = all_release_stories
        .iter()
        .filter(|s| s.stage == StoryStage::OnTest)
        .cloned()
        .collect();

    let story_id_set: HashSet<&str> = all_release_stories.iter().map(|s| s.id.as_str()).collect();
    let total_tasks_in_release = bundle
        .tasks
        .iter()
        .filter(|t| story_id_set.contains(t.story_id.as_str()))
        .count();

    let mut epics: Vec<_> = bundle.epics.iter().map(|ev| ev.epic.clone()).collect();
    epics.sort_by_key(|e| (e.sort_order, e.id.clone()));

    let on_test_for_click = on_test_stories.clone();
    let dec_plural = if open_decs_total == 1 { "" } else { "s" };

    rsx! {
        {
         #[cfg(feature="hub_workflow_clarity")]
         let lane=rsx!{if bundle.clarity(){crate::clarity::Workflow{state,id:String::new()}}};
         #[cfg(not(feature="hub_workflow_clarity"))]
         let lane=rsx!{};
         lane
        }
        // Slim collapsible Your Turn strip
        div { class: "your-turn-bar",
            span { class: "yt-label",
                span { class: "yt-pulse" }
                "Your Turn"
            }
            button {
                r#type: "button",
                class: if tray == Some(YourTurnTray::Decide) { "yt-chip active" } else { "yt-chip" },
                onclick: move |_| {
                    let cur = *state.your_turn_tray.read();
                    state.your_turn_tray.set(if cur == Some(YourTurnTray::Decide) { None } else { Some(YourTurnTray::Decide) });
                },
                "Decide "
                span { class: "chip-badge", "{open_decide_count}" }
            }
            span { class: "yt-sep", "·" }
            button {
                r#type: "button",
                class: if tray == Some(YourTurnTray::Go) { "yt-chip active" } else { "yt-chip" },
                onclick: move |_| {
                    let cur = *state.your_turn_tray.read();
                    state.your_turn_tray.set(if cur == Some(YourTurnTray::Go) { None } else { Some(YourTurnTray::Go) });
                },
                "Go "
                span { class: "chip-badge", "{open_go_count}" }
            }
            span { class: "yt-sep", "·" }
            button {
                r#type: "button",
                class: if tray == Some(YourTurnTray::Try) { "yt-chip try-chip active" } else { "yt-chip try-chip" },
                onclick: move |_| {
                    if on_test_for_click.len() == 1 {
                        state.your_turn_tray.set(None);
                        state.open_story(on_test_for_click[0].id.as_str().to_owned(), DrawerTab::Overview, None);
                    } else {
                        let cur = *state.your_turn_tray.read();
                        state.your_turn_tray.set(if cur == Some(YourTurnTray::Try) { None } else { Some(YourTurnTray::Try) });
                    }
                },
                "Try on Test "
                span { class: "chip-badge", "{on_test_stories.len()}" }
            }
            if cfg!(feature="readability") {
                crate::attention::Blocked { state, release: current_release.clone() }
            }
            div { class: "yt-right",
                span { "{open_decs_total} open decision{dec_plural} · {on_test_stories.len()} on Test" }
            }
        }

        // Inline collapsible Your Turn tray
        if let Some(active_tray) = tray {
            match active_tray {
                YourTurnTray::Decide | YourTurnTray::Go => {
                    let (title_text, items) = if active_tray == YourTurnTray::Decide {
                        (
                            format!("Decisions Waiting on Owner ({open_decide_count} open of {})", decide_list.len()),
                            decide_list.clone(),
                        )
                    } else {
                        (
                            format!("Owner Go Approvals ({open_go_count} open of {})", go_list.len()),
                            go_list.clone(),
                        )
                    };
                    rsx! {
                        div { class: "yt-tray",
                            div { class: "yt-tray-head",
                                span { class: "yt-tray-title", "{title_text}" }
                                button {
                                    r#type: "button",
                                    class: "link-inline",
                                    onclick: move |_| state.your_turn_tray.set(None),
                                    "Collapse ▴"
                                }
                            }
                            div { class: "brief-grid",
                                if items.is_empty() {
                                    div { style: "color:var(--text-muted);font-size:12px;", "No items in this bucket." }
                                } else {
                                    for d in items {
                                        DecisionBriefCard { key: "{d.id}", state, decision: d }
                                    }
                                }
                            }
                        }
                    }
                }
                YourTurnTray::Try => rsx! {
                    div { class: "yt-tray",
                        div { class: "yt-tray-head",
                            span { class: "yt-tray-title", style: "color:var(--cyan);", "Ready to Try on Test ({on_test_stories.len()})" }
                            button {
                                r#type: "button",
                                class: "link-inline",
                                onclick: move |_| state.your_turn_tray.set(None),
                                "Collapse ▴"
                            }
                        }
                        div { class: "brief-grid",
                            if on_test_stories.is_empty() {
                                div { style: "color:var(--text-muted);font-size:12px;", "No stories currently on Test." }
                            } else {
                                for s in on_test_stories.iter() {
                                    {
                                        let sid = s.id.as_str().to_owned();
                                        let note = story_try_note(s).unwrap_or_else(|| s.done_when.clone());
                                        rsx! {
                                            div { key: "{sid}", class: "brief-card", style: "border-color:rgba(125,207,255,0.4);",
                                                div { class: "brief-meta",
                                                    span { class: "pill cyan", "On Test" }
                                                    button {
                                                        r#type: "button",
                                                        class: "link-inline",
                                                        "data-open-story": "{sid}",
                                                        onclick: move |ev| {
                                                            ev.stop_propagation();
                                                            state.open_story(sid.clone(), DrawerTab::Overview, None);
                                                        },
                                                        "Open Story Drawer →"
                                                    }
                                                }
                                                div { class: "brief-q",
                                                    RefText { state, text: s.title.clone() }
                                                }
                                                if !note.is_empty() {
                                                    div { class: "brief-lean",
                                                        RefText { state, text: note }
                                                    }
                                                }
                                                if let Some(ref br) = s.blocked_reason {
                                                    div { class: "card-blocked",
                                                        "Blocked by: "
                                                        span { RefText { state, text: br.clone() } }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
            }
        }

        // Thin board toolbar — kept minimal without a hover legend.
        div { class: if compact {"board-toolbar hub-tools"} else {"board-toolbar"},
            if cfg!(feature="release_filter") {
                crate::find::ReleasePicker {state}
            }
            if cfg!(feature = "epic-filter") {
                select {
                    id: "epicSelect",
                    class: "select-pill compact",
                    style: "max-width: 220px; flex-shrink: 0;",
                    "aria-label": "Filter by Epic",
                    value: "{board_epic}",
                    onchange: move |ev| {
                        state.set_board_epic(ev.value());
                    },
                    option { value: "", selected: board_epic.is_empty(), "All Epics" }
                    for entry in epics.iter() {
                        option {
                            key: "{entry.id}",
                            value: "{entry.id}",
                            selected: entry.id.as_str() == board_epic,
                            "Epic: {entry.title}"
                        }
                    }
                }
            }
            if cfg!(feature="release_filter") {
                button {class:"toggle-btn",id:"resetFilters",onclick:move |_|{
                    crate::find::choose_release(state,"all".to_owned());
                    state.set_board_epic(String::new());
                },"Reset filters"}
            }
            if cfg!(feature="cockpit_search") {
                if visible.iter().any(is_revealed) {
                    button {class:"toggle-btn",id:"hideRevealed",onclick:move |_|revealed.set(String::new()),"Hide revealed card ×"}
                }
                div {class:"hub-search",
                    input {id:"ticketSearch",r#type:"search","aria-label":"Search stories and tasks",placeholder:"Find a ticket by title or ID",
                        value:"{query}",oninput:move |evt|query.set(evt.value())}
                    if searching {
                        button {class:"link-inline",id:"clearSearch",onclick:move |_|query.set(String::new()), "Clear"}
                    }
                }
            }
            if cfg!(feature="readability") {
                button {
                    id:"moreFilters", class:"toggle-btn", "aria-expanded": more(),
                    "aria-controls":"btnGroupEpic btnBlockedOnly btnCriticalOnly",
                    onclick:move |_|more.toggle(),
                    "More"
                    if extra_count>0 {span {class:"chip-badge","{extra_count}"}}
                    span { "aria-hidden":"true", if more() {"▴"} else {"▾"} }
                }
            }
            if cfg!(feature="readability") && !searching && !group_by_epic && !all_release_stories.is_empty(){
                select { class:"select-pill jump-stage","aria-label":"Jump to stage",value:"",
                    onchange:move |e|{
                        if let Some(el) = web_sys::window().and_then(|w|w.document()).and_then(|d|d.get_element_by_id(&e.value())){
                            use wasm_bindgen::JsCast;
                            if let Some(target)=el.dyn_ref::<web_sys::HtmlElement>() {let _=target.focus();}
                        }
                    },
                    option {value:"","Jump to stage"}
                    for (idx,(stage,_)) in BOARD_STAGES.into_iter().enumerate() {option {value:"lane-{idx}","{stage.label()}"}}
                }
            }
            button {
                r#type: "button",
                class: if group_by_epic { "toggle-btn active" } else { "toggle-btn" },
                id: "btnGroupEpic",
                "aria-pressed": group_by_epic,
                onclick: move |_| {
                    let cur = *state.group_by_epic.read();
                    state.group_by_epic.set(!cur);
                },
                span { "▤" }
                " Group by Epic"
            }
            button {
                r#type: "button",
                class: if blocked_only { "toggle-btn active-warn" } else { "toggle-btn" },
                id: "btnBlockedOnly",
                "aria-pressed": blocked_only,
                onclick: move |_| {
                    let cur = *state.blocked_only.read();
                    state.blocked_only.set(!cur);
                },
                span { "⚠" }
                " Blocked only"
            }
            button {
                r#type: "button",
                class: if critical_only { "toggle-btn active-red" } else { "toggle-btn" },
                id: "btnCriticalOnly",
                "aria-pressed": critical_only,
                onclick: move |_| {
                    let cur = *state.critical_only.read();
                    state.critical_only.set(!cur);
                },
                span { "⚡" }
                " Critical path only"
            }
            if let Some(title) = focused_story_title {
                span { class: "pill blue", style: "margin-left:4px;",
                    "Tracing: {title}"
                    button {
                        r#type: "button",
                        class: "link-inline",
                        id: "btnClearTrace",
                        style: "color:var(--text);margin-left:4px;",
                        onclick: move |_| state.close_drawer(),
                        "✕"
                    }
                }
            }
        }

        // Board area (7-column Kanban or Epic Swimlanes)
        div {
            class: if group_by_epic { "board-wrap swimlane-mode" } else { "board-wrap" },
            id: "boardWrap",
            if searching {
                crate::find::Results {state,query,revealed}
            } else if all_release_stories.is_empty() {
                div { style: "padding:28px;color:var(--text-dim);text-align:center;",
                    div { style: "font-weight:600;color:var(--text);margin-bottom:6px;",
                        if board_epic.is_empty() {
                            "No Stories scheduled in Release {current_release} yet"
                        } else {
                            "No stories in this Epic for {current_release}"
                        }
                    }
                    div { style: "font-size:12px;",
                        if board_epic.is_empty() {
                            if cfg!(feature="release_filter") {"Choose another release or reset filters."}
                            else {"Select another release or All in the top bar."}
                        } else {
                            button { class: "link-inline", onclick: move |_| state.set_board_epic(String::new()), "Show all Epics" }
                        }
                    }
                }
            } else if !group_by_epic {
                div { class: if cfg!(feature="readability") {"kanban-grid hub-lanes"}else{"kanban-grid"},
                    for (index, (stage, color)) in BOARD_STAGES.into_iter().enumerate() {
                        {
                            let (unblocked, waiting) = partition(
                                card_stories.iter().filter(|s| s.stage == stage).cloned().collect(),
                                &bundle.stories,
                                &graph,
                            );
                            let unblocked_len = unblocked.len();
                            let waiting_len = waiting.len();
                            let total_col = unblocked_len + waiting_len;
                            let col_quiet = quiet_stories.iter().filter(|s| s.stage == stage).count();
                            rsx! {
                                section { key: "{stage.label()}", class: "kanban-col",
                                    id:"lane-{index}",tabindex: cfg!(feature="readability").then_some("0"),
                                    "aria-label":"{stage.label()}",
                                    "data-empty": (total_col == 0 && col_quiet == 0).then_some("yes"),
                                    div { class: "kanban-col-head",
                                        div { class: "col-title",
                                            span { class: "col-dot", style: "background:{color};" }
                                            span { "{stage.label()}" }
                                        }
                                        div { style: "display:flex;align-items:center;gap:5px;",
                                            if col_quiet > 0 {
                                                span { class: "col-quiet-badge", "+{col_quiet} Could/Won't" }
                                            }
                                            span { class: "col-count", "{total_col}" }
                                        }
                                    }
                                    div { class: "kanban-col-body",
                                        if total_col == 0 {
                                            div { class: "col-empty", "No cards" }
                                        } else {
                                            for (idx, s) in unblocked.into_iter().enumerate() {
                                                StoryCard {
                                                    key: "{s.id}",
                                                    state,
                                                    story: s,
                                                    graph: graph.clone(),
                                                    col_rank: Some(idx + 1),
                                                    is_top_pick: idx == 0,
                                                    muted_blocked: false,
                                                }
                                            }
                                            if waiting_len > 0 {
                                                div { class: "col-blocked-divider",
                                                    span { class: "col-blocked-divider-line" }
                                                    span { class: "col-blocked-divider-label", "Waiting / Blocked ({waiting_len})" }
                                                    span { class: "col-blocked-divider-line" }
                                                }
                                                for (idx, s) in waiting.into_iter().enumerate() {
                                                    StoryCard {
                                                        key: "{s.id}",
                                                        state,
                                                        story: s,
                                                        graph: graph.clone(),
                                                        col_rank: Some(unblocked_len + idx + 1),
                                                        is_top_pick: false,
                                                        muted_blocked: true,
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
                div { class: "swim-container",
                    div { class: "swim-sticky-head",
                        for (stage, color) in BOARD_STAGES {
                            {
                                let cnt = card_stories.iter().filter(|s| s.stage == stage).count();
                                let quiet = quiet_stories.iter().filter(|s| s.stage == stage).count();
                                rsx! {
                                    div { key: "head-{stage.label()}", class: "swim-col-label",
                                        span { style: "display:flex;align-items:center;gap:6px;",
                                            span { class: "col-dot", style: "background:{color};" }
                                            "{stage.label()}"
                                        }
                                        span { style: "display:flex;gap:5px;align-items:center;",
                                            if quiet > 0 {
                                                span { class: "col-quiet-badge", "+{quiet} Could" }
                                            }
                                            span { class: "col-count", "{cnt}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    for ep in epics {
                        {
                            let ep_all_stories: Vec<_> = all_release_stories
                                .iter()
                                .filter(|s| s.epic_id == ep.id)
                                .collect();
                            let ep_visible_cards: Vec<_> = card_stories
                                .iter()
                                .filter(|s| s.epic_id == ep.id)
                                .cloned()
                                .collect();
                            if (blocked_only || critical_only) && ep_visible_cards.is_empty() {
                                rsx! {}
                            } else if ep_all_stories.is_empty() {
                                rsx! {}
                            } else {
                                let ep_sids: HashSet<&str> = ep_all_stories.iter().map(|s| s.id.as_str()).collect();
                                let ep_tasks: Vec<_> = bundle
                                    .tasks
                                    .iter()
                                    .filter(|t| ep_sids.contains(t.story_id.as_str()))
                                    .collect();
                                let ep_tasks_done = ep_tasks.iter().filter(|t| t.stage.is_done()).count();
                                let pct = if ep_tasks.is_empty() {
                                    0
                                } else {
                                    (ep_tasks_done * 100) / ep_tasks.len()
                                };
                                let ep_open_decs = bundle
                                    .decisions
                                    .iter()
                                    .filter(|d| {
                                        d.is_open()
                                            && decision_story_id(d).is_some_and(|sid| ep_sids.contains(sid))
                                    })
                                    .count();
                                let eid = ep.id.as_str().to_owned();
                                let is_folded = collapsed.contains(&eid);
                                let ep_col = epic_color(&ep);
                                let dec_s = if ep_open_decs == 1 { "" } else { "s" };
                                let toggle_eid = eid.clone();

                                rsx! {
                                    div { key: "swim-{eid}", class: "swim-row",
                                        div {
                                            class: "swim-epic-head",
                                            onclick: move |_| {
                                                let mut set = state.collapsed_epics.write();
                                                if !set.remove(&toggle_eid) {
                                                    set.insert(toggle_eid.clone());
                                                }
                                            },
                                            div { class: "swim-epic-left",
                                                span { style: "color:var(--text-muted);font-size:11px;",
                                                    if is_folded { "▸" } else { "▾" }
                                                }
                                                span { class: "col-dot", style: "background:{ep_col};width:9px;height:9px;" }
                                                span { class: "swim-epic-title", "{ep.title}" }
                                                span { class: "swim-epic-goal", "— {ep.summary}" }
                                            }
                                            div { class: "swim-epic-right",
                                                if ep_open_decs > 0 {
                                                    span { class: "pill amber", "{ep_open_decs} decision{dec_s}" }
                                                }
                                                span { class: "pill mono", "{ep_all_stories.len()} stories · {ep_tasks_done}/{ep_tasks.len()} tasks" }
                                                div { class: "progress-wrap",
                                                    div { class: "progress-fill", style: "width:{pct}%" }
                                                }
                                            }
                                        }
                                        if !is_folded {
                                            div { class: "swim-cells",
                                                for (stage, _) in BOARD_STAGES {
                                                    {
                                                        let (unblocked, waiting) = partition(
                                                            ep_visible_cards.iter().filter(|s| s.stage == stage).cloned().collect(),
                                                            &bundle.stories,
                                                            &graph,
                                                        );
                                                        let unblocked_len = unblocked.len();
                                                        let waiting_len = waiting.len();
                                                        rsx! {
                                                            div { key: "cell-{eid}-{stage.label()}", class: "swim-cell",
                                                                for (idx, s) in unblocked.into_iter().enumerate() {
                                                                    StoryCard {
                                                                        key: "{s.id}",
                                                                        state,
                                                                        story: s,
                                                                        graph: graph.clone(),
                                                                        col_rank: Some(idx + 1),
                                                                        is_top_pick: idx == 0,
                                                                        muted_blocked: false,
                                                                    }
                                                                }
                                                                if waiting_len > 0 {
                                                                    div { class: "col-blocked-divider",
                                                                        span { class: "col-blocked-divider-line" }
                                                                        span { class: "col-blocked-divider-label", "Waiting / Blocked ({waiting_len})" }
                                                                        span { class: "col-blocked-divider-line" }
                                                                    }
                                                                    for (idx, s) in waiting.into_iter().enumerate() {
                                                                        StoryCard {
                                                                            key: "{s.id}",
                                                                            state,
                                                                            story: s,
                                                                            graph: graph.clone(),
                                                                            col_rank: Some(unblocked_len + idx + 1),
                                                                            is_top_pick: false,
                                                                            muted_blocked: true,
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

        // Done footer strip (replaces Done column)
        footer { class: "board-footer",
            div { style: "display:flex;align-items:center;gap:10px;",
                button {
                    r#type: "button",
                    class: "done-link",
                    id: "btnOpenDone",
                    onclick: move |_| state.modal.set(Some(ActiveModal::Done)),
                    "✓ Done ({done_count})"
                }
                span { "Red border = critical path to publish ({graph.critical_chain.len()} stories)" }
            }
            div { "{all_release_stories.len()} Stories · {total_tasks_in_release} Tasks in {current_release}" }
        }
    }
}
