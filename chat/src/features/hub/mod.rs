//! Isolated Dioxus workspace pane and Settings adapter for `pioneer-hub-preview`.
//!
//! Registers [`PIONEER_HUB_PANE`] via [`FeaturePaneDef`] and renders a creator-clean
//! `Settings > Pioneer Hub` section (`HubSettingsSection`). Unmounts the embedded Hub
//! iframe and hides Hub folder/project details whenever Privacy mode is active.

use dioxus::prelude::*;
use feat_hub::{
    HubSettings, HubStatusKind, HubStatusSnapshot, embedded_iframe_src, resolve_project_slug,
};
use serde_json::json;

use crate::features::{
    api::{feature_post_json, feature_put_json},
    display_host::{
        FeaturePaneDef, FeaturePaneProps, clear_feature_pane_status, feature_pane_status,
        set_feature_pane_status,
    },
};

const HUB_CSS: Asset = asset!("/assets/features/proto-pioneer-hub-preview.css");

const STATUS_URL: &str = "/api/features/pioneer-hub-preview/status";
const SETTINGS_URL: &str = "/api/features/pioneer-hub-preview/settings";

/// Workspace-pane registration for the embedded Pioneer Hub (`kind = "pioneer-hub"`),
/// gated strictly behind `pioneer-hub-preview`.
pub const PIONEER_HUB_PANE: FeaturePaneDef = FeaturePaneDef {
    id: "pioneer-hub",
    flag: wire::devflags::PIONEER_HUB_PREVIEW,
    name: "Pioneer Hub",
    glyph: "grid",
    tint: "text-blue",
    change_label: "Change to Pioneer Hub",
    beside_label: "Open Pioneer Hub to the right",
    blurb: "Open your project board, priorities, releases, and docs inside Pioneer without running a separate app.",
    needs_folder: false,
    folder_pill: false,
    beside: true,
    flag_off_note: "Open Pioneer Hub panes show a calm placeholder while turned off; turning the prototype back on restores them automatically.",
    status: feature_pane_status,
    render_body: render_pioneer_hub_body,
};

fn render_pioneer_hub_body(props: FeaturePaneProps) -> Element {
    rsx! { PioneerHubBody { pane: props.pane } }
}

async fn fetch_hub_status() -> Result<HubStatusSnapshot, String> {
    let val = feature_post_json(STATUS_URL, &json!({}))
        .await
        .map_err(|e| e.message)?;
    let data = val.get("result").or_else(|| val.get("data")).cloned().unwrap_or(val);
    serde_json::from_value::<HubStatusSnapshot>(data)
        .map_err(|e| format!("Could not read Pioneer Hub status ({e})."))
}

async fn save_hub_settings(settings: &HubSettings) -> Result<HubStatusSnapshot, String> {
    let body = serde_json::to_value(settings).map_err(|e| e.to_string())?;
    let val = feature_put_json(SETTINGS_URL, &body)
        .await
        .map_err(|e| e.message)?;
    let data = val.get("result").or_else(|| val.get("data")).cloned().unwrap_or(val);
    serde_json::from_value::<HubStatusSnapshot>(data)
        .map_err(|e| format!("Could not read updated Pioneer Hub status ({e})."))
}

