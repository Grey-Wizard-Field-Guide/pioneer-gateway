//! Global Approval Tray and shared pending-approval action cards (dev flag `global-approval-tray`).
//!
//! Surfaces any live permission, folder-exception, or `host_exec` gate that is NOT currently being
//! viewed at the bottom of the focused pane on the active tab — including unfocused split panes,
//! unfocused floating panes, scrolled-up focused panes, and background tabs.
//! Enforces three security invariants:
//! 1. Full wrapped/scrollable command & folder-path text on every card offering 1-click actions (never `...`).
//! 2. Instant removal on `Answered`, `PioneerAnswered`, `AutoAnswered`, `Turn(!running)`, reconnect,
//!    or when the gate enters active bottom-of-pane view.
//! 3. Lock-safe `Jump ↗` that switches to an existing pane/tab (scrolling to the bottom `.gate`) or
//!    splits beside a locked focused pane without ever mutating or shaking a locked pane.

use std::collections::HashSet;

use agent_client_protocol_schema::v1::{PermissionOptionKind, RequestId, RequestPermissionRequest, SessionId, ToolKind};
use dioxus::prelude::*;
use wasm_bindgen::JsCast;
use wire::{Sessions, SplitDir, Workspace};

use crate::model::{ChatIntent, now_ms};
use crate::workspace as wsp;

/// Hard 3-minute MCP tool timeout window for `host_exec` and MCP-bounded gates.
pub const MCP_TIMEOUT_SECS: u64 = 180;
/// Maximum cards shown before collapsing the remainder behind `+N more · Show all`.
const MAX_VISIBLE_CARDS: usize = 3;

/// One live pending permission/host_exec gate tracked across all chats in this window.
#[derive(Clone, Debug, PartialEq)]
pub struct TrayGate {
    pub request_id: RequestId,
    pub session_id: SessionId,
    pub tool_call_id: String,
    pub request: RequestPermissionRequest,
    /// Authoritative Gateway UTC epoch ms (`_meta.agentChatRequestedAtMs`), falling back to arrival ms.
    pub requested_at_ms: u64,
}

/// Reactive mirror of all open permission/host_exec gates across all sessions, provided by `main.rs`.
#[derive(Clone, Copy)]
pub struct TrayGatesCtx(pub ReadSignal<Vec<TrayGate>>);

/// Reactive set of pane IDs whose thread viewport is currently scrolled away from the bottom.
#[derive(Clone, Copy)]
pub struct ScrolledUpPanesCtx(pub Signal<HashSet<String>>);

/// True while the top-bar `• N waiting` hover popover is open, so the floating tray yields cleanly
/// instead of rendering a second duplicate card directly behind the popover.
#[derive(Clone, Copy)]
pub struct WaitingPopoverOpenCtx(pub Signal<bool>);

/// Shared live 1-second wall clock (ms) provided by `ChatPage` while any approval gate is pending,
/// keeping `ApprovalTray` and `WaitingPopover` countdowns ticking in lock-step regardless of mount
/// order and stopping cleanly when the gate list empties.
#[derive(Clone, Copy)]
pub struct ApprovalClockCtx(pub ReadSignal<u64>);

/// Provide a single shared [`ApprovalClockCtx`] that ticks every 1000 ms only while `TrayGatesCtx`
/// holds at least one pending gate, and stops immediately when empty or dropped.
pub fn use_provide_approval_clock() {
    let mut clock_now = use_signal(|| now_ms().max(0.0) as u64);
    let mut tick_gen = use_hook(|| CopyValue::new(0u64));
    let mut running = use_hook(|| CopyValue::new(false));
    let gates_sig = try_use_context::<TrayGatesCtx>().map(|c| c.0);

    use_effect(move || {
        let count = gates_sig.map(|g| g.read().len()).unwrap_or(0);
        if count == 0 {
            if *running.peek() {
                running.set(false);
                let next = tick_gen.peek().wrapping_add(1);
                tick_gen.set(next);
            }
            return;
        }
        // Snap immediately when gates arrive or change so newly added cards start with zero phase lag.
        clock_now.set(now_ms().max(0.0) as u64);
        if !*running.peek() {
            running.set(true);
            let gen_id = tick_gen.peek().wrapping_add(1);
            tick_gen.set(gen_id);
            spawn(async move {
                loop {
                    crate::clock::sleep_ms(500).await;
                    if !*running.peek() || *tick_gen.peek() != gen_id {
                        break;
                    }
                    clock_now.set(now_ms().max(0.0) as u64);
                }
            });
        }
    });
    use_drop(move || {
        running.set(false);
        let next = tick_gen.peek().wrapping_add(1);
        tick_gen.set(next);
    });
    use_context_provider(|| ApprovalClockCtx(clock_now.into()));
}

/// Classification of how a pending approval card renders and routes actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayGateKind {
    /// Privileged `host_exec` gate outside the OS sandbox.
    HostExec {
        needs_sudo: bool,
        mcp_bounded: bool,
        allow_option: Option<String>,
        deny_option: Option<String>,
    },
    /// Non-`host_exec` Owner-Only Break-Glass gate (e.g. `.mcp.json` / security config write).
    BreakGlass {
        category_title: String,
        mcp_bounded: bool,
        allow_option: Option<String>,
        deny_option: Option<String>,
    },
    /// OS-sandbox inline folder exception: direct Grant / Save & restart (with Read only / Read & write toggle) + Deny.
    FolderGrant {
        suggested_path: String,
        display_path: String,
        default_access: wire::perms::DiskAccess,
        sandbox_active_in_process: bool,
        allow_option: Option<String>,
        deny_option: Option<String>,
        project_folder: String,
    },
    /// Standard permission gate (Pioneer or native ACP).
    Standard {
        mcp_bounded: bool,
        allow_option: Option<String>,
        deny_option: Option<String>,
    },
}

/// Prepared view item for a single visible tray card.
#[derive(Clone, Debug, PartialEq)]
pub struct TrayCardItem {
    pub gate: TrayGate,
    pub chat_name: String,
    pub tab_label: String,
    pub tool_badge: String,
    pub full_command: String,
    pub pioneer: bool,
    pub deadline_ms: Option<u64>,
    pub timeout_secs: Option<u64>,
    pub kind: TrayGateKind,
}

/// Return true iff `e` is a real browser-trusted pointer click (`MouseEvent.isTrusted === true`).
fn is_trusted_click(e: &Event<MouseData>) -> bool {
    e.data()
        .downcast::<web_sys::MouseEvent>()
        .map(|m| m.is_trusted())
        .unwrap_or(false)
}

/// Whether `command` invokes `sudo` as the executable of any shell pipeline/list segment.
pub fn command_needs_sudo(command: &str) -> bool {
    for segment in command.split([';', '|', '&', '\n']) {
        let mut tokens = segment.split_whitespace().peekable();
        while let Some(tok) = tokens.peek().copied() {
            // Skip leading env assignments (`FOO=bar`), `env`, `command`, `nohup`, `time`.
            if tok.contains('=') && !tok.starts_with('-') && !tok.starts_with('/') {
                tokens.next();
                continue;
            }
            let base = tok.rsplit('/').next().unwrap_or(tok);
            if matches!(base, "env" | "command" | "nohup" | "time") {
                tokens.next();
                // Skip simple `-u`/`-i` flags on `env`.
                while tokens.peek().is_some_and(|t| t.starts_with('-')) {
                    tokens.next();
                }
                continue;
            }
            if base == "sudo" {
                return true;
            }
            break;
        }
    }
    false
}

/// Return the single session the user is actively viewing at the bottom of the focused pane on the
/// active tab — or `None` if the focused pane is empty, scrolled up away from the bottom, or absent.
///
/// Only this actively viewed bottom-of-pane session is suppressed from the Global Approval Tray so
/// approvals in unfocused split panes, unfocused floats, scrolled-up panes, or background tabs
/// always surface immediately.
pub fn actively_viewed_session_in_focused_pane(
    ws: &Workspace,
    area: (f64, f64),
    scrolled_up_panes: &HashSet<String>,
) -> Option<String> {
    let tab = super::workspace_view::shown_active(ws, crate::safeshare::project_absent)
        .map(|i| &ws.tabs[i])?;
    let focused_pane: String = if wsp::squeezed(&tab.layout, area) {
        let layout_panes = wsp::panes(&tab.layout);
        if layout_panes.iter().any(|(p, _)| *p == tab.focused)
            || tab.floats.iter().any(|f| wsp::find(&f.layout, &tab.focused).is_some())
        {
            tab.focused.clone()
        } else {
            layout_panes.first().map(|(p, _)| p.clone())?
        }
    } else {
        tab.focused.clone()
    };
    if scrolled_up_panes.contains(focused_pane.as_str()) {
        return None;
    }
    wsp::find(tab, &focused_pane).flatten()
}

/// Human location chip for a pending approval: distinguishes the focused pane (scrolled up or
/// active), another pane on the active tab, a named background tab/project, or a background chat.
pub fn location_label_for_session(
    ws: &Workspace,
    session_id: &str,
    scrolled_up_panes: &HashSet<String>,
) -> String {
    location_label_for_session_for(
        ws,
        session_id,
        scrolled_up_panes,
        crate::agents::on(wire::devflags::PROJECT_FIRST_WORKSPACES),
        crate::safeshare::project_absent,
    )
}

/// Pure testable core of [`location_label_for_session`].
pub fn location_label_for_session_for(
    ws: &Workspace,
    session_id: &str,
    scrolled_up_panes: &HashSet<String>,
    project_first: bool,
    project_absent: fn(Option<&str>) -> bool,
) -> String {
    let active_tab = super::workspace_view::shown_active(ws, project_absent).map(|i| &ws.tabs[i]);
    if let Some(active_tab) = active_tab {
        if !project_absent(active_tab.project.as_deref()) {
            if wsp::find(active_tab, &active_tab.focused).flatten().as_deref() == Some(session_id) {
                return if scrolled_up_panes.contains(&active_tab.focused) {
                    "Scrolled up".to_owned()
                } else {
                    "Active pane".to_owned()
                };
            }
            if wsp::pane_of(active_tab, session_id).is_some() {
                return "Other pane".to_owned();
            }
        }
    }
    let active_project = active_tab.and_then(|t| t.project.as_deref());
    tab_label_for_session_for(ws, session_id, active_project, project_first, project_absent)
}

