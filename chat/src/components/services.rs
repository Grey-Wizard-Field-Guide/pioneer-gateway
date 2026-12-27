//! The Services view: the services
//! the Gateway runs for the project of its tab, beside Code, Git and Browser. Each row: its state and name, its
//! address (a link: a Browser pane beside it; Ctrl-click a browser tab), its folder, the chat that asked (a link to it), how long it has been up or
//! since it stopped; Restart and Stop while it runs, Start and Remove once stopped. A row opened shows the
//! command, the full address, when and by whom it was asked for, the "starts on its own" switch and the end of its log. In
//! Everything, every project's services, grouped by project. The project's range of ports is shown and
//! changed at the top (a project has no settings page of its own yet).
//!
//! Its rows come from the host's `host/services` push (every change); the actions and the log are `host/git`
//! asks (`ServiceAct`, `ServiceLog`, `ServicePorts`).

use dioxus::prelude::*;
use wire::{GitRequest, ServiceRow, ServicesState};

use super::{
    PaneCtx,
    registry::WidgetProps,
    widgets::{GitCall, ask_within},
};
use crate::model::ChatIntent;

/// Every service the host runs, as it last told; and the service a chat's card asked to show (its unit).
#[derive(Clone, Copy)]
pub struct ServicesCtx {
    pub state: ReadSignal<ServicesState>,
    pub focus: Signal<Option<String>>,
}

/// A service call on a tool card: (its call, the service's name, its folder if given). The adapters name an
/// MCP call their own way (`mcp__pioneer__service_start`, `mcp.pioneer.service_start`, …); the arguments are
/// the call's input, or its `arguments` (Codex).
pub fn service_call(title: &str, input: Option<&serde_json::Value>) -> Option<(String, String, Option<String>)> {
    let i = title.find("service_")?;
    let verb: String = title[i..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
    if !matches!(verb.as_str(), "service_start" | "service_restart" | "service_stop" | "service_logs") || !title.contains("pioneer") {
        return None;
    }
    let args = input.map(|v| v.get("arguments").cloned().unwrap_or_else(|| v.clone()))?;
    let name = args.get("name").and_then(|n| n.as_str())?.to_owned();
    let folder = args.get("folder").and_then(|f| f.as_str()).filter(|f| !f.is_empty()).map(str::to_owned);
    Some((verb, name, folder))
}

/// The row a card means: its name, in its folder (else the chat's), on a project of the chat, newest first.
pub fn row_for<'a>(state: &'a ServicesState, name: &str, folder: &str, chat: &str) -> Option<&'a ServiceRow> {
    state.services.iter().filter(|r| r.name == name && r.folder == folder).max_by_key(|r| (r.chat == chat, r.asked_ms))
}

fn state_tone(r: &ServiceRow) -> (&'static str, String) {
    match r.state.as_str() {
        "running" => ("bg-green", "running".into()),
        "starting" => ("bg-yellow", "starting".into()),
        "exited" => ("bg-red", format!("exited {}", r.exit_code.map(|c| c.to_string()).unwrap_or_default())),
        _ => ("bg-faint", "stopped".into()),
    }
}

fn since_words(r: &ServiceRow) -> String {
    if r.since_ms == 0 {
        return String::new();
    }
    let ago = crate::clock::ago((r.since_ms / 1000) as i64, crate::clock::now_secs());
    match (r.running(), ago.as_str()) {
        (true, "now") => "up just now".into(),
        (true, _) => format!("up {ago}"),
        (false, "now") => "stopped just now".into(),
        (false, _) => format!("stopped {ago} ago"),
    }
}

/// A folder as the rest of the Editor names it: its own name (a worktree's is its copy's); the whole path is its
/// tooltip and is in the opened row.
fn short_folder(f: &str) -> String {
    f.trim_end_matches('/').rsplit('/').next().filter(|n| !n.is_empty()).map(str::to_owned).unwrap_or_else(|| super::settings::home_short(f))
}

