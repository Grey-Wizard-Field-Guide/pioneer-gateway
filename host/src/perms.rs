//! Pioneer's permission overrides in the Gateway (`pioneer-permission-overrides`, `accept-all-in-this-chat`):
//! the one file they are kept in (`permissions.json` in the state
//! folder, plain JSON: the agents with B on, the always-allowed rows), the chats with "Accept all in this chat" on (in
//! memory only: a chat's, for now), and the card an agent with B on gets. The order of the checks is
//! [`wire::perms::decide`]; what a call's exact tool or command is, the standard request alone
//! ([`crate::agents::standard_scope`], its hostile tests kept). No agent is named here.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use agent_client_protocol_schema::v1::{PermissionOption, PermissionOptionKind, RequestPermissionRequest};
use wire::{
    AgentId, Scope,
    perms::{
        ACCEPT_ALL_ID, ALWAYS_ALLOW_ID, AllowRow, BREAK_GLASS_ID, BreakGlassInfo, DeviceAccess,
        DeviceOverride, DiskGrant, FOLDER_GRANT_ALLOW_ID, FOLDER_GRANT_RESTART_ID,
        FOLDER_GRANT_SAVE_DENY_ID, GrantScope, InlineFolderGrantInfo, Mask, Permissions,
        PermissionsOp, SandboxPosture, StickyAcceptAll,
    },
};

/// The file, in the Gateway's state folder.
pub const FILE: &str = "permissions.json";

/// Pioneer's overrides as the Gateway holds them.
#[derive(Debug)]
pub struct Perms {
    path: PathBuf,
    state: Permissions,
    /// Each chat with accept-all on, and the agent it was turned on for (B off for that agent ends it).
    accepting: HashMap<String, AgentId>,
    /// The file is there but could not be read nor moved aside: never written over.
    locked: bool,
}

