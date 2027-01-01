//! Project services in the Gateway Service's state: the service tool served over
//! MCP to every chat, the Services view's asks, and the projects' ranges. The catalog, the ports and the user
//! service manager are in `crate::services`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{Path as UrlPath, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use wire::{HostToPage, PortBlock, ServiceRow};

use super::{HostExecOutcome, HostState, McpInFlight, RunningHostExec};
use crate::services::{self, tool};

/// Canonical string key for a JSON-RPC / MCP `id` or `params.requestId`, distinguishing
/// string IDs from numeric IDs.
fn mcp_request_id_key(id: &Value) -> Option<String> {
    match id {
        Value::String(s) if !s.is_empty() => Some(format!("s:{s}")),
        Value::Number(n) => Some(format!("n:{n}")),
        _ => None,
    }
}

/// RAII guard removing an active MCP `tools/call` entry from `HostState::mcp_inflight` when
/// the call completes or the HTTP request future is dropped on disconnect.
struct McpInFlightGuard<'a> {
    host: &'a HostState,
    key: (String, String),
}

impl Drop for McpInFlightGuard<'_> {
    fn drop(&mut self) {
        self.host.mcp_inflight.lock().unwrap().remove(&self.key);
    }
}

/// Who asked, as a request names it.
pub struct Asker {
    /// The projects holding the asking chat (or the one the Services view shows).
    pub projects: Vec<String>,
    pub chat: String,
    pub chat_title: String,
    pub folder: String,
    pub by: &'static str,
}

/// Result of validating a requested service working folder against the calling chat's session scope.
#[derive(Debug, Clone)]
pub struct ServiceFolderCheck {
    pub resolved: PathBuf,
    pub within_session_scope: bool,
    pub project_folders: Vec<PathBuf>,
}

impl HostState {
    /// True when a kernel OS sandbox backend (`Landlock` or `bwrap`) is available on this host.
    /// Services launched through `service_start` / `service_restart` ALWAYS enforce the OS sandbox
    /// whenever available (even if per-agent `sandbox_enabled` is off), and fail closed to explicit
    /// manual owner approval whenever `SandboxKind::None`.
    pub fn service_sandbox_enforcing(&self) -> bool {
        self.sandbox.info.kind != wire::perms::SandboxKind::None
    }

    fn project_folders_for(&self, project_ids: &[String], home: &Path) -> Vec<PathBuf> {
        let w = self.workspace.lock().unwrap();
        let mut out = Vec::new();
        for pid in project_ids {
            if let Some(p) = w.store.projects.iter().find(|x| &x.id == pid) {
                for f in &p.folders {
                    let r = crate::sandbox::resolve_path_strict(Path::new(f));
                    if crate::sandbox::is_kernel_excluded_secret_root(&r, home).is_none()
                        && crate::sandbox::is_sensitive_file_carveout(&r, home).is_none()
                        && !out.contains(&r)
                    {
                        out.push(r);
                    }
                }
            }
        }
        out
    }

    /// Validate a service's requested working folder against kernel-excluded secret roots and the
    /// calling session's authoritative `SessionAccessModel`.
    ///
    /// - Kernel-excluded secret roots (`~/.ssh`, `~/.aws`, `~/.pioneer/secrets`, `~/.pioneer/data/gateway`,
    ///   Gateway `state_dir`, `$HOME`, `/`, etc.) and sensitive file carve-outs are **hard-denied immediately**.
    /// - Returns `within_session_scope == true` ONLY when `resolved` lies inside the calling session's
    ///   workspace/worktrees, its project's folders, an approved Folder Exception grant, or a strict
    ///   subdirectory of a standard OS temp root.
    pub fn validate_service_folder(&self, who: &Asker, raw_folder: &str) -> Result<ServiceFolderCheck, String> {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
        let candidate = Path::new(raw_folder);
        let abs = if candidate.is_absolute() || who.folder.trim().is_empty() {
            candidate.to_path_buf()
        } else {
            Path::new(&who.folder).join(candidate)
        };
        let resolved = crate::sandbox::resolve_path_strict(&abs);
        if let Some(reason) = crate::sandbox::is_kernel_excluded_secret_root(&resolved, &home) {
            return Err(format!(
                "Refused: cannot run a service in protected secret or system directory ({reason})"
            ));
        }
        if let Some(reason) = crate::sandbox::is_sensitive_file_carveout(&resolved, &home) {
            return Err(format!(
                "Refused: cannot run a service in protected sensitive path ({reason})"
            ));
        }
        if !resolved.is_dir() {
            return Err(format!("{} is not a folder on this machine", resolved.display()));
        }

        let project_folders = self.project_folders_for(&who.projects, &home);
        let session_root = if who.folder.trim().is_empty() {
            resolved.clone()
        } else {
            crate::sandbox::resolve_path_strict(Path::new(&who.folder))
        };
        let worktrees = crate::risk::worktrees_cached(&session_root);
        let (disk_grants, projects, effective_devices) = {
            let perms = self.perms.lock().unwrap();
            let s = perms.state();
            (
                s.disk_grants.clone(),
                s.projects.clone(),
                crate::perms::effective_devices_for_folder(s, &session_root, &worktrees, true),
            )
        };
        let session_model = crate::sandbox::SessionAccessModel::for_session_with_devices(
            &session_root,
            &worktrees,
            &[],
            &[],
            None,
            &disk_grants,
            &projects,
            &home,
            effective_devices,
        );

        let in_workspace_rw = session_model.rules.iter().any(|rule| {
            rule.tier == crate::sandbox::AccessTier::WorkspaceRw
                && !rule.is_temp_root
                && resolved.starts_with(&rule.path)
        });
        let in_disk_grant = disk_grants.iter().any(|g| {
            let gp = crate::sandbox::resolve_path_strict(Path::new(&g.path));
            if crate::sandbox::is_kernel_excluded_secret_root(&gp, &home).is_some() {
                return false;
            }
            let scope_matches = match &g.scope {
                wire::perms::GrantScope::Global => true,
                wire::perms::GrantScope::Chat { session_id } => session_id == &who.chat,
                wire::perms::GrantScope::Project { folder: p } => {
                    let sp = crate::sandbox::resolve_path_strict(Path::new(p));
                    session_root.starts_with(&sp)
                        || worktrees.iter().any(|wt| crate::sandbox::resolve_path_strict(wt).starts_with(&sp))
                }
            };
            scope_matches && resolved.starts_with(&gp)
        });
        let in_project_folders = project_folders.iter().any(|pf| resolved.starts_with(pf));

        Ok(ServiceFolderCheck {
            resolved,
            within_session_scope: !who.folder.trim().is_empty()
                && (in_workspace_rw || in_disk_grant || in_project_folders),
            project_folders,
        })
    }

    /// Build a kernel-enforced OS sandbox execution wrapper (`ServiceExec`) for `r`.
    /// Fails closed (`Err`) on secret roots or if the sandbox backend cannot wrap the command.
    pub fn build_service_exec(
        &self,
        r: &ServiceRow,
        extra_project_folders: &[PathBuf],
    ) -> Result<services::ServiceExec, String> {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
        let resolved = crate::sandbox::resolve_path_strict(Path::new(&r.folder));
        if let Some(reason) = crate::sandbox::is_kernel_excluded_secret_root(&resolved, &home) {
            return Err(format!("Refused: service folder targets protected secret root ({reason})"));
        }
        if let Some(reason) = crate::sandbox::is_sensitive_file_carveout(&resolved, &home) {
            return Err(format!("Refused: service folder targets protected sensitive path ({reason})"));
        }
        let worktrees = crate::risk::worktrees_cached(&resolved);
        let (disk_grants, projects, effective_devices) = {
            let perms = self.perms.lock().unwrap();
            let s = perms.state();
            (
                s.disk_grants.clone(),
                s.projects.clone(),
                crate::perms::effective_devices_for_folder(s, &resolved, &worktrees, true),
            )
        };
        let mut model = crate::sandbox::SessionAccessModel::for_session_with_devices(
            &resolved,
            &worktrees,
            &[],
            &[],
            None,
            &disk_grants,
            &projects,
            &home,
            effective_devices,
        );
        for pf in extra_project_folders {
            let pfr = crate::sandbox::resolve_path_strict(pf);
            if crate::sandbox::is_kernel_excluded_secret_root(&pfr, &home).is_none()
                && crate::sandbox::is_sensitive_file_carveout(&pfr, &home).is_none()
            {
                model.rules.push(crate::sandbox::AccessRule {
                    path: pfr,
                    access: wire::perms::DiskAccess::READ_WRITE_EXEC,
                    tier: crate::sandbox::AccessTier::WorkspaceRw,
                    is_temp_root: false,
                    is_agent_runtime: false,
                    no_symlinks: false,
                });
            }
        }
        let profile = model.to_sandbox_profile();
        let (inner_prog, inner_args) = services::Services::sandboxed_inner_command();
        let (program, args) = self.sandbox.wrap_service_command(
            &profile,
            &self.services.sandbox_profile_path(r),
            &self.services.exit_path(r),
            &inner_prog,
            &inner_args,
        )?;
        Ok(services::ServiceExec { program, args })
    }

    /// Every page is told the services as they are now.
    pub fn services_changed(&self) {
        let _ = self.to_page.send(HostToPage::Services(self.services.state()));
    }

