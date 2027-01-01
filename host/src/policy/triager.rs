//! Pluggable `RiskTriager` seam (`0.1.1` Guard Dog readiness).
//!
//! - `0.1.0` default: [`BoundaryTriager`] — deterministic, `<1ms`, zero LLM calls, enforcing
//!   `SessionAccessModel` boundaries, Smooth Project Default, honest inline Folder Exceptions,
//!   and the 5-category Manual-Approval Ceiling + Hard Block on kernel-excluded secret roots.
//! - `0.1.1` plug-in: `SupervisorTriager` (Allow Timer → Project Supervisor / Guard Dog) implements the
//!   exact same trait and returns [`TriageDecision::DeferToSupervisor`] without altering ACP routing,
//!   `permissions.json`, or UI card wire formats.

use std::path::{Path, PathBuf};
use std::time::Duration;

use wire::{
    AgentId, Scope,
    perms::{
        AnsweredBy, BreakGlassCategory, BreakGlassInfo, DiskAccess, InlineFolderGrantInfo,
        Permissions, READS_OUTSIDE_WORDS, Risk, RiskCard, RiskPiece, SandboxKind,
    },
};

use super::boundary::{ActionKind, ClassifiedAction, ServicePorts, chips_for_action_with_opts};

pub struct TriageContext<'a> {
    pub session_id: &'a str,
    pub agent_id: &'a AgentId,
    pub folder: &'a Path,
    pub projects: &'a [PathBuf],
    pub service_ports: &'a ServicePorts,
    pub sandbox: SandboxKind,
    /// True when the owner intentionally kept/turned OS file protection OFF for this session
    /// (as opposed to turning it ON on a host that lacks Landlock/bwrap).
    pub sandbox_intentionally_off: bool,
    /// True when OS file protection (Landlock) is actively locked on this running agent process.
    pub sandbox_active_in_process: bool,
    pub accept_all_enabled: bool,
    pub policy: &'a Permissions,
    pub action: &'a ClassifiedAction,
    /// When true (`perm-scratch-and-chips`), uses principled command rule chips (blocking bare 1-word chips on `SUBCOMMAND_PROGS`).
    pub improved_chips: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriageDecision {
    /// Allowed immediately without prompting the owner.
    Allow { by: AnsweredBy, note: Option<String> },
    /// Show the owner a permission card (with optional Break-Glass / HardBlock and/or Inline Folder Grant metadata).
    Prompt {
        card: RiskCard,
        break_glass: Option<BreakGlassInfo>,
        folder_grant: Option<InlineFolderGrantInfo>,
    },
    /// Hard refusal without prompting.
    Deny { reason: String },
    /// Future 0.1.1 seam: hand off to Allow Timer / Project Supervisor / Guard Dog with fallback.
    DeferToSupervisor { timeout: Duration, fallback: Box<TriageDecision> },
}