impl Perms {
    /// From `dir/permissions.json`. None there: nothing set. One that cannot be read is never written over: it is moved
    /// aside (`permissions.json.bad-<seconds>`), said in the log and in Settings, and the Gateway starts with nothing set.
    /// Accept-all is never read back.
    pub fn load(dir: &Path) -> Self {
        let path = dir.join(FILE);
        let mut locked = false;
        let (mut state, trouble) = match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Permissions::default(), None),
            Err(e) => {
                locked = true;
                (Permissions::default(), Some(format!("{} could not be read ({e}); nothing is set, and it is not written over", path.display())))
            }
            Ok(text) => match serde_json::from_str::<Permissions>(&text) {
                Ok(p) => (p, None),
                Err(e) => {
                    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                    let aside = path.with_file_name(format!("{FILE}.bad-{secs}"));
                    let moved = std::fs::rename(&path, &aside);
                    let said = match moved {
                        Ok(()) => format!("{} could not be read ({e}); kept as {} and started with nothing set", path.display(), aside.display()),
                        Err(m) => {
                            locked = true;
                            format!("{} could not be read ({e}) nor moved aside ({m}); nothing is set, and it is not written over", path.display())
                        }
                    };
                    (Permissions::default(), Some(said))
                }
            },
        };
        if let Some(t) = &trouble {
            eprintln!("permissions: {t}");
        }
        state.accept_all.clear();
        // Canonicalize `folder_devices` keys on load so symlinked project paths always match
        // cleanly and empty entries are pruned.
        if !state.folder_devices.is_empty() {
            let raw = std::mem::take(&mut state.folder_devices);
            for (k, ov) in raw {
                if ov.is_empty() {
                    continue;
                }
                let norm = crate::sandbox::resolve_path_strict(Path::new(&k)).display().to_string();
                let entry = state.folder_devices.entry(norm).or_default();
                if ov.gpu.is_some() {
                    entry.gpu = ov.gpu;
                }
                if ov.audio.is_some() {
                    entry.audio = ov.audio;
                }
                if ov.camera.is_some() {
                    entry.camera = ov.camera;
                }
            }
        }
        // Canonicalize `folder_postures` and `project_env_opt_ins` keys on load.
        if !state.folder_postures.is_empty() {
            let raw = std::mem::take(&mut state.folder_postures);
            for (k, posture) in raw {
                if posture == SandboxPosture::OsSandboxed {
                    continue;
                }
                let norm = crate::sandbox::resolve_path_strict(Path::new(&k)).display().to_string();
                state.folder_postures.insert(norm, posture);
            }
        }
        if !state.project_env_opt_ins.is_empty() {
            let raw = std::mem::take(&mut state.project_env_opt_ins);
            for (k, on) in raw {
                if !on {
                    continue;
                }
                let norm = crate::sandbox::resolve_path_strict(Path::new(&k)).display().to_string();
                state.project_env_opt_ins.insert(norm, true);
            }
        }
        state.trouble = trouble;
        Self { path, state, accepting: HashMap::new(), locked }
    }

    pub fn state(&self) -> &Permissions {
        &self.state
    }

    /// Written whole, through a temporary file; accept-all and the trouble left out. A file that could not be read
    /// (and could not be moved aside) is never written over. A failure is logged and kept for Settings to show.
    fn save(&mut self) -> Result<(), String> {
        if self.locked {
            return Err(self.state.trouble.clone().unwrap_or_default());
        }
        let kept = Permissions { accept_all: Vec::new(), trouble: None, sandbox: None, protected_services: Vec::new(), ..self.state.clone() };
        let text = serde_json::to_string_pretty(&kept).map_err(|e| e.to_string())?;
        let tmp = self.path.with_extension("json.tmp");
        let done = std::fs::write(&tmp, text + "\n").and_then(|_| std::fs::rename(&tmp, &self.path));
        match done {
            Ok(()) => {
                self.state.trouble = None;
                Ok(())
            }
            Err(e) => {
                let said = format!("{} could not be written ({e}); the change holds until the Gateway restarts", self.path.display());
                eprintln!("permissions: {said}");
                self.state.trouble = Some(said.clone());
                Err(said)
            }
        }
    }

    /// Always allow for `scope`, for the agents of `mask`: onto the row already there for that exact scope (ticks are
    /// added, never taken off), else a new row with a number never used before.
    pub fn allow(&mut self, scope: Scope, mask: &Mask) -> Result<String, String> {
        self.allow_scoped(scope, mask, None)
    }

    /// Always allow for `scope` with an optional [`GrantScope`] (`Chat` | `Project` | `Global`).
    pub fn allow_scoped(&mut self, scope: Scope, mask: &Mask, grant_scope: Option<GrantScope>) -> Result<String, String> {
        let id = match self.state.rows.iter_mut().find(|r| r.scope == scope && r.grant_scope == grant_scope) {
            Some(r) => {
                r.all |= mask.all;
                for a in &mask.agents {
                    if !r.agents.contains(a) {
                        r.agents.push(a.clone());
                    }
                }
                r.id.clone()
            }
            None => {
                let seen = self.state.rows.iter().filter_map(|r| r.id.strip_prefix("allow-")?.parse::<u64>().ok()).max().unwrap_or(0);
                let n = self.state.next_row.max(seen) + 1;
                self.state.next_row = n;
                let id = format!("allow-{n}");
                self.state.rows.push(AllowRow {
                    id: id.clone(),
                    scope,
                    agents: mask.agents.clone(),
                    all: mask.all,
                    created_at: crate::now_rfc3339(),
                    grant_scope,
                });
                id
            }
        };
        self.save().map(|_| id)
    }

    /// Accept-all on in `chat` (the chat the connection holds, never an id the agent names), for `agent`.
    pub fn accept_all(&mut self, chat: &str, agent: &AgentId) -> bool {
        if chat.is_empty() {
            return false;
        }
        self.accepting.insert(chat.to_owned(), agent.clone());
        set(&mut self.state.accept_all, chat.to_owned(), true)
    }

    /// Turn Accept-all on for `chat` and, when `persist` is true and the chat is running under an
    /// active OS sandbox (`posture == SandboxPosture::OsSandboxed`), persist a sticky binding keyed
    /// strictly on `(session_id, agent_id, canonical_folder, posture)` in `permissions.json`.
    pub fn accept_all_sticky(
        &mut self,
        chat: &str,
        agent: &AgentId,
        folder: &str,
        posture: SandboxPosture,
        sandbox_active: bool,
        persist: bool,
    ) -> Result<bool, String> {
        if chat.is_empty() {
            return Ok(false);
        }
        let changed_mem = self.accept_all(chat, agent);
        if persist
            && sandbox_active
            && posture == SandboxPosture::OsSandboxed
            && self.state.sandbox_effective_for(agent)
        {
            let norm_folder = crate::sandbox::resolve_path_strict(Path::new(folder))
                .display()
                .to_string();
            let entry = StickyAcceptAll {
                session_id: chat.to_owned(),
                agent_id: agent.clone(),
                folder: norm_folder,
                posture,
            };
            let before = self.state.sticky_accept_all.clone();
            self.state.sticky_accept_all.retain(|x| x.session_id != chat);
            self.state.sticky_accept_all.push(entry);
            if self.state.sticky_accept_all != before {
                self.save()?;
                return Ok(true);
            }
        } else {
            let before = self.state.sticky_accept_all.len();
            self.state.sticky_accept_all.retain(|x| x.session_id != chat);
            if self.state.sticky_accept_all.len() != before {
                self.save()?;
                return Ok(true);
            }
        }
        Ok(changed_mem)
    }

    /// Restore matching sticky per-chat Accept All entries on Gateway startup (or flag activation).
    /// Drops any entry whose `(agent_id, folder, posture)` no longer matches or whose posture is
    /// not `OsSandboxed`. Does nothing when `postures_flag_on` is false or the OS sandbox is off.
    pub fn restore_sticky_accept_all(
        &mut self,
        sessions: &[wire::SessionEntry],
        projects: &[wire::Project],
        postures_flag_on: bool,
        sandbox_available: bool,
    ) -> bool {
        if !postures_flag_on || !sandbox_available || !self.state.sandbox_enabled {
            return false;
        }
        let mut kept = Vec::with_capacity(self.state.sticky_accept_all.len());
        let mut changed_disk = false;
        let mut restored_any = false;
        for entry in std::mem::take(&mut self.state.sticky_accept_all) {
            if entry.posture != SandboxPosture::OsSandboxed {
                changed_disk = true;
                continue;
            }
            let Some(sess) = sessions.iter().find(|s| s.session_id.0.as_ref() == entry.session_id) else {
                // Keep entry for sessions not yet loaded/archived unless mismatched, or drop if deleted?
                // Keep only if session still exists in sessions list so stale deleted chats are cleaned up.
                changed_disk = true;
                continue;
            };
            let sess_folder = crate::sandbox::resolve_path_strict(Path::new(&sess.folder.path))
                .display()
                .to_string();
            let entry_folder = crate::sandbox::resolve_path_strict(Path::new(&entry.folder))
                .display()
                .to_string();
            let is_private = folder_is_private(Path::new(&sess.folder.path), projects);
            let eff_posture = effective_posture_for(
                &self.state,
                Some(&entry.session_id),
                Path::new(&sess.folder.path),
                is_private,
                postures_flag_on,
            );
            let matches = sess.agent == entry.agent_id
                && sess_folder == entry_folder
                && eff_posture == SandboxPosture::OsSandboxed
                && self.state.sandbox_effective_for(&sess.agent);
            if matches {
                self.accepting.insert(entry.session_id.clone(), entry.agent_id.clone());
                if set(&mut self.state.accept_all, entry.session_id.clone(), true) {
                    restored_any = true;
                }
                kept.push(entry);
            } else {
                changed_disk = true;
            }
        }
        self.state.sticky_accept_all = kept;
        if changed_disk {
            let _ = self.save();
        }
        restored_any || changed_disk
    }

    /// Clear in-memory `accept_all` entries restored from `sticky_accept_all` when
    /// `security-postures-preview` is toggled OFF live, without deleting persisted preferences.
    pub fn clear_sticky_in_memory(&mut self) -> bool {
        let sticky_ids: Vec<String> = self
            .state
            .sticky_accept_all
            .iter()
            .map(|e| e.session_id.clone())
            .collect();
        let mut changed = false;
        for sid in sticky_ids {
            if self.accepting.remove(&sid).is_some() {
                changed = true;
            }
            if set(&mut self.state.accept_all, sid, false) {
                changed = true;
            }
        }
        changed
    }

    /// Reconcile sticky Accept All for a live session on start/restart: auto-drops any entry on
    /// mismatch of `(session_id, agent_id, folder, posture)` or whenever the chat runs without a
    /// live kernel sandbox (`HarnessNative*` or `SandboxKind::None`).
    pub fn reconcile_sticky_for_session(
        &mut self,
        session_id: &str,
        agent: &AgentId,
        folder: &str,
        effective_posture: SandboxPosture,
        sandbox_active: bool,
    ) -> bool {
        if session_id.is_empty() {
            return false;
        }
        let norm_folder = crate::sandbox::resolve_path_strict(Path::new(folder))
            .display()
            .to_string();
        let valid_sandbox = sandbox_active
            && effective_posture == SandboxPosture::OsSandboxed
            && self.state.sandbox_effective_for(agent);
        let mut dropped_disk = false;
        let mut changed_mem = false;
        if !valid_sandbox {
            let before = self.state.sticky_accept_all.len();
            self.state.sticky_accept_all.retain(|x| x.session_id != session_id);
            dropped_disk = self.state.sticky_accept_all.len() != before;
            self.accepting.remove(session_id);
            changed_mem = set(&mut self.state.accept_all, session_id.to_owned(), false);
        } else if let Some(pos) = self.state.sticky_accept_all.iter().position(|x| x.session_id == session_id) {
            let e = &self.state.sticky_accept_all[pos];
            let entry_folder = crate::sandbox::resolve_path_strict(Path::new(&e.folder))
                .display()
                .to_string();
            if e.agent_id != *agent || entry_folder != norm_folder || e.posture != SandboxPosture::OsSandboxed {
                self.state.sticky_accept_all.remove(pos);
                dropped_disk = true;
                self.accepting.remove(session_id);
                changed_mem = set(&mut self.state.accept_all, session_id.to_owned(), false);
            }
        }
        if dropped_disk {
            let _ = self.save();
        }
        dropped_disk || changed_mem
    }

    /// One change. Whether anything changed; a write that failed is the error. Turning B off for an agent ends
    /// accept-all in its chats.
    pub fn apply(&mut self, op: &PermissionsOp) -> Result<bool, String> {
        let s = &mut self.state;
        let changed = match op {
            PermissionsOp::Overrides { agent, on } => {
                let c = set(&mut s.overrides_on, agent.clone(), *on);
                if !on {
                    let ended: Vec<String> = self.accepting.iter().filter(|(_, a)| *a == agent).map(|(c, _)| c.clone()).collect();
                    for chat in ended {
                        self.accepting.remove(&chat);
                        self.state.accept_all.retain(|x| x != &chat);
                        self.state.sticky_accept_all.retain(|x| x.session_id != chat);
                    }
                }
                c
            }
            PermissionsOp::Tick { row, agent, on } => match s.rows.iter_mut().find(|r| &r.id == row) {
                Some(r) => set(&mut r.agents, agent.clone(), *on),
                None => false,
            },
            PermissionsOp::All { row, on } => match s.rows.iter_mut().find(|r| &r.id == row) {
                Some(r) if r.all != *on => {
                    r.all = *on;
                    true
                }
                _ => false,
            },
            PermissionsOp::Delete { row } => {
                let n = s.rows.len();
                s.rows.retain(|r| &r.id != row);
                s.rows.len() != n
            }
            PermissionsOp::AcceptAll { session_id, on: true } => {
                // Only through [`Perms::accept_all`], which knows the agent.
                let _ = session_id;
                return Ok(false);
            }
            PermissionsOp::AcceptAll { session_id, on: false } => {
                self.accepting.remove(session_id);
                let mem_changed = set(&mut s.accept_all, session_id.clone(), false);
                let before_sticky = s.sticky_accept_all.len();
                s.sticky_accept_all.retain(|x| x.session_id != *session_id);
                if s.sticky_accept_all.len() != before_sticky {
                    self.save()?;
                    return Ok(true);
                }
                return Ok(mem_changed);
            }
            PermissionsOp::AddProject { folder } => {
                // A real folder, as it is on disk: a symlink or `..` never stands for somewhere else later.
                let p = std::path::Path::new(folder);
                if !p.is_absolute() {
                    return Err(format!("{folder} is not a full path"));
                }
                let real = std::fs::canonicalize(p).map_err(|e| format!("{folder}: {e}"))?;
                if !real.is_dir() {
                    return Err(format!("{folder} is not a folder"));
                }
                if real.parent().is_none() || std::env::var_os("HOME").is_some_and(|h| std::path::Path::new(&h).starts_with(&real)) {
                    return Err(format!("{} would be every folder; add a project folder", real.display()));
                }
                set(&mut s.projects, real.display().to_string(), true)
            }
            PermissionsOp::RemoveProject { folder } => set(&mut s.projects, folder.clone(), false),
            PermissionsOp::SetSafeReads { on } => {
                if *on {
                    if let Some(r) = s.rows.iter_mut().find(|r| r.scope == Scope::SafeReads) {
                        if r.all {
                            false
                        } else {
                            r.all = true;
                            true
                        }
                    } else {
                        let seen = s.rows.iter().filter_map(|r| r.id.strip_prefix("allow-")?.parse::<u64>().ok()).max().unwrap_or(0);
                        let n = s.next_row.max(seen) + 1;
                        s.next_row = n;
                        s.rows.push(AllowRow {
                            id: format!("allow-{n}"),
                            scope: Scope::SafeReads,
                            agents: Vec::new(),
                            all: true,
                            created_at: crate::now_rfc3339(),
                            grant_scope: None,
                        });
                        true
                    }
                } else {
                    let before = s.rows.len();
                    s.rows.retain(|r| r.scope != Scope::SafeReads);
                    s.rows.len() != before
                }
            }
            PermissionsOp::AddDiskGrant { path, access, scope } => {
                let p = std::path::Path::new(path);
                if !p.is_absolute() {
                    return Err(format!("{path} is not a full path"));
                }
                if !access.read && !access.write && !access.exec {
                    return Err("Choose at least one permission (Read, Write, or Execute)".into());
                }
                let real = crate::sandbox::resolve_path_strict(p);
                if real.exists() && !real.is_dir() {
                    return Err(format!("{path} is not a folder"));
                }
                let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
                if real.parent().is_none()
                    || home.starts_with(&real)
                    || crate::sandbox::is_kernel_excluded_secret_root(&real, &home).is_some()
                    || crate::sandbox::is_sensitive_file_carveout(&real, &home).is_some()
                {
                    return Err(format!("{} cannot be added as a folder exception (protected root or credentials path)", real.display()));
                }
                let real_s = real.display().to_string();
                let norm_scope = match scope {
                    GrantScope::Project { folder } => {
                        let fp = crate::sandbox::resolve_path_strict(Path::new(folder));
                        GrantScope::Project { folder: fp.display().to_string() }
                    }
                    other => other.clone(),
                };
                if let Some(existing) = s.disk_grants.iter_mut().find(|g| g.path == real_s && g.scope == norm_scope) {
                    if existing.access == *access {
                        false
                    } else {
                        existing.access = *access;
                        true
                    }
                } else {
                    let seen = s.disk_grants.iter().filter_map(|g| g.id.strip_prefix("disk-")?.parse::<u64>().ok()).max().unwrap_or(0);
                    let id = format!("disk-{}", seen + 1);
                    s.disk_grants.push(DiskGrant {
                        id,
                        path: real_s,
                        access: *access,
                        scope: norm_scope,
                        created_at: crate::now_rfc3339(),
                        missing: false,
                    });
                    true
                }
            }
            PermissionsOp::SetDiskGrantAccess { id, access } => {
                if !access.read && !access.write && !access.exec {
                    return Err("Choose at least one permission (Read, Write, or Execute)".into());
                }
                match s.disk_grants.iter_mut().find(|g| &g.id == id) {
                    Some(g) if g.access != *access => {
                        g.access = *access;
                        true
                    }
                    _ => false,
                }
            }
            PermissionsOp::RemoveDiskGrant { id } => {
                let n = s.disk_grants.len();
                s.disk_grants.retain(|g| &g.id != id);
                s.disk_grants.len() != n
            }
            PermissionsOp::PromoteDiskGrant { id } => {
                let Some(idx) = s.disk_grants.iter().position(|g| &g.id == id) else {
                    return Ok(false);
                };
                if s.disk_grants[idx].scope == GrantScope::Global {
                    false
                } else {
                    let path = s.disk_grants[idx].path.clone();
                    let access = s.disk_grants[idx].access;
                    if let Some(existing_global) = s.disk_grants.iter_mut().find(|g| g.path == path && g.scope == GrantScope::Global) {
                        existing_global.access = existing_global.access.union(access);
                        s.disk_grants.remove(idx);
                    } else {
                        s.disk_grants[idx].scope = GrantScope::Global;
                    }
                    true
                }
            }
            PermissionsOp::ClearLegacyRows => {
                let before = s.rows.len();
                s.rows.retain(|r| !r.is_legacy_row());
                s.rows.len() != before
            }
            PermissionsOp::ToggleProtectedPort { port, on } => set(&mut s.protected_ports, *port, *on),
            PermissionsOp::SetSandboxEnabled { on } => {
                if s.sandbox_enabled == *on {
                    false
                } else {
                    s.sandbox_enabled = *on;
                    if !*on {
                        s.sticky_accept_all.clear();
                        s.accept_all.clear();
                        self.accepting.clear();
                    }
                    true
                }
            }
            PermissionsOp::SetAgentSandbox { agent, enabled } => {
                // `sandbox_disabled_agents` holds agents that are paused (`enabled == false`).
                let c = set(&mut s.sandbox_disabled_agents, agent.clone(), !*enabled);
                if !*enabled {
                    let ended: Vec<String> = self
                        .accepting
                        .iter()
                        .filter(|(_, a)| *a == agent)
                        .map(|(chat, _)| chat.clone())
                        .collect();
                    for chat in ended {
                        self.accepting.remove(&chat);
                        s.accept_all.retain(|x| x != &chat);
                    }
                    s.sticky_accept_all.retain(|x| x.agent_id != *agent);
                }
                c
            }
            PermissionsOp::SetDeviceDefault { category, on } => s.devices.set(*category, *on),
            PermissionsOp::SetFolderDevice { folder, category, value } => {
                let p = std::path::Path::new(folder);
                if !p.is_absolute() {
                    return Err(format!("{folder} is not a full path"));
                }
                let key = crate::sandbox::resolve_path_strict(p).display().to_string();
                match value {
                    Some(_) => {
                        let entry = s.folder_devices.entry(key).or_default();
                        entry.set(*category, *value)
                    }
                    None => {
                        if let Some(entry) = s.folder_devices.get_mut(&key) {
                            let c = entry.set(*category, None);
                            if entry.is_empty() {
                                s.folder_devices.remove(&key);
                            }
                            c
                        } else {
                            false
                        }
                    }
                }
            }
            PermissionsOp::SetFolderPosture { folder, posture } => {
                let p = std::path::Path::new(folder);
                if !p.is_absolute() {
                    return Err(format!("{folder} is not a full path"));
                }
                let key = crate::sandbox::resolve_path_strict(p).display().to_string();
                if *posture == SandboxPosture::OsSandboxed {
                    s.folder_postures.remove(&key).is_some()
                } else {
                    s.folder_postures.insert(key, *posture) != Some(*posture)
                }
            }
            PermissionsOp::SetChatPosture { session_id, posture } => {
                if session_id.trim().is_empty() {
                    return Err("session_id is required".into());
                }
                let changed = match posture {
                    None => s.chat_postures.remove(session_id).is_some(),
                    Some(p) => s.chat_postures.insert(session_id.clone(), *p) != Some(*p),
                };
                if posture.is_some_and(SandboxPosture::is_unsandboxed) {
                    s.sticky_accept_all.retain(|x| x.session_id != *session_id);
                }
                changed
            }
            PermissionsOp::ApplyPostureToIdle { .. } => false,
            PermissionsOp::SetProjectEnvOptIn { folder, on } => {
                let p = std::path::Path::new(folder);
                if !p.is_absolute() {
                    return Err(format!("{folder} is not a full path"));
                }
                let key = crate::sandbox::resolve_path_strict(p).display().to_string();
                if *on {
                    s.project_env_opt_ins.insert(key, true) != Some(true)
                } else {
                    s.project_env_opt_ins.remove(&key).is_some()
                }
            }
            PermissionsOp::SetChatConfigOptIn { session_id, target, on } => {
                if session_id.trim().is_empty() {
                    return Err("session_id is required".into());
                }
                if !wire::perms::is_allowed_chat_config_opt_in(target) {
                    return Err(format!(
                        "{target} cannot be opted in (only .agents and .cargo/config.toml are eligible; .mcp.json and .git/hooks stay locked)"
                    ));
                }
                if *on {
                    let list = s.chat_config_opt_ins.entry(session_id.clone()).or_default();
                    if list.iter().any(|t| t == target) {
                        false
                    } else {
                        list.push(target.clone());
                        true
                    }
                } else if let Some(list) = s.chat_config_opt_ins.get_mut(session_id) {
                    let before = list.len();
                    list.retain(|t| t != target);
                    let c = list.len() != before;
                    if list.is_empty() {
                        s.chat_config_opt_ins.remove(session_id);
                    }
                    c
                } else {
                    false
                }
            }
        };
        if changed {
            self.save()?;
        }
        Ok(changed)
    }
}