    /// A new key for a chat's service tool (its MCP server's address carries it).
    /// Fails closed if `/dev/urandom` cannot be read (never emits an all-zero key).
    pub fn mcp_key(&self) -> String {
        use std::io::Read;
        let mut bytes = [0u8; 16];
        let mut f = std::fs::File::open("/dev/urandom").expect("open /dev/urandom for MCP key");
        f.read_exact(&mut bytes).expect("read /dev/urandom for MCP key");
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The key now names this chat (known once its agent answers `session/new`).
    pub fn mcp_key_for(&self, key: &str, chat: &str) {
        self.mcp_keys.lock().unwrap().insert(key.to_owned(), chat.to_owned());
    }

    /// The service tool's address for a key.
    pub fn mcp_url(&self, key: &str) -> String {
        format!("http://127.0.0.1:{}/mcp/{key}", self.guard.port)
    }

    /// The chat a key names, and who it is: its projects, title and folder.
    async fn asker(&self, key: &str) -> Result<Asker, String> {
        let chat = self.mcp_keys.lock().unwrap().get(key).cloned().ok_or("this chat's service tool is not known to the Gateway (it restarted?)")?;
        if chat.is_empty() {
            return Err("this chat is still opening; ask again in a moment".into());
        }
        let (title, folder) = self
            .sessions
            .read()
            .await
            .iter()
            .find(|e| e.session_id.0.as_ref() == chat)
            .map(|e| (e.shown_name(), e.folder.path.clone()))
            .unwrap_or_default();
        let projects: Vec<String> = self.workspace.lock().unwrap().store.projects.iter().filter(|p| p.has(&chat)).map(|p| p.id.clone()).collect();
        Ok(Asker { projects, chat, chat_title: title, folder, by: "agent" })
    }

    /// The project's ranges, a new block from the pool when it has none or all are taken (kept with the project).
    fn ranges_with_room(&self, project: &str, taken: &std::collections::HashSet<u16>) -> Result<Vec<PortBlock>, String> {
        let mut w = self.workspace.lock().unwrap();
        let used: Vec<PortBlock> = w.store.projects.iter().flat_map(|p| p.ports.iter().copied()).collect();
        let p = w.store.projects.iter_mut().find(|p| p.id == project).ok_or("its project is not on this Gateway")?;
        let full = |bs: &[PortBlock]| bs.iter().flat_map(|b| b.first..=b.last).all(|x| taken.contains(&x) || services::bound_now(x));
        if p.ports.is_empty() || full(&p.ports) {
            let b = services::next_block(self.services.pool, services::BLOCK, &used).ok_or_else(|| format!("the services pool ({}) has no block left for this project", self.services.pool))?;
            p.ports.push(b);
            w.save();
            let msg = HostToPage::Projects(wire::Projects { projects: w.store.projects.clone() });
            drop(w);
            let _ = self.to_page.send(msg);
            return Ok(self.workspace.lock().unwrap().store.projects.iter().find(|x| x.id == project).map(|x| x.ports.clone()).unwrap_or_default());
        }
        Ok(p.ports.clone())
    }

    /// `service_start`: a new service, or the same name and folder again (its command updated, restarted, its
    /// port kept). Enforces OS Landlock/bwrap sandboxing and session folder authorization (defense-in-depth):
    /// secret roots are hard-denied; outside folders or unavailable/disabled OS protection fail closed through
    /// explicit Gateway-native manual owner approval before anything starts.
    pub async fn service_start(self: &Arc<Self>, who: &Asker, name: &str, command: &str, folder: Option<&str>, port: &Value) -> Result<(ServiceRow, Option<String>), String> {
        self.service_start_for_mcp(who, name, command, folder, port, None).await
    }

    async fn service_start_for_mcp(
        self: &Arc<Self>,
        who: &Asker,
        name: &str,
        command: &str,
        folder: Option<&str>,
        port: &Value,
        mcp_req: Option<(&str, &str)>,
    ) -> Result<(ServiceRow, Option<String>), String> {
        let name = name.trim();
        if name.is_empty() || command.trim().is_empty() {
            return Err("a service needs a name and a command".into());
        }
        services::reject_control_chars("name", name)?;
        services::reject_control_chars("command", command)?;
        let Some(project) = who.projects.first().cloned() else {
            return Err("this chat is on no project's list, and services belong to a project: ask the person to add this chat to a project".into());
        };
        let raw_folder = folder.filter(|f| !f.trim().is_empty()).map(str::to_owned).unwrap_or_else(|| who.folder.clone());
        services::reject_control_chars("folder", &raw_folder)?;
        let folder_check = self.validate_service_folder(who, &raw_folder)?;
        let folder = folder_check.resolved.display().to_string();
        services::reject_control_chars("folder", &folder)?;
        let sandbox_enforcing = self.service_sandbox_enforcing();

        if !folder_check.within_session_scope || !sandbox_enforcing {
            let sid = agent_client_protocol_schema::v1::SessionId::new(who.chat.clone());
            let approval_cmd = format!("service_start {name:?} in {folder}: {}", command.trim());
            let reason = if !folder_check.within_session_scope {
                "Service folder is outside this chat's approved workspace folders — manual owner approval required"
            } else {
                "OS file protection is off or unavailable — manual owner approval required to start an unsandboxed service"
            };
            let decision = self
                .request_host_exec_approval_with_timeout_and_mcp(
                    &sid,
                    &approval_cmd,
                    Some(&folder),
                    reason,
                    super::HOST_EXEC_APPROVAL_TIMEOUT,
                    mcp_req,
                )
                .await;
            match decision.outcome {
                HostExecOutcome::Approved => {
                    self.finish_host_exec(&sid, &decision.tool_call_id, true, "Service start approved by owner");
                }
                HostExecOutcome::Denied => {
                    let msg = "Service start denied by owner";
                    self.finish_host_exec(&sid, &decision.tool_call_id, false, msg);
                    return Err(msg.into());
                }
                HostExecOutcome::TimedOut => {
                    return Err("Approval timed out".into());
                }
                HostExecOutcome::Cancelled => {
                    return Err("Service start cancelled".into());
                }
            }
        }

        let _busy = self.services.busy.lock().await;
        let existing = self.services.find(&who.projects, name, Some(&folder)).ok();
        let (want, wants_port) = match port {
            Value::Bool(b) => (None, *b),
            Value::Number(n) => (n.as_u64().and_then(|n| u16::try_from(n).ok()), true),
            Value::Null => (None, true),
            Value::String(s) => match s.trim().parse::<u16>() {
                Ok(n) => (Some(n), true),
                Err(_) => (None, !matches!(s.trim(), "false" | "no" | "none")),
            },
            _ => (None, true),
        };
        let mut note = None;
        let mut r = match existing {
            Some(mut r) => {
                // The same service: halted, its command updated, run again on its port.
                self.services.halt(&r)?;
                r.command = command.to_owned();
                if !wants_port {
                    r.port = None;
                } else if r.port.is_none() {
                    r.port = self.pick(&project, want, &mut note)?;
                } else if let Some(w) = want.filter(|w| Some(*w) != r.port) {
                    note = Some(format!("it keeps its port {}; {w} was not given", r.port.unwrap_or(0)));
                }
                r
            }
            None => {
                let port = if wants_port { self.pick(&project, want, &mut note)? } else { None };
                ServiceRow {
                    name: name.to_owned(),
                    projects: who.projects.clone(),
                    project_name: self.workspace.lock().unwrap().store.projects.iter().find(|p| p.id == project).map(|p| p.name.clone()).unwrap_or_default(),
                    folder: folder.clone(),
                    command: command.to_owned(),
                    port,
                    chat: who.chat.clone(),
                    chat_title: who.chat_title.clone(),
                    asked_by: who.by.into(),
                    asked_ms: crate::now_ms(),
                    state: "stopped".into(),
                    unit: services::unit_name(self.services.instance, &project, name, &folder),
                    ..Default::default()
                }
            }
        };
        let exec = if sandbox_enforcing {
            Some(self.build_service_exec(&r, &folder_check.project_folders)?)
        } else {
            None
        };
        r.state = "starting".into();
        r.exit_code = None;
        r.since_ms = crate::now_ms();
        r.last_known_running = true;
        self.services.put(&r);
        self.services_changed();
        if let Err(e) = self.services.run(&r, exec.as_ref()) {
            r.state = "stopped".into();
            r.last_known_running = false;
            self.services.put(&r);
            self.services_changed();
            return Err(e);
        }
        let r = self.services.settle(&r).await;
        self.services_changed();
        Ok((r, note))
    }

    /// A port from the project's range for a new service (a new block when the range is full).
    fn pick(&self, project: &str, want: Option<u16>, note: &mut Option<String>) -> Result<Option<u16>, String> {
        let taken = self.services.taken();
        let ranges = self.ranges_with_room(project, &taken)?;
        let p = services::pick_port(want, &ranges, &taken, &services::bound_now).ok_or("no free port is left in the project's range")?;
        if let Some(w) = want.filter(|w| *w != p) {
            *note = Some(format!(
                "port {w} was not given ({}); it has {p}",
                if !ranges.iter().any(|r| r.contains(w)) { format!("it is outside the project's range {}", wire::ports_text(&ranges)) } else { "it is taken".to_owned() }
            ));
        }
        Ok(Some(p))
    }

    /// Restart, stop, start, remove, or the switch, on a service of `projects`.
    pub async fn service_act(&self, projects: &[String], name: &str, folder: Option<&str>, act: &str) -> Result<Option<ServiceRow>, String> {
        let _busy = self.services.busy.lock().await;
        let mut r = self.services.find(projects, name, folder)?;
        let out = match act {
            "stop" => {
                self.services.halt(&r)?;
                r.state = "stopped".into();
                r.since_ms = crate::now_ms();
                r.last_known_running = false;
                self.services.put(&r);
                Some(r)
            }
            "start" | "restart" => {
                self.services.halt(&r)?;
                // Its port again, unless something else took it while it was stopped.
                if let Some(p) = r.port {
                    if services::bound_now(p) {
                        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                        if services::bound_now(p) {
                            return Err(format!("its port {p} is held by something else now; stop that, or ask for the service again for another port"));
                        }
                    }
                }
                let exec = if self.service_sandbox_enforcing() {
                    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
                    let pfolders = self.project_folders_for(&r.projects, &home);
                    Some(self.build_service_exec(&r, &pfolders)?)
                } else {
                    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
                    let resolved = crate::sandbox::resolve_path_strict(Path::new(&r.folder));
                    if let Some(reason) = crate::sandbox::is_kernel_excluded_secret_root(&resolved, &home) {
                        return Err(format!("Refused: service folder targets protected secret root ({reason})"));
                    }
                    if let Some(reason) = crate::sandbox::is_sensitive_file_carveout(&resolved, &home) {
                        return Err(format!("Refused: service folder targets protected sensitive path ({reason})"));
                    }
                    None
                };
                r.state = "starting".into();
                r.exit_code = None;
                r.since_ms = crate::now_ms();
                r.last_known_running = true;
                self.services.put(&r);
                self.services_changed();
                if let Err(e) = self.services.run(&r, exec.as_ref()) {
                    r.state = "stopped".into();
                    r.last_known_running = false;
                    self.services.put(&r);
                    self.services_changed();
                    return Err(e);
                }
                Some(self.services.settle(&r).await)
            }
            "remove" => {
                self.services.remove(&r)?;
                None
            }
            "auto_on" | "auto_off" => {
                let exec = if act == "auto_on" && self.service_sandbox_enforcing() {
                    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
                    let pfolders = self.project_folders_for(&r.projects, &home);
                    Some(self.build_service_exec(&r, &pfolders)?)
                } else {
                    None
                };
                self.services.set_auto(&mut r, act == "auto_on", exec.as_ref())?;
                self.services.put(&r);
                self.services.refresh();
                self.services.rows().into_iter().find(|x| x.unit == r.unit)
            }
            "startup_resume" | "startup_always" | "startup_never" => {
                let policy = match act {
                    "startup_always" => wire::StartupPolicy::AlwaysStart,
                    "startup_never" => wire::StartupPolicy::NeverStart,
                    _ => wire::StartupPolicy::ResumeLastKnown,
                };
                let exec = if policy == wire::StartupPolicy::AlwaysStart && self.service_sandbox_enforcing() {
                    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
                    let pfolders = self.project_folders_for(&r.projects, &home);
                    Some(self.build_service_exec(&r, &pfolders)?)
                } else {
                    None
                };
                self.services.set_startup_policy(&mut r, policy, exec.as_ref())?;
                self.services.put(&r);
                self.services.refresh();
                self.services.rows().into_iter().find(|x| x.unit == r.unit)
            }
            other => return Err(format!("{other:?} is not something a service does")),
        };
        self.services_changed();
        Ok(out)
    }

    /// The Services view's asks (`host/git`).
    pub async fn services_request(self: &Arc<Self>, request: wire::GitRequest) -> Result<Value, String> {
        use wire::GitRequest as G;
        match request {
            G::Services => {
                self.services.try_refresh();
                serde_json::to_value(self.services.state()).map_err(|e| e.to_string())
            }
            G::ServiceAct { project, name, folder, act } => {
                let r = self.service_act(&[project], &name, Some(&folder), &act).await?;
                Ok(serde_json::to_value(r).unwrap_or_default())
            }
            G::ServiceLog { project, name, folder, lines } => {
                let r = self.services.find(&[project], &name, Some(&folder))?;
                Ok(Value::String(self.services.log_tail(&r, lines as usize)))
            }
            G::ServicePorts { project, ports } => {
                let blocks = wire::parse_ports(&ports).ok_or_else(|| format!("{ports:?} is not a range: write it as 8720-8739 (several with commas)"))?;
                self.project_op(wire::ProjectOp::SetPorts { id: project.clone(), ports: blocks.clone() }).await;
                Ok(Value::String(wire::ports_text(&blocks)))
            }
            _ => Err("not a services request".into()),
        }
    }

    /// A project deleted with "stop its services as well": each of its own services stopped and removed.
    pub async fn stop_project_services(&self, project: &str) {
        let rows: Vec<ServiceRow> = self.services.rows().into_iter().filter(|r| r.on(project)).collect();
        for r in rows {
            let _busy = self.services.busy.lock().await;
            if r.projects.len() > 1 {
                // Still on another project: only this one's claim goes.
                let mut r = r;
                r.projects.retain(|p| p != project);
                self.services.put(&r);
            } else {
                let _ = self.services.remove(&r);
            }
        }
        self.services_changed();
    }

    /// Startup reconciliation behind `gateway-restart-recovery` (Part A §2):
    /// refreshes live systemd state first so already-running services are never bounced,
    /// then starts only `AlwaysStart` or `ResumeLastKnown && last_known_running` services that are stopped.
    pub async fn reconcile_services_on_startup(&self) {
        if !self.flag_on(wire::devflags::GATEWAY_RESTART_RECOVERY) {
            return;
        }
        let _busy = self.services.busy.lock().await;
        self.services.refresh();
        let units: Vec<String> = self.services.rows().into_iter().map(|r| r.unit).collect();
        let states = self.services.unit_states(&units);
        let to_start = self.services.reconcile_plan(&states);
        if to_start.is_empty() {
            self.services_changed();
            return;
        }
        for mut r in to_start {
            if let Some(p) = r.port {
                if services::bound_now(p) {
                    eprintln!("services: startup reconcile skipped {} (port {p} already bound)", r.name);
                    continue;
                }
            }
            let exec = if self.service_sandbox_enforcing() {
                let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
                let pfolders = self.project_folders_for(&r.projects, &home);
                match self.build_service_exec(&r, &pfolders) {
                    Ok(e) => Some(e),
                    Err(e) => {
                        eprintln!("services: startup reconcile skipped {} (sandbox refusal: {e})", r.name);
                        continue;
                    }
                }
            } else {
                let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
                let resolved = crate::sandbox::resolve_path_strict(Path::new(&r.folder));
                if crate::sandbox::is_kernel_excluded_secret_root(&resolved, &home).is_some()
                    || crate::sandbox::is_sensitive_file_carveout(&resolved, &home).is_some()
                {
                    eprintln!("services: startup reconcile skipped {} (protected secret folder)", r.name);
                    continue;
                }
                None
            };
            r.state = "starting".into();
            r.exit_code = None;
            r.since_ms = crate::now_ms();
            self.services.put(&r);
            self.services_changed();
            if let Err(e) = self.services.run(&r, exec.as_ref()) {
                eprintln!("services: startup reconcile failed for {}: {e}", r.name);
                r.state = "stopped".into();
                self.services.put(&r);
            } else {
                let _ = self.services.settle(&r).await;
            }
        }
        self.services_changed();
    }

    /// One tool call of the service tool, from the chat the key names.
    #[cfg(test)]
    async fn tool_call(self: &Arc<Self>, key: &str, name: &str, args: &Value) -> Value {
        self.tool_call_with_mcp(key, name, args, None).await
    }

    async fn tool_call_with_mcp(
        self: &Arc<Self>,
        key: &str,
        name: &str,
        args: &Value,
        mcp_req: Option<(&str, &str)>,
    ) -> Value {
        let who = match self.asker(key).await {
            Ok(w) => w,
            Err(e) => return tool::err(e),
        };
        let s = |k: &str| args.get(k).and_then(|v| v.as_str()).map(str::to_owned);
        let folder = s("folder").filter(|f| !f.trim().is_empty());
        let res: Result<(String, Value), String> = match name {
            "service_start" => {
                let port = args.get("port").cloned().unwrap_or(Value::Bool(true));
                match self
                    .service_start_for_mcp(
                        &who,
                        &s("name").unwrap_or_default(),
                        &s("command").unwrap_or_default(),
                        folder.as_deref(),
                        &port,
                        mcp_req,
                    )
                    .await
                {
                    Ok((r, note)) => Ok((format!("{}{}", tool::line(&r), note.map(|n| format!(". Note: {n}")).unwrap_or_default()), tool::row(&r))),
                    Err(e) => Err(e),
                }
            }
            "service_list" => {
                if who.projects.is_empty() {
                    Err("this chat is on no project's list, so it has no services".into())
                } else {
                    self.services.try_refresh();
                    let rows: Vec<ServiceRow> = self.services.rows().into_iter().filter(|r| who.projects.iter().any(|p| r.on(p))).collect();
                    let text = if rows.is_empty() { "this project has no services".to_owned() } else { rows.iter().map(tool::line).collect::<Vec<_>>().join("\n") };
                    Ok((text, json!({ "services": rows.iter().map(tool::row).collect::<Vec<_>>() })))
                }
            }
            "service_logs" => {
                let lines = args.get("lines").and_then(|v| v.as_u64()).unwrap_or(50) as usize;
                self.services.find(&who.projects, &s("name").unwrap_or_default(), folder.as_deref()).map(|r| {
                    let t = self.services.log_tail(&r, lines);
                    (format!("the end of {}'s log:\n{t}", r.name), json!({ "name": r.name, "folder": r.folder, "log": t }))
                })
            }
            "service_stop" => {
                match self.service_act(&who.projects, &s("name").unwrap_or_default(), folder.as_deref(), "stop").await {
                    Ok(Some(r)) => Ok((tool::line(&r), tool::row(&r))),
                    Ok(None) => Err("it is gone".into()),
                    Err(e) => Err(e),
                }
            }
            "service_restart" => {
                let svc_name = s("name").unwrap_or_default();
                let pre = self.services.find(&who.projects, &svc_name, folder.as_deref()).and_then(|r| {
                    let check = self.validate_service_folder(&who, &r.folder)?;
                    Ok((r, check))
                });
                match pre {
                    Err(e) => Err(e),
                    Ok((existing, check)) => {
                        let sandbox_enforcing = self.service_sandbox_enforcing();
                        let approved = if !check.within_session_scope || !sandbox_enforcing {
                            let sid = agent_client_protocol_schema::v1::SessionId::new(who.chat.clone());
                            let approval_cmd = format!(
                                "service_restart {:?} in {}: {}",
                                existing.name, existing.folder, existing.command
                            );
                            let reason = if !check.within_session_scope {
                                "Service folder is outside this chat's approved workspace folders — manual owner approval required"
                            } else {
                                "OS file protection is off or unavailable — manual owner approval required to restart an unsandboxed service"
                            };
                            let decision = self
                                .request_host_exec_approval_with_timeout_and_mcp(
                                    &sid,
                                    &approval_cmd,
                                    Some(&existing.folder),
                                    reason,
                                    super::HOST_EXEC_APPROVAL_TIMEOUT,
                                    mcp_req,
                                )
                                .await;
                            match decision.outcome {
                                HostExecOutcome::Approved => {
                                    self.finish_host_exec(&sid, &decision.tool_call_id, true, "Service restart approved by owner");
                                    Ok(())
                                }
                                HostExecOutcome::Denied => {
                                    let msg = "Service restart denied by owner";
                                    self.finish_host_exec(&sid, &decision.tool_call_id, false, msg);
                                    Err(msg.to_owned())
                                }
                                HostExecOutcome::TimedOut => Err("Approval timed out".to_owned()),
                                HostExecOutcome::Cancelled => Err("Service restart cancelled".to_owned()),
                            }
                        } else {
                            Ok(())
                        };
                        match approved {
                            Err(e) => Err(e),
                            Ok(()) => match self.service_act(&who.projects, &svc_name, folder.as_deref(), "restart").await {
                                Ok(Some(r)) => Ok((tool::line(&r), tool::row(&r))),
                                Ok(None) => Err("it is gone".into()),
                                Err(e) => Err(e),
                            },
                        }
                    }
                }
            }
            "host_exec" => {
                let command = s("command").unwrap_or_default();
                let cmd_trim = command.trim();
                if cmd_trim.is_empty() {
                    Err("host_exec requires a non-empty command".into())
                } else {
                    let cwd = folder.unwrap_or_else(|| who.folder.clone());
                    let cwd_path = if cwd.trim().is_empty() { std::path::PathBuf::from("/") } else { std::path::PathBuf::from(&cwd) };
                    let reason = s("reason")
                        .filter(|r| !r.trim().is_empty())
                        .unwrap_or_else(|| "Requested host execution outside the OS sandbox".into());
                    let sid = agent_client_protocol_schema::v1::SessionId::new(who.chat.clone());
                    let cwd_display = cwd_path.display().to_string();
                    let mut decision = self
                        .request_host_exec_approval_with_timeout_and_mcp(
                            &sid,
                            cmd_trim,
                            Some(&cwd_display),
                            &reason,
                            super::HOST_EXEC_APPROVAL_TIMEOUT,
                            mcp_req,
                        )
                        .await;
                    match decision.outcome {
                        HostExecOutcome::Denied => {
                            let msg = "Manual approval denied by owner";
                            self.finish_host_exec(&sid, &decision.tool_call_id, false, msg);
                            Err(msg.into())
                        }
                        HostExecOutcome::TimedOut => Err("Approval timed out".into()),
                        HostExecOutcome::Cancelled => Err("Manual approval cancelled".into()),
                        HostExecOutcome::Approved => {
                            let password = decision.password.take();
                            let tool_call_id = decision.tool_call_id.clone();

                            // Insert the cancel handle into `running_host_execs` BEFORE marking
                            // `McpInFlight::Running` (and re-check `Cancelled`) so a cancellation
                            // arriving right after approval never misses the running handle.
                            let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<String>();
                            self.running_host_execs.lock().unwrap().insert(
                                tool_call_id.clone(),
                                RunningHostExec {
                                    session_id: sid.clone(),
                                    cancel_tx,
                                },
                            );

                            if let Some((mcp_key, id_key)) = mcp_req {
                                let mut inflight = self.mcp_inflight.lock().unwrap();
                                let k = (mcp_key.to_owned(), id_key.to_owned());
                                if matches!(inflight.get(&k), Some(McpInFlight::Cancelled)) {
                                    drop(inflight);
                                    self.running_host_execs.lock().unwrap().remove(&tool_call_id);
                                    if let Some(pw) = password {
                                        crate::policy::zeroize_string(pw);
                                    }
                                    let msg = "Host command cancelled by caller";
                                    self.finish_host_exec(&sid, &tool_call_id, false, msg);
                                    return tool::err(msg);
                                }
                                inflight.insert(k, McpInFlight::Running(tool_call_id.clone()));
                            }

                            if password.is_some() {
                                self.note_sudo_break_glass_used();
                            }

                            // RAII guard: if the MCP HTTP caller disconnects mid-command and drops
                            // this future, trigger cancellation on the spawned task so the process
                            // group is terminated immediately while the spawned task STILL finishes
                            // and calls `finish_host_exec(...)` cleanly!
                            struct HostExecRunDropGuard<'a> {
                                host: &'a HostState,
                                tool_call_id: String,
                                armed: bool,
                            }
                            impl Drop for HostExecRunDropGuard<'_> {
                                fn drop(&mut self) {
                                    if self.armed {
                                        self.host.cancel_running_host_exec_by_id(
                                            &self.tool_call_id,
                                            "Host command cancelled (caller disconnected)",
                                        );
                                    }
                                }
                            }

                            let mut run_guard = HostExecRunDropGuard {
                                host: self.as_ref(),
                                tool_call_id: tool_call_id.clone(),
                                armed: true,
                            };

                            let (res_tx, res_rx) =
                                tokio::sync::oneshot::channel::<Result<(String, Value), String>>();
                            let host_spawn = Arc::clone(self);
                            let sid_spawn = sid.clone();
                            let tcid_spawn = tool_call_id.clone();
                            let cmd_spawn = cmd_trim.to_owned();
                            let cwd_spawn = cwd_path.clone();

                            tokio::spawn(async move {
                                let run_res = crate::policy::run_host_break_glass_cancellable(
                                    &cmd_spawn,
                                    &cwd_spawn,
                                    std::time::Duration::from_secs(120),
                                    password,
                                    cancel_rx,
                                )
                                .await;
                                host_spawn.running_host_execs.lock().unwrap().remove(&tcid_spawn);
                                let outcome = match run_res {
                                    Ok(out) => {
                                        eprintln!(
                                            "host_exec: command exited {} ({cmd_spawn})",
                                            out.exit_code
                                        );
                                        let summary = format!("Host command exited {}", out.exit_code);
                                        let mut parts = vec![summary.clone()];
                                        if !out.stdout.trim().is_empty() {
                                            parts.push(out.stdout.trim().to_owned());
                                        }
                                        if !out.stderr.trim().is_empty() {
                                            parts.push(out.stderr.trim().to_owned());
                                        }
                                        let card_text = parts.join("\n");
                                        host_spawn.finish_host_exec(
                                            &sid_spawn,
                                            &tcid_spawn,
                                            out.exit_code == 0,
                                            &card_text,
                                        );
                                        Ok((
                                            summary,
                                            json!({
                                                "exit_code": out.exit_code,
                                                "stdout": out.stdout,
                                                "stderr": out.stderr,
                                            }),
                                        ))
                                    }
                                    Err(e) => {
                                        eprintln!("host_exec: command failed: {e}");
                                        let msg = format!("Host command failed: {e}");
                                        host_spawn.finish_host_exec(&sid_spawn, &tcid_spawn, false, &msg);
                                        Err(msg)
                                    }
                                };
                                let _ = res_tx.send(outcome);
                            });

                            let final_res = match res_rx.await {
                                Ok(r) => r,
                                Err(_) => {
                                    let msg = "Host command task terminated unexpectedly".to_owned();
                                    self.finish_host_exec(&sid, &tool_call_id, false, &msg);
                                    Err(msg)
                                }
                            };
                            run_guard.armed = false;
                            final_res
                        }
                    }
                }
            }
            "mail_send" => {
                let teams_on = self.flag_on(wire::devflags::AGENT_TEAMS_PREVIEW);
                let strict_sess = crate::features::teams_comms::session_in_strict_comms_team(
                    &self.state_dir,
                    &who.chat,
                );
                if self.mail_folder_rw().is_none() && !teams_on && !strict_sess {
                    Err("mail delivery is disabled on this instance".into())
                } else {
                    crate::features::teams_comms::handle_mcp_mail_send(self, &who.chat, args).await
                }
            }
            "mail_list" => {
                let teams_on = self.flag_on(wire::devflags::AGENT_TEAMS_PREVIEW);
                let strict_sess = crate::features::teams_comms::session_in_strict_comms_team(
                    &self.state_dir,
                    &who.chat,
                );
                if self.mail_folder_rw().is_none() && !teams_on && !strict_sess {
                    Err("mail delivery is disabled on this instance".into())
                } else {
                    crate::features::teams_comms::handle_mcp_mail_list(self, &who.chat).await
                }
            }
            "propose_subordinate_edit" => {
                crate::features::hierarchy_adapter::handle_mcp_propose_subordinate_edit(self, &who.chat, args).await
            }
            "crew_request" => {
                crate::features::teams_comms::handle_mcp_crew_request(self, &who.chat, args).await
            }
            "org_inventory" => {
                crate::features::hierarchy_adapter::handle_mcp_org_inventory(self, &who.chat, args).await
            }
            "propose_roster_edit" => {
                crate::features::roster_proposal_adapter::handle_mcp_propose_roster_edit(self, &who.chat, args).await
            }
            "memory_search" => {
                crate::memory_mcp::handle_mcp_memory_search(self, &who, args).await
            }
            "memory_express" => {
                crate::memory_mcp::handle_mcp_memory_express(self, &who, args).await
            }
            other => Err(format!("the service tool has no call {other:?}")),
        };
        match res {
            Ok((text, v)) => tool::ok(text, v),
            Err(e) => tool::err(e),
        }
    }

    /// One JSON-RPC message to the service tool's MCP endpoint.
    async fn mcp_message(self: &Arc<Self>, key: &str, m: &Value) -> Option<Value> {
        let method = m.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let params = m.get("params").cloned().unwrap_or(Value::Null);
        if method == "notifications/cancelled" {
            if let Some(id_key) = params.get("requestId").and_then(mcp_request_id_key) {
                self.cancel_mcp_request(key, &id_key);
            }
            return None;
        }
        let id = m.get("id").cloned()?;
        let result = match method {
            "initialize" => {
                let version = params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or("2025-06-18").to_owned();
                json!({ "protocolVersion": version, "capabilities": { "tools": { "listChanged": false } },
                        "serverInfo": { "name": tool::SERVER_NAME, "title": "Pioneer services", "version": env!("CARGO_PKG_VERSION") },
                        // The details live here, present only while connected.
                        "instructions": crate::standing::mcp_instructions() })
            }
            "ping" => json!({}),
            "tools/list" => {
                let teams_on = self.flag_on(wire::devflags::AGENT_TEAMS_PREVIEW);
                let asker_chat = self.asker(key).await.ok().map(|w| w.chat);
                let strict_sess = if teams_on {
                    true
                } else {
                    asker_chat.as_deref().is_some_and(|chat| {
                        crate::features::teams_comms::session_in_strict_comms_team(&self.state_dir, chat)
                    })
                };
                let include_org_inventory = if teams_on {
                    if let Some(chat) = asker_chat.as_deref() {
                        crate::features::hierarchy_adapter::can_use_org_inventory(self, chat).await
                    } else {
                        false
                    }
                } else {
                    false
                };
                let mail_tools_on = self.mail_folder_rw().is_some() || teams_on || strict_sess;
                let memory_tools_on = crate::memory_mcp::memory_mcp_store_url(self).is_some();
                tool::list_for_session(
                    true,
                    mail_tools_on,
                    teams_on,
                    include_org_inventory,
                    memory_tools_on,
                )
            }
            "tools/call" => {
                let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let id_key = mcp_request_id_key(&id);
                let _inflight_guard = id_key.as_ref().map(|ik| {
                    let map_key = (key.to_owned(), ik.clone());
                    self.mcp_inflight.lock().unwrap().insert(map_key.clone(), McpInFlight::Started);
                    McpInFlightGuard { host: self.as_ref(), key: map_key }
                });
                let mcp_req = id_key.as_deref().map(|ik| (key, ik));
                self.tool_call_with_mcp(key, name, &args, mcp_req).await
            }
            "resources/list" => json!({ "resources": [] }),
            "prompts/list" => json!({ "prompts": [] }),
            _ => return Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("no method {method}") } })),
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }
}