pub trait RiskTriager: Send + Sync {
    fn triage(&self, ctx: &TriageContext<'_>) -> TriageDecision;
}

/// Deterministic `0.1.0` default triager.
pub struct BoundaryTriager;

impl BoundaryTriager {
    fn saved_rule_allows(ctx: &TriageContext<'_>) -> Option<String> {
        let folder = ctx.folder.to_string_lossy();
        let rows = || ctx.policy.rows.iter().filter(|r| r.covers_context(ctx.agent_id, ctx.session_id, &folder));
        let hit = match &ctx.action.kind {
            ActionKind::ProjectRead => rows().find(|r| r.scope == Scope::SafeReads),
            ActionKind::OutsideRead { paths, .. } => rows().find(|r| match &r.scope {
                Scope::ReadFolder { folder } => paths.iter().all(|p| p.starts_with(folder)),
                _ => false,
            }),
            ActionKind::ProjectEdit => rows().find(|r| r.scope == Scope::Edits),
            ActionKind::BuiltInPioneerMcp { server, tool } | ActionKind::ExternalMcp { server, tool } => {
                rows().find(|r| match &r.scope {
                    Scope::McpTool { server: s, tool: t } => s == server && t == tool,
                    Scope::McpServer { server: s } => s == server,
                    _ => false,
                })
            }
            ActionKind::LocalWorkspaceCommand { command, norm }
            | ActionKind::ProjectWrite { command, norm }
            | ActionKind::ExternalCommand { command, norm, .. } => {
                let exact = crate::risk::exact_words(command);
                rows().find(|r| match &r.scope {
                    Scope::Prefix { words } => !words.is_empty() && norm == words,
                    Scope::Exact { command: c } => *c == exact,
                    Scope::Command { command: c } => crate::risk::exact_words(c) == exact || c.trim() == command.trim(),
                    _ => false,
                })
            }
            ActionKind::OutsideWrite { .. }
            | ActionKind::OutsideExec { .. }
            | ActionKind::HardBlock { .. }
            | ActionKind::BreakGlass { .. } => None,
        };
        hit.map(|r| wire::perms::rule_words(&r.scope))
    }
}

impl RiskTriager for BoundaryTriager {
    fn triage(&self, ctx: &TriageContext<'_>) -> TriageDecision {
        // 1a. Kernel-excluded secret root while Landlock is locked in-process: HARD NON-APPROVABLE BLOCK
        //     (zero fake `Allow` button; never bypassed by Accept all or rules).
        if let ActionKind::HardBlock { command_or_label, reason } = &ctx.action.kind {
            let info = BreakGlassInfo {
                category: BreakGlassCategory::Secrets,
                reason: reason.clone(),
                host_exec: false,
                hard_block: true,
            };
            let card = RiskCard {
                risk: Risk::Dangerous,
                reason: reason.clone(),
                pieces: vec![RiskPiece {
                    text: command_or_label.clone(),
                    risk: Risk::Dangerous,
                    reason: reason.clone(),
                    allowed_by: None,
                    chips: Vec::new(),
                    chosen: 0,
                    is_read_only: false,
                }],
                badge: Some("Blocked by OS file protection".into()),
            };
            return TriageDecision::Prompt { card, break_glass: Some(info), folder_grant: None };
        }

        // 1b. Manual-approval ceiling: NEVER auto-allowed (not by Accept all, Project Default, or saved rules).
        if let ActionKind::BreakGlass { command_or_label, info } = &ctx.action.kind {
            let card = RiskCard {
                risk: Risk::Dangerous,
                reason: format!("Manual approval required ({}): {}", info.category.title(), info.reason),
                pieces: vec![RiskPiece {
                    text: command_or_label.clone(),
                    risk: Risk::Dangerous,
                    reason: info.reason.clone(),
                    allowed_by: None,
                    chips: Vec::new(),
                    chosen: 0,
                    is_read_only: false,
                }],
                badge: Some("Manual approval required".into()),
            };
            return TriageDecision::Prompt { card, break_glass: Some(info.clone()), folder_grant: None };
        }

        // 2. Smooth Project Default: active whenever OS file protection is enforcing boundaries OR
        //    the owner explicitly turned OS file protection off (keeping ONE unified policy engine).
        let os_guarded = ctx.sandbox != SandboxKind::None;
        let project_default_active = os_guarded || ctx.sandbox_intentionally_off;
        match &ctx.action.kind {
            ActionKind::ProjectRead => {
                if project_default_active || ctx.policy.safe_reads_on() {
                    return TriageDecision::Allow {
                        by: if project_default_active { AnsweredBy::ProjectDefault } else { AnsweredBy::AlwaysAllow },
                        note: Some("non-sensitive read covered by session access model".into()),
                    };
                }
            }
            ActionKind::ProjectEdit if project_default_active => {
                return TriageDecision::Allow {
                    by: AnsweredBy::ProjectDefault,
                    note: Some("edit inside approved workspace folders".into()),
                };
            }
            ActionKind::BuiltInPioneerMcp { server, tool } => {
                // `pioneer / service_start` and `pioneer / service_restart` launch shell commands:
                // only auto-allow at the ACP layer when an OS sandbox backend is active (the Gateway
                // enforces Landlock + session folder validation inside `services_serve.rs` and fails
                // closed to manual approval on outside folders). When `SandboxKind::None`, require
                // explicit owner approval here as well (defense-in-depth).
                let is_service_exec = server == crate::services::tool::SERVER_NAME
                    && matches!(tool.as_str(), "service_start" | "service_restart");
                if !is_service_exec || os_guarded {
                    return TriageDecision::Allow {
                        by: AnsweredBy::ProjectDefault,
                        note: Some("built-in Pioneer / read-only Memory tool".into()),
                    };
                }
            }
            ActionKind::LocalWorkspaceCommand { .. } | ActionKind::ProjectWrite { .. } if os_guarded => {
                return TriageDecision::Allow {
                    by: AnsweredBy::ProjectDefault,
                    note: Some("local workspace command inside approved folders".into()),
                };
            }
            _ => {}
        }

        // 3. Accept-all in this chat (never reaches here for HardBlock or BreakGlass;
        //    when OS file protection IS locked in-process, outside-folder accesses still cannot succeed
        //    at the kernel level, so offer the honest inline folder-exception card instead of auto-allowing into EACCES!;
        //    and unsandboxed `pioneer/service_start` / `service_restart` never silently auto-allows).
        let unsandboxed_service_exec = !os_guarded
            && matches!(
                &ctx.action.kind,
                ActionKind::BuiltInPioneerMcp { server, tool }
                    if server == crate::services::tool::SERVER_NAME
                        && matches!(tool.as_str(), "service_start" | "service_restart")
            );
        let blocked_by_live_sandbox = ctx.sandbox_active_in_process
            && matches!(
                ctx.action.kind,
                ActionKind::OutsideRead { .. } | ActionKind::OutsideWrite { suggested_folder: Some(_), .. } | ActionKind::OutsideExec { .. }
            );
        if !blocked_by_live_sandbox && !unsandboxed_service_exec && ctx.accept_all_enabled && ctx.policy.accepting_all(ctx.session_id) {
            return TriageDecision::Allow { by: AnsweredBy::AcceptAll, note: None };
        }

        // 4. Saved Application Guard rules (`permissions.json`, scoped to Chat / Project / Global).
        if !blocked_by_live_sandbox && !unsandboxed_service_exec {
            if let Some(rule_label) = Self::saved_rule_allows(ctx) {
                return TriageDecision::Allow { by: AnsweredBy::AlwaysAllow, note: Some(rule_label) };
            }
        }

        // 5. Prompt the owner with accurate badges + honest inline Folder Exception metadata where applicable.
        let (risk, reason, badge, is_read_only, folder_grant) = match &ctx.action.kind {
            ActionKind::ProjectRead => (Risk::SafeRead, String::new(), None, true, None),
            ActionKind::OutsideRead { paths, suggested_folder } => (
                Risk::Changes,
                format!(
                    "reads {}, outside your approved folders",
                    paths.first().map(|p| p.display().to_string()).unwrap_or_default()
                ),
                Some(READS_OUTSIDE_WORDS.to_owned()),
                true,
                Some(InlineFolderGrantInfo {
                    suggested_path: suggested_folder.display().to_string(),
                    default_access: DiskAccess::READ,
                    sandbox_active_in_process: ctx.sandbox_active_in_process,
                }),
            ),
            ActionKind::OutsideWrite { suggested_folder, reason, .. } => (
                Risk::Changes,
                reason.clone(),
                None,
                false,
                suggested_folder.as_ref().map(|sf| InlineFolderGrantInfo {
                    suggested_path: sf.display().to_string(),
                    default_access: DiskAccess::READ_WRITE,
                    sandbox_active_in_process: ctx.sandbox_active_in_process,
                }),
            ),
            ActionKind::OutsideExec { path, suggested_folder } => (
                Risk::Changes,
                format!("executes {}, outside approved executable folders", path.display()),
                Some("Runs outside project".to_owned()),
                false,
                Some(InlineFolderGrantInfo {
                    suggested_path: suggested_folder.display().to_string(),
                    default_access: DiskAccess::READ_EXEC,
                    sandbox_active_in_process: ctx.sandbox_active_in_process,
                }),
            ),
            ActionKind::ProjectEdit => (Risk::Changes, "edits file in project (OS file protection unavailable)".into(), None, false, None),
            ActionKind::BuiltInPioneerMcp { tool, .. } => (
                Risk::Changes,
                format!("runs service command via {tool} (OS file protection unavailable)"),
                Some("Manual approval required".to_owned()),
                false,
                None,
            ),
            ActionKind::ExternalMcp { server, tool } => (Risk::Changes, format!("calls third-party MCP tool {server}/{tool}"), None, false, None),
            ActionKind::LocalWorkspaceCommand { .. } => (Risk::Changes, "runs local command (OS file protection unavailable)".into(), None, false, None),
            ActionKind::ProjectWrite { .. } => (Risk::Changes, "resets or cleans exclusive worktree (OS file protection unavailable)".into(), None, false, None),
            ActionKind::ExternalCommand { reason, .. } => (Risk::Changes, reason.clone(), None, false, None),
            ActionKind::HardBlock { .. } | ActionKind::BreakGlass { .. } => unreachable!(),
        };
        let chips = chips_for_action_with_opts(&ctx.action.kind, ctx.improved_chips);
        let card = RiskCard {
            risk,
            reason: reason.clone(),
            pieces: vec![RiskPiece {
                text: ctx.action.text.clone(),
                risk,
                reason,
                allowed_by: None,
                chips,
                chosen: 0,
                is_read_only,
            }],
            badge,
        };
        TriageDecision::Prompt { card, break_glass: None, folder_grant }
    }
}
