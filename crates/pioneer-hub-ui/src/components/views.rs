//! Views 2–5: Waves, Releases, Components, and Tasks & Bugs.

use std::collections::{HashMap, HashSet};

use dioxus::prelude::*;
use super::ticket::TicketId;
use pioneer_hub_contract::{Rank, Story, StoryStage, TaskKind, TaskStage};

use crate::components::common::{RefText, StoryCard, StoryStagePill, TaskStagePill};
use crate::graph::{
    decision_story_id, doc_location_text, epic_color, epic_short, primary_owner_for_story,
    rank_label, sort_stories, unique_owners,
};
use crate::state::{DrawerTab, HubState, TaskFilter, WaveRowMode};

// ---------------------------------------------------------------------------
// View 2: Waves (Build Order & Parallel Execution)
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
struct WaveRow {
    id: String,
    title: String,
    sub: String,
    color: String,
    stories: Vec<Story>,
}

#[component]
pub fn WavesView(mut state: HubState) -> Element {
    let bundle = state.bundle.read();
    let stories = state.filtered_stories();
    let graph = state.graph_for_filtered();
    let mode = *state.wave_row_mode.read();

    let mut matrix = use_signal(|| false);
    let mut path_open = use_signal(|| false);
    let max_wave = graph.max_wave().max(1);
    let wave_nums: Vec<usize> = (1..=max_wave).collect();
    let grid_cols = format!(
        "grid-template-columns: 190px repeat({}, minmax(235px, 1fr));",
        wave_nums.len()
    );

    let rows: Vec<WaveRow> = match mode {
        WaveRowMode::Epic => {
            let mut epics: Vec<_> = bundle.epics.iter().map(|ev| ev.epic.clone()).collect();
            epics.sort_by_key(|e| (e.sort_order, e.id.clone()));
            epics
                .into_iter()
                .map(|ep| {
                    let row_stories: Vec<Story> = stories
                        .iter()
                        .filter(|s| s.epic_id == ep.id)
                        .cloned()
                        .collect();
                    WaveRow {
                        id: ep.id.as_str().to_owned(),
                        color: epic_color(&ep),
                        title: ep.title,
                        sub: ep.summary,
                        stories: row_stories,
                    }
                })
                .filter(|r| !r.stories.is_empty())
                .collect()
        }
        WaveRowMode::Owner => {
            let mut owners = unique_owners(&bundle.tasks);
            if stories
                .iter()
                .any(|s| primary_owner_for_story(s.id.as_str(), &bundle.tasks) == "unassigned")
            {
                owners.push("unassigned".to_owned());
            }
            owners
                .into_iter()
                .map(|o| {
                    let row_stories: Vec<Story> = stories
                        .iter()
                        .filter(|s| primary_owner_for_story(s.id.as_str(), &bundle.tasks) == o)
                        .cloned()
                        .collect();
                    WaveRow {
                        id: o.clone(),
                        title: o,
                        sub: "Primary story task owner".to_owned(),
                        color: "#7aa2f7".to_owned(),
                        stories: row_stories,
                    }
                })
                .filter(|r| !r.stories.is_empty())
                .collect()
        }
    };

    rsx! {
        div { class: "main-scroll",
            div { class: "section-head",
                div {
                    div { class: "section-title", "Waves · Build Order & Parallel Execution" }
                }
                div { style: "display:flex;gap:6px;align-items:center;",
                    if cfg!(feature="readability") {
                        button { class:"btn-compact", onclick:move |_| matrix.toggle(),
                            if matrix() { "List" } else { "Compare matrix" }
                        }
                    }
                    if !cfg!(feature="readability") || matrix() {
                    button {
                        r#type: "button",
                        class: if mode == WaveRowMode::Epic { "toggle-btn active" } else { "toggle-btn" },
                        onclick: move |_| state.wave_row_mode.set(WaveRowMode::Epic),
                        "Rows by Epic"
                    }
                    button {
                        r#type: "button",
                        class: if mode == WaveRowMode::Owner { "toggle-btn active" } else { "toggle-btn" },
                        onclick: move |_| state.wave_row_mode.set(WaveRowMode::Owner),
                        "Rows by Owner"
                    }
                    }
                }
            }

            div { class: "crit-chain-banner",
                if cfg!(feature="readability") {
                    button { class:"btn-compact", "aria-expanded":path_open(), onclick:move |_| path_open.toggle(),
                        "Critical path · {graph.critical_chain.len()} stories"
                        if path_open() { " ▴" } else { " ▾" }
                    }
                } else {
                    span { class: "crit-chain-label", "⚡ Critical Path to Publish ({graph.critical_chain.len()} waves)" }
                }
                if !cfg!(feature="readability") || path_open() {
                div { class: "crit-chain-steps",
                    for (idx, cid) in graph.critical_chain.iter().enumerate() {
                        {
                            let title = bundle
                                .stories
                                .iter()
                                .find(|s| s.id.as_str() == cid)
                                .map(|s| s.title.clone())
                                .unwrap_or_else(|| cid.clone());
                            let w = graph.wave_of(cid);
                            let open_id = cid.clone();
                            rsx! {
                                button {
                                    key: "crit-{cid}",
                                    r#type: "button",
                                    class: "crit-node",
                                    "data-open-story": "{open_id}",
                                    onclick: move |ev| {
                                        ev.stop_propagation();
                                        state.open_story(open_id.clone(), DrawerTab::Overview, None);
                                    },
                                    "W{w} · {title}"
                                }
                                if idx + 1 < graph.critical_chain.len() {
                                    span { key: "arr-{idx}", class: "crit-arrow", "→" }
                                }
                            }
                        }
                    }
                }
            }

            }
            if cfg!(feature="readability") && !matrix() {
                p { class:"wave-hint", "Waves show dependency order. A story can start when it is approved and its prerequisites are complete." }
                for w in wave_nums.iter().copied() {
                    section { class:"wave-stack", key:"wave-{w}",
                        h2 { "Wave {w}" }
                        for s in stories.iter().filter(|s|graph.wave_of(s.id.as_str()) == w) {
                            {
                                let sid = s.id.to_string();
                                let owner = primary_owner_for_story(&sid, &bundle.tasks);
                                let epic = bundle.epics.iter().find(|e| e.epic.id == s.epic_id)
                                    .map(|e| e.epic.title.as_str()).unwrap_or(s.epic_id.as_str());
                                let waiting: Vec<_> = s.depends_on.iter().filter_map(|dep|
                                    match bundle.stories.iter().find(|other| &other.id == dep) {
                                        Some(other) if other.stage.is_done() => None,
                                        Some(other) => Some(other.title.clone()),
                                        None => Some(dep.to_string())
                                    }).collect();
                                let blocked = s.blocked_reason.is_some() || !waiting.is_empty();
                                let status = if s.stage.is_done() { "Done" } else if blocked { "Blocked" }
                                    else if s.stage == StoryStage::Approved { "Startable now" } else { s.stage.label() };
                                rsx! {
                                    article { class:"wave-entry", key:"wave-story-{s.id}",
                                        button { class:"reader-title-link", onclick:move |_|state.open_story(sid.clone(), DrawerTab::Overview,None), "{s.title}" }
                                        div { class:"reading-actions",
                                            strong { "{status}" }
                                            span { "{epic} · Primary task owner · {owner}" }
                                            if cfg!(feature="hub_copyable_ids") { TicketId { project:s.project_id.to_string(), kind:"story", id:s.id.to_string() } }
                                        }
                                        if let Some(reason)=&s.blocked_reason { div { class:"waiting-for", "{reason}" } }
                                        if !waiting.is_empty() {
                                            { let list=waiting.join(", "); rsx! { div { class:"waiting-for","Waiting for {list}" } } }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
            div { class: "wave-matrix",
                div { class: "wave-grid-row header", style: "{grid_cols}",
                    div { class: "wave-cell wave-row-label",
                        if mode == WaveRowMode::Epic { "Epic" } else { "Primary Owner" }
                    }
                    for w in wave_nums.iter().copied() {
                        {
                            let cnt = stories.iter().filter(|s| graph.wave_of(s.id.as_str()) == w).count();
                            let tag = if cfg!(feature="readability") { "" } else if w == 1 {
                                "(start now)"
                            } else if w == max_wave {
                                "(launch)"
                            } else {
                                "(parallel)"
                            };
                            rsx! {
                                div {
                                    key: "wh-{w}",
                                    class: "wave-cell",
                                    style: "flex-direction:row;justify-content:space-between;align-items:center;",
                                    span {
                                        "Wave {w} "
                                        span { style: "font-weight:400;color:var(--text-muted);", "{tag}" }
                                    }
                                    span { class: "col-count", "{cnt}" }
                                }
                            }
                        }
                    }
                }

                for row in rows {
                    div { key: "wr-{row.id}", class: "wave-grid-row", style: "{grid_cols}",
                        div { class: "wave-cell wave-row-label",
                            div { style: "display:flex;align-items:center;gap:7px;",
                                span { class: "col-dot", style: "background:{row.color};width:8px;height:8px;" }
                                strong { style: "font-size:12.5px;color:var(--text);", "{row.title}" }
                            }
                            div { style: "font-size:11px;color:var(--text-muted);line-height:1.35;", "{row.sub}" }
                            div { style: "margin-top:auto;",
                                span { class: "pill mono", "{row.stories.len()} stories" }
                            }
                        }
                        for w in wave_nums.iter().copied() {
                            {
                                let cell_stories = sort_stories(
                                    row.stories
                                        .iter()
                                        .filter(|s| graph.wave_of(s.id.as_str()) == w)
                                        .cloned()
                                        .collect(),
                                    &graph,
                                );
                                rsx! {
                                    div { key: "wc-{row.id}-{w}", class: "wave-cell",
                                        for s in cell_stories {
                                            StoryCard {
                                                key: "{s.id}",
                                                state,
                                                story: s,
                                                graph: graph.clone(),
                                                show_after_names: true,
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

// ---------------------------------------------------------------------------
// View 3: Releases
// ---------------------------------------------------------------------------

#[component]
pub fn ReleasesView(mut state: HubState) -> Element {
    let mut show = use_signal(||false);
    let mut pending = use_signal(||false);
    let enabled=cfg!(feature="release_completion");
    let bundle = state.bundle.read();
    let current_release = state.release_id.read().clone();
    let graph = state.graph_for_filtered();

    let count=bundle.releases.iter().filter(|v|v.release.archived_at.is_some()).count();
    let mut rels: Vec<_> = bundle
        .releases
        .iter()
        .filter(|rv| if enabled {show() || rv.release.archived_at.is_none()} else {current_release == "all" || rv.release.id.as_str() == current_release})
        .cloned()
        .collect();

    let ranks = [Rank::Must, Rank::Should, Rank::Could, Rank::Wont];
    if enabled {rels.sort_by_key(|v|(v.release.archived_at.is_some(),v.release.sort_order));}
    rsx! {
        div { class: "main-scroll",
            if enabled && count>0 {
                button {class:"toggle-btn", "aria-expanded":show(), onclick:move |_|show.toggle(),
                    if show() {"Hide completed releases ({count})"}else{"Show completed releases ({count})"}
                }
            }
            for rv in rels {
                {
                    let r = rv.release.clone();
                    let id=r.id.to_string();
                    let project=r.project_id.to_string();
                    let completed=r.archived_at.is_some();
                    let r_stories: Vec<Story> = bundle
                        .stories
                        .iter()
                        .filter(|s| s.release_id == r.id)
                        .cloned()
                        .collect();
                    let r_sids: HashSet<&str> = r_stories.iter().map(|s| s.id.as_str()).collect();
                    let r_tasks: Vec<_> = bundle
                        .tasks
                        .iter()
                        .filter(|t| r_sids.contains(t.story_id.as_str()))
                        .collect();
                    let r_open_decs = bundle
                        .decisions
                        .iter()
                        .filter(|d| {
                            d.is_open()
                                && (decision_story_id(d).is_some_and(|sid| r_sids.contains(sid))
                                    || (cfg!(feature="readability") && matches!(&d.target, pioneer_hub_contract::DecisionTarget::Release(id) if id == &r.id)))
                        })
                        .count();
                    let stories_done = r_stories.iter().filter(|s| s.stage == StoryStage::Done).count();
                    let tasks_done = r_tasks.iter().filter(|t| t.stage.is_done()).count();
                    let stories_blocked = r_stories.iter().filter(|s| s.blocked_reason.is_some()).count();

                    rsx! {
                        div { key: "rel-{r.id}", class: "section-block",
                            div { class: "section-head",
                                div { class: "section-title", "Release {r.name} — {r.theme}" }
                                if enabled {
                                    button {class:"toggle-btn",disabled:pending(),onclick:move |_|{
                                        let project=project.clone();let id=id.clone();
                                        pending.set(true);
                                        spawn(async move {
                                            let result=crate::api::release_status(project.clone(),id,!completed).await;
                                            pending.set(false);
                                            if project==(state.project_id)(){match result{Ok(())=>state.refresh(None),Err(e)=>state.error.set(Some(e))}}
                                        });
                                    },if completed {"Reopen release"}else{"Complete release"}}
                                }
                                if !cfg!(feature="readability") { span { class: "pill blue mono", "GET /api/releases/{r.id}" } }
                            }

                            if cfg!(feature="readability") { crate::attention::Blocked { state, release:r.id.to_string() } }
                            div { class: "gates-grid",
                                for (idx, g) in r.gates.iter().enumerate() {
                                    {
                                        let is_next = !g.passed && (idx == 0 || r.gates[idx - 1].passed);
                                        let g_cls = if g.passed {
                                            "gate-card passed"
                                        } else if is_next {
                                            "gate-card next"
                                        } else {
                                            "gate-card"
                                        };
                                        rsx! {
                                            div { key: "gate-{idx}-{g.name}", class: "{g_cls}",
                                                div { style: "display:flex;justify-content:space-between;align-items:center;margin-bottom:4px;",
                                                    span { style: "font-weight:700;font-size:13.5px;", "{g.name}" }
                                                    if g.passed {
                                                        span { class: "pill green", "✓ Passed" }
                                                    } else if is_next {
                                                        span { class: "pill blue", "Next Gate" }
                                                    } else {
                                                        span { class: "pill", "Pending" }
                                                    }
                                                }
                                                div { style: "font-size:12px;color:var(--text-dim);", "{g.description}" }
                                                if let Some(ref pa) = g.passed_at {
                                                    div { style: "font-size:10.5px;font-family:var(--mono);color:var(--text-muted);margin-top:5px;",
                                                        "Passed {pa}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            div { class: "stats-strip",
                                div { class: "stat-box",
                                    div { class: "stat-val", "{stories_done}/{r_stories.len()}" }
                                    div { class: "stat-lbl", "Stories Done" }
                                }
                                div { class: "stat-box",
                                    div { class: "stat-val", "{tasks_done}/{r_tasks.len()}" }
                                    div { class: "stat-lbl", "Tasks Done" }
                                }
                                div { class: "stat-box",
                                    div { class: "stat-val", style: "color:var(--amber);", "{r_open_decs}" }
                                    div { class: "stat-lbl", "Open Decisions" }
                                }
                                div { class: "stat-box",
                                    div { class: "stat-val", style: "color:var(--red);", "{stories_blocked}" }
                                    div { class: "stat-lbl", "Blocked Stories" }
                                }
                            }

                            if r_stories.is_empty() {
                                div { class: "card-panel", style: "color:var(--text-muted);",
                                    "No stories assigned to Release {r.name} yet."
                                }
                            } else {
                                for rank in ranks {
                                    {
                                        let bucket = sort_stories(
                                            r_stories.iter().filter(|s| s.rank == rank).cloned().collect(),
                                            &graph,
                                        );
                                        if bucket.is_empty() {
                                            rsx! {}
                                        } else {
                                            let rank_lbl = rank_label(rank);
                                            let rank_cls = if rank == Rank::Must { "pill amber" } else { "pill" };
                                            let story_word = if bucket.len() == 1 { "story" } else { "stories" };
                                            rsx! {
                                                div { key: "rk-{r.id}-{rank_lbl}", style: "margin-bottom:14px;",
                                                    div { style: "display:flex;align-items:center;gap:8px;margin-bottom:6px;",
                                                        span { class: "{rank_cls}", "{rank_lbl}" }
                                                        span { style: "font-size:11.5px;color:var(--text-muted);", "{bucket.len()} {story_word}" }
                                                    }
                                                    div { class: "list-table",
                                                        for s in bucket {
                                                            {
                                                                let sid = s.id.as_str().to_owned();
                                                                let ep_title = bundle
                                                                    .epics
                                                                    .iter()
                                                                    .find(|ev| ev.epic.id == s.epic_id)
                                                                    .map(|ev| ev.epic.title.clone())
                                                                    .unwrap_or_else(|| s.epic_id.as_str().to_owned());
                                                                let ts: Vec<_> = bundle.tasks.iter().filter(|t| t.story_id == s.id).collect();
                                                                let t_done = ts.iter().filter(|t| t.stage.is_done()).count();
                                                                let comp_str = s
                                                                    .component_ids
                                                                    .iter()
                                                                    .map(|c| c.as_str())
                                                                    .collect::<Vec<_>>()
                                                                    .join(", ");
                                                                let is_crit = graph.is_critical(&sid);
                                                                let w = graph.wave_of(&sid);
                                                                let open_sid = sid.clone();
                                                                rsx! {
                                                                    div {
                                                                        key: "sr-{sid}",
                                                                        class: "story-list-row",
                                                                        "data-open-story": "{sid}",
                                                                        onclick: move |_| state.open_story(open_sid.clone(), DrawerTab::Overview, None),
                                                                        div {
                                                                            if cfg!(feature = "hub_copyable_ids") { TicketId { project: s.project_id.to_string(), kind: "story", id: s.id.to_string() } }
                                                                            div { style: "font-weight:600;display:flex;align-items:center;gap:7px;",
                                                                                if is_crit {
                                                                                    span { class: "pill crit", "Critical" }
                                                                                }
                                                                                span { "{s.title}" }
                                                                            }
                                                                            div { style: "font-size:11.5px;color:var(--text-muted);margin-top:2px;",
                                                                                "{ep_title} · {t_done}/{ts.len()} tasks · {comp_str}"
                                                                            }
                                                                        }
                                                                        if s.blocked_reason.is_some() {
                                                                            span { class: "pill red", "Blocked" }
                                                                        } else {
                                                                            span {}
                                                                        }
                                                                        span { class: "pill mono", "W{w}" }
                                                                        StoryStagePill { stage: s.stage }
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

// ---------------------------------------------------------------------------
// View 4: Components
// ---------------------------------------------------------------------------

#[component]
pub fn ComponentsView(state: HubState) -> Element {
    let mut expanded = use_signal(HashSet::<String>::new);
    use_effect(move || {
        let _project = state.project_id.read();
        expanded.write().clear();
    });
    let bundle = state.bundle.read();
    let stories = state.filtered_stories();
    let graph = state.graph_for_filtered();
    let current_release = state.release_id.read().clone();

    rsx! {
        div { class: "main-scroll",
            div { class: "section-head",
                div { class: "section-title", "Components · Living Architecture & Touching Stories ({bundle.components.len()})" }
                if cfg!(feature="readability") {
                    {
                        let all: HashSet<_> = bundle.components.iter().map(|item|item.component.id.to_string()).collect();
                        let all_open = !all.is_empty() && all.is_subset(&expanded.read());
                        rsx! {
                            button { class:"btn-compact",id:"expandComponents", onclick:move |_| {
                                if all_open { expanded.write().clear(); } else { expanded.set(all.clone()); }
                            }, if all_open { "Collapse all" } else { "Expand all" } }
                        }
                    }
                } else { span { class: "pill blue mono", "GET /api/components" } }
            }
            div { class: "comp-grid",
                for cv in bundle.components.iter() {
                    {
                        let c = &cv.component;
                        let cid = c.id.to_string();
                        let is_open = expanded.read().contains(&cid);
                        let touching = sort_stories(
                            stories
                                .iter()
                                .filter(|s| s.component_ids.contains(&c.id))
                                .cloned()
                                .collect(),
                            &graph,
                        );
                        let blocked = touching.iter().filter(|s| s.blocked_reason.is_some()).count();
                        let arch_doc = cv.arch_doc.clone().or_else(|| {
                            c.arch_doc_id
                                .as_ref()
                                .and_then(|did| bundle.docs.iter().find(|d| &d.id == did).cloned())
                        });

                        rsx! {
                            div { key: "comp-{c.id}", class: "card-panel", style: "display:flex;flex-direction:column;gap:10px;",
                                div { style: "display:flex;justify-content:space-between;align-items:flex-start;gap:8px;",
                                    div {
                                        div { style: "font-weight:700;font-size:14px;", "{c.name}" }
                                        if cfg!(feature="readability") {
                                            span { class:"release-scope", if current_release=="all" { "All releases" } else { "Release {current_release}" } }
                                        } else { div { style: "font-family:var(--mono);font-size:11px;color:var(--text-muted);", "{c.slug}" } }
                                    }
                                    div { style: "display:flex;gap:5px;",
                                        if blocked > 0 {
                                            span { class: "pill red", "{blocked} blocked" }
                                        }
                                        span { class: "pill mono", if cfg!(feature="readability") && touching.len()==1 { "1 story" } else { "{touching.len()} stories" } }
                                    }
                                }
                                div { style: "font-size:12px;color:var(--text-dim);", "{c.description}" }
                                if let Some(doc) = arch_doc {
                                    {
                                        let loc = doc_location_text(&doc);
                                        let did = doc.id.as_str().to_owned();
                                        let doc_title = doc.title.clone();
                                        rsx! {
                                            button {
                                                r#type: "button",
                                                class: "comp-arch-btn",
                                                title: "Open {doc_title} in Docs & Map",
                                                onclick: move |_| state.open_doc_in_reader(did.clone()),
                                                span { class: "comp-arch-path",
                                                    if cfg!(feature="readability") { "{doc_title}" } else { "📄 {loc}" }
                                                }
                                                span { class: "comp-arch-cta",
                                                    "Open in Docs →"
                                                }
                                            }
                                            if cfg!(feature = "hub_copyable_ids") { TicketId { project: doc.project_id.to_string(), kind: "doc", id: doc.id.to_string() } }
                                        }
                                    }
                                }
                                if cfg!(feature="readability") {
                                    button { class:"btn-compact", disabled:touching.is_empty(), "aria-expanded":is_open, "aria-label":"Toggle stories for {c.name}",
                                        onclick:move |_| {
                                            let mut ids = expanded.write();
                                            if !ids.remove(&cid) { ids.insert(cid.clone()); }
                                        }, if is_open { "Hide stories" } else { "Show stories" }
                                    }
                                }
                                if !cfg!(feature="readability") || is_open {
                                div { style: "border-top:1px solid var(--border-soft);padding-top:9px;display:flex;flex-direction:column;gap:6px;",
                                    if !cfg!(feature="readability") { div { class: "kv-label", "Stories touching {c.slug} ({touching.len()})" } }
                                    if touching.is_empty() {
                                        div { style: "font-size:12px;color:var(--text-muted);", "No stories in {current_release}." }
                                    } else {
                                        for s in touching {
                                            {
                                                let sid = s.id.as_str().to_owned();
                                                let is_crit = graph.is_critical(&sid);
                                                let open_sid = sid.clone();
                                                rsx! {
                                                    div {
                                                        key: "cs-{c.id}-{sid}",
                                                        class: "comp-story-item",
                                                        "data-open-story": "{sid}",
                                                        onclick: move |_| state.open_story(open_sid.clone(), DrawerTab::Overview, None),
                                                        div { style: "min-width:0;",
                                                            if cfg!(feature="readability") {
                                                                {
                                                                    let id=s.id.to_string();
                                                                    rsx! { button { class:"reader-title-link",onclick:move |e| {e.stop_propagation(); state.open_story(id.clone(),DrawerTab::Overview,None);}, "{s.title}" } }
                                                                }
                                                            }
                                                            if cfg!(feature = "hub_copyable_ids") { TicketId { project: s.project_id.to_string(), kind: "story", id: s.id.to_string() } }
                                                            if !cfg!(feature="readability") { div { style: "font-size:12px;font-weight:500;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;",
                                                                if is_crit {
                                                                    span { style: "color:var(--crit-red);margin-right:4px;", "●" }
                                                                }
                                                                "{s.title}"
                                                            } }
                                                            if let Some(ref br) = s.blocked_reason {
                                                                div { style: "font-size:10.5px;color:var(--red);",
                                                                    "⚠ "
                                                                    RefText { state, text: br.clone() }
                                                                }
                                                            }
                                                        }
                                                        StoryStagePill { stage: s.stage }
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

// ---------------------------------------------------------------------------
// View 5: Tasks & Bugs
// ---------------------------------------------------------------------------

#[component]
pub fn TasksView(mut state: HubState) -> Element {
    let bundle = state.bundle.read();
    let stories = state.filtered_stories();
    let story_map: HashMap<&str, &Story> = stories.iter().map(|s| (s.id.as_str(), s)).collect();

    let t_filter = *state.task_filter.read();
    let o_filter = state.owner_filter.read().clone();
    let current_release = state.release_id.read().clone();

    let mut rows: Vec<_> = bundle
        .tasks
        .iter()
        .filter_map(|t| {
            let st = story_map.get(t.story_id.as_str())?;
            Some((t.clone(), (*st).clone()))
        })
        .collect();

    match t_filter {
        TaskFilter::All => {}
        TaskFilter::InFlight => {
            rows.retain(|(t, _)| matches!(t.stage, TaskStage::Doing | TaskStage::Review));
        }
        TaskFilter::Bugs => {
            rows.retain(|(t, _)| t.kind == TaskKind::Bug);
        }
        TaskFilter::Blocked => {
            rows.retain(|(t, _)| t.blocked_reason.is_some() && (!cfg!(feature="readability") || !t.stage.is_done()));
        }
    }
    if o_filter != "all" {
        rows.retain(|(t, _)| if cfg!(feature="readability") {
            t.owner.as_deref().unwrap_or("Unassigned").to_lowercase().contains(&o_filter.to_lowercase())
        } else { t.owner.as_deref() == Some(o_filter.as_str()) });
    }

    let mut owners = vec!["all".to_owned()];
    owners.extend(unique_owners(&bundle.tasks));

    let filter_chips: [(TaskFilter, &str); 4] = [
        (TaskFilter::All, "All"),
        (TaskFilter::InFlight, "In Flight"),
        (TaskFilter::Bugs, "Bugs"),
        (TaskFilter::Blocked, "Blocked"),
    ];

    let mut query_parts = vec![format!("release={current_release}")];
    match t_filter {
        TaskFilter::All => {}
        TaskFilter::InFlight => query_parts.push("filter=inflight".to_owned()),
        TaskFilter::Bugs => query_parts.push("kind=bug".to_owned()),
        TaskFilter::Blocked => query_parts.push("blocked=true".to_owned()),
    }
    if o_filter != "all" {
        query_parts.push(format!("owner={o_filter}"));
    }
    let query_hint = format!("GET /api/tasks?{}", query_parts.join("&"));

    rsx! {
        div { class: "main-scroll",
            div { class: "section-head",
                if cfg!(feature="readability") {
                    div { class:"section-title", "Tasks & Bugs ({rows.len()})" }
                } else {
                    div { class: "section-title", "Tasks & Bugs Cross-Epic Table ({rows.len()})" }
                    span { class: "pill blue mono", "{query_hint}" }
                }
            }
            div { class: "filters-row",
                for (f_val, f_lbl) in filter_chips {
                    button {
                        key: "tf-{f_lbl}",
                        r#type: "button",
                        class: if t_filter == f_val { "filter-chip active" } else { "filter-chip" },
                        onclick: move |_| state.task_filter.set(f_val),
                        "{f_lbl}"
                    }
                }
                span { style: "width:1px;height:16px;background:var(--border-soft);margin:0 4px;" }
                if cfg!(feature="readability") {
                    input { class:"input-compact owner-search", "aria-label":"Filter by owner", placeholder:"Find owner",
                        list:"taskOwners", value:if o_filter=="all" { "" } else { o_filter.as_str() },
                        oninput:move |e|state.owner_filter.set(if e.value().is_empty() { "all".to_string() } else { e.value() })
                    }
                    datalist { id:"taskOwners", for o in owners.iter().skip(1) { option { value:"{o}" } } }
                    if o_filter!="all" { button {class:"btn-compact", onclick:move |_|state.owner_filter.set("all".into()), "Clear owner"} }
                } else {
                for o in owners {
                    {
                        let is_active = o_filter == o;
                        let lbl = if o == "all" { "Any Owner".to_owned() } else { o.clone() };
                        let click_o = o.clone();
                        rsx! {
                            button {
                                key: "of-{o}",
                                r#type: "button",
                                class: if is_active { "filter-chip active" } else { "filter-chip" },
                                onclick: move |_| state.owner_filter.set(click_o.clone()),
                                "{lbl}"
                            }
                        }
                    }
                }
            }

            }
            div { class: "list-table",
                if !cfg!(feature="readability") { div { class: "task-row head",
                    div { "Ref" }
                    div { "Task & Parent Story" }
                    div { "Owner" }
                    div { "Kind" }
                    div { "Stage" }
                    div { "Blocked / Depends" }
                } }
                if rows.is_empty() {
                    div { style: "padding:20px;text-align:center;color:var(--text-muted);",
                        "No matching tasks for this filter."
                    }
                } else {
                    for (t, st) in rows {
                        {
                            let ep = bundle.epics.iter().find(|ev| ev.epic.id == st.epic_id).map(|ev| &ev.epic);
                            let ep_col = ep.map(epic_color).unwrap_or_else(|| "var(--blue)".to_owned());
                            let ep_short_lbl = ep.map(epic_short).unwrap_or_default();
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
                            let kind_lbl = match t.kind {
                                TaskKind::Work => "Work",
                                TaskKind::Bug => "Bug",
                                TaskKind::Chore => "Chore",
                            };
                            let kind_cls = if t.kind == TaskKind::Bug { "pill red" } else { "pill" };
                            let owner_lbl = t.owner.clone().unwrap_or_else(|| "—".to_owned());
                            let sid = st.id.as_str().to_owned();
                            let tid = t.id.as_str().to_owned();

                            rsx! {
                                div {
                                    key: "tr-{t.id}",
                                    class: "task-row",
                                    "data-open-story": "{sid}",
                                    onclick: move |_| state.open_story(sid.clone(), DrawerTab::Overview, Some(tid.clone())),
                                    if cfg!(feature="readability") {
                                        {
                                            let story_id = st.id.to_string();
                                            let task_id = t.id.to_string();
                                            rsx! {
                                                button { class:"reader-title-link", "aria-label":"Open task {t.title} in {st.title}",
                                                    onclick:move |e|{ e.stop_propagation(); state.open_story(story_id.clone(), DrawerTab::Overview,Some(task_id.clone())); },
                                                    "{t.title}"
                                                }
                                            }
                                        }
                                        div { class:"reading-actions",
                                            if let Some(sr) = t.source_ref.as_deref().filter(|v| !cfg!(feature="hub_copyable_ids") || *v != t.id.as_str()) {
                                                RefText { state, text:sr.to_owned() }
                                            }
                                            if cfg!(feature="hub_copyable_ids") {
                                                TicketId { project:t.project_id.to_string(),kind:"task",id:t.id.to_string() }
                                            }
                                            span { if t.owner.is_some() { "{owner_lbl}" } else { "Unassigned" } }
                                            TaskStagePill { stage:t.stage }
                                            if t.kind!=TaskKind::Work { span { class:"{kind_cls}", "{kind_lbl}" } }
                                            if !dep_str.is_empty() { span { "After {dep_str}" } }
                                        }
                                        if let Some(reason)=&t.blocked_reason {
                                            div { class:"waiting-for", "Blocked · {reason} · Approver not recorded" }
                                        }
                                        div { class:"task-parent", "{ep_short_lbl} · {st.title}" }
                                    } else {
                                    div {
                                        if let Some(ref sr) = t.source_ref {
                                            RefText { state, text: sr.clone() }
                                        } else {
                                            span { class: "pill mono", "—" }
                                        }
                                    }
                                    div {
                                        if cfg!(feature = "hub_copyable_ids") { TicketId { key: "ref-{t.project_id}-{t.id}", project: t.project_id.to_string(), kind: "task", id: t.id.to_string() } }
                                        div { style: "font-weight:500;color:var(--text);",
                                            RefText { state, text: t.title.clone() }
                                        }
                                        div { style: "font-size:11px;color:var(--text-muted);margin-top:2px;",
                                            span { style: "color:{ep_col};", "{ep_short_lbl}" }
                                            " · {st.title}"
                                        }
                                    }
                                    div { span { class: "pill", "{owner_lbl}" } }
                                    div { span { class: "{kind_cls}", "{kind_lbl}" } }
                                    div { TaskStagePill { stage: t.stage } }
                                    div { style: "font-size:11.5px;",
                                        if let Some(ref br) = t.blocked_reason {
                                            div { style: "color:var(--red);",
                                                "⚠ "
                                                RefText { state, text: br.clone() }
                                            }
                                        }
                                        if !dep_str.is_empty() {
                                            div { style: "color:var(--amber);font-family:var(--mono);font-size:10.5px;",
                                                "after "
                                                RefText { state, text: dep_str }
                                            }
                                        }
                                        if t.blocked_reason.is_none() && dep_refs.is_empty() {
                                            span { style: "color:var(--text-muted);", "—" }
                                        }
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
                }
            }
        }
    }
}