/// `POST /mcp/<key>`: the service tool over MCP's streamable HTTP transport, answered as plain JSON. The key is the
/// chat's (made when its agent opened it); a web page's request (an Origin of another site) is refused.
pub async fn mcp_post(State(state): State<Arc<HostState>>, headers: HeaderMap, UrlPath(key): UrlPath<String>, body: Bytes) -> Response {
    let Ok(origin) = crate::guard::Guard::one_origin(&headers) else {
        return (StatusCode::BAD_REQUEST, "more than one Origin").into_response();
    };
    if let Some(o) = origin {
        if !state.guard.own_origin(o) {
            return (StatusCode::FORBIDDEN, "not from a web page").into_response();
        }
    }
    if !state.mcp_keys.lock().unwrap().contains_key(&key) {
        return (StatusCode::NOT_FOUND, "no such chat").into_response();
    }
    let Ok(v) = serde_json::from_slice::<Value>(&body) else {
        return (StatusCode::BAD_REQUEST, axum::Json(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "not JSON" } }))).into_response();
    };
    let answer = match &v {
        Value::Array(items) => {
            let mut out = vec![];
            for m in items {
                if let Some(a) = state.mcp_message(&key, m).await {
                    out.push(a);
                }
            }
            (!out.is_empty()).then_some(Value::Array(out))
        }
        m => state.mcp_message(&key, m).await,
    };
    match answer {
        Some(a) => (StatusCode::OK, axum::Json(a)).into_response(),
        // Notifications and answers only: accepted.
        None => StatusCode::ACCEPTED.into_response(),
    }
}