/// A service's address clicked: the Browser pane beside this one, as the Editor's web links open;
/// Ctrl-click (or ⌘, or Shift) is the browser's own, a browser tab, as everywhere else in the Editor.
fn open_address(e: MouseEvent, url: &str, pane: &str, on_intent: EventHandler<ChatIntent>) {
    use dioxus::web::WebEventExt;
    e.stop_propagation();
    let ev = e.as_web_event();
    if ev.ctrl_key() || ev.meta_key() || ev.shift_key() {
        return;
    }
    e.prevent_default();
    on_intent.call(ChatIntent::OpenInBrowser { url: url.to_owned(), folder: None, from: Some(pane.to_owned()) });
}

/// The view's body.
#[allow(non_snake_case)]
pub fn ServicesBody(p: WidgetProps) -> Element {
    rsx! { ServicesView { pane: p.pane.clone() } }
}

#[component]
fn ServicesView(pane: String) -> Element {
    let ctx = consume_context::<PaneCtx>();
    let svc = use_context::<ServicesCtx>();
    let call = use_context::<GitCall>();
    let ws = ctx.ws;
    let project_first = crate::agents::on(wire::devflags::PROJECT_FIRST_WORKSPACES);
    let mut panel_scope = use_signal(|| crate::workspace::PanelScope::CurrentProject);
    // The tab's project (None: Everything in legacy mode, or no active project in project-first mode).
    let (project, project_name, ranges) = {
        let w = ws.read();
        let pid = super::workspace_view::active(&w).and_then(|t| t.project.clone());
        let p = pid.as_ref().and_then(|id| w.projects.iter().find(|p| &p.id == id));
        (pid.clone(), p.map(|p| p.name.clone()).unwrap_or_default(), p.map(|p| p.ports.clone()).unwrap_or_default())
    };
    let names: std::collections::HashMap<String, String> = ws.read().projects.iter().map(|p| (p.id.clone(), p.name.clone())).collect();
    let state = svc.state.read().clone();
    let show_all = if project_first {
        panel_scope().is_all()
    } else {
        project.is_none()
    };
    let rows: Vec<ServiceRow> = if show_all {
        state.services.clone()
    } else {
        match &project {
            Some(pid) => state.services.iter().filter(|r| r.on(pid)).cloned().collect(),
            None => Vec::new(),
        }
    };
    // Safe-Share: a private project's services are absent in a window that is on (they keep running);
    // so is one a private project's chat asked for, or one in its folders.
    let rows: Vec<ServiceRow> = rows
        .into_iter()
        .filter(|r| !r.projects.iter().any(|p| crate::safeshare::project_absent(Some(p))) && !crate::safeshare::absent(Some(&r.chat), &[&r.folder]))
        .collect();
    let badge_for = |r: &ServiceRow| -> String {
        let first = r.projects.first().cloned().unwrap_or_default();
        if let Some(n) = names.get(&first) {
            n.clone()
        } else if !r.project_name.is_empty() {
            format!("{} (deleted)", r.project_name)
        } else if !project_name.is_empty() && project.as_ref().is_some_and(|pid| r.on(pid)) {
            project_name.clone()
        } else {
            "No project".into()
        }
    };
    // Grouped by project when showing all projects (or in Everything).
    let mut groups: Vec<(String, String, Vec<ServiceRow>)> = vec![];
    for r in rows {
        let (gid, gname) = if show_all {
            let first = r.projects.first().cloned().unwrap_or_default();
            (first, badge_for(&r))
        } else {
            (project.clone().unwrap_or_default(), project_name.clone())
        };
        match groups.iter_mut().find(|g| g.0 == gid) {
            Some(g) => g.2.push(r),
            None => groups.push((gid, gname, vec![r])),
        }
    }
    let mut editing = use_signal(|| None::<String>);
    let mut said = use_signal(|| None::<String>);
    let ranges_text = wire::ports_text(&ranges);
    let total: usize = groups.iter().map(|g| g.2.len()).sum();
    let heading = if show_all {
        if project_first { "All projects" } else { "Every project" }
    } else if project.is_some() {
        project_name.as_str()
    } else {
        "Current project"
    };
    rsx! {
        div { class: "services-view h-full overflow-auto bg-bg text-[12.5px]",
            "data-project": project.clone().unwrap_or_default(),
            "data-scope": if show_all { "all" } else { "current" },
            div { class: "services-head flex flex-wrap items-center gap-x-3 gap-y-1 min-h-[38px] py-1.5 px-3 border-b border-line bg-panel",
                span { class: "text-fg-strong font-semibold", "{heading}" }
                span { class: "text-faint", "{total} service" if total != 1 { "s" } }
                if project_first {
                    div { class: "services-scope-toggle inline-flex border border-line2 rounded-[6px] overflow-hidden text-[11.5px]",
                        button {
                            r#type: "button",
                            class: if !show_all { "services-scope-current h-6 px-2 bg-raised text-fg-strong font-semibold cursor-pointer whitespace-nowrap" } else { "services-scope-current h-6 px-2 text-muted cursor-pointer hover:text-fg whitespace-nowrap" },
                            "data-scope": "current",
                            onclick: move |_| panel_scope.set(crate::workspace::PanelScope::CurrentProject),
                            "Current project"
                        }
                        button {
                            r#type: "button",
                            class: if show_all { "services-scope-all h-6 px-2 bg-raised text-fg-strong font-semibold cursor-pointer whitespace-nowrap" } else { "services-scope-all h-6 px-2 text-muted cursor-pointer hover:text-fg whitespace-nowrap" },
                            "data-scope": "all",
                            onclick: move |_| panel_scope.set(crate::workspace::PanelScope::AllProjects),
                            "All projects"
                        }
                    }
                }
                if !show_all {
                    if let Some(pid) = project.clone() {
                        span { class: "ml-auto flex items-center gap-2 text-faint",
                            "Ports"
                            if let Some(text) = editing() {
                                input { class: "ports-edit h-6 w-[190px] px-2 rounded-[6px] border border-line2 bg-card text-fg font-mono text-[12px] outline-none",
                                    value: "{text}", placeholder: "8720-8739",
                                    oninput: move |e| editing.set(Some(e.value())),
                                    onmounted: move |e| async move { let _ = e.set_focus(true).await; },
                                    onkeydown: {
                                        let call = call.clone();
                                        let pid = pid.clone();
                                        move |e: KeyboardEvent| {
                                            e.stop_propagation();
                                            if e.key() == Key::Escape { editing.set(None); said.set(None); }
                                            if e.key() == Key::Enter {
                                                let ports = editing().unwrap_or_default();
                                                let (call, project) = (call.clone(), pid.clone());
                                                spawn(async move {
                                                    match ask_within::<String>(&call, GitRequest::ServicePorts { project, ports }, 6000).await {
                                                        Ok(_) => { editing.set(None); said.set(None); }
                                                        Err(e) => said.set(Some(e)),
                                                    }
                                                });
                                            }
                                        }
                                    },
                                }
                            } else {
                                span { class: "ports-range font-mono text-fg-soft", if ranges.is_empty() { "given with its first service" } else { "{ranges_text}" } }
                                button { class: "ports-change h-6 px-2 rounded-[6px] border border-line2 bg-card text-fg-dim text-[11.5px] cursor-pointer",
                                    onclick: move |_| editing.set(Some(ranges_text.replace('\u{2013}', "-"))), "Change" }
                            }
                        }
                    } else {
                        span { class: "ml-auto text-faint", "pool {state.pool}" }
                    }
                } else {
                    span { class: "ml-auto text-faint", "pool {state.pool}" }
                }
            }
            if let Some(s) = said() {
                div { class: "ports-said px-3 py-1.5 text-red text-[12px] border-b border-line", "{s}" }
            }
            if total == 0 {
                div { class: "services-empty px-4 py-6 text-faint leading-relaxed",
                    "No services yet. An agent asks for one with the service tool (service_start); it runs here, with a port from this project's range, and keeps running when its chat stops."
                }
            }
            for (gid, gname, rows) in groups {
                div { key: "{gid}", class: "services-group",
                    if show_all {
                        div { class: "services-group-head px-3 pt-3 pb-1 text-fg-dim font-semibold text-[12px]", "{gname}" }
                    }
                    for r in rows {
                        {
                            let pbadge = project_first.then(|| badge_for(&r));
                            rsx! {
                                ServiceLine { key: "{r.unit}", row: r, group: gid.clone(), pane: pane.clone(), project_badge: pbadge }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn ServiceLine(
    row: ServiceRow,
    group: String,
    pane: String,
    #[props(default)] project_badge: Option<String>,
) -> Element {
    let ctx = consume_context::<PaneCtx>();
    let mut svc = use_context::<ServicesCtx>();
    let call = use_context::<GitCall>();
    let on_intent = ctx.on_intent;
    let focused = svc.focus.read().as_deref() == Some(row.unit.as_str());
    let mut open = use_signal(|| false);
    let mut log = use_signal(String::new);
    let mut long = use_signal(|| false);
    let mut busy = use_signal(|| None::<String>);
    let mut said = use_signal(|| None::<String>);
    // A card's Open in Services opens its row.
    use_effect(move || {
        if focused {
            open.set(true);
        }
    });
    let is_open = open() || focused;
    let (dot, word) = state_tone(&row);
    let since = since_words(&row);
    let project = row.projects.first().cloned().unwrap_or(group);
    let act = {
        let (call, project, name, folder) = (call.clone(), project.clone(), row.name.clone(), row.folder.clone());
        move |what: &'static str| {
            let (call, project, name, folder) = (call.clone(), project.clone(), name.clone(), folder.clone());
            busy.set(Some(what.to_owned()));
            said.set(None);
            spawn(async move {
                let r = ask_within::<serde_json::Value>(&call, GitRequest::ServiceAct { project, name, folder, act: what.into() }, 70_000).await;
                busy.set(None);
                if let Err(e) = r {
                    said.set(Some(e));
                }
            });
        }
    };
    // The end of its log, read when the row opens and again as it changes state.
    let lines = if long() { 400 } else { 12 };
    let read_log = {
        let (call, project, name, folder) = (call.clone(), project.clone(), row.name.clone(), row.folder.clone());
        move || {
            let (call, project, name, folder) = (call.clone(), project.clone(), name.clone(), folder.clone());
            spawn(async move {
                if let Ok(t) = ask_within::<String>(&call, GitRequest::ServiceLog { project, name, folder, lines }, 6000).await {
                    log.set(t);
                }
            });
        }
    };
    let watch = (row.state.clone(), row.since_ms, is_open, lines);
    use_effect(use_reactive!(|watch| {
        if watch.2 {
            read_log();
        }
    }));
    let port_url = row.address();
    let chat = row.chat.clone();
    let chat_title = if row.chat_title.is_empty() { if row.asked_by == "you" { "you".to_owned() } else { "a chat".to_owned() } } else { row.chat_title.clone() };
    let asked_at = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(row.asked_ms as f64)).to_locale_string("en-GB", &wasm_bindgen::JsValue::UNDEFINED).as_string().unwrap_or_default();
    let running = row.running();
    let unit = row.unit.clone();
    let recovery_on = crate::agents::on(wire::devflags::GATEWAY_RESTART_RECOVERY);
    let policy = row.effective_startup_policy();
    let (pill_style, policy_val) = match policy {
        wire::StartupPolicy::AlwaysStart => (
            "font-size: 10.5px; line-height: 1; padding: 2px 7px; color: var(--color-blue); background: color-mix(in srgb, var(--color-blue) 12%, transparent); border: 1px solid color-mix(in srgb, var(--color-blue) 35%, transparent);",
            "always_start",
        ),
        wire::StartupPolicy::NeverStart => (
            "font-size: 10.5px; line-height: 1; padding: 2px 7px; color: var(--color-faint); background: transparent; border: 1px dashed var(--color-line2);",
            "never_start",
        ),
        wire::StartupPolicy::ResumeLastKnown => (
            "font-size: 10.5px; line-height: 1; padding: 2px 7px; color: var(--color-fg-dim); background: color-mix(in srgb, var(--color-fg-dim) 10%, transparent); border: 1px solid var(--color-line2);",
            "resume_last_known",
        ),
    };
    rsx! {
        div { class: "service-row border-t border-line", "data-name": "{row.name}", "data-folder": "{row.folder}", "data-state": "{row.state}",
            "data-port": row.port.map(|p| p.to_string()).unwrap_or_default(), "data-unit": "{row.unit}", "data-open": if is_open { "yes" } else { "no" },
            "data-focused": if focused { "yes" } else { "no" },
            class: if focused { "bg-raised" } else { "" },
            // Two lines that fit any pane width: its name, state, port and actions; then its folder, who asked and
            // how long it has been up.
            div { class: "service-main flex flex-col gap-0.5 px-3 py-2 cursor-pointer hover:bg-card",
                onclick: move |_| { let now = is_open; open.set(!now); if now && focused { svc.focus.set(None); } },
                div { class: "flex items-center gap-2 min-w-0",
                    span { class: "service-dot size-2 rounded-full shrink-0 {dot}" }
                    span { class: "service-name text-fg-strong font-medium truncate", "{row.name}" }
                    if let Some(badge) = project_badge.filter(|b| !b.is_empty()) {
                        span {
                            class: "service-project-badge inline-flex items-center px-1.5 py-0.5 rounded-[5px] border border-line2 bg-raised text-fg-dim text-[10.5px] font-medium shrink-0 whitespace-nowrap",
                            "data-project-badge": "{badge}",
                            "{badge}"
                        }
                    }
                    span { class: "service-state text-faint text-[11.5px] shrink-0", "{word}" }
                    if let (Some(p), Some(url)) = (row.port, port_url.clone()) {
                        a { class: "service-port shrink-0 font-mono text-[12px] text-blue hover:underline cursor-pointer", href: "{url}", "data-url": "{url}",
                            title: "{url}\nClick: a Browser pane beside this one. Ctrl-click: a browser tab.",
                            onclick: {
                                let (pane, url) = (pane.clone(), url.clone());
                                move |e: MouseEvent| open_address(e, &url, &pane, on_intent)
                            },
                            ":{p}"
                        }
                    }
                    if recovery_on {
                        span {
                            key: "{policy_val}",
                            class: "service-startup-pill inline-flex items-center rounded-full shrink-0 whitespace-nowrap font-medium",
                            "data-policy": "{policy_val}",
                            style: "{pill_style}",
                            title: "On startup: {policy.label()}",
                            "{policy.short_label()}"
                        }
                    }
                    span { class: "service-actions ml-auto flex items-center justify-end gap-1.5 shrink-0", onclick: move |e| e.stop_propagation(),
                        if let Some(b) = busy() {
                            span { class: "text-faint text-[11.5px]", "{b}…" }
                        } else if running {
                            button { class: "service-restart h-6 px-2 rounded-[6px] border border-line2 bg-card text-fg text-[11.5px] cursor-pointer", onclick: { let mut act = act.clone(); move |_| act("restart") }, "Restart" }
                            button { class: "service-stop h-6 px-2 rounded-[6px] border border-red/60 text-red text-[11.5px] cursor-pointer", onclick: { let mut act = act.clone(); move |_| act("stop") }, "Stop" }
                        } else {
                            button { class: "service-start h-6 px-2 rounded-[6px] border border-green/60 text-green text-[11.5px] cursor-pointer", onclick: { let mut act = act.clone(); move |_| act("start") }, "Start" }
                            button { class: "service-remove h-6 px-2 rounded-[6px] border border-line2 bg-card text-fg-dim text-[11.5px] cursor-pointer", onclick: { let mut act = act.clone(); move |_| act("remove") }, "Remove" }
                        }
                    }
                }
                div { class: "flex items-center gap-x-2 min-w-0 pl-4 text-[11.5px] text-faint",
                    span { class: "service-folder font-mono text-fg-soft truncate min-w-0", title: "{row.folder}", "{short_folder(&row.folder)}" }
                    span { class: "text-ghost shrink-0", "·" }
                    if chat.is_empty() {
                        span { class: "text-fg-dim truncate min-w-0", "{chat_title}" }
                    } else {
                        a { class: "service-chat text-fg-dim hover:text-fg hover:underline cursor-pointer truncate min-w-0", title: "Open the chat that asked for it",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                on_intent.call(ChatIntent::OpenIn { session_id: agent_client_protocol_schema::v1::SessionId::new(chat.clone()), dir: Some(wire::SplitDir::Row) });
                            },
                            "{chat_title}"
                        }
                    }
                    if !since.is_empty() {
                        span { class: "text-ghost shrink-0", "·" }
                        span { class: "service-since shrink-0", "{since}" }
                    }
                }
            }
            if let Some(s) = said() {
                div { class: "service-said px-3 pb-1.5 text-red text-[12px]", "{s}" }
            }
            if is_open {
                div { class: "service-detail px-3 pb-3 pt-1 pl-7 grid grid-cols-[minmax(80px,110px)_minmax(0,1fr)] gap-x-3 gap-y-1 text-[12px]",
                    span { class: "text-faint", "Command" }
                    span { class: "service-command font-mono text-fg-soft break-all", "{row.command}" }
                    if let Some(url) = port_url.clone() {
                        span { class: "text-faint", "Address" }
                        a { class: "service-address font-mono text-blue hover:underline cursor-pointer break-all justify-self-start", href: "{url}", "data-url": "{url}",
                            title: "Click: a Browser pane beside this one. Ctrl-click: a browser tab.",
                            onclick: {
                                let (pane, url) = (pane.clone(), url.clone());
                                move |e: MouseEvent| open_address(e, &url, &pane, on_intent)
                            },
                            "{url}"
                        }
                    }
                    span { class: "text-faint", "Folder" }
                    span { class: "font-mono text-fg-soft break-all", "{row.folder}" }
                    span { class: "text-faint", "Asked" }
                    span { class: "text-fg-soft", "{asked_at} by {chat_title}" }
                    span { class: "text-faint", "Service" }
                    span { class: "font-mono text-faint text-[11.5px] break-all", "{unit}" }
                    if recovery_on {
                        span { class: "text-faint", "On startup" }
                        div { class: "flex items-center gap-2 min-w-0",
                            select {
                                class: "service-startup-select h-7 px-2 rounded-md border border-line2 bg-bg text-fg text-[12px]",
                                "data-policy": "{policy_val}",
                                onchange: {
                                    let mut act = act.clone();
                                    move |e| match e.value().as_str() {
                                        "always_start" => act("startup_always"),
                                        "never_start" => act("startup_never"),
                                        _ => act("startup_resume"),
                                    }
                                },
                                option { value: "resume_last_known", selected: policy == wire::StartupPolicy::ResumeLastKnown, "Resume last known state" }
                                option { value: "always_start", selected: policy == wire::StartupPolicy::AlwaysStart, "Always start" }
                                option { value: "never_start", selected: policy == wire::StartupPolicy::NeverStart, "Never start" }
                            }
                            span { class: "text-faint text-[11.5px] truncate",
                                match policy {
                                    wire::StartupPolicy::ResumeLastKnown => "starts on reboot only if it was running",
                                    wire::StartupPolicy::AlwaysStart => "always starts automatically on boot",
                                    wire::StartupPolicy::NeverStart => "stays stopped until you start it",
                                }
                            }
                        }
                    } else {
                        span { class: "text-faint", "After a restart" }
                        label { class: "service-auto inline-flex items-center gap-2 cursor-pointer select-none", "data-on": if row.auto { "yes" } else { "no" },
                            input { r#type: "checkbox", checked: row.auto, class: "accent-blue",
                                onchange: { let mut act = act.clone(); let on = row.auto; move |_| act(if on { "auto_off" } else { "auto_on" }) } }
                            span { class: "text-fg-soft", if row.auto { "starts on its own" } else { "stays stopped until you start it" } }
                        }
                    }
                }
                div { class: "service-log mr-3 mb-3 ml-7 rounded-[7px] border border-line bg-code",
                    div { class: "flex items-center h-7 px-2 border-b border-line text-faint text-[11px] uppercase tracking-wide",
                        "Log"
                        button { class: "service-open-log ml-auto h-5 px-2 rounded-[5px] text-fg-dim normal-case tracking-normal text-[11.5px] cursor-pointer hover:bg-card",
                            onclick: move |_| long.set(!long()), if long() { "Show less" } else { "Open log" } }
                    }
                    pre { class: "service-log-text px-2 py-1.5 font-mono text-[11.5px] leading-[17px] text-fg-soft whitespace-pre-wrap overflow-auto",
                        style: if long() { "max-height: 420px" } else { "max-height: 210px" },
                        if log().is_empty() { "(nothing written yet)" } else { "{log}" }
                    }
                }
            }
        }
    }
}

/// On a service call's card: the service as it is now, its port, and Open in Services.
#[component]
pub fn ServiceOnCard(name: String, folder: String, chat: String, pane: Option<String>, on_intent: EventHandler<ChatIntent>) -> Element {
    let Some(svc) = try_use_context::<ServicesCtx>() else { return rsx! {} };
    let state = svc.state.read();
    let Some(r) = row_for(&state, &name, &folder, &chat).cloned() else {
        return rsx! {};
    };
    let (dot, word) = state_tone(&r);
    let unit = r.unit.clone();
    rsx! {
        div { class: "service-card flex items-center gap-2.5 pl-[50px] pr-3 pb-2 -mt-1 text-[12px]", "data-unit": "{r.unit}", "data-state": "{r.state}",
            span { class: "size-2 rounded-full {dot}" }
            span { class: "text-fg-soft", "{r.name} {word}" }
            if let Some(p) = r.port {
                span { class: "service-card-port font-mono text-fg-dim", "port {p}" }
            }
            button { class: "service-card-open ml-auto h-6 px-2 rounded-[6px] border border-line2 bg-card text-fg text-[11.5px] cursor-pointer",
                onclick: move |e: MouseEvent| { e.stop_propagation(); on_intent.call(ChatIntent::OpenServices { unit: Some(unit.clone()), from: pane.clone() }); },
                "Open in Services"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_service_call_is_read_from_either_adapters_card() {
        let claude = service_call("mcp__pioneer__service_start", Some(&json!({ "name": "web", "command": "x" })));
        assert_eq!(claude, Some(("service_start".into(), "web".into(), None)));
        let codex = service_call("mcp.pioneer.service_restart", Some(&json!({ "server": "pioneer", "tool": "service_restart", "arguments": { "name": "web", "folder": "/a/wt" } })));
        assert_eq!(codex, Some(("service_restart".into(), "web".into(), Some("/a/wt".into()))));
        // Another server's tool of the same name, and a list (no one service), are not one.
        assert_eq!(service_call("mcp__other__service_start", Some(&json!({ "name": "web" }))), None);
        assert_eq!(service_call("mcp__pioneer__service_list", Some(&json!({}))), None);
    }

    #[test]
    fn a_card_means_its_name_in_its_folder_and_the_asking_chat_first() {
        let r = |name: &str, folder: &str, chat: &str, at: u64| ServiceRow { name: name.into(), folder: folder.into(), chat: chat.into(), asked_ms: at, unit: format!("{name}{folder}{chat}"), ..Default::default() };
        let st = ServicesState { services: vec![r("web", "/a", "c1", 1), r("web", "/a/wt", "c2", 2), r("web", "/a", "c3", 3)], pool: String::new() };
        assert_eq!(row_for(&st, "web", "/a", "c1").map(|x| x.chat.as_str()), Some("c1"));
        assert_eq!(row_for(&st, "web", "/a/wt", "c1").map(|x| x.chat.as_str()), Some("c2"));
        assert_eq!(row_for(&st, "docs", "/a", "c1"), None);
        assert_eq!(short_folder("/a/repo-wt/fix/"), "fix");
    }
}
