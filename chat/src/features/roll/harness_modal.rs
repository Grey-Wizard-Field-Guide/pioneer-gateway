//! `Roll from Harness` modal: read-only discovery of external CLI conversations via `MachineIndex`,
//! explicit per-field AI drafting (`role` | `mission` | `standing_rules`), and atomic 3-phase roll
//! into a Pioneer Registered Agent.
//!
//! - Zero automatic outbound summarizer calls on modal open or row pick.
//! - Clicking a row prefills Name from thread title, working folder, and matching project, and
//!   shows read-only metadata plus a muted caption naming the active summarizer (or disables
//!   per-field Draft buttons if unconfigured).
//! - Blocked calmly whenever Privacy Mode is ON so unmasked text never enters editable inputs
//!   and `external_id` is never rendered.

use agent_client_protocol_schema::v1::SessionId;
use dioxus::prelude::*;
use serde_json::{Value, json};

use crate::components::{AgentIcon, PaneCtx, open_box::OpenCtx};
use crate::model::ChatIntent;

use super::RollUiCtx;
use super::api::{
    self, HarnessConversationRowDto, HarnessDraftResponseDto, ProviderDto, SummarizerStatusDto,
};

/// Human-readable source harness badge shown on each external conversation row.
pub(crate) fn source_harness_badge(source: &str, kind: wire::AgentKind) -> &'static str {
    let s = source.trim().to_ascii_lowercase();
    if s.contains("claude") {
        return "Claude Code";
    }
    if s.contains("codex") {
        return "Codex";
    }
    if s.contains("antigravity") {
        return "Antigravity";
    }
    if s.contains("opencode") {
        return "OpenCode";
    }
    match kind.key() {
        "claude" => "Claude Code",
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        "opencode" => "OpenCode",
        _ => "External",
    }
}

/// Match an external conversation's source harness to the best available target provider ID.
pub(crate) fn match_target_provider_id(
    providers: &[ProviderDto],
    source: &str,
    kind: wire::AgentKind,
) -> Option<String> {
    let s = source.trim().to_ascii_lowercase();
    let preferred_id = if s.contains("antigravity") {
        Some("antigravity")
    } else if s.contains("claude") {
        Some("claude")
    } else if s.contains("codex") {
        Some("codex")
    } else if s.contains("opencode") {
        Some("opencode")
    } else {
        None
    };
    if let Some(pid) = preferred_id {
        if let Some(p) = providers.iter().find(|p| p.id.eq_ignore_ascii_case(pid)) {
            return Some(p.id.clone());
        }
    }
    if let Some(p) = providers.iter().find(|p| p.kind == kind) {
        return Some(p.id.clone());
    }
    None
}

