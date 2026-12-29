//! Docked right-hand Story Detail Drawer:
//! - Interactive 8-stage release-safety progress strip (`PATCH /api/stories/{id}`)
//! - Compact inline Release, Rank, and Set/Clear Blocked controls (`PATCH /api/stories/{id}`)
//! - Interactive Task stage pills cycling Todo -> Doing -> Review -> Done (`PATCH /api/tasks/{id}`)
//! - Collapsible `+ Add Task / Bug` form (`POST /api/tasks`)
//! - 3 tabs (Overview & Tasks, Sequence, Decisions & Grounds)
//! - Live Story Feature Flag joined from `/api/stories/{id}` & `/api/live`
//! - `← Back` history navigation
//! - Clickable `R#` cross-refs + task-row pulse highlight

use dioxus::prelude::*;
use super::ticket::TicketId;
use pioneer_hub_contract::{
    CreateTaskRequest, Doc, FlagState, Rank, ReleaseId, StoryId, StoryStage, TaskKind,
    UpdateStoryRequest,
};

use crate::api;
use crate::components::common::{DecisionBriefCard, RefText, StoryStagePill, TaskStagePill};
use crate::graph::{
    decision_story_id, doc_external_href, doc_location_text, epic_color, story_rank_word,
    story_try_note,
};
use crate::state::{DrawerTab, HubState};

fn rank_to_value(rank: Rank) -> &'static str {
    match rank {
        Rank::Must => "must",
        Rank::Should => "should",
        Rank::Could => "could",
        Rank::Wont => "wont",
    }
}

fn rank_from_value(val: &str) -> Option<Rank> {
    match val {
        "must" => Some(Rank::Must),
        "should" => Some(Rank::Should),
        "could" => Some(Rank::Could),
        "wont" => Some(Rank::Wont),
        _ => None,
    }
}

fn task_kind_to_value(kind: TaskKind) -> &'static str {
    match kind {
        TaskKind::Work => "work",
        TaskKind::Bug => "bug",
        TaskKind::Chore => "chore",
    }
}

fn task_kind_from_value(val: &str) -> TaskKind {
    match val {
        "bug" => TaskKind::Bug,
        "chore" => TaskKind::Chore,
        _ => TaskKind::Work,
    }
}