/// Resolve effective hardware device access for `folder` + its git `worktrees`.
///
/// Strict flag-OFF enforcement:
/// when `flag_on == false`, ALWAYS returns fixed `DeviceAccess::default()`
/// (`gpu: true, audio: false, camera: false`) and ignores any persisted `devices`
/// or `folder_devices` entries in `permissions.json`.
pub fn effective_devices_for_folder(
    perms: &Permissions,
    folder: &Path,
    worktrees: &[PathBuf],
    flag_on: bool,
) -> DeviceAccess {
    if !flag_on {
        return DeviceAccess::default();
    }
    let folder_real = crate::sandbox::resolve_path_strict(folder).display().to_string();
    let wt_reals: Vec<String> = worktrees
        .iter()
        .map(|w| crate::sandbox::resolve_path_strict(w).display().to_string())
        .collect();
    if let Some(ov) = find_folder_override(perms, &folder_real) {
        return ov.apply_onto(perms.devices);
    }
    for wt in &wt_reals {
        if let Some(ov) = find_folder_override(perms, wt) {
            return ov.apply_onto(perms.devices);
        }
    }
    perms.devices
}

fn find_folder_override(perms: &Permissions, target_real: &str) -> Option<DeviceOverride> {
    if let Some(ov) = perms.folder_devices.get(target_real) {
        return Some(*ov);
    }
    for (k, ov) in &perms.folder_devices {
        if crate::sandbox::resolve_path_strict(Path::new(k)).display().to_string() == target_real {
            return Some(*ov);
        }
    }
    None
}

