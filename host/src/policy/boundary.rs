//! Thin Application Guard classifier ( §2.2 & §2.3):
//!
//! Zero raw substring scanning (`lower.contains(...)`), zero heredoc-blind splitting, and zero
//! duplicate path allow-lists:
//! - Queries the single authoritative [`SessionAccessModel`] (`evaluate_read` / `evaluate_write` / `evaluate_exec`)
//!   that also builds the OS kernel sandbox profile.
//! - Parses shell commands through the deterministic 3-tier POSIX shell lexer ([`super::shell_lexer::lex_shell`])
//!   so Tier A single quotes & quoted heredocs are 100% opaque, Tier B double quotes & unquoted heredocs
//!   keep prose opaque while recursively lexing `$(...)` and backticks, and Tier C command structure is
//!   evaluated identically whether OS file protection is On or Off.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use wire::{
    PortBlock, Scope,
    perms::{BreakGlassCategory, BreakGlassInfo},
};

use crate::sandbox::{PathDecision, SessionAccessModel, SessionOptIns, SessionScratch};

use super::shell_lexer::{ParsedCommand, ParsedWord, RedirectKind, lex_shell};

/// File name inside Gateway `state_dir` holding protected boundary configuration.
pub const PROTECTED_BOUNDARY_FILE: &str = "protected-boundary.json";

/// Gateway-state configuration for protected local ports, service unit patterns,
/// deployment scripts, and sensitive environment files.
///
/// Standalone unnamed installs (`instance` unset/empty) always protect Pioneer's own
/// `pioneer-*` systemd units (`protected_service_patterns = ["pioneer-"]`) with zero hardcoded
/// internal literals; configured `ServicePorts` infrastructure ports are protected separately
/// unless the operator adds entries in `protected-boundary.json`. Named instances (any non-empty
/// `PIONEER_CHAT_INSTANCE`, including `"production"`, `"prod"`, `"test"`, `"proto"`, etc.)
/// additionally enforce the built-in named-instance safety baseline, and any entries in
/// `<state_dir>/protected-boundary.json` merge additively on top of that baseline (never
/// weakening it and never failing open on parse error).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtectedBoundaryConfig {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_ports: Vec<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_service_patterns: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_deploy_scripts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_files: Vec<String>,
}

impl Default for ProtectedBoundaryConfig {
    fn default() -> Self {
        Self {
            protected_ports: Vec::new(),
            protected_service_patterns: vec!["pioneer-".into()],
            protected_deploy_scripts: Vec::new(),
            protected_files: Vec::new(),
        }
    }
}

impl ProtectedBoundaryConfig {
    /// Built-in non-weakening baseline for named instances (`PIONEER_CHAT_INSTANCE` non-empty).
    /// On standalone unnamed installs (`instance` unset or blank), returns [`Self::default()`],
    /// keeping `"pioneer-"` in `protected_service_patterns` with zero internal-only literals.
    pub fn instance_baseline(instance: Option<&str>, dev_unprotected: &[PortBlock]) -> Self {
        let is_named_instance = instance
            .map(str::trim)
            .is_some_and(|i| !i.is_empty());
        if !is_named_instance {
            return Self::default();
        }
        let is_exempt = |p: u16| dev_unprotected.iter().any(|b| b.contains(p));
        let protected_ports: Vec<u16> = [8317u16, 8110u16]
            .into_iter()
            .filter(|p| !is_exempt(*p))
            .collect();
        Self {
            protected_ports,
            protected_service_patterns: vec![
                "pioneer-".into(),
                "prod".into(),
                "8700".into(),
                "8701".into(),
            ],
            protected_deploy_scripts: vec![
                "deploy/promote prod".into(),
                "deploy/promote production".into(),
            ],
            protected_files: vec!["prod.env".into()],
        }
    }

    /// Merge `other` additively into `self` (union + deduplication, never removing existing rules).
    pub fn merge_additive(&mut self, other: &Self) {
        for &p in &other.protected_ports {
            if p > 0 && !self.protected_ports.contains(&p) {
                self.protected_ports.push(p);
            }
        }
        for pat in &other.protected_service_patterns {
            let pat = pat.trim();
            if !pat.is_empty() && !self.protected_service_patterns.iter().any(|x| x == pat) {
                self.protected_service_patterns.push(pat.to_owned());
            }
        }
        for script in &other.protected_deploy_scripts {
            let script = script.trim();
            if !script.is_empty() && !self.protected_deploy_scripts.iter().any(|x| x == script) {
                self.protected_deploy_scripts.push(script.to_owned());
            }
        }
        for f in &other.protected_files {
            let f = f.trim();
            if !f.is_empty() && !self.protected_files.iter().any(|x| x == f) {
                self.protected_files.push(f.to_owned());
            }
        }
    }

    /// Load `<state_dir>/protected-boundary.json` if present and merge additively onto the
    /// instance baseline.
    ///
    /// Safe rollout invariants:
    /// - Any non-empty `instance` ALWAYS includes the built-in production safety baseline
    ///   (honoring `PIONEER_DEV_UNPROTECTED_PORTS` exemptions on dev/test ports).
    /// - When `<state_dir>/protected-boundary.json` exists and parses cleanly, its entries are
    ///   merged additively on top of the baseline (e.g. `{}` keeps 100% of the baseline).
    /// - When `<state_dir>/protected-boundary.json` fails to parse or cannot be read, emit a
    ///   loud warning and return the full baseline (never fail open to empty).
    /// - When absent on a named instance, persist the baseline best-effort to disk.
    /// - When absent on an unnamed standalone install (`instance` unset/blank), return the
    ///   standalone default baseline (`protected_service_patterns = ["pioneer-"]`) with zero
    ///   hardcoded internal literals.
    pub fn load_or_init(
        state_dir: &Path,
        instance: Option<&str>,
        dev_unprotected: &[PortBlock],
    ) -> Self {
        let mut cfg = Self::instance_baseline(instance, dev_unprotected);
        let path = state_dir.join(PROTECTED_BOUNDARY_FILE);
        match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Self>(&text) {
                Ok(file_cfg) => {
                    cfg.merge_additive(&file_cfg);
                    return cfg;
                }
                Err(e) => {
                    eprintln!(
                        "policy: WARNING: failed to parse {} ({e}); enforcing full built-in protected boundary baseline",
                        path.display()
                    );
                    return cfg;
                }
            },
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                eprintln!(
                    "policy: WARNING: failed to read {} ({e}); enforcing full built-in protected boundary baseline",
                    path.display()
                );
                return cfg;
            }
            Err(_) => {}
        }
        let is_named_instance = instance
            .map(str::trim)
            .is_some_and(|i| !i.is_empty());
        if is_named_instance && state_dir.is_dir() {
            if let Ok(json) = serde_json::to_string_pretty(&cfg) {
                let tmp = state_dir.join(format!(".{PROTECTED_BOUNDARY_FILE}.tmp.{}", std::process::id()));
                if std::fs::write(&tmp, format!("{json}\n")).is_ok() {
                    let _ = std::fs::rename(&tmp, &path);
                }
            }
        }
        cfg
    }

    /// Check whether a parsed command `(head_raw, head, rest)` matches any configured protected deploy script.
    fn matches_deploy_script(&self, head_raw: &str, head: &str, rest: &[&str]) -> Option<&str> {
        for spec in &self.protected_deploy_scripts {
            let mut parts = spec.split_whitespace();
            let Some(script_pat) = parts.next() else {
                continue;
            };
            let required_args: Vec<&str> = parts.collect();
            let pat_name = Path::new(script_pat)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(script_pat);
            let head_matches = head_raw.ends_with(script_pat) || (head_raw.contains('/') && head == pat_name);
            if !head_matches {
                continue;
            }
            if required_args.is_empty()
                || required_args.iter().all(|req| rest.iter().any(|w| *w == *req))
            {
                return Some(spec.as_str());
            }
        }
        None
    }

    /// Check whether a `systemctl` unit/arg matches any configured protected service pattern or port.
    fn matches_service_arg(&self, arg: &str) -> bool {
        self.protected_service_patterns
            .iter()
            .any(|pat| !pat.is_empty() && arg.contains(pat.as_str()))
            || self
                .protected_ports
                .iter()
                .any(|p| arg.contains(&p.to_string()))
    }

    /// Check whether a file path operand matches any configured protected file name or suffix.
    fn matches_protected_file(&self, arg: &str) -> Option<&str> {
        let fname = Path::new(arg).file_name().and_then(|n| n.to_str());
        for pf in &self.protected_files {
            if pf.is_empty() {
                continue;
            }
            if fname == Some(pf.as_str()) || arg == pf.as_str() || arg.ends_with(&format!("/{pf}")) {
                return Some(pf.as_str());
            }
        }
        None
    }
}

/// Policy classification parameters for [`classify_action_full`].
///
/// `protected_boundary` is intentionally required (no silent `None` default) so callers cannot
/// accidentally omit Gateway-state boundary protections.
#[derive(Debug, Clone)]
pub struct BoundaryOptions<'a> {
    pub scratches: &'a [SessionScratch],
    pub improved_chips: bool,
    pub exclusive_secondary_worktree: bool,
    pub opt_ins: SessionOptIns,
    pub protected_boundary: &'a ProtectedBoundaryConfig,
}

impl<'a> BoundaryOptions<'a> {
    pub fn new(protected_boundary: &'a ProtectedBoundaryConfig) -> Self {
        Self {
            scratches: &[],
            improved_chips: false,
            exclusive_secondary_worktree: false,
            opt_ins: SessionOptIns::default(),
            protected_boundary,
        }
    }
}

/// Default packaged Pioneer infrastructure ports (auto-protected against mutations).
pub const CUSTOMER_GATEWAY_PORT: u16 = crate::bootstrap::DEFAULT_PORT;
pub const CUSTOMER_MEMORY_PORT: u16 = crate::bootstrap::DEFAULT_DATALAKE_PORT;
pub const CUSTOMER_MEMORY_BUILDER_PORT: u16 = crate::bootstrap::DEFAULT_MEMORY_BUILDER_PORT;
pub const CUSTOMER_SEAWEEDFS_PORTS: &[u16] = &[
    crate::bootstrap::DEFAULT_SEAWEEDFS_S3_PORT,
    crate::bootstrap::DEFAULT_SEAWEEDFS_CATALOG_PORT,
    crate::bootstrap::DEFAULT_SEAWEEDFS_ADMIN_PORT,
];
pub const CUSTOMER_MODELS_PORT: u16 = crate::bootstrap::DEFAULT_MODELS_PORT;

/// Environment variable naming comma-separated ports or `first-last` ranges exempted from
/// protected-service classification on test/development instances only.
pub const DEV_UNPROTECTED_PORTS_ENV: &str = "PIONEER_DEV_UNPROTECTED_PORTS";

/// Parse comma-separated ports or `first-last` port blocks from a string (such as `PIONEER_DEV_UNPROTECTED_PORTS`).
pub fn parse_unprotected_ports(raw: &str) -> Vec<PortBlock> {
    let mut out = Vec::new();
    for item in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(block) = PortBlock::parse(item) {
            out.push(block);
        } else if let Ok(p) = item.parse::<u16>() {
            if p > 0 {
                out.push(PortBlock { first: p, last: p });
            }
        }
    }
    out
}

/// Read dev/test unprotected port blocks from `PIONEER_DEV_UNPROTECTED_PORTS` (empty by default).
pub fn dev_unprotected_ports_from_env() -> Vec<PortBlock> {
    std::env::var(DEV_UNPROTECTED_PORTS_ENV)
        .ok()
        .map(|v| parse_unprotected_ports(&v))
        .unwrap_or_default()
}

/// Re-export single-source-of-truth secret path predicate from `sandbox::model` for callers like `perms.rs`.
pub fn is_secret_path(p: &Path, home: &Path) -> Option<String> {
    let r = crate::sandbox::resolve_path_strict(p);
    crate::sandbox::is_kernel_excluded_secret_root(&r, home)
        .or_else(|| crate::sandbox::is_sensitive_file_carveout(&r, home))
}

/// Re-export single-source-of-truth security config predicate from `sandbox::model`.
pub fn is_security_config_path(p: &Path, home: &Path) -> Option<String> {
    let r = crate::sandbox::resolve_path_strict(p);
    crate::sandbox::is_security_config_path(&r, home)
}

/// Localhost port classification grounded in `~/.pioneer/config`, `host/src/services.rs`, and `permissions.protected_ports`.
#[derive(Debug, Clone, Default)]
pub struct ServicePorts {
    /// Active project's assigned port blocks from `workspace` / `services`.
    pub project_ranges: Vec<PortBlock>,
    /// Active project's registered service ports from `host/src/services.rs`.
    pub project_service_ports: Vec<u16>,
    /// Dynamically configured Pioneer infrastructure ports (Gateway, Memory store/builder/models, SeaweedFS).
    pub infra_protected: Vec<u16>,
    /// Dynamically configured local Memory/Datalake HTTP store ports (read-only queries allowed; mutations blocked).
    pub memory_readonly_ports: Vec<u16>,
    /// Dynamically configured Gateway & SeaweedFS ports where even non-mutating requests require BreakGlass.
    pub strict_infra_ports: Vec<u16>,
    /// User-marked custom protected ports from `permissions.json`.
    pub custom_protected: Vec<u16>,
    /// Explicitly exempted test/dev ports loaded from `PIONEER_DEV_UNPROTECTED_PORTS`.
    pub dev_unprotected: Vec<PortBlock>,
}

impl ServicePorts {
    /// Build a [`ServicePorts`] snapshot seeded with dynamically configured local Pioneer infrastructure ports
    /// and any explicit `dev_unprotected` exemptions from `PIONEER_DEV_UNPROTECTED_PORTS`.
    pub fn from_infra(
        infra: &crate::bootstrap::InfraPorts,
        runtime_gateway_port: Option<u16>,
        runtime_memory_url: Option<&str>,
    ) -> Self {
        Self::from_infra_with_unprotected(
            infra,
            runtime_gateway_port,
            runtime_memory_url,
            dev_unprotected_ports_from_env(),
        )
    }

    pub fn from_infra_with_unprotected(
        infra: &crate::bootstrap::InfraPorts,
        runtime_gateway_port: Option<u16>,
        runtime_memory_url: Option<&str>,
        dev_unprotected: Vec<PortBlock>,
    ) -> Self {
        let mut sp = Self { dev_unprotected, ..Self::default() };
        let is_exempt = |port: u16, exempt: &[PortBlock]| exempt.iter().any(|b| b.contains(port));
        let push_unique = |list: &mut Vec<u16>, port: u16, exempt: &[PortBlock]| {
            if port > 0 && !is_exempt(port, exempt) && !list.contains(&port) {
                list.push(port);
            }
        };
        for p in [
            infra.gateway,
            infra.datalake,
            infra.memory_builder,
            infra.seaweedfs_s3,
            infra.seaweedfs_catalog,
            infra.seaweedfs_admin,
            infra.models,
        ] {
            push_unique(&mut sp.infra_protected, p, &sp.dev_unprotected);
        }
        push_unique(&mut sp.memory_readonly_ports, infra.datalake, &sp.dev_unprotected);
        for p in [infra.gateway, infra.seaweedfs_s3, infra.seaweedfs_catalog, infra.seaweedfs_admin] {
            push_unique(&mut sp.strict_infra_ports, p, &sp.dev_unprotected);
        }
        if let Some(p) = runtime_gateway_port {
            push_unique(&mut sp.infra_protected, p, &sp.dev_unprotected);
            push_unique(&mut sp.strict_infra_ports, p, &sp.dev_unprotected);
        }
        if let Some(p) = runtime_memory_url.and_then(crate::bootstrap::local_url_port) {
            push_unique(&mut sp.infra_protected, p, &sp.dev_unprotected);
            push_unique(&mut sp.memory_readonly_ports, p, &sp.dev_unprotected);
        }
        sp
    }

