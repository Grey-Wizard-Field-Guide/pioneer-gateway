//! `Convert Existing Session to Agent` modal with On-Demand Summarizer Auto-Draft.
//!
//! - Zero background model calls on open (only lightweight read-only `summarizer_status`).
//! - Honest IP-derived destination disclosure (`This computer`, `Cloud via local Ollama`,
//!   `Private network`, or `Cloud`) bound via `destination_fingerprint` (`409 SUMMARIZER_CHANGED`).
//! - Whole-form `Draft all from chat` (with overwrite confirmation when user-typed text exists)
//!   and per-field `Draft` buttons beside Role, Core Mission, and Standing Rules.
//! - Amber `AI-drafted · review before saving` badges cleared immediately on human edit.
//! - Single primary button `Convert to Agent` paired with optional `Open Roll dialog after converting`.

use dioxus::prelude::*;
use serde_json::json;

use crate::components::{AgentIcon, open_box::OpenCtx};

use super::api::{
    self, DraftResponseDto, SummarizerStatusDto, short_folder_name,
};
use super::{ConvertTarget, RollUiCtx};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverwriteMode {
    ReplaceAll,
    FillBlankOnly,
}

#[component]
pub fn ConvertAgentDialogHost() -> Element {
    let mut roll_ui = use_context::<RollUiCtx>();
    let target = roll_ui.convert_target.read().clone();
    let Some(target) = target else {
        return rsx! {};
    };

    rsx! {
        ConvertAgentModal {
            target,
            on_close: move |_| roll_ui.convert_target.set(None),
        }
    }
}

