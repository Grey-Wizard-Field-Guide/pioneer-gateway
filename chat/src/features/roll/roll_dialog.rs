//! Quick-to-Advanced 2-step Roll Dialog (`roll-agent-preview`).
//!
//! 1. AI Provider at top — renders every provider's existing Pioneer Editor icon (`AgentIcon`),
//!    `Stay` vs `Switch`, working-memory window, and cross-provider switch notice.
//! 2. Memory Handoff — `Light | Balanced | Deep`, 1-line token readout & bar reflecting the
//!    selected provider's window, `Cap: <Token Max>`, and raw unsummarized count when applicable.
//! 3. `Advanced` pull-down — collapsed by default when unchanged; auto-opens on any instruction
//!    change (`Role`, `Core Mission`, or `Standing Rules`) with an amber banner, full-height
//!    vertically resizable (`resize-y`) Standing Rules editor, real same-folder session checkboxes,
//!    per-session `Inspect / tune`, and `Preview full assembled handoff`.
//! 4. `Start Fresh Session` — zero modal task prompt; opens ready in the normal chat composer,
//!    and reloads + auto-opens `Advanced` if `409 INSTRUCTIONS_CHANGED` fires concurrently.

use std::collections::{BTreeMap, BTreeSet};

use agent_client_protocol_schema::v1::SessionId;
use dioxus::prelude::*;
use serde_json::{Value, json};

use crate::components::{AgentIcon, PaneCtx};
use crate::model::ChatIntent;

use super::api::{
    self, RollPreviewDto, RollSessionPreviewDto, format_commas, format_window,
};
use super::{RollTarget, RollUiCtx};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct LocalSessionOverride {
    mode: String,
    budget: Option<u32>,
    start: Option<u32>,
    end: Option<u32>,
    edited_excerpt: Option<String>,
}

#[component]
pub fn RollDialogHost() -> Element {
    let mut roll_ui = use_context::<RollUiCtx>();
    let roll_on = try_consume_context::<crate::components::open_box::OpenCtx>()
        .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::ROLL_AGENT_PREVIEW));

    // Refresh attached sessions (Active + Retired) strictly when `roll-agent-preview` is ON
    // and `refresh_tick` changes (zero per-render network calls, zero calls while Flag OFF).
    use_effect(move || {
        let _t = (roll_ui.refresh_tick)();
        if !roll_on {
            roll_ui.attached_sessions.write().clear();
            roll_ui.convert_target.set(None);
            roll_ui.primary_confirm_session.set(None);
            roll_ui.roll_target.set(None);
            roll_ui.roster_modal.set(None);
            return;
        }
        spawn(async move {
            if let Ok(v) = api::get_feature(wire::devflags::ROLL_AGENT_PREVIEW, "agents_list").await {
                if let Ok(agents) = serde_json::from_value::<Vec<api::AgentRecordDto>>(v["agents"].clone()) {
                    let mut set = std::collections::HashSet::new();
                    for a in agents {
                        if let Some(sid) = a.active_session_id {
                            set.insert(sid);
                        }
                        for s in a.sessions {
                            set.insert(s.session_id);
                        }
                    }
                    roll_ui.attached_sessions.set(set);
                }
            }
        });
    });

    if !roll_on {
        return rsx! {};
    }

    let target = roll_ui.roll_target.read().clone();
    let primary_sid = roll_ui.primary_confirm_session.read().clone();
    rsx! {
        super::convert_modal::ConvertAgentDialogHost {}
        super::roster::RosterModalHost {}
        if let Some(sid) = primary_sid {
            PrimaryAgentSidebarConfirmDialog {
                key: "{sid}",
                sid,
            }
        }
        if let Some(target) = target {
            RollDialog {
                target,
                on_close: move |_| roll_ui.roll_target.set(None),
            }
        }
    }
}

