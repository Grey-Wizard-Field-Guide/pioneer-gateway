//! High-density folder-grouped Agent Roster view (50-agent studio directory scale, `1440x900`).
//!
//! Groups Registered Agents under collapsible workspace folders in compact single-line rows
//! (fitting 20+ agents on one screen), paired with a tight detail pane (Role badge, 1-line
//! metadata strip, Core Mission, Standing Rules, compact Session Pedigree Timeline) and Full CRUD.

use std::collections::{BTreeMap, BTreeSet};

use agent_client_protocol_schema::v1::SessionId;
use dioxus::prelude::*;
use serde_json::{Value, json};

use crate::components::{AgentIcon, PaneCtx};
use crate::features::display_host::{clear_feature_pane_status, set_feature_pane_status};
use crate::model::ChatIntent;

use super::RollUiCtx;
use super::api::{
    self, AgentRecordDto, LegacyMailboxDto, MailboxHistoryDto, MailboxSummaryDto,
    MailboxesStraysDto, ProviderDto, SessionSummaryDto, agent_hidden, format_imported_origin,
    provider_kind_from, short_folder_name,
};
use super::harness_modal::RollFromHarnessModal;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RosterModalKind {
    Create,
    Edit(AgentRecordDto),
    Retire(AgentRecordDto),
    Delete(AgentRecordDto),
    Attach(AgentRecordDto),
    MigrateLegacy,
    RollFromHarness,
    MergeMailboxes(AgentRecordDto),
    UnlinkAlias(AgentRecordDto, String),
    RegisterChat,
}