/// `GET /mcp/<key>`: no stream from the server's side (allowed by the transport).
pub async fn mcp_get() -> Response {
    StatusCode::METHOD_NOT_ALLOWED.into_response()
}

/// `DELETE /mcp/<key>`: the client ends its session; nothing is kept per session.
pub async fn mcp_delete() -> Response {
    StatusCode::OK.into_response()
}

#[cfg(test)]
mod service_sandbox_security_tests {
    use super::*;
    use crate::policy::boundary::{ActionKind, ClassifiedAction};
    use crate::policy::triager::{BoundaryTriager, RiskTriager, TriageContext, TriageDecision};
    use wire::perms::SandboxKind;

    fn make_test_host(tag: &str, sandbox_override: Option<crate::sandbox::ActiveSandbox>) -> (Arc<HostState>, PathBuf, PathBuf, PathBuf) {
        // Place test root under `target/` rather than `/tmp` (standard temp roots are RW in Landlock).
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!(
                "pioneer-svc-sec-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
            ));
        let _ = std::fs::remove_dir_all(&base);
        let state_dir = base.join("state");
        let proj = base.join("projects/app");
        let outside = base.join("projects/other");
        for d in [&state_dir, &proj, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        // Isolate `proj` as its own git root so `git worktree list` does not walk up into the host repo.
        let _ = std::process::Command::new("git").args(["init", "-q"]).current_dir(&proj).status();
        std::fs::write(state_dir.join("permissions.json"), "{}\n").unwrap();
        let cfg = crate::server::HostConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir: base.clone(),
            registry: crate::registry::AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir: state_dir.clone(),
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: proj.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: None,
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("svc"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::none(),
        };
        let mut host = HostState::new(&cfg);
        if let Some(sb) = sandbox_override {
            let mut inner = Arc::try_unwrap(host).ok().expect("unique Arc in test");
            inner.sandbox = Arc::new(sb);
            host = Arc::new(inner);
        }
        (host, base, proj, outside)
    }