/// Root-mounted confirmation dialog for sidebar `Set as Primary Agent (Digital Twin)` action.
/// Always displays target Agent ID, Harness, and Folder (never display name alone) and refuses
/// unregistered, retired, or Private Project agents.
#[component]
fn PrimaryAgentSidebarConfirmDialog(sid: String) -> Element {
    let mut roll_ui = use_context::<RollUiCtx>();
    let mut candidate = use_signal(|| Option::<super::hierarchy_api::HierarchyAgentDto>::None);
    let mut loading = use_signal(|| true);
    let mut error_msg = use_signal(|| Option::<String>::None);

    {
        let sid_load = sid.clone();
        use_effect(move || {
            let sid_q = sid_load.clone();
            spawn(async move {
                loading.set(true);
                error_msg.set(None);
                match super::hierarchy_api::fetch_hierarchy_snapshot().await {
                    Ok(snap) => {
                        let found = snap.agents.into_iter().find(|a| {
                            a.active_session_id.as_deref() == Some(sid_q.as_str())
                                || a.team_mgmt_session_id.as_deref() == Some(sid_q.as_str())
                        });
                        match found {
                            Some(a) if a.status == "retired" => {
                                error_msg.set(Some("Retired agents cannot be set as Primary Agent.".into()));
                                candidate.set(None);
                            }
                            Some(a) if a.is_private => {
                                error_msg.set(Some("Agents in Private Projects cannot be set as Primary Agent while that project is Private.".into()));
                                candidate.set(None);
                            }
                            Some(a) => candidate.set(Some(a)),
                            None => {
                                error_msg.set(Some("Only active Registered Agents can be set as your Primary Agent.".into()));
                                candidate.set(None);
                            }
                        }
                    }
                    Err(e) => error_msg.set(Some(e.message)),
                }
                loading.set(false);
            });
        });
    }

    rsx! {
        div {
            class: "fixed inset-0 z-50 bg-bg/70 backdrop-blur-[1px] grid place-items-center p-6",
            onclick: move |_| roll_ui.primary_confirm_session.set(None),
            div {
                class: "w-full max-w-[440px] rounded-2xl border border-line2 bg-panel p-5 shadow-2xl text-[12px] text-fg flex flex-col gap-3",
                onclick: move |e| e.stop_propagation(),
                div { class: "flex items-center justify-between",
                    span { class: "text-[14px] font-semibold text-fg-strong", "Set Primary Agent (Digital Twin)" }
                    button {
                        r#type: "button",
                        class: "h-6 w-6 rounded hover:bg-raised text-muted hover:text-fg cursor-pointer",
                        onclick: move |_| roll_ui.primary_confirm_session.set(None),
                        "×"
                    }
                }
                if loading() {
                    div { class: "text-muted py-2", "Checking agent identity…" }
                } else if let Some(err) = error_msg() {
                    div { class: "rounded-lg border border-red/40 bg-red/10 p-3 text-red", "{err}" }
                    div { class: "flex justify-end",
                        button {
                            r#type: "button",
                            class: "h-7 px-3 rounded-lg border border-line2 bg-bg text-fg cursor-pointer",
                            onclick: move |_| roll_ui.primary_confirm_session.set(None),
                            "Close"
                        }
                    }
                } else if let Some(ag) = candidate() {
                    {
                        let aid_go = ag.agent_id.clone();
                        rsx! {
                            div { class: "text-fg-dim",
                                "Confirm setting this Registered Agent as your Primary Agent directly under Owner (You):"
                            }
                            div { class: "rounded-xl border border-line bg-bg/70 p-3 grid grid-cols-[72px_1fr] gap-y-1.5 text-[11.5px]",
                                span { class: "text-muted", "Name" }
                                span { class: "font-semibold text-fg-strong", "{ag.name}" }
                                span { class: "text-muted", "Agent ID" }
                                span { class: "font-mono text-fg", "{ag.agent_id}" }
                                span { class: "text-muted", "Harness" }
                                span { class: "font-mono text-fg", "{ag.default_provider.as_deref().unwrap_or(\"—\")}" }
                                span { class: "text-muted", "Folder" }
                                span { class: "font-mono text-fg break-all", "{ag.folder.as_deref().unwrap_or(\"—\")}" }
                            }
                            div { class: "flex items-center justify-end gap-2 pt-1",
                                button {
                                    r#type: "button",
                                    class: "h-7 px-3 rounded-lg border border-line2 bg-bg text-fg cursor-pointer",
                                    onclick: move |_| roll_ui.primary_confirm_session.set(None),
                                    "Cancel"
                                }
                                button {
                                    r#type: "button",
                                    class: "h-7 px-3.5 rounded-lg bg-blue text-accent-ink font-semibold cursor-pointer hover:brightness-110",
                                    onclick: move |_| {
                                        let aid = aid_go.clone();
                                        spawn(async move {
                                            match super::hierarchy_api::set_primary_agent(Some(&aid)).await {
                                                Ok(_) => {
                                                    roll_ui.primary_confirm_session.set(None);
                                                    roll_ui.bump_refresh();
                                                }
                                                Err(e) => error_msg.set(Some(e.message)),
                                            }
                                        });
                                    },
                                    "Confirm Primary Agent"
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
fn RollDialog(target: RollTarget, on_close: EventHandler<()>) -> Element {
    let pctx = use_context::<PaneCtx>();
    let mut roll_ui = use_context::<RollUiCtx>();

    let mut preview = use_signal(|| Option::<RollPreviewDto>::None);
    let mut resolved_agent_id = use_signal(|| Option::<String>::None);
    let mut target_provider = use_signal(String::new);
    let mut depth = use_signal(|| "balanced".to_owned());
    let mut include_unsummarized = use_signal(|| Option::<bool>::None);
    let mut selected_sessions = use_signal(|| Option::<BTreeSet<String>>::None);
    let mut overrides = use_signal(BTreeMap::<String, LocalSessionOverride>::new);
    let mut inspected_session = use_signal(|| Option::<String>::None);
    let mut advanced_open = use_signal(|| false);
    let mut preview_full_open = use_signal(|| false);

    // Editable instruction buffers inside Advanced (synced from preview; persisted on execute).
    let mut edit_role = use_signal(String::new);
    let mut edit_mission = use_signal(String::new);
    let mut edit_rules = use_signal(String::new);
    let mut ai_badge_role = use_signal(|| false);
    let mut ai_badge_mission = use_signal(|| false);
    let mut ai_badge_rules = use_signal(|| false);
    let mut edited_handoff = use_signal(|| Option::<String>::None);

    let mut conflict_banner = use_signal(|| Option::<String>::None);
    let mut error_msg = use_signal(|| Option::<String>::None);
    let mut loading = use_signal(|| true);
    let mut executing = use_signal(|| false);
    let mut inspect_busy = use_signal(|| false);

    // Fetch preview from Gateway for an agent_id with current selections.
    let mut fetch_preview = move |aid: String,
                              prov: Option<String>,
                              dep: Option<String>,
                              inc_uns: Option<bool>,
                              sel_sids: Option<Vec<String>>,
                              ov_map: BTreeMap<String, LocalSessionOverride>,
                              sync_instructions: bool,
                              force_open_advanced: bool| {
        loading.set(true);
        error_msg.set(None);
        spawn(async move {
            let mut body = json!({ "agent_id": aid });
            if let Some(p) = prov.filter(|s| !s.is_empty()) {
                body["target_provider"] = json!(p);
            }
            if let Some(d) = dep.filter(|s| !s.is_empty()) {
                body["depth"] = json!(d);
            }
            if let Some(iu) = inc_uns {
                body["include_unsummarized"] = json!(iu);
            }
            if let Some(sids) = sel_sids {
                body["selected_session_ids"] = json!(sids);
            }
            if !ov_map.is_empty() {
                let arr: Vec<Value> = ov_map
                    .iter()
                    .map(|(sid, ov)| {
                        let mut o = json!({ "session_id": sid });
                        if !ov.mode.is_empty() {
                            o["mode"] = json!(ov.mode);
                        }
                        if let Some(b) = ov.budget {
                            o["budget"] = json!(b);
                        }
                        if let Some(s) = ov.start {
                            o["start"] = json!(s);
                        }
                        if let Some(e) = ov.end {
                            o["end"] = json!(e);
                        }
                        if let Some(ref ex) = ov.edited_excerpt {
                            o["edited_excerpt"] = json!(ex);
                        }
                        o
                    })
                    .collect();
                body["session_overrides"] = Value::Array(arr);
            }

            match api::post_feature(wire::devflags::ROLL_AGENT_PREVIEW, "roll_preview", &body).await {
                Ok(v) => {
                    if let Ok(dto) = serde_json::from_value::<RollPreviewDto>(v) {
                        target_provider.set(dto.target_provider.clone());
                        depth.set(dto.depth.clone());
                        if inc_uns.is_none() {
                            include_unsummarized.set(Some(dto.unsummarized.enabled));
                        }
                        if selected_sessions.peek().is_none() {
                            let set: BTreeSet<String> = dto
                                .sessions
                                .iter()
                                .map(|s| s.session_id.clone())
                                .collect();
                            selected_sessions.set(Some(set));
                        }
                        if sync_instructions {
                            edit_role.set(dto.agent.role.clone().unwrap_or_default());
                            edit_mission.set(dto.agent.core_mission.clone());
                            edit_rules.set(dto.agent.additional_instructions.clone());
                            let ai = dto.agent.ai_drafted_fields.unwrap_or_default();
                            ai_badge_role.set(ai.role);
                            ai_badge_mission.set(ai.core_mission);
                            ai_badge_rules.set(ai.additional_instructions);
                            edited_handoff.set(None);
                        }
                        if force_open_advanced || dto.changed.any_changed {
                            advanced_open.set(true);
                        }
                        preview.set(Some(dto));
                    } else {
                        error_msg.set(Some("Failed to decode Roll preview response".into()));
                    }
                }
                Err(e) => {
                    error_msg.set(Some(e.message));
                }
            }
            loading.set(false);
        });
    };

    // Resolve RollTarget (Agent ID directly, or find/create Agent for Session ID) on mount.
    let target_init = target.clone();
    use_effect(move || {
        if resolved_agent_id.peek().is_some() {
            return;
        }
        let tgt = target_init.clone();
        spawn(async move {
            match tgt {
                RollTarget::Agent(aid) => {
                    resolved_agent_id.set(Some(aid.clone()));
                    fetch_preview(aid, None, None, None, None, BTreeMap::new(), true, false);
                }
                RollTarget::Session(sid) => {
                    match api::get_feature(wire::devflags::ROLL_AGENT_PREVIEW, "agents_list").await {
                        Ok(v) => {
                            let agents: Vec<api::AgentRecordDto> =
                                serde_json::from_value(v["agents"].clone()).unwrap_or_default();
                            if let Some(found) = agents.iter().find(|a| {
                                a.active_session_id.as_deref() == Some(sid.as_str())
                                    || a.sessions.iter().any(|s| s.session_id == sid)
                            }) {
                                let aid = found.agent_id.clone();
                                resolved_agent_id.set(Some(aid.clone()));
                                fetch_preview(aid, None, None, None, None, BTreeMap::new(), true, false);
                            } else {
                                // Create a lightweight Registered Agent from this session cleanly.
                                let sess: Vec<api::SessionSummaryDto> =
                                    serde_json::from_value(v["sessions"].clone()).unwrap_or_default();
                                let title = sess
                                    .iter()
                                    .find(|s| s.session_id == sid)
                                    .map(|s| s.title.clone())
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or_else(|| "Workspace Agent".into());
                                match api::post_feature(
                                    wire::devflags::ROLL_AGENT_PREVIEW,
                                    "agents_create",
                                    &json!({ "name": title, "from_session_id": sid }),
                                )
                                .await
                                {
                                    Ok(cv) => {
                                        if let Some(aid) = cv["agent"]["agent_id"].as_str() {
                                            resolved_agent_id.set(Some(aid.to_owned()));
                                            roll_ui.attached_sessions.write().insert(sid.clone());
                                            roll_ui.bump_refresh();
                                            fetch_preview(
                                                aid.to_owned(),
                                                None,
                                                None,
                                                None,
                                                None,
                                                BTreeMap::new(),
                                                true,
                                                false,
                                            );
                                        }
                                    }
                                    Err(e) => {
                                        error_msg.set(Some(e.message));
                                        loading.set(false);
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            error_msg.set(Some(e.message));
                            loading.set(false);
                        }
                    }
                }
            }
        });
    });

    let mut re_preview = move |next_prov: Option<String>,
                           next_dep: Option<String>,
                           next_uns: Option<bool>,
                           next_sel: Option<BTreeSet<String>>,
                           next_ov: Option<BTreeMap<String, LocalSessionOverride>>| {
        let Some(aid) = resolved_agent_id.peek().clone() else { return };
        let prov = next_prov.or_else(|| Some(target_provider.peek().clone()));
        let dep = next_dep.or_else(|| Some(depth.peek().clone()));
        let uns = next_uns.or_else(|| *include_unsummarized.peek());
        let sel_vec = next_sel
            .or_else(|| selected_sessions.peek().clone())
            .map(|s| s.into_iter().collect::<Vec<_>>());
        let ovs = next_ov.unwrap_or_else(|| overrides.peek().clone());
        edited_handoff.set(None);
        fetch_preview(aid, prov, dep, uns, sel_vec, ovs, false, false);
    };

    let privacy_on = crate::safeshare::on();
    let privacy = crate::features::privacy_hooks();
    let dto_opt = preview.read().clone();

    if privacy_on {
        return rsx! {
            div {
                class: "roll-dialog-backdrop fixed inset-0 z-50 bg-bg/75 grid place-items-center p-3 sm:p-4",
                "data-proto-roll-agent-preview": "roll-dialog",
                onclick: move |_| on_close.call(()),
                div {
                    class: "roll-dialog w-full max-w-[500px] rounded-[14px] border border-line2 bg-panel shadow-2xl p-5 flex flex-col gap-3 text-fg text-[12.5px]",
                    "data-dialog": "roll-agent",
                    "data-privacy-blocked": "yes",
                    onclick: move |e| e.stop_propagation(),
                    div { class: "flex items-center justify-between gap-2",
                        span { class: "text-[14.5px] font-semibold text-fg-strong truncate",
                            if let Some(ref d) = dto_opt {
                                {format!("Roll {}", privacy.text(&d.agent.name))}
                            } else {
                                "Roll Agent"
                            }
                        }
                        button {
                            r#type: "button",
                            class: "size-7 grid place-items-center rounded-[7px] text-muted hover:text-fg hover:bg-raised cursor-pointer shrink-0",
                            title: "Close (Esc)",
                            onclick: move |_| on_close.call(()),
                            "×"
                        }
                    }
                    div { class: "px-3 py-2.5 rounded-[8px] border border-line2 bg-bg/70 text-muted leading-relaxed",
                        "{api::privacy_edit_blocked_notice()}"
                    }
                    div { class: "flex justify-end",
                        button {
                            r#type: "button",
                            class: "h-8 px-3 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] cursor-pointer",
                            onclick: move |_| on_close.call(()),
                            "Close"
                        }
                    }
                }
            }
        };
    }

    rsx! {
        div {
            class: "roll-dialog-backdrop fixed inset-0 z-50 bg-bg/75 grid place-items-center p-3 sm:p-4 overflow-y-auto",
            "data-proto-roll-agent-preview": "roll-dialog",
            onclick: move |_| on_close.call(()),
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape {
                    e.stop_propagation();
                    on_close.call(());
                }
            },
            div {
                class: if advanced_open() {
                    "roll-dialog w-full max-w-[940px] max-h-[92vh] flex flex-col rounded-[14px] border border-line2 bg-panel shadow-[0_24px_64px_rgba(0,0,0,.6)] overflow-hidden text-fg outline-none"
                } else {
                    "roll-dialog w-full max-w-[660px] max-h-[92vh] flex flex-col rounded-[14px] border border-line2 bg-panel shadow-[0_24px_64px_rgba(0,0,0,.6)] overflow-hidden text-fg outline-none"
                },
                "data-dialog": "roll-agent",
                "data-advanced-open": if advanced_open() { "yes" } else { "no" },
                tabindex: "0",
                onmounted: move |e: MountedEvent| {
                    #[cfg(target_arch = "wasm32")]
                    {
                        use wasm_bindgen::JsCast;
                        if let Some(el) = e.data().downcast::<web_sys::Element>() {
                            if let Ok(h) = el.clone().dyn_into::<web_sys::HtmlElement>() {
                                let _ = h.focus();
                            }
                        }
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    let _ = e;
                },
                onclick: move |e| e.stop_propagation(),

                // Header
                div { class: "shrink-0 px-4 py-3 border-b border-line flex items-center justify-between gap-2 min-w-0",
                    div { class: "flex items-center gap-2 min-w-0",
                        span { class: "text-[14.5px] font-semibold text-fg-strong truncate",
                            if let Some(ref d) = dto_opt {
                                {format!("Roll {}", privacy.text(&d.agent.name))}
                            } else {
                                "Roll Agent"
                            }
                        }
                        if let Some(ref role) = dto_opt.as_ref().and_then(|d| d.agent.role.as_ref()) {
                            span { class: "px-2 py-0.5 rounded-full bg-blue/15 text-blue text-[11px] font-medium truncate max-w-[180px]", "{privacy.text(role)}" }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "size-7 grid place-items-center rounded-[7px] text-muted hover:text-fg hover:bg-raised cursor-pointer shrink-0",
                        title: "Close (Esc)",
                        onclick: move |_| on_close.call(()),
                        "×"
                    }
                }

                // Body
                div { class: "flex-1 overflow-y-auto px-4 py-3.5 flex flex-col gap-4 min-w-0",
                    if let Some(err) = error_msg() {
                        div { class: "roll-error-banner px-3 py-2 rounded-[8px] bg-red/15 border border-red/40 text-red text-[12px]", "{api::mask_error(&privacy, &err)}" }
                    }
                    if let Some(banner) = conflict_banner() {
                        div {
                            class: "roll-conflict-banner px-3 py-2 rounded-[8px] bg-yellow/15 border border-yellow/40 text-yellow text-[12px] font-medium",
                            "data-conflict": "instructions-changed",
                            "{privacy.text(&banner)}"
                        }
                    }

                    if let Some(ref d) = dto_opt {
                        // ---- STEP 1: AI Provider (with existing Pioneer Editor icons) ----
                        div { class: "roll-step-provider shrink-0 flex flex-col gap-2 min-w-0",
                            div { class: "flex items-center justify-between gap-2",
                                span { class: "text-[12px] font-semibold text-fg-strong", "1. AI Provider" }
                                span { class: "text-[11px] text-muted", "Stay or switch provider for the fresh session" }
                            }
                            div { class: "roll-provider-grid grid grid-cols-2 sm:grid-cols-4 gap-2 min-w-0",
                                for prov in &d.providers {
                                    {
                                        let is_sel = prov.id == d.target_provider;
                                        let is_stay = prov.is_current;
                                        let pid = prov.id.clone();
                                        let win_str = format_window(prov.window_tokens);
                                        let cls = if is_sel {
                                            "roll-provider-card flex flex-col gap-1 p-2.5 rounded-[9px] border border-blue bg-blue/12 text-left cursor-pointer min-w-0"
                                        } else {
                                            "roll-provider-card flex flex-col gap-1 p-2.5 rounded-[9px] border border-line2 bg-bg hover:border-blue/50 text-left cursor-pointer min-w-0"
                                        };
                                        rsx! {
                                            button {
                                                key: "{prov.id}",
                                                r#type: "button",
                                                class: "{cls}",
                                                "data-provider": "{prov.id}",
                                                "data-selected": if is_sel { "yes" } else { "no" },
                                                onclick: move |_| {
                                                    target_provider.set(pid.clone());
                                                    re_preview(Some(pid.clone()), None, None, None, None);
                                                },
                                                div { class: "flex items-center gap-1.5 min-w-0",
                                                    span { class: "roll-provider-icon shrink-0 flex items-center justify-center",
                                                        AgentIcon { kind: prov.kind, size: 18 }
                                                    }
                                                    span { class: "text-[12.5px] font-semibold text-fg-strong truncate", "{prov.label}" }
                                                }
                                                div { class: "flex flex-wrap items-center gap-1 text-[10.5px] text-muted",
                                                    span {
                                                        class: if is_stay { "text-green font-medium" } else { "text-blue font-medium" },
                                                        if is_stay { "Stay" } else { "Switch" }
                                                    }
                                                    if !win_str.is_empty() {
                                                        span { "·" }
                                                        span { class: "truncate", "{win_str}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if d.switching_provider {
                                {
                                    let target_label = d
                                        .providers
                                        .iter()
                                        .find(|p| p.id == d.target_provider)
                                        .map(|p| p.label.clone())
                                        .unwrap_or_else(|| d.target_provider.clone());
                                    rsx! {
                                        div {
                                            class: "roll-switch-notice px-2.5 py-1.5 rounded-[7px] bg-blue/10 border border-blue/30 text-[11.5px] text-fg",
                                            "Switching provider sends this memory handoff to {target_label}."
                                        }
                                    }
                                }
                            }
                        }

                        // ---- STEP 2: Memory Handoff ----
                        div { class: "roll-step-memory shrink-0 flex flex-col gap-2 min-w-0",
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                span { class: "text-[12px] font-semibold text-fg-strong", "2. Memory Handoff" }
                                span { class: "text-[11px] font-mono text-muted",
                                    "Cap: {format_commas(d.token_max)} Token Max"
                                }
                            }
                            div { class: "grid grid-cols-3 gap-1.5",
                                for (val, lbl, hint) in [
                                    ("light", "Light", "~5%"),
                                    ("balanced", "Balanced", "~12%"),
                                    ("deep", "Deep", "~25%"),
                                ] {
                                    {
                                        let is_sel = d.depth == val;
                                        let cls = if is_sel {
                                            "roll-depth-btn h-8 px-2.5 rounded-[8px] border border-blue bg-blue/15 text-fg-strong text-[12px] font-semibold flex items-center justify-center gap-1.5 cursor-pointer"
                                        } else {
                                            "roll-depth-btn h-8 px-2.5 rounded-[8px] border border-line2 bg-bg text-fg text-[12px] hover:border-blue/50 flex items-center justify-center gap-1.5 cursor-pointer"
                                        };
                                        rsx! {
                                            button {
                                                key: "{val}",
                                                r#type: "button",
                                                class: "{cls}",
                                                "data-depth": "{val}",
                                                "data-selected": if is_sel { "yes" } else { "no" },
                                                onclick: move |_| {
                                                    depth.set(val.to_owned());
                                                    re_preview(None, Some(val.to_owned()), None, None, None);
                                                },
                                                span { "{lbl}" }
                                                span { class: "text-[10.5px] text-muted font-normal", "{hint}" }
                                            }
                                        }
                                    }
                                }
                            }

                            // 1-line token readout + bar reflecting Step 1's provider window
                            {
                                let target_label = d
                                    .providers
                                    .iter()
                                    .find(|p| p.id == d.target_provider)
                                    .map(|p| p.label.clone())
                                    .unwrap_or_else(|| d.target_provider.clone());
                                let active_handoff = edited_handoff().unwrap_or_else(|| d.handoff_text.clone());
                                let shown_tokens = if edited_handoff().is_some() {
                                    ((active_handoff.chars().count() + 3) / 4) as u32
                                } else {
                                    d.estimated_tokens
                                };
                                let pct = if d.window_tokens > 0 {
                                    (((shown_tokens as f64 / d.window_tokens as f64) * 100.0).round() as u32).min(100)
                                } else {
                                    0
                                };
                                let bar_w = pct.clamp(2, 100);
                                let checked_count = d.sessions.len();
                                let uns_count = d.unsummarized.included_count;
                                rsx! {
                                    div { class: "p-2.5 rounded-[8px] border border-line bg-bg/70 flex flex-col gap-1.5",
                                        div { class: "roll-token-summary flex flex-wrap items-center justify-between gap-2 text-[11.5px]",
                                            span { class: "text-fg",
                                                "~{format_commas(shown_tokens)} tokens · {pct}% of {target_label}'s {format_window(d.window_tokens)} · {checked_count} session(s) + {uns_count} unsummarized"
                                            }
                                            span { class: "text-faint text-[11px]", "Shared as prior reference notes only." }
                                        }
                                        div { class: "h-1.5 w-full rounded-full bg-raised overflow-hidden",
                                            div { class: "h-full rounded-full bg-blue transition-all", style: "width: {bar_w}%" }
                                        }
                                        if let Some(ref notice) = d.unsummarized.notice {
                                            div { class: "roll-unsummarized-notice text-[11.5px] text-yellow", "{notice}" }
                                        } else if d.unsummarized.show_raw_count_in_default {
                                            div { class: "roll-unsummarized-notice text-[11.5px] text-muted",
                                                "Including {uns_count} unsummarized raw message(s) since Memory's last summary."
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // ---- STEP 3: Advanced Pull-Down (collapsed by default, auto-opens on change) ----
                        div { class: "roll-advanced-section shrink-0 rounded-[9px] border border-line2 bg-bg/50 overflow-hidden min-w-0",
                            button {
                                r#type: "button",
                                class: "roll-advanced-toggle w-full px-3 py-2 flex items-center justify-between gap-2 text-left text-[12px] hover:bg-raised/40 cursor-pointer",
                                onclick: move |_| advanced_open.toggle(),
                                div { class: "flex items-center gap-2 min-w-0",
                                    span { class: "text-[10.5px] text-muted", if advanced_open() { "▾" } else { "▸" } }
                                    span { class: "font-medium text-fg-strong truncate",
                                        "Advanced (Core Mission, Standing Rules & per-session memory tuning)"
                                    }
                                }
                                if d.changed.any_changed {
                                    span { class: "shrink-0 px-1.5 py-0.5 rounded bg-yellow/15 text-yellow text-[10.5px] font-medium",
                                        "Changed"
                                    }
                                } else {
                                    span { class: "shrink-0 px-1.5 py-0.5 rounded bg-raised text-faint text-[10.5px]",
                                        "Unchanged"
                                    }
                                }
                            }

                            if advanced_open() {
                                div { class: "roll-advanced-body p-3 border-t border-line flex flex-col gap-3.5 text-[12px] min-w-0",
                                    // Auto-opened amber banner naming changed instruction fields
                                    if d.changed.any_changed {
                                        div {
                                            class: "roll-auto-open-banner px-3 py-2 rounded-[8px] border border-yellow/40 bg-yellow/10 text-yellow text-[12px] font-medium",
                                            "Auto-opened: {d.changed.changed_fields.join(\", \")} changed since last Roll"
                                        }
                                    }

                                    div { class: "grid grid-cols-1 min-[820px]:grid-cols-2 gap-3.5 items-start min-w-0",
                                        // Left column: Role (when changed or AI-drafted) + Core Mission + Standing Rules
                                        div { class: "flex flex-col gap-3 min-w-0",
                                            if d.role_changed || ai_badge_role() {
                                                div { class: "flex flex-col gap-1",
                                                    div { class: "flex items-center justify-between gap-2",
                                                        label { class: "text-[11.5px] font-semibold text-muted", "Role / Job Type" }
                                                        if ai_badge_role() {
                                                            span { class: "roll-ai-badge text-[10.5px] text-yellow font-medium", "AI-drafted · review before launching" }
                                                        } else if d.role_changed {
                                                            span { class: "text-[10.5px] text-yellow font-medium", "Changed" }
                                                        }
                                                    }
                                                    input {
                                                        r#type: "text",
                                                        maxlength: "80",
                                                        class: if d.role_changed || ai_badge_role() {
                                                            "roll-edit-role h-8 px-2 rounded-[7px] border border-yellow/70 bg-bg text-fg text-[12px] outline-none focus:border-blue"
                                                        } else {
                                                            "roll-edit-role h-8 px-2 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] outline-none focus:border-blue"
                                                        },
                                                        value: "{edit_role}",
                                                        oninput: move |e| {
                                                            edit_role.set(e.value());
                                                            ai_badge_role.set(false);
                                                        },
                                                    }
                                                }
                                            }

                                            // Core Mission editor
                                            div { class: "flex flex-col gap-1",
                                                div { class: "flex items-center justify-between gap-2",
                                                    label { class: "text-[11.5px] font-semibold text-muted", "Core Mission" }
                                                    if ai_badge_mission() {
                                                        span { class: "roll-ai-badge text-[10.5px] text-yellow font-medium", "AI-drafted · review before launching" }
                                                    } else if d.mission_changed {
                                                        span { class: "text-[10.5px] text-yellow font-medium", "Changed" }
                                                    }
                                                }
                                                textarea {
                                                    class: if d.mission_changed || ai_badge_mission() {
                                                        "roll-edit-mission min-h-[64px] p-2 rounded-[7px] border border-yellow/70 bg-bg text-fg text-[12px] leading-relaxed outline-none focus:border-blue resize-y"
                                                    } else {
                                                        "roll-edit-mission min-h-[64px] p-2 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] leading-relaxed outline-none focus:border-blue resize-y"
                                                    },
                                                    value: "{edit_mission}",
                                                    oninput: move |e| {
                                                        edit_mission.set(e.value());
                                                        ai_badge_mission.set(false);
                                                    },
                                                }
                                            }

                                            // Standing Rules editor — full readable height & vertically resizable (`resize-y`)
                                            div { class: "flex flex-col gap-1",
                                                div { class: "flex items-center justify-between gap-2",
                                                    label { class: "text-[11.5px] font-semibold text-muted", "Additional Instructions / Standing Rules" }
                                                    if ai_badge_rules() {
                                                        span { class: "roll-ai-badge text-[10.5px] text-yellow font-medium", "AI-drafted · review before launching" }
                                                    } else if d.rules_changed {
                                                        span { class: "text-[10.5px] text-yellow font-medium", "Changed · review before launching" }
                                                    }
                                                }
                                                textarea {
                                                    class: if d.rules_changed || ai_badge_rules() {
                                                        "roll-edit-rules min-h-[180px] p-2.5 rounded-[7px] border border-yellow/75 bg-bg text-fg text-[12px] leading-relaxed outline-none focus:border-blue resize-y"
                                                    } else {
                                                        "roll-edit-rules min-h-[140px] p-2.5 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] leading-relaxed outline-none focus:border-blue resize-y"
                                                    },
                                                    value: "{edit_rules}",
                                                    oninput: move |e| {
                                                        edit_rules.set(e.value());
                                                        ai_badge_rules.set(false);
                                                    },
                                                }
                                            }
                                        }

                                        // Right column: Sessions Included + Inspect / tune + Unsummarized + Preview
                                        div { class: "flex flex-col gap-3 min-w-0",
                                            // Real same-folder Sessions Included + per-session Inspect / tune
                                    div { class: "flex flex-col gap-1.5",
                                        div { class: "flex items-center justify-between",
                                            span { class: "text-[11.5px] font-semibold text-muted", "Sessions included" }
                                            span { class: "text-[11px] text-faint", "Same-folder sessions only" }
                                        }
                                        if d.agent.sessions.is_empty() {
                                            div { class: "text-[11.5px] text-muted", "No prior sessions attached to this Agent." }
                                        } else {
                                            div { class: "flex flex-col gap-1.5",
                                                for sref in d.agent.sessions.iter().rev() {
                                                    {
                                                        let sid = sref.session_id.clone();
                                                        let is_checked = selected_sessions
                                                            .read()
                                                            .as_ref()
                                                            .is_none_or(|set| set.contains(&sid));
                                                        let sprev = d.sessions.iter().find(|p| p.session_id == sid).cloned();
                                                        let is_inspected = inspected_session.read().as_deref() == Some(sid.as_str());
                                                        let sid_chk = sid.clone();
                                                        let sid_insp = sid.clone();
                                                        let all_agent_sids: Vec<String> = d.agent.sessions.iter().map(|x| x.session_id.clone()).collect();
                                                        rsx! {
                                                            div {
                                                                key: "{sid}",
                                                                class: "roll-session-row rounded-[8px] border border-line2 bg-panel/60 p-2 flex flex-col gap-2",
                                                                "data-session-id": "{sid}",
                                                                div { class: "flex items-center justify-between gap-2 min-w-0",
                                                                    label { class: "flex items-center gap-2 min-w-0 flex-1 cursor-pointer",
                                                                        input {
                                                                            r#type: "checkbox",
                                                                            class: "roll-session-checkbox",
                                                                            checked: is_checked,
                                                                            onchange: move |e| {
                                                                                let on = e.checked();
                                                                                let mut set = selected_sessions
                                                                                    .peek()
                                                                                    .clone()
                                                                                    .unwrap_or_else(|| all_agent_sids.iter().cloned().collect());
                                                                                if on {
                                                                                    set.insert(sid_chk.clone());
                                                                                } else {
                                                                                    set.remove(&sid_chk);
                                                                                }
                                                                                selected_sessions.set(Some(set.clone()));
                                                                                re_preview(None, None, None, Some(set), None);
                                                                            },
                                                                        }
                                                                        span { class: "text-fg-strong font-medium truncate", "{privacy.text(&sref.title)}" }
                                                                        span { class: "text-[11px] text-faint shrink-0", "{sref.provider}" }
                                                                        if let Some(ref sp) = sprev {
                                                                            span { class: "text-[11px] font-mono text-muted shrink-0",
                                                                                "~{format_commas(sp.tokens)} tok · {sp.mode}"
                                                                            }
                                                                        }
                                                                    }
                                                                    if is_checked {
                                                                        button {
                                                                            r#type: "button",
                                                                            class: "roll-inspect-btn shrink-0 h-6 px-2 rounded border border-line2 bg-bg text-[11px] text-blue hover:border-blue cursor-pointer",
                                                                            onclick: move |_| {
                                                                                if is_inspected {
                                                                                    inspected_session.set(None);
                                                                                } else {
                                                                                    inspected_session.set(Some(sid_insp.clone()));
                                                                                }
                                                                            },
                                                                            if is_inspected { "Close tune" } else { "Inspect / tune" }
                                                                        }
                                                                    }
                                                                }
                                                                if is_checked && is_inspected {
                                                                    {
                                                                        let sp = sprev.unwrap_or(RollSessionPreviewDto {
                                                                            session_id: sid.clone(),
                                                                            mode: "recent".into(),
                                                                            ..Default::default()
                                                                        });
                                                                        let cur_ov = overrides.read().get(&sid).cloned().unwrap_or(LocalSessionOverride {
                                                                            mode: sp.mode.clone(),
                                                                            budget: Some(sp.budget),
                                                                            start: sp.start,
                                                                            end: sp.end,
                                                                            edited_excerpt: None,
                                                                        });
                                                                        let cur_mode = if cur_ov.mode.is_empty() { sp.mode.clone() } else { cur_ov.mode.clone() };
                                                                        let cur_excerpt = cur_ov.edited_excerpt.clone().unwrap_or_else(|| sp.excerpt.clone());
                                                                        let cur_budget = cur_ov.budget.unwrap_or(sp.budget);
                                                                        let cur_start = cur_ov.start.map(|v| v.to_string()).unwrap_or_default();
                                                                        let cur_end = cur_ov.end.map(|v| v.to_string()).unwrap_or_default();
                                                                        let sid_m1 = sid.clone();
                                                                        let sid_m2 = sid.clone();
                                                                        let sid_b = sid.clone();
                                                                        let sid_s = sid.clone();
                                                                        let sid_e = sid.clone();
                                                                        let sid_ex = sid.clone();
                                                                        let sid_apply = sid.clone();
                                                                        let max_cap = d.token_max;
                                                                        rsx! {
                                                                            div { class: "roll-inspect-panel pt-2 border-t border-line flex flex-col gap-2 text-[11.5px]",
                                                                                div { class: "flex flex-wrap items-center gap-2",
                                                                                    span { class: "text-muted", "Pull style:" }
                                                                                    button {
                                                                                        r#type: "button",
                                                                                        class: if cur_mode == "recent" {
                                                                                            "roll-mode-recent h-6 px-2 rounded border border-blue bg-blue/15 text-blue font-medium cursor-pointer"
                                                                                        } else {
                                                                                            "roll-mode-recent h-6 px-2 rounded border border-line2 bg-bg text-fg cursor-pointer"
                                                                                        },
                                                                                        onclick: move |_| {
                                                                                            let mut map = overrides.write();
                                                                                            let entry = map.entry(sid_m1.clone()).or_default();
                                                                                            entry.mode = "recent".into();
                                                                                            entry.edited_excerpt = None;
                                                                                            let cloned = map.clone();
                                                                                            drop(map);
                                                                                            re_preview(None, None, None, None, Some(cloned));
                                                                                        },
                                                                                        "Recent-focused"
                                                                                    }
                                                                                    button {
                                                                                        r#type: "button",
                                                                                        class: if cur_mode == "uniform" {
                                                                                            "roll-mode-uniform h-6 px-2 rounded border border-blue bg-blue/15 text-blue font-medium cursor-pointer"
                                                                                        } else {
                                                                                            "roll-mode-uniform h-6 px-2 rounded border border-line2 bg-bg text-fg cursor-pointer"
                                                                                        },
                                                                                        onclick: move |_| {
                                                                                            let mut map = overrides.write();
                                                                                            let entry = map.entry(sid_m2.clone()).or_default();
                                                                                            entry.mode = "uniform".into();
                                                                                            entry.edited_excerpt = None;
                                                                                            let cloned = map.clone();
                                                                                            drop(map);
                                                                                            re_preview(None, None, None, None, Some(cloned));
                                                                                        },
                                                                                        "Full overview"
                                                                                    }
                                                                                    span { class: "text-muted ml-2", "Share:" }
                                                                                    input {
                                                                                        r#type: "number",
                                                                                        class: "roll-inspect-budget h-6 w-20 px-1.5 rounded border border-line2 bg-bg text-fg font-mono",
                                                                                        min: "0",
                                                                                        max: "{max_cap}",
                                                                                        step: "500",
                                                                                        value: "{cur_budget}",
                                                                                        onchange: move |e| {
                                                                                            if let Ok(b) = e.value().trim().parse::<u32>() {
                                                                                                let mut map = overrides.write();
                                                                                                let entry = map.entry(sid_b.clone()).or_default();
                                                                                                entry.budget = Some(b.min(max_cap));
                                                                                                let cloned = map.clone();
                                                                                                drop(map);
                                                                                                re_preview(None, None, None, None, Some(cloned));
                                                                                            }
                                                                                        },
                                                                                    }
                                                                                    span { class: "text-muted", "Range (0..{sp.beats}):" }
                                                                                    input {
                                                                                        r#type: "number",
                                                                                        class: "roll-inspect-start h-6 w-16 px-1.5 rounded border border-line2 bg-bg text-fg font-mono",
                                                                                        placeholder: "start",
                                                                                        value: "{cur_start}",
                                                                                        onchange: move |e| {
                                                                                            let parsed = e.value().trim().parse::<u32>().ok();
                                                                                            overrides.write().entry(sid_s.clone()).or_default().start = parsed;
                                                                                        },
                                                                                    }
                                                                                    span { class: "text-faint", "to" }
                                                                                    input {
                                                                                        r#type: "number",
                                                                                        class: "roll-inspect-end h-6 w-16 px-1.5 rounded border border-line2 bg-bg text-fg font-mono",
                                                                                        placeholder: "end",
                                                                                        value: "{cur_end}",
                                                                                        onchange: move |e| {
                                                                                            let parsed = e.value().trim().parse::<u32>().ok();
                                                                                            overrides.write().entry(sid_e.clone()).or_default().end = parsed;
                                                                                        },
                                                                                    }
                                                                                    button {
                                                                                        r#type: "button",
                                                                                        disabled: inspect_busy(),
                                                                                        class: "h-6 px-2 rounded border border-line2 bg-bg text-fg hover:border-blue cursor-pointer",
                                                                                        onclick: move |_| {
                                                                                            let Some(aid) = resolved_agent_id.peek().clone() else { return };
                                                                                            let ov = overrides.peek().get(&sid_apply).cloned().unwrap_or_default();
                                                                                            let sid_req = sid_apply.clone();
                                                                                            inspect_busy.set(true);
                                                                                            spawn(async move {
                                                                                                let mut req = json!({
                                                                                                    "agent_id": aid,
                                                                                                    "session_id": sid_req,
                                                                                                    "mode": if ov.mode.is_empty() { "recent" } else { &ov.mode },
                                                                                                });
                                                                                                if let Some(b) = ov.budget { req["budget"] = json!(b); }
                                                                                                if let Some(s) = ov.start { req["start"] = json!(s); }
                                                                                                if let Some(en) = ov.end { req["end"] = json!(en); }
                                                                                                match api::post_feature(wire::devflags::ROLL_AGENT_PREVIEW, "roll_session_inspect", &req).await {
                                                                                                    Ok(v) => {
                                                                                                        if let Some(ex) = v["excerpt"].as_str() {
                                                                                                            let mut map = overrides.write();
                                                                                                            map.entry(sid_req.clone()).or_default().edited_excerpt = Some(ex.to_owned());
                                                                                                            let cloned = map.clone();
                                                                                                            drop(map);
                                                                                                            re_preview(None, None, None, None, Some(cloned));
                                                                                                        }
                                                                                                    }
                                                                                                    Err(e) => error_msg.set(Some(e.message)),
                                                                                                }
                                                                                                inspect_busy.set(false);
                                                                                            });
                                                                                        },
                                                                                        "Refresh pull"
                                                                                    }
                                                                                }
                                                                                textarea {
                                                                                    class: "roll-inspect-excerpt min-h-[84px] p-2 rounded-[6px] border border-line2 bg-bg text-fg font-mono text-[11px] leading-relaxed outline-none focus:border-blue resize-y",
                                                                                    placeholder: "Memory excerpt (editable)",
                                                                                    value: "{cur_excerpt}",
                                                                                    oninput: move |e| {
                                                                                        overrides.write().entry(sid_ex.clone()).or_default().edited_excerpt = Some(e.value());
                                                                                    },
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

                                    // Unsummarized messages toggle (all N since last summary, no fixed turn cap)
                                    div { class: "flex items-center justify-between gap-2 pt-1 border-t border-line/60",
                                        label { class: "flex items-center gap-2 cursor-pointer",
                                            input {
                                                r#type: "checkbox",
                                                class: "roll-unsummarized-checkbox",
                                                checked: d.unsummarized.enabled,
                                                onchange: move |e| {
                                                    let on = e.checked();
                                                    include_unsummarized.set(Some(on));
                                                    re_preview(None, None, Some(on), None, None);
                                                },
                                            }
                                            span { class: "text-fg font-medium",
                                                "Include unsummarized messages (all {d.unsummarized.total_count} since last summary)"
                                            }
                                        }
                                        span { class: "text-[11px] font-mono text-muted",
                                            "~{format_commas(d.unsummarized.tokens)} tok"
                                        }
                                    }

                                    // Preview full assembled handoff (raw body only — zero nonce/delimiters)
                                    div { class: "flex flex-col gap-1.5",
                                        button {
                                            r#type: "button",
                                            class: "roll-preview-full-btn self-start text-[11.5px] text-blue hover:underline cursor-pointer",
                                            onclick: move |_| preview_full_open.toggle(),
                                            if preview_full_open() { "Hide assembled handoff" } else { "Preview full assembled handoff" }
                                        }
                                        if preview_full_open() {
                                            {
                                                let txt = edited_handoff().unwrap_or_else(|| d.handoff_text.clone());
                                                rsx! {
                                                    textarea {
                                                        class: "roll-full-handoff-editor min-h-[120px] p-2 rounded-[7px] border border-line2 bg-bg text-fg font-mono text-[11px] leading-relaxed outline-none focus:border-blue resize-y",
                                                        value: "{txt}",
                                                        oninput: move |e| edited_handoff.set(Some(e.value())),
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

                        // Pills: Same folder + Mailbox moves automatically
                        div { class: "shrink-0 flex flex-wrap items-center gap-2 text-[11.5px]",
                            span { class: "px-2.5 py-1 rounded-full border border-line2 bg-bg text-fg",
                                "Same folder"
                            }
                            if let Some(ref mb) = d.agent.mailbox {
                                span { class: "px-2.5 py-1 rounded-full border border-blue/35 bg-blue/10 text-blue font-mono text-[11px]",
                                    "Mailbox moves automatically: {privacy.text(mb)}"
                                }
                            }
                        }
                    } else if loading() {
                        div { class: "py-8 text-center text-[12.5px] text-muted", "Preparing Roll preview…" }
                    }
                }

                // Footer (zero modal task prompt — opens ready in the normal chat composer)
                div { class: "shrink-0 px-4 py-3 border-t border-line bg-bg/40 flex flex-wrap items-center justify-between gap-3",
                    span { class: "text-[11.5px] text-muted",
                        "Opens ready in chat composer. Old session archived; temporary grants reset."
                    }
                    div { class: "flex items-center gap-2 shrink-0",
                        button {
                            r#type: "button",
                            class: "h-8 px-3 rounded-[7px] border border-line2 bg-bg text-muted text-[12px] cursor-pointer hover:text-fg",
                            onclick: move |_| on_close.call(()),
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            disabled: executing() || loading() || dto_opt.is_none(),
                            class: "roll-start-btn h-8 px-3.5 rounded-[7px] bg-blue text-accent-ink font-semibold text-[12px] cursor-pointer hover:brightness-110 disabled:opacity-50",
                            onclick: move |_| {
                                let Some(d) = preview.peek().clone() else { return };
                                let aid = d.agent.agent_id.clone();
                                let prov = target_provider.peek().clone();
                                let role_val = edit_role.peek().trim().to_owned();
                                let mission_val = edit_mission.peek().clone();
                                let rules_val = edit_rules.peek().clone();
                                let handoff_val = edited_handoff.peek().clone().unwrap_or_else(|| d.handoff_text.clone());
                                let prh = d.preview_role_hash.clone();
                                let pmh = d.preview_mission_hash.clone();
                                let puh = d.preview_rules_hash.clone();
                                let on_intent = pctx.on_intent;

                                executing.set(true);
                                error_msg.set(None);
                                conflict_banner.set(None);
                                spawn(async move {
                                    let req = json!({
                                        "agent_id": aid,
                                        "target_provider": prov,
                                        "preview_role_hash": prh,
                                        "preview_mission_hash": pmh,
                                        "preview_rules_hash": puh,
                                        "role": if role_val.is_empty() { Value::Null } else { json!(role_val) },
                                        "core_mission": mission_val,
                                        "additional_instructions": rules_val,
                                        "handoff_text": handoff_val,
                                    });
                                    match api::post_feature(wire::devflags::ROLL_AGENT_PREVIEW, "roll_execute", &req).await {
                                        Ok(v) => {
                                            executing.set(false);
                                            if let Some(new_sid) = v["new_session_id"].as_str() {
                                                roll_ui.attached_sessions.write().insert(new_sid.to_owned());
                                            }
                                            roll_ui.bump_refresh();
                                            on_close.call(());
                                            if let Some(new_sid) = v["new_session_id"].as_str() {
                                                let old_sid = v["old_session_id"]
                                                    .as_str()
                                                    .filter(|s| !s.is_empty())
                                                    .map(|s| SessionId::new(s.to_owned()));
                                                on_intent.call(ChatIntent::OpenRolled {
                                                    old_session_id: old_sid,
                                                    new_session_id: SessionId::new(new_sid.to_owned()),
                                                });
                                                // Focus the normal chat composer cleanly once the fresh session opens.
                                                spawn(async move {
                                                    crate::clock::sleep_ms(120).await;
                                                    #[cfg(target_arch = "wasm32")]
                                                    {
                                                        use wasm_bindgen::JsCast;
                                                        if let Some(el) = web_sys::window()
                                                            .and_then(|w| w.document())
                                                            .and_then(|doc| doc.query_selector(".pane[data-focused='yes'] textarea, main textarea").ok().flatten())
                                                            .and_then(|el| el.dyn_into::<web_sys::HtmlElement>().ok())
                                                        {
                                                            let _ = el.focus();
                                                        }
                                                    }
                                                });
                                            }
                                        }
                                        Err(e) if e.is_instructions_changed() => {
                                            // 409 INSTRUCTIONS_CHANGED: reload fresh instructions and auto-open Advanced!
                                            executing.set(false);
                                            conflict_banner.set(Some(
                                                "Instructions changed in another window before Roll launched. Reloaded updated instructions below for review.".into()
                                            ));
                                            let ovs = overrides.peek().clone();
                                            let sel_vec = selected_sessions
                                                .peek()
                                                .clone()
                                                .map(|s| s.into_iter().collect::<Vec<_>>());
                                            fetch_preview(
                                                aid,
                                                Some(prov),
                                                Some(depth.peek().clone()),
                                                *include_unsummarized.peek(),
                                                sel_vec,
                                                ovs,
                                                true,
                                                true,
                                            );
                                        }
                                        Err(e) => {
                                            executing.set(false);
                                            error_msg.set(Some(e.message));
                                        }
                                    }
                                });
                            },
                            if executing() { "Starting Fresh Session…" } else { "Start Fresh Session" }
                        }
                    }
                }
            }
        }
    }
}