/// Human label of the workspace tab holding `session_id` (if any), else `"Background"`.
pub fn tab_label_for_session(ws: &Workspace, session_id: &str) -> String {
    let project_first = crate::agents::on(wire::devflags::PROJECT_FIRST_WORKSPACES);
    let active_project = super::workspace_view::shown_active(ws, crate::safeshare::project_absent)
        .and_then(|i| ws.tabs[i].project.as_deref());
    tab_label_for_session_for(ws, session_id, active_project, project_first, crate::safeshare::project_absent)
}

fn tab_label_for_session_for(
    ws: &Workspace,
    session_id: &str,
    active_project: Option<&str>,
    project_first: bool,
    project_absent: fn(Option<&str>) -> bool,
) -> String {
    for tab in &ws.tabs {
        if project_absent(tab.project.as_deref()) {
            continue;
        }
        if wsp::pane_of(tab, session_id).is_some() {
            if project_first {
                if let Some(name) = tab
                    .project
                    .as_deref()
                    .and_then(|pid| ws.projects.iter().find(|p| p.id == pid))
                    .map(|p| p.name.clone())
                {
                    return format!("Other project · {name}");
                }
                return "Background".to_owned();
            }
            let name = tab
                .project
                .as_deref()
                .and_then(|pid| ws.projects.iter().find(|p| p.id == pid))
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "All projects".to_owned());
            return format!("Tab: {name}");
        }
    }
    if project_first {
        if let Some(p) = ws
            .projects
            .iter()
            .find(|p| !project_absent(Some(p.id.as_str())) && p.has(session_id))
        {
            if active_project != Some(p.id.as_str()) {
                return format!("Other project · {}", p.name);
            }
        }
    }
    "Background".to_owned()
}