#[component]
pub fn AgentsRosterView(#[props(default)] pane: String) -> Element {
    let pctx = use_context::<PaneCtx>();
    let mut roll_ui = use_context::<RollUiCtx>();
    let open_ctx_opt = try_use_context::<crate::components::open_box::OpenCtx>();
    let rethink_on = open_ctx_opt
        .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::CONTEXT_MENU_RETHINK));
    let unified_on = open_ctx_opt
        .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::UNIFIED_AGENT_IDENTITY));
    let privacy_on = crate::safeshare::on();
    let privacy = crate::features::privacy_hooks();

    let mut agents = use_signal(Vec::<AgentRecordDto>::new);
    let mut mailboxes = use_signal(Vec::<MailboxSummaryDto>::new);
    let mut providers = use_signal(Vec::<ProviderDto>::new);
    let mut legacy = use_signal(Vec::<LegacyMailboxDto>::new);
    let mut strays = use_signal(MailboxesStraysDto::default);
    let mut roster_tab = use_signal(|| "agents");
    let mut selected_stray = use_signal(|| Option::<(String, String)>::None);
    let mut adopt_confirm_open = use_signal(|| false);
    let mut stray_action_msg = use_signal(|| Option::<String>::None);
    let mut stray_busy = use_signal(|| false);
    let mut history_open = use_signal(|| false);
    let mut history_data = use_signal(|| Option::<MailboxHistoryDto>::None);
    let mut history_for_agent = use_signal(|| Option::<String>::None);
    let mut history_loading = use_signal(|| false);
    let mut legacy_drawer_open = use_signal(|| false);
    let mut legacy_dismissed = use_signal(|| false);
    let mut search = use_signal(String::new);
    let mut show_retired = use_signal(|| false);
    let mut collapsed_folders = use_signal(BTreeSet::<String>::new);
    let mut selected_id = roll_ui.roster_selected_id;
    let mut show_all_sessions = use_signal(|| false);
    let mut more_menu_open = use_signal(|| false);
    let mut row_ctx_menu = use_signal(|| Option::<(AgentRecordDto, f64, f64)>::None);
    let mut error_msg = use_signal(|| Option::<String>::None);
    let mut proposal_status_msg = use_signal(|| Option::<String>::None);
    let mut proposals_open = use_signal(|| false);
    let mut loading = use_signal(|| true);
    let mut view_mode = use_signal(|| "list"); // "list" | "tree" | "mailboxes"
    let mut hierarchy_snap = use_signal(super::hierarchy_api::HierarchySnapshotDto::default);
    let mut pending_primary_pick = use_signal(|| Option::<Option<super::hierarchy_api::HierarchyAgentDto>>::None);
    let mut tree_focus_agent = use_signal(|| Option::<String>::None);
    let mut tree_open_tm = use_signal(|| Option::<String>::None);
    let teams_preview_on = open_ctx_opt
        .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::AGENT_TEAMS_PREVIEW));

    let reload_hierarchy = move || {
        let active = open_ctx_opt
            .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::AGENT_TEAMS_PREVIEW));
        if !active {
            return;
        }
        spawn(async move {
            match super::hierarchy_api::fetch_hierarchy_snapshot().await {
                Ok(snap) => {
                    hierarchy_snap.set(snap);
                    error_msg.set(None);
                }
                Err(e) => {
                    error_msg.set(Some(e.message));
                }
            }
        });
    };

    let reload = move || {
        spawn(async move {
            loading.set(true);
            let win_payload = json!({ "window": crate::link::window_id() });
            match api::post_feature(wire::devflags::ROLL_AGENT_PREVIEW, "agents_list", &win_payload).await {
                Ok(v) => {
                    let list: Vec<AgentRecordDto> =
                        serde_json::from_value(v["agents"].clone()).unwrap_or_default();
                    let sess: Vec<SessionSummaryDto> =
                        serde_json::from_value(v["sessions"].clone()).unwrap_or_default();
                    let mbs: Vec<MailboxSummaryDto> =
                        serde_json::from_value(v["mailboxes"].clone()).unwrap_or_default();
                    let provs: Vec<ProviderDto> =
                        serde_json::from_value(v["providers"].clone()).unwrap_or_default();
                    let cur_sel = selected_id.peek().clone();
                    if cur_sel
                        .as_deref()
                        .is_none_or(|id| !list.iter().any(|a| a.agent_id == id))
                    {
                        let first = list
                            .iter()
                            .find(|a| a.status != "retired")
                            .or_else(|| list.first())
                            .map(|a| a.agent_id.clone());
                        selected_id.set(first);
                    }
                    let stale_set: std::collections::HashSet<String> = list
                        .iter()
                        .filter(|a| a.instructions_stale)
                        .filter_map(|a| a.active_session_id.clone())
                        .collect();
                    roll_ui.stale_sessions.set(stale_set);
                    agents.set(list);
                    roll_ui.roster_sessions.set(sess);
                    roll_ui.roster_providers.set(provs.clone());
                    mailboxes.set(mbs);
                    providers.set(provs);
                    error_msg.set(None);
                }
                Err(e) => {
                    error_msg.set(Some(e.message));
                }
            }
            if let Ok(lv) = api::post_feature(
                wire::devflags::ROLL_AGENT_PREVIEW,
                "mailboxes_legacy",
                &win_payload,
            )
            .await
            {
                let items: Vec<LegacyMailboxDto> =
                    serde_json::from_value(lv["legacy"].clone()).unwrap_or_default();
                roll_ui.roster_legacy.set(items.clone());
                legacy.set(items);
            }
            let unified_now = open_ctx_opt
                .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::UNIFIED_AGENT_IDENTITY));
            if unified_now {
                if let Ok(sv) = api::post_feature(
                    wire::devflags::ROLL_AGENT_PREVIEW,
                    "mailboxes_strays",
                    &win_payload,
                )
                .await
                {
                    let parsed: MailboxesStraysDto =
                        serde_json::from_value(sv).unwrap_or_default();
                    strays.set(parsed);
                }
            }
            loading.set(false);
        });
    };

    use_effect(move || {
        let _tick = roll_ui.refresh_tick.read();
        let _live_tick = *super::LIVE_ROSTER_TICK.read();
        let teams_now = open_ctx_opt
            .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::AGENT_TEAMS_PREVIEW));
        let _unified_now = open_ctx_opt
            .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::UNIFIED_AGENT_IDENTITY));
        reload();
        if teams_now {
            reload_hierarchy();
        } else {
            hierarchy_snap.set(super::hierarchy_api::HierarchySnapshotDto::default());
        }
    });

    {
        let pane_drop = pane.clone();
        use_drop(move || {
            if !pane_drop.is_empty() {
                clear_feature_pane_status(&pane_drop);
            }
        });
    }

    let all_agents: Vec<AgentRecordDto> = agents
        .read()
        .iter()
        .filter(|a| !agent_hidden(&privacy, a))
        .cloned()
        .collect();
    let q = search.read().trim().to_ascii_lowercase();
    let include_retired = show_retired();

    let filtered: Vec<AgentRecordDto> = all_agents
        .iter()
        .filter(|a| include_retired || a.status != "retired")
        .filter(|a| {
            if q.is_empty() {
                return true;
            }
            let name_m = privacy.text(&a.name).to_ascii_lowercase();
            let role_m = a.role.as_deref().map(|r| privacy.text(r)).unwrap_or_default().to_ascii_lowercase();
            let mb_m = a.mailbox.as_deref().map(|m| privacy.text(m)).unwrap_or_default().to_ascii_lowercase();
            let folder_m = a
                .folder
                .as_deref()
                .map(|f| privacy.folder_name(f, &short_folder_name(f)))
                .unwrap_or_default()
                .to_ascii_lowercase();
            name_m.contains(&q) || role_m.contains(&q) || mb_m.contains(&q) || folder_m.contains(&q)
        })
        .cloned()
        .collect();

    // Group by workspace folder cleanly (alphabetical by display folder name).
    let mut grouped: BTreeMap<(String, String), Vec<AgentRecordDto>> = BTreeMap::new();
    for a in &filtered {
        let full = a.folder.clone().unwrap_or_else(|| "Unassigned".to_owned());
        let label = if full == "Unassigned" {
            full.clone()
        } else {
            privacy.folder_name(&full, &short_folder_name(&full))
        };
        grouped.entry((label, full)).or_default().push(a.clone());
    }

    let selected = selected_id()
        .and_then(|id| all_agents.iter().find(|a| a.agent_id == id).cloned())
        .or_else(|| filtered.first().cloned());

    let legacy_list: Vec<LegacyMailboxDto> = legacy
        .read()
        .iter()
        .filter(|item| {
            if privacy_on && item.folder.is_none() {
                return false;
            }
            !privacy.is_hidden(Some(item.chat.as_str()), item.folder.as_deref().unwrap_or(""))
        })
        .cloned()
        .collect();
    let all_mailboxes: Vec<MailboxSummaryDto> = mailboxes.read().clone();
    let all_providers = providers.read().clone();
    let active_count = all_agents.iter().filter(|a| a.status != "retired").count();
    let retired_count = all_agents.len().saturating_sub(active_count);

    if !pane.is_empty() {
        let suffix = if active_count == 1 {
            "1 active".to_owned()
        } else {
            format!("{active_count} active")
        };
        set_feature_pane_status(&pane, &suffix, "Registered Agents");
    }

    let open_chat_beside = {
        let ws = pctx.ws;
        let on_intent = pctx.on_intent;
        move |sid: String| {
            let already_open = {
                let w = ws.read();
                crate::components::shown_active(
                    &w,
                    crate::safeshare::project_absent_now,
                )
                .map(|i| &w.tabs[i])
                .is_some_and(|tab| {
                        crate::workspace::panes(tab)
                            .into_iter()
                            .any(|(_, s)| s.as_deref() == Some(sid.as_str()))
                    })
            };
            if already_open {
                on_intent.call(ChatIntent::Open {
                    session_id: SessionId::new(sid),
                });
            } else {
                on_intent.call(ChatIntent::OpenIn {
                    session_id: SessionId::new(sid),
                    dir: Some(wire::SplitDir::Row),
                });
            }
        }
    };

    rsx! {
        div {
            class: "agents-roster-view @container flex-1 flex flex-col min-h-0 min-w-0 bg-bg text-fg",
            "data-proto-roll-agent-preview": "roster",
            // Compact legacy mailbox adoption strip (dismissible)
            if !legacy_list.is_empty() && !legacy_dismissed() {
                div {
                    class: "roster-migration-strip shrink-0 flex items-center justify-between gap-3 px-4 py-2 border-b border-line bg-blue/10 text-[12px]",
                    "data-legacy-count": "{legacy_list.len()}",
                    div { class: "flex items-center gap-2 min-w-0",
                        span { class: "size-2 rounded-full bg-blue shrink-0" }
                        span { class: "text-fg-strong font-medium truncate",
                            "{legacy_list.len()} existing mailbox(es) ready to assign to Registered Agents"
                        }
                    }
                    div { class: "flex items-center gap-2 shrink-0",
                        button {
                            r#type: "button",
                            class: "roster-review-assign-btn h-6 px-2.5 rounded-[6px] bg-blue text-accent-ink font-semibold text-[11.5px] cursor-pointer hover:brightness-110",
                            onclick: move |_| roll_ui.open_roster_modal(RosterModalKind::MigrateLegacy),
                            "Review & assign"
                        }
                        button {
                            r#type: "button",
                            class: "h-6 px-1.5 rounded text-muted hover:text-fg text-[12px] cursor-pointer",
                            title: "Dismiss",
                            onclick: move |_| legacy_dismissed.set(true),
                            "×"
                        }
                    }
                }
            }
            if let Some(err) = error_msg() {
                div { class: "shrink-0 px-4 py-2 bg-red/15 border-b border-red/40 text-red text-[12px] flex items-center justify-between",
                    span { "{api::mask_error(&privacy, &err)}" }
                    button { r#type: "button", class: "cursor-pointer px-1", onclick: move |_| error_msg.set(None), "×" }
                }
            }
            if let Some(ok) = proposal_status_msg() {
                div { class: "shrink-0 px-4 py-2 bg-green/12 border-b border-green/35 text-green text-[12px] flex items-center justify-between",
                    span { "{ok}" }
                    button { r#type: "button", class: "cursor-pointer px-1", onclick: move |_| proposal_status_msg.set(None), "×" }
                }
            }

            if teams_preview_on {
                {
                    let hsnap = hierarchy_snap.read().clone();
                    let cur_primary_id = hsnap.primary_agent_id.clone().unwrap_or_default();
                    let pending_proposals_count = hsnap.total_pending_proposals();
                    let has_gate_warning = hsnap.roster_proposals.iter().any(|p| {
                        p.card_view.risk.alters_review_gates
                            || !p.card_view.review_gate_warnings.is_empty()
                    });
                    let eligible_primaries: Vec<super::hierarchy_api::HierarchyAgentDto> = hsnap
                        .agents
                        .iter()
                        .filter(|a| a.status != "retired" && !a.is_private)
                        .cloned()
                        .collect();
                    let eligible_lookup = eligible_primaries.clone();
                    rsx! {
                        div {
                            class: "roster-mode-bar shrink-0 min-h-10 px-3 py-1.5 border-b border-line bg-panel/60 flex flex-wrap items-center justify-between gap-2 text-[12px]",
                            // Segmented List | Tree | Mailboxes tabs + Pending Proposals review pill
                            div { class: "flex items-center gap-2 flex-wrap",
                                div { class: "inline-flex items-center gap-1 p-0.5 rounded-[7px] bg-bg border border-line2",
                                    button {
                                        r#type: "button",
                                        class: if view_mode() == "list" {
                                            "roster-mode-list-btn h-6 px-2.5 rounded-[5px] bg-blue/20 text-fg-strong font-semibold cursor-pointer"
                                        } else {
                                            "roster-mode-list-btn h-6 px-2.5 rounded-[5px] text-muted hover:text-fg font-medium cursor-pointer"
                                        },
                                        onclick: move |_| view_mode.set("list"),
                                        "List ({active_count})"
                                    }
                                    button {
                                        r#type: "button",
                                        class: if view_mode() == "tree" {
                                            "roster-mode-tree-btn h-6 px-2.5 rounded-[5px] bg-blue/20 text-fg-strong font-semibold cursor-pointer"
                                        } else {
                                            "roster-mode-tree-btn h-6 px-2.5 rounded-[5px] text-muted hover:text-fg font-medium cursor-pointer"
                                        },
                                        onclick: move |_| view_mode.set("tree"),
                                        "Tree"
                                    }
                                    button {
                                        r#type: "button",
                                        class: if view_mode() == "mailboxes" {
                                            "roster-mode-mailboxes-btn h-6 px-2.5 rounded-[5px] bg-blue/20 text-fg-strong font-semibold cursor-pointer"
                                        } else {
                                            "roster-mode-mailboxes-btn h-6 px-2.5 rounded-[5px] text-muted hover:text-fg font-medium cursor-pointer"
                                        },
                                        onclick: move |_| view_mode.set("mailboxes"),
                                        "Mailboxes"
                                    }
                                }
                                if pending_proposals_count > 0 {
                                    button {
                                        r#type: "button",
                                        class: if has_gate_warning {
                                            "roster-proposals-pill h-7 px-3 rounded-full border border-red/60 bg-red/15 text-red font-semibold text-[11.5px] cursor-pointer hover:bg-red/25 flex items-center gap-1.5"
                                        } else {
                                            "roster-proposals-pill h-7 px-3 rounded-full border border-yellow/60 bg-yellow/15 text-yellow font-semibold text-[11.5px] cursor-pointer hover:bg-yellow/25 flex items-center gap-1.5"
                                        },
                                        "data-pending-count": "{pending_proposals_count}",
                                        onclick: move |_| proposals_open.set(true),
                                        span {
                                            class: if has_gate_warning {
                                                "size-2 rounded-full bg-red shrink-0"
                                            } else {
                                                "size-2 rounded-full bg-yellow shrink-0"
                                            },
                                        }
                                        span {
                                            if pending_proposals_count == 1 {
                                                "1 pending proposal"
                                            } else {
                                                "{pending_proposals_count} pending proposals"
                                            }
                                        }
                                    }
                                }
                            }
                            // Mandatory Primary Agent (Digital Twin) Header Picker (visible on both List and Tree)
                            div { class: "roster-primary-picker flex items-center gap-2",
                                span { class: "text-[11px] font-medium text-muted", "Primary Agent (Digital Twin):" }
                                select {
                                    class: "hierarchy-primary-select h-7 max-w-[240px] rounded-lg border border-purple/45 bg-bg px-2 text-[12px] text-fg-strong outline-none focus:border-purple",
                                    value: "{cur_primary_id}",
                                    onchange: move |e| {
                                        let v = e.value();
                                        if v.is_empty() {
                                            pending_primary_pick.set(Some(None));
                                        } else if let Some(ag) = eligible_lookup.iter().find(|a| a.agent_id == v) {
                                            pending_primary_pick.set(Some(Some(ag.clone())));
                                        }
                                    },
                                    option { value: "", "Choose your Primary Agent…" }
                                    for ep in eligible_primaries.iter() {
                                        option {
                                            key: "{ep.agent_id}",
                                            value: "{ep.agent_id}",
                                            "{privacy.text(&ep.name)}"
                                        }
                                    }
                                }
                            }
                        }
                        // Explicit Primary Agent Confirmation Bar (always displays Agent ID + Harness + Folder)
                        if let Some(pick_opt) = pending_primary_pick() {
                            div { class: "hierarchy-primary-confirm shrink-0 px-4 py-2.5 bg-purple/10 border-b border-purple/40 flex flex-wrap items-center justify-between gap-3 text-[12px]",
                                if let Some(ref ag) = pick_opt {
                                    div { class: "flex flex-wrap items-center gap-2 text-fg-strong",
                                        span { "Set Primary Agent to " strong { "{privacy.text(&ag.name)}" } }
                                        span { class: "font-mono text-[11px] px-1.5 py-0.5 rounded bg-bg border border-line2", "{ag.agent_id}" }
                                        span { class: "font-mono text-[11px] text-muted", "harness: {ag.default_provider.as_deref().unwrap_or(\"—\")}" }
                                        span { class: "font-mono text-[11px] text-muted", "folder: {ag.folder.as_deref().map(short_folder_name).unwrap_or_else(|| \"—\".into())}" }
                                    }
                                } else {
                                    span { class: "text-fg-strong", "Clear your designated Primary Agent (Digital Twin)?" }
                                }
                                div { class: "flex items-center gap-2 shrink-0",
                                    button {
                                        r#type: "button",
                                        class: "h-7 px-3 rounded-lg bg-purple text-bg font-semibold text-[11.5px] cursor-pointer hover:brightness-110",
                                        onclick: move |_| {
                                            let next_id = pick_opt.as_ref().map(|a| a.agent_id.clone());
                                            pending_primary_pick.set(None);
                                            spawn(async move {
                                                match super::hierarchy_api::set_primary_agent(next_id.as_deref()).await {
                                                    Ok(_) => {
                                                        reload_hierarchy();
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
                                        class: "h-7 px-2.5 rounded-lg border border-line2 bg-panel text-fg text-[11.5px] cursor-pointer",
                                        onclick: move |_| pending_primary_pick.set(None),
                                        "Cancel"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if teams_preview_on && view_mode() == "tree" {
                super::hierarchy_tree::HierarchyTreeView {
                    snapshot: hierarchy_snap,
                    on_reload: move |_| reload_hierarchy(),
                    on_open_chat: move |sid: String| open_chat_beside(sid),
                    on_open_proposals: move |_| proposals_open.set(true),
                    initial_focus_agent: tree_focus_agent,
                    initial_open_team_mgmt: tree_open_tm,
                }
            } else if teams_preview_on && view_mode() == "list" {
                super::hierarchy_list::HierarchyListView {
                    snapshot: hierarchy_snap,
                    on_reload: move |_| reload_hierarchy(),
                    on_open_chat: move |sid: String| open_chat_beside(sid),
                    on_jump_tree: move |aid: String| {
                        tree_focus_agent.set(Some(aid));
                        view_mode.set("tree");
                    },
                    on_open_team_mgmt: move |aid: String| {
                        tree_open_tm.set(Some(aid));
                        view_mode.set("tree");
                    },
                    on_row_context_menu: move |(aid, cx, cy): (String, f64, f64)| {
                        if rethink_on {
                            if let Some(ag) = agents.read().iter().find(|a| a.agent_id == aid).cloned() {
                                selected_id.set(Some(ag.agent_id.clone()));
                                row_ctx_menu.set(Some((ag, cx, cy)));
                            }
                        }
                    },
                }
            } else {
            div { class: "flex-1 flex flex-col @[620px]:flex-row min-h-0 min-w-0",
                // Left high-density collapsible folder directory (Agent-first)
                div { class: "roster-directory max-h-[42%] @[620px]:max-h-none @[620px]:w-[250px] @[820px]:w-[320px] @[1040px]:w-[360px] shrink-0 border-b @[620px]:border-b-0 @[620px]:border-r border-line bg-panel/40 flex flex-col min-h-0",
                    if unified_on {
                        {
                            let stray_count = strays.read().total_strays;
                            let on_agents = roster_tab() == "agents";
                            rsx! {
                                div { class: "roster-tab-switcher shrink-0 px-2.5 pt-2 pb-1.5 border-b border-line flex items-center gap-1",
                                    button {
                                        r#type: "button",
                                        class: if on_agents {
                                            "flex-1 h-7 rounded-[7px] bg-blue/20 text-fg-strong font-semibold text-[11.5px] border border-blue/40 cursor-pointer"
                                        } else {
                                            "flex-1 h-7 rounded-[7px] bg-bg text-muted hover:text-fg text-[11.5px] border border-line2 cursor-pointer"
                                        },
                                        onclick: move |_| roster_tab.set("agents"),
                                        "Agents ({active_count})"
                                    }
                                    button {
                                        r#type: "button",
                                        class: if !on_agents {
                                            "roster-mailboxes-tab-btn flex-1 h-7 rounded-[7px] bg-blue/20 text-fg-strong font-semibold text-[11.5px] border border-blue/40 cursor-pointer"
                                        } else {
                                            "roster-mailboxes-tab-btn flex-1 h-7 rounded-[7px] bg-bg text-muted hover:text-fg text-[11.5px] border border-line2 cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            roster_tab.set("mailboxes");
                                            adopt_confirm_open.set(false);
                                            stray_action_msg.set(None);
                                        },
                                        if stray_count > 0 {
                                            "Mailboxes ({stray_count} strays)"
                                        } else {
                                            "Mailboxes"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if !unified_on || roster_tab() == "agents" {
                    // Directory toolbar
                    div { class: "shrink-0 p-2.5 border-b border-line flex flex-wrap items-center gap-1.5",
                        input {
                            r#type: "text",
                            class: "roster-search h-7 flex-1 min-w-[110px] px-2.5 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] outline-none focus:border-blue",
                            placeholder: "Filter {active_count} agents, @mailbox, folder…",
                            value: "{search}",
                            oninput: move |e| search.set(e.value()),
                        }
                        if unified_on {
                            button {
                                r#type: "button",
                                class: "roster-register-chat-btn h-7 shrink-0 px-2 rounded-[7px] border border-line2 bg-bg text-fg font-medium text-[11.5px] cursor-pointer hover:border-blue hover:text-blue",
                                title: "Register an existing live or shut-down Pioneer chat as a Registered Agent",
                                onclick: move |_| roll_ui.open_roster_modal(RosterModalKind::RegisterChat),
                                "+ Register Chat"
                            }
                        }
                        button {
                            r#type: "button",
                            class: "roster-roll-harness-btn h-7 shrink-0 px-2 rounded-[7px] border border-line2 bg-bg text-fg font-medium text-[11.5px] cursor-pointer hover:border-blue hover:text-blue",
                            title: "Import an external CLI conversation into a Pioneer Agent",
                            onclick: move |_| roll_ui.open_roster_modal(RosterModalKind::RollFromHarness),
                            "Roll from Harness"
                        }
                        button {
                            r#type: "button",
                            class: "roster-new-agent-btn h-7 shrink-0 px-2.5 rounded-[7px] bg-blue text-accent-ink font-semibold text-[12px] cursor-pointer hover:brightness-110",
                            onclick: move |_| roll_ui.open_roster_modal(RosterModalKind::Create),
                            "+ New Agent"
                        }
                    }
                    if retired_count > 0 {
                        div { class: "shrink-0 px-3 py-1 border-b border-line/60 flex items-center justify-between text-[11px] text-muted",
                            span { "{active_count} active · {retired_count} retired" }
                            button {
                                r#type: "button",
                                class: "text-blue hover:underline cursor-pointer",
                                onclick: move |_| show_retired.toggle(),
                                if include_retired { "Hide retired" } else { "Show retired" }
                            }
                        }
                    }
                    // Compact single-line folder-grouped agent rows
                    div { class: "roster-list flex-1 overflow-y-auto py-1",
                        if loading() && all_agents.is_empty() {
                            div { class: "px-3 py-4 text-[12px] text-muted", "Loading agents…" }
                        } else if grouped.is_empty() {
                            div { class: "px-4 py-6 text-center text-[12px] text-muted flex flex-col items-center gap-2",
                                div { "No registered agents yet." }
                                button {
                                    r#type: "button",
                                    class: "h-7 px-3 rounded-[7px] border border-line2 bg-bg text-fg hover:border-blue cursor-pointer",
                                    onclick: move |_| roll_ui.open_roster_modal(RosterModalKind::Create),
                                    "+ New Agent"
                                }
                            }
                        } else {
                            for ((folder_label, folder_key), group_agents) in grouped {
                                {
                                    let collapsed = collapsed_folders.read().contains(&folder_key);
                                    let fkey_toggle = folder_key.clone();
                                    let count = group_agents.len();
                                    rsx! {
                                        div { key: "{folder_key}", class: "roster-folder-group mb-0.5", "data-folder": "{folder_label}",
                                            button {
                                                r#type: "button",
                                                class: "roster-folder-header w-full h-[24px] px-2.5 flex items-center gap-1.5 text-left text-[11px] font-semibold uppercase tracking-wide text-faint hover:text-fg hover:bg-raised/40 cursor-pointer",
                                                "data-collapsed": if collapsed { "yes" } else { "no" },
                                                onclick: move |_| {
                                                    let mut set = collapsed_folders.write();
                                                    if set.contains(&fkey_toggle) {
                                                        set.remove(&fkey_toggle);
                                                    } else {
                                                        set.insert(fkey_toggle.clone());
                                                    }
                                                },
                                                span { class: "w-3 text-center text-[10px]", if collapsed { "▸" } else { "▾" } }
                                                span { class: "truncate flex-1", "{folder_label}" }
                                                span { class: "font-mono text-[10.5px] text-faint", "{count}" }
                                            }
                                            if !collapsed {
                                                for ag in group_agents {
                                                    {
                                                        let is_sel = selected.as_ref().is_some_and(|s| s.agent_id == ag.agent_id);
                                                        let is_retired = ag.status == "retired";
                                                        let has_live = ag.active_session_id.is_some() && !is_retired;
                                                        let prov = ag.default_provider.clone().unwrap_or_default();
                                                        let prov_kind = provider_kind_from(&all_providers, &prov);
                                                        let aid_click = ag.agent_id.clone();
                                                        let aid_roll = ag.agent_id.clone();
                                                        let ag_ctx = ag.clone();
                                                        let row_cls = if is_sel {
                                                            "roster-agent-row h-[29px] px-2.5 pl-5 flex items-center gap-1.5 bg-blue/15 text-fg-strong cursor-pointer border-l-2 border-blue text-[12px]"
                                                        } else {
                                                            "roster-agent-row h-[29px] px-2.5 pl-5 flex items-center gap-1.5 text-fg hover:bg-raised/50 cursor-pointer border-l-2 border-transparent text-[12px]"
                                                        };
                                                        let dot_cls = if is_retired {
                                                            "size-[6px] rounded-full bg-faint shrink-0"
                                                        } else if has_live {
                                                            "size-[6px] rounded-full bg-green shrink-0"
                                                        } else {
                                                            "size-[6px] rounded-full bg-muted shrink-0"
                                                        };
                                                        rsx! {
                                                            div {
                                                                key: "{ag.agent_id}",
                                                                class: "{row_cls}",
                                                                "data-agent-id": "{ag.agent_id}",
                                                                "data-selected": if is_sel { "yes" } else { "no" },
                                                                onclick: move |_| {
                                                                    selected_id.set(Some(aid_click.clone()));
                                                                    show_all_sessions.set(false);
                                                                    more_menu_open.set(false);
                                                                },
                                                                oncontextmenu: move |e: MouseEvent| {
                                                                    if rethink_on {
                                                                        e.prevent_default();
                                                                        e.stop_propagation();
                                                                        selected_id.set(Some(ag_ctx.agent_id.clone()));
                                                                        let c = e.client_coordinates();
                                                                        row_ctx_menu.set(Some((ag_ctx.clone(), c.x, c.y)));
                                                                    }
                                                                },
                                                                span { class: "{dot_cls}" }
                                                                span { class: "truncate font-medium min-w-0 flex-1", "{privacy.text(&ag.name)}" }
                                                                if unified_on && ag.instructions_stale && !is_retired {
                                                                    span {
                                                                        class: "roster-row-edited-badge shrink-0 px-1.5 py-0.2 rounded bg-yellow/15 text-yellow text-[10px] font-medium",
                                                                        title: "Rules changed since last Roll",
                                                                        "Edited"
                                                                    }
                                                                }
                                                                if let Some(ref mb) = ag.mailbox {
                                                                    {
                                                                        let alias_cnt = all_mailboxes
                                                                            .iter()
                                                                            .find(|m| m.owner_agent_id.as_deref() == Some(ag.agent_id.as_str()))
                                                                            .map(|m| api::visible_aliases(&privacy, privacy_on, &m.aliases, &m.alias_origin_folder).len())
                                                                            .unwrap_or(0);
                                                                        rsx! {
                                                                            span { class: "text-[11px] text-faint font-mono truncate max-w-[92px]", "@{privacy.text(mb)}" }
                                                                            if alias_cnt > 0 {
                                                                                span { class: "text-[10px] px-1 rounded bg-raised text-muted font-mono shrink-0", "+{alias_cnt}" }
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                                if let Some(k) = prov_kind {
                                                                    span { class: "shrink-0 flex items-center gap-1 text-[11px] text-muted",
                                                                        AgentIcon { kind: k, size: 12 }
                                                                    }
                                                                }
                                                                span { class: "shrink-0 text-[10.5px] font-mono text-faint w-5 text-right", "{ag.sessions.len()}" }
                                                                if is_sel && !is_retired {
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "roster-row-roll-btn shrink-0 h-[20px] px-1.5 rounded bg-blue text-accent-ink text-[10.5px] font-semibold cursor-pointer hover:brightness-110",
                                                                        onclick: move |e| {
                                                                            e.stop_propagation();
                                                                            roll_ui.open_roll_agent(aid_roll.clone());
                                                                        },
                                                                        "Roll"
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
                    // Collapsible legacy / unmerged mailboxes drawer (always below Agents)
                    if !legacy_list.is_empty() {
                        div { class: "roster-legacy-drawer shrink-0 border-t border-line bg-bg/40",
                            button {
                                r#type: "button",
                                class: "roster-legacy-drawer-toggle w-full px-3 py-2 flex items-center justify-between text-[11.5px] font-medium text-muted hover:text-fg cursor-pointer",
                                onclick: move |_| legacy_drawer_open.toggle(),
                                span { "Legacy / unmerged mailboxes ({legacy_list.len()})" }
                                span { class: "text-[10px]", if legacy_drawer_open() { "▾" } else { "▸" } }
                            }
                            if legacy_drawer_open() {
                                {
                                    let active_folders: BTreeSet<String> = all_agents
                                        .iter()
                                        .filter_map(|a| a.folder.clone())
                                        .collect();
                                    let mut in_known: Vec<LegacyMailboxDto> = Vec::new();
                                    let mut in_other: Vec<LegacyMailboxDto> = Vec::new();
                                    for item in &legacy_list {
                                        if item.folder.as_ref().is_some_and(|f| active_folders.contains(f)) {
                                            in_known.push(item.clone());
                                        } else {
                                            in_other.push(item.clone());
                                        }
                                    }
                                    rsx! {
                                        div { class: "max-h-[180px] overflow-y-auto px-2.5 pb-2.5 flex flex-col gap-1.5 text-[11.5px]",
                                            for item in in_known {
                                                div {
                                                    key: "leg-k-{item.name}",
                                                    class: "flex items-center justify-between gap-2 px-2 py-1 rounded bg-panel/70 border border-line/70",
                                                    span { class: "font-mono text-fg truncate", "@{privacy.text(&item.name)}" }
                                                    span { class: "text-[10.5px] text-muted truncate", "{privacy.text(&item.chat_title)}" }
                                                }
                                            }
                                            if !in_other.is_empty() {
                                                div { class: "pt-1 text-[10.5px] font-semibold uppercase tracking-wide text-faint", "Other folders" }
                                                for item in in_other {
                                                    div {
                                                        key: "leg-o-{item.name}",
                                                        class: "flex items-center justify-between gap-2 px-2 py-1 rounded bg-panel/70 border border-line/70",
                                                        span { class: "font-mono text-fg truncate", "@{privacy.text(&item.name)}" }
                                                        span { class: "text-[10.5px] text-muted truncate", "{privacy.text(&item.chat_title)}" }
                                                    }
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "mt-1 self-start text-[11px] text-blue hover:underline cursor-pointer",
                                                onclick: move |_| roll_ui.open_roster_modal(RosterModalKind::MigrateLegacy),
                                                "Review & assign mailboxes…"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    } else {
                        // Mailboxes (Stray & Folder-on-Disk Inspector) left list
                        {
                            let sdata = strays.read().clone();
                            rsx! {
                                div { class: "roster-strays-list flex-1 overflow-y-auto p-2.5 flex flex-col gap-2 text-[12px]",
                                    if sdata.total_strays == 0 {
                                        div { class: "px-3 py-6 text-center text-muted",
                                            "No stray mailboxes or unassigned folders on disk."
                                        }
                                    } else {
                                        if !sdata.unassigned.is_empty() {
                                            div { class: "text-[10.5px] font-semibold uppercase tracking-wide text-faint px-1",
                                                "Unassigned mailboxes ({sdata.unassigned.len()})"
                                            }
                                            for u in sdata.unassigned {
                                                {
                                                    let uname = u.name.clone();
                                                    let is_sel_s = selected_stray().as_ref().is_some_and(|(k, n)| k == "unassigned" && n == &uname);
                                                    let uname_click = uname.clone();
                                                    rsx! {
                                                        button {
                                                            key: "stray-u-{uname}",
                                                            r#type: "button",
                                                            class: if is_sel_s {
                                                                "roster-stray-row w-full text-left px-2.5 py-2 rounded-[8px] border border-blue/50 bg-blue/15 flex flex-col gap-0.5 cursor-pointer"
                                                            } else {
                                                                "roster-stray-row w-full text-left px-2.5 py-2 rounded-[8px] border border-line bg-bg hover:border-line2 flex flex-col gap-0.5 cursor-pointer"
                                                            },
                                                            onclick: move |_| {
                                                                selected_stray.set(Some(("unassigned".into(), uname_click.clone())));
                                                                adopt_confirm_open.set(false);
                                                                stray_action_msg.set(None);
                                                            },
                                                            div { class: "flex items-center justify-between gap-2",
                                                                span { class: "font-mono text-fg-strong font-medium truncate", "@{privacy.text(&uname)}" }
                                                                span { class: "px-1.5 py-0.2 rounded bg-yellow/15 text-yellow text-[10px] font-medium shrink-0", "Unassigned" }
                                                            }
                                                            div { class: "text-[11px] text-muted truncate",
                                                                "{u.unread_count} unread · {u.done_count} archived"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        if !sdata.folders_on_disk.is_empty() {
                                            div { class: "text-[10.5px] font-semibold uppercase tracking-wide text-faint px-1 pt-1",
                                                "Folders on disk ({sdata.folders_on_disk.len()})"
                                            }
                                            for f in sdata.folders_on_disk {
                                                {
                                                    let fname = f.name.clone();
                                                    let is_sel_s = selected_stray().as_ref().is_some_and(|(k, n)| k == "folder_on_disk" && n == &fname);
                                                    let fname_click = fname.clone();
                                                    rsx! {
                                                        button {
                                                            key: "stray-f-{fname}",
                                                            r#type: "button",
                                                            class: if is_sel_s {
                                                                "roster-stray-row w-full text-left px-2.5 py-2 rounded-[8px] border border-blue/50 bg-blue/15 flex flex-col gap-0.5 cursor-pointer"
                                                            } else {
                                                                "roster-stray-row w-full text-left px-2.5 py-2 rounded-[8px] border border-line bg-bg hover:border-line2 flex flex-col gap-0.5 cursor-pointer"
                                                            },
                                                            onclick: move |_| {
                                                                selected_stray.set(Some(("folder_on_disk".into(), fname_click.clone())));
                                                                adopt_confirm_open.set(false);
                                                                stray_action_msg.set(None);
                                                            },
                                                            div { class: "flex items-center justify-between gap-2",
                                                                span { class: "font-mono text-fg-strong font-medium truncate", "to-{privacy.text(&fname)}/" }
                                                                span { class: "px-1.5 py-0.2 rounded bg-raised border border-line text-muted text-[10px] font-medium shrink-0", "Folder on disk" }
                                                            }
                                                            div { class: "text-[11px] text-muted truncate",
                                                                "{f.unread_count} unread · {f.done_count} archived"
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

                // Right tight, zero-bloat detail pane
                div { class: "roster-detail flex-1 min-w-0 overflow-y-auto px-4 @[820px]:px-6 py-4 @[820px]:py-5",
                    if unified_on && roster_tab() == "mailboxes" {
                        {
                            let sdata = strays.read().clone();
                            let sel = selected_stray();
                            let sel_u = sel.as_ref().and_then(|(k, n)| {
                                (k == "unassigned").then(|| sdata.unassigned.iter().find(|x| &x.name == n).cloned()).flatten()
                            });
                            let sel_f = sel.as_ref().and_then(|(k, n)| {
                                (k == "folder_on_disk").then(|| sdata.folders_on_disk.iter().find(|x| &x.name == n).cloned()).flatten()
                            });
                            rsx! {
                                div { class: "max-w-[760px] flex flex-col gap-4",
                                    if let Some(msg) = stray_action_msg() {
                                        div { class: "px-3 py-2 rounded-[8px] border border-yellow/40 bg-yellow/10 text-yellow text-[12px]",
                                            "{api::mask_error(&privacy, &msg)}"
                                        }
                                    }
                                    if let Some(u) = sel_u {
                                        {
                                            let uname = u.name.clone();
                                            let uname_arch = uname.clone();
                                            let samples = u.sample_files.clone();
                                            rsx! {
                                                div { class: "flex items-center justify-between gap-3",
                                                    div { class: "flex items-center gap-2",
                                                        h1 { class: "text-[17px] font-semibold text-fg-strong font-mono", "@{privacy.text(&uname)}" }
                                                        span { class: "px-2 py-0.5 rounded-full bg-yellow/15 text-yellow text-[11px] font-medium", "Unassigned" }
                                                    }
                                                    div { class: "flex items-center gap-2",
                                                        button {
                                                            r#type: "button",
                                                            class: "stray-adopt-btn h-7 px-2.5 rounded-[7px] bg-blue text-accent-ink font-semibold text-[11.5px] cursor-pointer hover:brightness-110",
                                                            onclick: move |_| adopt_confirm_open.set(true),
                                                            "Adopt into Agent…"
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "stray-archive-btn h-7 px-2.5 rounded-[7px] border border-line2 bg-panel text-fg text-[11.5px] cursor-pointer hover:border-yellow/60",
                                                            disabled: stray_busy(),
                                                            onclick: move |_| {
                                                                let nm = uname_arch.clone();
                                                                stray_busy.set(true);
                                                                stray_action_msg.set(None);
                                                                spawn(async move {
                                                                    let res = api::post_feature(
                                                                        wire::devflags::ROLL_AGENT_PREVIEW,
                                                                        "mailboxes_archive_cleanup",
                                                                        &json!({ "name": nm, "window": crate::link::window_id() }),
                                                                    )
                                                                    .await;
                                                                    stray_busy.set(false);
                                                                    match res {
                                                                        Ok(v) => {
                                                                            let cnt = v["archived_count"].as_u64().unwrap_or(0);
                                                                            stray_action_msg.set(Some(format!("Archived {cnt} mail file(s) to done/ and cleaned up empty folder.")));
                                                                            selected_stray.set(None);
                                                                            roll_ui.bump_refresh();
                                                                        }
                                                                        Err(e) => stray_action_msg.set(Some(e.message)),
                                                                    }
                                                                });
                                                            },
                                                            "Archive & clean up"
                                                        }
                                                    }
                                                }
                                                div { class: "text-[12px] text-muted",
                                                    "Last bound chat: {privacy.text(&u.chat_title)} · {u.unread_count} unread · {u.done_count} archived"
                                                }
                                                if adopt_confirm_open() {
                                                    div { class: "p-3 rounded-[8px] border border-yellow/40 bg-yellow/10 flex flex-col gap-2 text-[12px]",
                                                        div { class: "font-semibold text-yellow",
                                                            "Confirm adoption: {u.unread_count} unread file(s) will become deliverable"
                                                        }
                                                        for sf in samples.iter() {
                                                            div { class: "font-mono text-[11px] text-fg",
                                                                "{sf.filename} — from: {sf.from_header}"
                                                            }
                                                        }
                                                        div { class: "flex items-center gap-2 pt-1",
                                                            button {
                                                                r#type: "button",
                                                                class: "h-7 px-3 rounded-[7px] bg-blue text-accent-ink font-semibold text-[11.5px] cursor-pointer",
                                                                onclick: move |_| {
                                                                    adopt_confirm_open.set(false);
                                                                    roll_ui.open_roster_modal(RosterModalKind::MigrateLegacy);
                                                                },
                                                                "Choose Agent & Adopt…"
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "h-7 px-2.5 rounded-[7px] border border-line2 bg-panel text-muted text-[11.5px] cursor-pointer",
                                                                onclick: move |_| adopt_confirm_open.set(false),
                                                                "Cancel"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    } else if let Some(f) = sel_f {
                                        {
                                            let fname = f.name.clone();
                                            let fname_arch = fname.clone();
                                            let samples = f.sample_files.clone();
                                            rsx! {
                                                div { class: "flex items-center justify-between gap-3",
                                                    div { class: "flex items-center gap-2",
                                                        h1 { class: "text-[17px] font-semibold text-fg-strong font-mono", "to-{privacy.text(&fname)}/" }
                                                        span { class: "px-2 py-0.5 rounded-full bg-raised border border-line text-muted text-[11px] font-medium", "Folder on disk" }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "stray-archive-btn h-7 px-2.5 rounded-[7px] border border-line2 bg-panel text-fg text-[11.5px] cursor-pointer hover:border-yellow/60",
                                                        disabled: stray_busy(),
                                                        onclick: move |_| {
                                                            let nm = fname_arch.clone();
                                                            stray_busy.set(true);
                                                            stray_action_msg.set(None);
                                                            spawn(async move {
                                                                let res = api::post_feature(
                                                                    wire::devflags::ROLL_AGENT_PREVIEW,
                                                                    "mailboxes_archive_cleanup",
                                                                    &json!({ "name": nm, "window": crate::link::window_id() }),
                                                                )
                                                                .await;
                                                                stray_busy.set(false);
                                                                match res {
                                                                    Ok(v) => {
                                                                        let cnt = v["archived_count"].as_u64().unwrap_or(0);
                                                                        stray_action_msg.set(Some(format!("Archived {cnt} mail file(s) to done/ and removed empty folder.")));
                                                                        selected_stray.set(None);
                                                                        roll_ui.bump_refresh();
                                                                    }
                                                                    Err(e) => stray_action_msg.set(Some(e.message)),
                                                                }
                                                            });
                                                        },
                                                        "Archive & clean up"
                                                    }
                                                }
                                                div { class: "text-[12px] text-muted",
                                                    "Unregistered mailbox folder on disk: {f.unread_count} unread · {f.done_count} archived (zero mail files are ever deleted; Archive & clean up moves .md files into done/)."
                                                }
                                                if !samples.is_empty() {
                                                    div { class: "p-3 rounded-[8px] border border-line bg-panel/60 flex flex-col gap-1",
                                                        div { class: "text-[11px] font-semibold uppercase tracking-wide text-faint", "Sample unread files" }
                                                        for sf in samples.iter() {
                                                            div { class: "font-mono text-[11px] text-fg",
                                                                "{sf.filename} — from: {sf.from_header}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        div { class: "h-full grid place-items-center text-[13px] text-muted py-12",
                                            "Select a stray mailbox or folder on disk on the left to inspect, adopt, or archive it."
                                        }
                                    }
                                }
                            }
                        }
                    } else if let Some(ag) = selected {
                        {
                            let is_retired = ag.status == "retired";
                            let folder_short = ag
                                .folder
                                .as_deref()
                                .map(|f| privacy.folder_name(f, &short_folder_name(f)))
                                .unwrap_or_else(|| "Unassigned".to_owned());
                            let name_shown = privacy.text(&ag.name);
                            let role_shown = ag.role.as_deref().map(|r| privacy.text(r));
                            let mailbox_shown = ag.mailbox.as_deref().map(|m| privacy.text(m));
                            let mission_shown = privacy.text(&ag.core_mission);
                            let rules_shown = privacy.text(&ag.additional_instructions);
                            let origin_shown = ag
                                .imported_from
                                .as_ref()
                                .map(|orig| format_imported_origin(&privacy, orig, privacy_on));
                            let prov_id = ag.default_provider.clone().unwrap_or_default();
                            let prov_kind = provider_kind_from(&all_providers, &prov_id);
                            let prov_label = all_providers
                                .iter()
                                .find(|p| p.id == prov_id)
                                .map(|p| p.label.clone())
                                .unwrap_or_else(|| if prov_id.is_empty() { "Default".into() } else { prov_id.clone() });
                            let live_sid = ag.active_session_id.clone();
                            let live_index = ag.sessions.len();
                            let aid_roll = ag.agent_id.clone();
                            let aid_restore = ag.agent_id.clone();
                            let ag_edit = ag.clone();
                            let ag_retire = ag.clone();
                            let ag_delete = ag.clone();
                            let ag_attach = ag.clone();
                            let ag_merge = ag.clone();
                            let owned_mb_summary = all_mailboxes
                                .iter()
                                .find(|m| m.owner_agent_id.as_deref() == Some(ag.agent_id.as_str()))
                                .cloned();
                            let visible_alias_chips: Vec<(String, String)> = owned_mb_summary
                                .as_ref()
                                .map(|m| {
                                    api::visible_aliases(
                                        &privacy,
                                        privacy_on,
                                        &m.aliases,
                                        &m.alias_origin_folder,
                                    )
                                })
                                .unwrap_or_default();
                            let total_sessions = ag.sessions.len();
                            let visible_limit = if show_all_sessions() { total_sessions } else { 5 };
                            let displayed_sessions: Vec<_> = ag
                                .sessions
                                .iter()
                                .enumerate()
                                .rev()
                                .take(visible_limit)
                                .collect();
                            let hidden_count = total_sessions.saturating_sub(visible_limit);

                            rsx! {
                                div { class: "max-w-[820px] flex flex-col gap-4",
                                    // Header: live dot, canonical Name, Role badge, action buttons
                                    div { class: "flex flex-wrap items-center justify-between gap-3",
                                        div { class: "flex flex-wrap items-center gap-2.5 min-w-0",
                                            span { class: if is_retired { "size-2.5 rounded-full bg-faint shrink-0" } else if live_sid.is_some() { "size-2.5 rounded-full bg-green shrink-0" } else { "size-2.5 rounded-full bg-muted shrink-0" } }
                                            h1 { class: "roster-detail-name text-[18px] font-semibold text-fg-strong truncate", "{name_shown}" }
                                            if let Some(ref role) = role_shown {
                                                span { class: "roster-role-badge px-2 py-0.5 rounded-full bg-blue/15 text-blue text-[11.5px] font-medium", "{role}" }
                                            }
                                            if let Some(ref origin) = origin_shown {
                                                span { class: "roster-origin-badge px-2 py-0.5 rounded-full bg-raised border border-line text-muted text-[11px]", "{origin}" }
                                            }
                                            if is_retired {
                                                span { class: "px-2 py-0.5 rounded-full bg-raised text-muted text-[11px] font-medium", "Retired" }
                                            }
                                        }
                                        div { class: "flex items-center gap-1.5 relative",
                                            if !is_retired {
                                                button {
                                                    r#type: "button",
                                                    class: "roster-roll-btn h-7 px-3 rounded-[7px] bg-blue text-accent-ink font-semibold text-[12px] cursor-pointer hover:brightness-110",
                                                    onclick: move |_| roll_ui.open_roll_agent(aid_roll.clone()),
                                                    "Roll"
                                                }
                                            } else {
                                                button {
                                                    r#type: "button",
                                                    class: "roster-restore-btn h-7 px-3 rounded-[7px] bg-blue text-accent-ink font-semibold text-[12px] cursor-pointer hover:brightness-110",
                                                    onclick: move |_| {
                                                        let aid = aid_restore.clone();
                                                        spawn(async move {
                                                            if api::post_feature(wire::devflags::ROLL_AGENT_PREVIEW, "agents_restore", &json!({ "agent_id": aid })).await.is_ok() {
                                                                roll_ui.bump_refresh();
                                                            }
                                                        });
                                                    },
                                                    "Restore"
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "roster-edit-btn h-7 px-2.5 rounded-[7px] border border-line2 bg-panel text-fg text-[12px] cursor-pointer hover:border-blue/60",
                                                onclick: move |_| roll_ui.open_roster_modal(RosterModalKind::Edit(ag_edit.clone())),
                                                "Edit"
                                            }
                                            if !is_retired {
                                                button {
                                                    r#type: "button",
                                                    class: "roster-retire-btn h-7 px-2.5 rounded-[7px] border border-line2 bg-panel text-muted text-[12px] cursor-pointer hover:text-fg hover:border-line",
                                                    onclick: move |_| roll_ui.open_roster_modal(RosterModalKind::Retire(ag_retire.clone())),
                                                    "Retire"
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "roster-more-btn h-7 w-7 grid place-items-center rounded-[7px] border border-line2 bg-panel text-muted text-[13px] cursor-pointer hover:text-fg",
                                                title: "More actions",
                                                onclick: move |_| more_menu_open.toggle(),
                                                "…"
                                            }
                                            if more_menu_open() {
                                                div { class: "roster-more-menu absolute right-0 top-8 z-20 min-w-[140px] rounded-[8px] border border-line2 bg-panel p-1 shadow-xl",
                                                    button {
                                                        r#type: "button",
                                                        class: "roster-delete-btn w-full text-left px-2.5 py-1.5 rounded-[6px] text-red text-[12px] hover:bg-raised cursor-pointer",
                                                        onclick: move |_| {
                                                            more_menu_open.set(false);
                                                            roll_ui.open_roster_modal(RosterModalKind::Delete(ag_delete.clone()));
                                                        },
                                                        "Delete Agent…"
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    if unified_on && ag.instructions_stale && !is_retired {
                                        {
                                            let aid_stale_roll = ag.agent_id.clone();
                                            let fields_label = if ag.stale_fields.is_empty() {
                                                "Role, Mission, or Standing Rules".to_owned()
                                            } else {
                                                ag.stale_fields.join(", ")
                                            };
                                            rsx! {
                                                div { class: "roster-stale-rules-banner px-3.5 py-2.5 rounded-[9px] border border-yellow/45 bg-yellow/10 flex flex-wrap items-center justify-between gap-2 text-[12px]",
                                                    div { class: "flex items-center gap-2 min-w-0",
                                                        span { class: "size-2 rounded-full bg-yellow shrink-0" }
                                                        span { class: "text-fg-strong font-medium", "Rules edited ({fields_label})" }
                                                        span { class: "text-muted", "— the running chat still has the previous instructions." }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "roster-roll-to-apply-btn h-7 px-3 rounded-[7px] bg-yellow text-accent-ink font-semibold text-[11.5px] cursor-pointer hover:brightness-110",
                                                        onclick: move |_| roll_ui.open_roll_agent(aid_stale_roll.clone()),
                                                        "Roll to apply"
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // Tight 1-line metadata strip (zero decorative stat boxes)
                                    div { class: "roster-meta-strip flex flex-wrap items-center justify-between gap-2 py-2 border-y border-line/70 text-[12px] text-muted",
                                        div { class: "flex flex-wrap items-center gap-x-2 gap-y-1",
                                            span { "Folder: " span { class: "text-fg font-medium", "{folder_short}" } }
                                            span { class: "text-faint", "·" }
                                            span { class: "inline-flex flex-wrap items-center gap-1",
                                                "Mailbox: "
                                                span { class: "text-fg font-mono text-[11.5px]",
                                                    {mailbox_shown.as_deref().unwrap_or("none")}
                                                }
                                                for (raw_alias, shown_alias) in visible_alias_chips.clone() {
                                                    {
                                                        let ag_u = ag.clone();
                                                        let alias_u = raw_alias.clone();
                                                        rsx! {
                                                            span {
                                                                key: "alias-{raw_alias}",
                                                                class: "roster-alias-chip inline-flex items-center gap-1 px-1.5 py-0.2 rounded-full bg-raised border border-line text-[10.5px] font-mono text-muted",
                                                                "@{shown_alias}"
                                                                if !privacy_on {
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "roster-unlink-alias-btn text-faint hover:text-red cursor-pointer",
                                                                        title: "Unlink alias",
                                                                        onclick: move |_| roll_ui.open_roster_modal(RosterModalKind::UnlinkAlias(ag_u.clone(), alias_u.clone())),
                                                                        "×"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            span { class: "text-faint", "·" }
                                            span { class: "inline-flex items-center gap-1",
                                                "Provider: "
                                                if let Some(k) = prov_kind {
                                                    AgentIcon { kind: k, size: 12 }
                                                }
                                                span { class: "text-fg font-medium", "{prov_label}" }
                                            }
                                            if live_sid.is_some() {
                                                span { class: "text-faint", "·" }
                                                span { "Live: " span { class: "text-fg font-medium", "Session {live_index}" } }
                                            }
                                            if !visible_alias_chips.is_empty() && unified_on {
                                                div { class: "w-full text-[11px] text-faint mt-0.5",
                                                    "Peers mailing @old-handle continue reaching this agent automatically until you unlink the alias."
                                                }
                                            }
                                        }
                                        div { class: "flex items-center gap-3 text-[11.5px]",
                                            if !is_retired && (!legacy_list.is_empty() || ag.mailbox.is_some()) {
                                                button {
                                                    r#type: "button",
                                                    class: "roster-merge-mailboxes-btn text-blue hover:underline cursor-pointer",
                                                    onclick: move |_| roll_ui.open_roster_modal(RosterModalKind::MergeMailboxes(ag_merge.clone())),
                                                    "Merge mailboxes"
                                                }
                                            }
                                            if let Some(ref sid) = live_sid {
                                                {
                                                    let sid_open = sid.clone();
                                                    let open_cb = open_chat_beside.clone();
                                                    rsx! {
                                                        button {
                                                            r#type: "button",
                                                            class: "text-blue hover:underline cursor-pointer",
                                                            onclick: move |_| open_cb(sid_open.clone()),
                                                            "Open live chat"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // Core Mission
                                    div { class: "flex flex-col gap-1",
                                        div { class: "text-[11px] font-semibold uppercase tracking-wide text-faint", "Core Mission" }
                                        if ag.core_mission.trim().is_empty() {
                                            div { class: "text-[12.5px] text-muted italic", "No core mission set yet." }
                                        } else {
                                            div { class: "text-[13px] text-fg leading-relaxed whitespace-pre-wrap break-words", "{mission_shown}" }
                                        }
                                    }

                                    // Additional Instructions / Standing Rules
                                    div { class: "flex flex-col gap-1",
                                        div { class: "flex items-center gap-2",
                                            span { class: "text-[11px] font-semibold uppercase tracking-wide text-faint", "Additional Instructions / Standing Rules" }
                                            if ag.changed.as_ref().is_some_and(|c| c.rules_changed) {
                                                span { class: "px-1.5 py-0.5 rounded bg-yellow/15 text-yellow text-[10.5px] font-medium", "Changed since last Roll" }
                                            }
                                        }
                                        if ag.additional_instructions.trim().is_empty() {
                                            div { class: "text-[12.5px] text-muted italic", "No standing rules yet." }
                                        } else {
                                            pre { class: "p-3 rounded-[8px] border border-line bg-panel/60 text-[12px] text-fg font-sans leading-relaxed whitespace-pre-wrap break-words overflow-x-auto",
                                                "{rules_shown}"
                                            }
                                        }
                                    }

                                    // Compact Session Pedigree Timeline
                                    div { class: "flex flex-col gap-2 pt-1",
                                        div { class: "flex items-center justify-between gap-2",
                                            span { class: "text-[11px] font-semibold uppercase tracking-wide text-faint",
                                                "Session Pedigree ({total_sessions})"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "roster-attach-chat-btn text-[11.5px] text-blue hover:underline cursor-pointer",
                                                onclick: move |_| roll_ui.open_roster_modal(RosterModalKind::Attach(ag_attach.clone())),
                                                "+ Attach existing chat"
                                            }
                                        }
                                        if displayed_sessions.is_empty() {
                                            div { class: "text-[12px] text-muted", "No sessions attached yet. Attach an existing same-folder chat or start a Roll." }
                                        } else {
                                            div { class: "roster-pedigree-list flex flex-col border-l border-line2 ml-2 pl-3 gap-1.5",
                                                for (orig_idx, sref) in displayed_sessions {
                                                    {
                                                        let is_live = live_sid.as_deref() == Some(sref.session_id.as_str());
                                                        let sid_open = sref.session_id.clone();
                                                        let open_cb = open_chat_beside.clone();
                                                        let title_shown = privacy.text(&sref.title);
                                                        let num = orig_idx + 1;
                                                        rsx! {
                                                            div {
                                                                key: "{sref.session_id}",
                                                                class: "roster-pedigree-row flex items-center justify-between gap-2 py-1 text-[12px]",
                                                                div { class: "flex items-center gap-2 min-w-0",
                                                                    span { class: if is_live { "size-2 rounded-full bg-green shrink-0" } else { "size-1.5 rounded-full bg-line2 shrink-0" } }
                                                                    span { class: "font-medium text-fg-strong shrink-0", "Session {num}" }
                                                                    span { class: "text-muted truncate", "{title_shown}" }
                                                                    span { class: "inline-flex items-center gap-1 text-[11px] text-faint shrink-0",
                                                                        if let Some(k) = provider_kind_from(&all_providers, &sref.provider) {
                                                                            AgentIcon { kind: k, size: 11 }
                                                                        }
                                                                        "{sref.provider}"
                                                                    }
                                                                    if is_live {
                                                                        span { class: "px-1.5 py-0.5 rounded bg-green/15 text-green text-[10px] font-medium shrink-0", "Live" }
                                                                    }
                                                                }
                                                                button {
                                                                    r#type: "button",
                                                                    class: "text-[11px] text-blue hover:underline shrink-0 cursor-pointer",
                                                                    onclick: move |_| open_cb(sid_open.clone()),
                                                                    "Open"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            if hidden_count > 0 {
                                                button {
                                                    r#type: "button",
                                                    class: "self-start ml-2 text-[11.5px] text-blue hover:underline cursor-pointer",
                                                    onclick: move |_| show_all_sessions.set(true),
                                                    "Show {hidden_count} earlier sessions"
                                                }
                                            }
                                        }
                                    }

                                    if unified_on && (ag.mailbox.is_some() || !ag.merged_history_handles.is_empty()) {
                                        {
                                            let aid_hist = ag.agent_id.clone();
                                            let hist_matches = history_for_agent().as_deref() == Some(aid_hist.as_str());
                                            let cur_hist = if hist_matches { history_data() } else { None };
                                            rsx! {
                                                div { class: "roster-mail-history flex flex-col gap-2 pt-2 border-t border-line/70",
                                                    div { class: "flex items-center justify-between gap-2",
                                                        span { class: "text-[11px] font-semibold uppercase tracking-wide text-faint",
                                                            "Aggregated Mail History"
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "roster-load-mail-history-btn text-[11.5px] text-blue hover:underline cursor-pointer",
                                                            onclick: move |_| {
                                                                let next_open = !history_open() || !hist_matches;
                                                                history_open.set(next_open);
                                                                if next_open {
                                                                    let aid = aid_hist.clone();
                                                                    history_loading.set(true);
                                                                    history_for_agent.set(Some(aid.clone()));
                                                                    spawn(async move {
                                                                        let res = api::post_feature(
                                                                            wire::devflags::ROLL_AGENT_PREVIEW,
                                                                            "mailbox_history",
                                                                            &json!({ "agent_id": aid, "limit": 50, "offset": 0, "window": crate::link::window_id() }),
                                                                        )
                                                                        .await;
                                                                        history_loading.set(false);
                                                                        if let Ok(v) = res {
                                                                            history_data.set(serde_json::from_value(v).ok());
                                                                        }
                                                                    });
                                                                }
                                                            },
                                                            if history_open() && hist_matches { "Hide history" } else { "Load mail history" }
                                                        }
                                                    }
                                                    if history_open() && hist_matches {
                                                        if history_loading() {
                                                            div { class: "text-[12px] text-muted", "Loading mail history…" }
                                                        } else if let Some(h) = cur_hist {
                                                            if h.privacy_omitted {
                                                                div { class: "text-[12px] text-muted italic", "Mail history hidden while Privacy Mode is active." }
                                                            } else if h.items.is_empty() {
                                                                div { class: "text-[12px] text-muted", "No mail messages recorded across this agent's handles yet." }
                                                            } else {
                                                                div { class: "flex flex-col gap-1.5 max-h-[260px] overflow-y-auto pr-1",
                                                                    for item in h.items.iter() {
                                                                        div {
                                                                            key: "{item.file}",
                                                                            class: "px-2.5 py-1.5 rounded-[7px] border border-line bg-panel/60 flex flex-col gap-0.5 text-[11.5px]",
                                                                            div { class: "flex items-center justify-between gap-2",
                                                                                div { class: "flex items-center gap-1.5 min-w-0",
                                                                                    span { class: "font-mono text-fg-strong truncate", "from: {item.from}" }
                                                                                    if item.sender_unverified {
                                                                                        span {
                                                                                            class: "px-1.5 py-0.2 rounded bg-yellow/15 text-yellow text-[10px] shrink-0",
                                                                                            title: "Sender header is plain text and does not match any known mailbox handle",
                                                                                            "stated · unknown handle"
                                                                                        }
                                                                                    } else {
                                                                                        span {
                                                                                            class: "px-1.5 py-0.2 rounded bg-raised text-muted text-[10px] shrink-0",
                                                                                            title: "Sender header is plain text matching a known roster handle",
                                                                                            "stated · matches roster"
                                                                                        }
                                                                                    }
                                                                                }
                                                                                span { class: "text-[10.5px] text-faint font-mono shrink-0", "{item.delivered_via}" }
                                                                            }
                                                                            if !item.subject.is_empty() {
                                                                                div { class: "text-fg truncate", "{item.subject}" }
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
                    } else {
                        div { class: "h-full grid place-items-center text-[13px] text-muted",
                            "Select an Agent on the left or click + New Agent to register one."
                        }
                    }
                }
            }
            }

            if teams_preview_on {
                super::hierarchy_tree::PendingProposalsModal {
                    snapshot: hierarchy_snap,
                    open: proposals_open,
                    on_reload: move |_| reload_hierarchy(),
                    on_status: move |msg: String| {
                        error_msg.set(None);
                        proposal_status_msg.set(Some(msg));
                    },
                    on_error: move |msg: String| {
                        proposal_status_msg.set(None);
                        error_msg.set(Some(msg));
                    },
                }
            }

            if let Some((ctx_ag, cx, cy)) = row_ctx_menu() {
                {
                    let is_retired = ctx_ag.status == "retired";
                    let live_sid = ctx_ag.active_session_id.clone();
                    let ag_edit = ctx_ag.clone();
                    let ag_mb = ctx_ag.clone();
                    let ag_retire = ctx_ag.clone();
                    let ag_delete = ctx_ag.clone();
                    let aid_roll = ctx_ag.agent_id.clone();
                    let aid_restore = ctx_ag.agent_id.clone();
                    let on_intent = pctx.on_intent;
                    rsx! {
                        div {
                            class: "fixed inset-0 z-40",
                            onclick: move |e| {
                                e.stop_propagation();
                                row_ctx_menu.set(None);
                            },
                            oncontextmenu: move |e| {
                                e.prevent_default();
                                row_ctx_menu.set(None);
                            },
                        }
                        crate::components::MenuBox {
                            class: "roster-row-menu fixed z-50 min-w-[210px] rounded-[9px] border border-line2 bg-panel p-1 shadow-[0_12px_30px_rgba(0,0,0,.5)] outline-none".to_owned(),
                            style: Some(format!("left: {cx}px; top: {cy}px;")),
                            dialog: Some("roster-row-menu".to_owned()),
                            focus: true,
                            onkeydown: move |e: KeyboardEvent| {
                                if e.key() == Key::Escape {
                                    e.stop_propagation();
                                    row_ctx_menu.set(None);
                                }
                            },
                            // 1. Open live chat
                            if let Some(sid) = live_sid {
                                button {
                                    r#type: "button",
                                    class: "menu-item w-full flex items-center gap-2 h-8 px-2.5 rounded-[7px] text-fg text-[12.5px] hover:bg-raised cursor-pointer text-left",
                                    onclick: move |_| {
                                        row_ctx_menu.set(None);
                                        on_intent.call(ChatIntent::Open {
                                            session_id: agent_client_protocol_schema::v1::SessionId::new(sid.clone()),
                                        });
                                    },
                                    span { class: "text-muted", crate::components::Glyph { name: "chat" } }
                                    span { "Open live chat" }
                                }
                            } else {
                                div {
                                    class: "menu-item menu-off flex items-center gap-2 h-8 px-2.5 rounded-[7px] text-ghost cursor-default text-[12.5px]",
                                    "data-off": "yes",
                                    span { class: "opacity-60", crate::components::Glyph { name: "chat" } }
                                    span { "Open live chat" }
                                    span { class: "text-faint text-[11px] pl-2", "No active chat" }
                                }
                            }
                            // 2. Edit agent…
                            button {
                                r#type: "button",
                                class: "menu-item w-full flex items-center gap-2 h-8 px-2.5 rounded-[7px] text-fg text-[12.5px] hover:bg-raised cursor-pointer text-left",
                                onclick: move |_| {
                                    row_ctx_menu.set(None);
                                    roll_ui.open_roster_modal(RosterModalKind::Edit(ag_edit.clone()));
                                },
                                span { class: "text-muted", crate::components::Glyph { name: "rename" } }
                                span { "Edit agent…" }
                            }
                            // 3. Roll agent… / Restore agent
                            if !is_retired {
                                button {
                                    r#type: "button",
                                    class: "menu-item w-full flex items-center gap-2 h-8 px-2.5 rounded-[7px] text-fg text-[12.5px] hover:bg-raised cursor-pointer text-left",
                                    onclick: move |_| {
                                        row_ctx_menu.set(None);
                                        roll_ui.open_roll_agent(aid_roll.clone());
                                    },
                                    span { class: "text-muted", crate::components::Glyph { name: "reload" } }
                                    span { "Roll agent…" }
                                }
                            } else {
                                button {
                                    r#type: "button",
                                    class: "menu-item w-full flex items-center gap-2 h-8 px-2.5 rounded-[7px] text-fg text-[12.5px] hover:bg-raised cursor-pointer text-left",
                                    onclick: move |_| {
                                        let aid = aid_restore.clone();
                                        row_ctx_menu.set(None);
                                        spawn(async move {
                                            if api::post_feature(wire::devflags::ROLL_AGENT_PREVIEW, "agents_restore", &json!({ "agent_id": aid })).await.is_ok() {
                                                roll_ui.bump_refresh();
                                            }
                                        });
                                    },
                                    span { class: "text-muted", crate::components::Glyph { name: "restore" } }
                                    span { "Restore agent" }
                                }
                            }
                            // 4. Manage mailbox & aliases…
                            button {
                                r#type: "button",
                                class: "menu-item w-full flex items-center gap-2 h-8 px-2.5 rounded-[7px] text-fg text-[12.5px] hover:bg-raised cursor-pointer text-left",
                                onclick: move |_| {
                                    row_ctx_menu.set(None);
                                    if ag_mb.mailbox.is_some() {
                                        roll_ui.open_roster_modal(RosterModalKind::MergeMailboxes(ag_mb.clone()));
                                    } else {
                                        roll_ui.open_roster_modal(RosterModalKind::Edit(ag_mb.clone()));
                                    }
                                },
                                span { class: "text-muted", crate::components::Glyph { name: "layers" } }
                                span { "Manage mailbox & aliases…" }
                            }
                            // 5. Retire agent / Delete agent…
                            if !is_retired {
                                button {
                                    r#type: "button",
                                    class: "menu-item w-full flex items-center gap-2 h-8 px-2.5 rounded-[7px] text-red text-[12.5px] hover:bg-raised cursor-pointer text-left",
                                    onclick: move |_| {
                                        row_ctx_menu.set(None);
                                        roll_ui.open_roster_modal(RosterModalKind::Retire(ag_retire.clone()));
                                    },
                                    span { crate::components::Glyph { name: "box" } }
                                    span { "Retire agent" }
                                }
                            } else {
                                button {
                                    r#type: "button",
                                    class: "menu-item w-full flex items-center gap-2 h-8 px-2.5 rounded-[7px] text-red text-[12.5px] hover:bg-raised cursor-pointer text-left",
                                    onclick: move |_| {
                                        row_ctx_menu.set(None);
                                        roll_ui.open_roster_modal(RosterModalKind::Delete(ag_delete.clone()));
                                    },
                                    span { crate::components::Glyph { name: "close" } }
                                    span { "Delete agent…" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Root-level host for all Agent Roster CRUD & Roll-from-Harness modals.
///
/// Mounted inside `RollDialogHost` at the top-level app shell (outside `.pane-area` and every
/// `.pane-slot`) so floating panes (`z-index: 0` on docked slots) and tile scale transforms can
/// never trap or cover these modals.
#[component]
pub fn RosterModalHost() -> Element {
    let mut roll_ui = use_context::<RollUiCtx>();
    let Some(kind) = (roll_ui.roster_modal)() else {
        return rsx! {};
    };
    let privacy_on = crate::safeshare::on();
    let privacy = crate::features::privacy_hooks();
    let legacy_list: Vec<LegacyMailboxDto> = roll_ui
        .roster_legacy
        .read()
        .iter()
        .filter(|item| {
            if privacy_on && item.folder.is_none() {
                return false;
            }
            !privacy.is_hidden(Some(item.chat.as_str()), item.folder.as_deref().unwrap_or(""))
        })
        .cloned()
        .collect();
    let all_sessions: Vec<SessionSummaryDto> = roll_ui
        .roster_sessions
        .read()
        .iter()
        .filter(|s| !privacy.is_hidden(Some(s.session_id.as_str()), &s.folder))
        .cloned()
        .collect();
    let all_providers = roll_ui.roster_providers.read().clone();

    match kind {
        RosterModalKind::Create => rsx! {
            AgentFormModal {
                existing: None,
                sessions: all_sessions,
                providers: all_providers,
                on_saved: move |aid: String| {
                    roll_ui.roster_selected_id.set(Some(aid));
                    roll_ui.roster_modal.set(None);
                    roll_ui.bump_refresh();
                },
                on_close: move |_| roll_ui.roster_modal.set(None),
            }
        },
        RosterModalKind::Edit(ag) => rsx! {
            AgentFormModal {
                existing: Some(ag),
                sessions: all_sessions,
                providers: all_providers,
                on_saved: move |aid: String| {
                    roll_ui.roster_selected_id.set(Some(aid));
                    roll_ui.roster_modal.set(None);
                    roll_ui.bump_refresh();
                },
                on_close: move |_| roll_ui.roster_modal.set(None),
            }
        },
        RosterModalKind::Retire(ag) => rsx! {
            RetireAgentModal {
                agent: ag,
                on_done: move |_| {
                    roll_ui.roster_modal.set(None);
                    roll_ui.bump_refresh();
                },
                on_close: move |_| roll_ui.roster_modal.set(None),
            }
        },
        RosterModalKind::Delete(ag) => rsx! {
            DeleteAgentModal {
                agent: ag,
                on_done: move |_| {
                    roll_ui.roster_selected_id.set(None);
                    roll_ui.roster_modal.set(None);
                    roll_ui.bump_refresh();
                },
                on_close: move |_| roll_ui.roster_modal.set(None),
            }
        },
        RosterModalKind::Attach(ag) => rsx! {
            AttachSessionModal {
                agent: ag,
                sessions: all_sessions,
                on_done: move |_| {
                    roll_ui.roster_modal.set(None);
                    roll_ui.bump_refresh();
                },
                on_close: move |_| roll_ui.roster_modal.set(None),
            }
        },
        RosterModalKind::MigrateLegacy => rsx! {
            MigrateLegacyModal {
                legacy: legacy_list,
                on_done: move |_| {
                    roll_ui.bump_refresh();
                },
                on_close: move |_| roll_ui.roster_modal.set(None),
            }
        },
        RosterModalKind::RollFromHarness => rsx! {
            RollFromHarnessModal {
                providers: all_providers,
                on_rolled: move |aid: String| {
                    if !aid.is_empty() {
                        roll_ui.roster_selected_id.set(Some(aid));
                    }
                    roll_ui.roster_modal.set(None);
                    roll_ui.bump_refresh();
                },
                on_close: move |_| roll_ui.roster_modal.set(None),
            }
        },
        RosterModalKind::MergeMailboxes(ag) => rsx! {
            MergeMailboxesModal {
                agent: ag,
                legacy: legacy_list,
                on_done: move |_| {
                    roll_ui.roster_modal.set(None);
                    roll_ui.bump_refresh();
                },
                on_close: move |_| roll_ui.roster_modal.set(None),
            }
        },
        RosterModalKind::UnlinkAlias(ag, alias) => rsx! {
            UnlinkAliasModal {
                agent: ag,
                alias,
                on_done: move |_| {
                    roll_ui.roster_modal.set(None);
                    roll_ui.bump_refresh();
                },
                on_close: move |_| roll_ui.roster_modal.set(None),
            }
        },
        RosterModalKind::RegisterChat => {
            let eligible: Vec<SessionSummaryDto> = all_sessions
                .into_iter()
                .filter(|s| {
                    !s.archived
                        && !s.elsewhere
                        && !roll_ui.is_session_attached(&s.session_id)
                })
                .collect();
            rsx! {
                div {
                    class: "fixed inset-0 z-50 bg-bg/70 grid place-items-center p-4",
                    onclick: move |_| roll_ui.roster_modal.set(None),
                    div {
                        class: "roster-register-chat-modal w-[520px] max-w-full rounded-[12px] border border-line2 bg-panel shadow-2xl p-4 flex flex-col gap-3 text-[12.5px]",
                        "data-dialog": "register-chat",
                        onclick: move |e| e.stop_propagation(),
                        div { class: "flex items-center justify-between",
                            span { class: "text-[14px] font-semibold text-fg-strong", "Register Existing Chat as Agent" }
                            button { r#type: "button", class: "text-muted hover:text-fg cursor-pointer px-1", onclick: move |_| roll_ui.roster_modal.set(None), "×" }
                        }
                        div { class: "text-[12px] text-muted",
                            "Pick any live or shut-down Pioneer chat below. Registration keeps the chat as-is with no Roll forced."
                        }
                        if eligible.is_empty() {
                            div { class: "px-3 py-5 text-center text-muted border border-line rounded-[8px] bg-bg/60",
                                "No unregistered live or shut-down Pioneer chats found."
                            }
                        } else {
                            div { class: "max-h-[320px] overflow-y-auto flex flex-col gap-1.5",
                                for s in eligible {
                                    {
                                        let sid = s.session_id.clone();
                                        let is_closed = s.state == Some(wire::SessionState::Closed);
                                        let title = privacy.text(&s.title);
                                        let folder = privacy.folder_name(&s.folder, &s.folder_name);
                                        rsx! {
                                            button {
                                                key: "reg-{sid}",
                                                r#type: "button",
                                                class: "roster-register-chat-row w-full text-left px-3 py-2 rounded-[8px] border border-line bg-bg hover:border-blue/60 flex items-center justify-between gap-2 cursor-pointer",
                                                onclick: move |_| roll_ui.open_convert_session(sid.clone(), false),
                                                div { class: "flex items-center gap-2 min-w-0",
                                                    span { class: if is_closed { "size-2 rounded-full bg-muted shrink-0" } else { "size-2 rounded-full bg-green shrink-0" } }
                                                    div { class: "min-w-0",
                                                        div { class: "text-fg-strong font-medium truncate", "{title}" }
                                                        div { class: "text-[11px] text-muted truncate", "{folder} · {s.agent}" }
                                                    }
                                                }
                                                span { class: "text-[10.5px] px-1.5 py-0.5 rounded bg-raised text-muted shrink-0",
                                                    if is_closed { "Shut down" } else { "Live" }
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

#[component]
fn AgentFormModal(
    existing: Option<AgentRecordDto>,
    sessions: Vec<SessionSummaryDto>,
    providers: Vec<ProviderDto>,
    on_saved: EventHandler<String>,
    on_close: EventHandler<()>,
) -> Element {
    let is_edit = existing.is_some();
    let privacy_on = crate::safeshare::on();
    let privacy = crate::features::privacy_hooks();
    if privacy_on {
        return rsx! {
            div {
                class: "fixed inset-0 z-50 bg-bg/70 grid place-items-center p-4",
                onclick: move |_| on_close.call(()),
                div {
                    class: "roster-agent-modal w-[480px] max-w-full rounded-[12px] border border-line2 bg-panel shadow-2xl p-4 flex flex-col gap-3 text-[12.5px]",
                    "data-dialog": if is_edit { "edit-agent" } else { "create-agent" },
                    "data-privacy-blocked": "yes",
                    onclick: move |e| e.stop_propagation(),
                    div { class: "flex items-center justify-between",
                        span { class: "text-[14px] font-semibold text-fg-strong",
                            if is_edit { "Edit Agent" } else { "New Agent" }
                        }
                        button { r#type: "button", class: "text-muted hover:text-fg cursor-pointer px-1", onclick: move |_| on_close.call(()), "×" }
                    }
                    div { class: "px-3 py-2.5 rounded-[8px] border border-line2 bg-bg/70 text-muted leading-relaxed",
                        "{api::privacy_edit_blocked_notice()}"
                    }
                    div { class: "flex justify-end",
                        button { r#type: "button", class: "h-8 px-3 rounded-[7px] border border-line2 bg-bg text-fg cursor-pointer", onclick: move |_| on_close.call(()), "Close" }
                    }
                }
            }
        };
    }
    let orig_mailbox = existing.as_ref().and_then(|a| a.mailbox.clone());
    let mut name = use_signal(|| existing.as_ref().map(|a| a.name.clone()).unwrap_or_default());
    let mut role = use_signal(|| existing.as_ref().and_then(|a| a.role.clone()).unwrap_or_default());
    let mut mission = use_signal(|| existing.as_ref().map(|a| a.core_mission.clone()).unwrap_or_default());
    let mut rules = use_signal(|| existing.as_ref().map(|a| a.additional_instructions.clone()).unwrap_or_default());
    let mut folder = use_signal(|| {
        existing
            .as_ref()
            .and_then(|a| a.folder.clone())
            .or_else(|| sessions.first().map(|s| s.folder.clone()))
            .unwrap_or_default()
    });
    let mut mailbox = use_signal(|| orig_mailbox.clone().unwrap_or_default());
    let mut provider = use_signal(|| {
        existing
            .as_ref()
            .and_then(|a| a.default_provider.clone())
            .or_else(|| providers.first().map(|p| p.id.clone()))
            .unwrap_or_default()
    });
    let mut err = use_signal(|| Option::<String>::None);
    let mut busy = use_signal(|| false);

    let mut folder_opts: Vec<String> = sessions.iter().map(|s| s.folder.clone()).collect();
    folder_opts.sort();
    folder_opts.dedup();
    if let Some(cur) = existing.as_ref().and_then(|a| a.folder.as_ref()) {
        if !folder_opts.contains(cur) {
            folder_opts.insert(0, cur.clone());
        }
    }

    let renaming_mailbox = is_edit
        && orig_mailbox.is_some()
        && !mailbox().trim().is_empty()
        && orig_mailbox.as_deref() != Some(mailbox().trim());

    let existing_id = existing.as_ref().map(|a| a.agent_id.clone());

    rsx! {
        div {
            class: "fixed inset-0 z-50 bg-bg/70 grid place-items-center p-4",
            onclick: move |_| on_close.call(()),
            div {
                class: "roster-agent-modal w-[560px] max-w-full max-h-[88vh] flex flex-col rounded-[12px] border border-line2 bg-panel shadow-2xl overflow-hidden",
                "data-dialog": if is_edit { "edit-agent" } else { "create-agent" },
                onclick: move |e| e.stop_propagation(),
                div { class: "shrink-0 h-11 px-4 border-b border-line flex items-center justify-between",
                    span { class: "text-[14px] font-semibold text-fg-strong",
                        if is_edit { "Edit Agent" } else { "New Agent" }
                    }
                    button { r#type: "button", class: "text-muted hover:text-fg cursor-pointer px-1", onclick: move |_| on_close.call(()), "×" }
                }
                div { class: "flex-1 overflow-y-auto p-4 flex flex-col gap-3 text-[12.5px]",
                    if let Some(e) = err() {
                        div { class: "px-3 py-2 rounded-[8px] bg-red/15 border border-red/40 text-red text-[12px]", "{api::mask_error(&privacy, &e)}" }
                    }
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                        div { class: "flex flex-col gap-1",
                            label { class: "text-[11.5px] font-medium text-muted", "Name (required)" }
                            crate::components::VoiceTextInput {
                                class: "agent-form-name h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg-strong outline-none focus:border-blue".to_owned(),
                                placeholder: "e.g. Pioneer Supervisor".to_owned(),
                                value: name(),
                                oninput: move |e: FormEvent| name.set(e.value()),
                            }
                        }
                        div { class: "flex flex-col gap-1",
                            label { class: "text-[11.5px] font-medium text-muted", "Role / Job Type" }
                            crate::components::VoiceTextInput {
                                class: "agent-form-role h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg outline-none focus:border-blue".to_owned(),
                                placeholder: "e.g. Engineering Supervisor".to_owned(),
                                value: role(),
                                oninput: move |e: FormEvent| role.set(e.value()),
                            }
                        }
                    }
                    div { class: "flex flex-col gap-1",
                        label { class: "text-[11.5px] font-medium text-muted", "Core Mission" }
                        crate::components::VoiceTextArea {
                            class: "agent-form-mission min-h-[68px] p-2.5 rounded-[7px] border border-line2 bg-bg text-fg text-[12.5px] leading-relaxed outline-none focus:border-blue resize-y".to_owned(),
                            placeholder: "2 to 3 lines describing this agent's ongoing mission".to_owned(),
                            value: mission(),
                            oninput: move |e: FormEvent| mission.set(e.value()),
                        }
                    }
                    div { class: "flex flex-col gap-1",
                        label { class: "text-[11.5px] font-medium text-muted", "Additional Instructions / Standing Rules" }
                        crate::components::VoiceTextArea {
                            class: "agent-form-rules min-h-[120px] p-2.5 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] leading-relaxed outline-none focus:border-blue resize-y".to_owned(),
                            placeholder: "Workflow rules, approval boundaries, output standards (carried across every Roll)".to_owned(),
                            value: rules(),
                            oninput: move |e: FormEvent| rules.set(e.value()),
                        }
                    }
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                        if !is_edit {
                            div { class: "flex flex-col gap-1",
                                label { class: "text-[11.5px] font-medium text-muted", "Workspace Folder" }
                                crate::components::VoiceTextInput {
                                    class: "agent-form-folder h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg font-mono text-[11.5px] outline-none focus:border-blue".to_owned(),
                                    placeholder: "/path/to/workspace".to_owned(),
                                    value: folder(),
                                    oninput: move |e: FormEvent| folder.set(e.value()),
                                }
                            }
                        }
                        div { class: "flex flex-col gap-1",
                            label { class: "text-[11.5px] font-medium text-muted", "Mailbox (optional)" }
                            crate::components::VoiceTextInput {
                                class: "agent-form-mailbox h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg font-mono text-[11.5px] outline-none focus:border-blue".to_owned(),
                                placeholder: "e.g. pioneer-supervisor".to_owned(),
                                value: mailbox(),
                                oninput: move |e: FormEvent| mailbox.set(e.value()),
                            }
                            if renaming_mailbox {
                                div { class: "text-[11px] text-blue", "Mail to the old address still routes here." }
                            }
                        }
                        div { class: "flex flex-col gap-1",
                            label { class: "text-[11.5px] font-medium text-muted", "Default AI Provider" }
                            select {
                                class: "agent-form-provider h-8 px-2 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] outline-none focus:border-blue",
                                value: "{provider}",
                                onchange: move |e| provider.set(e.value()),
                                for p in &providers {
                                    option { key: "{p.id}", value: "{p.id}", "{p.label}" }
                                }
                            }
                        }
                    }
                }
                div { class: "shrink-0 px-4 py-3 border-t border-line flex items-center justify-end gap-2",
                    button {
                        r#type: "button",
                        class: "h-8 px-3 rounded-[7px] border border-line2 bg-bg text-muted text-[12px] cursor-pointer hover:text-fg",
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        disabled: busy(),
                        class: "agent-form-save h-8 px-3.5 rounded-[7px] bg-blue text-accent-ink font-semibold text-[12px] cursor-pointer hover:brightness-110 disabled:opacity-50",
                        onclick: move |_| {
                            let n = name.peek().trim().to_owned();
                            let r = role.peek().trim().to_owned();
                            let m = mission.peek().clone();
                            let u = rules.peek().clone();
                            let f = folder.peek().trim().to_owned();
                            let mb = mailbox.peek().trim().to_owned();
                            let p = provider.peek().trim().to_owned();
                            let eid = existing_id.clone();
                            busy.set(true);
                            err.set(None);
                            spawn(async move {
                                let res = if let Some(aid) = eid {
                                    api::post_feature(
                                        wire::devflags::ROLL_AGENT_PREVIEW,
                                        "agents_update",
                                        &json!({
                                            "agent_id": aid,
                                            "name": n,
                                            "role": if r.is_empty() { Value::Null } else { json!(r) },
                                            "core_mission": m,
                                            "additional_instructions": u,
                                            "mailbox": if mb.is_empty() { Value::Null } else { json!(mb) },
                                            "default_provider": if p.is_empty() { Value::Null } else { json!(p) },
                                        }),
                                    )
                                    .await
                                } else {
                                    api::post_feature(
                                        wire::devflags::ROLL_AGENT_PREVIEW,
                                        "agents_create",
                                        &json!({
                                            "name": n,
                                            "role": if r.is_empty() { Value::Null } else { json!(r) },
                                            "core_mission": m,
                                            "additional_instructions": u,
                                            "folder": if f.is_empty() { Value::Null } else { json!(f) },
                                            "mailbox": if mb.is_empty() { Value::Null } else { json!(mb) },
                                            "default_provider": if p.is_empty() { Value::Null } else { json!(p) },
                                        }),
                                    )
                                    .await
                                };
                                busy.set(false);
                                match res {
                                    Ok(v) => {
                                        let aid = v["agent"]["agent_id"].as_str().unwrap_or("").to_owned();
                                        on_saved.call(aid);
                                    }
                                    Err(e) => err.set(Some(e.message)),
                                }
                            });
                        },
                        if is_edit { "Save changes" } else { "Create Agent" }
                    }
                }
            }
        }
    }
}

#[component]
fn RetireAgentModal(
    agent: AgentRecordDto,
    on_done: EventHandler<()>,
    on_close: EventHandler<()>,
) -> Element {
    let privacy = crate::features::privacy_hooks();
    let (shown_name, shown_mb) =
        api::mask_confirm_subject(&privacy, &agent.name, agent.mailbox.as_deref());
    let mut action = use_signal(|| "pause".to_owned());
    let mut err = use_signal(|| Option::<String>::None);
    let mut busy = use_signal(|| false);
    let aid = agent.agent_id.clone();

    rsx! {
        div { class: "fixed inset-0 z-50 bg-bg/70 grid place-items-center p-4", onclick: move |_| on_close.call(()),
            div { class: "w-[460px] max-w-full rounded-[12px] border border-line2 bg-panel shadow-2xl p-4 flex flex-col gap-3 text-[12.5px]",
                "data-dialog": "retire-agent",
                onclick: move |e| e.stop_propagation(),
                div { class: "text-[14px] font-semibold text-fg-strong", "Retire {shown_name}?" }
                div { class: "text-muted leading-relaxed",
                    "Archiving this Agent card keeps all past chats in Archive and Memory."
                }
                if let Some(ref mb) = shown_mb {
                    div { class: "flex flex-col gap-2 pt-1",
                        label { class: "flex items-start gap-2 p-2.5 rounded-[8px] border border-line2 bg-bg cursor-pointer",
                            input { r#type: "radio", name: "mb_act", checked: action() == "pause", onchange: move |_| action.set("pause".into()) }
                            div {
                                div { class: "font-medium text-fg-strong", "Pause mailbox (@{mb}) (default)" }
                                div { class: "text-[11.5px] text-muted", "Keeps the address reserved while Agent Roster & Roll is ON; waiting files stay untouched on disk." }
                            }
                        }
                        label { class: "flex items-start gap-2 p-2.5 rounded-[8px] border border-line2 bg-bg cursor-pointer",
                            input { r#type: "radio", name: "mb_act", checked: action() == "release", onchange: move |_| action.set("release".into()) }
                            div {
                                div { class: "font-medium text-fg-strong", "Release mailbox name (@{mb})" }
                                div { class: "text-[11.5px] text-muted", "Blocked if any undelivered or held mail is waiting. Any forwarding aliases for this mailbox are cleared." }
                            }
                        }
                    }
                }
                if let Some(e) = err() {
                    div { class: "px-3 py-2 rounded-[8px] bg-red/15 border border-red/40 text-red text-[12px]", "{api::mask_error(&privacy, &e)}" }
                }
                div { class: "flex justify-end gap-2 pt-1",
                    button { r#type: "button", class: "h-8 px-3 rounded-[7px] border border-line2 bg-bg text-muted cursor-pointer", onclick: move |_| on_close.call(()), "Cancel" }
                    button {
                        r#type: "button",
                        disabled: busy(),
                        class: "retire-confirm-btn h-8 px-3.5 rounded-[7px] bg-yellow text-bg font-semibold cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            let aid = aid.clone();
                            let act = action.peek().clone();
                            busy.set(true);
                            err.set(None);
                            spawn(async move {
                                let res = api::post_feature(
                                    wire::devflags::ROLL_AGENT_PREVIEW,
                                    "agents_retire",
                                    &json!({ "agent_id": aid, "mailbox_action": act }),
                                )
                                .await;
                                busy.set(false);
                                match res {
                                    Ok(_) => on_done.call(()),
                                    Err(e) => err.set(Some(e.message)),
                                }
                            });
                        },
                        "Retire Agent"
                    }
                }
            }
        }
    }
}

#[component]
fn DeleteAgentModal(
    agent: AgentRecordDto,
    on_done: EventHandler<()>,
    on_close: EventHandler<()>,
) -> Element {
    let privacy = crate::features::privacy_hooks();
    let (shown_name, _) = api::mask_confirm_subject(&privacy, &agent.name, None);
    let mut err = use_signal(|| Option::<String>::None);
    let mut busy = use_signal(|| false);
    let aid = agent.agent_id.clone();

    rsx! {
        div { class: "fixed inset-0 z-50 bg-bg/70 grid place-items-center p-4", onclick: move |_| on_close.call(()),
            div { class: "w-[440px] max-w-full rounded-[12px] border border-line2 bg-panel shadow-2xl p-4 flex flex-col gap-3 text-[12.5px]",
                "data-dialog": "delete-agent",
                onclick: move |e| e.stop_propagation(),
                div { class: "text-[14px] font-semibold text-fg-strong", "Delete {shown_name}?" }
                div { class: "text-muted leading-relaxed",
                    "Past chats stay in Archive and Memory. Mailbox name and any forwarding aliases are released (blocked if any undelivered or held mail is waiting)."
                }
                if let Some(e) = err() {
                    div { class: "px-3 py-2 rounded-[8px] bg-red/15 border border-red/40 text-red text-[12px]", "{api::mask_error(&privacy, &e)}" }
                }
                div { class: "flex justify-end gap-2 pt-1",
                    button { r#type: "button", class: "h-8 px-3 rounded-[7px] border border-line2 bg-bg text-muted cursor-pointer", onclick: move |_| on_close.call(()), "Cancel" }
                    button {
                        r#type: "button",
                        disabled: busy(),
                        class: "delete-confirm-btn h-8 px-3.5 rounded-[7px] bg-red text-bg font-semibold cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            let aid = aid.clone();
                            busy.set(true);
                            err.set(None);
                            spawn(async move {
                                let res = api::post_feature(
                                    wire::devflags::ROLL_AGENT_PREVIEW,
                                    "agents_delete",
                                    &json!({ "agent_id": aid }),
                                )
                                .await;
                                busy.set(false);
                                match res {
                                    Ok(_) => on_done.call(()),
                                    Err(e) => err.set(Some(e.message)),
                                }
                            });
                        },
                        "Delete Agent"
                    }
                }
            }
        }
    }
}

#[component]
fn AttachSessionModal(
    agent: AgentRecordDto,
    sessions: Vec<SessionSummaryDto>,
    on_done: EventHandler<()>,
    on_close: EventHandler<()>,
) -> Element {
    let privacy = crate::features::privacy_hooks();
    let privacy_on = crate::safeshare::on();
    if privacy_on {
        return rsx! {
            div { class: "fixed inset-0 z-50 bg-bg/70 grid place-items-center p-4", onclick: move |_| on_close.call(()),
                div {
                    class: "w-[440px] max-w-full rounded-[12px] border border-line2 bg-panel shadow-2xl p-4 flex flex-col gap-3 text-[12.5px]",
                    "data-dialog": "attach-session",
                    "data-privacy-blocked": "yes",
                    onclick: move |e| e.stop_propagation(),
                    div { class: "text-[14px] font-semibold text-fg-strong", "Attach same-folder chat" }
                    div { class: "px-3 py-2.5 rounded-[8px] border border-line2 bg-bg/70 text-muted", "{api::privacy_edit_blocked_notice()}" }
                    div { class: "flex justify-end",
                        button { r#type: "button", class: "h-8 px-3 rounded-[7px] border border-line2 bg-bg text-fg cursor-pointer", onclick: move |_| on_close.call(()), "Close" }
                    }
                }
            }
        };
    }
    let mut err = use_signal(|| Option::<String>::None);
    let aid = agent.agent_id.clone();
    let eligible: Vec<SessionSummaryDto> = sessions
        .into_iter()
        .filter(|s| {
            !agent.sessions.iter().any(|x| x.session_id == s.session_id)
                && agent.folder.as_deref().is_none_or(|f| f == s.folder)
        })
        .collect();

    rsx! {
        div { class: "fixed inset-0 z-50 bg-bg/70 grid place-items-center p-4", onclick: move |_| on_close.call(()),
            div { class: "w-[480px] max-w-full max-h-[75vh] flex flex-col rounded-[12px] border border-line2 bg-panel shadow-2xl overflow-hidden text-[12.5px]",
                "data-dialog": "attach-session",
                onclick: move |e| e.stop_propagation(),
                div { class: "shrink-0 h-11 px-4 border-b border-line flex items-center justify-between",
                    span { class: "text-[14px] font-semibold text-fg-strong", "Attach same-folder chat" }
                    button { r#type: "button", class: "text-muted hover:text-fg cursor-pointer px-1", onclick: move |_| on_close.call(()), "×" }
                }
                div { class: "flex-1 overflow-y-auto p-3 flex flex-col gap-1.5",
                    if let Some(e) = err() {
                        div { class: "px-3 py-2 rounded-[8px] bg-red/15 border border-red/40 text-red text-[12px]", "{api::mask_error(&privacy, &e)}" }
                    }
                    if eligible.is_empty() {
                        div { class: "p-3 text-muted", "No unattached chats found in this agent's folder." }
                    } else {
                        for s in eligible {
                            {
                                let aid2 = aid.clone();
                                let sid2 = s.session_id.clone();
                                rsx! {
                                    button {
                                        key: "{s.session_id}",
                                        r#type: "button",
                                        class: "flex items-center justify-between gap-2 px-3 py-2 rounded-[8px] border border-line2 bg-bg hover:border-blue text-left cursor-pointer",
                                        onclick: move |_| {
                                            let aid3 = aid2.clone();
                                            let sid3 = sid2.clone();
                                            spawn(async move {
                                                match api::post_feature(
                                                    wire::devflags::ROLL_AGENT_PREVIEW,
                                                    "agents_attach_session",
                                                    &json!({ "agent_id": aid3, "session_id": sid3, "set_active": true }),
                                                )
                                                .await
                                                {
                                                    Ok(_) => on_done.call(()),
                                                    Err(e) => err.set(Some(e.message)),
                                                }
                                            });
                                        },
                                        div { class: "min-w-0 flex-1",
                                            div { class: "text-fg-strong font-medium truncate", "{crate::features::privacy_hooks().text(&s.title)}" }
                                            div { class: "text-[11px] text-faint font-mono truncate", "{s.agent} · {crate::features::privacy_hooks().folder_name(&s.folder, &s.folder_name)}" }
                                        }
                                        span { class: "text-[11.5px] text-blue shrink-0", "Attach" }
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
fn MigrateLegacyModal(
    legacy: Vec<LegacyMailboxDto>,
    on_done: EventHandler<()>,
    on_close: EventHandler<()>,
) -> Element {
    let privacy = crate::features::privacy_hooks();
    let privacy_on = crate::safeshare::on();
    let mut err = use_signal(|| Option::<String>::None);
    let mut migrated = use_signal(BTreeSet::<String>::new);

    if privacy_on {
        return rsx! {
            div { class: "fixed inset-0 z-50 bg-bg/70 grid place-items-center p-4", onclick: move |_| on_close.call(()),
                div {
                    class: "w-[460px] max-w-full rounded-[12px] border border-line2 bg-panel shadow-2xl p-4 flex flex-col gap-3 text-[12.5px]",
                    "data-dialog": "migrate-legacy-mailboxes",
                    "data-privacy-blocked": "yes",
                    onclick: move |e| e.stop_propagation(),
                    div { class: "text-[14px] font-semibold text-fg-strong", "Assign existing mailboxes" }
                    div { class: "px-3 py-2.5 rounded-[8px] border border-line2 bg-bg/70 text-muted", "{api::privacy_edit_blocked_notice()}" }
                    div { class: "flex justify-end",
                        button { r#type: "button", class: "h-8 px-3 rounded-[7px] border border-line2 bg-bg text-fg cursor-pointer", onclick: move |_| on_close.call(()), "Close" }
                    }
                }
            }
        };
    }

    rsx! {
        div { class: "fixed inset-0 z-50 bg-bg/70 grid place-items-center p-4", onclick: move |_| on_close.call(()),
            div { class: "w-[520px] max-w-full max-h-[80vh] flex flex-col rounded-[12px] border border-line2 bg-panel shadow-2xl overflow-hidden text-[12.5px]",
                "data-dialog": "migrate-legacy-mailboxes",
                onclick: move |e| e.stop_propagation(),
                div { class: "shrink-0 h-11 px-4 border-b border-line flex items-center justify-between",
                    span { class: "text-[14px] font-semibold text-fg-strong", "Assign existing mailboxes to Agents" }
                    button { r#type: "button", class: "text-muted hover:text-fg cursor-pointer px-1", onclick: move |_| on_close.call(()), "×" }
                }
                div { class: "flex-1 overflow-y-auto p-3 flex flex-col gap-2",
                    div { class: "text-[12px] text-muted px-1",
                        "Each mailbox adopts cleanly into a Registered Agent while preserving its forwarding aliases and delivery ledger."
                    }
                    if let Some(e) = err() {
                        div { class: "px-3 py-2 rounded-[8px] bg-red/15 border border-red/40 text-red text-[12px]", "{api::mask_error(&privacy, &e)}" }
                    }
                    for item in legacy {
                        {
                            let privacy = crate::features::privacy_hooks();
                            let done = migrated.read().contains(&item.name);
                            let mb = item.name.clone();
                            let title = item.chat_title.clone();
                            let mb_shown = privacy.text(&item.name);
                            let title_shown = privacy.text(&item.chat_title);
                            let folder_shown = item
                                .folder
                                .as_deref()
                                .map(|f| privacy.folder_name(f, item.folder_name.as_deref().unwrap_or(f)))
                                .unwrap_or_else(|| "unassigned".to_owned());
                            rsx! {
                                div {
                                    key: "{item.name}",
                                    class: "flex items-center justify-between gap-3 px-3 py-2.5 rounded-[8px] border border-line2 bg-bg",
                                    div { class: "min-w-0 flex-1",
                                        div { class: "flex items-center gap-2",
                                            span { class: "font-mono text-fg-strong font-medium", "@{mb_shown}" }
                                            if !item.aliases.is_empty() {
                                                span { class: "text-[11px] text-faint", "(+{item.aliases.len()} aliases)" }
                                            }
                                        }
                                        div { class: "text-[11.5px] text-muted truncate",
                                            "{title_shown} · {folder_shown}"
                                        }
                                    }
                                    if done {
                                        span { class: "text-green text-[11.5px] font-medium shrink-0", "Assigned" }
                                    } else {
                                        button {
                                            r#type: "button",
                                            class: "migrate-one-btn h-7 px-2.5 rounded-[6px] bg-blue text-accent-ink font-semibold text-[11.5px] cursor-pointer shrink-0",
                                            "data-mailbox": "{item.name}",
                                            onclick: move |_| {
                                                let mb2 = mb.clone();
                                                let t2 = title.clone();
                                                err.set(None);
                                                spawn(async move {
                                                    match api::post_feature(
                                                        wire::devflags::ROLL_AGENT_PREVIEW,
                                                        "mailboxes_migrate",
                                                        &json!({ "mailbox": mb2, "name": t2 }),
                                                    )
                                                    .await
                                                    {
                                                        Ok(_) => {
                                                            migrated.write().insert(mb2);
                                                            on_done.call(());
                                                        }
                                                        Err(e) => err.set(Some(e.message)),
                                                    }
                                                });
                                            },
                                            "Assign Agent"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "shrink-0 px-4 py-2.5 border-t border-line flex justify-end",
                    button { r#type: "button", class: "h-8 px-3 rounded-[7px] border border-line2 bg-bg text-fg cursor-pointer", onclick: move |_| on_close.call(()), "Done" }
                }
            }
        }
    }
}

#[component]
fn MergeMailboxesModal(
    agent: AgentRecordDto,
    legacy: Vec<LegacyMailboxDto>,
    on_done: EventHandler<()>,
    on_close: EventHandler<()>,
) -> Element {
    let privacy_on = crate::safeshare::on();
    let privacy = crate::features::privacy_hooks();
    let (shown_agent_name, _) = api::mask_confirm_subject(&privacy, &agent.name, None);

    if privacy_on {
        return rsx! {
            div { class: "fixed inset-0 z-50 bg-bg/70 grid place-items-center p-4", onclick: move |_| on_close.call(()),
                div {
                    class: "w-[480px] max-w-full rounded-[12px] border border-line2 bg-panel shadow-2xl p-4 flex flex-col gap-3 text-[12.5px]",
                    "data-dialog": "merge-mailboxes",
                    "data-privacy-blocked": "yes",
                    onclick: move |e| e.stop_propagation(),
                    div { class: "flex items-center justify-between",
                        span { class: "text-[14px] font-semibold text-fg-strong", "Merge mailboxes" }
                        button { r#type: "button", class: "text-muted hover:text-fg cursor-pointer px-1", onclick: move |_| on_close.call(()), "×" }
                    }
                    div { class: "px-3 py-2.5 rounded-[8px] border border-line2 bg-bg/70 text-muted leading-relaxed",
                        "{api::privacy_edit_blocked_notice()}"
                    }
                    div { class: "flex justify-end",
                        button { r#type: "button", class: "h-8 px-3 rounded-[7px] border border-line2 bg-bg text-fg cursor-pointer", onclick: move |_| on_close.call(()), "Close" }
                    }
                }
            }
        };
    }

    let mut selected_sources = use_signal(BTreeSet::<String>::new);
    let mut canonical_name = use_signal(|| agent.mailbox.clone().unwrap_or_default());
    let mut skip_unread_backlog = use_signal(|| false);
    let mut confirm_cross_project = use_signal(|| false);
    let mut need_cross_confirm = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut err = use_signal(|| Option::<String>::None);

    let mut candidate_names: Vec<String> = Vec::new();
    if let Some(ref cur) = agent.mailbox {
        candidate_names.push(cur.clone());
    }
    for s in selected_sources.read().iter() {
        if !candidate_names.contains(s) {
            candidate_names.push(s.clone());
        }
    }
    let aid = agent.agent_id.clone();

    rsx! {
        div { class: "fixed inset-0 z-50 bg-bg/70 grid place-items-center p-4", onclick: move |_| on_close.call(()),
            div {
                class: "w-[540px] max-w-full max-h-[85vh] flex flex-col rounded-[12px] border border-line2 bg-panel shadow-2xl overflow-hidden text-[12.5px]",
                "data-dialog": "merge-mailboxes",
                onclick: move |e| e.stop_propagation(),
                div { class: "shrink-0 h-11 px-4 border-b border-line flex items-center justify-between",
                    span { class: "text-[14px] font-semibold text-fg-strong", "Merge mailboxes into {shown_agent_name}" }
                    button { r#type: "button", class: "text-muted hover:text-fg cursor-pointer px-1", onclick: move |_| on_close.call(()), "×" }
                }
                div { class: "flex-1 overflow-y-auto p-4 flex flex-col gap-3",
                    div { class: "text-[12px] text-muted",
                        "Select unmerged mailboxes to fold into this Agent as forwarding aliases. Choose which name becomes the canonical primary address."
                    }
                    if legacy.is_empty() {
                        div { class: "p-3 rounded-[8px] border border-line bg-bg text-muted",
                            "No unmerged legacy mailboxes are available to absorb."
                        }
                    } else {
                        div { class: "flex flex-col gap-1.5",
                            for item in &legacy {
                                {
                                    let mb = item.name.clone();
                                    let checked = selected_sources.read().contains(&mb);
                                    let mb_chk = mb.clone();
                                    rsx! {
                                        label {
                                            key: "merge-src-{mb}",
                                            class: "flex items-center justify-between gap-2 px-3 py-2 rounded-[8px] border border-line2 bg-bg cursor-pointer",
                                            div { class: "flex items-center gap-2 min-w-0",
                                                input {
                                                    r#type: "checkbox",
                                                    checked: checked,
                                                    onchange: move |e| {
                                                        let mut set = selected_sources.write();
                                                        if e.checked() {
                                                            set.insert(mb_chk.clone());
                                                            if canonical_name.peek().trim().is_empty() {
                                                                canonical_name.set(mb_chk.clone());
                                                            }
                                                        } else {
                                                            set.remove(&mb_chk);
                                                        }
                                                    },
                                                }
                                                span { class: "font-mono text-fg-strong font-medium", "@{privacy.text(&item.name)}" }
                                                span { class: "text-[11px] text-muted truncate", "{privacy.text(&item.chat_title)}" }
                                            }
                                            if item.pending_count > 0 {
                                                span { class: "text-[11px] text-yellow font-mono shrink-0", "{item.pending_count} unread" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Canonical primary mailbox name selection
                    div { class: "flex flex-col gap-1",
                        label { class: "text-[11.5px] font-medium text-muted", "Canonical mailbox name" }
                        if !candidate_names.is_empty() {
                            div { class: "flex flex-wrap gap-1.5 mb-1",
                                for cand in &candidate_names {
                                    {
                                        let is_sel = canonical_name() == *cand;
                                        let c2 = cand.clone();
                                        rsx! {
                                            button {
                                                key: "cand-{cand}",
                                                r#type: "button",
                                                class: if is_sel {
                                                    "px-2 py-1 rounded-[6px] border border-blue bg-blue/15 text-blue font-mono text-[11.5px] cursor-pointer"
                                                } else {
                                                    "px-2 py-1 rounded-[6px] border border-line2 bg-bg text-fg font-mono text-[11.5px] cursor-pointer"
                                                },
                                                onclick: move |_| canonical_name.set(c2.clone()),
                                                "@{privacy.text(cand)}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        input {
                            r#type: "text",
                            class: "merge-canonical-input h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg font-mono text-[12px] outline-none focus:border-blue",
                            maxlength: "40",
                            placeholder: "Canonical primary mailbox handle",
                            value: "{canonical_name}",
                            oninput: move |e| canonical_name.set(e.value()),
                        }
                    }

                    label { class: "flex items-start gap-2 p-2.5 rounded-[8px] border border-line2 bg-bg cursor-pointer",
                        input {
                            r#type: "checkbox",
                            class: "merge-skip-backlog-checkbox mt-0.5",
                            checked: skip_unread_backlog(),
                            onchange: move |e| skip_unread_backlog.set(e.checked()),
                        }
                        div {
                            div { class: "font-medium text-fg-strong", "Skip unread backlog" }
                            div { class: "text-[11.5px] text-muted", "Advance alias watermarks to now and file existing unread messages in merged folders to done/ instead of delivering them." }
                        }
                    }

                    if need_cross_confirm() {
                        label { class: "flex items-center gap-2 p-2.5 rounded-[8px] border border-yellow/50 bg-yellow/10 text-yellow cursor-pointer",
                            input {
                                r#type: "checkbox",
                                checked: confirm_cross_project(),
                                onchange: move |e| confirm_cross_project.set(e.checked()),
                            }
                            span { "Confirm cross-project mailbox merge" }
                        }
                    }

                    if let Some(e) = err() {
                        div { class: "px-3 py-2 rounded-[8px] bg-red/15 border border-red/40 text-red text-[12px]", "{api::mask_error(&privacy, &e)}" }
                    }
                }
                div { class: "shrink-0 px-4 py-3 border-t border-line flex justify-end gap-2",
                    button { r#type: "button", class: "h-8 px-3 rounded-[7px] border border-line2 bg-bg text-muted cursor-pointer", onclick: move |_| on_close.call(()), "Cancel" }
                    button {
                        r#type: "button",
                        disabled: busy() || selected_sources.read().is_empty() || canonical_name().trim().is_empty(),
                        class: "merge-confirm-btn h-8 px-3.5 rounded-[7px] bg-blue text-accent-ink font-semibold cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            let aid2 = aid.clone();
                            let srcs: Vec<String> = selected_sources.peek().iter().cloned().collect();
                            let canon = canonical_name.peek().trim().to_owned();
                            let skip = *skip_unread_backlog.peek();
                            let cross = *confirm_cross_project.peek();
                            busy.set(true);
                            err.set(None);
                            spawn(async move {
                                let body = json!({
                                    "agent_id": aid2,
                                    "sources": srcs,
                                    "canonical_name": canon,
                                    "skip_unread_backlog": skip,
                                    "confirm_cross_project": cross,
                                    "window": crate::link::window_id(),
                                });
                                match api::post_feature(
                                    wire::devflags::ROLL_AGENT_PREVIEW,
                                    "mailboxes_merge",
                                    &body,
                                )
                                .await
                                {
                                    Ok(_) => {
                                        busy.set(false);
                                        on_done.call(());
                                    }
                                    Err(e) => {
                                        busy.set(false);
                                        if e.code.as_deref() == Some("CROSS_PROJECT_CONFIRM_REQUIRED") {
                                            need_cross_confirm.set(true);
                                        }
                                        err.set(Some(e.message));
                                    }
                                }
                            });
                        },
                        if busy() { "Merging…" } else { "Merge mailboxes" }
                    }
                }
            }
        }
    }
}

#[component]
fn UnlinkAliasModal(
    agent: AgentRecordDto,
    alias: String,
    on_done: EventHandler<()>,
    on_close: EventHandler<()>,
) -> Element {
    let privacy = crate::features::privacy_hooks();
    let privacy_on = crate::safeshare::on();
    let (shown_name, shown_alias) = api::mask_confirm_subject(&privacy, &agent.name, Some(&alias));
    let shown_alias = shown_alias.unwrap_or_default();

    if privacy_on {
        return rsx! {
            div { class: "fixed inset-0 z-50 bg-bg/70 grid place-items-center p-4", onclick: move |_| on_close.call(()),
                div {
                    class: "w-[440px] max-w-full rounded-[12px] border border-line2 bg-panel shadow-2xl p-4 flex flex-col gap-3 text-[12.5px]",
                    "data-dialog": "unlink-alias",
                    "data-privacy-blocked": "yes",
                    onclick: move |e| e.stop_propagation(),
                    div { class: "text-[14px] font-semibold text-fg-strong", "Unlink alias" }
                    div { class: "px-3 py-2.5 rounded-[8px] border border-line2 bg-bg/70 text-muted", "{api::privacy_edit_blocked_notice()}" }
                    div { class: "flex justify-end",
                        button { r#type: "button", class: "h-8 px-3 rounded-[7px] border border-line2 bg-bg text-fg cursor-pointer", onclick: move |_| on_close.call(()), "Close" }
                    }
                }
            }
        };
    }

    let mut pending_count = use_signal(|| Option::<usize>::None);
    let mut can_file_to_done = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut err = use_signal(|| Option::<String>::None);
    let aid = agent.agent_id.clone();

    let run_unlink = {
        let aid = aid.clone();
        let alias = alias.clone();
        move |file_remaining: bool| {
            let aid2 = aid.clone();
            let alias2 = alias.clone();
            busy.set(true);
            err.set(None);
            spawn(async move {
                match api::post_feature(
                    wire::devflags::ROLL_AGENT_PREVIEW,
                    "mailboxes_unlink_alias",
                    &json!({
                        "agent_id": aid2,
                        "alias": alias2,
                        "file_remaining_to_done": file_remaining,
                        "window": crate::link::window_id(),
                    }),
                )
                .await
                {
                    Ok(_) => {
                        busy.set(false);
                        on_done.call(());
                    }
                    Err(e) if e.code.as_deref() == Some("ALIAS_PENDING") => {
                        busy.set(false);
                        let rem = e
                            .detail
                            .as_ref()
                            .and_then(|d| d["remaining"].as_u64())
                            .unwrap_or(0) as usize;
                        let can_file = e
                            .detail
                            .as_ref()
                            .and_then(|d| d["can_file_to_done"].as_bool())
                            .unwrap_or(false);
                        pending_count.set(Some(rem));
                        can_file_to_done.set(can_file);
                        err.set(Some(e.message));
                    }
                    Err(e) => {
                        busy.set(false);
                        err.set(Some(e.message));
                    }
                }
            });
        }
    };
    let mut run_step1 = run_unlink.clone();
    let mut run_step2 = run_unlink.clone();

    rsx! {
        div { class: "fixed inset-0 z-50 bg-bg/70 grid place-items-center p-4", onclick: move |_| on_close.call(()),
            div {
                class: "w-[460px] max-w-full rounded-[12px] border border-line2 bg-panel shadow-2xl p-4 flex flex-col gap-3 text-[12.5px]",
                "data-dialog": "unlink-alias",
                onclick: move |e| e.stop_propagation(),
                div { class: "text-[14px] font-semibold text-fg-strong", "Unlink @{shown_alias} from {shown_name}?" }
                div { class: "text-muted leading-relaxed",
                    "New messages addressed to @{shown_alias} will no longer route to this Agent."
                }
                if let Some(e) = err() {
                    div { class: "px-3 py-2 rounded-[8px] bg-red/15 border border-red/40 text-red text-[12px]", "{api::mask_error(&privacy, &e)}" }
                }
                if let Some(n) = pending_count() {
                    div { class: "p-2.5 rounded-[8px] border border-yellow/50 bg-yellow/10 text-[12px] flex flex-col gap-2",
                        div { class: "text-yellow font-medium",
                            "{n} message file(s) still sit in this alias folder."
                        }
                        if can_file_to_done() {
                            button {
                                r#type: "button",
                                disabled: busy(),
                                class: "unlink-file-done-btn self-start h-7 px-3 rounded-[6px] bg-yellow text-bg font-semibold text-[11.5px] cursor-pointer disabled:opacity-50",
                                onclick: move |_| run_step2(true),
                                "File the {n} remaining messages to done/ and unlink"
                            }
                        } else {
                            div { class: "text-muted text-[11.5px]",
                                "Cannot file remaining messages automatically while mail delivery is off or messages are in flight."
                            }
                        }
                    }
                }
                div { class: "flex justify-end gap-2 pt-1",
                    button { r#type: "button", class: "h-8 px-3 rounded-[7px] border border-line2 bg-bg text-muted cursor-pointer", onclick: move |_| on_close.call(()), "Cancel" }
                    if pending_count().is_none() {
                        button {
                            r#type: "button",
                            disabled: busy(),
                            class: "unlink-confirm-btn h-8 px-3.5 rounded-[7px] bg-red text-bg font-semibold cursor-pointer disabled:opacity-50",
                            onclick: move |_| run_step1(false),
                            if busy() { "Unlinking…" } else { "Unlink alias" }
                        }
                    }
                }
            }
        }
    }
}