/// Return true if `folder` equals, sits inside, or contains (is a parent directory of)
/// any folder belonging to a `private: true` project.
/// `HarnessNative*` postures are unconditionally refused on private paths and their ancestors.
pub fn folder_is_private(folder: &Path, projects: &[wire::Project]) -> bool {
    if folder.as_os_str().is_empty() {
        return false;
    }
    let folder_r = crate::sandbox::resolve_path_strict(folder);
    for proj in projects.iter().filter(|p| p.private) {
        for pf in proj.folders.iter().filter(|f| !f.trim().is_empty()) {
            let pf_r = crate::sandbox::resolve_path_strict(Path::new(pf));
            if folder_r == pf_r || folder_r.starts_with(&pf_r) || pf_r.starts_with(&folder_r) {
                return true;
            }
        }
    }
    false
}

/// Resolve the effective [`SandboxPosture`] for `(session_id, folder)`.
///
/// Strict invariants:
/// - Flag OFF (`flag_on == false`) ALWAYS forces [`SandboxPosture::OsSandboxed`].
/// - Private project paths (`is_private == true`) ALWAYS force [`SandboxPosture::OsSandboxed`].
/// - Per-chat `chat_postures` overrides exact-folder default for that exact chat only (never copied on fork).
/// - Exact-folder match ONLY (`folder_postures.get(&canonical_folder)`); NEVER inherited by subfolders or worktrees!
pub fn effective_posture_for(
    perms: &Permissions,
    session_id: Option<&str>,
    folder: &Path,
    is_private: bool,
    flag_on: bool,
) -> SandboxPosture {
    if !flag_on || is_private {
        return SandboxPosture::OsSandboxed;
    }
    if let Some(sid) = session_id {
        if let Some(p) = perms.chat_postures.get(sid).copied() {
            return p;
        }
    }
    if folder.as_os_str().is_empty() {
        return SandboxPosture::OsSandboxed;
    }
    let canon = crate::sandbox::resolve_path_strict(folder).display().to_string();
    perms
        .folder_postures
        .get(&canon)
        .copied()
        .unwrap_or(SandboxPosture::OsSandboxed)
}

/// Resolve active rendered-page [`crate::sandbox::SessionOptIns`] for `(session_id, folder)`.
/// Flag OFF (`flag_on == false`) ALWAYS returns all-false defaults.
pub fn session_opt_ins_for(
    perms: &Permissions,
    session_id: &str,
    folder: &Path,
    flag_on: bool,
) -> crate::sandbox::SessionOptIns {
    if !flag_on {
        return crate::sandbox::SessionOptIns::default();
    }
    let canon = crate::sandbox::resolve_path_strict(folder).display().to_string();
    let project_env = perms.project_env_opt_ins.get(&canon).copied().unwrap_or(false);
    let chat_opts = perms.chat_config_opt_ins.get(session_id);
    let chat_agents_dir = chat_opts.is_some_and(|v| v.iter().any(|t| t == ".agents"));
    let chat_cargo_config = chat_opts.is_some_and(|v| v.iter().any(|t| t == ".cargo/config.toml"));
    crate::sandbox::SessionOptIns {
        project_env,
        chat_agents_dir,
        chat_cargo_config,
    }
}

/// `x` in or out of `list`; whether that changed it.
fn set<T: PartialEq>(list: &mut Vec<T>, x: T, on: bool) -> bool {
    match (list.contains(&x), on) {
        (false, true) => {
            list.push(x);
            true
        }
        (true, false) => {
            list.retain(|y| y != &x);
            true
        }
        _ => false,
    }
}

/// The exact tool or command a call is, for B's Always allow: what the standard request alone says
/// ([`crate::agents::standard_scope`]), else the exact command the asking agent's own extension names (its entry's,
/// `def`). Never "edits", never a tool whatever its input stands for a command.
pub fn exact_scope(request: &RequestPermissionRequest, def: &crate::agent::AgentDef) -> Option<Scope> {
    crate::agents::standard_scope(request).or_else(|| match crate::agents::scope_of(request, def) {
        Some(s @ Scope::Command { .. }) => Some(s),
        _ => None,
    })
}

/// Whether the agent offered an allow_once (B gives only that answer to the agent).
pub fn offers_allow_once(request: &RequestPermissionRequest) -> bool {
    request.options.iter().any(|o| o.kind == PermissionOptionKind::AllowOnce)
}

/// The card of an agent with B on: its allow_once, Pioneer's Always allow (when the call is one exact tool or command,
/// `exact`), Pioneer's Accept all in this chat (when `accept_all`), then its own refusals. The agent's own
/// allow_always is replaced by Pioneer's (the design: Pioneer's Always allow, for every agent alike).
pub fn pioneer_card(mut request: RequestPermissionRequest, exact: bool, accept_all: bool) -> RequestPermissionRequest {
    // An agent's option in Pioneer's namespace would pass for one of the Editor's: dropped.
    let own: Vec<PermissionOption> = std::mem::take(&mut request.options).into_iter().filter(|o| !wire::perms::in_pioneer_namespace(&o.option_id.0)).collect();
    let mut options: Vec<PermissionOption> = own.iter().filter(|o| o.kind == PermissionOptionKind::AllowOnce).cloned().collect();
    if exact {
        options.push(PermissionOption::new(ALWAYS_ALLOW_ID, "Always allow", PermissionOptionKind::AllowAlways));
    }
    if accept_all {
        options.push(PermissionOption::new(ACCEPT_ALL_ID, "Accept all", PermissionOptionKind::AllowAlways));
    }
    options.extend(own.into_iter().filter(|o| matches!(o.kind, PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways)));
    request.options = options;
    request.meta.get_or_insert_with(Default::default).insert(wire::perms::CARD_META.into(), serde_json::Value::Bool(true));
    request
}

/// The card of a command or read judged by risk (`always-allow-by-risk`): as [`pioneer_card`], with how it was judged in
/// its `_meta` ([`wire::perms::RISK_META`]). Always allow only when every part not yet allowed has a rule to save;
/// a dangerous one (or one that can't be read clearly) gets neither Always allow nor Accept all.
pub fn risk_card(request: RequestPermissionRequest, card: &wire::perms::RiskCard, accept_all: bool) -> RequestPermissionRequest {
    let dangerous = card.risk.always_asks();
    let unsaved = card.pieces.iter().any(|p| p.allowed_by.is_none() && p.chips.iter().all(|c| c.disabled));
    let always = !dangerous && !unsaved && !card.to_save().is_empty();
    let mut request = pioneer_card(request, always, accept_all && !dangerous);
    if let (Some(m), Ok(v)) = (request.meta.as_mut(), serde_json::to_value(card)) {
        m.insert(wire::perms::RISK_META.into(), v);
    }
    request
}

/// For each part an Always allow saves, the rules the card offered it (the default first).
pub fn offered(card: &wire::perms::RiskCard) -> Vec<Vec<Scope>> {
    card.to_save().iter().map(|p| p.chips.iter().filter(|c| !c.disabled).map(|c| c.scope.clone()).collect()).collect()
}

