//! Isolated UI module for Agent Roster & Roll (`roll-agent-preview`) and the generic
//! declarative inline Prototype Settings renderer (`PrototypeInlineSettings`).

pub mod api;
pub mod convert_modal;
pub mod harness_modal;
pub mod roll_dialog;
pub mod roster;

use std::collections::HashSet;

use dioxus::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};

pub use roll_dialog::RollDialogHost;
pub use roster::{AgentsRosterView, RosterModalKind};

use crate::features::display_host::{FeaturePaneDef, FeaturePaneProps, feature_pane_status};

/// Workspace-pane registration for the native Agent Roster (`kind = "agent-roster"`),
/// gated strictly behind `roll-agent-preview`.
pub const AGENT_ROSTER_PANE: FeaturePaneDef = FeaturePaneDef {
    id: "agent-roster",
    flag: wire::devflags::ROLL_AGENT_PREVIEW,
    name: "Agent Roster",
    glyph: "users",
    tint: "text-blue",
    change_label: "Change to Agent Roster",
    beside_label: "Open Agent Roster to the right",
    blurb: "Registered Agents, mailbox ownership, and two-step Roll handoffs",
    needs_folder: false,
    folder_pill: false,
    beside: true,
    flag_off_note: "Open Agent Roster panes show a calm placeholder while turned off; turning the prototype back on restores them automatically. Turning this prototype off also resumes normal mail delivery for any paused retired agent's last chat.",
    status: feature_pane_status,
    render_body: render_agent_roster_body,
};

fn render_agent_roster_body(props: FeaturePaneProps) -> Element {
    rsx! { AgentsRosterView { pane: props.pane } }
}

/// Target used to open the Roll dialog (either by Registered Agent ID or from a chat's `⋯` menu).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RollTarget {
    Agent(String),
    Session(String),
}

/// Target used to open the `Convert to Agent` modal for an unregistered chat session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertTarget {
    pub session_id: String,
    pub open_roll_after: bool,
}

/// Shared UI context bridging the Agent Roster workspace pane, chat `⋯` menu, Convert modal,
/// Roll dialog, and root-hoisted Agent Roster modals.
#[derive(Clone, Copy)]
pub struct RollUiCtx {
    pub roll_target: Signal<Option<RollTarget>>,
    pub convert_target: Signal<Option<ConvertTarget>>,
    pub roster_modal: Signal<Option<RosterModalKind>>,
    pub roster_selected_id: Signal<Option<String>>,
    pub roster_sessions: Signal<Vec<api::SessionSummaryDto>>,
    pub roster_providers: Signal<Vec<api::ProviderDto>>,
    pub roster_legacy: Signal<Vec<api::LegacyMailboxDto>>,
    pub attached_sessions: Signal<HashSet<String>>,
    pub refresh_tick: Signal<u64>,
}

impl RollUiCtx {
    pub fn open_roll_agent(&mut self, agent_id: String) {
        self.convert_target.set(None);
        self.roster_modal.set(None);
        self.roll_target.set(Some(RollTarget::Agent(agent_id)));
    }

    pub fn open_convert_session(&mut self, session_id: String, open_roll_after: bool) {
        self.roll_target.set(None);
        self.roster_modal.set(None);
        self.convert_target.set(Some(ConvertTarget {
            session_id,
            open_roll_after,
        }));
    }

    pub fn open_roster_modal(&mut self, kind: RosterModalKind) {
        self.roll_target.set(None);
        self.convert_target.set(None);
        self.roster_modal.set(Some(kind));
    }

    pub fn is_session_attached(&self, session_id: &str) -> bool {
        self.attached_sessions.read().contains(session_id)
    }

    pub fn open_roll_session(&mut self, session_id: String) {
        if !self.is_session_attached(&session_id) {
            self.open_convert_session(session_id, true);
        } else {
            self.roster_modal.set(None);
            self.roll_target.set(Some(RollTarget::Session(session_id)));
        }
    }

    pub fn bump_refresh(&mut self) {
        let next = self.refresh_tick.peek().wrapping_add(1);
        self.refresh_tick.set(next);
    }
}