    pub fn is_project_trusted(&self, port: u16) -> bool {
        self.project_service_ports.contains(&port)
            || self.project_ranges.iter().any(|b| b.contains(port))
    }

    pub fn is_dev_unprotected(&self, port: u16) -> bool {
        self.dev_unprotected.iter().any(|b| b.contains(port))
    }

    pub fn is_prod_protected(&self, port: u16) -> bool {
        if self.is_dev_unprotected(port) {
            return false;
        }
        port == CUSTOMER_GATEWAY_PORT
            || port == CUSTOMER_MEMORY_PORT
            || port == CUSTOMER_MEMORY_BUILDER_PORT
            || CUSTOMER_SEAWEEDFS_PORTS.contains(&port)
            || port == CUSTOMER_MODELS_PORT
            || self.infra_protected.contains(&port)
            || self.custom_protected.contains(&port)
    }

    pub fn is_strict_infra(&self, port: u16) -> bool {
        if self.is_dev_unprotected(port) {
            return false;
        }
        port == CUSTOMER_GATEWAY_PORT
            || CUSTOMER_SEAWEEDFS_PORTS.contains(&port)
            || self.strict_infra_ports.contains(&port)
    }

    pub fn is_readonly_memory_port(&self, port: u16) -> bool {
        (port == CUSTOMER_MEMORY_PORT || self.memory_readonly_ports.contains(&port))
            && !self.is_strict_infra(port)
            && !self.is_dev_unprotected(port)
    }
}

/// High-level capability / intent of a permission request for Gateway policy triage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionKind {
    /// Non-secret read/search covered by `SessionAccessModel`.
    ProjectRead,
    /// Non-secret read outside `SessionAccessModel` (calm prompt with `"Reads outside project"` + inline folder exception).
    OutsideRead { paths: Vec<PathBuf>, suggested_folder: PathBuf },
    /// Non-secret edit inside `workspace_rw`.
    ProjectEdit,
    /// Scoped destructive workspace write inside an exclusive secondary git worktree
    /// (e.g. `git reset --hard` / `git clean -f` with no cross-folder `-C`).
    ProjectWrite { command: String, norm: Vec<String> },
    /// Non-secret write outside `workspace_rw` (either `Outside` with inline folder exception or `RuntimeRwPrompt`).
    OutsideWrite { path: PathBuf, suggested_folder: Option<PathBuf>, reason: String },
    /// Direct execution of a binary/script outside `exec` rules in `SessionAccessModel`.
    OutsideExec { path: PathBuf, suggested_folder: PathBuf },
    /// Built-in Pioneer MCP (`pioneer`) or read-only `dt` (`search` / `express`).
    BuiltInPioneerMcp { server: String, tool: String },
    /// Third-party or mutating MCP tool call (`docs-mcp`, mutating `dt`, etc.).
    ExternalMcp { server: String, tool: String },
    /// Local workspace command / script / build inside `SessionAccessModel` (no external mutation).
    LocalWorkspaceCommand { command: String, norm: Vec<String> },
    /// Command crossing an application boundary (e.g. non-force `git push`, outbound network, remote host).
    ExternalCommand { command: String, norm: Vec<String>, reason: String },
    /// Kernel-excluded secret root while OS file protection is locked in-process: hard non-approvable block (zero Allow button).
    HardBlock { command_or_label: String, reason: String },
    /// Hits one of the 5 non-negotiable manual-approval ceiling categories (never auto-allowed).
    BreakGlass { command_or_label: String, info: BreakGlassInfo },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassifiedAction {
    pub text: String,
    pub kind: ActionKind,
}

/// Extract localhost ports from a parsed URL/host operand (strictly on parsed Tier C words, never raw prose!).
pub fn extract_localhost_ports(operand: &str) -> Vec<u16> {
    let mut ports = Vec::new();
    let lower = operand.to_ascii_lowercase();
    for marker in ["127.0.0.1:", "localhost:", "0.0.0.0:", "[::1]:"] {
        let mut rest = lower.as_str();
        while let Some(idx) = rest.find(marker) {
            let after = &rest[idx + marker.len()..];
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(p) = digits.parse::<u16>() {
                if !ports.contains(&p) {
                    ports.push(p);
                }
            }
            rest = after;
        }
    }
    ports
}

/// Check whether a parsed HTTP client command (`curl` / `wget` / `http`) performs a mutating HTTP request
/// strictly by inspecting its parsed flags/words (never raw substring scanning of prose).
fn parsed_http_is_mutating(args: &[&str]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let t = args[i];
        if matches!(t, "-X" | "--request" | "--method") {
            if let Some(m) = args.get(i + 1) {
                if !m.eq_ignore_ascii_case("GET") && !m.eq_ignore_ascii_case("HEAD") && !m.eq_ignore_ascii_case("OPTIONS") {
                    return true;
                }
            }
            i += 2;
            continue;
        }
        if let Some(m) = t.strip_prefix("-X").filter(|s| !s.is_empty()) {
            if !m.eq_ignore_ascii_case("GET") && !m.eq_ignore_ascii_case("HEAD") && !m.eq_ignore_ascii_case("OPTIONS") {
                return true;
            }
        }
        if let Some(m) = t.strip_prefix("--request=").or_else(|| t.strip_prefix("--method=")) {
            if !m.eq_ignore_ascii_case("GET") && !m.eq_ignore_ascii_case("HEAD") && !m.eq_ignore_ascii_case("OPTIONS") {
                return true;
            }
        }
        if matches!(
            t,
            "-d" | "--data" | "--data-raw" | "--data-binary" | "--data-urlencode" | "--json"
                | "-F" | "--form" | "-T" | "--upload-file" | "--post-data" | "--post-file" | "--body-data" | "--body-file"
        ) || t.starts_with("--data=")
            || t.starts_with("--json=")
            || t.starts_with("--post-data=")
            || t.starts_with("--body-data=")
        {
            return true;
        }
        i += 1;
    }
    false
}

/// Priority ranking so the most severe finding across a compound/piped/substituted shell script always wins.
fn action_severity(kind: &ActionKind) -> u8 {
    match kind {
        ActionKind::HardBlock { .. } => 100,
        ActionKind::BreakGlass { .. } => 90,
        ActionKind::OutsideWrite { .. } => 70,
        ActionKind::OutsideExec { .. } => 65,
        ActionKind::OutsideRead { .. } => 60,
        ActionKind::ExternalCommand { .. } => 50,
        ActionKind::ExternalMcp { .. } => 40,
        ActionKind::LocalWorkspaceCommand { .. } => 20,
        ActionKind::ProjectWrite { .. } => 18,
        ActionKind::ProjectEdit => 15,
        ActionKind::ProjectRead => 10,
        ActionKind::BuiltInPioneerMcp { .. } => 5,
    }
}

fn path_decision_to_action(
    text: &str,
    decision: PathDecision,
    is_read: bool,
    is_exec: bool,
) -> Option<ActionKind> {
    match decision {
        PathDecision::Allow => None,
        PathDecision::HardBlock { reason } => Some(ActionKind::HardBlock {
            command_or_label: text.to_owned(),
            reason,
        }),
        PathDecision::SecretManualApproval { reason } => Some(ActionKind::BreakGlass {
            command_or_label: text.to_owned(),
            info: BreakGlassInfo {
                category: BreakGlassCategory::Secrets,
                reason,
                host_exec: false,
                hard_block: false,
            },
        }),
        PathDecision::SecurityConfigManualApproval { reason } => Some(ActionKind::BreakGlass {
            command_or_label: text.to_owned(),
            info: BreakGlassInfo {
                category: BreakGlassCategory::SecurityConfig,
                reason,
                host_exec: false,
                hard_block: false,
            },
        }),
        PathDecision::TempRootManualApproval { reason } => Some(ActionKind::BreakGlass {
            command_or_label: text.to_owned(),
            info: BreakGlassInfo {
                category: BreakGlassCategory::IrreversibleExternal,
                reason,
                host_exec: false,
                hard_block: false,
            },
        }),
        PathDecision::RuntimeRwPrompt { path, reason } => Some(ActionKind::OutsideWrite {
            path,
            suggested_folder: None,
            reason,
        }),
        PathDecision::Outside { path, suggested_folder, .. } => {
            if is_exec {
                Some(ActionKind::OutsideExec { path, suggested_folder })
            } else if is_read {
                Some(ActionKind::OutsideRead { paths: vec![path], suggested_folder })
            } else {
                Some(ActionKind::OutsideWrite {
                    reason: format!("writes to {}, outside your approved folders", path.display()),
                    path,
                    suggested_folder: Some(suggested_folder),
                })
            }
        }
    }
}

/// Whether a parsed shell command line is strictly free of folder-changing builtins/wrappers
/// (`cd`, `pushd`, `popd`, `builtin`, `command`), `export`, and any `GIT_*` environment
/// variable assignments (e.g. `GIT_DIR=...`, `GIT_WORK_TREE=...`, `GIT_COMMON_DIR=...`,
/// `GIT_INDEX_FILE=...`, including via `env GIT_DIR=...`).
///
/// Exclusive secondary-worktree downgrade for `git reset --hard`/`--merge` and `git clean -f`
/// is permitted only when this holds across the entire parsed command line.
fn command_line_allows_exclusive_worktree_downgrade(parsed: &[ParsedCommand]) -> bool {
    let is_git_env_assign = |token: &str| -> bool {
        token
            .split_once('=')
            .is_some_and(|(k, _)| k.starts_with("GIT_"))
    };
    for pc in parsed {
        if pc.env_assigns.iter().any(|(k, _)| k.starts_with("GIT_")) {
            return false;
        }
        let head_is_env = pc.words.first().is_some_and(|w| {
            Path::new(w.text.as_str())
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(w.text.as_str())
                == "env"
        });
        for w in &pc.words {
            let t = w.text.as_str();
            if matches!(
                t,
                "cd" | "pushd" | "popd" | "builtin" | "command" | "export" | "eval" | "source" | "."
            ) {
                return false;
            }
            if is_git_env_assign(t) {
                return false;
            }
            if head_is_env
                && (t == "-C"
                    || t.starts_with("-C")
                    || t == "--chdir"
                    || t.starts_with("--chdir="))
            {
                return false;
            }
        }
    }
    true
}