#[component]
fn ConvertAgentModal(target: ConvertTarget, on_close: EventHandler<()>) -> Element {
    let mut roll_ui = use_context::<RollUiCtx>();
    let open_ctx = try_consume_context::<OpenCtx>();

    let mut status = use_signal(|| Option::<SummarizerStatusDto>::None);
    let mut status_loading = use_signal(|| true);
    let mut status_error = use_signal(|| Option::<String>::None);

    let mut name = use_signal(String::new);
    let mut role = use_signal(String::new);
    let mut core_mission = use_signal(String::new);
    let mut additional_instructions = use_signal(String::new);
    let mut new_mailbox = use_signal(String::new);
    let mut open_roll_after = use_signal(|| target.open_roll_after);

    let mut ai_role = use_signal(|| false);
    let mut ai_mission = use_signal(|| false);
    let mut ai_rules = use_signal(|| false);

    let mut drafting_scope = use_signal(|| Option::<String>::None);
    let mut draft_error = use_signal(|| Option::<String>::None);
    let mut last_failed_scope = use_signal(|| Option::<String>::None);
    let mut changed_notice = use_signal(|| Option::<String>::None);
    let mut overwrite_confirm = use_signal(|| false);

    let mut submitting = use_signal(|| false);
    let mut submit_error = use_signal(|| Option::<String>::None);
    let mut loaded_sid = use_signal(String::new);

    let sid_init = target.session_id.clone();
    use_effect(move || {
        if *loaded_sid.peek() == sid_init {
            return;
        }
        loaded_sid.set(sid_init.clone());
        let sid = sid_init.clone();
        status_loading.set(true);
        status_error.set(None);
        spawn(async move {
            match api::post_feature(
                wire::devflags::ROLL_AGENT_PREVIEW,
                "summarizer_status",
                &json!({ "session_id": sid }),
            )
            .await
            {
                Ok(v) => {
                    if let Ok(dto) = serde_json::from_value::<SummarizerStatusDto>(v) {
                        if name.peek().trim().is_empty() && !dto.session_title.is_empty() {
                            name.set(dto.session_title.clone());
                        }
                        status.set(Some(dto));
                    } else {
                        status_error.set(Some("Could not read summarizer status.".into()));
                    }
                }
                Err(e) => {
                    status_error.set(Some(e.message));
                }
            }
            status_loading.set(false);
        });
    });

    let sid_for_draft = target.session_id.clone();
    let run_draft = move |scope: &'static str, overwrite: OverwriteMode| {
        let Some(st) = status.peek().clone() else {
            return;
        };
        let Some(fp) = st.destination_fingerprint.clone() else {
            return;
        };
        let sid = sid_for_draft.clone();
        overwrite_confirm.set(false);
        draft_error.set(None);
        last_failed_scope.set(None);
        changed_notice.set(None);
        drafting_scope.set(Some(scope.to_owned()));

        spawn(async move {
            let body = json!({
                "session_id": sid,
                "scope": scope,
                "destination_fingerprint": fp,
            });
            match api::post_feature(
                wire::devflags::ROLL_AGENT_PREVIEW,
                "agents_draft_from_session",
                &body,
            )
            .await
            {
                Ok(v) => {
                    if let Ok(resp) = serde_json::from_value::<DraftResponseDto>(v) {
                        if let Some(r) = resp.draft.role {
                            let apply = scope == "role"
                                || overwrite == OverwriteMode::ReplaceAll
                                || role.peek().trim().is_empty();
                            if apply {
                                role.set(r.clone());
                                ai_role.set(!r.trim().is_empty());
                            }
                        }
                        if let Some(m) = resp.draft.core_mission {
                            let apply = scope == "core_mission"
                                || overwrite == OverwriteMode::ReplaceAll
                                || core_mission.peek().trim().is_empty();
                            if apply {
                                core_mission.set(m.clone());
                                ai_mission.set(!m.trim().is_empty());
                            }
                        }
                        if let Some(a) = resp.draft.additional_instructions {
                            let apply = scope == "additional_instructions"
                                || overwrite == OverwriteMode::ReplaceAll
                                || additional_instructions.peek().trim().is_empty();
                            if apply {
                                additional_instructions.set(a.clone());
                                ai_rules.set(!a.trim().is_empty());
                            }
                        }
                    } else {
                        draft_error.set(Some(
                            "Could not decode draft output. You can retry or type fields manually."
                                .into(),
                        ));
                        last_failed_scope.set(Some(scope.to_owned()));
                    }
                }
                Err(e) if e.is_summarizer_changed() => {
                    if let Some(fresh_val) = e.detail {
                        if let Ok(fresh_dto) =
                            serde_json::from_value::<SummarizerStatusDto>(fresh_val)
                        {
                            status.set(Some(fresh_dto));
                        }
                    } else if let Ok(v) = api::post_feature(
                        wire::devflags::ROLL_AGENT_PREVIEW,
                        "summarizer_status",
                        &json!({ "session_id": sid }),
                    )
                    .await
                    {
                        if let Ok(fresh_dto) = serde_json::from_value::<SummarizerStatusDto>(v) {
                            status.set(Some(fresh_dto));
                        }
                    }
                    changed_notice.set(Some(
                        "Summarizer destination changed since this dialog opened. Destination refreshed above; review and click Draft again."
                            .into(),
                    ));
                }
                Err(e) => {
                    draft_error.set(Some(e.message));
                    last_failed_scope.set(Some(scope.to_owned()));
                }
            }
            drafting_scope.set(None);
        });
    };

    let st_opt = status.read().clone();
    let is_drafting = drafting_scope().is_some();
    let can_draft = st_opt.as_ref().is_some_and(|s| s.available) && !is_drafting;

    // Resolve live provider icon & label from OpenCtx registry (zero hardcoded agent names).
    let (provider_label, provider_kind) = {
        let raw_id = st_opt
            .as_ref()
            .map(|s| s.existing_provider.clone())
            .unwrap_or_default();
        if let Some(o) = open_ctx {
            let reg = o.registry.read();
            if let Some(entry) = reg.agents.iter().find(|a| a.id.0 == raw_id) {
                (entry.label.clone(), Some(entry.kind))
            } else {
                (raw_id, None)
            }
        } else {
            (raw_id, None)
        }
    };

    let privacy_on = crate::safeshare::on();
    let privacy = crate::features::privacy_hooks();
    let unified_on = open_ctx
        .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::UNIFIED_AGENT_IDENTITY));
    let modal_title = if unified_on { "Register as Agent" } else { "Convert to Agent" };
    if privacy_on {
        return rsx! {
            div {
                class: "convert-dialog-backdrop fixed inset-0 z-50 bg-bg/75 grid place-items-center p-3 sm:p-4",
                "data-proto-roll-agent-preview": "convert-dialog",
                onclick: move |_| on_close.call(()),
                div {
                    class: "convert-dialog w-full max-w-[500px] rounded-[14px] border border-line2 bg-panel shadow-2xl p-5 flex flex-col gap-3 text-fg text-[12.5px]",
                    "data-dialog": "convert-to-agent",
                    "data-privacy-blocked": "yes",
                    onclick: move |e| e.stop_propagation(),
                    div { class: "flex items-center justify-between gap-2",
                        span { class: "text-[14.5px] font-semibold text-fg-strong", "{modal_title}" }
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

    let folder_short = st_opt
        .as_ref()
        .map(|s| privacy.folder_name(&s.session_folder, &short_folder_name(&s.session_folder)))
        .unwrap_or_default();
    let session_title = st_opt
        .as_ref()
        .map(|s| privacy.text(&s.session_title))
        .unwrap_or_else(|| privacy.text(&target.session_id));

    let mut run_draft_all = run_draft.clone();
    let mut run_draft_replace = run_draft.clone();
    let mut run_draft_blank = run_draft.clone();
    let mut run_draft_role = run_draft.clone();
    let mut run_draft_mission = run_draft.clone();
    let mut run_draft_rules = run_draft.clone();
    let mut run_draft_retry = run_draft.clone();

    let sid_submit = target.session_id.clone();

    rsx! {
        div {
            class: "convert-dialog-backdrop fixed inset-0 z-50 bg-bg/75 grid place-items-center p-3 sm:p-4 overflow-y-auto",
            "data-proto-roll-agent-preview": "convert-dialog",
            onclick: move |_| on_close.call(()),
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape {
                    e.stop_propagation();
                    on_close.call(());
                }
            },
            div {
                class: "convert-dialog w-full max-w-[680px] max-h-[92vh] flex flex-col rounded-[14px] border border-line2 bg-panel shadow-[0_24px_64px_rgba(0,0,0,.6)] overflow-hidden text-fg outline-none",
                "data-dialog": "convert-to-agent",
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
                    div { class: "flex flex-col gap-0.5 min-w-0",
                        div { class: "flex items-center gap-2 min-w-0",
                            span { class: "text-[14.5px] font-semibold text-fg-strong truncate", "{modal_title}" }
                            if !folder_short.is_empty() {
                                span { class: "px-2 py-0.5 rounded-full bg-raised border border-line text-[11px] text-muted truncate max-w-[200px]",
                                    "{folder_short}"
                                }
                            }
                        }
                        div { class: "text-[11.5px] text-muted truncate",
                            "Session 1 attached: {session_title}"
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
                div { class: "flex-1 overflow-y-auto px-4 py-3.5 flex flex-col gap-3.5 min-w-0",
                    if let Some(err) = status_error() {
                        div { class: "px-3 py-2 rounded-[8px] bg-red/15 border border-red/40 text-red text-[12px]", "{api::mask_error(&privacy, &err)}" }
                    }

                    // ---- Honest Summarizer Bar ----
                    if status_loading() {
                        div { class: "convert-summarizer-bar px-3 py-2.5 rounded-[9px] border border-line bg-bg/60 text-[12px] text-muted",
                            "Checking configured summarizer..."
                        }
                    } else if let Some(ref st) = st_opt {
                        if st.available {
                            {
                                let dest_lbl = st.destination_label.clone().unwrap_or_default();
                                let non_loopback = st.destination_kind.as_deref() != Some("loopback");
                                let mem_off = !st.memory_capture_enabled;
                                rsx! {
                                    div {
                                        class: "convert-summarizer-bar p-3 rounded-[9px] border border-line2 bg-bg/70 flex flex-col gap-2 min-w-0",
                                        "data-summarizer-available": "yes",
                                        "data-destination-kind": st.destination_kind.clone().unwrap_or_default(),
                                        div { class: "flex flex-wrap items-center justify-between gap-2 min-w-0",
                                            div { class: "flex items-center gap-1.5 min-w-0 flex-1",
                                                span { class: "size-2 rounded-full bg-green shrink-0" }
                                                span { class: "convert-destination-label text-[12px] text-fg-strong font-medium truncate",
                                                    title: "{dest_lbl}",
                                                    "Summarizer: {dest_lbl}"
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                disabled: !can_draft,
                                                "data-action": "draft-all",
                                                class: "convert-draft-all-btn shrink-0 h-7 px-3 rounded-[7px] border border-blue/60 bg-blue/15 text-blue text-[12px] font-semibold hover:bg-blue/25 cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed",
                                                onclick: move |_| {
                                                    let has_existing = !role.peek().trim().is_empty()
                                                        || !core_mission.peek().trim().is_empty()
                                                        || !additional_instructions.peek().trim().is_empty();
                                                    if has_existing {
                                                        overwrite_confirm.set(true);
                                                    } else {
                                                        run_draft_all("all", OverwriteMode::ReplaceAll);
                                                    }
                                                },
                                                if drafting_scope().as_deref() == Some("all") {
                                                    "Drafting..."
                                                } else {
                                                    "Draft all from chat"
                                                }
                                            }
                                        }
                                        if non_loopback || mem_off {
                                            div { class: "text-[11.5px] text-muted leading-snug",
                                                if non_loopback {
                                                    "Clicking Draft sends a bounded excerpt of this chat to {dest_lbl}. "
                                                }
                                                if mem_off {
                                                    "Memory capture is off for this chat; Draft will read directly from recent chat messages."
                                                }
                                            }
                                        }
                                        if overwrite_confirm() {
                                            div {
                                                class: "convert-overwrite-guard p-2.5 rounded-[8px] border border-yellow/50 bg-yellow/10 flex flex-wrap items-center justify-between gap-2 text-[12px]",
                                                "data-overwrite-guard": "yes",
                                                span { class: "text-yellow font-medium", "Replace existing text?" }
                                                div { class: "flex flex-wrap items-center gap-1.5",
                                                    button {
                                                        r#type: "button",
                                                        "data-overwrite": "replace-all",
                                                        class: "h-7 px-2.5 rounded-[6px] bg-yellow/20 border border-yellow/50 text-fg-strong text-[11.5px] font-medium hover:bg-yellow/30 cursor-pointer",
                                                        onclick: move |_| run_draft_replace("all", OverwriteMode::ReplaceAll),
                                                        "Replace all"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        "data-overwrite": "fill-blank",
                                                        class: "h-7 px-2.5 rounded-[6px] border border-line2 bg-bg text-fg text-[11.5px] hover:border-blue/50 cursor-pointer",
                                                        onclick: move |_| run_draft_blank("all", OverwriteMode::FillBlankOnly),
                                                        "Fill blank fields only"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "h-7 px-2 rounded-[6px] text-muted text-[11.5px] hover:text-fg cursor-pointer",
                                                        onclick: move |_| overwrite_confirm.set(false),
                                                        "Cancel"
                                                    }
                                                }
                                            }
                                        }
                                        if let Some(notice) = changed_notice() {
                                            div {
                                                class: "convert-changed-notice px-2.5 py-2 rounded-[7px] border border-yellow/50 bg-yellow/10 text-yellow text-[11.5px] font-medium",
                                                "data-summarizer-changed": "yes",
                                                "{notice}"
                                            }
                                        }
                                        if let Some(err) = draft_error() {
                                            div {
                                                class: "convert-draft-error px-2.5 py-2 rounded-[7px] border border-red/40 bg-red/12 text-red text-[11.5px] flex flex-wrap items-center justify-between gap-2",
                                                span { class: "min-w-0 flex-1", "{api::mask_error(&privacy, &err)}" }
                                                if let Some(failed_sc) = last_failed_scope() {
                                                    button {
                                                        r#type: "button",
                                                        class: "shrink-0 h-6 px-2.5 rounded-[6px] border border-red/50 bg-bg text-fg text-[11px] font-medium hover:bg-raised cursor-pointer",
                                                        onclick: move |_| {
                                                            let sc: &'static str = match failed_sc.as_str() {
                                                                "role" => "role",
                                                                "core_mission" => "core_mission",
                                                                "additional_instructions" => "additional_instructions",
                                                                _ => "all",
                                                            };
                                                            run_draft_retry(sc, OverwriteMode::ReplaceAll);
                                                        },
                                                        "Retry"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            div {
                                class: "convert-summarizer-bar p-3 rounded-[9px] border border-yellow/45 bg-yellow/10 flex flex-col gap-1.5 min-w-0",
                                "data-summarizer-available": "no",
                                div { class: "flex flex-wrap items-center justify-between gap-2",
                                    span { class: "text-[12px] font-semibold text-yellow",
                                        "No summarizer model configured"
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: true,
                                        "data-action": "draft-all",
                                        class: "convert-draft-all-btn shrink-0 h-7 px-3 rounded-[7px] border border-line2 bg-bg/50 text-muted text-[12px] opacity-50 cursor-not-allowed",
                                        "Draft all from chat"
                                    }
                                }
                                div { class: "text-[11.5px] text-fg leading-snug",
                                    "Configure a summarizer by running pioneer -> Settings -> Model services to enable auto-drafting. You can still write fields manually below."
                                }
                            }
                        }
                    }

                    // ---- Agent Name ----
                    div { class: "flex flex-col gap-1 min-w-0",
                        label { class: "text-[11.5px] font-semibold text-muted", "Agent Name" }
                        crate::components::VoiceTextInput {
                            class: "convert-input-name h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg-strong text-[12.5px] outline-none focus:border-blue".to_owned(),
                            maxlength: Some("80".to_owned()),
                            placeholder: "e.g. Release Supervisor".to_owned(),
                            value: name(),
                            oninput: move |e: FormEvent| name.set(e.value()),
                        }
                    }

                    // ---- Role / Job Type ----
                    div { class: "flex flex-col gap-1 min-w-0",
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            div { class: "flex flex-wrap items-center gap-2 min-w-0",
                                label { class: "text-[11.5px] font-semibold text-muted", "Role / Job Type" }
                                if ai_role() {
                                    span {
                                        class: "convert-ai-badge px-1.5 py-0.5 rounded bg-yellow/15 text-yellow text-[10.5px] font-medium",
                                        "data-ai-badge": "role",
                                        "AI-drafted · review before saving"
                                    }
                                }
                            }
                            button {
                                r#type: "button",
                                disabled: !can_draft,
                                "data-draft-field": "role",
                                class: "convert-draft-field-btn h-6 px-2 rounded-[6px] border border-line2 bg-bg text-fg text-[11px] font-medium hover:border-blue/60 hover:text-blue cursor-pointer disabled:opacity-45 disabled:cursor-not-allowed",
                                onclick: move |_| run_draft_role("role", OverwriteMode::ReplaceAll),
                                if drafting_scope().as_deref() == Some("role") { "Drafting..." } else { "Draft" }
                            }
                        }
                        crate::components::VoiceTextInput {
                            class: if ai_role() {
                                "convert-input-role h-8 px-2.5 rounded-[7px] border border-yellow/75 bg-bg text-fg text-[12.5px] outline-none focus:border-blue".to_owned()
                            } else {
                                "convert-input-role h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg text-[12.5px] outline-none focus:border-blue".to_owned()
                            },
                            maxlength: Some("80".to_owned()),
                            placeholder: "e.g. Release Coordinator".to_owned(),
                            value: role(),
                            oninput: move |e: FormEvent| {
                                role.set(e.value());
                                ai_role.set(false);
                            },
                        }
                    }

                    // ---- Core Mission ----
                    div { class: "flex flex-col gap-1 min-w-0",
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            div { class: "flex flex-wrap items-center gap-2 min-w-0",
                                label { class: "text-[11.5px] font-semibold text-muted", "Core Mission" }
                                if ai_mission() {
                                    span {
                                        class: "convert-ai-badge px-1.5 py-0.5 rounded bg-yellow/15 text-yellow text-[10.5px] font-medium",
                                        "data-ai-badge": "core_mission",
                                        "AI-drafted · review before saving"
                                    }
                                }
                            }
                            button {
                                r#type: "button",
                                disabled: !can_draft,
                                "data-draft-field": "core_mission",
                                class: "convert-draft-field-btn h-6 px-2 rounded-[6px] border border-line2 bg-bg text-fg text-[11px] font-medium hover:border-blue/60 hover:text-blue cursor-pointer disabled:opacity-45 disabled:cursor-not-allowed",
                                onclick: move |_| run_draft_mission("core_mission", OverwriteMode::ReplaceAll),
                                if drafting_scope().as_deref() == Some("core_mission") { "Drafting..." } else { "Draft" }
                            }
                        }
                        crate::components::VoiceTextArea {
                            class: if ai_mission() {
                                "convert-input-mission min-h-[72px] p-2 rounded-[7px] border border-yellow/75 bg-bg text-fg text-[12px] leading-relaxed outline-none focus:border-blue resize-y".to_owned()
                            } else {
                                "convert-input-mission min-h-[72px] p-2 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] leading-relaxed outline-none focus:border-blue resize-y".to_owned()
                            },
                            placeholder: "What this agent owns and what done looks like.".to_owned(),
                            value: core_mission(),
                            oninput: move |e: FormEvent| {
                                core_mission.set(e.value());
                                ai_mission.set(false);
                            },
                        }
                    }

                    // ---- Additional Instructions / Standing Rules ----
                    div { class: "flex flex-col gap-1 min-w-0",
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            div { class: "flex flex-wrap items-center gap-2 min-w-0",
                                label { class: "text-[11.5px] font-semibold text-muted", "Additional Instructions / Standing Rules" }
                                if ai_rules() {
                                    span {
                                        class: "convert-ai-badge px-1.5 py-0.5 rounded bg-yellow/15 text-yellow text-[10.5px] font-medium",
                                        "data-ai-badge": "additional_instructions",
                                        "AI-drafted · review before saving"
                                    }
                                }
                            }
                            button {
                                r#type: "button",
                                disabled: !can_draft,
                                "data-draft-field": "additional_instructions",
                                class: "convert-draft-field-btn h-6 px-2 rounded-[6px] border border-line2 bg-bg text-fg text-[11px] font-medium hover:border-blue/60 hover:text-blue cursor-pointer disabled:opacity-45 disabled:cursor-not-allowed",
                                onclick: move |_| run_draft_rules("additional_instructions", OverwriteMode::ReplaceAll),
                                if drafting_scope().as_deref() == Some("additional_instructions") { "Drafting..." } else { "Draft" }
                            }
                        }
                        div { class: "text-[11px] text-muted",
                            "Review AI-drafted standing rules carefully before saving; these guide future sessions."
                        }
                        crate::components::VoiceTextArea {
                            class: if ai_rules() {
                                "convert-input-rules min-h-[110px] p-2.5 rounded-[7px] border border-yellow/75 bg-bg text-fg text-[12px] leading-relaxed outline-none focus:border-blue resize-y".to_owned()
                            } else {
                                "convert-input-rules min-h-[110px] p-2.5 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] leading-relaxed outline-none focus:border-blue resize-y".to_owned()
                            },
                            placeholder: "Standing guardrails, verification rules, and constraints.".to_owned(),
                            value: additional_instructions(),
                            oninput: move |e: FormEvent| {
                                additional_instructions.set(e.value());
                                ai_rules.set(false);
                            },
                        }
                    }

                    // ---- Starting AI Provider (read-only) & Mailbox Status ----
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3 pt-1 border-t border-line/70 min-w-0",
                        div { class: "flex flex-col gap-1 min-w-0",
                            span { class: "text-[11.5px] font-semibold text-muted", "Starting AI Provider" }
                            div { class: "h-8 px-2.5 rounded-[7px] border border-line bg-bg/60 flex items-center gap-2 text-[12px] text-fg-strong min-w-0",
                                if let Some(kind) = provider_kind {
                                    AgentIcon { kind, size: 15 }
                                }
                                span { class: "truncate", "{provider_label}" }
                                span { class: "ml-auto text-[10.5px] text-faint shrink-0", "Switchable on Roll" }
                            }
                        }

                        div { class: "flex flex-col gap-1 min-w-0",
                            span { class: "text-[11.5px] font-semibold text-muted", "Mailbox" }
                            if let Some(ref mb) = st_opt.as_ref().and_then(|s| s.existing_mailbox.clone()) {
                                {
                                    let mb_shown = privacy.text(mb);
                                    if st_opt.as_ref().is_some_and(|s| s.existing_mailbox_owned) {
                                        rsx! {
                                            div { class: "h-8 px-2.5 rounded-[7px] border border-red/40 bg-red/10 flex items-center text-[11.5px] text-red truncate",
                                                "Mailbox '{mb_shown}' is already owned by another agent"
                                            }
                                        }
                                    } else {
                                        rsx! {
                                            div {
                                                class: "convert-adopted-mailbox h-8 px-2.5 rounded-[7px] border border-green/40 bg-green/10 flex items-center text-[12px] text-fg-strong truncate",
                                                "data-adopted-mailbox": "{mb}",
                                                "Adopts existing mailbox: {mb_shown}"
                                            }
                                        }
                                    }
                                }
                            } else {
                                crate::components::VoiceTextInput {
                                    class: "convert-input-mailbox h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] outline-none focus:border-blue".to_owned(),
                                    maxlength: Some("40".to_owned()),
                                    placeholder: "Optional new mailbox handle".to_owned(),
                                    value: new_mailbox(),
                                    oninput: move |e: FormEvent| new_mailbox.set(e.value()),
                                }
                            }
                        }
                    }

                    if let Some(err) = submit_error() {
                        div { class: "convert-submit-error px-3 py-2 rounded-[8px] bg-red/15 border border-red/40 text-red text-[12px]", "{api::mask_error(&privacy, &err)}" }
                    }
                }

                // Footer: Optional Roll checkbox + Cancel + Single Primary Action (`Convert to Agent`)
                div { class: "shrink-0 px-4 py-3 border-t border-line bg-bg/40 flex flex-wrap items-center justify-between gap-3",
                    label { class: "inline-flex items-center gap-2 text-[12px] text-fg cursor-pointer select-none",
                        input {
                            r#type: "checkbox",
                            class: "convert-open-roll-checkbox accent-blue cursor-pointer",
                            checked: open_roll_after(),
                            onchange: move |e| open_roll_after.set(e.checked()),
                        }
                        span {
                            if unified_on {
                                "Open Roll dialog after registering"
                            } else {
                                "Open Roll dialog after converting"
                            }
                        }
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
                            disabled: submitting() || status_loading() || name().trim().is_empty(),
                            "data-action": "convert-submit",
                            class: "convert-submit-btn h-8 px-3.5 rounded-[7px] bg-blue text-accent-ink font-semibold text-[12px] cursor-pointer hover:brightness-110 disabled:opacity-50",
                            onclick: move |_| {
                                let sid = sid_submit.clone();
                                let n = name.peek().trim().to_owned();
                                let r = role.peek().trim().to_owned();
                                let m = core_mission.peek().clone();
                                let a = additional_instructions.peek().clone();
                                let mb = new_mailbox.peek().trim().to_owned();
                                let open_roll = *open_roll_after.peek();
                                let ai_r = *ai_role.peek();
                                let ai_m = *ai_mission.peek();
                                let ai_a = *ai_rules.peek();
                                let has_existing_mb = status.peek().as_ref().and_then(|s| s.existing_mailbox.as_ref()).is_some();

                                submitting.set(true);
                                submit_error.set(None);
                                spawn(async move {
                                    let mut body = json!({
                                        "session_id": sid,
                                        "name": n,
                                        "role": if r.is_empty() { serde_json::Value::Null } else { json!(r) },
                                        "core_mission": m,
                                        "additional_instructions": a,
                                    });
                                    if !has_existing_mb && !mb.is_empty() {
                                        body["new_mailbox"] = json!(mb);
                                    }
                                    if ai_r || ai_m || ai_a {
                                        body["ai_drafted_fields"] = json!({
                                            "role": ai_r,
                                            "core_mission": ai_m,
                                            "additional_instructions": ai_a,
                                        });
                                    }

                                    match api::post_feature(
                                        wire::devflags::ROLL_AGENT_PREVIEW,
                                        "agents_convert_from_session",
                                        &body,
                                    )
                                    .await
                                    {
                                        Ok(v) => {
                                            submitting.set(false);
                                            roll_ui.attached_sessions.write().insert(sid.clone());
                                            if v["agent"]["instructions_stale"].as_bool().unwrap_or(false) {
                                                roll_ui.stale_sessions.write().insert(sid.clone());
                                            }
                                            roll_ui.bump_refresh();
                                            let new_aid = v["agent"]["agent_id"].as_str().map(str::to_owned);
                                            on_close.call(());
                                            if open_roll {
                                                if let Some(aid) = new_aid {
                                                    roll_ui.open_roll_agent(aid);
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            submitting.set(false);
                                            submit_error.set(Some(e.message));
                                        }
                                    }
                                });
                            },
                            if submitting() {
                                if unified_on { "Registering..." } else { "Converting..." }
                            } else {
                                "{modal_title}"
                            }
                        }
                    }
                }
            }
        }
    }
}
