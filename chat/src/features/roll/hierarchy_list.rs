//! Hierarchy-aware Agent Roster `List` View:
//! - Anchors Primary Agent (Digital Twin) at Row 1 with `DIGITAL TWIN` badge.
//! - Accurate active direct-report count pills (`N direct`) on Supervisors.
//! - Clickable `Reports to <Parent>` links jumping straight to that node on `Tree`.
//! - `Unplaced` pill + quick confirmed `Set parent` picker.
//! - Filter pills (`All | Supervisors | Unplaced`) + `Group by supervisor` toggle.
//! - Fixed 3-column aligned vertical action rail (`Team Mgmt / Set parent` | `Open chat` | `Tree`).

use std::collections::BTreeMap;

use dioxus::prelude::*;

use super::api::short_folder_name;
use super::hierarchy_api::{self, HierarchyAgentDto, HierarchySnapshotDto, ReportsToDto};
use super::{RollUiCtx, RosterModalKind};

#[component]
pub fn HierarchyListView(
    snapshot: Signal<HierarchySnapshotDto>,
    on_reload: EventHandler<()>,
    on_open_chat: EventHandler<String>,
    on_jump_tree: EventHandler<String>,
    on_open_team_mgmt: EventHandler<String>,
    #[props(default)] on_row_context_menu: Option<EventHandler<(String, f64, f64)>>,
) -> Element {
    let privacy = crate::features::privacy_hooks();
    let mut roll_ui = use_context::<RollUiCtx>();
    let open_ctx = try_use_context::<crate::components::open_box::OpenCtx>();
    let rethink_on = open_ctx
        .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::CONTEXT_MENU_RETHINK));
    let unified_on = open_ctx
        .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::UNIFIED_AGENT_IDENTITY));

    let mut search = use_signal(String::new);
    let mut filter_mode = use_signal(|| "all"); // "all" | "supervisors" | "unplaced"
    let mut group_by_sup = use_signal(|| false);
    let mut pending_parent = use_signal(|| Option::<(String, String, ReportsToDto, String)>::None);
    let mut status_msg = use_signal(|| Option::<String>::None);
    let mut error_msg = use_signal(|| Option::<String>::None);

    let snap = snapshot.read().clone();
    let active: Vec<HierarchyAgentDto> = snap
        .agents
        .iter()
        .filter(|a| a.status != "retired")
        .cloned()
        .collect();

    let sup_count = active
        .iter()
        .filter(|a| a.is_primary || a.direct_report_count > 0 || a.reports_to.is_owner())
        .count();
    let unplaced_count = active.iter().filter(|a| a.reports_to.is_unplaced()).count();

    let q = search.read().trim().to_ascii_lowercase();
    let fmode = filter_mode();

    let mut filtered: Vec<HierarchyAgentDto> = active
        .iter()
        .filter(|a| match fmode {
            "supervisors" => a.is_primary || a.direct_report_count > 0 || a.reports_to.is_owner(),
            "unplaced" => a.reports_to.is_unplaced(),
            _ => true,
        })
        .filter(|a| {
            if q.is_empty() {
                return true;
            }
            let nm = privacy.text(&a.name).to_ascii_lowercase();
            let rl = a
                .role
                .as_deref()
                .map(|r| privacy.text(r))
                .unwrap_or_default()
                .to_ascii_lowercase();
            let fl = a
                .folder
                .as_deref()
                .map(short_folder_name)
                .unwrap_or_default()
                .to_ascii_lowercase();
            nm.contains(&q) || rl.contains(&q) || fl.contains(&q)
        })
        .cloned()
        .collect();

    // Primary Agent always anchored at Row 1, then supervisors by direct count, then alphabetical.
    filtered.sort_by(|a, b| {
        b.is_primary
            .cmp(&a.is_primary)
            .then_with(|| b.direct_report_count.cmp(&a.direct_report_count))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    let parent_name_of = {
        let all = active.clone();
        move |r: &ReportsToDto| -> Option<(String, Option<String>)> {
            match r {
                ReportsToDto::Owner => Some(("Owner (You)".to_owned(), None)),
                ReportsToDto::Unplaced => None,
                ReportsToDto::Agent { agent_id } => {
                    let name = all
                        .iter()
                        .find(|a| a.agent_id == *agent_id)
                        .map(|a| a.name.clone())
                        .unwrap_or_else(|| agent_id.clone());
                    Some((name, Some(agent_id.clone())))
                }
            }
        }
    };

    let mut grouped_rows: Vec<(String, Vec<HierarchyAgentDto>)> = Vec::new();
    if group_by_sup() {
        let mut by_grp: BTreeMap<String, Vec<HierarchyAgentDto>> = BTreeMap::new();
        for a in &filtered {
            let key = if a.is_primary {
                "0 · Primary Agent (Digital Twin)".to_owned()
            } else if a.reports_to.is_owner() {
                "1 · Reports to Owner (You)".to_owned()
            } else if let Some((pname, _)) = parent_name_of(&a.reports_to) {
                format!("2 · Reports to {pname}")
            } else {
                "3 · Unplaced".to_owned()
            };
            by_grp.entry(key).or_default().push(a.clone());
        }
        for (k, v) in by_grp {
            let clean = k.split_once(" · ").map(|(_, rest)| rest.to_owned()).unwrap_or(k);
            grouped_rows.push((clean, v));
        }
    } else {
        grouped_rows.push((String::new(), filtered));
    }

    rsx! {
        div { class: "hierarchy-list-view flex-1 flex flex-col min-h-0 min-w-0 bg-bg text-fg text-[12px]",
            if snap.privacy_mode && snap.private_omitted > 0 {
                div { class: "shrink-0 px-4 py-1.5 bg-yellow/10 border-b border-yellow/30 text-yellow text-[11.5px]",
                    "Privacy Mode active: {snap.private_omitted} Private Project agent(s) omitted."
                }
            }
            if let Some(err) = error_msg() {
                div { class: "shrink-0 px-4 py-1.5 bg-red/15 border-b border-red/40 text-red text-[11.5px] flex items-center justify-between",
                    span { "{err}" }
                    button { r#type: "button", class: "cursor-pointer px-1", onclick: move |_| error_msg.set(None), "×" }
                }
            }
            if let Some(ok) = status_msg() {
                div { class: "shrink-0 px-4 py-1.5 bg-green/12 border-b border-green/35 text-green text-[11.5px] flex items-center justify-between",
                    span { "{ok}" }
                    button { r#type: "button", class: "cursor-pointer px-1", onclick: move |_| status_msg.set(None), "×" }
                }
            }

            // Confirmed Set Parent strip when choosing parent from List
            if let Some((aid, aname, np, pname)) = pending_parent() {
                {
                    let aid_go = aid.clone();
                    let np_go = np.clone();
                    rsx! {
                        div { class: "shrink-0 px-4 py-2 bg-blue/12 border-b border-blue/40 flex items-center justify-between gap-3",
                            span { class: "text-fg-strong",
                                "Place "
                                strong { "{aname}" }
                                " under "
                                strong { "{pname}" }
                                "?"
                            }
                            div { class: "flex items-center gap-2",
                                button {
                                    r#type: "button",
                                    class: "h-6 px-3 rounded-md bg-blue text-accent-ink font-semibold text-[11.5px] cursor-pointer",
                                    onclick: move |_| {
                                        let id = aid_go.clone();
                                        let target = np_go.clone();
                                        pending_parent.set(None);
                                        spawn(async move {
                                            match hierarchy_api::reparent_agent(&id, &target).await {
                                                Ok(_) => {
                                                    status_msg.set(Some("Parent updated.".into()));
                                                    on_reload.call(());
                                                    roll_ui.bump_refresh();
                                                }
                                                Err(e) => error_msg.set(Some(e.message)),
                                            }
                                        });
                                    },
                                    "Confirm"
                                }
                                button {
                                    r#type: "button",
                                    class: "h-6 px-2.5 rounded-md border border-line2 bg-panel text-fg text-[11.5px] cursor-pointer",
                                    onclick: move |_| pending_parent.set(None),
                                    "Cancel"
                                }
                            }
                        }
                    }
                }
            }

            // Toolbar: Filter pills (All | Supervisors | Unplaced) + Group by supervisor + Search + New Agent
            div { class: "shrink-0 px-4 py-2.5 border-b border-line bg-panel/40 flex flex-wrap items-center gap-2",
                div { class: "inline-flex items-center gap-1 p-0.5 rounded-lg bg-bg border border-line2",
                    button {
                        r#type: "button",
                        class: if fmode == "all" {
                            "h-6 px-2.5 rounded-[5px] bg-blue/20 text-fg-strong font-semibold text-[11.5px] cursor-pointer"
                        } else {
                            "h-6 px-2.5 rounded-[5px] text-muted hover:text-fg text-[11.5px] cursor-pointer"
                        },
                        onclick: move |_| filter_mode.set("all"),
                        "All ({active.len()})"
                    }
                    button {
                        r#type: "button",
                        class: if fmode == "supervisors" {
                            "h-6 px-2.5 rounded-[5px] bg-blue/20 text-fg-strong font-semibold text-[11.5px] cursor-pointer"
                        } else {
                            "h-6 px-2.5 rounded-[5px] text-muted hover:text-fg text-[11.5px] cursor-pointer"
                        },
                        onclick: move |_| filter_mode.set("supervisors"),
                        "Supervisors ({sup_count})"
                    }
                    button {
                        r#type: "button",
                        class: if fmode == "unplaced" {
                            "h-6 px-2.5 rounded-[5px] bg-blue/20 text-fg-strong font-semibold text-[11.5px] cursor-pointer"
                        } else {
                            "h-6 px-2.5 rounded-[5px] text-muted hover:text-fg text-[11.5px] cursor-pointer"
                        },
                        onclick: move |_| filter_mode.set("unplaced"),
                        "Unplaced ({unplaced_count})"
                    }
                }
                label { class: "inline-flex items-center gap-1.5 text-[11.5px] text-muted cursor-pointer select-none px-1",
                    input {
                        r#type: "checkbox",
                        checked: group_by_sup(),
                        onchange: move |e| group_by_sup.set(e.checked()),
                    }
                    span { "Group by supervisor" }
                }
                input {
                    r#type: "text",
                    class: "ml-auto h-7 w-[220px] px-2.5 rounded-lg border border-line2 bg-bg text-fg text-[12px] outline-none focus:border-blue",
                    placeholder: "Filter agents, role, folder…",
                    value: "{search}",
                    oninput: move |e| search.set(e.value()),
                }
                if unified_on || rethink_on {
                    button {
                        r#type: "button",
                        class: "roster-register-chat-btn h-7 px-2.5 rounded-lg border border-line2 bg-bg text-fg font-medium text-[11.5px] cursor-pointer hover:border-blue hover:text-blue",
                        title: "Register an existing live or shut-down Pioneer chat as a Registered Agent",
                        onclick: move |_| roll_ui.open_roster_modal(RosterModalKind::RegisterChat),
                        "+ Register Chat"
                    }
                }
                button {
                    r#type: "button",
                    class: "h-7 px-2.5 rounded-lg border border-line2 bg-bg text-fg font-medium text-[11.5px] cursor-pointer hover:border-blue",
                    onclick: move |_| roll_ui.open_roster_modal(RosterModalKind::RollFromHarness),
                    "Roll from Harness"
                }
                button {
                    r#type: "button",
                    class: "h-7 px-2.5 rounded-lg bg-blue text-accent-ink font-semibold text-[12px] cursor-pointer hover:brightness-110",
                    onclick: move |_| roll_ui.open_roster_modal(RosterModalKind::Create),
                    "+ New Agent"
                }
            }

            // Hierarchy-aware List Rows with Fixed 3-Column Aligned Action Rail
            div { class: "flex-1 overflow-y-auto px-4 py-3 flex flex-col gap-3",
                if active.is_empty() {
                    div { class: "py-10 text-center text-muted", "No registered agents yet." }
                } else {
                    for (group_title, rows) in grouped_rows {
                        div { key: "{group_title}", class: "flex flex-col gap-1",
                            if !group_title.is_empty() {
                                div { class: "px-2 pt-1 pb-0.5 text-[10.5px] font-semibold uppercase tracking-wide text-faint",
                                    "{group_title} ({rows.len()})"
                                }
                            }
                            for ag in rows {
                                {
                                    let is_unplaced = ag.reports_to.is_unplaced();
                                    let is_sup = ag.is_primary || ag.direct_report_count > 0 || ag.reports_to.is_owner();
                                    let parent_info = parent_name_of(&ag.reports_to);
                                    let dot_cls = if ag.active_session_id.is_none() {
                                        "size-2 rounded-full bg-muted shrink-0"
                                    } else if ag.is_running {
                                        "size-2 rounded-full bg-green shrink-0"
                                    } else {
                                        "size-2 rounded-full bg-blue shrink-0"
                                    };
                                    let aid_tm = ag.agent_id.clone();
                                    let aid_tree = ag.agent_id.clone();
                                    let aid_ctx = ag.agent_id.clone();
                                    let sid_open = ag.active_session_id.clone();
                                    let aid_set = ag.agent_id.clone();
                                    let name_set = privacy.text(&ag.name);
                                    let eligible_parents: Vec<HierarchyAgentDto> = active
                                        .iter()
                                        .filter(|p| p.agent_id != ag.agent_id && p.is_private == ag.is_private)
                                        .cloned()
                                        .collect();
                                    let parents_lookup = eligible_parents.clone();
                                    rsx! {
                                        div {
                                            key: "{ag.agent_id}",
                                            class: if ag.is_primary {
                                                "hierarchy-list-row px-3 py-2 rounded-xl border border-purple/45 bg-panel/90 grid grid-cols-[minmax(0,1fr)_272px] items-center gap-3"
                                            } else {
                                                "hierarchy-list-row px-3 py-2 rounded-xl border border-line bg-panel/60 hover:border-line2 grid grid-cols-[minmax(0,1fr)_272px] items-center gap-3"
                                            },
                                            "data-agent-id": "{ag.agent_id}",
                                            "data-primary": if ag.is_primary { "yes" } else { "no" },
                                            oncontextmenu: move |e: MouseEvent| {
                                                if rethink_on {
                                                    if let Some(cb) = on_row_context_menu {
                                                        e.prevent_default();
                                                        e.stop_propagation();
                                                        let c = e.client_coordinates();
                                                        cb.call((aid_ctx.clone(), c.x, c.y));
                                                    }
                                                }
                                            },

                                            // Left identity + hierarchy metadata
                                            div { class: "min-w-0 flex flex-col gap-0.5",
                                                div { class: "flex items-center gap-2 flex-wrap",
                                                    span { class: "{dot_cls}" }
                                                    span { class: "font-semibold text-[13px] text-fg-strong truncate", "{privacy.text(&ag.name)}" }
                                                    if ag.is_primary {
                                                        span { class: "px-1.5 py-0.5 rounded bg-purple/20 text-purple text-[9.5px] font-bold tracking-wide", "DIGITAL TWIN" }
                                                    }
                                                    if ag.direct_report_count > 0 {
                                                        span { class: "px-1.5 py-0.5 rounded bg-blue/15 text-blue text-[10.5px] font-semibold tabular-nums", "{ag.direct_report_count} direct" }
                                                    }
                                                    if is_unplaced {
                                                        span { class: "px-1.5 py-0.5 rounded bg-raised text-muted text-[10.5px]", "Unplaced" }
                                                    }
                                                    if ag.wider_than_parent {
                                                        span { class: "px-1.5 py-0.5 rounded bg-yellow/15 text-yellow text-[10.5px] font-medium", "Wider than parent" }
                                                    }
                                                }
                                                div { class: "flex items-center gap-2 text-[11px] text-muted flex-wrap pl-4",
                                                    span { "{ag.role.as_deref().unwrap_or(\"Agent\")}" }
                                                    if let Some(ref p) = ag.default_provider {
                                                        span { "·" }
                                                        span { class: "font-mono text-[10.5px]", "{p}" }
                                                    }
                                                    if let Some(ref f) = ag.folder {
                                                        span { "·" }
                                                        span { class: "font-mono text-[10.5px]", "{short_folder_name(f)}" }
                                                    }
                                                    if let Some((pname, pid_opt)) = parent_info {
                                                        span { "·" }
                                                        if let Some(pid) = pid_opt {
                                                            button {
                                                                r#type: "button",
                                                                class: "text-blue hover:underline cursor-pointer",
                                                                onclick: move |_| on_jump_tree.call(pid.clone()),
                                                                "Reports to {pname}"
                                                            }
                                                        } else {
                                                            span { class: "text-fg-dim", "Reports to {pname}" }
                                                        }
                                                    }
                                                }
                                            }

                                            // Fixed 3-Column Aligned Vertical Action Rail
                                            div { class: "grid grid-cols-[106px_86px_64px] items-center gap-2 shrink-0",
                                                // Col 1: Team Mgmt / Set parent / empty placeholder
                                                div { class: "flex justify-end",
                                                    if is_sup {
                                                        button {
                                                            r#type: "button",
                                                            class: "w-full h-7 px-2 rounded-lg border border-blue/50 bg-blue/12 text-blue font-medium text-[11px] cursor-pointer hover:bg-blue/20 truncate",
                                                            onclick: move |_| on_open_team_mgmt.call(aid_tm.clone()),
                                                            "✦ Team Mgmt"
                                                        }
                                                    } else if is_unplaced {
                                                        select {
                                                            class: "w-full h-7 rounded-lg border border-line2 bg-bg px-1.5 text-[11px] text-fg outline-none focus:border-blue",
                                                            value: "",
                                                            onchange: move |e| {
                                                                let v = e.value();
                                                                if v == "__owner__" {
                                                                    pending_parent.set(Some((
                                                                        aid_set.clone(),
                                                                        name_set.clone(),
                                                                        ReportsToDto::Owner,
                                                                        "Owner (You)".to_owned(),
                                                                    )));
                                                                } else if !v.is_empty() {
                                                                    let p_label = parents_lookup
                                                                        .iter()
                                                                        .find(|p| p.agent_id == v)
                                                                        .map(|p| p.name.clone())
                                                                        .unwrap_or_else(|| v.clone());
                                                                    pending_parent.set(Some((
                                                                        aid_set.clone(),
                                                                        name_set.clone(),
                                                                        ReportsToDto::Agent { agent_id: v },
                                                                        p_label,
                                                                    )));
                                                                }
                                                            },
                                                            option { value: "", "Set parent…" }
                                                            option { value: "__owner__", "Owner (You)" }
                                                            for p in eligible_parents.iter() {
                                                                option { key: "{p.agent_id}", value: "{p.agent_id}", "{privacy.text(&p.name)}" }
                                                            }
                                                        }
                                                    }
                                                }
                                                // Col 2: Open chat
                                                div {
                                                    if let Some(sid) = sid_open {
                                                        button {
                                                            r#type: "button",
                                                            class: "w-full h-7 px-2 rounded-lg border border-line2 bg-bg text-fg text-[11px] cursor-pointer hover:border-blue",
                                                            onclick: move |_| on_open_chat.call(sid.clone()),
                                                            "Open chat"
                                                        }
                                                    } else {
                                                        button {
                                                            r#type: "button",
                                                            class: "w-full h-7 px-2 rounded-lg border border-line bg-bg/40 text-faint text-[11px] cursor-not-allowed",
                                                            disabled: true,
                                                            "Unstarted"
                                                        }
                                                    }
                                                }
                                                // Col 3: Tree
                                                div {
                                                    button {
                                                        r#type: "button",
                                                        class: if is_unplaced {
                                                            "w-full h-7 px-2 rounded-lg border border-line bg-bg/40 text-faint text-[11px] cursor-not-allowed"
                                                        } else {
                                                            "w-full h-7 px-2 rounded-lg border border-line2 bg-bg text-fg text-[11px] cursor-pointer hover:border-blue"
                                                        },
                                                        disabled: is_unplaced,
                                                        onclick: move |_| on_jump_tree.call(aid_tree.clone()),
                                                        "Tree ↗"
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