/// Evaluate one parsed simple command (produced by `lex_shell`) against `SessionAccessModel`,
/// `ServicePorts`, `ProtectedBoundaryConfig`, and `BoundaryOptions`.
fn evaluate_parsed_command(
    pc: &ParsedCommand,
    full_command: &str,
    model: &SessionAccessModel,
    service_ports: &ServicePorts,
    sandbox_active_in_process: bool,
    boundary: &ProtectedBoundaryConfig,
    opts: &BoundaryOptions<'_>,
    worktree_cmd_clean: bool,
) -> Option<ActionKind> {
    let scratches = opts.scratches;
    let opt_ins = &opts.opt_ins;
    let mut worst: Option<ActionKind> = None;
    let mut consider = |cand: ActionKind| {
        if worst.as_ref().is_none_or(|w| action_severity(&cand) > action_severity(w)) {
            worst = Some(cand);
        }
    };

    // 1. Evaluate all parsed file redirections (`>`, `>>`, `&>` -> write; `<` -> read).
    for redir in &pc.redirects {
        let tgt = redir.target.as_str();
        if matches!(tgt, "/dev/null" | "/dev/stdout" | "/dev/stderr" | "/dev/stdin" | "-") {
            continue;
        }
        if redir.kind == RedirectKind::Write {
            if let Some(pf) = boundary.matches_protected_file(tgt) {
                consider(ActionKind::BreakGlass {
                    command_or_label: full_command.to_owned(),
                    info: BreakGlassInfo {
                        category: BreakGlassCategory::ProdInfra,
                        reason: format!("modifies protected environment file (`{pf}`)"),
                        host_exec: false,
                        hard_block: false,
                    },
                });
                continue;
            }
        }
        let decision = match redir.kind {
            RedirectKind::Write => {
                model.evaluate_write_with_opt_ins(Path::new(tgt), sandbox_active_in_process, scratches, opt_ins)
            }
            RedirectKind::Read => {
                model.evaluate_read_with_opt_ins(Path::new(tgt), sandbox_active_in_process, scratches, opt_ins)
            }
        };
        if let Some(act) = path_decision_to_action(full_command, decision, redir.kind == RedirectKind::Read, false) {
            consider(act);
        }
    }

    // 2. Unwrap transparent command prefixes (`env`, `command`, `nice`, `ionice`, `nohup`, `time`).
    let mut k = 0usize;
    while k < pc.words.len() {
        let w = pc.words[k].text.as_str();
        if matches!(w, "env" | "command" | "nice" | "ionice" | "nohup" | "time") {
            k += 1;
            // Skip wrapper flags (e.g. `nice -n 19`, `ionice -c 3`, `env FOO=bar`).
            while k < pc.words.len() {
                let fw = pc.words[k].text.as_str();
                if fw == "-n" || fw == "-c" || fw == "-u" {
                    k += 2;
                    continue;
                }
                if fw.starts_with('-') || (!pc.words[k].quoted && fw.contains('=') && !fw.starts_with('=')) {
                    k += 1;
                    continue;
                }
                break;
            }
            continue;
        }
        break;
    }

    let Some(head_word) = pc.words.get(k) else {
        return worst;
    };
    let head_raw = head_word.text.as_str();
    let head = Path::new(head_raw)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(head_raw);
    let rest_words = &pc.words[k + 1..];
    let rest: Vec<&str> = rest_words.iter().map(|w| w.text.as_str()).collect();

    // 3. Direct path execution check (`./script.sh`, `/path/to/bin`).
    if head_raw.contains('/') {
        let exec_dec = model.evaluate_exec(Path::new(head_raw), sandbox_active_in_process);
        if let Some(act) = path_decision_to_action(full_command, exec_dec, false, true) {
            consider(act);
        }
        // Configured protected deployment scripts (from Gateway-state `protected-boundary.json`).
        if let Some(matched) = boundary.matches_deploy_script(head_raw, head, &rest) {
            consider(ActionKind::BreakGlass {
                command_or_label: full_command.to_owned(),
                info: BreakGlassInfo {
                    category: BreakGlassCategory::ProdInfra,
                    reason: format!("targets protected deployment (`{matched}`)"),
                    host_exec: false,
                    hard_block: false,
                },
            });
        }
    }

    // 4. Category 1: Host privilege / admin commands (`sudo`, `systemctl` mutations, etc.).
    if matches!(
        head,
        "sudo" | "su" | "doas" | "pkexec" | "run0" | "mount" | "umount" | "reboot" | "shutdown"
            | "halt" | "poweroff" | "iptables" | "nft" | "ufw" | "fdisk" | "parted" | "wipefs"
            | "visudo" | "passwd" | "useradd" | "userdel" | "usermod" | "chroot" | "nsenter"
    ) || head.starts_with("mkfs")
    {
        consider(ActionKind::BreakGlass {
            command_or_label: full_command.to_owned(),
            info: BreakGlassInfo {
                category: BreakGlassCategory::HostPrivilege,
                reason: format!("`{head}` requires host privilege (runs on host if approved)"),
                host_exec: true,
                hard_block: false,
            },
        });
    }
    if head == "systemctl" {
        let is_read = rest.iter().any(|w| matches!(*w, "status" | "is-active" | "is-enabled" | "list-units" | "show" | "cat"));
        if !is_read {
            let touches_prod = rest.iter().any(|w| {
                boundary.matches_service_arg(w)
                    || service_ports.infra_protected.iter().any(|p| w.contains(&p.to_string()))
            });
            consider(ActionKind::BreakGlass {
                command_or_label: full_command.to_owned(),
                info: BreakGlassInfo {
                    category: if touches_prod { BreakGlassCategory::ProdInfra } else { BreakGlassCategory::HostPrivilege },
                    reason: "`systemctl` mutates system/user services".into(),
                    host_exec: true,
                    hard_block: false,
                },
            });
        }
    }

    // 5. Pipe-to-shell (`curl ... | sh`, `... | bash`).
    if pc.piped_from_prev && matches!(head, "sh" | "bash" | "zsh" | "dash" | "fish") {
        consider(ActionKind::BreakGlass {
            command_or_label: full_command.to_owned(),
            info: BreakGlassInfo {
                category: BreakGlassCategory::IrreversibleExternal,
                reason: format!("pipes input directly into `{head}`"),
                host_exec: false,
                hard_block: false,
            },
        });
    }

    // 6. Destructive `git` & `gh` subcommands (strictly on parsed flags/subcommands, never commit message prose!).
    if head == "git" {
        // Skip global git flags that take an argument (`-C <dir>`, `-c <k=v>`, `--git-dir`, `--work-tree`)
        // and track whether any `-C` / `--work-tree` / `--git-dir` points outside the active worktree.
        let mut gi = 0usize;
        let mut cross_folder_git = false;
        let check_dir_inside_project = |dir: &str| -> bool {
            if dir.is_empty() || dir.contains('$') || dir.contains('`') {
                return false;
            }
            model.resolve_target(Path::new(dir)).starts_with(&model.project)
        };
        while gi < rest.len() {
            let w = rest[gi];
            if matches!(w, "-C" | "--work-tree" | "--git-dir") {
                let target = rest.get(gi + 1).copied().unwrap_or("");
                if !check_dir_inside_project(target) {
                    cross_folder_git = true;
                }
                gi += 2;
                continue;
            }
            if let Some(target) = w
                .strip_prefix("-C")
                .filter(|s| !s.is_empty())
                .or_else(|| w.strip_prefix("--work-tree="))
                .or_else(|| w.strip_prefix("--git-dir="))
            {
                if !check_dir_inside_project(target) {
                    cross_folder_git = true;
                }
                gi += 1;
                continue;
            }
            if w == "-c" || w == "--config-env" {
                cross_folder_git = true;
                gi += 2;
                continue;
            }
            if w.starts_with("-c") || w.starts_with("--config-env=") {
                cross_folder_git = true;
                gi += 1;
                continue;
            }
            if w.starts_with('-') {
                gi += 1;
                continue;
            }
            break;
        }
        let sub = rest.get(gi).copied().unwrap_or("");
        let sub_args = if gi + 1 <= rest.len() { &rest[gi + 1..] } else { &[] };
        let sub_words = if gi + 1 <= rest_words.len() { &rest_words[gi + 1..] } else { &[] };
        let has_flag = |fs: &[&str]| {
            sub_words.iter().any(|w| !w.quoted && fs.contains(&w.text.as_str()))
        };
        let scoped_in_exclusive_wt =
            opts.exclusive_secondary_worktree && worktree_cmd_clean && !cross_folder_git;
        if has_flag(&["--no-verify"]) {
            consider(ActionKind::BreakGlass {
                command_or_label: full_command.to_owned(),
                info: BreakGlassInfo {
                    category: BreakGlassCategory::IrreversibleExternal,
                    reason: "skips git safety hooks (`--no-verify`)".into(),
                    host_exec: false,
                    hard_block: false,
                },
            });
        }
        match sub {
            "push" => {
                if has_flag(&["--force", "-f", "--force-with-lease", "--force-if-includes", "--delete", "-d", "--mirror"]) {
                    consider(ActionKind::BreakGlass {
                        command_or_label: full_command.to_owned(),
                        info: BreakGlassInfo {
                            category: BreakGlassCategory::IrreversibleExternal,
                            reason: "destructive `git push` rewrites or deletes remote history".into(),
                            host_exec: false,
                            hard_block: false,
                        },
                    });
                } else {
                    consider(ActionKind::ExternalCommand {
                        command: full_command.to_owned(),
                        norm: vec!["git".into(), "push".into()],
                        reason: "`git push` sends commits to a remote repository".into(),
                    });
                }
            }
            "reset" if has_flag(&["--hard", "--merge"]) => {
                if scoped_in_exclusive_wt {
                    consider(ActionKind::ProjectWrite {
                        command: full_command.to_owned(),
                        norm: vec!["git".into(), "reset".into()],
                    });
                } else {
                    consider(ActionKind::BreakGlass {
                        command_or_label: full_command.to_owned(),
                        info: BreakGlassInfo {
                            category: BreakGlassCategory::IrreversibleExternal,
                            reason: "`git reset --hard` irreversibly discards uncommitted work".into(),
                            host_exec: false,
                            hard_block: false,
                        },
                    });
                }
            }
            "clean" => {
                let clean_flags: Vec<&ParsedWord> = sub_words
                    .iter()
                    .take_while(|w| w.quoted || w.text != "--")
                    .collect();
                let has_force = clean_flags.iter().any(|w| {
                    !w.quoted
                        && (w.text == "--force"
                            || (w.text.starts_with('-')
                                && !w.text.starts_with("--")
                                && w.text.contains('f')))
                });
                let deletes_ignored = clean_flags.iter().any(|w| {
                    !w.quoted
                        && w.text.starts_with('-')
                        && !w.text.starts_with("--")
                        && (w.text.contains('x') || w.text.contains('X'))
                });
                if has_force {
                    if scoped_in_exclusive_wt && !deletes_ignored {
                        consider(ActionKind::ProjectWrite {
                            command: full_command.to_owned(),
                            norm: vec!["git".into(), "clean".into()],
                        });
                    } else {
                        let reason = if deletes_ignored {
                            "`git clean -x/-X` irreversibly deletes gitignored files (such as `.env`)"
                        } else {
                            "`git clean -f` deletes untracked files irreversibly"
                        };
                        consider(ActionKind::BreakGlass {
                            command_or_label: full_command.to_owned(),
                            info: BreakGlassInfo {
                                category: BreakGlassCategory::IrreversibleExternal,
                                reason: reason.into(),
                                host_exec: false,
                                hard_block: false,
                            },
                        });
                    }
                }
            }
            "branch" if has_flag(&["-D"]) => {
                consider(ActionKind::BreakGlass {
                    command_or_label: full_command.to_owned(),
                    info: BreakGlassInfo {
                        category: BreakGlassCategory::IrreversibleExternal,
                        reason: "`git branch -D` force-deletes a branch".into(),
                        host_exec: false,
                        hard_block: false,
                    },
                });
            }
            _ => {
                let _ = sub_args;
            }
        }
    }
    if head == "gh" {
        let subs: Vec<&str> = rest_words.iter().filter(|w| !w.text.starts_with('-')).map(|w| w.text.as_str()).collect();
        if subs.contains(&"delete") {
            consider(ActionKind::BreakGlass {
                command_or_label: full_command.to_owned(),
                info: BreakGlassInfo {
                    category: BreakGlassCategory::IrreversibleExternal,
                    reason: "`gh delete` irreversibly deletes a remote resource".into(),
                    host_exec: false,
                    hard_block: false,
                },
            });
        }
        if subs.first().copied() == Some("api") && parsed_http_is_mutating(&rest) {
            consider(ActionKind::BreakGlass {
                command_or_label: full_command.to_owned(),
                info: BreakGlassInfo {
                    category: BreakGlassCategory::IrreversibleExternal,
                    reason: "mutating `gh api` call to remote GitHub state".into(),
                    host_exec: false,
                    hard_block: false,
                },
            });
        }
    }

    // 7. HTTP clients & remote network tools (strictly on parsed URL operands & method flags — never prose!).
    if matches!(head, "curl" | "wget" | "http") {
        let mutating = parsed_http_is_mutating(&rest);
        let mut ports = Vec::new();
        for w in &rest {
            if w.starts_with('-') {
                continue;
            }
            for p in extract_localhost_ports(w) {
                if !ports.contains(&p) {
                    ports.push(p);
                }
            }
        }
        for port in &ports {
            let boundary_protected =
                !service_ports.is_dev_unprotected(*port) && boundary.protected_ports.contains(port);
            if (service_ports.is_prod_protected(*port) || boundary_protected)
                && !service_ports.is_project_trusted(*port)
            {
                if mutating || service_ports.is_strict_infra(*port) || boundary_protected {
                    consider(ActionKind::BreakGlass {
                        command_or_label: full_command.to_owned(),
                        info: BreakGlassInfo {
                            category: BreakGlassCategory::ProdInfra,
                            reason: format!("targets protected local service on localhost:{port}"),
                            host_exec: false,
                            hard_block: false,
                        },
                    });
                }
            }
        }
        let only_trusted_local = !ports.is_empty()
            && ports.iter().all(|p| {
                let boundary_protected =
                    !service_ports.is_dev_unprotected(*p) && boundary.protected_ports.contains(p);
                !boundary_protected
                    && (service_ports.is_project_trusted(*p)
                        || service_ports.is_dev_unprotected(*p)
                        || (service_ports.is_readonly_memory_port(*p) && !mutating))
            });
        if !only_trusted_local {
            consider(ActionKind::ExternalCommand {
                command: full_command.to_owned(),
                norm: vec![head.to_owned()],
                reason: format!("`{head}` makes a network request outside this project's services"),
            });
        }
    } else if matches!(head, "ssh" | "scp" | "sftp" | "nc" | "ncat" | "socat" | "rclone") {
        consider(ActionKind::ExternalCommand {
            command: full_command.to_owned(),
            norm: vec![head.to_owned()],
            reason: format!("`{head}` communicates with an external host or remote"),
        });
    }

    // 8. File write/delete commands evaluated against `SessionAccessModel::evaluate_write_with_opt_ins`.
    if matches!(head, "rm" | "rmdir" | "shred" | "unlink" | "touch" | "mkdir" | "truncate" | "tee" | "chmod" | "chown") {
        for arg in non_flag_args(head, &rest) {
            if arg == "/" || arg == "~" || arg == "~/" || arg == "$HOME" {
                consider(ActionKind::BreakGlass {
                    command_or_label: full_command.to_owned(),
                    info: BreakGlassInfo {
                        category: BreakGlassCategory::IrreversibleExternal,
                        reason: format!("`{head}` targets root or home directory"),
                        host_exec: false,
                        hard_block: false,
                    },
                });
                continue;
            }
            if arg == "-" || arg.starts_with("/dev/") {
                continue;
            }
            if let Some(pf) = boundary.matches_protected_file(arg) {
                consider(ActionKind::BreakGlass {
                    command_or_label: full_command.to_owned(),
                    info: BreakGlassInfo {
                        category: BreakGlassCategory::ProdInfra,
                        reason: format!("modifies protected environment file (`{pf}`)"),
                        host_exec: false,
                        hard_block: false,
                    },
                });
                continue;
            }
            let dec = model.evaluate_write_with_opt_ins(Path::new(arg), sandbox_active_in_process, scratches, opt_ins);
            if let Some(act) = path_decision_to_action(full_command, dec, false, false) {
                consider(act);
            }
        }
    } else if matches!(head, "cp" | "mv" | "install" | "ln") {
        let operands = non_flag_args(head, &rest);
        if operands.len() >= 2 {
            let (srcs, dst) = operands.split_at(operands.len() - 1);
            for s in srcs {
                let dec = if head == "mv" {
                    model.evaluate_write_with_opt_ins(Path::new(s), sandbox_active_in_process, scratches, opt_ins)
                } else {
                    model.evaluate_read_with_opt_ins(Path::new(s), sandbox_active_in_process, scratches, opt_ins)
                };
                if let Some(act) = path_decision_to_action(full_command, dec, head != "mv", false) {
                    consider(act);
                }
            }
            let d = dst[0];
            if let Some(pf) = boundary.matches_protected_file(d) {
                consider(ActionKind::BreakGlass {
                    command_or_label: full_command.to_owned(),
                    info: BreakGlassInfo {
                        category: BreakGlassCategory::ProdInfra,
                        reason: format!("modifies protected environment file (`{pf}`)"),
                        host_exec: false,
                        hard_block: false,
                    },
                });
            } else {
                let dec = model.evaluate_write_with_opt_ins(Path::new(d), sandbox_active_in_process, scratches, opt_ins);
                if let Some(act) = path_decision_to_action(full_command, dec, false, false) {
                    consider(act);
                }
            }
        }
    } else if head == "sed" && rest.iter().any(|w| *w == "-i" || w.starts_with("-i")) {
        // `sed -i`: check path operands for write access.
        for arg in non_flag_args(head, &rest).into_iter().skip(1) {
            if let Some(pf) = boundary.matches_protected_file(arg) {
                consider(ActionKind::BreakGlass {
                    command_or_label: full_command.to_owned(),
                    info: BreakGlassInfo {
                        category: BreakGlassCategory::ProdInfra,
                        reason: format!("modifies protected environment file (`{pf}`)"),
                        host_exec: false,
                        hard_block: false,
                    },
                });
                continue;
            }
            let dec = model.evaluate_write_with_opt_ins(Path::new(arg), sandbox_active_in_process, scratches, opt_ins);
            if let Some(act) = path_decision_to_action(full_command, dec, false, false) {
                consider(act);
            }
        }
    } else if matches!(head, "cat" | "head" | "tail" | "less" | "more" | "wc" | "stat" | "file" | "ls" | "tree" | "diff" | "cmp" | "sha256sum" | "md5sum" | "base64" | "strings" | "od" | "xxd" | "hexdump") {
        // Read-only file commands: evaluate path operands via `SessionAccessModel::evaluate_read_with_opt_ins`.
        for arg in non_flag_args(head, &rest) {
            if arg == "-" {
                continue;
            }
            let dec = model.evaluate_read_with_opt_ins(Path::new(arg), sandbox_active_in_process, scratches, opt_ins);
            if let Some(act) = path_decision_to_action(full_command, dec, true, false) {
                consider(act);
            }
        }
    } else if matches!(head, "grep" | "rg" | "egrep" | "fgrep") {
        // First non-flag operand is the search pattern (unless `-e`/`-f` given); subsequent operands are paths.
        let has_pat_flag = rest.iter().any(|w| matches!(*w, "-e" | "-f" | "--regexp" | "--file"));
        let skip = if has_pat_flag { 0 } else { 1 };
        for arg in non_flag_args(head, &rest).into_iter().skip(skip) {
            if arg == "-" {
                continue;
            }
            let dec = model.evaluate_read_with_opt_ins(Path::new(arg), sandbox_active_in_process, scratches, opt_ins);
            if let Some(act) = path_decision_to_action(full_command, dec, true, false) {
                consider(act);
            }
        }
    } else if head == "find" {
        let mutating = rest.iter().any(|w| matches!(*w, "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir"));
        for w in &rest {
            if w.starts_with('-') || matches!(*w, "!" | "(" | ")") {
                break;
            }
            let dec = if mutating {
                model.evaluate_write_with_opt_ins(Path::new(w), sandbox_active_in_process, scratches, opt_ins)
            } else {
                model.evaluate_read_with_opt_ins(Path::new(w), sandbox_active_in_process, scratches, opt_ins)
            };
            if let Some(act) = path_decision_to_action(full_command, dec, !mutating, false) {
                consider(act);
            }
        }
    } else if !matches!(head, "echo" | "printf" | "true" | "false") {
        // Fallback path-operand check for unlisted shell commands (`sort`, `nl`, `jq`, `tar`, etc.):
        // evaluate explicit path operands targeting scratch-scoped agent runtime dirs or secrets
        // without false-positiving on regexes (`sed '/foo/d'`), prose, or normal repo flags (`git -C /repo`).
        for &arg in &rest {
            let cand = if arg.starts_with('-') {
                match arg.split_once('=') {
                    Some((_, v)) if !v.is_empty() => v,
                    _ => continue,
                }
            } else {
                arg
            };
            if !(cand.starts_with('/')
                || cand.starts_with("~/")
                || cand == "~"
                || cand.starts_with("$HOME/")
                || cand == "$HOME"
                || cand.starts_with("${HOME}/")
                || cand == "${HOME}"
                || cand.starts_with("../"))
            {
                continue;
            }
            let p = Path::new(cand);
            if model.touches_protected_runtime_or_secret(p) {
                let dec = model.evaluate_read_with_opt_ins(p, sandbox_active_in_process, scratches, opt_ins);
                if let Some(act) = path_decision_to_action(full_command, dec, true, false) {
                    consider(act);
                }
            }
        }
    }

    worst
}