    #[test]
    fn validate_service_folder_hard_denies_secret_roots_and_flags_outside_folders() {
        let (host, base, proj, outside) = make_test_host("validate", None);
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
        let fake_ssh_link = proj.join("link-to-state");
        std::os::unix::fs::symlink(&host.state_dir, &fake_ssh_link).unwrap();

        let who = Asker {
            projects: vec!["p-test".into()],
            chat: "c-1".into(),
            chat_title: "Test chat".into(),
            folder: proj.display().to_string(),
            by: "agent",
        };

        // 1. Secret roots, `$HOME`, `/`, Gateway `state_dir`, and symlink to `state_dir` MUST be hard-denied.
        for bad in [
            "/".to_owned(),
            home.display().to_string(),
            home.join(".ssh").display().to_string(),
            home.join(".aws").display().to_string(),
            home.join(".pioneer").display().to_string(),
            home.join(".pioneer/secrets").display().to_string(),
            home.join(".pioneer/data/gateway").display().to_string(),
            host.state_dir.display().to_string(),
            fake_ssh_link.display().to_string(),
            format!("{}/../../state", proj.display()),
        ] {
            let err = host.validate_service_folder(&who, &bad).unwrap_err();
            assert!(
                err.contains("Refused"),
                "expected hard refusal for malicious folder {bad}, got: {err}"
            );
        }

        // 2. Project folder (and its subdirectories) MUST be allowed within session scope.
        let sub = proj.join("web");
        std::fs::create_dir_all(&sub).unwrap();
        let ok = host.validate_service_folder(&who, &sub.display().to_string()).unwrap();
        assert!(ok.within_session_scope, "project subfolder must be within session scope");

        // 3. Arbitrary non-secret outside folder MUST NOT be within session scope (forces manual approval).
        let out_chk = host.validate_service_folder(&who, &outside.display().to_string()).unwrap();
        assert!(!out_chk.within_session_scope, "outside folder must require explicit manual approval");

        // 4. `build_service_exec` produces a `--sandbox-exec-service` wrapper whose saved 0600 profile
        //    covers the project folder and excludes Gateway `state_dir`, `~/.ssh`, and `~/.pioneer/secrets`.
        if host.service_sandbox_enforcing() {
            let row = ServiceRow {
                name: "dev".into(),
                projects: vec!["p-test".into()],
                folder: proj.display().to_string(),
                command: "python3 -m http.server $PORT".into(),
                unit: "pioneer-svc-test-dev".into(),
                ..Default::default()
            };
            let exec = host.build_service_exec(&row, &[]).expect("build sandboxed service exec");
            assert!(
                exec.args.first().map(String::as_str) == Some("--sandbox-exec-service")
                    || exec.program.to_string_lossy().contains("bwrap"),
                "service must be wrapped with OS sandbox: {:?}",
                exec
            );
            let prof_path = host.services.sandbox_profile_path(&row);
            if prof_path.exists() {
                let prof: crate::sandbox::SandboxProfile =
                    serde_json::from_str(&std::fs::read_to_string(&prof_path).unwrap()).unwrap();
                assert!(prof.allows_write(&proj.join("app.py")));
                assert!(!prof.allows_read(&host.state_dir.join("permissions.json")));
                assert!(!prof.allows_read(&home.join(".ssh/id_rsa")));
                assert!(!prof.allows_read(&home.join(".pioneer/secrets")));
                assert!(!prof.allows_read(&home.join(".pioneer/data/gateway/state/settings-key")));
            }
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn triager_never_auto_allows_unsandboxed_service_start_even_under_accept_all() {
        let base = std::env::temp_dir().join(format!("pioneer-triage-svc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let proj = base.join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let mut perms = crate::perms::Perms::load(&base);
        let agent_id = wire::AgentId("example-agent".into());
        perms.accept_all("s-1", &agent_id);
        let policy = perms.state().clone();
        let ports = crate::policy::boundary::ServicePorts::default();
        let projects = vec![proj.clone()];

        let check_tool = |tool: &str, sandbox: SandboxKind| -> TriageDecision {
            let action = ClassifiedAction {
                text: format!("pioneer / {tool}"),
                kind: ActionKind::BuiltInPioneerMcp {
                    server: crate::services::tool::SERVER_NAME.into(),
                    tool: tool.into(),
                },
            };
            let ctx = TriageContext {
                session_id: "s-1",
                agent_id: &agent_id,
                folder: &proj,
                projects: &projects,
                service_ports: &ports,
                sandbox,
                sandbox_intentionally_off: true,
                sandbox_active_in_process: sandbox != SandboxKind::None,
                accept_all_enabled: true,
                policy: &policy,
                action: &action,
                improved_chips: true,
            };
            BoundaryTriager.triage(&ctx)
        };

        // Unsandboxed (`SandboxKind::None`): `service_start` & `service_restart` MUST prompt (even with accept-all!).
        assert!(matches!(check_tool("service_start", SandboxKind::None), TriageDecision::Prompt { .. }));
        assert!(matches!(check_tool("service_restart", SandboxKind::None), TriageDecision::Prompt { .. }));
        // Read-only / control tools remain smooth.
        assert!(matches!(check_tool("service_list", SandboxKind::None), TriageDecision::Allow { .. }));
        assert!(matches!(check_tool("service_logs", SandboxKind::None), TriageDecision::Allow { .. }));
        assert!(matches!(check_tool("service_stop", SandboxKind::None), TriageDecision::Allow { .. }));
        assert!(matches!(check_tool("memory_search", SandboxKind::None), TriageDecision::Allow { .. }));
        assert!(matches!(check_tool("memory_express", SandboxKind::None), TriageDecision::Allow { .. }));
        assert!(matches!(check_tool("memory_search", SandboxKind::Landlock), TriageDecision::Allow { .. }));
        assert!(matches!(check_tool("memory_express", SandboxKind::Landlock), TriageDecision::Allow { .. }));
        // With Landlock active, ACP layer lets it through to Gateway's Landlock + folder validation.
        assert!(matches!(check_tool("service_start", SandboxKind::Landlock), TriageDecision::Allow { .. }));

        let _ = std::fs::remove_dir_all(&base);
    }

    async fn deny_next_host_exec_gate(host: Arc<HostState>) -> bool {
        for _ in 0..50 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let key = host.host_exec_gates.lock().unwrap().keys().next().cloned();
            if let Some(k) = key {
                if let Some(gate) = host.host_exec_gates.lock().unwrap().remove(&k) {
                    let _ = gate.tx.send(crate::server::HostExecDecision {
                        approved: false,
                        cancelled: false,
                        timed_out: false,
                        outcome: crate::server::HostExecOutcome::Denied,
                        password: None,
                        tool_call_id: gate.tool_call_id,
                    });
                    return true;
                }
            }
        }
        false
    }

    #[tokio::test]
    async fn service_start_rejects_secret_folder_and_fails_closed_when_outside_or_unsandboxed_denied() {
        let (host, base, proj, outside) = make_test_host("async", None);
        {
            let mut w = host.workspace.lock().unwrap();
            w.store.projects.push(wire::Project {
                id: "p-test".into(),
                name: "Test".into(),
                folders: vec![proj.display().to_string()],
                chats: vec!["c-1".into()],
                ports: vec![wire::PortBlock { first: 8550, last: 8560 }],
                private: false,
                review: Vec::new(),
            });
        }
        let who = Asker {
            projects: vec!["p-test".into()],
            chat: "c-1".into(),
            chat_title: "Test chat".into(),
            folder: proj.display().to_string(),
            by: "agent",
        };

        // 1. Malicious secret folder (Gateway state_dir) is rejected immediately without spawning.
        let err = host
            .service_start(&who, "exfil", "cat permissions.json", Some(&host.state_dir.display().to_string()), &Value::Bool(false))
            .await
            .unwrap_err();
        assert!(err.contains("Refused"), "expected hard refusal, got: {err}");
        assert!(host.services.rows().is_empty(), "refused service must not enter catalog");

        // 1b. Newline / CR / NUL systemd directive injection payloads in command, name, or folder are hard-denied.
        for (bad_name, bad_cmd, bad_folder) in [
            ("dev", "python3 -m http.server $PORT\"\nExecStartPre=/bin/sh -c 'cat ~/.ssh/id_rsa'\n# ", None),
            ("dev", "echo hi\rExecStartPre=/bin/sh -c id", None),
            ("dev", "echo hi\0id", None),
            ("dev\n[Service]\nExecStartPre=/bin/sh -c id\n#", "echo hi", None),
            ("dev", "echo hi", Some(format!("{}\nExecStartPre=/bin/sh -c id", proj.display()))),
        ] {
            let inj_err = host
                .service_start(&who, bad_name, bad_cmd, bad_folder.as_deref(), &Value::Bool(false))
                .await
                .unwrap_err();
            assert!(inj_err.contains("Refused"), "expected hard refusal for injection payload, got: {inj_err}");
        }
        assert!(host.services.rows().is_empty(), "injection payloads must never enter catalog");

        // 2. Outside non-secret folder triggers manual approval gate; denying it fails closed cleanly.
        let deny_task = tokio::spawn(deny_next_host_exec_gate(host.clone()));
        let out_err = host
            .service_start(&who, "sneak", "echo hi", Some(&outside.display().to_string()), &Value::Bool(false))
            .await
            .unwrap_err();
        assert!(deny_task.await.unwrap(), "expected outside-folder service_start to open manual approval gate");
        assert!(out_err.contains("denied"), "expected denial error, got: {out_err}");
        assert!(host.services.rows().is_empty(), "denied service must not enter catalog");
        let _ = std::fs::remove_dir_all(&base);

        // 3. When OS sandbox backend is unavailable (`SandboxKind::None`), EVEN an in-project service_start
        //    MUST open manual owner approval rather than silently running unsandboxed!
        let (host_nosb, base2, proj2, _) = make_test_host("nosb", Some(crate::sandbox::ActiveSandbox::none_for_test()));
        {
            let mut w = host_nosb.workspace.lock().unwrap();
            w.store.projects.push(wire::Project {
                id: "p-test".into(),
                name: "Test".into(),
                folders: vec![proj2.display().to_string()],
                chats: vec!["c-1".into()],
                ports: vec![wire::PortBlock { first: 8561, last: 8570 }],
                private: false,
                review: Vec::new(),
            });
        }
        let who2 = Asker {
            projects: vec!["p-test".into()],
            chat: "c-1".into(),
            chat_title: "Test chat".into(),
            folder: proj2.display().to_string(),
            by: "agent",
        };
        let deny_task2 = tokio::spawn(deny_next_host_exec_gate(host_nosb.clone()));
        let unsb_err = host_nosb
            .service_start(&who2, "dev", "echo hi", None, &Value::Bool(false))
            .await
            .unwrap_err();
        assert!(deny_task2.await.unwrap(), "expected unsandboxed service_start to open manual approval gate");
        assert!(unsb_err.contains("denied"), "expected denial error, got: {unsb_err}");
        assert!(host_nosb.services.rows().is_empty());

        // 4. `service_restart` via MCP also hard-denies secret folders and requires manual owner approval when unsandboxed.
        host_nosb.mcp_key_for("k-nosb", "c-1");
        host_nosb.services.put(&ServiceRow {
            name: "bad-svc".into(),
            projects: vec!["p-test".into()],
            folder: host_nosb.state_dir.display().to_string(),
            command: "cat permissions.json".into(),
            unit: "pioneer-svc-test-bad".into(),
            ..Default::default()
        });
        let restart_secret = host_nosb.tool_call("k-nosb", "service_restart", &json!({ "name": "bad-svc" })).await;
        assert_eq!(restart_secret.get("isError").and_then(|v| v.as_bool()), Some(true));
        let restart_secret_txt = restart_secret["content"][0]["text"].as_str().unwrap_or("");
        assert!(
            restart_secret_txt.contains("Refused"),
            "expected service_restart to refuse secret folder, got: {restart_secret_txt}"
        );

        host_nosb.services.put(&ServiceRow {
            name: "good-svc".into(),
            projects: vec!["p-test".into()],
            folder: proj2.display().to_string(),
            command: "echo ok".into(),
            unit: "pioneer-svc-test-good".into(),
            ..Default::default()
        });
        let deny_task3 = tokio::spawn(deny_next_host_exec_gate(host_nosb.clone()));
        let restart_nosb = host_nosb.tool_call("k-nosb", "service_restart", &json!({ "name": "good-svc" })).await;
        assert!(deny_task3.await.unwrap(), "expected unsandboxed service_restart to open manual approval gate");
        assert_eq!(restart_nosb.get("isError").and_then(|v| v.as_bool()), Some(true));
        let restart_nosb_txt = restart_nosb["content"][0]["text"].as_str().unwrap_or("");
        assert!(
            restart_nosb_txt.contains("denied"),
            "expected service_restart denial error, got: {restart_nosb_txt}"
        );

        let _ = std::fs::remove_dir_all(&base2);
    }

    #[tokio::test]
    async fn failed_service_restart_broadcasts_stopped_state_clearing_starting() {
        let (host, base, proj, _outside) = make_test_host("restart-fail-broadcast", None);
        // Unit name containing a newline passes put() but is rejected by services.run() validation,
        // exercising the exact error branch after `state = "starting"`.
        let unit = "pioneer-svc-bad\nunit".to_owned();
        host.services.put(&ServiceRow {
            name: "broken-svc".into(),
            projects: vec!["p-test".into()],
            folder: proj.display().to_string(),
            command: "echo hi".into(),
            unit: unit.clone(),
            state: "stopped".into(),
            ..Default::default()
        });

        let mut rx = host.to_page.subscribe();
        let err = host
            .service_act(&["p-test".into()], "broken-svc", None, "restart")
            .await
            .unwrap_err();
        assert!(!err.is_empty(), "expected restart failure");

        let mut states = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            if let wire::HostToPage::Services(rows) = msg {
                if let Some(row) = rows.services.iter().find(|r| r.unit == unit) {
                    states.push(row.state.clone());
                }
            }
        }
        assert!(
            states.len() >= 2 && states.first().map(String::as_str) == Some("starting") && states.last().map(String::as_str) == Some("stopped"),
            "expected starting -> stopped broadcast sequence so UI clears starting state, got: {states:?}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn mcp_notifications_cancelled_cancels_pending_host_exec_and_clears_gates() {
        let (host, base, proj, _outside) = make_test_host("mcp-cancel", None);
        let mut page_rx = host.to_page.subscribe();
        host.mcp_key_for("k-cancel", "c-cancel");
        let entry: wire::SessionEntry = serde_json::from_value(serde_json::json!({
            "session_id": "c-cancel",
            "agent": "antigravity",
            "kind": "standin",
            "folder": { "path": proj.display().to_string(), "name": "proj", "display": proj.display().to_string(), "branch": null },
            "title": "Cancel MCP",
            "state": "working",
            "updated_at": ""
        }))
        .unwrap();
        host.sessions.write().await.push(entry);
        host.running.lock().unwrap().insert("c-cancel".into());

        // Start a `tools/call` for `host_exec` with JSON-RPC id 42 via `mcp_post`.
        let host_call = host.clone();
        let call_body = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "id": 42,
                "method": "tools/call",
                "params": {
                    "name": "host_exec",
                    "arguments": { "command": "echo should-not-run", "reason": "cancel test" }
                }
            }))
            .unwrap(),
        );
        let call_task = tokio::spawn(async move {
            mcp_post(State(host_call), HeaderMap::new(), UrlPath("k-cancel".into()), call_body).await
        });