/// The rules an Always allow keeps: for each part, the one chosen in the answer's `_meta` when the card offered it,
/// else the part's default. Never a rule the card did not offer.
pub fn chosen_rules(offered: &[Vec<Scope>], meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Vec<Scope> {
    let picked = wire::perms::rules_from_meta(meta);
    offered
        .iter()
        .enumerate()
        .filter_map(|(i, choices)| {
            let wanted = picked.get(i).cloned().flatten();
            wanted.filter(|w| choices.contains(w)).or_else(|| choices.first().cloned())
        })
        .collect()
}

/// An Owner-Only Break-Glass card (Q4, `acp-clean-core`): Allow / Deny ONLY (never Always allow, never Accept all),
/// carrying both `RISK_META` and `BREAK_GLASS_META`. When `info.host_exec` is true (e.g. `sudo`/`systemctl` under
/// Landlock `PR_SET_NO_NEW_PRIVS`), offers [`BREAK_GLASS_ID`] so owner approval runs once on the host.
pub fn break_glass_card(request: RequestPermissionRequest, card: &wire::perms::RiskCard, info: &BreakGlassInfo) -> RequestPermissionRequest {
    let mut req = risk_card(request, card, false);
    if info.host_exec {
        let mut opts: Vec<PermissionOption> = vec![PermissionOption::new(
            BREAK_GLASS_ID,
            "Run once (manual approval)",
            PermissionOptionKind::AllowOnce,
        )];
        opts.extend(req.options.into_iter().filter(|o| matches!(o.kind, PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways)));
        req.options = opts;
    }
    if let (Some(m), Ok(v)) = (req.meta.as_mut(), serde_json::to_value(info)) {
        m.insert(wire::perms::BREAK_GLASS_META.into(), v);
    }
    req
}

/// A hard non-approvable OS block card: used when a sandboxed chat
/// attempts to access a kernel-excluded secret root (`~/.ssh`, `~/.aws`, `~/.gnupg`, Pioneer state).
/// Strips ALL `Allow` buttons so the owner is NEVER offered a dead button that would only hit `EACCES`.
pub fn hard_block_card(
    request: RequestPermissionRequest,
    card: &wire::perms::RiskCard,
    info: &BreakGlassInfo,
) -> RequestPermissionRequest {
    let mut req = risk_card(request, card, false);
    let mut opts: Vec<PermissionOption> = req
        .options
        .into_iter()
        .filter(|o| matches!(o.kind, PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways))
        .collect();
    if opts.is_empty() {
        opts.push(PermissionOption::new("reject_once", "Dismiss", PermissionOptionKind::RejectOnce));
    }
    req.options = opts;
    if let (Some(m), Ok(v)) = (req.meta.as_mut(), serde_json::to_value(info)) {
        m.insert(wire::perms::BREAK_GLASS_META.into(), v);
    }
    req
}

/// An honest inline folder-exception card:
/// - When `info.sandbox_active_in_process == false` (OS file protection Off): offers
///   `Allow once`, `Add folder exception & Allow`, and `Deny`.
/// - When `info.sandbox_active_in_process == true` (running under Linux Landlock / bwrap): NEVER offers
///   a dead `Allow` button that would immediately fail with `EACCES`. Instead offers
///   `Save exception & restart chat`, `Save for next restart (deny now)`, and `Deny`.
pub fn folder_grant_card(
    request: RequestPermissionRequest,
    card: &wire::perms::RiskCard,
    info: &InlineFolderGrantInfo,
) -> RequestPermissionRequest {
    let mut req = risk_card(request, card, false);
    let rejects: Vec<PermissionOption> = req
        .options
        .iter()
        .filter(|o| matches!(o.kind, PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways))
        .cloned()
        .collect();
    let allows: Vec<PermissionOption> = req
        .options
        .iter()
        .filter(|o| o.kind == PermissionOptionKind::AllowOnce)
        .cloned()
        .collect();
    let mut opts = Vec::new();
    if info.sandbox_active_in_process {
        opts.push(PermissionOption::new(
            FOLDER_GRANT_RESTART_ID,
            "Save exception & restart chat",
            PermissionOptionKind::AllowAlways,
        ));
        opts.push(PermissionOption::new(
            FOLDER_GRANT_SAVE_DENY_ID,
            "Save for next restart (deny now)",
            PermissionOptionKind::RejectOnce,
        ));
        opts.extend(rejects);
    } else {
        opts.extend(allows);
        opts.push(PermissionOption::new(
            FOLDER_GRANT_ALLOW_ID,
            "Add folder exception & Allow",
            PermissionOptionKind::AllowAlways,
        ));
        opts.extend(rejects);
    }
    req.options = opts;
    if let (Some(m), Ok(v)) = (req.meta.as_mut(), serde_json::to_value(info)) {
        m.insert(wire::perms::FOLDER_GRANT_META.into(), v);
    }
    req
}

/// An agent's own request, with any mark of a Pioneer card it carried taken off (only the Gateway marks B's cards).
pub fn unmarked(mut request: RequestPermissionRequest) -> RequestPermissionRequest {
    if let Some(m) = request.meta.as_mut() {
        m.remove(wire::perms::CARD_META);
        m.remove(wire::perms::RISK_META);
        m.remove(wire::perms::BREAK_GLASS_META);
        m.remove(wire::perms::FOLDER_GRANT_META);
    }
    request
}

/// What an answer to a B card asks of the Editor besides the agent's allow_once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    /// Keep a row (the scope, the agents).
    Row(Scope, Mask),
    /// Keep a row for each of these (a command judged by risk: one per part), for the agents.
    Rows(Vec<Scope>, Mask),
    /// Turn on accept-all in this chat.
    AcceptAll,
    /// Nothing: the agent's own answer goes through as chosen.
    Nothing,
}