#[component]
pub fn RollFromHarnessModal(
    providers: Vec<ProviderDto>,
    on_rolled: EventHandler<String>,
    on_close: EventHandler<()>,
) -> Element {
    let pctx = use_context::<PaneCtx>();
    let open_ctx = try_consume_context::<OpenCtx>();
    let mut roll_ui = use_context::<RollUiCtx>();
    let privacy_on = crate::safeshare::on();
    let privacy = crate::features::privacy_hooks();

    // Privacy Mode guard: block mutating form completely with calm neutral notice.
    if privacy_on {
        return rsx! {
            div {
                class: "fixed inset-0 z-50 bg-bg/75 grid place-items-center p-4",
                "data-proto-roll-agent-preview": "roll-from-harness",
                onclick: move |_| on_close.call(()),
                div {
                    class: "w-[480px] max-w-full rounded-[12px] border border-line2 bg-panel shadow-2xl p-5 flex flex-col gap-3 text-[12.5px]",
                    "data-dialog": "roll-from-harness",
                    "data-privacy-blocked": "yes",
                    onclick: move |e| e.stop_propagation(),
                    div { class: "flex items-center justify-between gap-2",
                        span { class: "text-[14.5px] font-semibold text-fg-strong", "Roll from Harness" }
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

    let projects: Vec<wire::Project> = pctx.ws.read().projects.clone();

    let mut rows = use_signal(Vec::<HarnessConversationRowDto>::new);
    let mut total = use_signal(|| 0usize);
    let mut list_loading = use_signal(|| true);
    let mut list_error = use_signal(|| Option::<String>::None);
    let mut search_query = use_signal(String::new);
    let mut kind_filter = use_signal(String::new);

    let mut summarizer = use_signal(|| Option::<SummarizerStatusDto>::None);
    let mut selected_row = use_signal(|| Option::<HarnessConversationRowDto>::None);

    // Form fields
    let mut name = use_signal(String::new);
    let mut role = use_signal(String::new);
    let mut mission = use_signal(String::new);
    let mut standing_rules = use_signal(String::new);
    let mut handoff_summary = use_signal(String::new);
    let mut target_project_id = use_signal(|| {
        projects
            .iter()
            .find(|p| !p.private)
            .map(|p| p.id.clone())
            .unwrap_or_default()
    });
    let mut working_folder = use_signal(String::new);
    let mut target_agent_kind = use_signal(|| providers.first().map(|p| p.id.clone()).unwrap_or_default());
    let mut target_model = use_signal(String::new);
    let mut mailbox = use_signal(String::new);

    // AI draft markers & digest
    let mut ai_role = use_signal(|| false);
    let mut ai_mission = use_signal(|| false);
    let mut ai_rules = use_signal(|| false);
    let mut draft_digest = use_signal(|| Option::<String>::None);
    let mut drafting_field = use_signal(|| Option::<String>::None);
    let mut draft_error = use_signal(|| Option::<String>::None);
    let mut summarizer_notice = use_signal(|| Option::<String>::None);

    // Explicit confirmations
    let mut confirm_add_folder = use_signal(|| false);
    let mut confirm_cross_project = use_signal(|| false);
    let mut confirm_duplicate_import = use_signal(|| false);
    let mut need_folder_confirm = use_signal(|| false);
    let mut need_cross_project_confirm = use_signal(|| false);
    let mut need_duplicate_confirm = use_signal(|| false);

    let mut submitting = use_signal(|| false);
    let mut submit_error = use_signal(|| Option::<String>::None);
    let mut initialized = use_signal(|| false);
    let mut search_gen = use_signal(|| 0u64);

    let mut fetch_list = move |q: String, k: String| {
        let my_gen = search_gen.peek().wrapping_add(1);
        search_gen.set(my_gen);
        list_loading.set(true);
        list_error.set(None);
        spawn(async move {
            let mut body = json!({
                "window": crate::link::window_id(),
                "limit": 100,
                "offset": 0,
            });
            if !q.trim().is_empty() {
                body["query"] = json!(q.trim());
            }
            if !k.trim().is_empty() {
                body["kind"] = json!(k.trim());
            }
            let res = api::post_feature(
                wire::devflags::ROLL_AGENT_PREVIEW,
                "harness_conversations_list",
                &body,
            )
            .await;
            if *search_gen.peek() != my_gen {
                return;
            }
            match res {
                Ok(v) => {
                    let parsed: Vec<HarnessConversationRowDto> =
                        serde_json::from_value(v["rows"].clone()).unwrap_or_default();
                    let tot = v["total"].as_u64().unwrap_or(parsed.len() as u64) as usize;
                    rows.set(parsed);
                    total.set(tot);
                }
                Err(e) => {
                    list_error.set(Some(api::mask_error(&privacy, &e.message)));
                }
            }
            list_loading.set(false);
        });
    };

    use_effect(move || {
        if *initialized.peek() {
            return;
        }
        initialized.set(true);
        fetch_list(String::new(), String::new());
        spawn(async move {
            if let Ok(v) = api::post_feature(
                wire::devflags::ROLL_AGENT_PREVIEW,
                "summarizer_status",
                &json!({}),
            )
            .await
            {
                if let Ok(dto) = serde_json::from_value::<SummarizerStatusDto>(v) {
                    summarizer.set(Some(dto));
                }
            }
        });
    });

    // Trigger per-field AI draft ONLY on explicit button click.
    let run_field_draft = move |field: &'static str| {
        let Some(row) = selected_row.peek().clone() else {
            return;
        };
        let Some(st) = summarizer.peek().clone() else {
            return;
        };
        let Some(fp) = st.destination_fingerprint.clone() else {
            return;
        };
        let proj = target_project_id.peek().clone();
        let req_source = row.source.clone();
        let req_external_id = row.external_id.clone();
        draft_error.set(None);
        summarizer_notice.set(None);
        drafting_field.set(Some(field.to_owned()));

        spawn(async move {
            let mut body = json!({
                "window": crate::link::window_id(),
                "source": req_source,
                "external_id": req_external_id,
                "field": field,
                "scope": field,
                "destination_fingerprint": fp,
            });
            if !proj.trim().is_empty() {
                body["target_project_id"] = json!(proj);
            }
            let res = api::post_feature(
                wire::devflags::ROLL_AGENT_PREVIEW,
                "agents_draft_from_harness",
                &body,
            )
            .await;
            // Drop stale response cleanly if user switched to a different conversation while drafting.
            let still_same_row = selected_row
                .peek()
                .as_ref()
                .is_some_and(|s| s.source == req_source && s.external_id == req_external_id);
            if !still_same_row {
                return;
            }
            match res {
                Ok(v) => {
                    if let Ok(resp) = serde_json::from_value::<HarnessDraftResponseDto>(v) {
                        // Update ONLY the requested field — never clobber user edits in other fields!
                        match field {
                            "role" => {
                                role.set(resp.value.clone());
                                ai_role.set(!resp.value.trim().is_empty());
                            }
                            "mission" => {
                                mission.set(resp.value.clone());
                                ai_mission.set(!resp.value.trim().is_empty());
                            }
                            "standing_rules" => {
                                standing_rules.set(resp.value.clone());
                                ai_rules.set(!resp.value.trim().is_empty());
                            }
                            _ => {}
                        }
                        if !resp.draft_digest.is_empty() {
                            draft_digest.set(Some(resp.draft_digest));
                        }
                    } else {
                        draft_error.set(Some("Could not decode draft output.".into()));
                    }
                }
                Err(e) if e.is_summarizer_changed() => {
                    if let Some(detail) = e.detail {
                        if let Ok(fresh) = serde_json::from_value::<SummarizerStatusDto>(detail) {
                            summarizer.set(Some(fresh));
                        }
                    }
                    summarizer_notice.set(Some(
                        "Summarizer destination changed. Updated caption below; review and click Draft again.".into(),
                    ));
                }
                Err(e) => {
                    draft_error.set(Some(api::mask_error(&privacy, &e.message)));
                }
            }
            drafting_field.set(None);
        });
    };

    let sum_opt = summarizer.read().clone();
    let sel_opt = selected_row.read().clone();
    let is_drafting = drafting_field().is_some();
    let can_draft = sel_opt.is_some()
        && sum_opt.as_ref().is_some_and(|s| s.available)
        && !is_drafting;

    // Live allowed models for selected target harness from OpenCtx registry.
    let allowed_models: Vec<wire::ModeInfo> = {
        let chosen_id = target_agent_kind();
        open_ctx
            .map(|o| {
                o.registry
                    .read()
                    .agents
                    .iter()
                    .find(|a| a.id.0 == chosen_id)
                    .map(|a| a.models.clone())
                    .unwrap_or_default()
            })
            .unwrap_or_default()
    };

    let mut draft_role = run_field_draft.clone();
    let mut draft_mission = run_field_draft.clone();
    let mut draft_rules = run_field_draft.clone();
    let mut search_fetch = fetch_list.clone();
    let mut filter_fetch = fetch_list.clone();

    let all_rows = rows.read().clone();
    let default_proj_id = projects
        .iter()
        .find(|p| !p.private)
        .map(|p| p.id.clone())
        .unwrap_or_default();

    rsx! {
        div {
            class: "harness-roll-backdrop fixed inset-0 z-50 bg-bg/75 grid place-items-center p-3 sm:p-4 overflow-y-auto",
            "data-proto-roll-agent-preview": "roll-from-harness",
            onclick: move |_| on_close.call(()),
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape {
                    e.stop_propagation();
                    on_close.call(());
                }
            },
            div {
                class: "harness-roll-dialog w-full max-w-[960px] max-h-[92vh] flex flex-col rounded-[14px] border border-line2 bg-panel shadow-[0_24px_64px_rgba(0,0,0,.6)] overflow-hidden text-fg",
                "data-dialog": "roll-from-harness",
                onclick: move |e| e.stop_propagation(),

                // Header
                div { class: "shrink-0 px-4 py-3 border-b border-line flex items-center justify-between gap-2",
                    div { class: "flex flex-col gap-0.5 min-w-0",
                        span { class: "text-[14.5px] font-semibold text-fg-strong", "Roll from Harness" }
                        span { class: "text-[11.5px] text-muted",
                            "Import an external CLI conversation read-only into a Pioneer Agent. External harness files are never modified."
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

                // Body: Left conversation picker + Right agent profile & target settings
                div { class: "flex-1 flex flex-col md:flex-row min-h-0 overflow-hidden",
                    // Left: Read-only external conversation picker
                    div { class: "w-full md:w-[340px] shrink-0 border-b md:border-b-0 md:border-r border-line bg-bg/40 flex flex-col min-h-0 max-h-[38vh] md:max-h-none",
                        div { class: "shrink-0 p-2.5 border-b border-line flex items-center gap-1.5",
                            input {
                                r#type: "text",
                                class: "harness-picker-search h-7 flex-1 min-w-0 px-2 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] outline-none focus:border-blue",
                                placeholder: "Search {total()} external threads…",
                                value: "{search_query}",
                                oninput: move |e| {
                                    let q = e.value();
                                    search_query.set(q.clone());
                                    search_fetch(q, kind_filter.peek().clone());
                                },
                            }
                            select {
                                class: "harness-picker-kind h-7 px-1.5 rounded-[7px] border border-line2 bg-bg text-fg text-[11.5px] outline-none focus:border-blue",
                                value: "{kind_filter}",
                                onchange: move |e| {
                                    let k = e.value();
                                    kind_filter.set(k.clone());
                                    filter_fetch(search_query.peek().clone(), k);
                                },
                                option { value: "", "All" }
                                option { value: "claude", "Claude" }
                                option { value: "codex", "Codex" }
                                option { value: "antigravity", "Antigravity" }
                                option { value: "opencode", "OpenCode" }
                            }
                        }
                        div { class: "flex-1 overflow-y-auto p-1.5 flex flex-col gap-1",
                            if let Some(err) = list_error() {
                                div { class: "p-2 text-[11.5px] text-red break-words", "{err}" }
                            } else if list_loading() {
                                div { class: "p-3 text-[12px] text-muted", "Scanning local harness conversations…" }
                            } else if all_rows.is_empty() {
                                div { class: "p-3 text-[12px] text-muted", "No external CLI conversations found." }
                            } else {
                                for row in all_rows {
                                    {
                                        let is_sel = sel_opt.as_ref().is_some_and(|s| {
                                            s.source == row.source && s.external_id == row.external_id
                                        });
                                        let r_pick = row.clone();
                                        let fallback_proj = default_proj_id.clone();
                                        let providers_for_pick = providers.clone();
                                        let src_badge = source_harness_badge(&row.source, row.kind);
                                        let cls = if is_sel {
                                            "harness-picker-row text-left p-2 rounded-[8px] border border-blue bg-blue/12 flex flex-col gap-1 cursor-pointer"
                                        } else {
                                            "harness-picker-row text-left p-2 rounded-[8px] border border-transparent hover:border-line2 hover:bg-raised/40 flex flex-col gap-1 cursor-pointer"
                                        };
                                        rsx! {
                                            button {
                                                key: "{row.source}:{row.external_id}",
                                                r#type: "button",
                                                class: "{cls}",
                                                "data-selected": if is_sel { "yes" } else { "no" },
                                                "data-source": "{row.source}",
                                                onclick: move |_| {
                                                    // Zero automatic outbound summarizer call on row pick!
                                                    let switched = selected_row.peek().as_ref().is_none_or(|s| {
                                                        s.source != r_pick.source || s.external_id != r_pick.external_id
                                                    });
                                                    let title_clean = if r_pick.title.trim().is_empty() {
                                                        format!("{} agent", r_pick.source)
                                                    } else {
                                                        r_pick.title.trim().chars().take(80).collect()
                                                    };
                                                    name.set(title_clean);
                                                    working_folder.set(r_pick.folder_path.clone());
                                                    if switched {
                                                        role.set(String::new());
                                                        mission.set(String::new());
                                                        standing_rules.set(String::new());
                                                        handoff_summary.set(String::new());
                                                        ai_role.set(false);
                                                        ai_mission.set(false);
                                                        ai_rules.set(false);
                                                        draft_digest.set(None);
                                                        drafting_field.set(None);
                                                        target_project_id.set(
                                                            r_pick
                                                                .matching_project_id
                                                                .clone()
                                                                .unwrap_or_else(|| fallback_proj.clone()),
                                                        );
                                                        if let Some(matched_id) = match_target_provider_id(
                                                            &providers_for_pick,
                                                            &r_pick.source,
                                                            r_pick.kind,
                                                        ) {
                                                            target_agent_kind.set(matched_id);
                                                            target_model.set(String::new());
                                                        }
                                                    } else if let Some(ref pid) = r_pick.matching_project_id {
                                                        target_project_id.set(pid.clone());
                                                    }
                                                    need_folder_confirm.set(false);
                                                    need_cross_project_confirm.set(false);
                                                    need_duplicate_confirm.set(r_pick.already_rolled);
                                                    confirm_add_folder.set(false);
                                                    confirm_cross_project.set(false);
                                                    confirm_duplicate_import.set(false);
                                                    draft_error.set(None);
                                                    submit_error.set(None);
                                                    selected_row.set(Some(r_pick.clone()));
                                                },
                                                div { class: "flex items-center gap-1.5 min-w-0",
                                                    AgentIcon { kind: row.kind, size: 13 }
                                                    span { class: "text-[12px] font-medium text-fg-strong truncate flex-1", "{row.title}" }
                                                    span {
                                                        class: "harness-source-badge shrink-0 px-1.5 py-0.2 rounded bg-raised border border-line text-[10px] font-medium text-muted",
                                                        "{src_badge}"
                                                    }
                                                }
                                                div { class: "flex flex-wrap items-center gap-1.5 text-[10.5px] text-muted",
                                                    span { class: "font-mono truncate max-w-[180px]", "{row.folder_display}" }
                                                    if row.already_rolled {
                                                        span { class: "px-1.5 py-0.2 rounded bg-raised border border-line text-fg text-[10px]", "Already rolled" }
                                                    }
                                                    if row.in_private_project {
                                                        span { class: "px-1.5 py-0.2 rounded bg-yellow/15 text-yellow text-[10px]", "Private project" }
                                                    }
                                                }
                                                if let Some(ref note) = row.running_note {
                                                    div { class: "text-[10.5px] text-yellow truncate", "{note}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Right: Agent definition & target controls
                    div { class: "flex-1 overflow-y-auto p-4 flex flex-col gap-3 text-[12px] min-w-0",
                        if let Some(ref row) = sel_opt {
                            // Read-only source summary + subtle muted summarizer caption
                            div { class: "p-2.5 rounded-[8px] border border-line bg-bg/60 flex flex-col gap-1 min-w-0",
                                div { class: "flex flex-wrap items-center justify-between gap-2",
                                    span { class: "font-medium text-fg-strong truncate", "Source: {row.source} · {row.folder_display}" }
                                    span { class: "text-[11px] text-faint font-mono shrink-0", "{row.updated_at}" }
                                }
                                if let Some(ref st) = sum_opt {
                                    if st.available {
                                        {
                                            let dest = st.destination_label.clone().unwrap_or_default();
                                            rsx! {
                                                div {
                                                    class: "harness-summarizer-caption text-[11px] text-muted",
                                                    "data-destination-kind": st.destination_kind.clone().unwrap_or_default(),
                                                    "Drafting via {dest} (click Draft beside any field below; nothing is sent automatically)."
                                                }
                                            }
                                        }
                                    } else {
                                        div { class: "harness-summarizer-caption text-[11px] text-muted",
                                            "No summarizer model configured — per-field Draft buttons are disabled; type fields manually."
                                        }
                                    }
                                }
                                if row.in_private_project {
                                    div { class: "harness-private-warn text-[11px] text-yellow",
                                        "This conversation lives inside a Private Project folder — check your summarizer destination before clicking Draft."
                                    }
                                }
                                if let Some(ref notice) = summarizer_notice() {
                                    div { class: "text-[11px] text-yellow font-medium", "{notice}" }
                                }
                                if let Some(ref err) = draft_error() {
                                    div { class: "text-[11px] text-red break-words", "{err}" }
                                }
                            }

                            // Name
                            div { class: "flex flex-col gap-1",
                                label { class: "text-[11.5px] font-semibold text-muted", "Agent Name (required)" }
                                crate::components::VoiceTextInput {
                                    class: "harness-input-name h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg-strong text-[12.5px] outline-none focus:border-blue".to_owned(),
                                    maxlength: Some("80".to_owned()),
                                    value: name(),
                                    oninput: move |e: FormEvent| name.set(e.value()),
                                }
                            }

                            // Role + per-field Draft button
                            div { class: "flex flex-col gap-1",
                                div { class: "flex items-center justify-between gap-2",
                                    div { class: "flex items-center gap-2",
                                        label { class: "text-[11.5px] font-semibold text-muted", "Role / Job Type" }
                                        if ai_role() {
                                            span { class: "px-1.5 py-0.5 rounded bg-yellow/15 text-yellow text-[10.5px] font-medium", "AI-drafted" }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: !can_draft,
                                        "data-draft-field": "role",
                                        class: "harness-draft-btn h-6 px-2 rounded-[6px] border border-line2 bg-bg text-fg text-[11px] font-medium hover:border-blue hover:text-blue cursor-pointer disabled:opacity-45 disabled:cursor-not-allowed",
                                        onclick: move |_| draft_role("role"),
                                        if drafting_field().as_deref() == Some("role") { "Drafting…" } else { "Draft" }
                                    }
                                }
                                crate::components::VoiceTextInput {
                                    class: "harness-input-role h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg text-[12.5px] outline-none focus:border-blue".to_owned(),
                                    maxlength: Some("80".to_owned()),
                                    placeholder: "e.g. Build Engineer".to_owned(),
                                    value: role(),
                                    oninput: move |e: FormEvent| {
                                        role.set(e.value());
                                        ai_role.set(false);
                                    },
                                }
                            }

                            // Core Mission + per-field Draft button
                            div { class: "flex flex-col gap-1",
                                div { class: "flex items-center justify-between gap-2",
                                    div { class: "flex items-center gap-2",
                                        label { class: "text-[11.5px] font-semibold text-muted", "Core Mission" }
                                        if ai_mission() {
                                            span { class: "px-1.5 py-0.5 rounded bg-yellow/15 text-yellow text-[10.5px] font-medium", "AI-drafted" }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: !can_draft,
                                        "data-draft-field": "mission",
                                        class: "harness-draft-btn h-6 px-2 rounded-[6px] border border-line2 bg-bg text-fg text-[11px] font-medium hover:border-blue hover:text-blue cursor-pointer disabled:opacity-45 disabled:cursor-not-allowed",
                                        onclick: move |_| draft_mission("mission"),
                                        if drafting_field().as_deref() == Some("mission") { "Drafting…" } else { "Draft" }
                                    }
                                }
                                crate::components::VoiceTextArea {
                                    class: "harness-input-mission min-h-[68px] p-2 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] leading-relaxed outline-none focus:border-blue resize-y".to_owned(),
                                    placeholder: "What this agent owns and what done looks like.".to_owned(),
                                    value: mission(),
                                    oninput: move |e: FormEvent| {
                                        mission.set(e.value());
                                        ai_mission.set(false);
                                    },
                                }
                            }

                            // Standing Rules + per-field Draft button
                            div { class: "flex flex-col gap-1",
                                div { class: "flex items-center justify-between gap-2",
                                    div { class: "flex items-center gap-2",
                                        label { class: "text-[11.5px] font-semibold text-muted", "Standing Rules" }
                                        if ai_rules() {
                                            span { class: "px-1.5 py-0.5 rounded bg-yellow/15 text-yellow text-[10.5px] font-medium", "AI-drafted" }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: !can_draft,
                                        "data-draft-field": "standing_rules",
                                        class: "harness-draft-btn h-6 px-2 rounded-[6px] border border-line2 bg-bg text-fg text-[11px] font-medium hover:border-blue hover:text-blue cursor-pointer disabled:opacity-45 disabled:cursor-not-allowed",
                                        onclick: move |_| draft_rules("standing_rules"),
                                        if drafting_field().as_deref() == Some("standing_rules") { "Drafting…" } else { "Draft" }
                                    }
                                }
                                crate::components::VoiceTextArea {
                                    class: "harness-input-rules min-h-[96px] p-2 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] leading-relaxed outline-none focus:border-blue resize-y".to_owned(),
                                    placeholder: "Standing guardrails and rules carried into every Roll.".to_owned(),
                                    value: standing_rules(),
                                    oninput: move |e: FormEvent| {
                                        standing_rules.set(e.value());
                                        ai_rules.set(false);
                                    },
                                }
                            }

                            // Handoff Summary
                            div { class: "flex flex-col gap-1",
                                label { class: "text-[11.5px] font-semibold text-muted", "Initial Handoff Notes (optional)" }
                                crate::components::VoiceTextArea {
                                    class: "harness-input-handoff min-h-[60px] p-2 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] leading-relaxed outline-none focus:border-blue resize-y".to_owned(),
                                    placeholder: "Key context for the first Pioneer session (shared as background notes only).".to_owned(),
                                    value: handoff_summary(),
                                    oninput: move |e: FormEvent| handoff_summary.set(e.value()),
                                }
                            }

                            // Target Project, Folder, Harness, Model, Fresh Mailbox
                            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3 pt-2 border-t border-line/70",
                                div { class: "flex flex-col gap-1",
                                    label { class: "text-[11.5px] font-semibold text-muted", "Target Project" }
                                    select {
                                        class: "harness-select-project h-8 px-2 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] outline-none focus:border-blue",
                                        value: "{target_project_id}",
                                        onchange: move |e| target_project_id.set(e.value()),
                                        option {
                                            value: "",
                                            disabled: true,
                                            selected: target_project_id().is_empty(),
                                            "Choose a project"
                                        }
                                        for p in &projects {
                                            option {
                                                key: "{p.id}",
                                                value: "{p.id}",
                                                selected: p.id == target_project_id(),
                                                "{p.name}"
                                            }
                                        }
                                    }
                                }
                                div { class: "flex flex-col gap-1",
                                    label { class: "text-[11.5px] font-semibold text-muted", "Working Folder" }
                                    input {
                                        r#type: "text",
                                        class: "harness-input-folder h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg font-mono text-[11.5px] outline-none focus:border-blue",
                                        value: "{working_folder}",
                                        oninput: move |e| working_folder.set(e.value()),
                                    }
                                }
                                div { class: "flex flex-col gap-1",
                                    label { class: "text-[11.5px] font-semibold text-muted", "Target Harness" }
                                    select {
                                        class: "harness-select-kind h-8 px-2 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] outline-none focus:border-blue",
                                        value: "{target_agent_kind}",
                                        onchange: move |e| {
                                            target_agent_kind.set(e.value());
                                            target_model.set(String::new());
                                        },
                                        for p in &providers {
                                            option {
                                                key: "{p.id}",
                                                value: "{p.id}",
                                                selected: p.id == target_agent_kind(),
                                                "{p.label}"
                                            }
                                        }
                                    }
                                }
                                div { class: "flex flex-col gap-1",
                                    label { class: "text-[11.5px] font-semibold text-muted", "Model (optional)" }
                                    select {
                                        class: "harness-select-model h-8 px-2 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] outline-none focus:border-blue",
                                        value: "{target_model}",
                                        onchange: move |e| target_model.set(e.value()),
                                        option { value: "", selected: target_model().is_empty(), "Harness default" }
                                        for m in &allowed_models {
                                            option {
                                                key: "{m.id}",
                                                value: "{m.id}",
                                                selected: m.id == target_model(),
                                                "{m.name}"
                                            }
                                        }
                                    }
                                }
                                div { class: "flex flex-col gap-1 sm:col-span-2",
                                    label { class: "text-[11.5px] font-semibold text-muted", "Fresh Mailbox (optional)" }
                                    input {
                                        r#type: "text",
                                        class: "harness-input-mailbox h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg font-mono text-[11.5px] outline-none focus:border-blue",
                                        maxlength: "40",
                                        placeholder: "Leave blank or enter a brand-new mailbox handle",
                                        value: "{mailbox}",
                                        oninput: move |e| mailbox.set(e.value()),
                                    }
                                }
                            }

                            // Explicit consent checkboxes surfaced when required by host boundary rules
                            if need_folder_confirm() || need_cross_project_confirm() || need_duplicate_confirm() {
                                div { class: "p-2.5 rounded-[8px] border border-yellow/50 bg-yellow/10 flex flex-col gap-2 text-[11.5px]",
                                    if need_folder_confirm() {
                                        label { class: "flex items-center gap-2 cursor-pointer text-fg-strong",
                                            input {
                                                r#type: "checkbox",
                                                checked: confirm_add_folder(),
                                                onchange: move |e| confirm_add_folder.set(e.checked()),
                                            }
                                            span { "Add this working folder to the selected Project" }
                                        }
                                    }
                                    if need_cross_project_confirm() {
                                        label { class: "flex items-center gap-2 cursor-pointer text-fg-strong",
                                            input {
                                                r#type: "checkbox",
                                                checked: confirm_cross_project(),
                                                onchange: move |e| confirm_cross_project.set(e.checked()),
                                            }
                                            span { "Confirm cross-project folder attachment" }
                                        }
                                    }
                                    if need_duplicate_confirm() {
                                        label { class: "flex items-center gap-2 cursor-pointer text-fg-strong",
                                            input {
                                                r#type: "checkbox",
                                                checked: confirm_duplicate_import(),
                                                onchange: move |e| confirm_duplicate_import.set(e.checked()),
                                            }
                                            span { "This conversation was already rolled — create another Agent anyway" }
                                        }
                                    }
                                }
                            }

                            if let Some(err) = submit_error() {
                                div { class: "px-3 py-2 rounded-[8px] bg-red/15 border border-red/40 text-red text-[12px] break-words", "{err}" }
                            }
                        } else {
                            div { class: "h-full grid place-items-center text-muted text-[12.5px] py-12",
                                "Select an external harness conversation on the left to review and roll."
                            }
                        }
                    }
                }

                // Footer
                div { class: "shrink-0 px-4 py-3 border-t border-line bg-bg/40 flex items-center justify-between gap-3",
                    span { class: "text-[11.5px] text-muted",
                        "Starts a fresh Pioneer session in the target folder; external harness logs stay read-only."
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
                            disabled: submitting() || sel_opt.is_none() || name().trim().is_empty() || target_project_id().trim().is_empty(),
                            class: "harness-roll-submit-btn h-8 px-3.5 rounded-[7px] bg-blue text-accent-ink font-semibold text-[12px] cursor-pointer hover:brightness-110 disabled:opacity-50",
                            onclick: move |_| {
                                let Some(row) = selected_row.peek().clone() else { return };
                                let mut ai_fields: Vec<&str> = Vec::new();
                                if *ai_role.peek() { ai_fields.push("role"); }
                                if *ai_mission.peek() { ai_fields.push("mission"); }
                                if *ai_rules.peek() { ai_fields.push("standing_rules"); }
                                let n = name.peek().trim().to_owned();
                                let r = role.peek().trim().to_owned();
                                let m = mission.peek().clone();
                                let sr = standing_rules.peek().clone();
                                let hs = handoff_summary.peek().clone();
                                let pid = target_project_id.peek().trim().to_owned();
                                let wf = working_folder.peek().trim().to_owned();
                                let kind = target_agent_kind.peek().trim().to_owned();
                                let mdl = target_model.peek().trim().to_owned();
                                let mb = mailbox.peek().trim().to_owned();
                                let dig = draft_digest.peek().clone();
                                let c_add = *confirm_add_folder.peek();
                                let c_cross = *confirm_cross_project.peek();
                                let c_dup = *confirm_duplicate_import.peek();
                                let on_intent = pctx.on_intent;

                                submitting.set(true);
                                submit_error.set(None);
                                spawn(async move {
                                    let mut body = json!({
                                        "window": crate::link::window_id(),
                                        "source": row.source,
                                        "external_id": row.external_id,
                                        "target_project_id": pid,
                                        "working_folder": wf,
                                        "confirm_add_folder": c_add,
                                        "confirm_cross_project": c_cross,
                                        "confirm_duplicate_import": c_dup,
                                        "target_agent_kind": kind,
                                        "name": n,
                                        "role": if r.is_empty() { Value::Null } else { json!(r) },
                                        "mission": m,
                                        "standing_rules": sr,
                                        "handoff_summary": hs,
                                    });
                                    if !mdl.is_empty() {
                                        body["target_model"] = json!(mdl);
                                    }
                                    if !mb.is_empty() {
                                        body["mailbox"] = json!(mb);
                                    }
                                    if !ai_fields.is_empty() {
                                        body["ai_drafted_fields"] = json!(ai_fields);
                                    }
                                    if let Some(d) = dig {
                                        body["draft_digest"] = json!(d);
                                    }
                                    match api::post_feature(
                                        wire::devflags::ROLL_AGENT_PREVIEW,
                                        "agents_roll_from_harness",
                                        &body,
                                    )
                                    .await
                                    {
                                        Ok(v) => {
                                            submitting.set(false);
                                            if let Some(sid) = v["new_session_id"].as_str() {
                                                roll_ui.attached_sessions.write().insert(sid.to_owned());
                                            }
                                            roll_ui.bump_refresh();
                                            let aid = v["agent"]["agent_id"]
                                                .as_str()
                                                .unwrap_or("")
                                                .to_owned();
                                            if let Some(sid) = v["new_session_id"].as_str() {
                                                on_intent.call(ChatIntent::OpenIn {
                                                    session_id: SessionId::new(sid.to_owned()),
                                                    dir: Some(wire::SplitDir::Row),
                                                });
                                            }
                                            on_rolled.call(aid);
                                        }
                                        Err(e) => {
                                            submitting.set(false);
                                            match e.code.as_deref() {
                                                Some("FOLDER_CONFIRM_REQUIRED") => {
                                                    need_folder_confirm.set(true);
                                                }
                                                Some("CROSS_PROJECT_CONFIRM_REQUIRED") => {
                                                    need_cross_project_confirm.set(true);
                                                }
                                                Some("ALREADY_ROLLED") => {
                                                    need_duplicate_confirm.set(true);
                                                }
                                                _ => {}
                                            }
                                            submit_error.set(Some(api::mask_error(&privacy, &e.message)));
                                        }
                                    }
                                });
                            },
                            if submitting() { "Rolling…" } else { "Roll into Agent" }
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

    fn prov(id: &str, kind: wire::AgentKind) -> ProviderDto {
        ProviderDto {
            id: id.into(),
            label: id.into(),
            kind,
            window_tokens: 0,
            is_current: false,
        }
    }

    #[test]
    fn source_harness_badge_labels_all_harnesses() {
        assert_eq!(source_harness_badge("claude-code", wire::AgentKind::of("claude")), "Claude Code");
        assert_eq!(source_harness_badge("codex", wire::AgentKind::of("codex")), "Codex");
        assert_eq!(source_harness_badge("antigravity", wire::AgentKind::of("antigravity")), "Antigravity");
        assert_eq!(source_harness_badge("opencode", wire::AgentKind::of("opencode")), "OpenCode");
    }

    #[test]
    fn match_target_provider_id_defaults_to_source_harness() {
        let providers = vec![
            prov("claude", wire::AgentKind::of("claude")),
            prov("codex", wire::AgentKind::of("codex")),
            prov("antigravity", wire::AgentKind::of("antigravity")),
            prov("opencode", wire::AgentKind::of("opencode")),
        ];
        assert_eq!(
            match_target_provider_id(&providers, "antigravity", wire::AgentKind::of("antigravity")).as_deref(),
            Some("antigravity")
        );
        assert_eq!(
            match_target_provider_id(&providers, "claude-code", wire::AgentKind::of("claude")).as_deref(),
            Some("claude")
        );
        assert_eq!(
            match_target_provider_id(&providers, "codex", wire::AgentKind::of("codex")).as_deref(),
            Some("codex")
        );
        assert_eq!(
            match_target_provider_id(&providers, "opencode", wire::AgentKind::of("opencode")).as_deref(),
            Some("opencode")
        );
    }
}