/// Extract the full, untruncated command/action description for a permission request.
pub fn full_action_text(req: &RequestPermissionRequest, agent_id: &str) -> String {
    let raw = wire::perms::RiskCard::from_meta(req.meta.as_ref())
        .and_then(|r| {
            let joined = r
                .pieces
                .iter()
                .map(|p| p.text.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ; ");
            (!joined.is_empty()).then_some(joined)
        })
        .or_else(|| {
            req.tool_call.meta.as_ref().and_then(|m| {
                crate::agents::permission_meta_of(agent_id)
                    .and_then(|k| m.get(&k))
                    .and_then(|h| h.get("command"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
        })
        .or_else(|| {
            req.tool_call.fields.raw_input.as_ref().and_then(|v| {
                v.as_object().and_then(|o| {
                    for key in ["CommandLine", "command", "cmd", "path", "file_path", "target_file", "url"] {
                        if let Some(s) = o.get(key).and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                            return Some(s.to_owned());
                        }
                    }
                    None
                })
            })
        })
        .or_else(|| {
            req.tool_call
                .fields
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "Tool approval requested".to_owned());
    crate::safeshare::path(&raw, false)
}

fn tool_badge_label(req: &RequestPermissionRequest, agent_id: &str) -> String {
    if let Some(tool) = req.tool_call.meta.as_ref().and_then(|m| {
        crate::agents::permission_meta_of(agent_id)
            .and_then(|k| m.get(&k))
            .and_then(|h| h.get("tool"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }) {
        return tool.to_owned();
    }
    match req.tool_call.fields.kind {
        Some(ToolKind::Execute) => "Bash".into(),
        Some(ToolKind::Edit) => "Edit".into(),
        Some(ToolKind::Delete) => "Delete".into(),
        Some(ToolKind::Move) => "Move".into(),
        Some(ToolKind::Read) => "Read".into(),
        Some(ToolKind::Search) => "Search".into(),
        Some(ToolKind::Fetch) => "Fetch".into(),
        Some(ToolKind::SwitchMode) => "Mode".into(),
        _ => "Tool".into(),
    }
}

/// Classify a single pending gate; returns `None` for kernel `HardBlock` cards (never shown in tray).
pub fn classify_gate(
    req: &RequestPermissionRequest,
    full_cmd: &str,
    mcp_bounded: bool,
    project_folder: &str,
) -> Option<TrayGateKind> {
    let pioneer = req
        .meta
        .as_ref()
        .and_then(|m| m.get(wire::perms::CARD_META))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let break_glass = if pioneer { wire::perms::BreakGlassInfo::from_meta(req.meta.as_ref()) } else { None };
    let folder_grant = if pioneer { wire::perms::InlineFolderGrantInfo::from_meta(req.meta.as_ref()) } else { None };

    if break_glass.as_ref().is_some_and(|b| b.hard_block) {
        return None;
    }

    let deny_option = req
        .options
        .iter()
        .find(|o| {
            matches!(o.kind, PermissionOptionKind::RejectOnce)
                && o.option_id.0.as_ref() != wire::perms::FOLDER_GRANT_SAVE_DENY_ID
        })
        .or_else(|| {
            req.options.iter().find(|o| {
                matches!(o.kind, PermissionOptionKind::RejectAlways)
                    && o.option_id.0.as_ref() != wire::perms::FOLDER_GRANT_SAVE_DENY_ID
            })
        })
        .map(|o| o.option_id.0.to_string());

    if let Some(bg) = break_glass {
        let allow_option = req
            .options
            .iter()
            .find(|o| o.option_id.0.as_ref() == wire::perms::BREAK_GLASS_ID)
            .or_else(|| req.options.iter().find(|o| matches!(o.kind, PermissionOptionKind::AllowOnce)))
            .map(|o| o.option_id.0.to_string());
        if bg.host_exec {
            let needs_sudo = command_needs_sudo(full_cmd);
            return Some(TrayGateKind::HostExec {
                needs_sudo,
                mcp_bounded,
                allow_option,
                deny_option,
            });
        }
        return Some(TrayGateKind::BreakGlass {
            category_title: bg.category.title().to_owned(),
            mcp_bounded,
            allow_option,
            deny_option,
        });
    }

    if let Some(fg) = folder_grant {
        let primary_id = if fg.sandbox_active_in_process {
            wire::perms::FOLDER_GRANT_RESTART_ID
        } else {
            wire::perms::FOLDER_GRANT_ALLOW_ID
        };
        let fallback_id = if fg.sandbox_active_in_process {
            wire::perms::FOLDER_GRANT_ALLOW_ID
        } else {
            wire::perms::FOLDER_GRANT_RESTART_ID
        };
        let allow_option = req
            .options
            .iter()
            .find(|o| o.option_id.0.as_ref() == primary_id)
            .or_else(|| req.options.iter().find(|o| o.option_id.0.as_ref() == fallback_id))
            .map(|o| o.option_id.0.to_string());
        let display_path = crate::safeshare::path(&fg.suggested_path, false);
        return Some(TrayGateKind::FolderGrant {
            suggested_path: fg.suggested_path,
            display_path,
            default_access: fg.default_access,
            sandbox_active_in_process: fg.sandbox_active_in_process,
            allow_option,
            deny_option,
            project_folder: project_folder.to_owned(),
        });
    }

    let allow_option = req
        .options
        .iter()
        .find(|o| {
            matches!(o.kind, PermissionOptionKind::AllowOnce)
                && o.option_id.0.as_ref() != wire::perms::ALWAYS_ALLOW_ID
                && o.option_id.0.as_ref() != wire::perms::ACCEPT_ALL_ID
        })
        .map(|o| o.option_id.0.to_string());

    Some(TrayGateKind::Standard {
        mcp_bounded,
        allow_option,
        deny_option,
    })
}

/// Returns `true` iff Privacy mode is active AND at least one live non-`HardBlock` gate
/// (permission, folder grant, or `host_exec` / MCP-bounded gate) is hidden from this window
/// (`absent_entry` is true, OR the gate's session is missing from `sessions` — fail-closed).
pub fn has_hidden_pending_approval(gates: &[TrayGate], sessions: &Sessions) -> bool {
    has_hidden_pending_approval_with(
        gates,
        sessions,
        crate::safeshare::on(),
        crate::safeshare::absent_entry,
    )
}

/// Pure testable core of [`has_hidden_pending_approval`].
pub fn has_hidden_pending_approval_with(
    gates: &[TrayGate],
    sessions: &Sessions,
    safe_share_on: bool,
    is_absent: impl Fn(&wire::SessionEntry) -> bool,
) -> bool {
    if !safe_share_on || gates.is_empty() {
        return false;
    }
    gates.iter().any(|g| {
        let is_hard_block = wire::perms::BreakGlassInfo::from_meta(g.request.meta.as_ref())
            .is_some_and(|b| b.hard_block);
        if is_hard_block {
            return false;
        }
        match sessions.sessions.iter().find(|e| e.session_id == g.session_id) {
            Some(entry) => is_absent(entry),
            None => true,
        }
    })
}

fn build_items_filtered(
    gates: &[TrayGate],
    ws: &Workspace,
    sessions: &Sessions,
    scrolled_up_panes: &HashSet<String>,
    suppress_session: Option<&str>,
    is_mcp_bounded: impl Fn(&str) -> bool,
) -> Vec<TrayCardItem> {
    build_items_filtered_with(
        gates,
        ws,
        sessions,
        scrolled_up_panes,
        suppress_session,
        crate::safeshare::on(),
        crate::safeshare::absent_entry,
        is_mcp_bounded,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_items_filtered_with(
    gates: &[TrayGate],
    ws: &Workspace,
    sessions: &Sessions,
    scrolled_up_panes: &HashSet<String>,
    suppress_session: Option<&str>,
    safe_share_on: bool,
    is_absent: impl Fn(&wire::SessionEntry) -> bool,
    is_mcp_bounded: impl Fn(&str) -> bool,
) -> Vec<TrayCardItem> {
    let mut items = Vec::new();
    for g in gates {
        let sid = g.session_id.0.as_ref();
        if suppress_session == Some(sid) {
            continue;
        }
        let entry = sessions.sessions.iter().find(|e| e.session_id == g.session_id);
        // Privacy mode: fail closed — hide private/absent sessions and any session missing from `sessions`.
        if safe_share_on {
            match entry {
                Some(e) if is_absent(e) => continue,
                None => continue,
                _ => {}
            }
        }
        let agent_id = entry.map(|e| e.agent.0.as_str()).unwrap_or("");
        let project_folder = entry.map(|e| e.folder.path.as_str()).unwrap_or("");
        let full_command = full_action_text(&g.request, agent_id);
        let Some(kind) = classify_gate(&g.request, &full_command, is_mcp_bounded(agent_id), project_folder) else {
            continue;
        };
        let chat_name = entry
            .map(|e| crate::safeshare::name(&e.folder.path, &e.shown_name(), false))
            .unwrap_or_else(|| sid.to_owned());
        let tab_label = location_label_for_session(ws, sid, scrolled_up_panes);
        let tool_badge = tool_badge_label(&g.request, agent_id);
        let pioneer = g
            .request
            .meta
            .as_ref()
            .and_then(|m| m.get(wire::perms::CARD_META))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let deadline_ms = wire::perms::effective_deadline_ms(g.request.meta.as_ref());
        let timeout_secs = wire::perms::timeout_secs(g.request.meta.as_ref());
        items.push(TrayCardItem {
            gate: g.clone(),
            chat_name,
            tab_label,
            tool_badge,
            full_command,
            pioneer,
            deadline_ms,
            timeout_secs,
            kind,
        });
    }
    items.sort_by(|a, b| {
        let rank = |k: &TrayGateKind| match k {
            TrayGateKind::HostExec { .. } => 0u8,
            TrayGateKind::BreakGlass { .. } => 1u8,
            TrayGateKind::Standard { mcp_bounded: true, .. } => 2u8,
            TrayGateKind::Standard { .. } | TrayGateKind::FolderGrant { .. } => 3u8,
        };
        rank(&a.kind)
            .cmp(&rank(&b.kind))
            .then_with(|| a.gate.requested_at_ms.cmp(&b.gate.requested_at_ms))
            .then_with(|| a.gate.tool_call_id.cmp(&b.gate.tool_call_id))
    });
    items
}

/// Filter, classify, and urgency-sort pending gates for the floating Global Approval Tray.
///
/// Suppresses ONLY the single session currently being viewed at the bottom of the focused pane on
/// the active tab; unfocused split panes, unfocused floats, scrolled-up focused panes, and
/// background tabs all surface immediately.
///
/// Urgency order:
/// 1. `HostExec` (shortest remaining time / oldest `requested_at_ms` first)
/// 2. `BreakGlass` (oldest `requested_at_ms` first)
/// 3. MCP-bounded gates (oldest `requested_at_ms` first)
/// 4. Standard / `FolderGrant` gates (oldest `requested_at_ms` first)
pub fn build_tray_items_in_context(
    gates: &[TrayGate],
    ws: &Workspace,
    sessions: &Sessions,
    area: (f64, f64),
    scrolled_up_panes: &HashSet<String>,
    flag_on: bool,
) -> Vec<TrayCardItem> {
    build_tray_items_in_context_with(
        gates,
        ws,
        sessions,
        area,
        scrolled_up_panes,
        flag_on,
        crate::agents::mcp_bounded_approval_of,
    )
}

/// Core tray builder parameterized by the agent MCP-bounded lookup for deterministic unit testing.
pub fn build_tray_items_in_context_with(
    gates: &[TrayGate],
    ws: &Workspace,
    sessions: &Sessions,
    area: (f64, f64),
    scrolled_up_panes: &HashSet<String>,
    flag_on: bool,
    is_mcp_bounded: impl Fn(&str) -> bool,
) -> Vec<TrayCardItem> {
    if !flag_on || gates.is_empty() {
        return Vec::new();
    }
    let active_bottom = actively_viewed_session_in_focused_pane(ws, area, scrolled_up_panes);
    build_items_filtered(
        gates,
        ws,
        sessions,
        scrolled_up_panes,
        active_bottom.as_deref(),
        is_mcp_bounded,
    )
}

/// Convenience wrapper with no scrolled-up panes.
pub fn build_tray_items(
    gates: &[TrayGate],
    ws: &Workspace,
    sessions: &Sessions,
    area: (f64, f64),
    flag_on: bool,
) -> Vec<TrayCardItem> {
    let empty = HashSet::new();
    build_tray_items_in_context(gates, ws, sessions, area, &empty, flag_on)
}

/// Convenience wrapper with no scrolled-up panes and an explicit MCP-bounded predicate.
pub fn build_tray_items_with(
    gates: &[TrayGate],
    ws: &Workspace,
    sessions: &Sessions,
    area: (f64, f64),
    flag_on: bool,
    is_mcp_bounded: impl Fn(&str) -> bool,
) -> Vec<TrayCardItem> {
    let empty = HashSet::new();
    build_tray_items_in_context_with(gates, ws, sessions, area, &empty, flag_on, is_mcp_bounded)
}

/// Build ALL live pending approval cards (including the active pane) for the top-bar `• N waiting`
/// hover popover. Still strictly excludes kernel `HardBlock` cards and Safe-Share absent sessions.
pub fn build_all_pending_items(
    gates: &[TrayGate],
    ws: &Workspace,
    sessions: &Sessions,
    scrolled_up_panes: &HashSet<String>,
) -> Vec<TrayCardItem> {
    build_all_pending_items_with(
        gates,
        ws,
        sessions,
        scrolled_up_panes,
        crate::agents::mcp_bounded_approval_of,
    )
}

/// Core builder for all pending approval items parameterized by MCP-bounded lookup for unit tests.
pub fn build_all_pending_items_with(
    gates: &[TrayGate],
    ws: &Workspace,
    sessions: &Sessions,
    scrolled_up_panes: &HashSet<String>,
    is_mcp_bounded: impl Fn(&str) -> bool,
) -> Vec<TrayCardItem> {
    if gates.is_empty() {
        return Vec::new();
    }
    build_items_filtered(gates, ws, sessions, scrolled_up_panes, None, is_mcp_bounded)
}

/// Lock-safe jump to `session_id`:
/// 1. If any non-absent tab already shows `session_id` (docked or floating), switch to that tab,
///    focus that pane, and bring its float to the front if floating.
/// 2. Otherwise, in the active tab:
///    - If the focused pane is locked, NEVER replace or mutate it — reuse an unlocked empty pane if
///      available, else split right beside the locked focused pane.
///    - If the focused pane is unlocked, place `session_id` into it.
pub fn jump_to_session_in_workspace(ws: &mut Workspace, session_id: &str) -> String {
    // 1. Existing pane in any non-absent tab.
    for tab in ws.tabs.iter_mut() {
        if crate::safeshare::project_absent(tab.project.as_deref()) {
            continue;
        }
        if let Some(pane_id) = wsp::pane_of(tab, session_id) {
            let tab_id = tab.id.clone();
            tab.focused = pane_id.clone();
            if let Some(idx) = tab.floats.iter().position(|f| wsp::find(&f.layout, &pane_id).is_some()) {
                let top = tab.floats.iter().map(|f| f.z).max().unwrap_or(0);
                tab.floats[idx].z = top + 1;
            }
            ws.active = tab_id;
            return pane_id;
        }
    }
    // 2. Open in active tab without ever replacing a locked pane.
    let Some(active_idx) = super::workspace_view::shown_active(ws, crate::safeshare::project_absent_now) else {
        return String::new();
    };
    let tab = &mut ws.tabs[active_idx];
    let focused = tab.focused.clone();
    if wsp::locked(tab, &focused) {
        // Prefer an unlocked empty pane if one already exists in the active tab.
        let unlocked_empty = wsp::panes(tab)
            .into_iter()
            .find(|(p, s)| s.is_none() && wsp::widget_of(tab, p).flatten().is_none() && !wsp::locked(tab, p))
            .map(|(p, _)| p);
        if let Some(p) = unlocked_empty {
            wsp::set_session(tab, &p, Some(session_id.to_owned()));
            tab.focused = p.clone();
            return p;
        }
        // Split right beside the locked focused pane; locked pane stays 100% untouched.
        if let Some(new_pane) = wsp::split(tab, &focused, SplitDir::Row, Some(session_id.to_owned()), false) {
            tab.focused = new_pane.clone();
            return new_pane;
        }
        // Fallback if focused is a float pane (wsp::split on float or root): split root layout.
        let root_pane = wsp::panes(&tab.layout).first().map(|(p, _)| p.clone()).unwrap_or(focused);
        if let Some(new_pane) = wsp::split(tab, &root_pane, SplitDir::Row, Some(session_id.to_owned()), false) {
            tab.focused = new_pane.clone();
            return new_pane;
        }
        return tab.focused.clone();
    }
    wsp::set_widget(tab, &focused, None);
    wsp::set_session(tab, &focused, Some(session_id.to_owned()));
    focused
}

/// Format elapsed or remaining seconds (`M:SS`).
pub fn fmt_mmss(secs: u64) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Shared timer display metadata used by `ApprovalTray`, `WaitingPopover`, and in-chat `PermissionGate`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateTimerState {
    pub text: String,
    pub tone_cls: &'static str,
    pub progress_pct: Option<u8>,
    pub progress_color: &'static str,
    /// True when an authoritative server deadline was stamped and remaining time has reached 0:00.
    pub expired: bool,
    /// True when an authoritative server deadline was stamped on `_meta`.
    pub server_timed: bool,
}

/// Compute honest countdown / count-up / expiry state for any approval gate.
///
/// - When an authoritative server deadline is stamped (`deadline_ms` or `timeout_secs` on `_meta`),
///   renders `M:SS left` with a progress bar and transitions to `"Expired"` (`expired = true`) at `0:00`.
/// - When no server deadline is stamped and `mcp_bounded` is true (e.g. Antigravity), renders an
///   advisory `Waiting M:SS · ~M:SS left` estimate without falsely hard-expiring.
/// - Otherwise (including ACP shell-fallback `host_exec` on non-MCP-bounded agents), renders an
///   honest count-up `Waiting M:SS` with no fabricated countdown.
pub fn gate_timer_state(
    requested_at_ms: u64,
    deadline_ms: Option<u64>,
    timeout_secs: Option<u64>,
    mcp_bounded: bool,
    now: u64,
) -> GateTimerState {
    if let Some(dl) = deadline_ms {
        let total_secs = timeout_secs
            .filter(|&s| s > 0)
            .unwrap_or_else(|| dl.saturating_sub(requested_at_ms).div_ceil(1000).max(1));
        let rem_ms = dl.saturating_sub(now);
        if rem_ms == 0 {
            return GateTimerState {
                text: "Expired".to_owned(),
                tone_cls: "bg-red/25 text-red",
                progress_pct: Some(0),
                progress_color: "bg-red",
                expired: true,
                server_timed: true,
            };
        }
        let rem_secs = rem_ms.div_ceil(1000);
        let pct = ((rem_secs.min(total_secs) * 100) / total_secs.max(1)) as u8;
        let (tone_cls, progress_color) = if rem_secs <= 45 {
            ("bg-red/20 text-red", "bg-red")
        } else {
            ("bg-yellow/15 text-yellow", "bg-yellow")
        };
        return GateTimerState {
            text: format!("{} left", fmt_mmss(rem_secs)),
            tone_cls,
            progress_pct: Some(pct),
            progress_color,
            expired: false,
            server_timed: true,
        };
    }

    let elapsed_secs = now.saturating_sub(requested_at_ms) / 1000;
    if mcp_bounded {
        let rem = MCP_TIMEOUT_SECS.saturating_sub(elapsed_secs);
        let pct = ((rem.min(MCP_TIMEOUT_SECS) * 100) / MCP_TIMEOUT_SECS) as u8;
        let (tone_cls, progress_color) = if rem <= 45 {
            ("bg-red/20 text-red", "bg-red")
        } else {
            ("bg-yellow/15 text-yellow", "bg-yellow")
        };
        return GateTimerState {
            text: format!("Waiting {} · ~{} left", fmt_mmss(elapsed_secs), fmt_mmss(rem)),
            tone_cls,
            progress_pct: Some(pct),
            progress_color,
            expired: false,
            server_timed: false,
        };
    }

    let tone_cls = if elapsed_secs >= 60 {
        "bg-yellow/15 text-yellow"
    } else {
        "bg-raised text-fg-dim"
    };
    GateTimerState {
        text: format!("Waiting {}", fmt_mmss(elapsed_secs)),
        tone_cls,
        progress_pct: None,
        progress_color: "",
        expired: false,
        server_timed: false,
    }
}

fn item_mcp_bounded(kind: &TrayGateKind) -> bool {
    match kind {
        TrayGateKind::HostExec { mcp_bounded, .. }
        | TrayGateKind::BreakGlass { mcp_bounded, .. }
        | TrayGateKind::Standard { mcp_bounded, .. } => *mcp_bounded,
        TrayGateKind::FolderGrant { .. } => false,
    }
}

pub fn timer_for(item: &TrayCardItem, now: u64) -> GateTimerState {
    gate_timer_state(
        item.gate.requested_at_ms,
        item.deadline_ms,
        item.timeout_secs,
        item_mcp_bounded(&item.kind),
        now,
    )
}

pub fn subtitle_for(item: &TrayCardItem, folder_grant_direct: bool) -> Option<String> {
    match &item.kind {
        TrayGateKind::HostExec { needs_sudo: true, .. } => {
            Some("Password entry stays inside chat card (never in global toast)".to_owned())
        }
        TrayGateKind::HostExec { needs_sudo: false, mcp_bounded, .. } => {
            if item.deadline_ms.is_some() {
                let window = match item.timeout_secs {
                    Some(180) => "3-min approval timeout".to_owned(),
                    Some(s) if s > 0 && s % 60 == 0 => format!("{}-min approval timeout", s / 60),
                    Some(s) if s > 0 => format!("{} approval timeout", fmt_mmss(s)),
                    _ => "server approval timeout".to_owned(),
                };
                Some(format!("Runs once outside OS sandbox · {window}"))
            } else if *mcp_bounded {
                Some("Runs once outside OS sandbox · ~3-min MCP timeout".to_owned())
            } else {
                Some("Runs once outside OS sandbox · manual owner approval".to_owned())
            }
        }
        TrayGateKind::BreakGlass { .. } => {
            Some("Manual owner approval required · runs once".to_owned())
        }
        TrayGateKind::FolderGrant { sandbox_active_in_process: true, .. } if folder_grant_direct => {
            Some("Saves project folder exception and restarts chat under updated sandbox".to_owned())
        }
        TrayGateKind::FolderGrant { sandbox_active_in_process: false, .. } if folder_grant_direct => {
            Some("Saves project folder exception and allows immediately".to_owned())
        }
        TrayGateKind::FolderGrant { .. } => {
            Some("Review folder path and scope inside the chat card".to_owned())
        }
        TrayGateKind::Standard { .. } => None,
    }
}

/// Shared approval card rendered inside both the Global Approval Tray and the top-bar `• N waiting`
/// hover popover. Enforces full untruncated command/folder text, `is_trusted_click` guards on all
/// Grant/Allow/Deny buttons, zero password fields, and lock-safe Jump with scroll-to-bottom.
#[component]
pub fn ApprovalActionCard(
    item: TrayCardItem,
    now: u64,
    ws: Signal<Workspace>,
    on_intent: EventHandler<ChatIntent>,
    #[props(default)] in_popover: bool,
    #[props(default)] show_minimize: bool,
    #[props(default)] on_minimize: Option<EventHandler<()>>,
    #[props(default)] on_jumped: Option<EventHandler<()>>,
) -> Element {
    let default_fg_write = matches!(
        &item.kind,
        TrayGateKind::FolderGrant { default_access, .. } if default_access.write
    );
    let mut fg_rw = use_signal(move || default_fg_write);

    let timer = timer_for(&item, now);
    let is_urgent_red = matches!(item.kind, TrayGateKind::HostExec { .. } | TrayGateKind::BreakGlass { .. });
    let card_border = if is_urgent_red {
        "border-red/75 shadow-[0_14px_36px_rgba(0,0,0,.68),0_0_0_1px_rgba(247,118,142,.2)]"
    } else {
        "border-yellow/60 shadow-[0_14px_36px_rgba(0,0,0,.62)]"
    };
    let card_root = if in_popover { "waiting-popover-card" } else { "approval-tray-card" };
    let dot_cls = if is_urgent_red { "bg-red" } else { "bg-yellow" };
    let (badge_cls, badge_text) = match &item.kind {
        TrayGateKind::HostExec { needs_sudo: true, .. } => (
            "bg-red/20 text-red border border-red/45",
            "Host Exec · Sudo Password".to_owned(),
        ),
        TrayGateKind::HostExec { needs_sudo: false, .. } => (
            "bg-red/20 text-red border border-red/45",
            "Host Exec · Outside Sandbox".to_owned(),
        ),
        TrayGateKind::BreakGlass { category_title, .. } => (
            "bg-red/20 text-red border border-red/45",
            format!("Manual Approval · {category_title}"),
        ),
        TrayGateKind::FolderGrant { .. } => (
            "bg-yellow/15 text-yellow border border-yellow/40",
            "Folder Exception".to_owned(),
        ),
        TrayGateKind::Standard { .. } => (
            "bg-yellow/15 text-yellow border border-yellow/40",
            format!("Permission · {}", item.tool_badge),
        ),
    };
    let kind_attr = match &item.kind {
        TrayGateKind::HostExec { needs_sudo: true, .. } => "host-exec-sudo",
        TrayGateKind::HostExec { needs_sudo: false, .. } => "host-exec",
        TrayGateKind::BreakGlass { .. } => "break-glass",
        TrayGateKind::FolderGrant { .. } => "folder-grant",
        TrayGateKind::Standard { .. } => "permission",
    };

    let sid_jump = item.gate.session_id.clone();
    let sid_allow = item.gate.session_id.clone();
    let sid_deny = item.gate.session_id.clone();
    let tcid_allow = item.gate.tool_call_id.clone();
    let tcid_deny = item.gate.tool_call_id.clone();
    let rid_allow = item.gate.request_id.clone();
    let rid_deny = item.gate.request_id.clone();
    let pioneer = item.pioneer;

    let folder_grant_direct = match &item.kind {
        TrayGateKind::FolderGrant {
            suggested_path,
            display_path,
            sandbox_active_in_process,
            allow_option: Some(opt_id),
            project_folder,
            ..
        } if !suggested_path.trim().is_empty() && !project_folder.trim().is_empty() => Some((
            suggested_path.clone(),
            display_path.clone(),
            *sandbox_active_in_process,
            opt_id.clone(),
            project_folder.clone(),
        )),
        _ => None,
    };

    let allow_opt = match &item.kind {
        TrayGateKind::HostExec { needs_sudo: false, allow_option, .. }
        | TrayGateKind::BreakGlass { allow_option, .. }
        | TrayGateKind::Standard { allow_option, .. } => allow_option.clone(),
        _ => None,
    };
    let deny_opt = match &item.kind {
        TrayGateKind::HostExec { deny_option, .. }
        | TrayGateKind::BreakGlass { deny_option, .. }
        | TrayGateKind::FolderGrant { deny_option, .. }
        | TrayGateKind::Standard { deny_option, .. } => deny_option.clone(),
    };
    let jump_cta = match &item.kind {
        TrayGateKind::HostExec { needs_sudo: true, .. } => Some("Enter password ↗"),
        TrayGateKind::FolderGrant { .. } if folder_grant_direct.is_none() => Some("Review & grant ↗"),
        _ => None,
    };
    let subtitle = subtitle_for(&item, folder_grant_direct.is_some());
    let expired = timer.expired;

    let scrolled_ctx = try_use_context::<ScrolledUpPanesCtx>();
    let mut do_jump = {
        let sid = sid_jump.clone();
        move || {
            let target_pane = {
                let mut w = ws.write();
                jump_to_session_in_workspace(&mut w, sid.0.as_ref())
            };
            if let Some(mut ctx) = scrolled_ctx {
                if ctx.0.peek().contains(&target_pane) {
                    ctx.0.write().remove(&target_pane);
                }
            }
            if let Some(cb) = on_jumped {
                cb.call(());
            }
            on_intent.call(ChatIntent::EnsureLog { session_id: sid.clone() });
            // Scroll the target pane back to the latest row (clearing any `↓ N new` state) and
            // bring the `.gate` card cleanly into view once mounted.
            let tpane = target_pane.clone();
            spawn(async move {
                crate::clock::sleep_ms(60).await;
                if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
                    if let Some(btn) = doc
                        .query_selector(&format!("[data-pane='{tpane}'] .to-latest"))
                        .ok()
                        .flatten()
                        .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
                    {
                        btn.click();
                    } else if let Some(thread) = doc
                        .query_selector(&format!("[data-pane='{tpane}'] .thread"))
                        .ok()
                        .flatten()
                    {
                        thread.set_scroll_top(thread.scroll_height());
                    }
                    crate::clock::sleep_ms(40).await;
                    if let Some(el) = doc
                        .query_selector(&format!("[data-pane='{tpane}'] .gate"))
                        .ok()
                        .flatten()
                    {
                        el.scroll_into_view();
                    }
                }
            });
        }
    };
    let mut do_jump_primary = do_jump.clone();

    rsx! {
        div {
            class: "{card_root} pointer-events-auto relative overflow-hidden bg-card border {card_border} rounded-[10px] px-3 py-2.5 flex flex-col gap-1.5",
            "data-session": "{item.gate.session_id.0}",
            "data-tool-call": "{item.gate.tool_call_id}",
            "data-kind": "{kind_attr}",
            "data-expired": if expired { "yes" } else { "no" },
            div { class: "flex items-center gap-1.5 text-[12px]",
                span { class: "text-[10px] font-bold tracking-[.04em] uppercase px-1.5 py-0.5 rounded-[5px] {badge_cls}", "{badge_text}" }
                span {
                    class: "tray-timer ml-auto font-mono text-[11px] font-semibold px-1.5 py-0.5 rounded-[5px] {timer.tone_cls}",
                    "data-expired": if expired { "yes" } else { "no" },
                    "{timer.text}"
                }
                if show_minimize {
                    if let Some(cb) = on_minimize {
                        button {
                            class: "approval-tray-minimize size-5 grid place-items-center rounded-[5px] border border-line2 bg-panel text-muted text-[11px] cursor-pointer hover:text-fg",
                            title: "Minimize approval tray",
                            r#type: "button",
                            onclick: move |_| cb.call(()),
                            "−"
                        }
                    }
                }
            }
            div { class: "flex items-center gap-1.5 text-[12.5px] text-fg-strong font-semibold min-w-0",
                span { class: "size-[7px] rounded-full {dot_cls} shrink-0" }
                span { class: "tray-chat-name truncate", "{item.chat_name}" }
                span { class: "tray-tab-chip shrink-0 text-[10.5px] font-medium text-fg-dim bg-raised border border-line2 px-1.5 py-0.5 rounded-[5px]", "{item.tab_label}" }
            }
            // Full wrapped/scrollable command text — never truncated behind `...`.
            pre { class: "tray-cmd m-0 font-mono text-[11.5px] leading-[1.35] text-fg bg-bg border border-line rounded-[6px] px-2 py-1.5 whitespace-pre-wrap break-all max-h-[96px] overflow-y-auto select-text",
                "{item.full_command}"
            }
            if let Some((_, ref display_path, _, _, _)) = folder_grant_direct {
                div { class: "tray-folder-box flex flex-col gap-1.5 rounded-[6px] border border-line bg-bg/70 px-2 py-1.5",
                    div { class: "flex items-center justify-between gap-2 text-[10.5px] text-fg-dim",
                        span { class: "font-semibold text-fg", "Folder to allow" }
                        div { class: "tray-folder-access inline-flex rounded-[5px] border border-line2 bg-panel p-0.5 text-[10.5px]",
                            button {
                                class: if !fg_rw() {
                                    "tray-folder-ro px-1.5 py-0.5 rounded-[4px] bg-blue/20 text-fg-strong font-semibold cursor-pointer"
                                } else {
                                    "tray-folder-ro px-1.5 py-0.5 rounded-[4px] text-muted hover:text-fg cursor-pointer"
                                },
                                r#type: "button",
                                "data-active": if !fg_rw() { "yes" } else { "no" },
                                onclick: move |_| fg_rw.set(false),
                                "Read only"
                            }
                            button {
                                class: if fg_rw() {
                                    "tray-folder-rw px-1.5 py-0.5 rounded-[4px] bg-blue/20 text-fg-strong font-semibold cursor-pointer"
                                } else {
                                    "tray-folder-rw px-1.5 py-0.5 rounded-[4px] text-muted hover:text-fg cursor-pointer"
                                },
                                r#type: "button",
                                "data-active": if fg_rw() { "yes" } else { "no" },
                                onclick: move |_| fg_rw.set(true),
                                "Read & write"
                            }
                        }
                    }
                    div { class: "tray-folder-path font-mono text-[11px] leading-[1.35] text-fg whitespace-pre-wrap break-all max-h-[64px] overflow-y-auto select-text",
                        "{display_path}"
                    }
                }
            }
            if let Some(sub) = subtitle {
                div { class: "text-[11px] text-muted leading-snug", "{sub}" }
            }
            div { class: "flex items-center gap-1.5 mt-0.5",
                if let Some((suggested_path, _, sandbox_active, opt_id, project_folder)) = folder_grant_direct {
                    button {
                        class: if expired {
                            "tray-allow h-[27px] px-2.5 rounded-[7px] border border-blue/40 bg-blue/10 text-fg-dim text-[12px] font-semibold opacity-45 cursor-not-allowed"
                        } else {
                            "tray-allow h-[27px] px-2.5 rounded-[7px] border border-blue bg-blue/20 text-fg-strong text-[12px] font-semibold cursor-pointer hover:bg-blue/30"
                        },
                        r#type: "button",
                        disabled: expired,
                        onclick: move |e| {
                            if expired || !is_trusted_click(&e) {
                                return;
                            }
                            let access = if *fg_rw.peek() {
                                wire::perms::DiskAccess::READ_WRITE
                            } else {
                                wire::perms::DiskAccess::READ
                            };
                            on_intent.call(ChatIntent::AnswerPioneer {
                                session_id: sid_allow.clone(),
                                tool_call_id: tcid_allow.clone(),
                                request_id: rid_allow.clone(),
                                option_id: opt_id.clone(),
                                mask: wire::perms::Mask::default(),
                                rules: Vec::new(),
                                host_auth: None,
                                grant_scope: None,
                                folder_grant_choice: Some(wire::perms::InlineFolderGrantChoice {
                                    path: suggested_path.clone(),
                                    access,
                                    scope: wire::perms::GrantScope::Project { folder: project_folder.clone() },
                                }),
                            });
                        },
                        if sandbox_active { "Save & restart" } else { "Grant folder" }
                    }
                } else if let Some(cta) = jump_cta {
                    button {
                        class: "tray-jump-primary h-[27px] px-2.5 rounded-[7px] border border-yellow/65 bg-yellow/15 text-yellow text-[12px] font-semibold cursor-pointer hover:bg-yellow/25",
                        r#type: "button",
                        onclick: move |_| do_jump_primary(),
                        "{cta}"
                    }
                } else if let Some(opt_id) = allow_opt {
                    {
                        let allow_cls = if expired {
                            "tray-allow h-[27px] px-2.5 rounded-[7px] border border-line2 bg-panel text-faint text-[12px] font-semibold opacity-45 cursor-not-allowed"
                        } else if is_urgent_red {
                            "tray-allow h-[27px] px-2.5 rounded-[7px] border border-red bg-red/20 text-fg-strong text-[12px] font-semibold cursor-pointer hover:bg-red/30"
                        } else {
                            "tray-allow h-[27px] px-2.5 rounded-[7px] border border-blue bg-blue/20 text-fg-strong text-[12px] font-semibold cursor-pointer hover:bg-blue/30"
                        };
                        rsx! {
                            button {
                                class: "{allow_cls}",
                                r#type: "button",
                                disabled: expired,
                                onclick: move |e| {
                                    if expired || !is_trusted_click(&e) {
                                        return;
                                    }
                                    if pioneer {
                                        on_intent.call(ChatIntent::AnswerPioneer {
                                            session_id: sid_allow.clone(),
                                            tool_call_id: tcid_allow.clone(),
                                            request_id: rid_allow.clone(),
                                            option_id: opt_id.clone(),
                                            mask: wire::perms::Mask::default(),
                                            rules: Vec::new(),
                                            host_auth: None,
                                            grant_scope: None,
                                            folder_grant_choice: None,
                                        });
                                    } else {
                                        on_intent.call(ChatIntent::Answer {
                                            session_id: sid_allow.clone(),
                                            tool_call_id: tcid_allow.clone(),
                                            request_id: rid_allow.clone(),
                                            option_id: opt_id.clone(),
                                        });
                                    }
                                },
                                "Allow once"
                            }
                        }
                    }
                }
                if let Some(opt_id) = deny_opt {
                    button {
                        class: "tray-deny h-[27px] px-2.5 rounded-[7px] border border-line2 bg-card text-fg-dim text-[12px] font-semibold cursor-pointer hover:border-red hover:text-fg-strong",
                        r#type: "button",
                        onclick: move |e| {
                            if !is_trusted_click(&e) {
                                return;
                            }
                            if pioneer {
                                on_intent.call(ChatIntent::AnswerPioneer {
                                    session_id: sid_deny.clone(),
                                    tool_call_id: tcid_deny.clone(),
                                    request_id: rid_deny.clone(),
                                    option_id: opt_id.clone(),
                                    mask: wire::perms::Mask::default(),
                                    rules: Vec::new(),
                                    host_auth: None,
                                    grant_scope: None,
                                    folder_grant_choice: None,
                                });
                            } else {
                                on_intent.call(ChatIntent::Answer {
                                    session_id: sid_deny.clone(),
                                    tool_call_id: tcid_deny.clone(),
                                    request_id: rid_deny.clone(),
                                    option_id: opt_id.clone(),
                                });
                            }
                        },
                        "Deny"
                    }
                }
                if jump_cta.is_none() {
                    button {
                        class: "tray-jump ml-auto h-[27px] px-2.5 rounded-[7px] border border-line2 bg-transparent text-fg-dim text-[12px] font-medium cursor-pointer hover:text-fg-strong hover:border-blue/60",
                        r#type: "button",
                        onclick: move |_| do_jump(),
                        "Jump ↗"
                    }
                }
            }
            if let Some(pct) = timer.progress_pct {
                div { class: "absolute left-0 right-0 bottom-0 h-[2.5px] bg-white/5",
                    span { class: "block h-full {timer.progress_color}", style: "width: {pct}%" }
                }
            }
        }
    }
}

/// Global Approval Tray overlay mounted at `fixed top-[116px] right-4 z-[29]` inside `ChatPage`.
#[component]
pub fn ApprovalTray(
    ws: Signal<Workspace>,
    sessions: ReadSignal<Sessions>,
    area: ReadSignal<(f64, f64)>,
    flag_on: bool,
    on_intent: EventHandler<ChatIntent>,
) -> Element {
    let mut minimized = use_signal(|| false);
    let mut show_all = use_signal(|| false);
    // Keep `flag_on` in a reactive signal so `use_effect` always observes `host/registry` arriving
    // after initial mount instead of capturing a stale `false` bool by value.
    let mut live_flag_on = use_signal(|| flag_on);
    if *live_flag_on.peek() != flag_on {
        live_flag_on.set(flag_on);
    }
    let shared_clock = try_use_context::<ApprovalClockCtx>().map(|c| c.0);
    let mut local_clock_now = use_signal(|| now_ms().max(0.0) as u64);
    let mut tick_gen = use_hook(|| CopyValue::new(0u64));
    let mut tick_active = use_hook(|| CopyValue::new(false));

    let gates_sig = try_use_context::<TrayGatesCtx>().map(|c| c.0);
    let scrolled_sig = try_use_context::<ScrolledUpPanesCtx>().map(|c| c.0);
    let items: Vec<TrayCardItem> = match (flag_on, gates_sig) {
        (true, Some(g)) => {
            let g_read = g.read();
            let w_read = ws.read();
            let s_read = sessions.read();
            let empty_scrolled = HashSet::new();
            let scrolled_guard = scrolled_sig.as_ref().map(|sc| sc.read());
            let scrolled_ref = scrolled_guard.as_deref().unwrap_or(&empty_scrolled);
            build_tray_items_in_context(&g_read, &w_read, &s_read, area(), scrolled_ref, true)
        }
        _ => Vec::new(),
    };

    let total = items.len();
    // Auto-reset collapse/expand toggles when tray empties; fall back to a local reactive 1s timer
    // only when mounted outside `ChatPage` (without shared `ApprovalClockCtx`).
    use_effect(move || {
        let non_empty = live_flag_on()
            && gates_sig.is_some_and(|g| !g.read().is_empty());
        if !non_empty {
            if *minimized.peek() {
                minimized.set(false);
            }
            if *show_all.peek() {
                show_all.set(false);
            }
            if *tick_active.peek() {
                tick_active.set(false);
                let next = tick_gen.peek().wrapping_add(1);
                tick_gen.set(next);
            }
            return;
        }
        if shared_clock.is_none() && !*tick_active.peek() {
            tick_active.set(true);
            let gen_id = tick_gen.peek().wrapping_add(1);
            tick_gen.set(gen_id);
            local_clock_now.set(now_ms().max(0.0) as u64);
            spawn(async move {
                loop {
                    crate::clock::sleep_ms(500).await;
                    if !*tick_active.peek() || *tick_gen.peek() != gen_id {
                        break;
                    }
                    local_clock_now.set(now_ms().max(0.0) as u64);
                }
            });
        }
    });
    use_drop(move || {
        tick_active.set(false);
        let next = tick_gen.peek().wrapping_add(1);
        tick_gen.set(next);
    });

    let popover_open = try_use_context::<WaitingPopoverOpenCtx>().is_some_and(|c| (c.0)());
    if !flag_on || total == 0 || popover_open {
        return rsx! {};
    }

    let now = shared_clock.map(|c| c()).unwrap_or_else(|| local_clock_now());
    let has_urgent = items.iter().any(|it| matches!(it.kind, TrayGateKind::HostExec { .. } | TrayGateKind::BreakGlass { .. }));

    if minimized() {
        let first_timer = timer_for(&items[0], now);
        let pill_border = if has_urgent { "border-red/70" } else { "border-yellow/60" };
        let dot_cls = if has_urgent { "bg-red" } else { "bg-yellow" };
        let label = if total == 1 {
            "1 approval waiting".to_owned()
        } else {
            format!("{total} approvals waiting")
        };
        return rsx! {
            div {
                class: "approval-tray fixed top-[116px] right-4 z-[29] flex flex-col items-end pointer-events-none",
                role: "region",
                "aria-label": "Pending approvals",
                "data-count": "{total}",
                "data-minimized": "yes",
                button {
                    class: "approval-tray-pill pointer-events-auto inline-flex items-center gap-2 h-[34px] px-3 rounded-full bg-card border {pill_border} shadow-[0_10px_28px_rgba(0,0,0,.55)] text-[12px] font-semibold text-fg-strong cursor-pointer hover:bg-raised",
                    r#type: "button",
                    onclick: move |_| minimized.set(false),
                    span { class: "size-2 rounded-full {dot_cls} shrink-0" }
                    span { "{label}" }
                    span { class: "font-mono text-[11px] px-1.5 py-0.5 rounded-[5px] {first_timer.tone_cls}", "{first_timer.text}" }
                    span { class: "text-muted", "▸" }
                }
            }
        };
    }

    let limit = if show_all() { total } else { MAX_VISIBLE_CARDS.min(total) };
    let hidden = total.saturating_sub(limit);
    let shown_items = items.into_iter().take(limit).collect::<Vec<_>>();

    rsx! {
        div {
            class: "approval-tray fixed top-[116px] right-4 z-[29] w-[392px] max-w-[calc(100vw-24px)] flex flex-col gap-2 pointer-events-none",
            role: "region",
            "aria-label": "Pending approvals",
            "data-count": "{total}",
            "data-minimized": "no",
            if total >= 2 {
                div { class: "approval-tray-head pointer-events-auto flex items-center justify-between px-2.5 py-1.5 rounded-[9px] bg-panel border border-line2 shadow-[0_8px_24px_rgba(0,0,0,.55)] text-[11.5px] text-fg-dim",
                    span {
                        strong { class: "text-fg-strong font-semibold", "{total} approvals waiting" }
                    }
                    button {
                        class: "approval-tray-minimize h-[22px] px-2 rounded-[6px] bg-card border border-line2 text-muted text-[11px] cursor-pointer hover:text-fg",
                        r#type: "button",
                        onclick: move |_| minimized.set(true),
                        "Minimize ▾"
                    }
                }
            }
            for item in shown_items {
                ApprovalActionCard {
                    key: "{item.gate.session_id.0}-{item.gate.tool_call_id}",
                    item,
                    now,
                    ws,
                    on_intent,
                    in_popover: false,
                    show_minimize: total == 1,
                    on_minimize: move |_| minimized.set(true),
                }
            }
            if hidden > 0 {
                button {
                    class: "approval-tray-overflow pointer-events-auto flex items-center justify-between px-2.5 py-1.5 rounded-[8px] bg-raised border border-line2 text-[11.5px] text-fg-dim cursor-pointer hover:border-blue/60",
                    r#type: "button",
                    onclick: move |_| show_all.set(true),
                    span {
                        strong { class: "text-fg-strong", "+{hidden} more" }
                        " waiting"
                    }
                    span { class: "text-blue font-semibold", "Show all ▸" }
                }
            } else if show_all() && total > MAX_VISIBLE_CARDS {
                button {
                    class: "approval-tray-overflow pointer-events-auto flex items-center justify-between px-2.5 py-1.5 rounded-[8px] bg-raised border border-line2 text-[11.5px] text-fg-dim cursor-pointer hover:border-blue/60",
                    r#type: "button",
                    onclick: move |_| show_all.set(false),
                    span { "Showing all {total} approvals" }
                    span { class: "text-blue font-semibold", "Show top 3 ▴" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol_schema::v1::{
        PermissionOption, ToolCallId, ToolCallUpdate, ToolCallUpdateFields,
    };
    use wire::{Float, Layout, Project, SessionEntry, WorkspaceTab};

    fn make_entry(sid: &str, title: &str, agent: &str, folder: &str) -> SessionEntry {
        serde_json::from_value(serde_json::json!({
            "session_id": sid,
            "agent": agent,
            "kind": "standin",
            "folder": {
                "path": folder,
                "name": folder.rsplit('/').next().unwrap_or(folder),
                "display": folder,
                "branch": null
            },
            "title": title,
            "state": "waiting_on_you",
            "updated_at": ""
        }))
        .expect("valid SessionEntry fixture")
    }

    fn make_gate(sid: &str, tcid: &str, cmd: &str, requested_at_ms: u64, host_exec: bool, hard_block: bool, folder_grant: bool) -> TrayGate {
        let mut fields = ToolCallUpdateFields::new();
        fields.title = Some(cmd.to_owned());
        fields.kind = Some(ToolKind::Execute);
        fields.raw_input = Some(serde_json::json!({ "CommandLine": cmd }));
        let tc = ToolCallUpdate::new(ToolCallId::new(tcid.to_owned()), fields);
        let mut opts = vec![
            PermissionOption::new(if host_exec { wire::perms::BREAK_GLASS_ID } else { "allow_once" }, "Allow once", PermissionOptionKind::AllowOnce),
            PermissionOption::new("reject_once", "Deny", PermissionOptionKind::RejectOnce),
        ];
        if folder_grant {
            opts.insert(0, PermissionOption::new(wire::perms::FOLDER_GRANT_ALLOW_ID, "Save & allow", PermissionOptionKind::AllowOnce));
        }
        let mut req = RequestPermissionRequest::new(SessionId::new(sid.to_owned()), tc, opts);
        let mut meta = serde_json::Map::new();
        meta.insert(wire::perms::REQUESTED_AT_MS_META.into(), serde_json::Value::from(requested_at_ms));
        if host_exec || hard_block || folder_grant {
            meta.insert(wire::perms::CARD_META.into(), serde_json::Value::Bool(true));
        }
        if host_exec || hard_block {
            let bg = wire::perms::BreakGlassInfo {
                category: wire::perms::BreakGlassCategory::HostPrivilege,
                reason: "needs host".into(),
                host_exec,
                hard_block,
            };
            meta.insert(wire::perms::BREAK_GLASS_META.into(), serde_json::to_value(bg).unwrap());
        }
        if folder_grant {
            let fg = wire::perms::InlineFolderGrantInfo {
                suggested_path: "/srv/vol/archive".into(),
                default_access: wire::perms::DiskAccess::READ,
                sandbox_active_in_process: false,
            };
            meta.insert(wire::perms::FOLDER_GRANT_META.into(), serde_json::to_value(fg).unwrap());
        }
        req.meta = Some(meta);
        TrayGate {
            request_id: RequestId::Str(format!("req-{tcid}")),
            session_id: SessionId::new(sid.to_owned()),
            tool_call_id: tcid.to_owned(),
            request: req,
            requested_at_ms,
        }
    }

    fn ws_two_tabs() -> Workspace {
        Workspace {
            tabs: vec![
                WorkspaceTab {
                    id: "t1".into(),
                    project: None,
                    layout: Layout::Pane { id: "p1".into(), session: Some("s-active".into()), widget: None, locked: true },
                    focused: "p1".into(),
                    floats: vec![Float {
                        id: "fl1".into(),
                        layout: Layout::Pane { id: "pf1".into(), session: Some("s-float".into()), widget: None, locked: false },
                        x: 0.1, y: 0.1, w: 0.4, h: 0.5, z: 1, from: None,
                    }],
                },
                WorkspaceTab {
                    id: "t2".into(),
                    project: Some("proj-pioneer".into()),
                    layout: Layout::Pane { id: "p2".into(), session: Some("s-bg-tab".into()), widget: None, locked: false },
                    focused: "p2".into(),
                    floats: vec![],
                },
            ],
            active: "t1".into(),
            projects: vec![Project {
                id: "proj-pioneer".into(),
                name: "Pioneer".into(),
                folders: vec!["/proj/pioneer".into()],
                chats: vec![],
                private: false,
                ports: Vec::new(),
                review: Vec::new(),
            }],
            safe_share: false,
        }
    }

    #[test]
    fn unfocused_split_and_float_and_scrolled_up_surface_while_bottom_focused_deduplicates() {
        // Active tab has a docked split (p1 focused = s-active, p-side unfocused = s-split) plus an
        // unfocused float (pf1 = s-float), plus a background tab (t2 = s-bg-tab).
        let mut ws = ws_two_tabs();
        ws.tabs[0].layout = Layout::Split {
            dir: SplitDir::Row,
            ratio: 0.5,
            a: Box::new(Layout::Pane { id: "p1".into(), session: Some("s-active".into()), widget: None, locked: true }),
            b: Box::new(Layout::Pane { id: "p-side".into(), session: Some("s-split".into()), widget: None, locked: false }),
        };
        let sessions = Sessions {
            sessions: vec![
                make_entry("s-active", "Active", "codex", "/proj/a"),
                make_entry("s-split", "Side Pane", "codex", "/proj/a"),
                make_entry("s-float", "Floating", "codex", "/proj/a"),
                make_entry("s-bg-tab", "Bg Tab", "claude", "/proj/pioneer"),
                make_entry("s-hardblock", "Blocked", "codex", "/proj/a"),
            ],
        };
        let gates = vec![
            make_gate("s-active", "tc1", "ls", 1000, false, false, false),
            make_gate("s-split", "tc-split", "cargo check", 1100, false, false, false),
            make_gate("s-float", "tc2", "git status", 1200, false, false, false),
            make_gate("s-bg-tab", "tc3", "echo hello && rm -rf /tmp/secret-tail-must-be-visible", 2000, false, false, false),
            make_gate("s-hardblock", "tc4", "cat /home/u/.ssh/id_ed25519", 500, false, true, false),
        ];

        // Flag OFF -> strictly empty.
        assert!(build_tray_items(&gates, &ws, &sessions, (1440.0, 900.0), false).is_empty());

        // Focused pane p1 at bottom: s-active is suppressed, while unfocused split (s-split),
        // unfocused float (s-float), and background tab (s-bg-tab) ALL surface; HardBlock stays excluded.
        let items = build_tray_items(&gates, &ws, &sessions, (1440.0, 900.0), true);
        let ids: Vec<&str> = items.iter().map(|i| i.gate.session_id.0.as_ref()).collect();
        assert_eq!(ids, vec!["s-split", "s-float", "s-bg-tab"]);
        assert_eq!(items[0].tab_label, "Other pane");
        assert_eq!(items[1].tab_label, "Other pane");
        assert_eq!(items[2].tab_label, "Tab: Pioneer");
        assert_eq!(items[2].full_command, "echo hello && rm -rf /tmp/secret-tail-must-be-visible");

        // Now mark focused pane p1 as scrolled up -> s-active MUST ALSO surface with "Scrolled up" chip!
        let mut scrolled = HashSet::new();
        scrolled.insert("p1".to_owned());
        let scrolled_items = build_tray_items_in_context(&gates, &ws, &sessions, (1440.0, 900.0), &scrolled, true);
        let scrolled_ids: Vec<&str> = scrolled_items.iter().map(|i| i.gate.session_id.0.as_ref()).collect();
        assert_eq!(scrolled_ids, vec!["s-active", "s-split", "s-float", "s-bg-tab"]);
        assert_eq!(scrolled_items[0].tab_label, "Scrolled up");

        // Top-bar hover popover includes ALL non-HardBlock waiting approvals (including bottom-viewed active pane).
        let empty = HashSet::new();
        let all_pending = build_all_pending_items(&gates, &ws, &sessions, &empty);
        let all_ids: Vec<&str> = all_pending.iter().map(|i| i.gate.session_id.0.as_ref()).collect();
        assert_eq!(all_ids, vec!["s-active", "s-split", "s-float", "s-bg-tab"]);
        assert_eq!(all_pending[0].tab_label, "Active pane");
    }

    #[test]
    fn urgency_ordering_puts_host_exec_first_and_detects_sudo_and_direct_folder_grant() {
        let ws = ws_two_tabs();
        let sessions = Sessions {
            sessions: vec![
                make_entry("s-std", "Standard", "claude", "/proj/a"),
                make_entry("s-ag", "Bounded", "antigravity", "/proj/a"),
                make_entry("s-he", "HostExec", "antigravity", "/proj/a"),
                make_entry("s-sudo", "SudoExec", "antigravity", "/proj/a"),
                make_entry("s-fg", "FolderGrant", "codex", "/proj/a"),
            ],
        };
        let gates = vec![
            make_gate("s-std", "tc-std", "cargo test", 100, false, false, false),
            make_gate("s-ag", "tc-ag", "pytest", 200, false, false, false),
            make_gate("s-he", "tc-he", "deploy/promote test tag", 300, true, false, false),
            make_gate("s-sudo", "tc-sudo", "FOO=1 sudo systemctl restart my-app", 250, true, false, false),
            make_gate("s-fg", "tc-fg", "read /srv/vol/archive", 150, false, false, true),
        ];
        let items = build_tray_items_with(&gates, &ws, &sessions, (1440.0, 900.0), true, |id| id == "antigravity");
        let ids: Vec<&str> = items.iter().map(|i| i.gate.session_id.0.as_ref()).collect();
        // HostExec oldest first (s-sudo @ 250, s-he @ 300), then MCP-bounded (s-ag @ 200), then Standard/FolderGrant oldest first (s-std @ 100, s-fg @ 150).
        assert_eq!(ids, vec!["s-sudo", "s-he", "s-ag", "s-std", "s-fg"]);
        assert!(matches!(items[0].kind, TrayGateKind::HostExec { needs_sudo: true, .. }));
        assert!(matches!(items[1].kind, TrayGateKind::HostExec { needs_sudo: false, .. }));
        assert!(matches!(items[2].kind, TrayGateKind::Standard { mcp_bounded: true, .. }));
        match &items[4].kind {
            TrayGateKind::FolderGrant {
                suggested_path,
                display_path,
                default_access,
                sandbox_active_in_process,
                allow_option,
                deny_option,
                project_folder,
            } => {
                assert_eq!(suggested_path, "/srv/vol/archive");
                assert_eq!(display_path, "/srv/vol/archive");
                assert_eq!(*default_access, wire::perms::DiskAccess::READ);
                assert!(!sandbox_active_in_process);
                assert_eq!(allow_option.as_deref(), Some(wire::perms::FOLDER_GRANT_ALLOW_ID));
                assert_eq!(deny_option.as_deref(), Some("reject_once"));
                assert_eq!(project_folder, "/proj/a");
            }
            other => panic!("expected direct FolderGrant, got {other:?}"),
        }
    }

    #[test]
    fn folder_grant_prefers_restart_option_when_sandbox_active_in_process() {
        let mut g = make_gate("s-fg-sb", "tc-fg-sb", "ls /srv/vol/archive", 500, false, false, true);
        g.request.options.insert(
            0,
            PermissionOption::new(
                wire::perms::FOLDER_GRANT_SAVE_DENY_ID,
                "Save for next restart (deny now)",
                PermissionOptionKind::RejectOnce,
            ),
        );
        g.request.options.insert(
            0,
            PermissionOption::new(
                wire::perms::FOLDER_GRANT_RESTART_ID,
                "Save & restart",
                PermissionOptionKind::AllowOnce,
            ),
        );
        let fg = wire::perms::InlineFolderGrantInfo {
            suggested_path: "/srv/vol/archive/very/long/untruncated/subdir".into(),
            default_access: wire::perms::DiskAccess::READ_WRITE,
            sandbox_active_in_process: true,
        };
        g.request
            .meta
            .as_mut()
            .unwrap()
            .insert(wire::perms::FOLDER_GRANT_META.into(), serde_json::to_value(fg).unwrap());
        let kind = classify_gate(&g.request, "ls /srv/vol/archive", false, "/proj/demo").unwrap();
        match kind {
            TrayGateKind::FolderGrant {
                suggested_path,
                display_path,
                default_access,
                sandbox_active_in_process,
                allow_option,
                deny_option,
                project_folder,
            } => {
                assert_eq!(suggested_path, "/srv/vol/archive/very/long/untruncated/subdir");
                assert_eq!(display_path, "/srv/vol/archive/very/long/untruncated/subdir");
                assert_eq!(default_access, wire::perms::DiskAccess::READ_WRITE);
                assert!(sandbox_active_in_process);
                assert_eq!(allow_option.as_deref(), Some(wire::perms::FOLDER_GRANT_RESTART_ID));
                assert_eq!(deny_option.as_deref(), Some("reject_once"));
                assert_eq!(project_folder, "/proj/demo");
            }
            other => panic!("expected sandboxed FolderGrant, got {other:?}"),
        }
    }

    #[test]
    fn command_needs_sudo_handles_env_wrappers_and_pipelines() {
        assert!(command_needs_sudo("sudo systemctl restart foo"));
        assert!(command_needs_sudo("FOO=1 /usr/bin/sudo -n id"));
        assert!(command_needs_sudo("echo hi && env sudo reboot"));
        assert!(!command_needs_sudo("echo sudo is just text"));
        assert!(!command_needs_sudo("deploy/promote --detach test r1"));
    }

    #[test]
    fn lock_safe_jump_switches_to_existing_tab_or_splits_beside_locked_pane() {
        // Case 1: session already open in tab t2 -> switches active tab to t2 without touching locked p1.
        let mut ws1 = ws_two_tabs();
        let p = jump_to_session_in_workspace(&mut ws1, "s-bg-tab");
        assert_eq!(ws1.active, "t2");
        assert_eq!(p, "p2");
        assert_eq!(wsp::find(&ws1.tabs[0], "p1").flatten().as_deref(), Some("s-active"));
        assert!(wsp::locked(&ws1.tabs[0], "p1"));

        // Case 2: session NOT open anywhere while active tab's focused pane p1 is LOCKED -> splits beside p1!
        let mut ws2 = ws_two_tabs();
        let new_p = jump_to_session_in_workspace(&mut ws2, "s-not-in-any-pane");
        assert_eq!(ws2.active, "t1");
        assert_ne!(new_p, "p1");
        assert_eq!(wsp::find(&ws2.tabs[0], "p1").flatten().as_deref(), Some("s-active"));
        assert!(wsp::locked(&ws2.tabs[0], "p1"));
        assert_eq!(wsp::find(&ws2.tabs[0], &new_p).flatten().as_deref(), Some("s-not-in-any-pane"));
        assert_eq!(ws2.tabs[0].focused, new_p);
    }

    #[test]
    fn has_hidden_pending_approval_and_tray_filter_fail_closed_in_privacy_mode() {
        let ws = ws_two_tabs();
        let sessions = Sessions {
            sessions: vec![
                make_entry("s-pub", "Public", "codex", "/proj/pub"),
                make_entry("s-priv", "Private", "codex", "/proj/secret"),
            ],
        };
        let is_priv = |e: &SessionEntry| e.folder.path.contains("secret");
        let g_pub = make_gate("s-pub", "tc-pub", "ls", 100, false, false, false);
        let g_priv = make_gate("s-priv", "tc-priv", "cargo test", 200, false, false, false);
        let g_unknown = make_gate("s-missing", "tc-unk", "echo hi", 300, false, false, false);
        let g_hard = make_gate("s-priv", "tc-hard", "cat ~/.ssh/id_ed25519", 400, false, true, false);
        let g_host = make_gate("s-priv", "tc-he", "systemctl status foo", 500, true, false, false);
        let g_fg = make_gate("s-priv", "tc-fg", "read /srv/x", 600, false, false, true);

        // Privacy mode OFF -> always false.
        assert!(!has_hidden_pending_approval_with(&[g_priv.clone(), g_unknown.clone()], &sessions, false, is_priv));
        // Privacy mode ON, only visible gate -> false.
        assert!(!has_hidden_pending_approval_with(&[g_pub.clone()], &sessions, true, is_priv));
        // Privacy mode ON, HardBlock only -> false (HardBlock never surfaces).
        assert!(!has_hidden_pending_approval_with(&[g_hard.clone()], &sessions, true, is_priv));
        // Privacy mode ON, hidden standard / host_exec / folder_grant -> true.
        assert!(has_hidden_pending_approval_with(&[g_priv.clone()], &sessions, true, is_priv));
        assert!(has_hidden_pending_approval_with(&[g_host], &sessions, true, is_priv));
        assert!(has_hidden_pending_approval_with(&[g_fg], &sessions, true, is_priv));
        // Privacy mode ON, session missing from `sessions` -> fail-closed true!
        assert!(has_hidden_pending_approval_with(&[g_unknown.clone()], &sessions, true, is_priv));

        // Visible tray filter ALSO fails closed on both private AND unknown/missing sessions!
        let empty = HashSet::new();
        let visible = build_items_filtered_with(
            &[g_pub, g_priv, g_unknown],
            &ws,
            &sessions,
            &empty,
            None,
            true,
            is_priv,
            |_| false,
        );
        let vis_ids: Vec<&str> = visible.iter().map(|i| i.gate.session_id.0.as_ref()).collect();
        assert_eq!(vis_ids, vec!["s-pub"]);
    }

    #[test]
    fn project_first_badges_cross_project_prompts_without_everything_fallback() {
        let mut ws = ws_two_tabs();
        ws.tabs[0].project = Some("proj-alpha".into());
        ws.projects.push(Project {
            id: "proj-alpha".into(),
            name: "Alpha".into(),
            folders: vec!["/proj/a".into()],
            chats: vec!["s-active".into()],
            ..Default::default()
        });
        ws.projects[0].chats.push("s-bg-closed".into());
        let empty = HashSet::new();
        // Open tab of another project -> "Other project · Pioneer".
        assert_eq!(
            location_label_for_session_for(&ws, "s-bg-tab", &empty, true, |_| false),
            "Other project · Pioneer"
        );
        // Closed/background chat owned by another project -> "Other project · Pioneer".
        assert_eq!(
            location_label_for_session_for(&ws, "s-bg-closed", &empty, true, |_| false),
            "Other project · Pioneer"
        );
        // Zero visible tabs (empty workspace) does not panic and never emits "Everything".
        let empty_ws = Workspace { tabs: vec![], active: String::new(), projects: vec![], safe_share: false };
        assert_eq!(location_label_for_session_for(&empty_ws, "s-any", &empty, true, |_| false), "Background");
        assert_eq!(actively_viewed_session_in_focused_pane(&empty_ws, (1440.0, 900.0), &empty), None);
    }

    #[test]
    fn timer_and_subtitle_distinguish_server_deadline_vs_acp_shell_fallback_and_expire_at_zero() {
        let ws = ws_two_tabs();
        let sessions = Sessions {
            sessions: vec![
                make_entry("s-mcp-he", "Gateway HostExec", "claude", "/proj/a"),
                make_entry("s-acp-he", "ACP Shell Fallback", "claude", "/proj/a"),
                make_entry("s-ag-he", "Antigravity ACP", "antigravity", "/proj/a"),
            ],
        };
        let t0: u64 = 1_700_000_000_000;
        let mut g_server = make_gate("s-mcp-he", "tc-srv", "deploy/promote test r1", t0, true, false, false);
        g_server.request.meta.as_mut().unwrap().insert(wire::perms::TIMEOUT_SECS_META.into(), serde_json::Value::from(180u64));
        g_server.request.meta.as_mut().unwrap().insert(wire::perms::DEADLINE_MS_META.into(), serde_json::Value::from(t0 + 180_000));

        // ACP shell-fallback host_exec on claude (no server deadline stamped, not mcp_bounded).
        let g_acp = make_gate("s-acp-he", "tc-acp", "systemctl restart foo", t0, true, false, false);
        // ACP host_exec on antigravity (no server deadline stamped, but mcp_bounded).
        let g_ag = make_gate("s-ag-he", "tc-ag", "systemctl restart bar", t0, true, false, false);

        let items = build_tray_items_with(
            &[g_server, g_acp, g_ag],
            &ws,
            &sessions,
            (1440.0, 900.0),
            true,
            |id| id == "antigravity",
        );
        let find_item = |sid: &str| items.iter().find(|i| i.gate.session_id.0.as_ref() == sid).unwrap();

        // 1. Server-timed Gateway host_exec: exact countdown and hard "Expired" at deadline.
        let srv = find_item("s-mcp-he");
        assert_eq!(srv.timeout_secs, Some(180));
        assert_eq!(srv.deadline_ms, Some(t0 + 180_000));
        let ts_start = timer_for(srv, t0);
        assert_eq!(ts_start.text, "3:00 left");
        assert!(!ts_start.expired && ts_start.server_timed);
        let ts_last_ms = timer_for(srv, t0 + 179_500);
        assert_eq!(ts_last_ms.text, "0:01 left");
        assert!(!ts_last_ms.expired);
        let ts_exp = timer_for(srv, t0 + 180_000);
        assert_eq!(ts_exp.text, "Expired");
        assert!(ts_exp.expired && ts_exp.server_timed);
        assert_eq!(ts_exp.progress_pct, Some(0));
        assert_eq!(
            subtitle_for(srv, false).as_deref(),
            Some("Runs once outside OS sandbox · 3-min approval timeout")
        );

        // 2. ACP shell-fallback host_exec (non-mcp_bounded, no server deadline): honest count-up, NO fake 3-min timeout!
        let acp = find_item("s-acp-he");
        assert!(acp.deadline_ms.is_none());
        let ts_acp = timer_for(acp, t0 + 42_000);
        assert_eq!(ts_acp.text, "Waiting 0:42");
        assert!(!ts_acp.expired && !ts_acp.server_timed && ts_acp.progress_pct.is_none());
        let sub_acp = subtitle_for(acp, false).unwrap();
        assert_eq!(sub_acp, "Runs once outside OS sandbox · manual owner approval");
        assert!(!sub_acp.contains("3-min MCP timeout"));

        // 3. Antigravity (mcp_bounded, no server deadline): advisory countdown, never hard-expired.
        let ag = find_item("s-ag-he");
        let ts_ag = timer_for(ag, t0 + 10_000);
        assert_eq!(ts_ag.text, "Waiting 0:10 · ~2:50 left");
        assert!(!ts_ag.expired && !ts_ag.server_timed);
    }
}