pub fn use_provide_roll_ui() -> RollUiCtx {
    let roll_target = use_signal(|| None);
    let convert_target = use_signal(|| None);
    let roster_modal = use_signal(|| None);
    let roster_selected_id = use_signal(|| None);
    let roster_sessions = use_signal(Vec::<api::SessionSummaryDto>::new);
    let roster_providers = use_signal(Vec::<api::ProviderDto>::new);
    let roster_legacy = use_signal(Vec::<api::LegacyMailboxDto>::new);
    let attached_sessions = use_signal(HashSet::<String>::new);
    let refresh_tick = use_signal(|| 0u64);
    let ctx = RollUiCtx {
        roll_target,
        convert_target,
        roster_modal,
        roster_selected_id,
        roster_sessions,
        roster_providers,
        roster_legacy,
        attached_sessions,
        refresh_tick,
    };
    use_context_provider(|| ctx);
    ctx
}

/// Inject `Convert to Agent...` (for eligible unregistered sessions) and `Roll…` into a chat's
/// `⋯` / context menu strictly while `roll-agent-preview` is enabled. Keeps core `chat_actions.rs`
/// within the tiny core-diff budget.
pub fn inject_chat_menu_items(items: &mut Vec<crate::components::MenuItem>) {
    use crate::components::{MenuAction, MenuItem};
    use crate::model::ChatIntent;

    let roll_on = try_consume_context::<crate::components::open_box::OpenCtx>()
        .is_some_and(|o| o.registry.read().dev_flags.on(wire::devflags::ROLL_AGENT_PREVIEW));
    if !roll_on {
        return;
    }
    let Some(pos) = items
        .iter()
        .position(|m| matches!(m.intent, MenuAction::Intent(ChatIntent::ArchiveChat { .. })))
    else {
        return;
    };
    let MenuAction::Intent(ChatIntent::ArchiveChat { ref session_id, .. }) = items[pos].intent else {
        return;
    };
    let sid = session_id.clone();
    let sid_str = sid.0.as_ref();

    // Check eligibility: top-level live session, not archived, not shut down, not external/read-only,
    // and not attached to ANY Active or Retired Registered Agent.
    let session_eligible = try_consume_context::<crate::components::PaneCtx>().is_some_and(|pctx| {
        pctx.sessions.read().sessions.iter().any(|s| {
            s.session_id.0.as_ref() == sid_str
                && s.archived_at.is_none()
                && s.state != wire::SessionState::Closed
                && s.elsewhere.is_none()
        })
    });
    let already_attached =
        try_consume_context::<RollUiCtx>().is_some_and(|r| r.is_session_attached(sid_str));

    // Show `Roll…` for eligible unregistered chats (which opens Convert -> Roll) and for chats
    // already attached to a Registered Agent; hide both `Convert to Agent...` and `Roll…` on
    // shut-down, archived, or external unregistered chats so users never hit an ineligible refusal.
    if session_eligible || already_attached {
        items.insert(
            pos,
            MenuItem {
                label: "Roll agents",
                key: "",
                icon: "reload",
                intent: MenuAction::Roll(sid.clone()),
            },
        );
    }
    if session_eligible && !already_attached {
        items.insert(
            pos,
            MenuItem {
                label: "Convert to Agent...",
                key: "",
                icon: "plus",
                intent: MenuAction::ConvertToAgent(sid),
            },
        );
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct SettingOptionDto {
    value: String,
    label: String,
    #[serde(default)]
    detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SettingKindDto {
    Toggle {
        default: bool,
    },
    Select {
        default: String,
        #[serde(default)]
        options: Vec<SettingOptionDto>,
    },
    IntRange {
        default: i64,
        min: i64,
        max: i64,
        #[serde(default)]
        presets: Vec<i64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct SettingSpecDto {
    key: String,
    label: String,
    #[serde(default)]
    description: String,
    kind: SettingKindDto,
}

/// Generic declarative inline settings renderer mounted inside a Prototype card in
/// `Settings -> Advanced -> Prototypes` ONLY while `is_on == true`.
///
/// Fetches schema + values from `GET /api/features/<flag>/settings` (`404` when OFF) and persists
/// changes immediately via `PUT /api/features/<flag>/settings`. Keeps `wire` decoupled from `feature-slots`.
#[component]
pub fn PrototypeInlineSettings(flag: String) -> Element {
    let mut specs = use_signal(Vec::<SettingSpecDto>::new);
    let mut values = use_signal(|| Value::Object(serde_json::Map::new()));
    let mut err_msg = use_signal(|| Option::<String>::None);
    let mut saving = use_signal(|| false);
    let mut loaded_flag = use_signal(String::new);

    let f_load = flag.clone();
    use_effect(move || {
        if *loaded_flag.peek() == f_load {
            return;
        }
        loaded_flag.set(f_load.clone());
        let fl = f_load.clone();
        spawn(async move {
            match api::get_feature(&fl, "settings").await {
                Ok(v) => {
                    if let Ok(sc) = serde_json::from_value::<Vec<SettingSpecDto>>(v["schema"].clone()) {
                        specs.set(sc);
                    }
                    if v["values"].is_object() {
                        values.set(v["values"].clone());
                    }
                    err_msg.set(None);
                }
                Err(e) => {
                    // Prototypes with no settings schema or disabled cleanly hide inline settings.
                    if e.status != 404 {
                        err_msg.set(Some(e.message));
                    }
                }
            }
        });
    });

    let save_key = {
        let fl = flag.clone();
        move |key: String, val: Value| {
            let fl = fl.clone();
            // Optimistic local update.
            if let Some(obj) = values.write().as_object_mut() {
                obj.insert(key.clone(), val.clone());
            }
            saving.set(true);
            spawn(async move {
                let mut patch = serde_json::Map::new();
                patch.insert(key, val);
                match api::put_feature(&fl, "settings", &Value::Object(patch)).await {
                    Ok(v) => {
                        if v["values"].is_object() {
                            values.set(v["values"].clone());
                        }
                        crate::features::display_host::DisplayMountHost::notify_settings_changed_global(&fl);
                        err_msg.set(None);
                    }
                    Err(e) => {
                        err_msg.set(Some(e.message));
                    }
                }
                saving.set(false);
            });
        }
    };

    let list = specs.read().clone();
    if list.is_empty() && err_msg().is_none() {
        return rsx! {};
    }

    let cur_vals = values.read().clone();
    let scope_attr = crate::features::proto_scope_attr(&flag);

    rsx! {
        div {
            class: "proto-inline-settings bg-bg/60 border border-line rounded-lg p-2.5 mt-2.5 flex flex-col gap-3 min-w-0",
            "data-proto-settings": "{flag}",
            "data-scope": "{scope_attr}",
            div { class: "text-[10.5px] font-semibold tracking-[.12em] uppercase text-faint select-none", "SETTINGS" }
            if let Some(e) = err_msg() {
                div { class: "text-red text-[11.5px] break-words", "{e}" }
            }
            for spec in list {
                {
                    let key = spec.key.clone();
                    let label = spec.label.clone();
                    let desc = spec.description.clone();
                    let cur = cur_vals.get(&key).cloned().unwrap_or(Value::Null);
                    match spec.kind {
                        SettingKindDto::Select { default, options } => {
                            let active_val = cur.as_str().unwrap_or(&default).to_owned();
                            let grid_cls = if options.len() == 2 {
                                "grid grid-cols-1 sm:grid-cols-2 gap-1.5"
                            } else {
                                "grid grid-cols-1 sm:grid-cols-3 gap-1.5"
                            };
                            rsx! {
                                div { key: "{key}", class: "proto-setting-row flex flex-col gap-1.5 min-w-0", "data-setting": "{key}",
                                    div { class: "flex items-center justify-between gap-2 min-w-0",
                                        span { class: "text-[12px] font-medium text-fg-strong min-w-0 break-words", "{label}" }
                                    }
                                    if !desc.is_empty() {
                                        div { class: "text-[11.5px] text-muted min-w-0 break-words", "{desc}" }
                                    }
                                    div { class: "{grid_cls}",
                                        for opt in options {
                                            {
                                                let selected = opt.value == active_val;
                                                let k2 = key.clone();
                                                let v2 = opt.value.clone();
                                                let mut save2 = save_key.clone();
                                                let cls = if selected {
                                                    "proto-select-opt text-left px-2.5 py-2 rounded-[8px] border border-blue bg-blue/10 text-fg-strong cursor-pointer min-w-0"
                                                } else {
                                                    "proto-select-opt text-left px-2.5 py-2 rounded-[8px] border border-line2 bg-bg text-fg hover:border-blue/50 cursor-pointer min-w-0"
                                                };
                                                rsx! {
                                                    button {
                                                        key: "{opt.value}",
                                                        r#type: "button",
                                                        class: "{cls}",
                                                        "data-value": "{opt.value}",
                                                        "data-selected": if selected { "yes" } else { "no" },
                                                        onclick: move |_| save2(k2.clone(), json!(v2)),
                                                        div { class: "text-[12px] font-medium break-words", "{opt.label}" }
                                                        if !opt.detail.is_empty() {
                                                            div { class: "text-[11px] text-muted mt-0.5 break-words", "{opt.detail}" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        SettingKindDto::IntRange { default, min, max, presets } => {
                            let cur_num = cur.as_i64().unwrap_or(default).clamp(min, max);
                            let k_input = key.clone();
                            let mut save_input = save_key.clone();
                            let is_pct = key.ends_with("_pct") && max <= 100;
                            let range_label = if is_pct {
                                format!("{min}% to {max}%")
                            } else {
                                format!("{} to {}", api::format_commas(min as u32), api::format_commas(max as u32))
                            };
                            rsx! {
                                div { key: "{key}", class: "proto-setting-row flex flex-col gap-1.5 min-w-0", "data-setting": "{key}",
                                    div { class: "flex flex-wrap items-center justify-between gap-2 min-w-0",
                                        span { class: "text-[12px] font-medium text-fg-strong min-w-0 break-words", "{label}" }
                                        span { class: "text-[11px] text-faint font-mono shrink-0", "{range_label}" }
                                    }
                                    if !desc.is_empty() {
                                        div { class: "text-[11.5px] text-muted min-w-0 break-words", "{desc}" }
                                    }
                                    div { class: "flex flex-wrap items-center gap-1.5",
                                        for p in presets {
                                            {
                                                let selected = cur_num == p;
                                                let k2 = key.clone();
                                                let mut save2 = save_key.clone();
                                                let preset_label = if is_pct {
                                                    format!("{p}%")
                                                } else if p >= 1000 && p % 1000 == 0 {
                                                    format!("{}k", p / 1000)
                                                } else {
                                                    p.to_string()
                                                };
                                                let cls = if selected {
                                                    "proto-preset-btn h-7 px-2.5 rounded-[7px] border border-blue bg-blue/15 text-blue text-[12px] font-semibold cursor-pointer"
                                                } else {
                                                    "proto-preset-btn h-7 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] hover:border-blue/50 cursor-pointer"
                                                };
                                                rsx! {
                                                    button {
                                                        key: "{p}",
                                                        r#type: "button",
                                                        class: "{cls}",
                                                        "data-preset": "{p}",
                                                        "data-selected": if selected { "yes" } else { "no" },
                                                        onclick: move |_| save2(k2.clone(), json!(p)),
                                                        "{preset_label}"
                                                    }
                                                }
                                            }
                                        }
                                        if !is_pct {
                                            {
                                                let is_tokens = key.contains("token");
                                                let step_str = if is_tokens { "1000" } else { "1" };
                                                rsx! {
                                                    input {
                                                        r#type: "number",
                                                        class: "proto-int-input h-7 w-[112px] px-2 rounded-[7px] border border-line2 bg-bg text-fg-strong text-[12px] font-mono outline-none focus:border-blue",
                                                        min: "{min}",
                                                        max: "{max}",
                                                        step: "{step_str}",
                                                        value: "{cur_num}",
                                                        onchange: move |e| {
                                                            if let Ok(n) = e.value().trim().parse::<i64>() {
                                                                save_input(k_input.clone(), json!(n.clamp(min, max)));
                                                            }
                                                        },
                                                    }
                                                    if is_tokens {
                                                        span { class: "text-[11.5px] text-muted", "tokens" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        SettingKindDto::Toggle { default } => {
                            let on = cur.as_bool().unwrap_or(default);
                            let k2 = key.clone();
                            let mut save2 = save_key.clone();
                            rsx! {
                                div { key: "{key}", class: "proto-setting-row flex items-center justify-between gap-3 py-1", "data-setting": "{key}",
                                    div { class: "min-w-0 flex-1",
                                        div { class: "text-[12px] font-medium text-fg-strong", "{label}" }
                                        if !desc.is_empty() {
                                            div { class: "text-[11.5px] text-muted mt-0.5", "{desc}" }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        role: "switch",
                                        "aria-checked": if on { "true" } else { "false" },
                                        "data-on": if on { "yes" } else { "no" },
                                        class: if on {
                                            "proto-inline-toggle relative w-[32px] h-[18px] rounded-full bg-blue shrink-0 cursor-pointer"
                                        } else {
                                            "proto-inline-toggle relative w-[32px] h-[18px] rounded-full bg-line2 shrink-0 cursor-pointer"
                                        },
                                        onclick: move |_| save2(k2.clone(), json!(!on)),
                                        span {
                                            class: if on {
                                                "absolute top-[2px] left-[16px] size-[14px] rounded-full bg-bg"
                                            } else {
                                                "absolute top-[2px] left-[2px] size-[14px] rounded-full bg-fg-dim"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if saving() {
                div { class: "text-[11px] text-faint", "Saving…" }
            }
        }
    }
}