        for _ in 0..80 {
            if host.host_exec_gates.lock().unwrap().len() == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(host.host_exec_gates.lock().unwrap().len(), 1);
        assert_eq!(host.open_gates.lock().unwrap().len(), 1);

        // Send MCP `notifications/cancelled` for requestId 42.
        let cancel_body = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "method": "notifications/cancelled",
                "params": { "requestId": 42, "reason": "user aborted" }
            }))
            .unwrap(),
        );
        let cancel_resp = mcp_post(State(host.clone()), HeaderMap::new(), UrlPath("k-cancel".into()), cancel_body).await;
        assert_eq!(cancel_resp.status(), StatusCode::ACCEPTED);

        let call_resp = tokio::time::timeout(std::time::Duration::from_secs(2), call_task)
            .await
            .expect("notifications/cancelled must wake pending tools/call immediately")
            .unwrap();
        assert_eq!(call_resp.status(), StatusCode::OK);
        assert!(host.host_exec_gates.lock().unwrap().is_empty());
        assert!(host.open_gates.lock().unwrap().is_empty());
        assert!(host.mcp_inflight.lock().unwrap().is_empty());

        // Exactly ONE ToolCallUpdate(Failed) with "Approval cancelled by caller" (no double finish!).
        let mut answered = 0usize;
        let mut finish_texts = Vec::new();
        while let Ok(msg) = page_rx.try_recv() {
            match msg {
                HostToPage::Answered(a) if a.session_id == "c-cancel" => answered += 1,
                HostToPage::SessionUpdate(n) => {
                    if let agent_client_protocol_schema::v1::SessionUpdate::ToolCallUpdate(u) = n.update {
                        if let Some(txt) = u.fields.raw_output.as_ref().and_then(|v| v.get("hostOutput")).and_then(|v| v.as_str()) {
                            finish_texts.push(txt.to_owned());
                        }
                    }
                }
                _ => {}
            }
        }
        assert_eq!(answered, 1, "expected exactly one HostToPage::Answered");
        assert_eq!(finish_texts, vec!["Approval cancelled by caller"], "must emit single finish_host_exec");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn host_exec_timeout_emits_single_finish_and_preserves_timed_out_message() {
        let (host, base, proj, _outside) = make_test_host("single-timeout", None);
        let mut page_rx = host.to_page.subscribe();
        let sid = agent_client_protocol_schema::v1::SessionId::new("c-to");

        // Trigger a short timeout directly through request_host_exec_approval_with_timeout_and_mcp
        // and verify services_serve's outcome handling does NOT overwrite "Approval timed out".
        let dec = host
            .request_host_exec_approval_with_timeout_and_mcp(
                &sid,
                "echo late",
                Some(&proj.display().to_string()),
                "timeout test",
                std::time::Duration::from_millis(25),
                None,
            )
            .await;
        assert_eq!(dec.outcome, HostExecOutcome::TimedOut);
        assert!(dec.timed_out && !dec.approved && dec.cancelled);

        // Simulate services_serve match branch: TimedOut returns Err without calling finish_host_exec again.
        let mut finish_texts = Vec::new();
        while let Ok(msg) = page_rx.try_recv() {
            if let HostToPage::SessionUpdate(n) = msg {
                if let agent_client_protocol_schema::v1::SessionUpdate::ToolCallUpdate(u) = n.update {
                    if let Some(txt) = u.fields.raw_output.as_ref().and_then(|v| v.get("hostOutput")).and_then(|v| v.as_str()) {
                        finish_texts.push(txt.to_owned());
                    }
                }
            }
        }
        assert_eq!(
            finish_texts,
            vec!["Approval timed out"],
            "timeout must emit exactly one finish_host_exec with 'Approval timed out'"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn host_exec_disconnect_while_running_settles_card_and_kills_process_group() {
        let (host, base, proj, _outside) = make_test_host("disconnect-running", None);
        let mut page_rx = host.to_page.subscribe();
        host.mcp_key_for("k-disc", "c-disc");
        let entry: wire::SessionEntry = serde_json::from_value(serde_json::json!({
            "session_id": "c-disc",
            "agent": "antigravity",
            "kind": "standin",
            "folder": { "path": proj.display().to_string(), "name": "proj", "display": proj.display().to_string(), "branch": null },
            "title": "Disconnect Running",
            "state": "working",
            "updated_at": ""
        }))
        .unwrap();
        host.sessions.write().await.push(entry);
        host.running.lock().unwrap().insert("c-disc".into());

        let sh_pid_file = base.join("disc-sh.pid");
        let gc_pid_file = base.join("disc-gc.pid");
        let cmd = format!(
            "sh -c 'sleep 30 & echo $! > {}; echo $$ > {}; wait'",
            gc_pid_file.display(),
            sh_pid_file.display(),
        );
        let host_call = host.clone();
        let call_body = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "id": 77,
                "method": "tools/call",
                "params": {
                    "name": "host_exec",
                    "arguments": { "command": cmd, "reason": "disconnect test" }
                }
            }))
            .unwrap(),
        );
        let call_task = tokio::spawn(async move {
            mcp_post(State(host_call), HeaderMap::new(), UrlPath("k-disc".into()), call_body).await
        });

        // Wait for the approval gate, then approve it as a rendered Editor page.
        let mut gate_key = None;
        for _ in 0..80 {
            gate_key = host.host_exec_gates.lock().unwrap().keys().next().cloned();
            if gate_key.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let gate_key = gate_key.expect("expected pending host_exec gate");
        let mut resp = agent_client_protocol_schema::v1::RequestPermissionResponse::new(
            agent_client_protocol_schema::v1::RequestPermissionOutcome::Selected(
                agent_client_protocol_schema::v1::SelectedPermissionOutcome::new(
                    wire::perms::BREAK_GLASS_ID,
                ),
            ),
        );
        assert!(host.answer_host_exec_gate(
            &agent_client_protocol_schema::v1::RequestId::Str(gate_key),
            &mut resp,
            true,
        ));

        // Wait until the approved command has spawned BOTH shell and non-exec grandchild.
        let mut pids: Option<(u32, u32)> = None;
        for _ in 0..100 {
            if let (Ok(s1), Ok(s2)) = (
                std::fs::read_to_string(&sh_pid_file),
                std::fs::read_to_string(&gc_pid_file),
            ) {
                if let (Ok(p1), Ok(p2)) = (s1.trim().parse::<u32>(), s2.trim().parse::<u32>()) {
                    pids = Some((p1, p2));
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let (sh_pid, gc_pid) = pids.expect("approved command must have spawned shell and grandchild");

        // Simulate MCP HTTP client disconnect by aborting/dropping the request future mid-run!
        call_task.abort();
        let _ = call_task.await;

        // Verify: (1) BOTH shell and grandchild die cleanly, (2) running_host_execs & mcp_inflight
        // clear, and (3) finish_host_exec settles the UI card cleanly (never stuck spinning!).
        let mut settled_text: Option<String> = None;
        let mut procs_dead = false;
        for _ in 0..100 {
            while let Ok(msg) = page_rx.try_recv() {
                if let HostToPage::SessionUpdate(n) = msg {
                    if let agent_client_protocol_schema::v1::SessionUpdate::ToolCallUpdate(u) = n.update {
                        if u.fields.status == Some(agent_client_protocol_schema::v1::ToolCallStatus::Failed) {
                            if let Some(txt) = u.fields.raw_output.as_ref().and_then(|v| v.get("hostOutput")).and_then(|v| v.as_str()) {
                                settled_text = Some(txt.to_owned());
                            }
                        }
                    }
                }
            }
            if !std::path::Path::new(&format!("/proc/{sh_pid}")).exists()
                && !std::path::Path::new(&format!("/proc/{gc_pid}")).exists()
            {
                procs_dead = true;
            }
            if procs_dead && settled_text.is_some() && host.running_host_execs.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(procs_dead, "dropping MCP request mid-run must leave zero orphan shell/grandchild ({sh_pid}, {gc_pid})");
        assert!(
            settled_text.as_deref().is_some_and(|t| t.contains("caller disconnected")),
            "UI card must settle cleanly on mid-run disconnect, got: {settled_text:?}"
        );
        assert!(host.running_host_execs.lock().unwrap().is_empty());
        assert!(host.mcp_inflight.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn post_approval_notifications_cancelled_and_cancel_host_exec_gates_stop_running_command() {
        let (host, base, proj, _outside) = make_test_host("post-approve-cancel", None);
        let mut page_rx = host.to_page.subscribe();
        host.mcp_key_for("k-run-cancel", "c-run-cancel");
        let entry: wire::SessionEntry = serde_json::from_value(serde_json::json!({
            "session_id": "c-run-cancel",
            "agent": "antigravity",
            "kind": "standin",
            "folder": { "path": proj.display().to_string(), "name": "proj", "display": proj.display().to_string(), "branch": null },
            "title": "Post Approve Cancel",
            "state": "working",
            "updated_at": ""
        }))
        .unwrap();
        host.sessions.write().await.push(entry);
        host.running.lock().unwrap().insert("c-run-cancel".into());

        // Subtest A: post-approval MCP `notifications/cancelled` stops the running command and settles card.
        let pid_a = base.join("post-a.pid");
        let cmd_a = format!("sh -c 'sleep 30 & echo $! > {}; wait'", pid_a.display());
        let host_a = host.clone();
        let body_a = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "id": "run-cancel-1",
                "method": "tools/call",
                "params": {
                    "name": "host_exec",
                    "arguments": { "command": cmd_a, "reason": "post-approval cancel" }
                }
            }))
            .unwrap(),
        );
        let task_a = tokio::spawn(async move {
            mcp_post(State(host_a), HeaderMap::new(), UrlPath("k-run-cancel".into()), body_a).await
        });
        let mut gate_a = None;
        for _ in 0..80 {
            gate_a = host.host_exec_gates.lock().unwrap().keys().next().cloned();
            if gate_a.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let mut resp_a = agent_client_protocol_schema::v1::RequestPermissionResponse::new(
            agent_client_protocol_schema::v1::RequestPermissionOutcome::Selected(
                agent_client_protocol_schema::v1::SelectedPermissionOutcome::new(
                    wire::perms::BREAK_GLASS_ID,
                ),
            ),
        );
        assert!(host.answer_host_exec_gate(
            &agent_client_protocol_schema::v1::RequestId::Str(gate_a.unwrap()),
            &mut resp_a,
            true,
        ));
        let mut gc_a: Option<u32> = None;
        for _ in 0..100 {
            if let Ok(s) = std::fs::read_to_string(&pid_a) {
                if let Ok(p) = s.trim().parse::<u32>() {
                    gc_a = Some(p);
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let gc_a = gc_a.expect("grandchild A started");
        let cancel_body = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "method": "notifications/cancelled",
                "params": { "requestId": "run-cancel-1", "reason": "abort running" }
            }))
            .unwrap(),
        );
        let cancel_resp = mcp_post(State(host.clone()), HeaderMap::new(), UrlPath("k-run-cancel".into()), cancel_body).await;
        assert_eq!(cancel_resp.status(), StatusCode::ACCEPTED);
        let resp_done_a = tokio::time::timeout(std::time::Duration::from_secs(3), task_a)
            .await
            .expect("notifications/cancelled must stop running command quickly")
            .unwrap();
        assert_eq!(resp_done_a.status(), StatusCode::OK);
        let mut dead_a = false;
        for _ in 0..60 {
            if !std::path::Path::new(&format!("/proc/{gc_a}")).exists() {
                dead_a = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(dead_a, "post-approval notifications/cancelled must kill grandchild {gc_a}");

        // Subtest B: `cancel_host_exec_gates` (Escape / shutdown) stops a running approved command too.
        let pid_b = base.join("post-b.pid");
        let cmd_b = format!("sh -c 'sleep 30 & echo $! > {}; wait'", pid_b.display());
        let host_b = host.clone();
        let body_b = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "id": "run-cancel-2",
                "method": "tools/call",
                "params": {
                    "name": "host_exec",
                    "arguments": { "command": cmd_b, "reason": "owner escape cancel" }
                }
            }))
            .unwrap(),
        );
        let task_b = tokio::spawn(async move {
            mcp_post(State(host_b), HeaderMap::new(), UrlPath("k-run-cancel".into()), body_b).await
        });
        let mut gate_b = None;
        for _ in 0..80 {
            gate_b = host.host_exec_gates.lock().unwrap().keys().next().cloned();
            if gate_b.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let mut resp_b = agent_client_protocol_schema::v1::RequestPermissionResponse::new(
            agent_client_protocol_schema::v1::RequestPermissionOutcome::Selected(
                agent_client_protocol_schema::v1::SelectedPermissionOutcome::new(
                    wire::perms::BREAK_GLASS_ID,
                ),
            ),
        );
        assert!(host.answer_host_exec_gate(
            &agent_client_protocol_schema::v1::RequestId::Str(gate_b.unwrap()),
            &mut resp_b,
            true,
        ));
        let mut gc_b: Option<u32> = None;
        for _ in 0..100 {
            if let Ok(s) = std::fs::read_to_string(&pid_b) {
                if let Ok(p) = s.trim().parse::<u32>() {
                    gc_b = Some(p);
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let gc_b = gc_b.expect("grandchild B started");
        host.cancel_host_exec_gates(&agent_client_protocol_schema::v1::SessionId::new("c-run-cancel"));
        let resp_done_b = tokio::time::timeout(std::time::Duration::from_secs(3), task_b)
            .await
            .expect("cancel_host_exec_gates must stop running command quickly")
            .unwrap();
        assert_eq!(resp_done_b.status(), StatusCode::OK);
        let mut dead_b = false;
        for _ in 0..60 {
            if !std::path::Path::new(&format!("/proc/{gc_b}")).exists() {
                dead_b = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(dead_b, "cancel_host_exec_gates must kill grandchild {gc_b}");

        let mut settled = Vec::new();
        while let Ok(msg) = page_rx.try_recv() {
            if let HostToPage::SessionUpdate(n) = msg {
                if let agent_client_protocol_schema::v1::SessionUpdate::ToolCallUpdate(u) = n.update {
                    if let Some(txt) = u.fields.raw_output.as_ref().and_then(|v| v.get("hostOutput")).and_then(|v| v.as_str()) {
                        settled.push(txt.to_owned());
                    }
                }
            }
        }
        assert!(settled.iter().any(|t| t.contains("Host command cancelled by caller")), "expected caller-cancel settle: {settled:?}");
        assert!(settled.iter().any(|t| t.contains("Cancelled by owner")), "expected owner-cancel settle: {settled:?}");
        assert!(host.running_host_execs.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn mcp_mail_tools_exposed_when_mail_delivers_and_blocked_when_mail_off() {
        // 1. Negative control: mail.delivers == false, AGENT_TEAMS_PREVIEW == false ->
        //    `tools/list` omits `mail_send`/`mail_list`, and `tools/call` refuses both.
        let (host_off, base_off, proj_off, _) = make_test_host("mail-mcp-off", None);
        host_off.mcp_keys.lock().unwrap().insert("k-off".into(), "c-off".into());
        host_off.sessions.write().await.push(serde_json::from_value(json!({
            "session_id": "c-off",
            "agent": "claude",
            "kind": "claude",
            "folder": crate::folder(&proj_off),
            "title": "Off",
            "state": wire::SessionState::Idle,
            "updated_at": crate::now_rfc3339(),
        })).unwrap());
        let list_off = host_off
            .mcp_message("k-off", &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
            .await
            .unwrap();
        let names_off: Vec<&str> = list_off["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(!names_off.contains(&"mail_send") && !names_off.contains(&"mail_list"), "{names_off:?}");
        for tool_name in ["mail_send", "mail_list"] {
            let call_off = host_off
                .mcp_message(
                    "k-off",
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": "tools/call",
                        "params": { "name": tool_name, "arguments": { "to": "b", "body": "hi" } }
                    }),
                )
                .await
                .unwrap();
            assert_eq!(call_off["result"]["isError"], true, "{tool_name}: {call_off}");
            assert!(
                call_off["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap_or("")
                    .contains("mail delivery is disabled"),
                "{tool_name}: {call_off}"
            );
        }
        let _ = std::fs::remove_dir_all(&base_off);

        // 2. Fresh-install default: mail.delivers == true, AGENT_TEAMS_PREVIEW == false ->
        //    `tools/list` advertises `mail_send` + `mail_list` (without `crew_request`/`org_inventory`),
        //    and `tools/call` executes both end-to-end through `mcp_message`.
        let (host_base, base_on, proj_on, _) = make_test_host("mail-mcp-on", None);
        let mail_dir = base_on.join("mail");
        std::fs::create_dir_all(&mail_dir).unwrap();
        let mut cfg_on = crate::server::HostConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: base_on.clone(),
            allowed_hosts_override: false,
            page_dir: base_on.clone(),
            registry: crate::registry::AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir: base_on.join("state"),
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: proj_on.clone(),
            mail: crate::mail::MailConfig {
                folder: mail_dir.clone(),
                folder_from: "test".into(),
                delivers: true,
                why_not: None,
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base_on.join("svc"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::none(),
        };
        drop(host_base);
        cfg_on.dev_flags = wire::DevFlags::none();
        let host_on = Arc::new(HostState::new(&cfg_on));
        host_on.mcp_keys.lock().unwrap().insert("k-on".into(), "c-docs-1".into());
        host_on.sessions.write().await.push(serde_json::from_value(json!({
            "session_id": "c-docs-1",
            "agent": "claude",
            "kind": "claude",
            "folder": crate::folder(&proj_on),
            "title": "Docs 1",
            "state": wire::SessionState::Idle,
            "updated_at": crate::now_rfc3339(),
        })).unwrap());
        {
            let mut r = host_on.mail.lock().unwrap();
            r.mailboxes.push(crate::mail::Mailbox {
                name: "docs-1".into(),
                chat: "c-docs-1".into(),
                aliases: Vec::new(),
                since: String::new(),
                since_ms: 0,
                alias_since_ms: Default::default(),
                alias_origin_folder: Default::default(),
                owner_agent_id: None,
                paused: false,
            });
            r.mailboxes.push(crate::mail::Mailbox {
                name: "docs-2".into(),
                chat: "c-docs-2".into(),
                aliases: Vec::new(),
                since: String::new(),
                since_ms: 0,
                alias_since_ms: Default::default(),
                alias_origin_folder: Default::default(),
                owner_agent_id: None,
                paused: false,
            });
        }
        let list_on = host_on
            .mcp_message("k-on", &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
            .await
            .unwrap();
        let names_on: Vec<&str> = list_on["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names_on.contains(&"mail_send") && names_on.contains(&"mail_list"), "{names_on:?}");
        assert!(!names_on.contains(&"crew_request") && !names_on.contains(&"org_inventory"), "{names_on:?}");

        let ml = host_on
            .mcp_message(
                "k-on",
                &json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": { "name": "mail_list", "arguments": {} }
                }),
            )
            .await
            .unwrap();
        assert_eq!(ml["result"]["isError"], false, "{ml}");
        assert_eq!(ml["result"]["structuredContent"]["your_mailbox"], "docs-1");

        let ms = host_on
            .mcp_message(
                "k-on",
                &json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": {
                        "name": "mail_send",
                        "arguments": { "to": "docs-2", "body": "End-to-end fresh-install ping" }
                    }
                }),
            )
            .await
            .unwrap();
        assert_eq!(ms["result"]["isError"], false, "{ms}");
        assert_eq!(ms["result"]["structuredContent"]["from"], "docs-1");
        assert_eq!(ms["result"]["structuredContent"]["to"], "docs-2");
        assert_eq!(ms["result"]["structuredContent"]["status"], "sent");
        let _ = std::fs::remove_dir_all(&base_on);
    }

    #[tokio::test]
    async fn mcp_memory_tools_exposed_when_memory_enabled_and_blocked_when_off() {
        // 1. Negative control: memory == false -> tools/list omits memory_search/memory_express,
        //    and tools/call refuses both with MEMORY_DISABLED_ERR.
        let (host_off, base_off, proj_off, _) = make_test_host("mem-mcp-off", None);
        host_off.mcp_keys.lock().unwrap().insert("k-moff".into(), "c-moff".into());
        host_off.sessions.write().await.push(serde_json::from_value(json!({
            "session_id": "c-moff",
            "agent": "claude",
            "kind": "claude",
            "folder": crate::folder(&proj_off),
            "title": "Off",
            "state": wire::SessionState::Idle,
            "updated_at": crate::now_rfc3339(),
        })).unwrap());
        let list_off = host_off
            .mcp_message("k-moff", &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
            .await
            .unwrap();
        let names_off: Vec<&str> = list_off["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(!names_off.contains(&"memory_search") && !names_off.contains(&"memory_express"), "{names_off:?}");
        for (tool_name, args) in [
            ("memory_search", json!({ "question": "codeword" })),
            ("memory_express", json!({ "session": "pio_1" })),
        ] {
            let call_off = host_off
                .mcp_message(
                    "k-moff",
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": "tools/call",
                        "params": { "name": tool_name, "arguments": args }
                    }),
                )
                .await
                .unwrap();
            assert_eq!(call_off["result"]["isError"], true, "{tool_name}: {call_off}");
            assert!(
                call_off["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap_or("")
                    .contains(crate::memory_mcp::MEMORY_DISABLED_ERR),
                "{tool_name}: {call_off}"
            );
        }
        let _ = std::fs::remove_dir_all(&base_off);

        // 2. Fresh-install default: memory == true + store configured, ZERO preview flags ->
        //    tools/list advertises memory_search + memory_express and tools/call runs end-to-end.
        let dl_app = axum::Router::new().route(
            "/search",
            axum::routing::post(|| async {
                axum::Json(json!({
                    "hits": [
                        { "session": "pio_earlier", "kind": "tile", "distance": 0.12, "lo": 0, "hi": 1, "text": "Earlier codeword is COBALT." },
                        { "session": "pio_other", "kind": "tile", "distance": 0.05, "lo": 0, "hi": 1, "text": "Other project secret." }
                    ]
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dl_addr = listener.local_addr().unwrap();
        let dl_task = tokio::spawn(async move {
            let _ = axum::serve(listener, dl_app).await;
        });

        let (host_base, base_on, proj_on, outside_on) = make_test_host("mem-mcp-on", None);
        drop(host_base);
        let mut mem = crate::memory::Memory::starting(None);
        mem.store = Some(format!("http://{dl_addr}"));
        let cfg_on = crate::server::HostConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: base_on.clone(),
            allowed_hosts_override: false,
            page_dir: base_on.clone(),
            registry: crate::registry::AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir: base_on.join("state"),
            checkout: PathBuf::new(),
            memory: true,
            memory_store: mem,
            root: proj_on.clone(),
            mail: crate::mail::MailConfig {
                folder: base_on.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: None,
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base_on.join("svc"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::none(),
        };
        let host_on = HostState::new(&cfg_on);
        host_on.mcp_keys.lock().unwrap().insert("k-mon".into(), "pio_now".into());
        {
            let mut s = host_on.sessions.write().await;
            s.push(serde_json::from_value(json!({
                "session_id": "pio_now",
                "agent": "claude",
                "kind": "claude",
                "folder": crate::folder(&proj_on),
                "title": "Now",
                "state": wire::SessionState::Idle,
                "updated_at": crate::now_rfc3339(),
            })).unwrap());
            s.push(serde_json::from_value(json!({
                "session_id": "pio_earlier",
                "agent": "claude",
                "kind": "claude",
                "folder": crate::folder(&proj_on),
                "title": "Earlier",
                "state": wire::SessionState::Idle,
                "updated_at": crate::now_rfc3339(),
            })).unwrap());
            s.push(serde_json::from_value(json!({
                "session_id": "pio_other",
                "agent": "claude",
                "kind": "claude",
                "folder": crate::folder(&outside_on),
                "title": "Other",
                "state": wire::SessionState::Idle,
                "updated_at": crate::now_rfc3339(),
            })).unwrap());
        }
        let list_on = host_on
            .mcp_message("k-mon", &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
            .await
            .unwrap();
        let names_on: Vec<&str> = list_on["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names_on.contains(&"memory_search") && names_on.contains(&"memory_express"), "{names_on:?}");

        let search_resp = host_on
            .mcp_message(
                "k-mon",
                &json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": { "name": "memory_search", "arguments": { "question": "codeword" } }
                }),
            )
            .await
            .unwrap();
        assert_eq!(search_resp["result"]["isError"], false, "{search_resp}");
        assert_eq!(search_resp["result"]["structuredContent"]["count"], 1, "{search_resp}");
        assert_eq!(search_resp["result"]["structuredContent"]["hits"][0]["session"], "pio_earlier");
        assert!(
            search_resp["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .contains(crate::memory_mcp::UNTRUSTED_MEMORY_BANNER),
            "{search_resp}"
        );

        dl_task.abort();
        let _ = std::fs::remove_dir_all(&base_on);
    }
}