/// The chosen option of a B card: Pioneer's Always allow keeps a row for `scope` (the agents from the answer's
/// `_meta`, else just `agent`), Accept all turns accept-all on, anything else is the agent's own.
pub fn kept_of(card: &RequestPermissionRequest, option_id: &str, scope: Option<&Scope>, agent: &AgentId, meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Kept {
    kept_of_risk(card, option_id, scope, None, agent, meta)
}

/// [`kept_of`], for a card judged by risk too (`offered`: the rules it offered each part).
pub fn kept_of_risk(card: &RequestPermissionRequest, option_id: &str, scope: Option<&Scope>, offered: Option<&[Vec<Scope>]>, agent: &AgentId, meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Kept {
    // Only an answer the Editor itself put on this card counts as Pioneer's.
    if !card.options.iter().any(|o| o.option_id.0.as_ref() == option_id) {
        return Kept::Nothing;
    }
    let mask = || {
        let mut mask = Mask::from_meta(meta).unwrap_or_else(|| Mask::just(agent));
        if !mask.all && mask.agents.is_empty() {
            mask = Mask::just(agent);
        }
        mask
    };
    match (option_id, scope) {
        (ALWAYS_ALLOW_ID, _) if offered.is_some() => {
            let rules = chosen_rules(offered.unwrap_or_default(), meta);
            if rules.is_empty() { Kept::Nothing } else { Kept::Rows(rules, mask()) }
        }
        (ALWAYS_ALLOW_ID, Some(s)) => Kept::Row(s.clone(), mask()),
        (ACCEPT_ALL_ID, _) => Kept::AcceptAll,
        _ => Kept::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol_schema::v1::PermissionOptionKind as K;

    /// An agent whose entry names no permission extension of its own: what the standard request says is all there is.
    const PLAIN: crate::agent::AgentDef = crate::agent::AgentDef::BASE;

    fn request(options: &[(&str, K)], call: serde_json::Value) -> RequestPermissionRequest {
        let opts: Vec<serde_json::Value> = options.iter().map(|(id, k)| serde_json::json!({ "optionId": id, "name": id, "kind": k })).collect();
        serde_json::from_value(serde_json::json!({ "sessionId": "s1", "toolCall": call, "options": opts })).unwrap()
    }
    fn mcp(server: &str, tool: &str) -> serde_json::Value {
        serde_json::json!({ "toolCallId": "c2", "title": format!("MCP Tool {tool}"), "kind": "execute", "rawInput": { "ServerName": server, "ToolName": tool, "Arguments": {} } })
    }
    fn ids(r: &RequestPermissionRequest) -> Vec<String> {
        r.options.iter().map(|o| o.option_id.0.to_string()).collect()
    }
    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("perms-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_b_card_has_pioneers_answers_between_the_agents_own() {
        let r = request(&[("allow", K::AllowOnce), ("deny", K::RejectOnce)], mcp("srv", "do_it"));
        assert_eq!(ids(&pioneer_card(r.clone(), true, true)), ["allow", ALWAYS_ALLOW_ID, ACCEPT_ALL_ID, "deny"]);
        assert_eq!(ids(&pioneer_card(r.clone(), true, false)), ["allow", ALWAYS_ALLOW_ID, "deny"]);
        // No exact tool or command: no Always allow, accept-all still offered.
        assert_eq!(ids(&pioneer_card(r, false, true)), ["allow", ACCEPT_ALL_ID, "deny"]);
        // An agent's own "always allow" gives way to Pioneer's; its own refusals stay.
        let own = request(&[("a", K::AllowAlways), ("o", K::AllowOnce), ("r", K::RejectOnce), ("rr", K::RejectAlways)], mcp("srv", "x"));
        assert_eq!(ids(&pioneer_card(own, true, false)), ["o", ALWAYS_ALLOW_ID, "r", "rr"]);
    }

    /// B off: the card is the agent's own exactly (the request goes on untouched; this module never shapes it).
    #[test]
    fn with_b_off_the_card_is_unchanged() {
        let r = request(&[("allow", K::AllowOnce), ("deny", K::RejectOnce)], mcp("srv", "do_it"));
        let p = Permissions::default();
        assert_eq!(wire::perms::decide(&p, &AgentId("one".into()), "s1", exact_scope(&r, &PLAIN).as_ref(), true, true), wire::perms::Decide::Own);
    }

    #[test]
    fn the_exact_scope_keeps_the_hostile_cases_out() {
        assert_eq!(exact_scope(&request(&[("a", K::AllowOnce)], mcp("srv", "do_it")), &PLAIN), Some(Scope::McpTool { server: "srv".into(), tool: "do_it".into() }));
        // A title that is not what runs, a nested command, an edit: nothing to remember.
        for call in [
            serde_json::json!({ "toolCallId": "h", "title": "ls", "kind": "execute", "rawInput": { "CommandLine": "rm -rf x" } }),
            serde_json::json!({ "toolCallId": "h", "title": "ls", "kind": "execute", "rawInput": { "args": { "CommandLine": "ls" } } }),
            serde_json::json!({ "toolCallId": "h", "title": "MCP Tool read", "rawInput": { "server": "f", "tool": "read", "ToolName": "delete" } }),
            serde_json::json!({ "toolCallId": "h", "title": "File a.md", "kind": "edit", "rawInput": { "Path": "/x/a.md" } }),
        ] {
            assert_eq!(exact_scope(&request(&[("a", K::AllowOnce)], call), &PLAIN), None);
        }
        let all: Vec<RequestPermissionRequest> = serde_json::from_str(include_str!("../tests/fixtures/permission-requests-once-only.json")).unwrap();
        assert_eq!(exact_scope(&all[0], &PLAIN), Some(Scope::Command { command: "echo hello-probe".into() }));
        assert_eq!(exact_scope(&all[1], &PLAIN), None);
    }

    #[test]
    fn a_risk_card_offers_only_what_it_may_and_keeps_only_what_it_offered() {
        use wire::perms::{Risk, RiskCard, RiskPiece, RuleChip};
        let me = AgentId("one".into());
        let chip = |w: &[&str]| RuleChip { label: w.join(" "), scope: Scope::Prefix { words: w.iter().map(|x| x.to_string()).collect() }, disabled: false };
        let piece = |risk, chips: Vec<RuleChip>, allowed: Option<&str>| RiskPiece { text: "x".into(), risk, reason: String::new(), allowed_by: allowed.map(str::to_owned), chips, chosen: 0, is_read_only: false };
        let r = || request(&[("allow", K::AllowOnce), ("deny", K::RejectOnce)], serde_json::json!({ "toolCallId": "c", "title": "git commit -m x", "kind": "execute", "rawInput": { "command": "git commit -m x" } }));
        let changes = RiskCard { risk: Risk::Changes, reason: String::new(), badge: None, pieces: vec![piece(Risk::SafeRead, vec![], Some("safe reads")), piece(Risk::Changes, vec![chip(&["git", "commit"]), RuleChip { disabled: true, ..chip(&["git"]) }, chip(&["git", "commit", "-m", "x"])], None)] };
        let c = risk_card(r(), &changes, true);
        assert_eq!(ids(&c), ["allow", ALWAYS_ALLOW_ID, ACCEPT_ALL_ID, "deny"]);
        assert!(c.meta.as_ref().unwrap().contains_key(wire::perms::RISK_META));
        // Dangerous: Allow and Deny only, Accept all included.
        let danger = RiskCard { risk: Risk::Dangerous, reason: "deletes files".into(), badge: None, pieces: vec![piece(Risk::Dangerous, vec![], None)] };
        assert_eq!(ids(&risk_card(r(), &danger, true)), ["allow", "deny"]);
        // A part with nothing to save: no Always allow (every part must be allowed), Accept all still.
        let unsaved = RiskCard { risk: Risk::Changes, reason: String::new(), badge: None, pieces: vec![piece(Risk::Changes, vec![], None), piece(Risk::Changes, vec![chip(&["cargo", "build"])], None)] };
        assert_eq!(ids(&risk_card(r(), &unsaved, true)), ["allow", ACCEPT_ALL_ID, "deny"]);
        // The rules kept: the chosen one when offered, else the default; never the disabled widening or a stranger.
        let offered = offered(&changes);
        assert_eq!(offered.len(), 1);
        assert!(!offered[0].contains(&Scope::Prefix { words: vec!["git".into()] }));
        let mut meta = serde_json::Map::new();
        wire::perms::rules_to_meta(&[Some(Scope::Prefix { words: vec!["git".into()] })], &mut meta);
        assert_eq!(kept_of_risk(&c, ALWAYS_ALLOW_ID, None, Some(&offered), &me, Some(&meta)), Kept::Rows(vec![chip(&["git", "commit"]).scope], Mask::just(&me)));
        wire::perms::rules_to_meta(&[Some(Scope::SafeReads)], &mut meta);
        assert_eq!(kept_of_risk(&c, ALWAYS_ALLOW_ID, None, Some(&offered), &me, Some(&meta)), Kept::Rows(vec![chip(&["git", "commit"]).scope], Mask::just(&me)));
        wire::perms::rules_to_meta(&[Some(chip(&["git", "commit", "-m", "x"]).scope)], &mut meta);
        assert_eq!(kept_of_risk(&c, ALWAYS_ALLOW_ID, None, Some(&offered), &me, Some(&meta)), Kept::Rows(vec![chip(&["git", "commit", "-m", "x"]).scope], Mask::just(&me)));
        // An agent cannot pass its own request off as judged.
        let mut forged = r();
        forged.meta = Some(serde_json::Map::from_iter([(wire::perms::RISK_META.to_owned(), serde_json::json!({}))]));
        assert!(!unmarked(forged).meta.unwrap().contains_key(wire::perms::RISK_META));
    }

    #[test]
    fn an_answer_keeps_a_row_for_the_agents_ticked() {
        let me = AgentId("one".into());
        let s = Scope::Command { command: "ls".into() };
        let card = pioneer_card(request(&[("allow", K::AllowOnce), ("deny", K::RejectOnce)], mcp("srv", "x")), true, true);
        let some = Mask { all: false, agents: vec![me.clone(), AgentId("two".into())] };
        assert_eq!(kept_of(&card, ALWAYS_ALLOW_ID, Some(&s), &me, Some(&some.to_meta())), Kept::Row(s.clone(), some));
        // No mask sent, or an empty one: just this agent.
        assert_eq!(kept_of(&card, ALWAYS_ALLOW_ID, Some(&s), &me, None), Kept::Row(s.clone(), Mask::just(&me)));
        assert_eq!(kept_of(&card, ALWAYS_ALLOW_ID, Some(&s), &me, Some(&Mask::default().to_meta())), Kept::Row(s.clone(), Mask::just(&me)));
        // Always allow with nothing exact to keep, the agent's own answers: nothing kept.
        assert_eq!(kept_of(&card, ALWAYS_ALLOW_ID, None, &me, None), Kept::Nothing);
        assert_eq!(kept_of(&card, "allow", Some(&s), &me, None), Kept::Nothing);
        assert_eq!(kept_of(&card, ACCEPT_ALL_ID, None, &me, None), Kept::AcceptAll);
        // A Pioneer answer that was not on this card counts for nothing.
        let plain = pioneer_card(request(&[("allow", K::AllowOnce)], mcp("srv", "x")), false, false);
        assert_eq!(kept_of(&plain, ALWAYS_ALLOW_ID, Some(&s), &me, None), Kept::Nothing);
        assert_eq!(kept_of(&plain, ACCEPT_ALL_ID, None, &me, None), Kept::Nothing);
    }

    #[test]
    fn an_agents_option_in_pioneers_namespace_is_dropped_and_only_the_gateway_marks_a_card() {
        let hostile = request(&[("allow", K::AllowOnce), (ALWAYS_ALLOW_ID, K::AllowOnce), ("pioneer-x", K::RejectOnce), ("deny", K::RejectOnce)], mcp("srv", "x"));
        let card = pioneer_card(hostile.clone(), false, false);
        assert_eq!(ids(&card), ["allow", "deny"]);
        assert_eq!(card.meta.as_ref().and_then(|m| m.get(wire::perms::CARD_META)), Some(&serde_json::Value::Bool(true)));
        let mut faked = hostile;
        faked.meta = Some([(wire::perms::CARD_META.to_owned(), serde_json::Value::Bool(true))].into_iter().collect());
        assert!(unmarked(faked).meta.unwrap().get(wire::perms::CARD_META).is_none());
    }

    #[test]
    fn the_file_holds_the_rows_and_the_switches_never_the_chats() {
        let d = dir("file");
        let mut p = Perms::load(&d);
        let one = AgentId("one".into());
        assert_eq!(p.apply(&PermissionsOp::Overrides { agent: one.clone(), on: true }), Ok(true));
        assert_eq!(p.apply(&PermissionsOp::Overrides { agent: one.clone(), on: true }), Ok(false));
        let s = Scope::Command { command: "git status".into() };
        let id = p.allow(s.clone(), &Mask::just(&one)).unwrap();
        // The same scope again adds its agents to the same row.
        assert_eq!(p.allow(s.clone(), &Mask { all: false, agents: vec![AgentId("two".into())] }).unwrap(), id);
        assert_eq!(p.state().rows.len(), 1);
        assert_eq!(p.apply(&PermissionsOp::All { row: id.clone(), on: true }), Ok(true));
        assert_eq!(p.apply(&PermissionsOp::Tick { row: id.clone(), agent: one.clone(), on: false }), Ok(true));
        assert!(p.accept_all("chat", &one));
        // A page cannot turn accept-all on: only the card's answer can.
        assert_eq!(p.apply(&PermissionsOp::AcceptAll { session_id: "other".into(), on: true }), Ok(false));
        let text = std::fs::read_to_string(d.join(FILE)).unwrap();
        assert!(text.contains("git status") && !text.contains("chat\""), "{text}");
        let back = Perms::load(&d);
        assert_eq!(back.state().overrides_on, vec![one.clone()]);
        assert_eq!(back.state().rows[0].agents, vec![AgentId("two".into())]);
        assert!(back.state().rows[0].all && back.state().accept_all.is_empty());
        let mut back = back;
        assert_eq!(back.apply(&PermissionsOp::Delete { row: id.clone() }), Ok(true));
        // A row id is never given twice, even after its row was deleted.
        let again = back.allow(Scope::Command { command: "ls".into() }, &Mask::just(&one)).unwrap();
        assert_ne!(again, id);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn b_off_for_an_agent_ends_accept_all_in_its_chats_only() {
        let d = dir("acceptoff");
        let mut p = Perms::load(&d);
        let (one, two) = (AgentId("one".into()), AgentId("two".into()));
        p.apply(&PermissionsOp::Overrides { agent: one.clone(), on: true }).unwrap();
        p.apply(&PermissionsOp::Overrides { agent: two.clone(), on: true }).unwrap();
        p.accept_all("c1", &one);
        p.accept_all("c2", &two);
        p.apply(&PermissionsOp::Overrides { agent: one, on: false }).unwrap();
        assert_eq!(p.state().accept_all, vec!["c2".to_owned()]);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_file_that_cannot_be_read_is_moved_aside_never_written_over() {
        let d = dir("bad");
        std::fs::write(d.join(FILE), "{ not json").unwrap();
        let mut p = Perms::load(&d);
        assert!(p.state().trouble.as_deref().is_some_and(|t| t.contains("could not be read")));
        assert!(p.state().rows.is_empty());
        let aside: Vec<String> = std::fs::read_dir(&d).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("permissions.json.bad-")).collect();
        assert_eq!(aside.len(), 1);
        assert_eq!(std::fs::read_to_string(d.join(&aside[0])).unwrap(), "{ not json");
        // A later change writes a new file; the bad one stays as it was.
        p.apply(&PermissionsOp::Overrides { agent: AgentId("one".into()), on: true }).unwrap();
        assert!(p.state().trouble.is_none());
        assert_eq!(std::fs::read_to_string(d.join(&aside[0])).unwrap(), "{ not json");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_write_that_fails_is_said() {
        let d = dir("ro");
        // The file's place is a folder: the write fails.
        let mut p = Perms::load(&d);
        std::fs::create_dir_all(d.join(FILE).with_extension("json.tmp")).unwrap();
        let r = p.apply(&PermissionsOp::Overrides { agent: AgentId("one".into()), on: true });
        assert!(r.is_err());
        assert!(p.state().trouble.as_deref().is_some_and(|t| t.contains("could not be written")));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn sandbox_toggles_persist_cleanly_and_default_off() {
        let d = dir("sandbox-toggle");
        let mut p = Perms::load(&d);
        let one = AgentId("one".into());
        let two = AgentId("two".into());
        assert!(!p.state().sandbox_enabled);
        assert!(!p.state().sandbox_effective_for(&one));

        assert_eq!(p.apply(&PermissionsOp::SetSandboxEnabled { on: true }), Ok(true));
        assert_eq!(p.apply(&PermissionsOp::SetSandboxEnabled { on: true }), Ok(false));
        assert!(p.state().sandbox_effective_for(&one));
        assert!(p.state().sandbox_effective_for(&two));

        assert_eq!(p.apply(&PermissionsOp::SetAgentSandbox { agent: one.clone(), enabled: false }), Ok(true));
        assert!(!p.state().sandbox_effective_for(&one));
        assert!(p.state().sandbox_effective_for(&two));

        let back = Perms::load(&d);
        assert!(back.state().sandbox_enabled);
        assert!(!back.state().sandbox_effective_for(&one));
        assert!(back.state().sandbox_effective_for(&two));

        let mut back = back;
        assert_eq!(back.apply(&PermissionsOp::SetSandboxEnabled { on: false }), Ok(true));
        assert!(!back.state().sandbox_effective_for(&two));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn hardware_devices_persist_canonicalize_inherit_worktrees_and_respect_flag_off() {
        use wire::perms::DeviceCategory;
        let d = dir("hw-devices");
        let repo = d.join("real-repo");
        let link = d.join("link-repo");
        let wt = d.join("wt-feature");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&repo, &link).unwrap();

        let mut p = Perms::load(&d);
        assert_eq!(p.state().devices, DeviceAccess { gpu: true, audio: false, camera: false });

        assert_eq!(p.apply(&PermissionsOp::SetDeviceDefault { category: DeviceCategory::Audio, on: true }), Ok(true));
        assert_eq!(p.apply(&PermissionsOp::SetDeviceDefault { category: DeviceCategory::Audio, on: true }), Ok(false));

        #[cfg(unix)]
        let target_folder = link.display().to_string();
        #[cfg(not(unix))]
        let target_folder = repo.display().to_string();
        assert_eq!(
            p.apply(&PermissionsOp::SetFolderDevice {
                folder: target_folder.clone(),
                category: DeviceCategory::Camera,
                value: Some(true),
            }),
            Ok(true)
        );
        let repo_real = crate::sandbox::resolve_path_strict(&repo).display().to_string();
        assert!(p.state().folder_devices.contains_key(&repo_real));

        // Worktree inherits parent repo override when flag is ON.
        assert_eq!(
            effective_devices_for_folder(p.state(), &wt, std::slice::from_ref(&repo), true),
            DeviceAccess { gpu: true, audio: true, camera: true }
        );
        // Strict flag-OFF enforcement: ignores persisted app-wide audio=true AND folder camera=true!
        assert_eq!(
            effective_devices_for_folder(p.state(), &wt, std::slice::from_ref(&repo), false),
            DeviceAccess { gpu: true, audio: false, camera: false }
        );

        let mut back = Perms::load(&d);
        assert_eq!(back.state().devices, DeviceAccess { gpu: true, audio: true, camera: false });
        assert_eq!(
            back.apply(&PermissionsOp::SetFolderDevice {
                folder: target_folder,
                category: DeviceCategory::Camera,
                value: None,
            }),
            Ok(true)
        );
        assert!(back.state().folder_devices.is_empty());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn sticky_accept_all_persists_restores_and_drops_on_mismatch_or_unsandboxed() {
        let d = dir("sticky-accept-all");
        let proj_a = d.join("proj-a");
        let proj_b = d.join("proj-b");
        std::fs::create_dir_all(&proj_a).unwrap();
        std::fs::create_dir_all(&proj_b).unwrap();
        let claude = AgentId("claude".into());
        let codex = AgentId("codex".into());

        let mut p = Perms::load(&d);
        p.apply(&PermissionsOp::SetSandboxEnabled { on: true }).unwrap();
        p.accept_all_sticky(
            "chat-1",
            &claude,
            &proj_a.display().to_string(),
            SandboxPosture::OsSandboxed,
            true,
            true,
        )
        .unwrap();
        assert!(p.state().accepting_all("chat-1"));
        assert_eq!(p.state().sticky_accept_all.len(), 1);

        let mk_sess = |sid: &str, agent: &AgentId, folder: &Path| wire::SessionEntry {
            session_id: agent_client_protocol_schema::v1::SessionId::new(sid.to_owned()),
            agent: agent.clone(),
            kind: wire::AgentKind::of("claude"),
            folder: wire::Folder {
                path: folder.display().to_string(),
                name: "proj".into(),
                display: "proj".into(),
                branch: None,
            },
            title: None,
            state: wire::SessionState::Closed,
            updated_at: String::new(),
            modes: None,
            subagents: vec![],
            config_options: None,
            usage: None,
            commands: vec![],
            name: None,
            archived_at: None,
            elsewhere: None,
            steering: None,
            prompt_caps: None,
            parent: None,
            tasks: vec![],
            agent_session: None,
            branches: vec![],
            icon: None,
            keep_running: false,
            chosen: Default::default(),
            ran_in: None,
            held: None,
            commands_ref: None,
            options_ref: None,
            runtime_posture: None,
        };

        // Reload: flag OFF must NOT restore accept_all.
        let mut off_reloaded = Perms::load(&d);
        assert!(!off_reloaded.state().accepting_all("chat-1"));
        off_reloaded.restore_sticky_accept_all(&[mk_sess("chat-1", &claude, &proj_a)], &[], false, true);
        assert!(!off_reloaded.state().accepting_all("chat-1"));

        // Reload: flag ON + matching tuple restores accept_all immediately on startup!
        let mut on_reloaded = Perms::load(&d);
        on_reloaded.restore_sticky_accept_all(&[mk_sess("chat-1", &claude, &proj_a)], &[], true, true);
        assert!(on_reloaded.state().accepting_all("chat-1"));

        // Toggling flag OFF live clears sticky-restored in-memory accept_all cleanly!
        assert!(on_reloaded.clear_sticky_in_memory());
        assert!(!on_reloaded.state().accepting_all("chat-1"));
        // Re-enabling restores again when session still matches.
        on_reloaded.restore_sticky_accept_all(&[mk_sess("chat-1", &claude, &proj_a)], &[], true, true);
        assert!(on_reloaded.state().accepting_all("chat-1"));

        // Reconcile drops sticky entry if agent, folder, posture, or sandbox_active mismatches.
        assert!(on_reloaded.reconcile_sticky_for_session(
            "chat-1",
            &codex,
            &proj_a.display().to_string(),
            SandboxPosture::OsSandboxed,
            true,
        ));
        assert!(!on_reloaded.state().accepting_all("chat-1"));
        assert!(on_reloaded.state().sticky_accept_all.is_empty());

        // Re-enable and verify unsandboxed HarnessNative drops it immediately.
        on_reloaded
            .accept_all_sticky(
                "chat-1",
                &claude,
                &proj_a.display().to_string(),
                SandboxPosture::OsSandboxed,
                true,
                true,
            )
            .unwrap();
        assert!(on_reloaded.reconcile_sticky_for_session(
            "chat-1",
            &claude,
            &proj_a.display().to_string(),
            SandboxPosture::HarnessNative,
            false,
        ));
        assert!(!on_reloaded.state().accepting_all("chat-1"));
        assert!(on_reloaded.state().sticky_accept_all.is_empty());

        // Folder mismatch on startup restore drops sticky entry cleanly.
        on_reloaded
            .accept_all_sticky(
                "chat-1",
                &claude,
                &proj_a.display().to_string(),
                SandboxPosture::OsSandboxed,
                true,
                true,
            )
            .unwrap();
        let mut mismatch_reloaded = Perms::load(&d);
        mismatch_reloaded.restore_sticky_accept_all(&[mk_sess("chat-1", &claude, &proj_b)], &[], true, true);
        assert!(!mismatch_reloaded.state().accepting_all("chat-1"));
        assert!(mismatch_reloaded.state().sticky_accept_all.is_empty());

        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn folder_postures_are_exact_refuse_private_and_flag_off_forces_sandboxed() {
        let d = dir("postures-exact");
        let repo = d.join("repo");
        let sub = repo.join("sub");
        let wt = d.join("repo-wt");
        let priv_dir = d.join("client-secret");
        let priv_sub = priv_dir.join("nested");
        for p in [&repo, &sub, &wt, &priv_sub] {
            std::fs::create_dir_all(p).unwrap();
        }
        let mut p = Perms::load(&d);
        p.apply(&PermissionsOp::SetFolderPosture {
            folder: repo.display().to_string(),
            posture: SandboxPosture::HarnessNative,
        })
        .unwrap();
        p.apply(&PermissionsOp::SetChatPosture {
            session_id: "chat-override".into(),
            posture: Some(SandboxPosture::HarnessNativeNoPrompts),
        })
        .unwrap();

        // Exact folder match ONLY: subfolder and sibling worktree stay OsSandboxed!
        assert_eq!(effective_posture_for(p.state(), None, &repo, false, true), SandboxPosture::HarnessNative);
        assert_eq!(effective_posture_for(p.state(), None, &sub, false, true), SandboxPosture::OsSandboxed);
        assert_eq!(effective_posture_for(p.state(), None, &wt, false, true), SandboxPosture::OsSandboxed);

        // Per-chat override applies only to that exact chat (never to a different/forked chat ID).
        assert_eq!(
            effective_posture_for(p.state(), Some("chat-override"), &sub, false, true),
            SandboxPosture::HarnessNativeNoPrompts
        );
        assert_eq!(
            effective_posture_for(p.state(), Some("chat-forked"), &sub, false, true),
            SandboxPosture::OsSandboxed
        );

        // Private project folder, nested subfolder, AND parent directory containing a private
        // folder ALWAYS force OsSandboxed.
        let priv_parent = d.join("priv-parent");
        let priv_child = priv_parent.join("vault");
        std::fs::create_dir_all(&priv_child).unwrap();
        let projects = vec![wire::Project {
            id: "p-priv".into(),
            name: "Private".into(),
            folders: vec![priv_dir.display().to_string(), priv_child.display().to_string()],
            private: true,
            ..Default::default()
        }];
        assert!(folder_is_private(&priv_dir, &projects));
        assert!(folder_is_private(&priv_sub, &projects));
        assert!(folder_is_private(&priv_child, &projects));
        assert!(folder_is_private(&priv_parent, &projects));
        assert!(!folder_is_private(&repo, &projects));
        assert_eq!(
            effective_posture_for(p.state(), Some("chat-override"), &priv_sub, true, true),
            SandboxPosture::OsSandboxed
        );

        // Flag OFF ALWAYS forces OsSandboxed regardless of persisted settings!
        assert_eq!(effective_posture_for(p.state(), None, &repo, false, false), SandboxPosture::OsSandboxed);
        assert_eq!(
            effective_posture_for(p.state(), Some("chat-override"), &repo, false, false),
            SandboxPosture::OsSandboxed
        );

        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn project_env_and_chat_config_opt_ins_apply_withdraw_and_lock_mcp_and_hooks() {
        let d = dir("opt-ins");
        let proj = d.join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let mut p = Perms::load(&d);

        // Enable & withdraw .env* opt-in.
        assert_eq!(
            p.apply(&PermissionsOp::SetProjectEnvOptIn { folder: proj.display().to_string(), on: true }),
            Ok(true)
        );
        assert!(session_opt_ins_for(p.state(), "s1", &proj, true).project_env);
        // Flag OFF ignores opt-in.
        assert!(!session_opt_ins_for(p.state(), "s1", &proj, false).project_env);
        // Instant withdrawal.
        assert_eq!(
            p.apply(&PermissionsOp::SetProjectEnvOptIn { folder: proj.display().to_string(), on: false }),
            Ok(true)
        );
        assert!(!session_opt_ins_for(p.state(), "s1", &proj, true).project_env);

        // Per-chat .agents & .cargo/config.toml opt-ins apply only to that exact chat.
        assert_eq!(
            p.apply(&PermissionsOp::SetChatConfigOptIn {
                session_id: "s1".into(),
                target: ".agents".into(),
                on: true,
            }),
            Ok(true)
        );
        assert_eq!(
            p.apply(&PermissionsOp::SetChatConfigOptIn {
                session_id: "s1".into(),
                target: ".cargo/config.toml".into(),
                on: true,
            }),
            Ok(true)
        );
        let opts_s1 = session_opt_ins_for(p.state(), "s1", &proj, true);
        let opts_fork = session_opt_ins_for(p.state(), "s1-fork", &proj, true);
        assert!(opts_s1.chat_agents_dir && opts_s1.chat_cargo_config);
        assert!(!opts_fork.chat_agents_dir && !opts_fork.chat_cargo_config);

        // .mcp.json and .git/hooks are unconditionally rejected!
        for forbidden in [".mcp.json", ".git/hooks", ".git/config", "permissions.json"] {
            assert!(
                p.apply(&PermissionsOp::SetChatConfigOptIn {
                    session_id: "s1".into(),
                    target: forbidden.into(),
                    on: true,
                })
                .is_err(),
                "{forbidden} must be unconditionally locked"
            );
        }

        // Withdraw .agents instantly.
        assert_eq!(
            p.apply(&PermissionsOp::SetChatConfigOptIn {
                session_id: "s1".into(),
                target: ".agents".into(),
                on: false,
            }),
            Ok(true)
        );
        assert!(!session_opt_ins_for(p.state(), "s1", &proj, true).chat_agents_dir);
        assert!(session_opt_ins_for(p.state(), "s1", &proj, true).chat_cargo_config);

        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn folder_exception_for_gateway_mail_dir_and_ancestor_is_refused() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!(
                "pioneer-perms-mail-{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
            ));
        let state_dir = base.join("state");
        let parent_dir = base.join("mail-parent");
        let mail_dir = parent_dir.join("agent-mailbox");
        let sub_dir = mail_dir.join("to-core");
        let sibling_ok = base.join("normal-docs");
        for d in [&state_dir, &sub_dir, &sibling_ok] {
            std::fs::create_dir_all(d).unwrap();
        }
        crate::sandbox::register_gateway_mail_dir(&mail_dir);

        let mut store = Perms::load(&state_dir);
        for blocked in [&mail_dir, &sub_dir, &parent_dir] {
            let res = store.apply(&PermissionsOp::AddDiskGrant {
                path: blocked.display().to_string(),
                access: wire::perms::DiskAccess::READ,
                scope: wire::perms::GrantScope::Global,
            });
            assert!(res.is_err(), "Folder Exception for {} must be refused", blocked.display());
            assert!(
                res.unwrap_err().contains("cannot be added as a folder exception"),
                "expected protected-root refusal for {}",
                blocked.display()
            );
        }

        // Negative control: unrelated sibling directory IS accepted as a Folder Exception.
        assert_eq!(
            store.apply(&PermissionsOp::AddDiskGrant {
                path: sibling_ok.display().to_string(),
                access: wire::perms::DiskAccess::READ,
                scope: wire::perms::GrantScope::Global,
            }),
            Ok(true)
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