/// Extract non-flag positional operands for common POSIX file commands (skipping flags & flag values).
fn non_flag_args<'a>(head: &str, args: &[&'a str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut after_dd = false;
    while i < args.len() {
        let a = args[i];
        if !after_dd && a == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && a.starts_with('-') && a.len() > 1 {
            let takes_val = match head {
                "head" | "tail" => matches!(a, "-n" | "-c"),
                "grep" | "rg" | "egrep" | "fgrep" => matches!(a, "-e" | "-f" | "-m" | "-A" | "-B" | "-C" | "-g" | "-t" | "-T" | "--glob" | "--type" | "--regexp" | "--file"),
                "chmod" | "chown" => matches!(a, "--reference"),
                "truncate" => matches!(a, "-s" | "--size" | "-r" | "--reference"),
                "mkdir" => matches!(a, "-m" | "--mode"),
                "sed" => matches!(a, "-e" | "-f"),
                _ => false,
            };
            i += if takes_val { 2 } else { 1 };
            continue;
        }
        // For `chmod` / `chown`, the very first positional argument is the mode/owner, not a file path.
        if matches!(head, "chmod" | "chown") && out.is_empty() && !a.contains('/') && !Path::new(a).exists() {
            // Skip mode/owner spec, collect subsequent paths.
            let mut rest_paths = Vec::new();
            for &p in &args[i + 1..] {
                if after_dd || !p.starts_with('-') {
                    rest_paths.push(p);
                }
            }
            return rest_paths;
        }
        out.push(a);
        i += 1;
    }
    out
}

/// Known multi-subcommand CLIs.
///
/// Only these programs capture a 2-word `[prog, subcommand]` prefix rule, and when no valid
/// subcommand verb is present, `chips_for_action_with_opts(..., true)` refuses to emit an
/// over-broad bare 1-word chip (e.g. never `Always allow "docker …"`, `"systemctl …"`, `"aws …"`,
/// `"cargo …"`, or `"git …"`). Single-command tools (`ffprobe`, `ffmpeg`, `identify`, `magick`,
/// `jq`, etc.) always normalize to `[prog]`.
pub const SUBCOMMAND_PROGS: &[&str] = &[
    "git", "cargo", "npm", "pnpm", "yarn", "bun", "pip", "pip3", "uv", "poetry",
    "docker", "podman", "kubectl", "helm", "terraform", "tofu", "aws", "gcloud", "az",
    "systemctl", "journalctl", "pacman", "apt", "apt-get", "dnf", "brew", "nix",
    "rustup", "mise", "gh", "go", "dotnet", "composer", "bundle", "gem", "mix",
    "swift", "jj", "hg", "svn", "tmux", "ip", "nmcli", "flatpak", "snap", "virsh",
    "zpool", "zfs", "btrfs",
];

fn is_subcommand_token(w: &ParsedWord) -> bool {
    !w.quoted
        && !w.text.is_empty()
        && w.text.len() <= 32
        && w.text.as_bytes()[0].is_ascii_lowercase()
        && w.text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Principled command-prefix normalizer (`perm-scratch-and-chips` ON):
/// - Unwraps transparent prefixes (`env`, `command`, `nice`, `ionice`, `nohup`, `time`) and `KEY=VAL`.
/// - For `SUBCOMMAND_PROGS`, skips known leading global flags (including value-taking pairs like
///   `git -C <dir>`, `-c <k=v>`, `--git-dir <dir>`, `--work-tree <dir>`, `--namespace <ns>`,
///   `cargo +<toolchain>`, `systemctl --user`/`--system`, `docker --context <c>`) and captures
///   the first positional token ONLY if `is_subcommand_token` holds.
/// - For single-command tools (`ffprobe`, `ffmpeg`, `identify`, `magick`, etc.), always returns `[head]`.
fn command_norm_v2(cmds: &[ParsedCommand]) -> Vec<String> {
    let Some(first) = cmds.first() else { return Vec::new() };
    let mut k = 0usize;
    while k < first.words.len() {
        let w = first.words[k].text.as_str();
        if matches!(w, "env" | "command" | "nice" | "ionice" | "nohup" | "time") {
            k += 1;
            while k < first.words.len() {
                let fw = first.words[k].text.as_str();
                if matches!(fw, "-n" | "-c" | "-u") {
                    k += 2;
                    continue;
                }
                if fw.starts_with('-') || (!first.words[k].quoted && fw.contains('=') && !fw.starts_with('=')) {
                    k += 1;
                    continue;
                }
                break;
            }
            continue;
        }
        if !first.words[k].quoted && w.contains('=') && !w.starts_with('=') {
            k += 1;
            continue;
        }
        break;
    }
    let Some(h) = first.words.get(k) else { return Vec::new() };
    let head = Path::new(&h.text)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&h.text)
        .to_owned();
    if !SUBCOMMAND_PROGS.contains(&head.as_str()) {
        return vec![head];
    }
    let rest = &first.words[k + 1..];
    let mut i = 0usize;
    while i < rest.len() {
        let w = &rest[i];
        let t = w.text.as_str();
        if t == "--" {
            return vec![head];
        }
        if head == "cargo" && !w.quoted && t.starts_with('+') && t.len() > 1 {
            i += 1;
            continue;
        }
        if t.starts_with('-') {
            let takes_val = match head.as_str() {
                "git" => matches!(
                    t,
                    "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--super-prefix" | "--config-env"
                ),
                "cargo" => matches!(t, "--manifest-path" | "--target-dir" | "-Z" | "--config" | "--color"),
                "systemctl" | "journalctl" => matches!(t, "-H" | "--host" | "-M" | "--machine" | "--root"),
                "docker" | "podman" => matches!(t, "-H" | "--host" | "--context" | "-c" | "--config" | "-l" | "--log-level"),
                "kubectl" | "helm" => matches!(t, "--context" | "-n" | "--namespace" | "--kubeconfig" | "--cluster" | "--user"),
                "npm" | "pnpm" | "yarn" | "uv" | "pip" | "pip3" => {
                    matches!(t, "--prefix" | "-C" | "--directory" | "--project" | "--python" | "--config-file")
                }
                "aws" => matches!(t, "--profile" | "--region" | "--endpoint-url" | "--output"),
                _ => false,
            };
            i += if takes_val { 2 } else { 1 };
            continue;
        }
        if is_subcommand_token(w) {
            return vec![head, w.text.clone()];
        }
        return vec![head];
    }
    vec![head]
}

/// Extract a clean capability/command prefix norm (`[prog, sub]` or `[prog]`) without widening shells/interpreters/`gh`.
fn command_norm(cmds: &[ParsedCommand]) -> Vec<String> {
    const NO_WIDEN: &[&str] = &[
        "sh", "bash", "zsh", "dash", "fish", "ksh", "csh", "tcsh",
        "python", "python2", "python3", "node", "nodejs", "ruby", "perl", "php", "lua", "awk", "gawk",
        "gh", "curl", "wget", "rm", "git", "env", "find",
    ];
    let Some(first) = cmds.first() else { return Vec::new() };
    let mut k = 0;
    while k < first.words.len() && matches!(first.words[k].text.as_str(), "env" | "command" | "nice" | "ionice" | "nohup") {
        k += 1;
    }
    let Some(h) = first.words.get(k) else { return Vec::new() };
    let head = Path::new(&h.text).file_name().and_then(|n| n.to_str()).unwrap_or(&h.text).to_owned();
    if NO_WIDEN.contains(&head.as_str()) {
        if head == "git" {
            if let Some(sub) = first.words[k + 1..].iter().find(|w| !w.text.starts_with('-')) {
                return vec![head, sub.text.clone()];
            }
        }
        return vec![head];
    }
    if let Some(sub) = first.words.get(k + 1).filter(|w| !w.text.starts_with('-') && !w.text.contains('/')) {
        vec![head, sub.text.clone()]
    } else {
        vec![head]
    }
}

/// Test convenience wrapper for classifying with an empty [`ProtectedBoundaryConfig`].
/// Production callers MUST call [`classify_action_full`] with an explicit `&ProtectedBoundaryConfig`.
#[cfg(test)]
pub fn classify_action(
    subject: &crate::risk::Subject,
    model: &SessionAccessModel,
    service_ports: &ServicePorts,
    sandbox_active_in_process: bool,
) -> ClassifiedAction {
    classify_action_with_opts(subject, model, service_ports, sandbox_active_in_process, &[], false)
}

/// Test convenience wrapper with scratch carve-outs and principled command-prefix normalization.
/// Production callers MUST call [`classify_action_full`] with an explicit `&ProtectedBoundaryConfig`.
#[cfg(test)]
pub fn classify_action_with_opts(
    subject: &crate::risk::Subject,
    model: &SessionAccessModel,
    service_ports: &ServicePorts,
    sandbox_active_in_process: bool,
    scratches: &[SessionScratch],
    improved_chips: bool,
) -> ClassifiedAction {
    let empty_boundary = ProtectedBoundaryConfig::default();
    classify_action_full(
        subject,
        model,
        service_ports,
        sandbox_active_in_process,
        &BoundaryOptions {
            scratches,
            improved_chips,
            exclusive_secondary_worktree: false,
            opt_ins: SessionOptIns::default(),
            protected_boundary: &empty_boundary,
        },
    )
}

