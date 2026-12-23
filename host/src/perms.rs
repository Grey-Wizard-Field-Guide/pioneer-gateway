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
        PermissionsOp,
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
                return Ok(set(&mut s.accept_all, session_id.clone(), false));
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
                    true
                }
            }
            PermissionsOp::SetAgentSandbox { agent, enabled } => {
                // `sandbox_disabled_agents` holds agents that are paused (`enabled == false`).
                set(&mut s.sandbox_disabled_agents, agent.clone(), !*enabled)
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
}