#[component]
pub fn StoryDrawer(mut state: HubState) -> Element {
    let mut blocked_draft = use_signal(String::new);
    let mut show_add_task = use_signal(|| false);
    let mut new_task_kind = use_signal(|| TaskKind::Work);
    let mut new_task_title = use_signal(String::new);
    let mut new_task_owner = use_signal(String::new);
    let mut new_task_done_when = use_signal(String::new);
    let mut new_task_ref = use_signal(String::new);
    let mut adding_task = use_signal(|| false);
    let mut last_story_id = use_signal(String::new);

    // Keep blocked reason draft synchronized with the active Story and collapse
    // the add-task form when navigating to a different Story.
    use_effect(move || {
        let cur_sid = state.selected_story_id.read().clone().unwrap_or_default();
        let detail_story = state
            .selected_story_detail
            .read()
            .as_ref()
            .map(|d| d.story.clone());
        let bundle_story = state
            .bundle
            .read()
            .stories
            .iter()
            .find(|s| s.id.as_str() == cur_sid)
            .cloned();
        let blocked_val = detail_story
            .or(bundle_story)
            .and_then(|s| s.blocked_reason)
            .unwrap_or_default();
        blocked_draft.set(blocked_val);
        if *last_story_id.peek() != cur_sid {
            last_story_id.set(cur_sid);
            show_add_task.set(false);
        }
    });

    let selected_id = state.selected_story_id.read().clone();
    let Some(sid) = selected_id else {
        return rsx! {
            div { class: "drawer-layer", id: "drawerLayer", "aria-hidden": "true",
                aside { class: "drawer", id: "drawer" }
            }
        };
    };

    let bundle = state.bundle.read();
    let detail = state.selected_story_detail.read().clone();
    let saving = *state.saving.read();

    let story = detail
        .as_ref()
        .map(|d| d.story.clone())
        .or_else(|| bundle.stories.iter().find(|s| s.id.as_str() == sid).cloned());

    let Some(s) = story else {
        return rsx! {
            div { class: "drawer-layer", id: "drawerLayer", "aria-hidden": "true",
                aside { class: "drawer", id: "drawer" }
            }
        };
    };

    let graph = state.graph_for_filtered();
    let tab = *state.drawer_tab.read();
    let highlight_tid = state.highlight_task_id.read().clone();
    let history = state.drawer_history.read().clone();
    let prev_tip = history.last().map(|entry| {
        bundle
            .stories
            .iter()
            .find(|x| x.id.as_str() == entry.story_id)
            .map(|x| format!("Back to: {}", x.title))
            .unwrap_or_else(|| "Back to previous Story".to_owned())
    });

    #[cfg(feature="deep_links")]
    let prev_tip = (state.nav.back)().then(||"Back".to_string()).or(prev_tip);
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

    let mut tasks = detail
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
    tasks.sort_by_key(|t| (t.sort_order, t.id.clone()));

    let decs = detail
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

    let stage_idx = StoryStage::ALL
        .iter()
        .position(|st| *st == s.stage)
        .unwrap_or(0);
    let is_crit = graph.is_critical(&sid);
    let pred_ids = graph.preds_of(&sid).to_vec();
    let dep_ids = graph.deps_of(&sid).to_vec();

    // Available releases from live bundle (always valid ReleaseIds)
    let mut release_options: Vec<(String, String)> = bundle
        .releases
        .iter()
        .map(|rv| (rv.release.id.as_str().to_owned(), rv.release.name.clone()))
        .collect();
    if !release_options
        .iter()
        .any(|(id, _)| id == s.release_id.as_str())
    {
        release_options.push((
            s.release_id.as_str().to_owned(),
            s.release_id.as_str().to_owned(),
        ));
    }

    // Story's single live Feature Flag (strictly ONLY in drawer, never on board cards)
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

    let comp_docs: Vec<Doc> = s
        .component_ids
        .iter()
        .filter_map(|cid| bundle.components.iter().find(|cv| &cv.component.id == cid))
        .filter_map(|cv| {
            cv.arch_doc.clone().or_else(|| {
                cv.component
                    .arch_doc_id
                    .as_ref()
                    .and_then(|did| bundle.docs.iter().find(|d| &d.id == did).cloned())
            })
        })
        .collect();

    let story_docs: Vec<Doc> = detail
        .as_ref()
        .map(|d| d.docs.clone())
        .unwrap_or_default();

    let clarity=bundle.clarity();
    let (old_docs,story_docs):(Vec<_>,Vec<_>)=story_docs.into_iter().partition(|d|clarity&&matches!(d.version.status,pioneer_hub_contract::VersionStatus::Archived|pioneer_hub_contract::VersionStatus::Superseded));
    let try_note = story_try_note(&s);
    let rank_word = story_rank_word(&s);
    let source_refs_str = tasks
        .iter()
        .filter_map(|t| t.source_ref.as_deref())
        .collect::<Vec<_>>()
        .join(", ");

    let cur_rel_val = s.release_id.as_str().to_owned();
    let cur_rank_val = rank_to_value(s.rank);
    let cur_stage = s.stage;
    let is_blocked = s.blocked_reason.is_some();

    let sid_rel = sid.clone();
    let cur_rel_cmp = cur_rel_val.clone();
    let sid_rank = sid.clone();
    let cur_rank = s.rank;
    let sid_block_save = sid.clone();
    let sid_block_clear = sid.clone();
    let sid_add_task = sid.clone();

    let add_form_open = *show_add_task.read();
    let is_adding = *adding_task.read();
    let kind_val = task_kind_to_value(*new_task_kind.read());
    let add_btn_label = match *new_task_kind.read() {
        TaskKind::Bug => "Add Bug",
        TaskKind::Chore => "Add Chore",
        TaskKind::Work => "Add Task",
    };

    let controls = rsx! {
        // Compact inline Story Controls: Release, Rank, Blocked reason
        div { class: "kv-box",
            div { class: "kv-label", "Story Controls" }
            div { class: "controls-row",
                label { class: "ctrl-field",
                    span { class: "ctrl-lbl", "Release" }
                    select {
                        class: "select-pill compact",
                        value: "{cur_rel_val}",
                        disabled: saving,
                        onchange: move |ev| {
                            let val = ev.value();
                            if !val.is_empty() && val != cur_rel_cmp {
                                state.update_story(
                                    sid_rel.clone(),
                                    UpdateStoryRequest {
                                        epic_id:None, delivery_notes:None, test_steps:None,
                                        project_id: state.active_project_id(),
                                        stage: None,
                                        title: None,
                                        summary: None,
                                        done_when: None,
                                        release_id: Some(ReleaseId::new(val)),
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
                        for (rid, rname) in release_options.iter() {
                            option { key: "rel-{rid}", value: "{rid}", "{rname}" }
                        }
                    }
                }
                label { class: "ctrl-field",
                    span { class: "ctrl-lbl", "Rank" }
                    select {
                        class: "select-pill compact",
                        value: "{cur_rank_val}",
                        disabled: saving,
                        onchange: move |ev| {
                            if let Some(new_rank) = rank_from_value(&ev.value())
                                && new_rank != cur_rank
                            {
                                state.update_story(
                                    sid_rank.clone(),
                                    UpdateStoryRequest {
                                        epic_id:None, delivery_notes:None, test_steps:None,
                                        project_id: state.active_project_id(),
                                        stage: None,
                                        title: None,
                                        summary: None,
                                        done_when: None,
                                        release_id: None,
                                        rank: Some(new_rank),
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
                        option { value: "must", "Must" }
                        option { value: "should", "Should" }
                        option { value: "could", "Could" }
                        option { value: "wont", "Won't" }
                    }
                }
            }
            form {
                class: "controls-row",
                onsubmit: move |ev| {
                    ev.prevent_default();
                    let trimmed = blocked_draft.read().trim().to_owned();
                    let next_blocked = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed)
                    };
                    state.update_story(
                        sid_block_save.clone(),
                        UpdateStoryRequest {
                            epic_id:None, delivery_notes:None, test_steps:None,
                            project_id: state.active_project_id(),
                            stage: None,
                            title: None,
                            summary: None,
                            done_when: None,
                            release_id: None,
                            rank: None,
                            depends_on: None,
                            sort_order: None,
                            blocked_reason: Some(next_blocked),
                            try_note: None,
                            flag_name: None,
                            by: "owner".to_owned(),
                        },
                    );
                },
                input {
                    r#type: "text",
                    class: "input-compact",
                    placeholder: "Set blocked reason…",
                    value: "{blocked_draft}",
                    disabled: saving,
                    oninput: move |ev| blocked_draft.set(ev.value()),
                }
                button {
                    r#type: "submit",
                    class: "btn-compact",
                    disabled: saving,
                    if is_blocked { "Save" } else { "Block" }
                }
                if is_blocked {
                    button {
                        r#type: "button",
                        class: "btn-compact danger",
                        disabled: saving,
                        onclick: move |_| {
                            state.update_story(
                                sid_block_clear.clone(),
                                UpdateStoryRequest {
                                    epic_id:None, delivery_notes:None, test_steps:None,
                                    project_id: state.active_project_id(),
                                    stage: None,
                                    title: None,
                                    summary: None,
                                    done_when: None,
                                    release_id: None,
                                    rank: None,
                                    depends_on: None,
                                    sort_order: None,
                                    blocked_reason: Some(None),
                                    try_note: None,
                                    flag_name: None,
                                    by: "owner".to_owned(),
                                },
                            );
                        },
                        "Clear"
                    }
                }
            }
        }
    };
    let flags = rsx! {
        div { class: "kv-box",
            div { class: "kv-label", "Story Feature Flag (Rule 8 · Live from settings)" }
            if let Some(ref fl) = live_flag {
                {
                    let test_cls = if fl.on_test == Some(true) { "pill green" } else { "pill" };
                    let prod_cls = if fl.on_prod == Some(true) { "pill green" } else { "pill" };
                    let test_lbl = match fl.on_test {
                        Some(true) => "Test: ON",
                        Some(false) => "Test: OFF",
                        None => "Test: OFF",
                    };
                    let prod_lbl = match fl.on_prod {
                        Some(true) => "Prod: ON",
                        Some(false) => "Prod: OFF",
                        None => "Prod: OFF",
                    };
                    let src_lbl = fl.source.as_deref().unwrap_or("no live override detected (default OFF)");
                    rsx! {
                        div { style: "display:flex;gap:6px;flex-wrap:wrap;align-items:center;",
                            span { class: "pill mono purple", "⚑ {fl.name}" }
                            span { class: "{test_cls}", "{test_lbl}" }
                            span { class: "{prod_cls}", "{prod_lbl}" }
                        }
                        div { style: "font-size:11px;font-family:var(--mono);color:var(--text-muted);",
                            "Live source: {src_lbl}"
                        }
                    }
                }
            } else {
                span { class: "pill", "No feature flag required for this Story" }
            }
        }
    };
    let references = rsx! {
        div { class: "kv-box",
            div { class: "kv-label", "Components & Linked Architecture Docs" }
            div { style: "display:flex;gap:6px;flex-wrap:wrap;",
                for cid in s.component_ids.iter() {
                    {
                        let cname = bundle
                            .components
                            .iter()
                            .find(|cv| &cv.component.id == cid)
                            .map(|cv| cv.component.name.clone())
                            .unwrap_or_else(|| cid.as_str().to_owned());
                        rsx! {
                            span { key: "dc-{cid}", class: "pill blue", "{cname}" }
                        }
                    }
                }
            }
            if !comp_docs.is_empty() || !story_docs.is_empty() {
                div { style: "display:flex;flex-direction:column;gap:4px;margin-top:3px;",
                    for doc in comp_docs.iter().chain(story_docs.iter()) {
                        {
                            let loc = doc_location_text(doc);
                            let ext = doc_external_href(doc)
                                .filter(|href| crate::markdown::is_safe_http_href(href));
                            let did = doc.id.as_str().to_owned();
                            rsx! {
                                if let Some(href) = ext {
                                    a {
                                        key: "dl-{doc.id}",
                                        class: "doc-link",
                                        style: "font-size:11.5px;font-family:var(--mono);text-align:left;",
                                        href: "{href}",
                                        target: "_blank",
                                        rel: "noopener noreferrer",
                                        "↗ {loc} ({doc.title})"
                                    }
                                } else {
                                    button {
                                        key: "dl-{doc.id}",
                                        r#type: "button",
                                        class: "doc-link",
                                        style: "font-size:11.5px;font-family:var(--mono);text-align:left;",
                                        onclick: move |_| state.open_doc_modal(did.clone()),
                                        "↗ {loc} ({doc.title})"
                                    }
                                }
                                if cfg!(feature = "hub_copyable_ids") { TicketId { project: doc.project_id.to_string(), kind: "doc", id: doc.id.to_string() } }
                            }
                        }
                    }
                }
            }
        }
    };

    rsx! {
        div { class: "drawer-layer open", id: "drawerLayer", "aria-hidden": "false",
            aside { class: "drawer", id: "drawer",
                div { class: "drawer-header",
                    div { class: "drawer-top",
                        div { style: "min-width:0;",
                            div { style: "display:flex;gap:5px;flex-wrap:wrap;margin-bottom:6px;",
                                span {
                                    class: "epic-pill",
                                    style: "color:{epic_col};background:{epic_col}18;border-color:{epic_col}44;",
                                    "{epic_title}"
                                }
                                span { class: "pill mono", "{s.release_id}" }
                                span { class: "pill amber", "{rank_word}" }
                                if is_crit {
                                    span { class: "pill crit", "⚡ Critical Path" }
                                }
                            }
                            if cfg!(feature = "hub_copyable_ids") { TicketId { key: "ref-{s.project_id}-{s.id}", project: s.project_id.to_string(), kind: "story", id: s.id.to_string() } }
                            {
                                #[cfg(feature="deep_links")]
                                let links = rsx! { crate::links::CopyLink {state} };
                                #[cfg(not(feature="deep_links"))]
                                let links = rsx! {};
                                links
                            }
                            h2 { style: "font-size:15.5px;line-height:1.3;font-weight:700;", "{s.title}" }
                        }
                        div { style: "display:flex;align-items:center;gap:6px;flex-shrink:0;",
                            if let Some(tip) = prev_tip {
                                button {
                                    r#type: "button",
                                    class: "back-btn",
                                    id: "btnDrawerBack",
                                    title: "{tip}",
                                    onclick: move |_| {
                                        #[cfg(feature="deep_links")]
                                        crate::links::back(state);
                                        #[cfg(not(feature="deep_links"))]
                                        state.navigate_back();
                                    },
                                    "← Back"
                                }
                            }
                            button {
                                r#type: "button",
                                class: "close-btn",
                                id: "btnCloseDrawer",
                                title: "Close (Esc)",
                                onclick: move |_| state.close_drawer(),
                                "✕"
                            }
                        }
                    }

                    {
                        #[cfg(feature="deep_links")]
                        let links = rsx! { crate::links::Conflict {state,story:s.clone()} };
                        #[cfg(not(feature="deep_links"))]
                        let links = rsx! {};
                        links
                    }
                    if clarity {div {class:"wf-stages","Build → Test → Prod → Package & Verify → Publish"}}
                    div { class: "stage-strip", title: if clarity {"Recorded board stage"} else {"Click any stage to move this Story immediately"},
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
                                let click_sid = sid.clone();
                                rsx! {
                                    button {
                                        key: "st-{idx}",
                                        r#type: "button",
                                        class: "{step_cls}",
                                        disabled: saving || clarity,
                                        title: if clarity {target_stage.label().to_owned()} else {"Move to {target_stage.label()}"},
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
                }

                if !clarity && cfg!(feature="skeptic_gate") {
                    if let Some(history)=s.extra.get("review_receipts"){
                        super::workflow::History { receipts: history.clone() }
                    }
                }
                div { class: "drawer-tabs",
                    button {
                        r#type: "button",
                        class: if tab == DrawerTab::Overview { "drawer-tab active" } else { "drawer-tab" },
                        onclick: move |_| state.drawer_tab.set(DrawerTab::Overview),
                        "Overview & Tasks ({tasks.len()})"
                    }
                    button {
                        r#type: "button",
                        class: if tab == DrawerTab::Sequence { "drawer-tab active" } else { "drawer-tab" },
                        onclick: move |_| state.drawer_tab.set(DrawerTab::Sequence),
                        "Sequence ({pred_ids.len()}←·→{dep_ids.len()})"
                    }
                    button {
                        r#type: "button",
                        class: if tab == DrawerTab::Decisions { "drawer-tab active" } else { "drawer-tab" },
                        onclick: move |_| state.drawer_tab.set(DrawerTab::Decisions),
                        "Decisions & Grounds ({decs.len()})"
                    }
                }

                div { class: "drawer-body",
                    match tab {
                        DrawerTab::Overview => rsx! {
                            if clarity {
                                div {class:"wf-outcome", "{s.summary}"}
                                {
                                #[cfg(feature="hub_workflow_clarity")]
                                let panel=rsx!{crate::clarity::Workflow{key:"{sid}",state,id:sid.clone()}};
                                #[cfg(not(feature="hub_workflow_clarity"))]
                                let panel=rsx!{};
                                panel
                                }
                                if !old_docs.is_empty(){
                                details {class:"wf-history",summary{"History ({old_docs.len()} superseded/archived)"}
                                 for d in old_docs { {let id=d.id.to_string();rsx!{button{onclick:move |_|state.open_doc_modal(id.clone()),"{d.title}"}}} }
                                }}
                            }
                            if bundle.workflow_status(s.id.as_str())==Some("Retired"){
                                div {class:"wf-history","Historical tasks"}
                                for t in tasks.iter(){div {class:"wf-history","{t.title} · {t.stage.label()}"}}
                            } else {
                            if let Some(ref br) = s.blocked_reason {
                                div {
                                    class: "kv-box",
                                    style: "border-color:rgba(247,118,142,0.55);background:rgba(247,118,142,0.09);",
                                    div { class: "kv-label", style: "color:var(--red);", "Blocked" }
                                    div { style: "font-size:12.5px;color:#ffb4c2;font-weight:500;",
                                        RefText { state, text: br.clone() }
                                    }
                                }
                            }

                            if !cfg!(feature="readability") {
                                {controls.clone()}
                                {flags.clone()}
                            }
                            div { class: "kv-box",
                                div { class: "kv-label", "Done When & Try Note" }
                                if !clarity && !s.summary.is_empty() {
                                    div { style: "font-size:12.5px;color:var(--text-dim);",
                                        RefText { state, text: s.summary.clone() }
                                    }
                                }
                                div { style: "font-size:12px;color:var(--green);",
                                    strong { "Done when: " }
                                    RefText { state, text: s.done_when.clone() }
                                }
                                if let Some(tn) = try_note {
                                    div { style: "font-size:12px;color:var(--cyan);background:rgba(125,207,255,0.08);border-left:2px solid var(--cyan);padding:6px 8px;border-radius:4px;",
                                        strong { "Try note: " }
                                        RefText { state, text: tn }
                                    }
                                }
                            }

                            if !cfg!(feature="readability") { {references.clone()} }
                            div {
                                div { class: "kv-label", style: "margin-bottom:7px;", "Tasks Underneath ({tasks.len()})" }
                                for t in tasks.iter() {
                                    {
                                        let dep_refs: Vec<String> = t
                                            .depends_on
                                            .iter()
                                            .map(|tid| {
                                                bundle
                                                    .tasks
                                                    .iter()
                                                    .find(|x| &x.id == tid)
                                                    .and_then(|x| x.source_ref.clone())
                                                    .unwrap_or_else(|| tid.as_str().to_owned())
                                            })
                                            .collect();
                                        let dep_str = dep_refs.join(", ");
                                        let is_hl = highlight_tid.as_deref() == Some(t.id.as_str());
                                        let st_cls = if is_hl { "subtask ref-highlight" } else { "subtask" };
                                        let kind_lbl = match t.kind {
                                            TaskKind::Work => "Work",
                                            TaskKind::Bug => "Bug",
                                            TaskKind::Chore => "Chore",
                                        };
                                        let kind_cls = if t.kind == TaskKind::Bug { "pill red" } else { "pill" };
                                        let owner_lbl = t.owner.as_deref().unwrap_or("—");
                                        let tid_click = t.id.as_str().to_owned();
                                        let tstage = t.stage;
                                        let next_lbl = tstage.next().label();

                                        rsx! {
                                            div {
                                                key: "sub-{t.id}",
                                                class: "{st_cls}",
                                                "data-task-id": "{t.id}",
                                                id: cfg!(feature="deep_links").then(||format!("hub-task-{}",t.id)),
                                                tabindex: cfg!(feature="deep_links").then_some("-1"),
                                                {
                                                    #[cfg(feature="deep_links")]
                                                    let links = rsx! { crate::links::CopyLink { state,task:t.id.to_string() } };
                                                    #[cfg(not(feature="deep_links"))]
                                                    let links = rsx! {};
                                                    links
                                                }
                                                if cfg!(feature = "hub_copyable_ids") { TicketId { key: "ref-{t.project_id}-{t.id}", project: t.project_id.to_string(), kind: "task", id: t.id.to_string() } }
                                                div { class: "subtask-top",
                                                    div { style: "font-weight:500;font-size:12.5px;line-height:1.35;",
                                                        if let Some(sr) = t.source_ref.as_deref().filter(|v| !cfg!(all(feature="readability",feature="hub_copyable_ids")) || *v != t.id.as_str()) {
                                                            span { class: "pill mono", style: "margin-right:5px;", "{sr}" }
                                                        }
                                                        RefText { state, text: t.title.clone() }
                                                    }
                                                    div { style: "display:flex;gap:4px;align-items:center;flex-shrink:0;",
                                                        span { class: "{kind_cls}", "{kind_lbl}" }
                                                        button {
                                                            r#type: "button",
                                                            class: "pill-btn",
                                                            disabled: saving,
                                                            title: "Click to advance stage → {next_lbl}",
                                                            onclick: move |ev| {
                                                                ev.stop_propagation();
                                                                state.cycle_task_stage(tid_click.clone(), tstage);
                                                            },
                                                            TaskStagePill { stage: tstage }
                                                        }
                                                    }
                                                }
                                                div { style: "display:flex;justify-content:space-between;align-items:center;gap:8px;flex-wrap:wrap;font-size:11px;color:var(--text-muted);",
                                                    span {
                                                        "Owner: "
                                                        strong { style: "color:var(--text-dim);", "{owner_lbl}" }
                                                    }
                                                    if !dep_str.is_empty() {
                                                        span { style: "color:var(--amber);font-family:var(--mono);",
                                                            "after "
                                                            RefText { state, text: dep_str }
                                                        }
                                                    }
                                                }
                                                if !t.description.is_empty() {
                                                    div { style: "font-size:11.5px;color:var(--text-dim);",
                                                        RefText { state, text: t.description.clone() }
                                                    }
                                                }
                                                if let Some(ref br) = t.blocked_reason {
                                                    div { style: "font-size:11px;color:var(--red);",
                                                        "⚠ "
                                                        RefText { state, text: br.clone() }
                                                    }
                                                }
                                                {
                                                    #[cfg(feature="task_edit")]
                                                    let edit = rsx! { crate::edit::EditButton { state, id: t.id.to_string() } };
                                                    #[cfg(not(feature="task_edit"))]
                                                    let edit = rsx! {};
                                                    edit
                                                }
                                            }
                                        }
                                    }
                                }

                                // Collapsible `+ Add Task / Bug` form
                                if !add_form_open {
                                    button {
                                        r#type: "button",
                                        class: "add-task-toggle",
                                        onclick: move |_| show_add_task.set(true),
                                        "+ Add Task / Bug"
                                    }
                                } else {
                                    form {
                                        class: "add-task-form",
                                        onsubmit: move |ev| {
                                            ev.prevent_default();
                                            let title = new_task_title.read().trim().to_owned();
                                            if title.is_empty() || *adding_task.read() {
                                                return;
                                            }
                                            let project_id = state.active_project_id();
                                            let refresh_pid = project_id.as_str().to_owned();
                                            let owner_raw = new_task_owner.read().trim().to_owned();
                                            let ref_raw = new_task_ref.read().trim().to_owned();
                                            let req = CreateTaskRequest {
                                                project_id,
                                                story_id: StoryId::new(sid_add_task.clone()),
                                                id: None,
                                                kind: *new_task_kind.read(),
                                                title,
                                                owner: (!owner_raw.is_empty()).then_some(owner_raw),
                                                done_when: new_task_done_when.read().trim().to_owned(),
                                                source_ref: (!ref_raw.is_empty()).then_some(ref_raw),
                                                by: "owner".to_owned(),
                                            };
                                            adding_task.set(true);
                                            state.write_error.set(None);
                                            spawn(async move {
                                                match api::create_task(&req).await {
                                                    Ok(_) => {
                                                        adding_task.set(false);
                                                        new_task_title.set(String::new());
                                                        new_task_owner.set(String::new());
                                                        new_task_done_when.set(String::new());
                                                        new_task_ref.set(String::new());
                                                        new_task_kind.set(TaskKind::Work);
                                                        show_add_task.set(false);
                                                        state.refresh(Some(refresh_pid));
                                                    }
                                                    Err(e) => {
                                                        adding_task.set(false);
                                                        state.write_error.set(Some(e));
                                                    }
                                                }
                                            });
                                        },
                                        div { class: "kv-label", "New Task / Bug" }
                                        div { class: "add-task-row",
                                            select {
                                                class: "select-pill compact",
                                                value: "{kind_val}",
                                                disabled: is_adding,
                                                onchange: move |ev| {
                                                    new_task_kind.set(task_kind_from_value(&ev.value()));
                                                },
                                                option { value: "work", "Work" }
                                                option { value: "bug", "Bug" }
                                                option { value: "chore", "Chore" }
                                            }
                                            input {
                                                r#type: "text",
                                                class: "input-compact",
                                                placeholder: "Owner (e.g. core)",
                                                value: "{new_task_owner}",
                                                disabled: is_adding,
                                                oninput: move |ev| new_task_owner.set(ev.value()),
                                            }
                                            input {
                                                r#type: "text",
                                                class: "input-compact",
                                                style: "max-width:86px;",
                                                placeholder: "Ref (R#)",
                                                value: "{new_task_ref}",
                                                disabled: is_adding,
                                                oninput: move |ev| new_task_ref.set(ev.value()),
                                            }
                                        }
                                        input {
                                            r#type: "text",
                                            class: "input-compact",
                                            placeholder: "Task or bug title…",
                                            required: true,
                                            value: "{new_task_title}",
                                            disabled: is_adding,
                                            oninput: move |ev| new_task_title.set(ev.value()),
                                        }
                                        input {
                                            r#type: "text",
                                            class: "input-compact",
                                            placeholder: "Done when… (optional)",
                                            value: "{new_task_done_when}",
                                            disabled: is_adding,
                                            oninput: move |ev| new_task_done_when.set(ev.value()),
                                        }
                                        div { class: "add-task-actions",
                                            button {
                                                r#type: "button",
                                                class: "btn-compact",
                                                disabled: is_adding,
                                                onclick: move |_| show_add_task.set(false),
                                                "Cancel"
                                            }
                                            button {
                                                r#type: "submit",
                                                class: "btn-compact primary",
                                                disabled: is_adding || new_task_title.read().trim().is_empty(),
                                                if is_adding { "Saving…" } else { "{add_btn_label}" }
                                            }
                                        }
                                    }
                                }
                            }
                            if cfg!(feature="readability") {
                                {references}
                                if live_flag.is_some() { {flags} }
                                details { class:"story-maintenance",
                                    summary { "Story settings" }
                                    {controls}
                                }
                            }
                        }
                        },

                        DrawerTab::Sequence => rsx! {
                            div { class: "kv-box",
                                div { class: "kv-label", "Wave Position" }
                                div { style: "display:flex;gap:7px;align-items:center;flex-wrap:wrap;",
                                    span { class: "pill blue mono", "Wave {graph.wave_of(&sid)}" }
                                    if is_crit {
                                        span { class: "pill crit", "⚡ On Critical Path to Publish" }
                                    } else {
                                        span { class: "pill", "Off Critical Path" }
                                    }
                                    span { class: "pill amber", "{pred_ids.len()} waits on" }
                                    span { class: "pill green", "{dep_ids.len()} unblocks" }
                                }
                            }

                            div {
                                div { class: "kv-label", style: "color:var(--amber);margin-bottom:6px;", "← Waits On ({pred_ids.len()})" }
                                if pred_ids.is_empty() {
                                    div { class: "kv-box", style: "color:var(--text-muted);font-size:12px;",
                                        "No upstream Story dependencies — can start in Wave 1."
                                    }
                                } else {
                                    for pid in pred_ids.iter() {
                                        {
                                            let ps = bundle.stories.iter().find(|x| x.id.as_str() == pid);
                                            let ptitle = ps.map(|x| x.title.clone()).unwrap_or_else(|| pid.clone());
                                            let pw = graph.wave_of(pid);
                                            let pstage = ps.map(|x| x.stage);
                                            let open_pid = pid.clone();
                                            rsx! {
                                                div {
                                                    key: "sp-{pid}",
                                                    class: "seq-node pred",
                                                    "data-open-story": "{pid}",
                                                    style: "margin-bottom:6px;",
                                                    onclick: move |_| state.open_story(open_pid.clone(), DrawerTab::Sequence, None),
                                                    div {
                                                        if cfg!(feature = "hub_copyable_ids") { TicketId { project: s.project_id.to_string(), kind: "story", id: pid.to_string() } }
                                                        div { style: "font-weight:600;font-size:12.5px;", "{ptitle}" }
                                                        div { style: "font-size:11px;color:var(--text-muted);",
                                                            "Wave {pw} · {pstage.map(|st| st.label()).unwrap_or_default()}"
                                                        }
                                                    }
                                                    if let Some(st) = pstage {
                                                        StoryStagePill { stage: st }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            div { class: "seq-arrow-down", "↓" }

                            div { class: "seq-node curr",
                                div {
                                    if cfg!(feature = "hub_copyable_ids") { TicketId { project: s.project_id.to_string(), kind: "story", id: s.id.to_string() } }
                                    div { style: "font-size:10.5px;text-transform:uppercase;letter-spacing:0.06em;color:var(--blue);font-weight:700;",
                                        "This Story"
                                    }
                                    div { style: "font-weight:700;font-size:13px;", "{s.title}" }
                                }
                                StoryStagePill { stage: s.stage }
                            }

                            div { class: "seq-arrow-down", "↓" }

                            div {
                                div { class: "kv-label", style: "color:var(--green);margin-bottom:6px;", "Unblocks ({dep_ids.len()}) →" }
                                if dep_ids.is_empty() {
                                    div { class: "kv-box", style: "color:var(--text-muted);font-size:12px;",
                                        "Terminal Story — finishing this completes the release chain."
                                    }
                                } else {
                                    for did in dep_ids.iter() {
                                        {
                                            let ds = bundle.stories.iter().find(|x| x.id.as_str() == did);
                                            let dtitle = ds.map(|x| x.title.clone()).unwrap_or_else(|| did.clone());
                                            let dw = graph.wave_of(did);
                                            let dstage = ds.map(|x| x.stage);
                                            let open_did = did.clone();
                                            rsx! {
                                                div {
                                                    key: "sd-{did}",
                                                    class: "seq-node dep",
                                                    "data-open-story": "{did}",
                                                    style: "margin-bottom:6px;",
                                                    onclick: move |_| state.open_story(open_did.clone(), DrawerTab::Sequence, None),
                                                    div {
                                                        if cfg!(feature = "hub_copyable_ids") { TicketId { project: s.project_id.to_string(), kind: "story", id: did.to_string() } }
                                                        div { style: "font-weight:600;font-size:12.5px;", "{dtitle}" }
                                                        div { style: "font-size:11px;color:var(--text-muted);",
                                                            "Wave {dw} · {dstage.map(|st| st.label()).unwrap_or_default()}"
                                                        }
                                                    }
                                                    if let Some(st) = dstage {
                                                        StoryStagePill { stage: st }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        },

                        DrawerTab::Decisions => rsx! {
                            div {
                                div { class: "kv-label", style: "margin-bottom:7px;", "Attached Decisions ({decs.len()})" }
                                if decs.is_empty() {
                                    div { class: "kv-box", style: "color:var(--text-muted);font-size:12px;",
                                        "No Owner Decisions attached to this Story."
                                    }
                                } else {
                                    div { style: "display:flex;flex-direction:column;gap:9px;",
                                        for d in decs {
                                            DecisionBriefCard { key: "dd-{d.id}", state, decision: d }
                                        }
                                    }
                                }
                            }
                            div { class: "kv-box",
                                div { class: "kv-label", "Provenance & Grounds" }
                                div { style: "display:flex;flex-direction:column;gap:5px;font-family:var(--mono);font-size:11.5px;color:var(--text-dim);",
                                    div { "story_id: {s.id}" }
                                    if !source_refs_str.is_empty() {
                                        div {
                                            "refs: "
                                            RefText { state, text: source_refs_str }
                                        }
                                    }
                                    if !cfg!(feature="readability") { div { "endpoint: GET /api/stories/{s.id}" } }
                                }
                            }
                        },
                    }
                }
            }
        }
    }
}