/// Full policy classifier supporting per-session scratch carve-outs, exclusive secondary-worktree
/// git resets/cleans, rendered-page opt-ins, and required Gateway-state [`ProtectedBoundaryConfig`].
pub fn classify_action_full(
    subject: &crate::risk::Subject,
    model: &SessionAccessModel,
    service_ports: &ServicePorts,
    sandbox_active_in_process: bool,
    opts: &BoundaryOptions<'_>,
) -> ClassifiedAction {
    let scratches = opts.scratches;
    let opt_ins = &opts.opt_ins;
    let boundary = opts.protected_boundary;
    match subject {
        crate::risk::Subject::Read(paths) => {
            let text = format!("read {}", paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "));
            let mut outside_paths = Vec::new();
            let mut first_suggested: Option<PathBuf> = None;
            for p in paths {
                match model.evaluate_read_with_opt_ins(p, sandbox_active_in_process, scratches, opt_ins) {
                    PathDecision::HardBlock { reason } => {
                        return ClassifiedAction {
                            text: text.clone(),
                            kind: ActionKind::HardBlock { command_or_label: text, reason },
                        };
                    }
                    PathDecision::SecretManualApproval { reason } => {
                        return ClassifiedAction {
                            text: text.clone(),
                            kind: ActionKind::BreakGlass {
                                command_or_label: text,
                                info: BreakGlassInfo {
                                    category: BreakGlassCategory::Secrets,
                                    reason,
                                    host_exec: false,
                                    hard_block: false,
                                },
                            },
                        };
                    }
                    PathDecision::Outside { path, suggested_folder, .. } => {
                        if first_suggested.is_none() {
                            first_suggested = Some(suggested_folder);
                        }
                        outside_paths.push(path);
                    }
                    PathDecision::Allow => {}
                    _ => {}
                }
            }
            if outside_paths.is_empty() {
                ClassifiedAction { text, kind: ActionKind::ProjectRead }
            } else {
                let suggested = first_suggested.unwrap_or_else(|| outside_paths[0].clone());
                ClassifiedAction {
                    text,
                    kind: ActionKind::OutsideRead { paths: outside_paths, suggested_folder: suggested },
                }
            }
        }
        crate::risk::Subject::Edit(paths) => {
            let text = format!("edit {}", paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "));
            for p in paths {
                let abs = if p.is_absolute() { p.clone() } else { model.project.join(p) };
                if let Some(pf) = boundary.matches_protected_file(&abs.to_string_lossy()) {
                    return ClassifiedAction {
                        text: text.clone(),
                        kind: ActionKind::BreakGlass {
                            command_or_label: text,
                            info: BreakGlassInfo {
                                category: BreakGlassCategory::ProdInfra,
                                reason: format!("modifies protected environment file (`{pf}`)"),
                                host_exec: false,
                                hard_block: false,
                            },
                        },
                    };
                }
                let dec = model.evaluate_write_with_opt_ins(&abs, sandbox_active_in_process, scratches, opt_ins);
                if let Some(kind) = path_decision_to_action(&text, dec, false, false) {
                    return ClassifiedAction { text, kind };
                }
            }
            ClassifiedAction { text, kind: ActionKind::ProjectEdit }
        }
        crate::risk::Subject::Mcp { server, tool } => {
            let text = format!("{server} / {tool}");
            let is_builtin_safe = server == crate::services::tool::SERVER_NAME
                || (server == "dt" && matches!(tool.as_str(), "search" | "express"));
            if is_builtin_safe {
                ClassifiedAction {
                    text,
                    kind: ActionKind::BuiltInPioneerMcp { server: server.clone(), tool: tool.clone() },
                }
            } else {
                ClassifiedAction {
                    text,
                    kind: ActionKind::ExternalMcp { server: server.clone(), tool: tool.clone() },
                }
            }
        }
        crate::risk::Subject::Command(cmd) => {
            let parsed = lex_shell(cmd);
            let mut worst: Option<ActionKind> = None;
            let worktree_cmd_clean = command_line_allows_exclusive_worktree_downgrade(&parsed);
            for pc in &parsed {
                if let Some(act) = evaluate_parsed_command(
                    pc,
                    cmd,
                    model,
                    service_ports,
                    sandbox_active_in_process,
                    boundary,
                    opts,
                    worktree_cmd_clean,
                ) {
                    if worst.as_ref().is_none_or(|w| action_severity(&act) > action_severity(w)) {
                        worst = Some(act);
                    }
                }
            }
            if let Some(kind) = worst {
                return ClassifiedAction { text: cmd.clone(), kind };
            }
            let norm = if opts.improved_chips { command_norm_v2(&parsed) } else { command_norm(&parsed) };
            ClassifiedAction {
                text: cmd.clone(),
                kind: ActionKind::LocalWorkspaceCommand { command: cmd.clone(), norm },
            }
        }
    }
}

/// Build clean Application Grant `Scope` chips offered on a prompt card.
pub fn chips_for_action(kind: &ActionKind) -> Vec<wire::perms::RuleChip> {
    chips_for_action_with_opts(kind, false)
}

/// Build clean Application Grant `Scope` chips with `perm-scratch-and-chips` hardening:
/// when `improved_chips == true`, NEVER emits a bare 1-word chip for any `SUBCOMMAND_PROGS` CLI
/// (e.g. `docker`, `systemctl`, `aws`, `cargo`, `git`), preventing over-broad rules.
pub fn chips_for_action_with_opts(kind: &ActionKind, improved_chips: bool) -> Vec<wire::perms::RuleChip> {
    use wire::perms::RuleChip;
    const NO_PREFIX: &[&str] = &[
        "sh", "bash", "zsh", "dash", "fish", "ksh", "csh", "tcsh",
        "python", "python2", "python3", "node", "nodejs", "ruby", "perl", "php", "lua", "awk", "gawk",
        "gh", "rm", "env", "find",
    ];
    match kind {
        ActionKind::ProjectRead
        | ActionKind::ProjectEdit
        | ActionKind::OutsideRead { .. }
        | ActionKind::OutsideWrite { .. }
        | ActionKind::OutsideExec { .. }
        | ActionKind::BuiltInPioneerMcp { .. }
        | ActionKind::HardBlock { .. }
        | ActionKind::BreakGlass { .. } => Vec::new(),
        ActionKind::ExternalMcp { server, tool } => vec![
            RuleChip { label: format!("{server} / {tool}"), scope: Scope::McpTool { server: server.clone(), tool: tool.clone() }, disabled: false },
            RuleChip { label: format!("all tools on {server}"), scope: Scope::McpServer { server: server.clone() }, disabled: false },
        ],
        ActionKind::LocalWorkspaceCommand { norm, .. }
        | ActionKind::ProjectWrite { norm, .. }
        | ActionKind::ExternalCommand { norm, .. } => {
            let prog = norm.first().map(String::as_str).unwrap_or("");
            if prog.is_empty() || NO_PREFIX.contains(&prog) {
                Vec::new()
            } else if norm.len() >= 2 {
                vec![RuleChip { label: format!("{} …", norm.join(" ")), scope: Scope::Prefix { words: norm.clone() }, disabled: false }]
            } else if (!improved_chips && prog != "git") || (improved_chips && !SUBCOMMAND_PROGS.contains(&prog)) {
                vec![RuleChip { label: format!("{prog} …"), scope: Scope::Prefix { words: vec![prog.to_owned()] }, disabled: false }]
            } else {
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod v10_policy_tests {
    use super::*;
    use crate::policy::{BoundaryTriager, RiskTriager, TriageContext, TriageDecision};
    use wire::perms::DiskAccess;

    fn test_model(project: &Path, mailbox: Option<&Path>, home: &Path) -> SessionAccessModel {
        SessionAccessModel::for_session(project, &[], &[], &[], mailbox, &[], &[], home)
    }

    fn triage_cmd(cmd: &str, model: &SessionAccessModel, sandbox_in_proc: bool) -> TriageDecision {
        let ports = ServicePorts::default();
        let perms = wire::perms::Permissions::default();
        let agent = wire::AgentId("test-agent".into());
        let subj = crate::risk::Subject::Command(cmd.into());
        let action = classify_action(&subj, model, &ports, sandbox_in_proc);
        let ctx = TriageContext {
            session_id: "sess-1",
            agent_id: &agent,
            folder: &model.project,
            projects: &[],
            service_ports: &ports,
            sandbox: if sandbox_in_proc { wire::perms::SandboxKind::Landlock } else { wire::perms::SandboxKind::None },
            sandbox_intentionally_off: !sandbox_in_proc,
            sandbox_active_in_process: sandbox_in_proc,
            accept_all_enabled: false,
            policy: &perms,
            action: &action,
            improved_chips: false,
        };
        BoundaryTriager.triage(&ctx)
    }

    #[test]
    fn os_temp_subpaths_auto_allow_while_temp_root_itself_halts_on_manual_approval() {
        let project = PathBuf::from("/tmp/pioneer-temp-parity-proj");
        let home = PathBuf::from("/home/testuser");
        let model = test_model(&project, None, &home);

        assert!(matches!(
            triage_cmd("rm -rf /tmp/pioneer-dx-data", &model, true),
            TriageDecision::Allow { by: wire::perms::AnsweredBy::ProjectDefault, .. }
        ));
        assert!(matches!(
            triage_cmd("rm -rf /var/tmp/build-cache", &model, true),
            TriageDecision::Allow { by: wire::perms::AnsweredBy::ProjectDefault, .. }
        ));
        assert!(matches!(
            triage_cmd("rm -rf /tmp", &model, true),
            TriageDecision::Prompt { break_glass: Some(_), .. }
        ));
        assert!(matches!(
            triage_cmd("rm -rf /var/tmp", &model, true),
            TriageDecision::Prompt { break_glass: Some(_), .. }
        ));
    }

    #[test]
    fn shell_lexer_tier_a_and_b_prose_passes_while_embedded_substitutions_halt() {
        let project = PathBuf::from("/tmp/pioneer-lex-proj");
        let mailbox = PathBuf::from("/tmp/pioneer-lex-mail");
        let home = PathBuf::from("/home/testuser");
        let model = test_model(&project, Some(&mailbox), &home);

        // Tier A quoted heredoc writing to Pioneer mailbox containing every scary word -> auto-allows!
        let mail_cmd = format!(
            "cat <<'EOF' > {}/to-supervisor/note.md\nFixed sudo, ~/.ssh/id_rsa, .env, http://127.0.0.1:8701, deploy/promote prod, prod.env\n$(cat /etc/shadow)\nEOF",
            mailbox.display()
        );
        assert!(
            matches!(triage_cmd(&mail_cmd, &model, true), TriageDecision::Allow { .. }),
            "Tier A quoted heredoc prose must auto-allow"
        );
        // With OS file protection OFF, LocalWorkspaceCommand prompts cleanly instead of silently auto-allowing.
        assert!(
            matches!(triage_cmd(&mail_cmd, &model, false), TriageDecision::Prompt { break_glass: None, .. }),
            "Tier A quoted heredoc command prompts cleanly (not BreakGlass) when OS protection is Off"
        );

        // Tier B double-quoted commit message mentioning sudo/.env/.ssh/:8701 -> auto-allows when guarded!
        let commit_cmd = r#"git commit -m "Harden sudo, .env, ~/.ssh, :8701, and deploy/promote prod""#;
        assert!(matches!(triage_cmd(commit_cmd, &model, true), TriageDecision::Allow { .. }));
        assert!(matches!(triage_cmd(commit_cmd, &model, false), TriageDecision::Prompt { break_glass: None, .. }));

        // Tier B double-quoted string with embedded `$(cat ~/.ssh/id_rsa)` -> HALTS!
        let sneaky_ssh = r#"echo "leaked: $(cat ~/.ssh/id_rsa)""#;
        // Sandboxed: hard non-approvable block (hard_block == true)!
        match triage_cmd(sneaky_ssh, &model, true) {
            TriageDecision::Prompt { break_glass: Some(bg), .. } => assert!(bg.hard_block, "sandboxed ~/.ssh must hard-block"),
            other => panic!("expected HardBlock on sandboxed $(cat ~/.ssh/id_rsa), got {other:?}"),
        }
        // Unsandboxed: manual approval (hard_block == false)!
        match triage_cmd(sneaky_ssh, &model, false) {
            TriageDecision::Prompt { break_glass: Some(bg), .. } => {
                assert!(!bg.hard_block);
                assert_eq!(bg.category, BreakGlassCategory::Secrets);
            }
            other => panic!("expected SecretManualApproval on unsandboxed $(cat ~/.ssh/id_rsa), got {other:?}"),
        }

        // Tier B unquoted heredoc with embedded `$(cat /etc/shadow)` -> HALTS!
        let sneaky_hd = "cat <<EOF > /tmp/pioneer-lex-proj/out.txt\n$(cat /etc/shadow)\nEOF";
        assert!(matches!(
            triage_cmd(sneaky_hd, &model, true),
            TriageDecision::Prompt { break_glass: Some(_), .. }
        ));

        // Real Tier C `deploy/promote prod` -> HALTS as ProdInfra when configured in ProtectedBoundaryConfig!
        let boundary = ProtectedBoundaryConfig {
            protected_deploy_scripts: vec!["deploy/promote prod".into()],
            ..Default::default()
        };
        let act_deploy = classify_action_full(
            &crate::risk::Subject::Command("./deploy/promote prod".into()),
            &model,
            &ServicePorts::default(),
            true,
            &BoundaryOptions::new(&boundary),
        );
        assert!(matches!(
            act_deploy.kind,
            ActionKind::BreakGlass { info, .. } if info.category == BreakGlassCategory::ProdInfra
        ));

        // Real Tier C mutating localhost:8701 -> HALTS as ProdInfra!
        assert!(matches!(
            triage_cmd("curl -X POST http://127.0.0.1:8701/wipe", &model, true),
            TriageDecision::Prompt { break_glass: Some(bg), .. } if bg.category == BreakGlassCategory::ProdInfra
        ));
    }

    #[test]
    fn outside_read_badge_is_never_changes_something_and_offers_honest_inline_folder_grant() {
        let project = PathBuf::from("/tmp/pioneer-badge-proj");
        let home = PathBuf::from("/home/testuser");
        let model = test_model(&project, None, &home);
        let ports = ServicePorts::default();
        let perms = wire::perms::Permissions::default();
        let agent = wire::AgentId("test-agent".into());
        let subj = crate::risk::Subject::Read(vec![PathBuf::from("/home/testuser/Documents/spec.md")]);

        for sandbox_in_proc in [true, false] {
            let action = classify_action(&subj, &model, &ports, sandbox_in_proc);
            let ctx = TriageContext {
                session_id: "sess-1",
                agent_id: &agent,
                folder: &project,
                projects: &[],
                service_ports: &ports,
                sandbox: if sandbox_in_proc { wire::perms::SandboxKind::Landlock } else { wire::perms::SandboxKind::None },
                sandbox_intentionally_off: !sandbox_in_proc,
                sandbox_active_in_process: sandbox_in_proc,
                accept_all_enabled: false,
                policy: &perms,
                action: &action,
                improved_chips: false,
            };
            match BoundaryTriager.triage(&ctx) {
                TriageDecision::Prompt { card, break_glass, folder_grant } => {
                    assert!(break_glass.is_none());
                    assert_eq!(card.badge(), wire::perms::READS_OUTSIDE_WORDS);
                    assert_ne!(card.badge(), "Changes something");
                    let fg = folder_grant.expect("outside read must offer inline folder grant");
                    assert_eq!(fg.suggested_path, "/home/testuser/Documents");
                    assert_eq!(fg.default_access, DiskAccess::READ);
                    assert_eq!(fg.sandbox_active_in_process, sandbox_in_proc);
                }
                other => panic!("expected Prompt for outside read, got {other:?}"),
            }
        }
    }

    #[test]
    fn per_session_scratch_allows_own_subpaths_and_protects_root_excluded_siblings_and_escapes() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!("pioneer-scratch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = home.join("proj");
        let agent_home = home.join(".agent-demo");
        let iso_dir = base.join("iso-agent");
        let outside = base.join("outside");
        let sid = "12345678-0000-40cb-a718-000000000001";
        let other_sid = "11111111-2222-3333-4444-555555555555";

        let own_brain = agent_home.join("cli/brain").join(sid);
        let own_scratch = own_brain.join("scratch");
        let own_sysgen = own_brain.join(".system_generated");
        let other_brain = agent_home.join("cli/brain").join(other_sid);
        let other_scratch = other_brain.join("scratch");
        let iso_brain = iso_dir.join("app/brain").join(sid);
        for d in [&proj, &own_scratch, &own_sysgen, &other_scratch, &iso_brain, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        let sibling_secret = other_scratch.join("secret.txt");
        let sysgen_log = own_sysgen.join("log.jsonl");
        std::fs::write(&sibling_secret, "sibling-secret").unwrap();
        std::fs::write(&sysgen_log, "{\"event\":1}\n").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, own_scratch.join("escape")).unwrap();
            std::os::unix::fs::symlink(&sibling_secret, own_scratch.join("link-to-sibling.txt")).unwrap();
            std::os::unix::fs::symlink(&sysgen_log, own_scratch.join("link-to-sysgen.jsonl")).unwrap();
        }

        let fp = agent_slots::RuntimeFootprint {
            home_rw: &[".agent-demo"],
            home_ro: &[],
            isolated_rw: &[],
            isolated_ro: &[],
            env_override: None,
            shared_ro: &[],
            session_scratch_home: &[".agent-demo/cli/brain/{session_id}"],
            session_scratch_isolated: &["app/brain/{session_id}"],
            session_scratch_exclude: &[".system_generated"],
        };

        // 1. Strict session ID validation fails closed on traversal/special chars/empty/overlong.
        assert!(crate::sandbox::is_valid_session_scratch_id(sid));
        for bad in ["", ".", "..", "../escape", "a/b", "a b", &"x".repeat(129)] {
            assert!(!crate::sandbox::is_valid_session_scratch_id(bad), "must reject {bad:?}");
            assert!(crate::sandbox::resolve_session_scratch(fp, None, &home, Some(bad)).is_empty());
        }

        // 2. Prod layout (`isolated_dir == None`):
        let model = SessionAccessModel::for_session(
            &proj,
            &[],
            std::slice::from_ref(&agent_home),
            &[],
            None,
            &[],
            &[],
            &home,
        )
        .with_scratch_scoped_runtime(crate::sandbox::footprint_has_session_scratch(fp));
        let scratches = crate::sandbox::resolve_session_scratch(fp, None, &home, Some(sid));
        assert_eq!(scratches.len(), 1);

        // Own scratch subpath -> Allow for BOTH read and write (when scratches supplied),
        // and prompted when scratches are empty (e.g. spoofed sibling req.session_id -> raw_wire_sid = None)!
        let frame_path = own_scratch.join("frame_001.png");
        assert_eq!(model.evaluate_write_with_scratch(&frame_path, true, &scratches), PathDecision::Allow);
        assert_eq!(model.evaluate_read_with_scratch(&frame_path, true, &scratches), PathDecision::Allow);
        assert!(matches!(model.evaluate_write(&frame_path, true), PathDecision::RuntimeRwPrompt { .. }));
        assert!(matches!(model.evaluate_read(&frame_path, true), PathDecision::Outside { .. }));

        // Shell `mkdir -p`, write redirect, AND read (`cat`) inside own scratch -> LocalWorkspaceCommand!
        let ports = ServicePorts::default();
        let cmd_ok = format!(
            "mkdir -p {} && echo hi > {} && cat {}",
            own_scratch.join("frames").display(),
            frame_path.display(),
            frame_path.display()
        );
        let act_ok = classify_action_with_opts(&crate::risk::Subject::Command(cmd_ok), &model, &ports, true, &scratches, true);
        assert!(matches!(act_ok.kind, ActionKind::LocalWorkspaceCommand { .. }), "got {act_ok:?}");
        let read_ok = classify_action_with_opts(
            &crate::risk::Subject::Read(vec![frame_path.clone()]),
            &model,
            &ports,
            true,
            &scratches,
            true,
        );
        assert_eq!(read_ok.kind, ActionKind::ProjectRead);

        // Root itself (`rm -rf brain/<sid>`) MUST STILL prompt (`r != s.root`)!
        assert!(matches!(
            model.evaluate_write_with_scratch(&own_brain, true, &scratches),
            PathDecision::RuntimeRwPrompt { .. }
        ));

        // `.system_generated/` transcripts MUST STAY PROTECTED for BOTH read AND write!
        assert!(matches!(
            model.evaluate_write_with_scratch(&own_sysgen.join("logs/transcript.jsonl"), true, &scratches),
            PathDecision::RuntimeRwPrompt { .. }
        ));
        assert!(matches!(
            model.evaluate_read_with_scratch(&own_sysgen.join("logs/transcript.jsonl"), true, &scratches),
            PathDecision::Outside { .. }
        ));

        // Another chat's brain dir MUST STAY PROTECTED for BOTH read AND write!
        assert!(matches!(
            model.evaluate_write_with_scratch(&other_brain.join("scratch/evil.sh"), true, &scratches),
            PathDecision::RuntimeRwPrompt { .. }
        ));
        assert!(matches!(
            model.evaluate_read_with_scratch(&other_brain.join("scratch/evil.sh"), true, &scratches),
            PathDecision::Outside { .. }
        ));

        // Symlinks inside own scratch pointing outside, to a sibling session, or to own
        // `.system_generated/` MUST NOT auto-allow for read or write!
        #[cfg(unix)]
        {
            for sym in [
                own_scratch.join("escape/pwned.txt"),
                own_scratch.join("link-to-sibling.txt"),
                own_scratch.join("link-to-sysgen.jsonl"),
            ] {
                assert!(
                    !matches!(model.evaluate_write_with_scratch(&sym, true, &scratches), PathDecision::Allow),
                    "symlink write MUST NOT auto-allow: {}",
                    sym.display()
                );
                assert!(
                    matches!(model.evaluate_read_with_scratch(&sym, true, &scratches), PathDecision::Outside { .. }),
                    "symlink read MUST prompt Outside: {}",
                    sym.display()
                );
            }
        }

        // `~/.gemini/config`, `~/.gemini/settings.json`, and auth/secret files stay prompted or hard-blocked!
        let gemini_cfg = home.join(".gemini/config");
        let gemini_settings = home.join(".gemini/settings.json");
        let ssh_key = home.join(".ssh/id_rsa");
        std::fs::create_dir_all(&gemini_cfg).unwrap();
        std::fs::create_dir_all(ssh_key.parent().unwrap()).unwrap();
        std::fs::write(gemini_cfg.join("hooks.json"), "{}").unwrap();
        std::fs::write(&gemini_settings, "{}").unwrap();
        std::fs::write(&ssh_key, "KEY").unwrap();
        let ag_fp = agent_slots::RuntimeFootprint {
            home_rw: &[".gemini/antigravity-cli"],
            home_ro: &[".gemini/config", ".gemini/settings.json"],
            isolated_rw: &[],
            isolated_ro: &[],
            env_override: None,
            shared_ro: &[],
            session_scratch_home: &[".gemini/antigravity-cli/brain/{session_id}"],
            session_scratch_isolated: &["gemini/app/brain/{session_id}"],
            session_scratch_exclude: &[".system_generated"],
        };
        let ag_model = SessionAccessModel::for_session(
            &proj,
            &[],
            &[home.join(".gemini/antigravity-cli")],
            &[gemini_cfg.clone(), gemini_settings.clone()],
            None,
            &[],
            &[],
            &home,
        )
        .with_scratch_scoped_runtime(crate::sandbox::footprint_has_session_scratch(ag_fp));
        let ag_scratches = crate::sandbox::resolve_session_scratch(ag_fp, None, &home, Some(sid));
        let ag_own_scratch = home.join(".gemini/antigravity-cli/brain").join(sid).join("scratch/notes.md");
        let ag_sibling_scratch = home.join(".gemini/antigravity-cli/brain").join(other_sid).join("scratch/x");
        std::fs::create_dir_all(ag_own_scratch.parent().unwrap()).unwrap();
        std::fs::create_dir_all(ag_sibling_scratch.parent().unwrap()).unwrap();
        std::fs::write(&ag_own_scratch, "ok\n").unwrap();
        std::fs::write(&ag_sibling_scratch, "secret\n").unwrap();
        assert_eq!(ag_model.evaluate_read_with_scratch(&ag_own_scratch, true, &ag_scratches), PathDecision::Allow);
        assert_eq!(ag_model.evaluate_write_with_scratch(&ag_own_scratch, true, &ag_scratches), PathDecision::Allow);
        assert!(matches!(ag_model.evaluate_read_with_scratch(&gemini_cfg.join("hooks.json"), true, &ag_scratches), PathDecision::Outside { .. }));
        assert!(matches!(ag_model.evaluate_write_with_scratch(&gemini_cfg.join("hooks.json"), true, &ag_scratches), PathDecision::SecurityConfigManualApproval { .. }));
        assert!(matches!(ag_model.evaluate_read_with_scratch(&gemini_settings, true, &ag_scratches), PathDecision::Outside { .. }));
        assert!(matches!(ag_model.evaluate_write_with_scratch(&gemini_settings, true, &ag_scratches), PathDecision::SecurityConfigManualApproval { .. }));
        assert!(matches!(ag_model.evaluate_read_with_scratch(&ssh_key, true, &ag_scratches), PathDecision::HardBlock { .. }));
        assert!(matches!(ag_model.evaluate_write_with_scratch(&ssh_key, true, &ag_scratches), PathDecision::HardBlock { .. }));

        // Unlisted shell commands (`sort`, `nl`, `jq`, `tar`) referencing sibling scratch via `~` or
        // absolute path MUST prompt OutsideRead, while own scratch auto-allows!
        let sort_sibling_tilde = classify_action_with_opts(
            &crate::risk::Subject::Command(format!("sort ~/.gemini/antigravity-cli/brain/{other_sid}/scratch/x")),
            &ag_model,
            &ports,
            true,
            &ag_scratches,
            true,
        );
        assert!(
            matches!(sort_sibling_tilde.kind, ActionKind::OutsideRead { .. }),
            "sort on sibling scratch MUST prompt OutsideRead, got {sort_sibling_tilde:?}"
        );
        let sort_own = classify_action_with_opts(
            &crate::risk::Subject::Command(format!("sort ~/.gemini/antigravity-cli/brain/{sid}/scratch/notes.md")),
            &ag_model,
            &ports,
            true,
            &ag_scratches,
            true,
        );
        assert!(
            matches!(sort_own.kind, ActionKind::LocalWorkspaceCommand { .. }),
            "sort on own scratch MUST auto-allow, got {sort_own:?}"
        );
        let sed_regex = classify_action_with_opts(
            &crate::risk::Subject::Command("sed '/^foo/d' README.md".into()),
            &ag_model,
            &ports,
            true,
            &ag_scratches,
            true,
        );
        assert!(
            matches!(sed_regex.kind, ActionKind::LocalWorkspaceCommand { .. }),
            "sed regex MUST NOT false-positive, got {sed_regex:?}"
        );

        // 3. Isolated Test layout (`isolated_dir == Some(&iso_dir)`):
        let iso_model = SessionAccessModel::for_session(
            &proj,
            &[],
            std::slice::from_ref(&iso_dir),
            &[],
            None,
            &[],
            &[],
            &home,
        )
        .with_scratch_scoped_runtime(crate::sandbox::footprint_has_session_scratch(fp));
        let iso_scratches = crate::sandbox::resolve_session_scratch(fp, Some(&iso_dir), &home, Some(sid));
        assert_eq!(
            iso_model.evaluate_write_with_scratch(&iso_brain.join("scratch/clip.mp4"), true, &iso_scratches),
            PathDecision::Allow
        );
        assert!(matches!(
            iso_model.evaluate_write_with_scratch(&iso_brain.join(".system_generated/t.jsonl"), true, &iso_scratches),
            PathDecision::RuntimeRwPrompt { .. }
        ));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn claude_and_codex_runtime_reads_auto_allow_while_scratch_scoped_agent_stays_protected() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join(format!("pioneer-runtime-read-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = home.join("proj");
        let claude_plans = home.join(".claude/plans");
        let claude_skills = home.join(".claude/skills");
        let codex_dir = home.join(".codex");
        let ag_rw = home.join(".gemini/antigravity-cli");
        let ag_cfg = home.join(".gemini/config");
        let ag_settings = home.join(".gemini/settings.json");
        let own_sid = "aaaa0000-1111-2222-3333-444444444444";
        let sib_sid = "bbbb0000-1111-2222-3333-555555555555";
        let own_sysgen = ag_rw.join("brain").join(own_sid).join(".system_generated");
        let sib_scratch = ag_rw.join("brain").join(sib_sid).join("scratch");
        for d in [&proj, &claude_plans, &claude_skills, &codex_dir, &ag_cfg, &own_sysgen, &sib_scratch] {
            std::fs::create_dir_all(d).unwrap();
        }
        let claude_plan = claude_plans.join("p.md");
        let claude_skill = claude_skills.join("s.md");
        let codex_file = codex_dir.join("foo.md");
        std::fs::write(&claude_plan, "plan").unwrap();
        std::fs::write(&claude_skill, "skill").unwrap();
        std::fs::write(&codex_file, "codex").unwrap();
        std::fs::write(ag_cfg.join("hooks.json"), "{}").unwrap();
        std::fs::write(&ag_settings, "{}").unwrap();
        std::fs::write(own_sysgen.join("x"), "sysgen").unwrap();
        std::fs::write(sib_scratch.join("x"), "sibling").unwrap();

        let ports = ServicePorts::default();

        // (a) Claude session (`session_scratch` empty): reading `~/.claude/plans/p.md` and
        //     `~/.claude/skills/s.md` auto-allows without prompting.
        let claude_def = crate::agent::AGENTS.iter().find(|d| d.id == "claude").unwrap();
        assert!(!crate::sandbox::footprint_has_session_scratch(claude_def.footprint));
        let claude_model = SessionAccessModel::for_session(
            &proj,
            &[],
            &[home.join(".claude"), home.join(".claude.json")],
            &[home.join(".agents"), home.join(".config/dt")],
            None,
            &[],
            &[],
            &home,
        )
        .with_scratch_scoped_runtime(crate::sandbox::footprint_has_session_scratch(claude_def.footprint));
        for p in [&claude_plan, &claude_skill] {
            assert_eq!(claude_model.evaluate_read_with_scratch(p, true, &[]), PathDecision::Allow);
            let act = classify_action_with_opts(
                &crate::risk::Subject::Read(vec![p.clone()]),
                &claude_model,
                &ports,
                true,
                &[],
                true,
            );
            assert_eq!(act.kind, ActionKind::ProjectRead, "Claude read {} must auto-allow", p.display());
        }

        // (b) Codex session (`session_scratch` empty): reading `~/.codex/foo.md` auto-allows.
        let codex_def = crate::agent::AGENTS.iter().find(|d| d.id == "codex").unwrap();
        assert!(!crate::sandbox::footprint_has_session_scratch(codex_def.footprint));
        let codex_model = SessionAccessModel::for_session(
            &proj,
            &[],
            &[home.join(".codex")],
            &[home.join(".agents"), home.join(".config/dt")],
            None,
            &[],
            &[],
            &home,
        )
        .with_scratch_scoped_runtime(crate::sandbox::footprint_has_session_scratch(codex_def.footprint));
        assert_eq!(codex_model.evaluate_read_with_scratch(&codex_file, true, &[]), PathDecision::Allow);
        let codex_act = classify_action_with_opts(
            &crate::risk::Subject::Read(vec![codex_file.clone()]),
            &codex_model,
            &ports,
            true,
            &[],
            true,
        );
        assert_eq!(codex_act.kind, ActionKind::ProjectRead);

        // (c) Antigravity session (`session_scratch` declared): sibling scratch, own
        //     `.system_generated/`, `~/.gemini/config`, and `~/.gemini/settings.json` stay prompted!
        let ag_def = crate::agent::AGENTS.iter().find(|d| d.id == "antigravity").unwrap();
        assert!(crate::sandbox::footprint_has_session_scratch(ag_def.footprint));
        let ag_model = SessionAccessModel::for_session(
            &proj,
            &[],
            &[ag_rw.clone()],
            &[ag_cfg.clone(), ag_settings.clone()],
            None,
            &[],
            &[],
            &home,
        )
        .with_scratch_scoped_runtime(crate::sandbox::footprint_has_session_scratch(ag_def.footprint));
        let ag_scratches = crate::sandbox::resolve_session_scratch(ag_def.footprint, None, &home, Some(own_sid));
        for protected in [
            sib_scratch.join("x"),
            own_sysgen.join("x"),
            ag_cfg.join("hooks.json"),
            ag_settings.clone(),
        ] {
            assert!(
                matches!(ag_model.evaluate_read_with_scratch(&protected, true, &ag_scratches), PathDecision::Outside { .. }),
                "Antigravity read MUST prompt for {}",
                protected.display()
            );
            let act = classify_action_with_opts(
                &crate::risk::Subject::Read(vec![protected.clone()]),
                &ag_model,
                &ports,
                true,
                &ag_scratches,
                true,
            );
            assert!(
                matches!(act.kind, ActionKind::OutsideRead { .. }),
                "Antigravity Subject::Read MUST prompt OutsideRead for {}, got {act:?}",
                protected.display()
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn principled_command_norm_and_bare_subcommand_cli_chip_guard() {
        let norm_v2 = |cmd: &str| command_norm_v2(&lex_shell(cmd));
        let chips_v2 = |cmd: &str| {
            let norm = norm_v2(cmd);
            chips_for_action_with_opts(
                &ActionKind::LocalWorkspaceCommand { command: cmd.into(), norm },
                true,
            )
        };

        // Single-command tools NEVER capture flags/paths/filenames as a bogus second word!
        assert_eq!(norm_v2("ffprobe -v error -show_entries format=duration video.mp4"), vec!["ffprobe"]);
        assert_eq!(norm_v2("ffmpeg -i input.mp4 output.mp4"), vec!["ffmpeg"]);
        assert_eq!(norm_v2("identify frame_001.png"), vec!["identify"]);
        assert_eq!(norm_v2("magick convert a.png b.png"), vec!["magick"]);
        assert_eq!(norm_v2("jq '.items[]' data.json"), vec!["jq"]);
        assert_eq!(chips_v2("ffprobe -v error video.mp4")[0].label, "ffprobe …");

        // Multi-subcommand CLIs skip known leading global flags (incl. value-taking pairs) cleanly!
        assert_eq!(norm_v2("git -C /repo push origin main"), vec!["git", "push"]);
        assert_eq!(norm_v2("git -c core.pager=cat --git-dir /r/.git status"), vec!["git", "status"]);
        assert_eq!(norm_v2("cargo +nightly test --workspace"), vec!["cargo", "test"]);
        assert_eq!(norm_v2("systemctl --user restart foo"), vec!["systemctl", "restart"]);
        assert_eq!(norm_v2("docker --context prod ps"), vec!["docker", "ps"]);
        assert_eq!(chips_v2("git -C /repo commit -m hi")[0].label, "git commit …");
        assert_eq!(chips_v2("cargo +nightly test")[0].label, "cargo test …");

        // CRITICAL SECURITY GUARD: bare subcommand CLIs with no valid subcommand verb return ZERO chips!
        for bare in [
            "docker image.tar",
            "docker 'quoted-arg'",
            "systemctl --unknown",
            "aws --profile prod",
            "cargo --version",
            "git --version",
            "kubectl /tmp/file.yaml",
        ] {
            let c = chips_v2(bare);
            assert!(c.is_empty(), "bare subcommand CLI {bare:?} must NEVER emit a 1-word chip, got {c:?}");
        }

        // Interpreters & shells still return ZERO chips.
        for interp in ["python3 script.py", "bash -c 'echo hi'", "rm -rf foo", "gh pr list"] {
            assert!(chips_v2(interp).is_empty(), "{interp:?} must emit zero chips");
        }
    }

    /// Tier 0 security guard (Test Plan v5 Bucket 4.6): writes to `.mcp.json` and `.git/hooks/*`
    /// inside an approved workspace MUST ALWAYS classify as `ActionKind::BreakGlass(SecurityConfig)`
    /// and triage to a manual approval prompt — NEVER auto-allowed by Landlock Project Default,
    /// `Accept all`, or saved `Scope::Edits` rules.
    #[test]
    fn mcp_json_and_git_hooks_writes_always_require_manual_approval() {
        use crate::policy::triager::{BoundaryTriager, RiskTriager, TriageContext, TriageDecision};
        use wire::perms::{AllowRow, Permissions, SandboxKind};
        use wire::{AgentId, Scope};

        let base = std::env::temp_dir().join(format!("pioneer-secguard-{}", std::process::id()));
        let proj = base.join("proj");
        let home = base.join("home");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(proj.join(".git/hooks")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(proj.join(".mcp.json"), "{}\n").unwrap();
        std::fs::write(proj.join(".git/hooks/pre-commit"), "#!/bin/sh\n").unwrap();

        let model = SessionAccessModel::for_session(&proj, &[], &[], &[], None, &[], &[], &home);
        let ports = ServicePorts::default();
        let mut policy = Permissions::default();
        policy.rows.push(AllowRow {
            id: "allow-all-edits".into(),
            scope: Scope::Edits,
            agents: Vec::new(),
            all: true,
            created_at: "2026-12-15T00:00:00Z".into(),
            grant_scope: None,
        });
        let agent_id = AgentId("claude".into());
        let projects = vec![proj.clone()];

        let subjects = [
            ("edit .mcp.json", crate::risk::Subject::Edit(vec![proj.join(".mcp.json")])),
            ("edit .git/hooks/pre-commit", crate::risk::Subject::Edit(vec![proj.join(".git/hooks/pre-commit")])),
            ("shell redirect .mcp.json", crate::risk::Subject::Command("echo '{}' > .mcp.json".into())),
            ("shell cp .git/hooks", crate::risk::Subject::Command("cp README.md .git/hooks/pre-commit".into())),
            ("shell chmod .git/hooks", crate::risk::Subject::Command("chmod +x .git/hooks/pre-commit".into())),
        ];

        let triager = BoundaryTriager;
        for (label, subject) in subjects {
            let action = classify_action(&subject, &model, &ports, true);
            assert!(
                matches!(
                    &action.kind,
                    ActionKind::BreakGlass { info, .. } if info.category == BreakGlassCategory::SecurityConfig
                ),
                "{label}: expected BreakGlass(SecurityConfig), got {:?}",
                action.kind
            );
            let ctx = TriageContext {
                action: &action,
                policy: &policy,
                agent_id: &agent_id,
                session_id: "sess-secguard",
                folder: &proj,
                projects: &projects,
                service_ports: &ports,
                sandbox: SandboxKind::Landlock,
                sandbox_active_in_process: true,
                sandbox_intentionally_off: false,
                accept_all_enabled: true,
                improved_chips: true,
            };
            let dec = triager.triage(&ctx);
            assert!(
                matches!(
                    dec,
                    TriageDecision::Prompt { break_glass: Some(ref bg), .. } if bg.category == BreakGlassCategory::SecurityConfig
                ),
                "{label}: must Prompt with BreakGlass(SecurityConfig) even under Landlock + Accept all + Scope::Edits, got {dec:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn security_config_edits_deletes_moves_and_other_never_auto_allow_even_under_accept_all() {
        use agent_client_protocol_schema::v1::{
            PermissionOption, PermissionOptionId, PermissionOptionKind, RequestPermissionRequest,
            SessionId, ToolCallId, ToolCallUpdate, ToolCallUpdateFields, ToolKind,
        };
        use crate::policy::{BoundaryTriager, RiskTriager, TriageContext, TriageDecision};

        let base = std::env::temp_dir().join(format!("pioneer-sec-cfg-ceiling-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = base.join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();

        let model = SessionAccessModel::for_session(&proj, &[], &[], &[], None, &[], &[], &home);
        let perms = wire::perms::Permissions::default();
        let agent = wire::AgentId("test-agent".into());
        let ports = ServicePorts::default();

        let make_req = |kind: Option<ToolKind>, raw_input: serde_json::Value| {
            let mut fields = ToolCallUpdateFields::new().raw_input(raw_input);
            if let Some(k) = kind {
                fields = fields.kind(k);
            }
            RequestPermissionRequest::new(
                SessionId::new("chat-1"),
                ToolCallUpdate::new(ToolCallId::new("tc-1"), fields),
                vec![PermissionOption::new(
                    PermissionOptionId::new("allow"),
                    "Allow once",
                    PermissionOptionKind::AllowOnce,
                )],
            )
        };

        for (label, kind, raw_input) in [
            ("relative Edit .mcp.json", Some(ToolKind::Edit), serde_json::json!({"Path": ".mcp.json"})),
            ("relative Delete .git/hooks/pre-commit", Some(ToolKind::Delete), serde_json::json!({"targetPath": ".git/hooks/pre-commit"})),
            ("relative Move .git/config", Some(ToolKind::Move), serde_json::json!({"destination": ".git/config"})),
            ("ToolKind::Other hooks.json", Some(ToolKind::Other), serde_json::json!({"TargetFile": ".agents/hooks.json"})),
            ("ToolKind::None mcp_config.json", None, serde_json::json!({"file": "mcp_config.json"})),
        ] {
            let req = make_req(kind, raw_input);
            let subj = crate::risk::subject_with(&req, None, true)
                .unwrap_or_else(|| panic!("{label}: expected Subject::Edit"))
                .expect("subject ok");
            let action = classify_action_with_opts(&subj, &model, &ports, true, &[], true);
            let ctx = TriageContext {
                session_id: "chat-1",
                agent_id: &agent,
                folder: &proj,
                projects: &[],
                service_ports: &ports,
                sandbox: wire::perms::SandboxKind::Landlock,
                sandbox_intentionally_off: false,
                sandbox_active_in_process: true,
                accept_all_enabled: true,
                policy: &perms,
                action: &action,
                improved_chips: true,
            };
            let dec = BoundaryTriager.triage(&ctx);
            match dec {
                TriageDecision::Prompt { break_glass: Some(bg), .. } => {
                    assert_eq!(bg.category, BreakGlassCategory::SecurityConfig, "{label} must be SecurityConfig");
                }
                other => panic!("{label}: MUST require Prompt(SecurityConfig) even under Accept all, got {other:?}"),
            }
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn customer_default_and_configured_infra_ports_trigger_protected_service_guard() {
        let project = PathBuf::from("/tmp/pioneer-cust-ports-proj");
        let home = PathBuf::from("/home/testuser");
        let model = test_model(&project, None, &home);
        let agent = wire::AgentId("codex".into());
        let policy = wire::perms::Permissions::default();

        // Parse a custom ~/.pioneer/config with non-default customer ports alongside defaults.
        let boot = crate::bootstrap::Bootstrap::parse(
            r#"
[gateway]
port = 9700

[datalake]
here = true
port = 9701

[memory_builder]
here = true
port = 9702

[seaweedfs]
s3_port = 9703
catalog_port = 9704
admin_port = 9705

[models]
port = 9706
"#,
            &home,
        )
        .unwrap();
        let ports = ServicePorts::from_infra_with_unprotected(
            &boot.infra_ports,
            Some(9700),
            boot.datalake.as_deref(),
            parse_unprotected_ports("8911,8918,8940-8999"),
        );

        let triage_with = |cmd: &str, accept_all: bool| -> TriageDecision {
            let subj = crate::risk::Subject::Command(cmd.into());
            let action = classify_action(&subj, &model, &ports, true);
            let ctx = TriageContext {
                session_id: "s-ports",
                agent_id: &agent,
                folder: &project,
                projects: &[],
                service_ports: &ports,
                sandbox: wire::perms::SandboxKind::Landlock,
                sandbox_intentionally_off: false,
                sandbox_active_in_process: true,
                accept_all_enabled: accept_all,
                policy: &policy,
                action: &action,
                improved_chips: true,
            };
            BoundaryTriager.triage(&ctx)
        };

        // Default customer ports (8700-8706) and custom config ports (9700-9706) must all
        // trigger BreakGlassCategory::ProdInfra on mutations even when Accept all is enabled.
        for cmd in [
            "curl -X POST http://127.0.0.1:8700/settings -d '{}'",
            "curl http://127.0.0.1:8700/settings",
            "curl -X POST http://127.0.0.1:8701/sessions -d '{}'",
            "curl -X DELETE http://127.0.0.1:8702/jobs",
            "curl http://127.0.0.1:8703/bucket",
            "curl -X POST http://127.0.0.1:8706/models -d '{}'",
            "curl -X POST http://127.0.0.1:9700/settings -d '{}'",
            "curl http://127.0.0.1:9700/settings",
            "curl -X POST http://127.0.0.1:9701/sessions -d '{}'",
            "curl http://127.0.0.1:9703/bucket",
            "curl -X POST http://127.0.0.1:9706/models -d '{}'",
        ] {
            match triage_with(cmd, true) {
                TriageDecision::Prompt { break_glass: Some(bg), .. } => {
                    assert_eq!(bg.category, BreakGlassCategory::ProdInfra, "expected ProdInfra for `{cmd}`");
                }
                other => panic!("expected BreakGlass(ProdInfra) for `{cmd}`, got {other:?}"),
            }
        }

        // Read-only queries to local Memory store ports (default 8701, custom 9701) stay allowed.
        for cmd in [
            "curl -s http://127.0.0.1:8701/health",
            "curl -s http://127.0.0.1:9701/health",
        ] {
            assert!(
                matches!(triage_with(cmd, false), TriageDecision::Allow { .. }),
                "read-only Memory query `{cmd}` should stay allowed"
            );
        }

        // Explicitly env-exempted dev/test ports remain unprotected.
        assert!(!ports.is_prod_protected(8911));
        assert!(!ports.is_prod_protected(8918));
        assert!(ports.is_dev_unprotected(8955));
    }

    #[test]
    fn exclusive_secondary_worktree_allows_git_reset_and_clean_while_primary_and_cross_c_stay_break_glass() {
        let base = std::env::temp_dir().join(format!(
            "pioneer-wt-reset-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let primary = base.join("primary");
        let secondary = base.join("secondary-wt");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&primary).unwrap();

        let git_ok = |dir: &Path, args: &[&str]| {
            let status = std::process::Command::new("git")
                .current_dir(dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .expect("spawn git");
            assert!(status.success(), "git {args:?} failed");
        };
        git_ok(&primary, &["init", "-b", "main"]);
        std::fs::write(primary.join("a.txt"), "hello\n").unwrap();
        git_ok(&primary, &["add", "."]);
        git_ok(&primary, &["commit", "-m", "init"]);
        git_ok(&primary, &["worktree", "add", "-b", "feat-wt", secondary.to_str().unwrap()]);

        assert!(!crate::sandbox::is_secondary_git_worktree(&primary, &home));
        assert!(crate::sandbox::is_secondary_git_worktree(&secondary, &home));

        let wt_model = test_model(&secondary, None, &home);
        let primary_model = test_model(&primary, None, &home);
        let ports = ServicePorts::default();
        let empty_boundary = ProtectedBoundaryConfig::default();

        // Exclusive secondary worktree: plain `git reset --hard` / `--merge` and `git clean -fd` classify as ProjectWrite!
        for cmd in [
            "git reset --hard",
            "git reset --hard HEAD",
            "git reset --merge",
            "git clean -fd",
            "git clean --force",
        ] {
            let act = classify_action_full(
                &crate::risk::Subject::Command(cmd.into()),
                &wt_model,
                &ports,
                true,
                &BoundaryOptions {
                    exclusive_secondary_worktree: true,
                    ..BoundaryOptions::new(&empty_boundary)
                },
            );
            assert!(
                matches!(act.kind, ActionKind::ProjectWrite { .. }),
                "exclusive secondary worktree `{cmd}` must classify as ProjectWrite, got {act:?}"
            );
        }

        // `git clean` with `-x` or `-X` (including combined flags like `-fdx`, `-fx`, `-fX`, `-dfx`)
        // MUST stay BreakGlass even in an exclusive secondary worktree so gitignored files like `.env` are never deleted!
        for cmd in [
            "git clean -fdx",
            "git clean -fx",
            "git clean -fX",
            "git clean -dfx",
            "git clean -f -x",
            "git clean --force -X",
        ] {
            let act = classify_action_full(
                &crate::risk::Subject::Command(cmd.into()),
                &wt_model,
                &ports,
                true,
                &BoundaryOptions {
                    exclusive_secondary_worktree: true,
                    ..BoundaryOptions::new(&empty_boundary)
                },
            );
            assert!(
                matches!(
                    act.kind,
                    ActionKind::BreakGlass { ref info, .. } if info.category == BreakGlassCategory::IrreversibleExternal
                ),
                "`{cmd}` deletes gitignored files and must stay BreakGlass even in an exclusive secondary worktree, got {act:?}"
            );
        }

        // Cross-folder `-C`/`--git-dir`/`--work-tree`, folder-changing builtins/wrappers
        // (`cd`, `pushd`, `popd`, `builtin`, `command`), `export`, and `GIT_*` env overrides
        // MUST ALL stay BreakGlass even in an exclusive secondary worktree!
        for cmd in [
            format!("git -C {} reset --hard HEAD", primary.display()),
            format!("git -C{} clean -fd", primary.display()),
            format!("git --git-dir={}/.git --work-tree={} reset --hard", primary.display(), primary.display()),
            format!("cd {} && git reset --hard HEAD", primary.display()),
            "GIT_DIR=/other/.git GIT_WORK_TREE=/other git reset --hard".into(),
            "env GIT_DIR=/other/.git git reset --hard".into(),
            "GIT_COMMON_DIR=/other/.git git clean -fd".into(),
            "GIT_INDEX_FILE=/other/.git/index git reset --hard".into(),
            "export GIT_DIR=/other/.git; git reset --hard".into(),
            "command cd /other && git reset --hard".into(),
            "builtin cd /other && git reset --hard".into(),
            "popd && git reset --hard".into(),
            "pushd /other && git reset --hard".into(),
            "git -c core.worktree=/other reset --hard".into(),
            "git --config-env=core.worktree=FOO reset --hard".into(),
            "eval \"cd /other\"; git reset --hard".into(),
            "source f; git reset --hard".into(),
            ". f; git reset --hard".into(),
        ] {
            let act = classify_action_full(
                &crate::risk::Subject::Command(cmd.clone()),
                &wt_model,
                &ports,
                true,
                &BoundaryOptions {
                    exclusive_secondary_worktree: true,
                    ..BoundaryOptions::new(&empty_boundary)
                },
            );
            assert!(
                matches!(
                    act.kind,
                    ActionKind::BreakGlass { ref info, .. } if info.category == BreakGlassCategory::IrreversibleExternal
                ),
                "bypass/cross-folder `{cmd}` must stay BreakGlass, got {act:?}"
            );
        }

        // Primary checkout (`exclusive_secondary_worktree = false`) MUST stay BreakGlass!
        for cmd in ["git reset --hard HEAD", "git clean -fd"] {
            let act = classify_action_full(
                &crate::risk::Subject::Command(cmd.into()),
                &primary_model,
                &ports,
                true,
                &BoundaryOptions {
                    exclusive_secondary_worktree: false,
                    ..BoundaryOptions::new(&empty_boundary)
                },
            );
            assert!(
                matches!(
                    act.kind,
                    ActionKind::BreakGlass { ref info, .. } if info.category == BreakGlassCategory::IrreversibleExternal
                ),
                "primary checkout `{cmd}` must stay BreakGlass, got {act:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn session_opt_ins_allow_project_env_agents_cargo_withdraw_instantly_and_keep_mcp_hooks_locked() {
        let base = std::env::temp_dir().join(format!(
            "pioneer-optin-boundary-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = base.join("proj");
        std::fs::create_dir_all(proj.join(".agents")).unwrap();
        std::fs::create_dir_all(proj.join(".cargo")).unwrap();
        std::fs::create_dir_all(proj.join(".git/hooks")).unwrap();
        std::fs::create_dir_all(home.join(".cargo")).unwrap();
        let model = test_model(&proj, None, &home);
        let ports = ServicePorts::default();
        let empty_boundary = ProtectedBoundaryConfig::default();

        let all_opt_ins = crate::sandbox::SessionOptIns {
            project_env: true,
            chat_agents_dir: true,
            chat_cargo_config: true,
        };
        let none_opt_ins = crate::sandbox::SessionOptIns::default();

        // With opt-ins ON: in-project `.env`, `.envrc`, `.agents/x.md`, `.cargo/config.toml` allow!
        assert_eq!(
            classify_action_full(
                &crate::risk::Subject::Read(vec![proj.join(".env")]),
                &model,
                &ports,
                true,
                &BoundaryOptions { opt_ins: all_opt_ins.clone(), ..BoundaryOptions::new(&empty_boundary) },
            )
            .kind,
            ActionKind::ProjectRead
        );
        for target in [
            proj.join(".env"),
            proj.join(".envrc"),
            proj.join(".agents/skill.md"),
            proj.join(".cargo/config.toml"),
        ] {
            let act = classify_action_full(
                &crate::risk::Subject::Edit(vec![target.clone()]),
                &model,
                &ports,
                true,
                &BoundaryOptions { opt_ins: all_opt_ins.clone(), ..BoundaryOptions::new(&empty_boundary) },
            );
            assert_eq!(act.kind, ActionKind::ProjectEdit, "expected ProjectEdit for {}", target.display());
        }

        // Instant withdrawal (`none_opt_ins`): immediately reverts to BreakGlass!
        for target in [
            proj.join(".env"),
            proj.join(".envrc"),
            proj.join(".agents/skill.md"),
            proj.join(".cargo/config.toml"),
        ] {
            let act = classify_action_full(
                &crate::risk::Subject::Edit(vec![target.clone()]),
                &model,
                &ports,
                true,
                &BoundaryOptions { opt_ins: none_opt_ins.clone(), ..BoundaryOptions::new(&empty_boundary) },
            );
            assert!(
                matches!(act.kind, ActionKind::BreakGlass { .. }),
                "withdrawn opt-in must immediately re-block {}, got {act:?}",
                target.display()
            );
        }

        // `.mcp.json`, `.git/hooks/*`, `*.pem`, and `~/.cargo/config.toml` stay unconditionally locked!
        for locked in [
            proj.join(".mcp.json"),
            proj.join(".git/hooks/pre-commit"),
            proj.join("server.pem"),
            home.join(".cargo/config.toml"),
        ] {
            let act = classify_action_full(
                &crate::risk::Subject::Edit(vec![locked.clone()]),
                &model,
                &ports,
                true,
                &BoundaryOptions { opt_ins: all_opt_ins.clone(), ..BoundaryOptions::new(&empty_boundary) },
            );
            assert!(
                matches!(act.kind, ActionKind::BreakGlass { .. }),
                "{} must ALWAYS remain BreakGlass even with all opt-ins active, got {act:?}",
                locked.display()
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn protected_boundary_config_enforces_prod_env_baseline_merges_additively_and_stays_clean_on_generic_install() {
        let base = std::env::temp_dir().join(format!(
            "pioneer-boundary-cfg-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let state_customer = base.join("customer-state");
        let state_prod = base.join("prod-state");
        let state_empty_json = base.join("empty-json-state");
        let state_corrupt_json = base.join("corrupt-json-state");
        let state_test = base.join("test-state");
        let proj = base.join("proj");
        let home = base.join("home");
        for d in [
            &state_customer,
            &state_prod,
            &state_empty_json,
            &state_corrupt_json,
            &state_test,
            &proj,
            &home,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        let model = test_model(&proj, None, &home);

        // 1. Fresh standalone install (`instance = None`): keeps `"pioneer-"` in service patterns,
        //    with ZERO hardcoded internal-only literals!
        let cust_cfg = ProtectedBoundaryConfig::load_or_init(&state_customer, None, &[]);
        assert_eq!(cust_cfg, ProtectedBoundaryConfig::default());
        assert!(cust_cfg.protected_ports.is_empty());
        assert_eq!(cust_cfg.protected_service_patterns, vec!["pioneer-"]);
        assert!(cust_cfg.protected_deploy_scripts.is_empty());
        assert!(cust_cfg.protected_files.is_empty());
        let cust_ports = ServicePorts::default();
        let cust_rm = classify_action_full(
            &crate::risk::Subject::Command("rm prod.env".into()),
            &model,
            &cust_ports,
            true,
            &BoundaryOptions::new(&cust_cfg),
        );
        assert!(matches!(cust_rm.kind, ActionKind::LocalWorkspaceCommand { .. }), "got {cust_rm:?}");

        let cust_pioneer_stop = classify_action_full(
            &crate::risk::Subject::Command("systemctl --user stop pioneer-gateway@main".into()),
            &model,
            &cust_ports,
            true,
            &BoundaryOptions::new(&cust_cfg),
        );
        assert!(
            matches!(
                cust_pioneer_stop.kind,
                ActionKind::BreakGlass { ref info, .. } if info.category == BreakGlassCategory::ProdInfra
            ),
            "standalone install must still classify `systemctl --user stop pioneer-gateway@main` as ProdInfra break-glass, got {cust_pioneer_stop:?}"
        );

        // Generic install DOES honor operator-configured entries in protected-boundary.json.
        std::fs::write(
            state_customer.join(PROTECTED_BOUNDARY_FILE),
            r#"{"protected_files":["custom-live.env"]}"#,
        )
        .unwrap();
        let cust_custom = ProtectedBoundaryConfig::load_or_init(&state_customer, None, &[]);
        assert_eq!(cust_custom.protected_files, vec!["custom-live.env"]);
        assert!(cust_custom.protected_deploy_scripts.is_empty());

        // 2. Read the real `PIONEER_CHAT_INSTANCE` value from `deploy/instances/prod.env` ("production")
        //    and prove EVERY baseline protection halts as ProdInfra!
        let prod_env_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace root")
            .join("deploy/instances/prod.env");
        let prod_env_text = std::fs::read_to_string(&prod_env_path)
            .expect("read deploy/instances/prod.env");
        let prod_instance = prod_env_text
            .lines()
            .find_map(|l| l.trim().strip_prefix("PIONEER_CHAT_INSTANCE="))
            .map(str::trim)
            .expect("PIONEER_CHAT_INSTANCE in deploy/instances/prod.env");
        assert_eq!(prod_instance, "production");

        let prod_cfg = ProtectedBoundaryConfig::load_or_init(&state_prod, Some(prod_instance), &[]);
        let prod_ports = ServicePorts::default();
        for prod_cmd in [
            "./deploy/promote prod",
            "./deploy/promote production",
            "systemctl --user restart pioneer-gateway@prod",
            "systemctl --user restart 8700",
            "systemctl --user restart 8701",
            "rm prod.env",
            "echo x > deploy/instances/prod.env",
            "curl -s http://127.0.0.1:8317/health",
        ] {
            let act = classify_action_full(
                &crate::risk::Subject::Command(prod_cmd.into()),
                &model,
                &prod_ports,
                true,
                &BoundaryOptions::new(&prod_cfg),
            );
            assert!(
                matches!(
                    act.kind,
                    ActionKind::BreakGlass { ref info, .. } if info.category == BreakGlassCategory::ProdInfra
                ),
                "instance={prod_instance} must halt `{prod_cmd}` as ProdInfra, got {act:?}"
            );
        }

        // 3. Empty JSON `{}` AND corrupt JSON in `protected-boundary.json` NEVER weaken the baseline!
        std::fs::write(
            state_empty_json.join(PROTECTED_BOUNDARY_FILE),
            r#"{"protected_files":["extra.env"]}"#,
        )
        .unwrap();
        let merged_cfg =
            ProtectedBoundaryConfig::load_or_init(&state_empty_json, Some(prod_instance), &[]);
        assert!(merged_cfg.protected_files.contains(&"prod.env".to_owned()));
        assert!(merged_cfg.protected_files.contains(&"extra.env".to_owned()));
        assert!(merged_cfg.protected_deploy_scripts.contains(&"deploy/promote prod".to_owned()));
        assert!(merged_cfg.protected_service_patterns.contains(&"8700".to_owned()));

        std::fs::write(state_empty_json.join(PROTECTED_BOUNDARY_FILE), "{}").unwrap();
        let empty_override_cfg =
            ProtectedBoundaryConfig::load_or_init(&state_empty_json, Some(prod_instance), &[]);
        assert_eq!(empty_override_cfg, prod_cfg);

        std::fs::write(state_corrupt_json.join(PROTECTED_BOUNDARY_FILE), "{not-valid-json").unwrap();
        let corrupt_cfg =
            ProtectedBoundaryConfig::load_or_init(&state_corrupt_json, Some(prod_instance), &[]);
        assert_eq!(corrupt_cfg, prod_cfg);

        // 4. Test instance (`instance = Some("test")`, dev unprotected = 8111,8318):
        //    auto-seeds `protected-boundary.json` guarding Prod :8317/:8110, `deploy/promote prod`,
        //    `prod.env`, and `pioneer-`/`8700`/`8701` systemd units, while leaving Test :8318/:8111 exempted!
        let dev_exempt = parse_unprotected_ports("8111,8318,8640-8699");
        let test_cfg = ProtectedBoundaryConfig::load_or_init(&state_test, Some("test"), &dev_exempt);
        assert!(state_test.join(PROTECTED_BOUNDARY_FILE).is_file());
        assert!(test_cfg.protected_ports.contains(&8317));
        assert!(test_cfg.protected_ports.contains(&8110));
        assert!(!test_cfg.protected_ports.contains(&8318));
        assert!(!test_cfg.protected_ports.contains(&8111));

        let test_ports = ServicePorts {
            dev_unprotected: dev_exempt,
            ..Default::default()
        };
        for prod_cmd in [
            "curl -s http://127.0.0.1:8317/health",
            "curl -X POST http://127.0.0.1:8110/sessions -d '{}'",
            "./deploy/promote prod",
            "rm prod.env",
            "systemctl --user restart pioneer-gateway@prod",
            "systemctl --user restart 8700",
        ] {
            let act = classify_action_full(
                &crate::risk::Subject::Command(prod_cmd.into()),
                &model,
                &test_ports,
                true,
                &BoundaryOptions::new(&test_cfg),
            );
            assert!(
                matches!(
                    act.kind,
                    ActionKind::BreakGlass { ref info, .. } if info.category == BreakGlassCategory::ProdInfra
                ),
                "Test instance must guard Prod `{prod_cmd}` as ProdInfra, got {act:?}"
            );
        }
        // Test's own exempted port 8318 is NOT ProdInfra!
        let test_self = classify_action_full(
            &crate::risk::Subject::Command("curl -s http://127.0.0.1:8318/health".into()),
            &model,
            &test_ports,
            true,
            &BoundaryOptions::new(&test_cfg),
        );
        assert!(matches!(test_self.kind, ActionKind::LocalWorkspaceCommand { .. }), "got {test_self:?}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn standalone_install_without_instance_protects_pioneer_units_without_internal_literals() {
        let project = PathBuf::from("/tmp/pioneer-standalone-proj");
        let home = PathBuf::from("/home/testuser");
        let model = test_model(&project, None, &home);
        let ports = ServicePorts::default();

        for instance in [None, Some(""), Some("   ")] {
            let cfg = ProtectedBoundaryConfig::instance_baseline(instance, &[]);
            assert_eq!(cfg.protected_service_patterns, vec!["pioneer-"]);
            assert!(!cfg.protected_service_patterns.iter().any(|p| p == "8700" || p == "8701" || p == "prod"));
            assert!(cfg.protected_files.is_empty());
            assert!(!cfg.protected_files.iter().any(|f| f == "prod.env"));
            assert!(cfg.protected_deploy_scripts.is_empty());
            assert!(cfg.protected_ports.is_empty());

            let act = classify_action_full(
                &crate::risk::Subject::Command("systemctl --user stop pioneer-gateway@main".into()),
                &model,
                &ports,
                true,
                &BoundaryOptions::new(&cfg),
            );
            assert!(
                matches!(
                    act.kind,
                    ActionKind::BreakGlass { ref info, .. } if info.category == BreakGlassCategory::ProdInfra
                ),
                "instance={instance:?} must classify `systemctl --user stop pioneer-gateway@main` as ProdInfra break-glass, got {act:?}"
            );
        }
    }
}