#[component]
fn PioneerHubBody(pane: String) -> Element {
    let pane_id = pane.clone();
    let pane_for_drop = pane.clone();
    let mut status = use_signal(|| Option::<HubStatusSnapshot>::None);
    let mut load_err = use_signal(|| Option::<String>::None);
    let mut reload_tick = use_signal(|| 0u64);

    // Read active Pioneer project tab name from PaneCtx if present.
    let active_workspace_name = try_use_context::<crate::components::PaneCtx>()
        .and_then(|pctx| {
            let w = pctx.ws.read();
            let tab = w.tabs.iter().find(|t| t.id == w.active)?;
            let pid = tab.project.as_deref()?;
            w.projects
                .iter()
                .find(|p| p.id == pid)
                .map(|p| p.name.clone())
        });

    use_effect(move || {
        let _tick = reload_tick();
        let pid = pane_id.clone();
        spawn(async move {
            match fetch_hub_status().await {
                Ok(snap) => {
                    let line = match snap.kind {
                        HubStatusKind::Ready => "Ready".to_owned(),
                        HubStatusKind::InUseElsewhere => "In use elsewhere".to_owned(),
                        HubStatusKind::Off => "Off".to_owned(),
                        HubStatusKind::Error => "Unavailable".to_owned(),
                    };
                    set_feature_pane_status(&pid, "Preview", &line);
                    load_err.set(None);
                    status.set(Some(snap));
                }
                Err(err) => {
                    set_feature_pane_status(&pid, "Preview", "Unavailable");
                    load_err.set(Some(err));
                }
            }
        });
    });

    use_drop(move || {
        clear_feature_pane_status(&pane_for_drop);
    });

    // Privacy Mode: unmount iframe completely so Hub content never leaks on screen share.
    if crate::safeshare::on() {
        return rsx! {
            document::Stylesheet { href: HUB_CSS }
            div {
                class: "hub-pane-shell bg-bg text-fg",
                "data-proto-pioneer-hub-preview": "1",
                div { class: "hub-pane-banner",
                    div { class: "hub-pane-card border border-line2 bg-card",
                        div { class: "text-fg-strong text-[13.5px] font-semibold", "Pioneer Hub hidden" }
                        div { class: "text-muted text-[12.5px] leading-relaxed",
                            "Pioneer Hub is hidden while Privacy mode is on."
                        }
                    }
                }
            }
        };
    }

    let snap_opt = status.read().clone();
    let err_opt = load_err.read().clone();

    rsx! {
        document::Stylesheet { href: HUB_CSS }
        div {
            class: "hub-pane-shell bg-bg text-fg",
            "data-proto-pioneer-hub-preview": "1",
            if let Some(err) = err_opt {
                div { class: "hub-pane-banner",
                    div { class: "hub-pane-card border border-line2 bg-card",
                        div { class: "text-fg-strong text-[13.5px] font-semibold", "Pioneer Hub is unavailable" }
                        div { class: "text-muted text-[12.5px] leading-relaxed", "{err}" }
                        div { class: "pt-1",
                            button {
                                r#type: "button",
                                class: "h-7 px-3 rounded-[6px] border border-line2 bg-raised text-fg text-[12px] font-medium cursor-pointer hover:border-blue",
                                onclick: move |_| reload_tick += 1,
                                "Try again"
                            }
                        }
                    }
                }
            } else if let Some(snap) = snap_opt {
                match snap.kind {
                    HubStatusKind::Ready if snap.projects.is_empty() => {
                        let pane_ctx = try_use_context::<crate::components::PaneCtx>();
                        rsx! {
                            div { class: "hub-pane-banner",
                                div { class: "hub-pane-card border border-line2 bg-card",
                                    div { class: "text-fg-strong text-[14px] font-semibold", "No Hub projects in this folder" }
                                    div { class: "text-muted text-[12.5px] leading-relaxed",
                                        "This prototype opens an existing Pioneer Hub folder and cannot create a new board. Choose an existing Hub folder in Settings to view it here."
                                    }
                                    div { class: "flex flex-wrap items-center gap-2 pt-1",
                                        if let Some(pctx) = pane_ctx {
                                            button {
                                                r#type: "button",
                                                class: "h-7 px-3 rounded-[6px] bg-blue text-accent-ink text-[12px] font-semibold cursor-pointer hover:brightness-110",
                                                onclick: move |_| {
                                                    pctx.on_intent.call(crate::model::ChatIntent::Act(
                                                        crate::model::PageAction::SettingsAt(crate::model::Section::Hub),
                                                    ));
                                                },
                                                "Choose Hub folder…"
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "h-7 px-3 rounded-[6px] border border-line2 bg-raised text-fg text-[12px] font-medium cursor-pointer hover:border-blue",
                                            onclick: move |_| reload_tick += 1,
                                            "Check again"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    HubStatusKind::Ready => {
                        let slugs: Vec<String> = snap.projects.iter().map(|p| p.id.clone()).collect();
                        let active_slug = resolve_project_slug(
                            active_workspace_name.as_deref(),
                            &snap.settings,
                            &slugs,
                        );
                        let src = embedded_iframe_src(active_slug.as_deref());
                        rsx! {
                            iframe {
                                class: "hub-pane-frame",
                                "data-pioneer-app-frame": "yes",
                                title: "Pioneer Hub",
                                src: "{src}",
                            }
                        }
                    }
                    HubStatusKind::InUseElsewhere => {
                        let msg = snap.message.unwrap_or_else(|| {
                            "Another Pioneer Hub is using this folder. Stop it or choose a different folder.".to_owned()
                        });
                        rsx! {
                            div { class: "hub-pane-banner",
                                div { class: "hub-pane-card border border-yellow/40 bg-card",
                                    div { class: "text-yellow text-[13.5px] font-semibold", "Folder is in use" }
                                    div { class: "text-fg text-[12.5px] leading-relaxed", "{msg}" }
                                    div { class: "flex items-center gap-2 pt-1",
                                        button {
                                            r#type: "button",
                                            class: "h-7 px-3 rounded-[6px] border border-line2 bg-raised text-fg text-[12px] font-medium cursor-pointer hover:border-blue",
                                            onclick: move |_| reload_tick += 1,
                                            "Check again"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    HubStatusKind::Off | HubStatusKind::Error => {
                        let msg = snap.message.unwrap_or_else(|| {
                            "Pioneer Hub could not open its folder.".to_owned()
                        });
                        rsx! {
                            div { class: "hub-pane-banner",
                                div { class: "hub-pane-card border border-line2 bg-card",
                                    div { class: "text-fg-strong text-[13.5px] font-semibold", "Pioneer Hub" }
                                    div { class: "text-muted text-[12.5px] leading-relaxed", "{msg}" }
                                    div { class: "pt-1",
                                        button {
                                            r#type: "button",
                                            class: "h-7 px-3 rounded-[6px] border border-line2 bg-raised text-fg text-[12px] font-medium cursor-pointer hover:border-blue",
                                            onclick: move |_| reload_tick += 1,
                                            "Try again"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                div { class: "hub-pane-banner",
                    div { class: "text-faint text-[12.5px]", "Opening Pioneer Hub…" }
                }
            }
        }
    }
}

/// Calm, creator-clean `Settings > Pioneer Hub` section: single current-folder display with
/// Pioneer's built-in folder browser (`Browse…`), `Reset to default` when customized, direct
/// `Open Pioneer Hub` action, and `Follow active Pioneer project` toggle. Hides all details in
/// Privacy mode.
#[component]
pub fn HubSettingsSection() -> Element {
    let open_ctx = try_use_context::<crate::components::open_box::OpenCtx>();
    let pane_ctx = try_use_context::<crate::components::PaneCtx>();
    let mut status = use_signal(|| Option::<HubStatusSnapshot>::None);
    let mut browsing_folder = use_signal(|| false);
    let saving = use_signal(|| false);
    let mut feedback = use_signal(|| Option::<(bool, String)>::None);
    let mut reload_tick = use_signal(|| 0u64);

    use_effect(move || {
        let _tick = reload_tick();
        spawn(async move {
            match fetch_hub_status().await {
                Ok(snap) => {
                    status.set(Some(snap));
                }
                Err(err) => {
                    feedback.set(Some((false, err)));
                }
            }
        });
    });

    if crate::safeshare::on() {
        return rsx! {
            div { class: "settings-hub flex flex-col gap-3 max-w-[680px]",
                h2 { class: "text-fg-strong text-[16px] font-semibold", "Pioneer Hub" }
                div { class: "px-4 py-3.5 rounded-[10px] border border-line2 bg-card text-muted text-[12.5px]",
                    "Pioneer Hub settings are hidden while Privacy mode is on."
                }
            }
        };
    }

    let snap_opt = status.read().clone();
    let is_ready = matches!(snap_opt.as_ref().map(|s| s.kind), Some(HubStatusKind::Ready));
    let (badge_cls, badge_text) = match snap_opt.as_ref().map(|s| s.kind) {
        Some(HubStatusKind::Ready) => (
            "border-green/35 bg-green/10 text-green",
            "Ready",
        ),
        Some(HubStatusKind::InUseElsewhere) => (
            "border-yellow/40 bg-yellow/10 text-yellow",
            "In use elsewhere",
        ),
        Some(HubStatusKind::Off) => (
            "border-line2 bg-card text-muted",
            "Off",
        ),
        Some(HubStatusKind::Error) => (
            "border-red/40 bg-red/10 text-red",
            "Unavailable",
        ),
        None => ("border-line2 bg-card text-faint", "Checking…"),
    };

    let follow_on = snap_opt
        .as_ref()
        .map(|s| s.settings.follow_active_project)
        .unwrap_or(true);
    let using_default_dir = snap_opt
        .as_ref()
        .map(|s| s.using_default_dir)
        .unwrap_or(true);
    let data_dir_display = snap_opt
        .as_ref()
        .map(|s| s.data_dir_display.clone())
        .unwrap_or_else(|| "Default Hub folder (separate for this environment)".to_owned());
    let projects_count = snap_opt.as_ref().map(|s| s.projects_count).unwrap_or(0);
    let projects_label = if projects_count == 1 {
        "1 project".to_owned()
    } else {
        format!("{projects_count} projects")
    };
    let conflict_msg = snap_opt
        .as_ref()
        .filter(|s| matches!(s.kind, HubStatusKind::InUseElsewhere | HubStatusKind::Error))
        .and_then(|s| s.message.clone());

    let apply_settings = move |next: HubSettings| {
        let mut saving = saving;
        let mut feedback = feedback;
        let mut status = status;
        let mut browsing_folder = browsing_folder;
        saving.set(true);
        feedback.set(None);
        spawn(async move {
            match save_hub_settings(&next).await {
                Ok(snap) => {
                    status.set(Some(snap));
                    browsing_folder.set(false);
                    feedback.set(Some((true, "Saved.".to_owned())));
                }
                Err(err) => {
                    feedback.set(Some((false, err)));
                }
            }
            saving.set(false);
        });
    };

    rsx! {
        div { class: "settings-hub flex flex-col gap-4 max-w-[680px]",
            div { class: "flex flex-wrap items-center justify-between gap-3",
                div { class: "flex items-center gap-2",
                    h2 { class: "text-fg-strong text-[16px] font-semibold", "Pioneer Hub" }
                    span { class: "px-2 py-0.5 rounded-full text-[10.5px] font-medium border border-blue/30 bg-blue/10 text-blue",
                        "Preview"
                    }
                    span { class: "px-2.5 py-0.5 rounded-full text-[11px] font-medium border {badge_cls}",
                        "{badge_text}"
                    }
                }
                if let Some(pctx) = pane_ctx {
                    button {
                        r#type: "button",
                        class: "open-pioneer-hub-btn h-7 px-3 inline-flex items-center gap-1.5 rounded-[7px] bg-blue text-accent-ink font-semibold text-[12px] cursor-pointer hover:brightness-110 disabled:opacity-50",
                        disabled: !is_ready,
                        onclick: move |_| {
                            pctx.on_intent.call(crate::model::ChatIntent::Act(
                                crate::model::PageAction::OpenPioneerHub,
                            ));
                        },
                        "Open Pioneer Hub"
                    }
                }
            }
            p { class: "text-muted text-[12.5px] leading-relaxed -mt-2",
                "Keep your project board, priorities, releases, and docs inside Pioneer without running a separate app."
            }

            // Card 1: Hub data folder (single current-folder display + built-in FolderBrowser)
            div { class: "p-4 rounded-[10px] border border-line2 bg-card flex flex-col gap-3",
                div { class: "flex items-center justify-between gap-2",
                    span { class: "text-fg-strong text-[13px] font-semibold", "Hub data folder" }
                    if is_ready && projects_count > 0 {
                        span { class: "px-2 py-0.5 rounded-full text-[11px] border border-line2 bg-bg text-muted",
                            "{projects_label}"
                        }
                    }
                }
                p { class: "text-faint text-[11.5px] leading-relaxed -mt-1",
                    "Where Pioneer Hub stores your boards, stories, and documents. Test and preview environments use their own separate folder automatically."
                }
                div { class: "hub-folder-row flex flex-wrap items-center justify-between gap-2 px-3 py-2 rounded-[8px] border border-line2 bg-bg",
                    div { class: "flex items-center gap-2 min-w-0 flex-1",
                        span { class: "text-[12px] text-fg font-mono truncate", title: "{data_dir_display}",
                            "{data_dir_display}"
                        }
                        if using_default_dir {
                            span { class: "shrink-0 px-1.5 py-0.5 rounded text-[10px] font-medium border border-line2 bg-panel text-muted",
                                "Default"
                            }
                        }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        button {
                            r#type: "button",
                            class: "hub-browse-folder-btn h-7 px-2.5 rounded-[6px] border border-blue/45 bg-blue/15 text-blue text-[12px] font-medium cursor-pointer hover:bg-blue/25 disabled:opacity-50",
                            disabled: saving(),
                            onclick: move |_| browsing_folder.toggle(),
                            if browsing_folder() { "Close browser" } else { "Browse…" }
                        }
                        if !using_default_dir {
                            button {
                                r#type: "button",
                                class: "hub-reset-folder-btn h-7 px-2.5 rounded-[6px] border border-line2 bg-card text-muted text-[12px] cursor-pointer hover:text-fg disabled:opacity-50",
                                disabled: saving(),
                                onclick: move |_| {
                                    let mut next = status
                                        .read()
                                        .as_ref()
                                        .map(|s| s.settings.clone())
                                        .unwrap_or_default();
                                    next.data_dir = None;
                                    apply_settings(next);
                                },
                                "Reset to default"
                            }
                        }
                    }
                }
                if browsing_folder() {
                    if let (Some(octx), Some(pctx)) = (open_ctx, pane_ctx) {
                        div { class: "hub-folder-browser rounded-[9px] border border-line2 bg-bg p-2.5 flex flex-col max-h-[340px] overflow-hidden",
                            crate::components::new_session_picker::FolderBrowser {
                                registry: octx.registry,
                                dirs: octx.dirs,
                                on_intent: pctx.on_intent,
                                on_pick: move |picked: String| {
                                    let mut next = status
                                        .read()
                                        .as_ref()
                                        .map(|s| s.settings.clone())
                                        .unwrap_or_default();
                                    next.data_dir = Some(picked);
                                    apply_settings(next);
                                },
                            }
                        }
                    }
                }
                if is_ready && projects_count == 0 {
                    div { class: "hub-empty-guidance px-3 py-2 rounded-[8px] border border-line2 bg-bg/60 text-muted text-[12px] leading-relaxed",
                        "No projects in this folder yet. Click "
                        strong { class: "text-fg", "Browse…" }
                        " to open an existing Pioneer Hub folder, or click "
                        strong { class: "text-fg", "Open Pioneer Hub" }
                        " above to open the Hub pane."
                    }
                }
                if let Some(msg) = conflict_msg {
                    div { class: "px-3 py-2.5 rounded-[8px] border border-yellow/40 bg-yellow/10 text-yellow text-[12px] leading-relaxed",
                        "{msg}"
                    }
                }
                if let Some((ok, msg)) = feedback.read().clone() {
                    div {
                        class: if ok {
                            "text-[11.5px] text-green"
                        } else {
                            "text-[11.5px] text-red"
                        },
                        "{msg}"
                    }
                }
            }

            // Card 2: Project sync
            div { class: "p-4 rounded-[10px] border border-line2 bg-card flex flex-col gap-3",
                span { class: "text-fg-strong text-[13px] font-semibold", "Project sync" }
                div { class: "flex items-center justify-between gap-4",
                    div {
                        div { class: "text-fg text-[12.5px] font-medium", "Follow active Pioneer project" }
                        div { class: "text-faint text-[11.5px] mt-0.5",
                            "Automatically switch Pioneer Hub to match the project tab you are working in."
                        }
                    }
                    button {
                        r#type: "button",
                        class: if follow_on {
                            "toggle relative w-9 h-5 rounded-full bg-blue cursor-pointer transition-colors disabled:opacity-50"
                        } else {
                            "toggle relative w-9 h-5 rounded-full bg-bg border border-line2 cursor-pointer transition-colors disabled:opacity-50"
                        },
                        "aria-pressed": if follow_on { "true" } else { "false" },
                        "aria-label": "Follow active Pioneer project",
                        disabled: saving(),
                        onclick: move |_| {
                            let mut next = status
                                .read()
                                .as_ref()
                                .map(|s| s.settings.clone())
                                .unwrap_or_default();
                            next.follow_active_project = !follow_on;
                            apply_settings(next);
                        },
                        span {
                            class: if follow_on {
                                "block w-3.5 h-3.5 rounded-full bg-accent-ink translate-x-[18px] transition-transform"
                            } else {
                                "block w-3.5 h-3.5 rounded-full bg-muted translate-x-[2px] transition-transform"
                            }
                        }
                    }
                }
            }

            div { class: "flex justify-end",
                button {
                    r#type: "button",
                    class: "h-7 px-3 rounded-[6px] border border-line2 bg-bg text-muted text-[11.5px] cursor-pointer hover:text-fg",
                    onclick: move |_| reload_tick += 1,
                    "Refresh status"
                }
            }
        }
    }
}
