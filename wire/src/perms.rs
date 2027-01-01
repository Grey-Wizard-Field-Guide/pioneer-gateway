//! Pioneer's permission overrides:
//! A, every agent's default, is the agent's own approval answers as it sends them over ACP; B, switched on per agent,
//! is the Editor answering that agent's approval requests itself from rules set in Pioneer. Behind
//! `pioneer-permission-overrides` (B, its Always allow and Settings › Permissions) and `accept-all-in-this-chat`.
//!
//! What the Gateway keeps (`permissions.json` in its state, one plain file) and what the page is told. No agent is
//! named here: the agents are ids, from the Editor's own list at the moment they are used.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{AgentId, Scope};

/// The option id of Pioneer's "Always allow" on a card with B on. Never sent to an agent: chosen, the agent hears its
/// own allow_once and the Editor keeps the row.
pub const ALWAYS_ALLOW_ID: &str = "pioneer-always-allow";
/// The option id of Pioneer's "Accept all in this chat" on a card with B on. Never sent to an agent.
pub const ACCEPT_ALL_ID: &str = "pioneer-accept-all";
/// The option id of Pioneer's one-shot Owner Break-Glass approval on a card (Stage 2, `acp-clean-core`).
pub const BREAK_GLASS_ID: &str = "pioneer-break-glass";
/// Inline Folder Exception when OS file protection is NOT locked on the running process (`Add folder exception & Allow`).
pub const FOLDER_GRANT_ALLOW_ID: &str = "pioneer-folder-grant-allow";
/// Inline Folder Exception when OS file protection IS locked on the running process (`Save exception & restart chat`).
pub const FOLDER_GRANT_RESTART_ID: &str = "pioneer-folder-grant-restart";
/// Inline Folder Exception when OS file protection IS locked (`Save for next restart (deny now)`).
pub const FOLDER_GRANT_SAVE_DENY_ID: &str = "pioneer-folder-grant-save-deny";
/// The key under a card's `_meta` carrying inline folder exception metadata ([`InlineFolderGrantInfo`]).
pub const FOLDER_GRANT_META: &str = "pioneerFolderGrant";
/// The key under a permission answer's `_meta` carrying the owner's inline folder exception choice ([`InlineFolderGrantChoice`]).
pub const FOLDER_GRANT_CHOICE_META: &str = "pioneerFolderGrantChoice";
/// The key under a card's `_meta` carrying Owner-Only Break-Glass metadata ([`BreakGlassInfo`]).
pub const BREAK_GLASS_META: &str = "pioneerBreakGlass";
/// The key under a permission answer's `_meta` carrying an optional one-time host elevation password
/// over authenticated `/ws` (stripped immediately in Gateway, piped to `sudo -S` in memory, zeroized,
/// never logged, persisted, or forwarded to any agent).
pub const BREAK_GLASS_SECRET_META: &str = "pioneerHostAuth";
/// The key under a permission answer's `_meta` carrying the chosen [`GrantScope`] (`Chat` | `Project` | `Global`).
pub const GRANT_SCOPE_META: &str = "pioneerGrantScope";
/// The key under a permission answer's `_meta` that carries the agents an Always allow is for ([`Mask`]).
pub const MASK_META: &str = "pioneerAgents";
/// The key under a permission request's `_meta` that marks a card the Editor shaped with Pioneer's answers (B). The
/// Gateway sets it on B's cards and takes it off any request an agent sends, so an agent cannot make its own card look
/// like Pioneer's.
pub const CARD_META: &str = "pioneerCard";
/// The key under a permission request's `_meta` carrying the authoritative Gateway UTC epoch millisecond
/// timestamp when the approval gate was opened. Overwritten by the
/// Gateway so reload preserves true elapsed/countdown age and agents cannot forge it.
pub const REQUESTED_AT_MS_META: &str = "agentChatRequestedAtMs";
/// The key under a permission request's `_meta` carrying the authoritative server approval timeout
/// window in seconds (present only for server-timed gates such as Gateway MCP `host_exec` and
/// gated service approvals; stripped from agent-originated ACP requests).
pub const TIMEOUT_SECS_META: &str = "agentChatTimeoutSecs";
/// The key under a permission request's `_meta` carrying the authoritative server UTC epoch
/// millisecond deadline when a server-timed approval gate expires.
pub const DEADLINE_MS_META: &str = "agentChatDeadlineMs";

/// Read [`REQUESTED_AT_MS_META`] from a permission request's `_meta`.
pub fn requested_at_ms(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Option<u64> {
    meta.and_then(|m| m.get(REQUESTED_AT_MS_META)).and_then(|v| v.as_u64())
}

/// Read [`TIMEOUT_SECS_META`] from a permission request's `_meta`.
pub fn timeout_secs(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Option<u64> {
    meta.and_then(|m| m.get(TIMEOUT_SECS_META)).and_then(|v| v.as_u64())
}

/// Read [`DEADLINE_MS_META`] from a permission request's `_meta`.
pub fn deadline_ms(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Option<u64> {
    meta.and_then(|m| m.get(DEADLINE_MS_META)).and_then(|v| v.as_u64())
}

/// Compute the effective server deadline in UTC epoch milliseconds when server timing metadata is present.
/// Prefers explicit [`DEADLINE_MS_META`], falling back to `requested_at_ms + timeout_secs * 1000`.
pub fn effective_deadline_ms(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Option<u64> {
    if let Some(dl) = deadline_ms(meta) {
        return Some(dl);
    }
    let req = requested_at_ms(meta)?;
    let secs = timeout_secs(meta)?;
    Some(req.saturating_add(secs.saturating_mul(1000)))
}

/// The key under a B card's `_meta` that carries how the command was judged ([`RiskCard`]; `always-allow-by-risk`). Set
/// only by the Gateway, like [`CARD_META`].
pub const RISK_META: &str = "pioneerRisk";
/// The key under an answer's `_meta` that carries the rule chosen for each part an Always allow saves (one entry per
/// part the card offered rules for, in order; `null` keeps that part's default). The Gateway keeps only rules it put
/// on the card.
pub const RULES_META: &str = "pioneerRules";

/// How risky one part of a command is (`always-allow-by-risk`), least to most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    SafeRead,
    Changes,
    Dangerous,
    /// Can't be read clearly (a value known only when it runs, an option that runs other code, grammar the reader
    /// doesn't follow): always asks, like a dangerous one.
    Unclear,
}

impl Risk {
    /// The card's badge.
    pub fn words(self) -> &'static str {
        match self {
            Risk::SafeRead => "Safe read",
            Risk::Changes => "Changes something",
            Risk::Dangerous => "Dangerous",
            Risk::Unclear => "Can't be read clearly",
        }
    }

    /// Asks every time: no rule covers it and Accept all never lets it through.
    pub fn always_asks(self) -> bool {
        self >= Risk::Dangerous
    }

    /// Explicitly dangerous only (used under `harness-phase1-permissions` so unclassified commands do not bypass Accept all).
    pub fn is_dangerous(self) -> bool {
        self == Risk::Dangerous
    }
}

/// One choice of what Always allow saves for a part, as a chip on the card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleChip {
    pub label: String,
    pub scope: Scope,
    /// Shown but not offered (widening `git`, `rm`, a shell or a runner to the bare program).
    #[serde(default)]
    pub disabled: bool,
}

/// One part of a command as the card shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskPiece {
    pub text: String,
    pub risk: Risk,
    /// Why, in a few words ("deletes a folder", "outside your projects").
    #[serde(default)]
    pub reason: String,
    /// Already allowed: the rule that covers it, in the table's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_by: Option<String>,
    /// What Always allow could save for it, the default first among the offered (`chosen`). Empty: nothing can be
    /// saved for it (it asks every time).
    #[serde(default)]
    pub chips: Vec<RuleChip>,
    #[serde(default)]
    pub chosen: usize,
    /// True when this piece is a read-only / search operation (guarantees it NEVER renders "Changes something").
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_read_only: bool,
}

/// How a command was judged, for its card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskCard {
    pub risk: Risk,
    #[serde(default)]
    pub reason: String,
    pub pieces: Vec<RiskPiece>,
    /// Optional explicit plain-English badge override (`"Reads outside project"`, `"Manual approval required"`,
    /// `"Blocked by OS file protection"`). When present, always wins over `risk.words()`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
}

/// The badge of a read outside your projects: a change in how it is handled (it asks, a folder rule may cover it), but
/// it changes nothing.
pub const READS_OUTSIDE_WORDS: &str = "Reads outside project";
/// Legacy wording preserved for pre-v10 `Scope::ReadFolder` cards.
pub const LEGACY_READS_OUTSIDE_WORDS: &str = "Reads outside your projects";

impl RiskPiece {
    /// A read outside your projects: a change-level part that is read-only or whose default rule is its folder.
    pub fn reads_outside(&self) -> bool {
        self.risk == Risk::Changes
            && (self.is_read_only || self.chips.first().is_some_and(|c| matches!(c.scope, Scope::ReadFolder { .. })))
    }

    /// Its badge: the level's words, or `"Reads outside project"` / `"Reads outside your projects"` for outside reads.
    pub fn badge(&self) -> &'static str {
        if self.is_read_only && self.risk == Risk::Changes {
            READS_OUTSIDE_WORDS
        } else if self.reads_outside() {
            LEGACY_READS_OUTSIDE_WORDS
        } else {
            self.risk.words()
        }
    }
}

impl RiskCard {
    /// The card's badge: explicit `badge` override if set, else `"Reads outside project"` for read-only
    /// outside prompts, else the risk level's words. Guarantees a read/search prompt NEVER renders `"Changes something"`.
    pub fn badge(&self) -> &str {
        if let Some(ref b) = self.badge {
            if !b.is_empty() {
                return b.as_str();
            }
        }
        let top: Vec<&RiskPiece> = self.pieces.iter().filter(|p| p.risk == self.risk && p.allowed_by.is_none()).collect();
        if self.risk == Risk::Changes && !top.is_empty() && top.iter().all(|p| p.reads_outside()) {
            if top.iter().all(|p| p.is_read_only) {
                READS_OUTSIDE_WORDS
            } else {
                LEGACY_READS_OUTSIDE_WORDS
            }
        } else {
            self.risk.words()
        }
    }

    pub fn from_meta(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Option<Self> {
        serde_json::from_value(meta?.get(RISK_META)?.clone()).ok()
    }

    /// The parts an Always allow would save a rule for, in order: not yet allowed, with a chip to save.
    pub fn to_save(&self) -> Vec<&RiskPiece> {
        self.pieces.iter().filter(|p| p.allowed_by.is_none() && !p.chips.is_empty()).collect()
    }
}

/// The rules chosen on a card, as an answer's `_meta` ([`RULES_META`]).
pub fn rules_to_meta(rules: &[Option<Scope>], meta: &mut serde_json::Map<String, serde_json::Value>) {
    meta.insert(RULES_META.into(), serde_json::to_value(rules).unwrap_or_default());
}

/// The rules chosen on a card, read from an answer's `_meta`; empty when it carries none.
pub fn rules_from_meta(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Vec<Option<Scope>> {
    meta.and_then(|m| m.get(RULES_META)).and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default()
}

/// What Settings › Permissions shows of the safe reads (`always-allow-by-risk`; the design's starter list).
pub const SAFE_READS_SHOWN: &[&str] = &[
    "Files and folders: ls, tree, cat, head, tail, less, wc, stat, file, du, df, pwd, cd, realpath, basename, dirname",
    "Search: grep, rg, find (without -exec, -delete or -fprint), fd, which, type",
    "Compare and checksums: diff, cmp, sha256sum, md5sum",
    "Text: echo, printf, sort, uniq, cut, jq, column",
    "System: date, uname, whoami, ps (not e), uptime, free",
    "Git: status, log, diff, show, blame, branch and tag (listing), rev-parse, ls-files, remote -v",
    "Any program with only --version or --help; the agent's own file reads and searches",
    "Inside your projects only; a wildcard after find, sort, sed or git, cd then git, or a change to PATH or IFS asks",
];

/// What Settings › Permissions shows of the dangerous list: these always ask, Accept all included.
pub const DANGEROUS_SHOWN: &[&str] = &[
    "Deleting: rm, rmdir, unlink, shred, find … -delete, git rm",
    "Destructive git: push --force, --delete and --mirror, reset --hard, clean -f, checkout -- <path>, restore, stash drop, branch -D, read-tree, checkout-index",
    "Sending to another machine: ssh, scp, rsync to a host, nc, socat, curl or wget with a body, an upload or a method other than GET",
    "Installing packages: npm, pnpm, yarn and bun install or add, pip install, uv add or sync, cargo install, gem install, go install",
    "Admin and system: sudo, su, chmod -R, chown, dd, mkfs, mount, systemctl, kill -KILL or a process group, pkill, killall, reboot, shutdown, hostname <name>",
    "Containers that reach the host: docker run --privileged, a host folder mounted, the host's network or processes, added capabilities or devices",
    "Writes to .git, .ssh, .gnupg, each agent's own settings folder, .mcp.json, .gitconfig, .bashrc, .zshrc, .profile, .envrc, .npmrc, .netrc",
    "Reading secrets outside your projects: .ssh, .aws, .config/gh, .git-credentials, .netrc, each agent's own folder, a process's environment",
    "Safety-bypass flags: --insecure, --no-verify",
    "Anything outside your projects except reading files",
    "Anything that can't be read clearly: a value known only when it runs ($…, `…`, {a,b}), a program or option the reader doesn't know, an option that runs other code, eval, here-documents and here-strings, extracting an archive, running a file downloaded in the same command, a wildcard in a written path, over 10,000 characters",
];

/// A rule in the table's words.
pub fn rule_words(s: &Scope) -> String {
    match s {
        Scope::SafeReads => "safe reads".into(),
        Scope::Prefix { words } => format!("{} …", words.join(" ")),
        Scope::Exact { command } => command.clone(),
        Scope::ReadFolder { folder } => format!("read files in {folder}"),
        Scope::McpTool { tool, .. } => tool.clone(),
        Scope::McpServer { server } => format!("all tools on {server}"),
        Scope::Tool { name } => name.clone(),
        Scope::Command { command } => command.clone(),
        Scope::Edits => "edits in the folder".into(),
    }
}

/// Whether an option id is in Pioneer's own namespace (`pioneer-*`): an agent's option with such an id is dropped from a
/// B card, so the Editor's answers can never be mistaken for an agent's or the other way round.
pub fn in_pioneer_namespace(option_id: &str) -> bool {
    option_id.starts_with("pioneer-")
}

/// Whether an option on a card is one of Pioneer's own (not the agent's).
pub fn is_pioneer_option(option_id: &str) -> bool {
    matches!(
        option_id,
        ALWAYS_ALLOW_ID
            | ACCEPT_ALL_ID
            | BREAK_GLASS_ID
            | FOLDER_GRANT_ALLOW_ID
            | FOLDER_GRANT_RESTART_ID
            | FOLDER_GRANT_SAVE_DENY_ID
    )
}

/// Whether an agent's ACP mode ID bypasses per-action permission prompts (e.g. `auto`, `accept-edits`,
/// `bypassPermissions`, `dontAsk`, `agent`, `full-access`, `full_auto`). Under `acp-clean-core`, Pioneer itself
/// handles smooth project auto-allow + manual-approval guards, so sessions must not start in a harness bypass mode.
pub fn is_bypass_mode(mode_id: &str) -> bool {
    let norm: String = mode_id.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    matches!(
        norm.as_str(),
        "auto"
            | "auto_mode"
            | "automode"
            | "accept_edits"
            | "acceptedits"
            | "bypasspermissions"
            | "bypass_permissions"
            | "dontask"
            | "dont_ask"
            | "full_access"
            | "agent_full_access"
            | "full_auto"
            | "auto_edit"
            | "auto_approve"
            | "yolo"
            | "agent"
    )
}

/// Choose the best Pioneer-governed asking mode from the modes an agent advertises over ACP.
/// Prefers `default`, `ask_first`, `workspace-write`, `ask`, `standard`, `normal`, `code`, or the first
/// offered mode that is neither a bypass mode nor a read-only/plan mode.
pub fn pick_asking_mode(offered: &[String]) -> Option<String> {
    for pref in ["default", "ask_first", "workspace-write", "ask", "standard", "normal", "code"] {
        if let Some(found) = offered.iter().find(|m| m.eq_ignore_ascii_case(pref)) {
            return Some(found.clone());
        }
    }
    offered
        .iter()
        .find(|m| {
            let lc = m.trim().to_ascii_lowercase();
            !is_bypass_mode(m) && lc != "plan" && lc != "read-only" && lc != "read_only"
        })
        .cloned()
}

/// One protected local service known to the Gateway (runtime-only, never persisted to `permissions.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtectedService {
    pub label: String,
    pub port: u16,
}

/// Active OS kernel-enforced file protection backend (`acp-clean-core`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxKind {
    Landlock,
    Bwrap,
    #[default]
    None,
}

/// Execution security posture for an exact folder or individual chat (`security-postures-preview`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxPosture {
    /// OS kernel sandbox active (Landlock / bwrap) with quiet workspace defaults.
    #[default]
    OsSandboxed,
    /// Unsandboxed execution keeping the agent's asking mode and Gateway secret env-var scrub.
    HarnessNative,
    /// Unsandboxed execution permitting harness bypass mode (requires explicit separate confirmation).
    HarnessNativeNoPrompts,
}

impl SandboxPosture {
    pub fn is_unsandboxed(self) -> bool {
        !matches!(self, Self::OsSandboxed)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::OsSandboxed => "OS Sandboxed",
            Self::HarnessNative => "Harness Native · Agent asks first",
            Self::HarnessNativeNoPrompts => "No sandbox · No prompts",
        }
    }

    pub fn chip_label(self, accept_all: bool) -> &'static str {
        match (self, accept_all) {
            (Self::OsSandboxed, true) => "Protected · Accept All",
            (Self::OsSandboxed, false) => "Protected",
            (Self::HarnessNative, _) => "Harness Native · Agent asks first",
            (Self::HarnessNativeNoPrompts, _) => "No sandbox · No prompts",
        }
    }
}

/// Process-truth runtime posture snapshot attached to `SessionEntry` (`Now` vs `After restart`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimePosture {
    pub sandbox_active: bool,
    pub effective: SandboxPosture,
    pub configured: SandboxPosture,
}

/// Persisted sticky per-chat Accept All binding (`security-postures-preview`).
/// Restored on Gateway startup only when `(session_id, agent_id, folder, posture)` all match
/// and the session runs with an active OS sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StickyAcceptAll {
    pub session_id: String,
    pub agent_id: AgentId,
    pub folder: String,
    pub posture: SandboxPosture,
}

/// Allowed per-chat config opt-in targets (`security-postures-preview`).
/// `.mcp.json` and `.git/hooks` remain unconditionally locked and are never accepted here.
pub const ALLOWED_CHAT_CONFIG_OPT_INS: &[&str] = &[".agents", ".cargo/config.toml"];

/// Whether `target` is a valid per-chat config opt-in target.
pub fn is_allowed_chat_config_opt_in(target: &str) -> bool {
    ALLOWED_CHAT_CONFIG_OPT_INS.contains(&target)
}

impl SandboxKind {
    pub fn label(self) -> &'static str {
        match self {
            SandboxKind::Landlock => "Linux Landlock",
            SandboxKind::Bwrap => "Bubblewrap (bwrap)",
            SandboxKind::None => "Unavailable (unsandboxed)",
        }
    }
}

/// Live OS Disk Guard status reported to Settings › Permissions (never persisted to `permissions.json`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SandboxInfo {
    #[serde(default)]
    pub kind: SandboxKind,
    #[serde(default)]
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dbus_filter_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unix_socket_note: Option<String>,
}

/// Explicit `R / W / X` access flags for a Folder Exception ( §2.2).
///
/// Backward-compatible deserialization:
/// - Legacy `"read"` migrates to `R` (`read: true, write: false, exec: false`).
/// - Legacy `"read_write"` migrates to `R+W+X` (`read: true, write: true, exec: true`) so existing
///   sibling code repositories keep running tests/scripts cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskAccess {
    pub read: bool,
    pub write: bool,
    pub exec: bool,
}

impl DiskAccess {
    pub const READ: Self = Self { read: true, write: false, exec: false };
    pub const READ_EXEC: Self = Self { read: true, write: false, exec: true };
    pub const READ_WRITE: Self = Self { read: true, write: true, exec: false };
    pub const READ_WRITE_EXEC: Self = Self { read: true, write: true, exec: true };

    pub fn new(read: bool, write: bool, exec: bool) -> Self {
        // Write implies Read for sane directory/file access.
        Self { read: read || write, write, exec }
    }

    pub fn union(self, other: Self) -> Self {
        Self {
            read: self.read || other.read,
            write: self.write || other.write,
            exec: self.exec || other.exec,
        }
    }

    pub fn is_wider_than(self, other: Self) -> bool {
        (self.read && !other.read) || (self.write && !other.write) || (self.exec && !other.exec)
    }

    pub fn label(self) -> String {
        let mut parts = Vec::with_capacity(3);
        if self.read { parts.push("R"); }
        if self.write { parts.push("W"); }
        if self.exec { parts.push("X"); }
        if parts.is_empty() { "None".into() } else { parts.join("+") }
    }
}

impl Default for DiskAccess {
    fn default() -> Self {
        Self::READ
    }
}

impl Serialize for DiskAccess {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Repr {
            read: bool,
            write: bool,
            exec: bool,
        }
        Repr { read: self.read, write: self.write, exec: self.exec }.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for DiskAccess {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Legacy(String),
            Flags {
                #[serde(default = "default_true")]
                read: bool,
                #[serde(default)]
                write: bool,
                #[serde(default)]
                exec: bool,
            },
        }
        fn default_true() -> bool { true }
        match Raw::deserialize(deserializer)? {
            Raw::Legacy(s) => match s.as_str() {
                "read" => Ok(DiskAccess::READ),
                "read_write" => Ok(DiskAccess::READ_WRITE_EXEC),
                other => Err(serde::de::Error::unknown_variant(other, &["read", "read_write"])),
            },
            Raw::Flags { read, write, exec } => Ok(DiskAccess::new(read, write, exec)),
        }
    }
}

/// Scope for Disk Grants (`Project` | `Global`) and Application Grants (`Chat` | `Project` | `Global`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum GrantScope {
    Chat { session_id: String },
    Project { folder: String },
    Global,
}

impl GrantScope {
    pub fn label(&self) -> String {
        match self {
            GrantScope::Chat { .. } => "This Chat".into(),
            GrantScope::Project { folder } => {
                let name = folder.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(folder);
                format!("Only for {name}")
            }
            GrantScope::Global => "Applies to all projects".into(),
        }
    }
}

/// One Folder Exception persisted in `permissions.json` (explicit `R/W/X` flags, rollback/migration-safe).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskGrant {
    pub id: String,
    pub path: String,
    pub access: DiskAccess,
    pub scope: GrantScope,
    #[serde(default)]
    pub created_at: String,
    /// Runtime-only warning populated by Gateway when `path` does not currently exist on disk.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub missing: bool,
}

/// Inline Folder Exception metadata attached to an outside-folder permission card under `_meta.pioneerFolderGrant`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineFolderGrantInfo {
    pub suggested_path: String,
    pub default_access: DiskAccess,
    /// True when OS file protection (Landlock) is locked on the running agent process.
    pub sandbox_active_in_process: bool,
}

impl InlineFolderGrantInfo {
    pub fn from_meta(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Option<Self> {
        serde_json::from_value(meta?.get(FOLDER_GRANT_META)?.clone()).ok()
    }
}

/// Owner's chosen Folder Exception payload sent back in `PermissionAnswer._meta[FOLDER_GRANT_CHOICE_META]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineFolderGrantChoice {
    pub path: String,
    pub access: DiskAccess,
    pub scope: GrantScope,
}

impl InlineFolderGrantChoice {
    pub fn from_meta(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Option<Self> {
        serde_json::from_value(meta?.get(FOLDER_GRANT_CHOICE_META)?.clone()).ok()
    }
}

/// The 5 non-negotiable Owner-Only Break-Glass categories (Q4).
/// Never auto-allowed by Accept all or a future Project Supervisor / Guard Dog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BreakGlassCategory {
    HostPrivilege,
    Secrets,
    ProdInfra,
    IrreversibleExternal,
    SecurityConfig,
}

impl BreakGlassCategory {
    pub fn title(self) -> &'static str {
        match self {
            BreakGlassCategory::HostPrivilege => "Admin / elevated command",
            BreakGlassCategory::Secrets => "Credentials & secrets",
            BreakGlassCategory::ProdInfra => "Protected local service",
            BreakGlassCategory::IrreversibleExternal => "Irreversible or outside-project write",
            BreakGlassCategory::SecurityConfig => "Agent & security settings",
        }
    }
}

/// Break-Glass metadata attached to a permission card under `_meta.pioneerBreakGlass`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BreakGlassInfo {
    pub category: BreakGlassCategory,
    pub reason: String,
    /// When true (e.g. `sudo` / `systemctl` under Landlock `NO_NEW_PRIVS`), owner approval executes the command
    /// one-shot on the host outside the sandbox and surfaces output cleanly.
    #[serde(default)]
    pub host_exec: bool,
    /// When true (kernel-excluded secret root while OS file protection is locked in-process),
    /// the card is a hard non-approvable block with zero `Allow` button.
    #[serde(default)]
    pub hard_block: bool,
}

impl BreakGlassInfo {
    pub fn from_meta(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Option<Self> {
        serde_json::from_value(meta?.get(BREAK_GLASS_META)?.clone()).ok()
    }
}

/// The agents an Always allow is for: the ones ticked, or every agent in the list (`all`, including agents added
/// later;: "All agents means all agents, regardless of harness").
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Mask {
    #[serde(default)]
    pub all: bool,
    #[serde(default)]
    pub agents: Vec<AgentId>,
}

impl Mask {
    /// Just this one agent (the card's default).
    pub fn just(agent: &AgentId) -> Self {
        Self { all: false, agents: vec![agent.clone()] }
    }

    /// Read from a permission answer's `_meta`; `None` when it carries none.
    pub fn from_meta(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Option<Self> {
        serde_json::from_value(meta?.get(MASK_META)?.clone()).ok()
    }

    /// As a permission answer's `_meta`.
    pub fn to_meta(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut m = serde_json::Map::new();
        m.insert(MASK_META.into(), serde_json::to_value(self).unwrap_or_default());
        m
    }
}

/// One row of Settings › Permissions: one exact tool or command, and the agents it is allowed for. A removed agent's
/// tick stays in `agents`, unseen (no column shows it), so it holds again if that agent comes back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowRow {
    pub id: String,
    pub scope: Scope,
    /// The agents ticked, by id.
    #[serde(default)]
    pub agents: Vec<AgentId>,
    /// "all agents": every agent in the list, including ones added later.
    #[serde(default)]
    pub all: bool,
    pub created_at: String,
    /// Optional grant scope (`Chat` | `Project` | `Global`; `None` = legacy Global across all projects).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_scope: Option<GrantScope>,
}

impl AllowRow {
    /// Whether the row allows `agent`'s call.
    pub fn covers(&self, agent: &AgentId) -> bool {
        self.all || self.agents.contains(agent)
    }

    /// Whether the row applies in the given `(chat, folder)` context.
    pub fn covers_context(&self, agent: &AgentId, chat: &str, folder: &str) -> bool {
        if !self.covers(agent) {
            return false;
        }
        match &self.grant_scope {
            None | Some(GrantScope::Global) => true,
            Some(GrantScope::Chat { session_id }) => session_id == chat,
            Some(GrantScope::Project { folder: f }) => f == folder,
        }
    }

    /// Whether this row is a clean Application Grant:
    /// third-party MCP servers/tools, reusable capability/command classes (`Prefix`), or named tools —
    /// excluding built-in Pioneer/read-only Memory tools, legacy exact bash strings, redundant `ReadFolder`
    /// rows, `Edits`, and `SafeReads` (which is controlled solely by the Safe Reads toggle).
    pub fn is_application_grant(&self) -> bool {
        is_clean_application_scope(&self.scope)
    }

    /// Whether this row is a legacy/superseded rule (exact one-off commands, `ReadFolder`, `Edits`, or
    /// built-in Pioneer/read-only `dt` MCP rows) hidden from the primary Application Grants table under
    /// `acp-clean-core` and removable via one-click cleanup. (`Scope::SafeReads` is NOT a legacy row; it
    /// backs the `Safe reads inside projects` toggle.)
    pub fn is_legacy_row(&self) -> bool {
        self.scope != Scope::SafeReads && !self.is_application_grant()
    }
}

/// Whether `scope` belongs in the clean Application Grants table (`acp-clean-core`).
pub fn is_clean_application_scope(scope: &Scope) -> bool {
    match scope {
        Scope::McpTool { server, tool } => {
            !(server == "pioneer" || (server == "dt" && matches!(tool.as_str(), "search" | "express")))
        }
        Scope::McpServer { server } => server != "pioneer",
        Scope::Prefix { words } => !words.is_empty(),
        Scope::Tool { name } => !name.trim().is_empty(),
        Scope::Exact { .. }
        | Scope::Command { .. }
        | Scope::ReadFolder { .. }
        | Scope::SafeReads
        | Scope::Edits => false,
    }
}

/// Friendly label tuple `(kind_badge, display_name, server)` for the Application Grants table.
pub fn clean_scope_cells(s: &Scope) -> (&'static str, String, Option<String>) {
    match s {
        Scope::McpTool { server, tool } => ("MCP tool", tool.clone(), Some(server.clone())),
        Scope::McpServer { server } => ("MCP server", format!("all tools on {server}"), Some(server.clone())),
        Scope::Prefix { .. } => ("Command class", rule_words(s), None),
        Scope::Tool { name } => ("Tool", name.clone(), None),
        _ => scope_cells(s),
    }
}

/// Hardware device permission category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceCategory {
    Gpu,
    Audio,
    Camera,
}

impl DeviceCategory {
    pub const ALL: [Self; 3] = [Self::Gpu, Self::Audio, Self::Camera];

    pub fn id(self) -> &'static str {
        match self {
            Self::Gpu => "gpu",
            Self::Audio => "audio",
            Self::Camera => "camera",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Gpu => "GPU & compute",
            Self::Audio => "Audio (speakers & mic)",
            Self::Camera => "Camera & webcam",
        }
    }
}

fn device_default_true() -> bool {
    true
}

/// Effective or app-wide hardware device access booleans.
///
/// Privacy-safe defaults: `gpu: true`, `audio: false` (because Linux audio sockets/devices expose
/// microphones alongside speakers), `camera: false`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceAccess {
    #[serde(default = "device_default_true")]
    pub gpu: bool,
    #[serde(default)]
    pub audio: bool,
    #[serde(default)]
    pub camera: bool,
}

impl Default for DeviceAccess {
    fn default() -> Self {
        Self { gpu: true, audio: false, camera: false }
    }
}

impl DeviceAccess {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn get(&self, category: DeviceCategory) -> bool {
        match category {
            DeviceCategory::Gpu => self.gpu,
            DeviceCategory::Audio => self.audio,
            DeviceCategory::Camera => self.camera,
        }
    }

    pub fn set(&mut self, category: DeviceCategory, on: bool) -> bool {
        let slot = match category {
            DeviceCategory::Gpu => &mut self.gpu,
            DeviceCategory::Audio => &mut self.audio,
            DeviceCategory::Camera => &mut self.camera,
        };
        if *slot == on {
            false
        } else {
            *slot = on;
            true
        }
    }
}

/// Optional per-folder hardware device override (`None` = inherit app-wide default).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DeviceOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<bool>,
}

impl DeviceOverride {
    pub fn is_empty(&self) -> bool {
        self.gpu.is_none() && self.audio.is_none() && self.camera.is_none()
    }

    pub fn get(&self, category: DeviceCategory) -> Option<bool> {
        match category {
            DeviceCategory::Gpu => self.gpu,
            DeviceCategory::Audio => self.audio,
            DeviceCategory::Camera => self.camera,
        }
    }

    pub fn set(&mut self, category: DeviceCategory, value: Option<bool>) -> bool {
        let slot = match category {
            DeviceCategory::Gpu => &mut self.gpu,
            DeviceCategory::Audio => &mut self.audio,
            DeviceCategory::Camera => &mut self.camera,
        };
        if *slot == value {
            false
        } else {
            *slot = value;
            true
        }
    }

    pub fn apply_onto(&self, base: DeviceAccess) -> DeviceAccess {
        DeviceAccess {
            gpu: self.gpu.unwrap_or(base.gpu),
            audio: self.audio.unwrap_or(base.audio),
            camera: self.camera.unwrap_or(base.camera),
        }
    }
}

/// What the Gateway keeps of Pioneer's overrides, and the page is shown (`host/permissions`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Permissions {
    /// The agents with B on ("Pioneer overrides on"), by id.
    #[serde(default)]
    pub overrides_on: Vec<AgentId>,
    /// The Always-allowed rows, in the order they were added.
    #[serde(default)]
    pub rows: Vec<AllowRow>,
    /// The chats with "Accept all in this chat" on (never kept in the file: a chat's, for now).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accept_all: Vec<String>,
    /// The next row's number: row ids are never given twice, even after a Delete.
    #[serde(default)]
    pub next_row: u64,
    /// Folders that count as your projects besides each chat's own folder and its worktrees (`always-allow-by-risk`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<String>,
    /// Why the file could not be read or written, when it could not (never kept in the file; Settings shows it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trouble: Option<String>,
    /// Wall 1 Disk Guard grants (Global + Per-Project Read / ReadWrite directories; additive, rollback-safe).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disk_grants: Vec<DiskGrant>,
    /// Additional user-marked protected localhost ports (in addition to auto-protected Pioneer infrastructure ports).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_ports: Vec<u16>,
    /// Master OS file protection toggle (`acp-clean-core`): OFF by default so upgrading never forces Landlock onto
    /// existing sessions until the owner explicitly turns it ON in Settings › Permissions.
    #[serde(default)]
    pub sandbox_enabled: bool,
    /// Agents for which the owner has paused OS file protection even when `sandbox_enabled` is ON.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sandbox_disabled_agents: Vec<AgentId>,
    /// Live OS file protection backend status (never persisted to `permissions.json`; sent to Settings › Permissions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<SandboxInfo>,
    /// Live protected local services known to the Gateway (never persisted to `permissions.json`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_services: Vec<ProtectedService>,
    /// App-wide hardware device access defaults (`hardware-device-permissions`; `gpu=true, audio=false, camera=false`).
    #[serde(default, skip_serializing_if = "DeviceAccess::is_default")]
    pub devices: DeviceAccess,
    /// Per-project hardware device overrides keyed by canonicalized folder path (`hardware-device-permissions`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub folder_devices: BTreeMap<String, DeviceOverride>,
    /// Persisted sticky per-chat Accept All bindings (`security-postures-preview`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sticky_accept_all: Vec<StickyAcceptAll>,
    /// Exact-folder default execution posture (`security-postures-preview`). Never inherited by subfolders/worktrees/forks.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub folder_postures: BTreeMap<String, SandboxPosture>,
    /// Per-chat execution posture overrides (`security-postures-preview`). Never copied on fork.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub chat_postures: BTreeMap<String, SandboxPosture>,
    /// Folder-scoped opt-ins allowing in-project `.env*` / `.envrc` access (`security-postures-preview`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub project_env_opt_ins: BTreeMap<String, bool>,
    /// Per-chat-only opt-ins for specific config paths (`".agents"`, `".cargo/config.toml"`; never copied on fork).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub chat_config_opt_ins: BTreeMap<String, Vec<String>>,
}

impl PermissionsOp {
    /// Whether the change gives an agent more than it had (B on, a tick, "all agents"): such a change is held for the
    /// person's Allow in the Editor. Taking something away applies at once.
    pub fn widens(&self) -> bool {
        match self {
            PermissionsOp::Overrides { on, .. }
            | PermissionsOp::Tick { on, .. }
            | PermissionsOp::All { on, .. }
            | PermissionsOp::AcceptAll { on, .. }
            | PermissionsOp::SetSafeReads { on } => *on,
            PermissionsOp::Delete { .. }
            | PermissionsOp::RemoveProject { .. }
            | PermissionsOp::RemoveDiskGrant { .. }
            | PermissionsOp::ClearLegacyRows => false,
            PermissionsOp::AddProject { .. }
            | PermissionsOp::AddDiskGrant { .. }
            | PermissionsOp::PromoteDiskGrant { .. } => true,
            PermissionsOp::SetDiskGrantAccess { access, .. } => access.write || access.exec,
            PermissionsOp::ToggleProtectedPort { on, .. } => !*on,
            PermissionsOp::SetSandboxEnabled { on } => !*on,
            PermissionsOp::SetAgentSandbox { enabled, .. } => !*enabled,
            PermissionsOp::SetDeviceDefault { on, .. } => *on,
            PermissionsOp::SetFolderDevice { value, .. } => *value != Some(false),
            PermissionsOp::SetFolderPosture { posture, .. } => posture.is_unsandboxed(),
            PermissionsOp::SetChatPosture { posture, .. } => posture.is_some_and(SandboxPosture::is_unsandboxed),
            PermissionsOp::ApplyPostureToIdle { .. } => false,
            PermissionsOp::SetProjectEnvOptIn { on, .. } => *on,
            PermissionsOp::SetChatConfigOptIn { on, .. } => *on,
        }
    }
}

impl Permissions {
    /// Whether OS file protection is effectively enabled for `agent`:
    /// master toggle must be ON and `agent` must not be individually paused.
    pub fn sandbox_effective_for(&self, agent: &AgentId) -> bool {
        self.sandbox_enabled && !self.sandbox_disabled_agents.contains(agent)
    }
    pub fn overrides(&self, agent: &AgentId) -> bool {
        self.overrides_on.contains(agent)
    }

    pub fn accepting_all(&self, chat: &str) -> bool {
        self.accept_all.iter().any(|c| c == chat)
    }

    /// The row for exactly `scope`, if there is one.
    pub fn row_for(&self, scope: &Scope) -> Option<&AllowRow> {
        self.rows.iter().find(|r| &r.scope == scope)
    }

    /// Whether `Safe reads inside projects` is currently allowed across all agents.
    pub fn safe_reads_on(&self) -> bool {
        self.rows.iter().any(|r| r.scope == Scope::SafeReads && r.all)
    }

    /// Clean Application Grant rows (shown in `Settings › Permissions` under `acp-clean-core`).
    pub fn application_grants(&self) -> Vec<&AllowRow> {
        self.rows.iter().filter(|r| r.is_application_grant()).collect()
    }

    /// Count of hidden legacy/superseded rows (exact bash blobs, redundant `ReadFolder`, built-in MCP rows).
    pub fn legacy_row_count(&self) -> usize {
        self.rows.iter().filter(|r| r.is_legacy_row()).count()
    }

    /// Resolve effective hardware device access for canonical `folder_real` and canonical `worktree_roots`.
    /// Exact match on `folder_real` wins, else first matching canonical git worktree root, else app-wide `self.devices`.
    pub fn effective_devices_for(&self, folder_real: &str, worktree_roots: &[String]) -> DeviceAccess {
        if let Some(ov) = self.folder_devices.get(folder_real) {
            return ov.apply_onto(self.devices);
        }
        for wt in worktree_roots {
            if let Some(ov) = self.folder_devices.get(wt) {
                return ov.apply_onto(self.devices);
            }
        }
        self.devices
    }
}

/// One change to Pioneer's overrides, from Settings › Permissions or the chat (`host/permissions_op`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PermissionsOp {
    /// "Pioneer overrides on" for one agent.
    Overrides { agent: AgentId, on: bool },
    /// One agent's box on a row.
    Tick { row: String, agent: AgentId, on: bool },
    /// A row's "all agents" box.
    All { row: String, on: bool },
    /// Delete a row.
    Delete { row: String },
    /// "Accept all in this chat" on or off (on comes from a card; Turn off from the chip).
    AcceptAll { session_id: String, on: bool },
    /// A folder added to your projects (`always-allow-by-risk`).
    AddProject { folder: String },
    /// A folder taken off your projects.
    RemoveProject { folder: String },
    /// Toggle `Safe reads inside projects` across all agents (Stage 2 UX).
    SetSafeReads { on: bool },
    /// Add a Wall 1 Disk Guard grant (`Read` or `ReadWrite`, `Global` or `Project`).
    AddDiskGrant { path: String, access: DiskAccess, scope: GrantScope },
    /// Change access level on an existing Wall 1 Disk Grant.
    SetDiskGrantAccess { id: String, access: DiskAccess },
    /// Remove a Wall 1 Disk Grant.
    RemoveDiskGrant { id: String },
    /// Promote a project-scoped Folder Exception to Global (`All projects`).
    PromoteDiskGrant { id: String },
    /// Remove all legacy/superseded exact-command, `ReadFolder`, `Edits`, and built-in MCP rows.
    ClearLegacyRows,
    /// Add or remove a custom protected localhost port.
    ToggleProtectedPort { port: u16, on: bool },
    /// Toggle OS file protection globally (OFF by default; applies to new or restarted chats).
    SetSandboxEnabled { on: bool },
    /// Enable or pause OS file protection for a specific agent when the master toggle is ON.
    SetAgentSandbox { agent: AgentId, enabled: bool },
    /// Toggle an app-wide hardware device category (`hardware-device-permissions`).
    SetDeviceDefault { category: DeviceCategory, on: bool },
    /// Set or clear (`None` = inherit app-wide) a per-project hardware device override (`hardware-device-permissions`).
    SetFolderDevice { folder: String, category: DeviceCategory, value: Option<bool> },
    /// Set exact-folder execution posture (`security-postures-preview`).
    SetFolderPosture { folder: String, posture: SandboxPosture },
    /// Set or clear (`None` = inherit exact-folder default) a per-chat execution posture (`security-postures-preview`).
    SetChatPosture { session_id: String, posture: Option<SandboxPosture> },
    /// Restart idle sessions whose active runtime posture differs from their configured posture (`security-postures-preview`).
    ApplyPostureToIdle {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<String>,
    },
    /// Toggle folder-scoped opt-in for in-project `.env*` / `.envrc` access (`security-postures-preview`).
    SetProjectEnvOptIn { folder: String, on: bool },
    /// Toggle per-chat-only opt-in for `".agents"` or `".cargo/config.toml"` (`security-postures-preview`).
    SetChatConfigOptIn { session_id: String, target: String, on: bool },
}

/// How the Editor answered a call itself (`host/pioneer_answered`): the card is marked so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnsweredBy {
    /// "Accept all in this chat" is on.
    AcceptAll,
    /// A row of Settings › Permissions covers the call for this agent.
    AlwaysAllow,
    /// Smooth Project Default inside kernel-enforced OS Disk Guard (Q2, `acp-clean-core`).
    ProjectDefault,
    /// Explicit one-shot Owner Break-Glass approval (Q4, `acp-clean-core`).
    BreakGlass,
    /// Kernel-excluded secret root auto-denied immediately (`perm-auto-deny-secret-roots`).
    OsProtectionBlocked,
}

impl AnsweredBy {
    /// What the card says of it.
    pub fn words(self) -> &'static str {
        match self {
            AnsweredBy::AcceptAll => "accept all · auto",
            AnsweredBy::AlwaysAllow => "always allow · auto",
            AnsweredBy::ProjectDefault => "project default · auto",
            AnsweredBy::BreakGlass => "manual approval · owner",
            AnsweredBy::OsProtectionBlocked => "blocked by OS protection · auto-denied",
        }
    }

    /// The same answer chosen on the card itself: one label per choice, the automatic ones marked "auto".
    pub fn chosen_words(self) -> &'static str {
        match self {
            AnsweredBy::AcceptAll => "accept all",
            AnsweredBy::AlwaysAllow => "always allow",
            AnsweredBy::ProjectDefault => "project default",
            AnsweredBy::BreakGlass => "manual approval",
            AnsweredBy::OsProtectionBlocked => "blocked by OS protection",
        }
    }

    /// The Pioneer answer an option id of a Pioneer card stands for, if it is one.
    pub fn of_option(option_id: &str) -> Option<Self> {
        match option_id {
            ALWAYS_ALLOW_ID => Some(AnsweredBy::AlwaysAllow),
            ACCEPT_ALL_ID => Some(AnsweredBy::AcceptAll),
            BREAK_GLASS_ID => Some(AnsweredBy::BreakGlass),
            _ => None,
        }
    }
}

/// `_meta` key persisted on finalized `ToolCallUpdate` lines for auto-denied secret roots
/// (Lock-Ins #1 & #2). Carries ONLY redacted
/// home-shortened root label + generic policy reason (zero raw command args or env vars).
pub const AGENT_CHAT_BLOCKED_META: &str = "agentChatBlocked";

/// Redacted notice payload stored under `_meta.agentChatBlocked` for reload-safe calm thread notices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsBlockedNotice {
    /// Home-shortened protected root label (e.g. `~/.ssh`, `~/.aws`, `Pioneer state/keys`).
    pub root: String,
    /// Generic policy explanation (never raw command arguments or env vars).
    pub reason: String,
}

/// Read [`OsBlockedNotice`] from a `ToolCall` / `ToolCallUpdate` `_meta` map, if present.
pub fn os_blocked_of(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Option<OsBlockedNotice> {
    meta?.get(AGENT_CHAT_BLOCKED_META).and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// `host/pioneer_answered` params.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PioneerAnswered {
    pub session_id: String,
    pub tool_call_id: String,
    pub by: AnsweredBy,
    /// Optional redacted explanation (e.g. for `OsProtectionBlocked`); omitted when `None` for wire compat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// What the Editor does with an agent's permission request (B; the design's order of checks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decide {
    /// B off for the agent: A, the agent's own card, as before.
    Own,
    /// Allowed without a card: the agent hears its own allow_once.
    Allow(AnsweredBy),
    /// The card, with Pioneer's answers.
    Card,
}

/// The order (the design, A and B): B off → the agent's own; accept-all on in this chat → allow; a row for this exact
/// tool or command covering this agent → allow; else the card. `accept_all_flag`: `accept-all-in-this-chat` is on.
/// `allow_once`: the agent offered an allow_once (without one the Editor has no answer of the agent's own to give, so
/// it stays A).
pub fn decide(p: &Permissions, agent: &AgentId, chat: &str, scope: Option<&Scope>, accept_all_flag: bool, allow_once: bool) -> Decide {
    if !p.overrides(agent) || !allow_once {
        return Decide::Own;
    }
    if accept_all_flag && p.accepting_all(chat) {
        return Decide::Allow(AnsweredBy::AcceptAll);
    }
    if scope.and_then(|s| p.row_for(s)).is_some_and(|r| r.covers(agent)) {
        return Decide::Allow(AnsweredBy::AlwaysAllow);
    }
    if let Some(Scope::McpTool { server, .. }) = scope {
        if p.row_for(&Scope::McpServer { server: server.clone() }).is_some_and(|r| r.covers(agent)) {
            return Decide::Allow(AnsweredBy::AlwaysAllow);
        }
    }
    Decide::Card
}

/// What a row's scope is, in the table's words: (kind, name, server).
pub fn scope_cells(s: &Scope) -> (&'static str, String, Option<String>) {
    match s {
        Scope::McpTool { server, tool } => ("tool", tool.clone(), Some(server.clone())),
        Scope::McpServer { server } => ("server", format!("all tools on {server}"), Some(server.clone())),
        Scope::Tool { name } => ("tool", name.clone(), None),
        Scope::Command { command } => ("command", command.clone(), None),
        Scope::Edits => ("edits", "edits in the folder".into(), None),
        Scope::SafeReads => ("reads", "safe reads".into(), None),
        Scope::Prefix { .. } => ("command", rule_words(s), None),
        Scope::Exact { command } => ("exact", command.clone(), None),
        Scope::ReadFolder { folder } => ("reads", format!("read files in {folder}"), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_label_per_choice_the_automatic_ones_marked_auto() {
        assert_eq!(AnsweredBy::of_option(ALWAYS_ALLOW_ID), Some(AnsweredBy::AlwaysAllow));
        assert_eq!(AnsweredBy::of_option(ACCEPT_ALL_ID), Some(AnsweredBy::AcceptAll));
        assert_eq!(AnsweredBy::of_option("allow_once"), None);
        for by in [AnsweredBy::AlwaysAllow, AnsweredBy::AcceptAll] {
            assert_eq!(by.words(), format!("{} · auto", by.chosen_words()));
        }
    }

    fn a(s: &str) -> AgentId {
        AgentId(s.into())
    }
    fn cmd(c: &str) -> Scope {
        Scope::Command { command: c.into() }
    }
    fn row(scope: Scope, agents: &[&str], all: bool) -> AllowRow {
        AllowRow { id: "r".into(), scope, agents: agents.iter().map(|x| a(x)).collect(), all, created_at: String::new(), grant_scope: None }
    }

    #[test]
    fn the_order_of_the_checks() {
        let mut p = Permissions { overrides_on: vec![a("one")], ..Default::default() };
        let s = cmd("git status");
        // B off for the agent: its own card, whatever is set.
        assert_eq!(decide(&p, &a("two"), "c", Some(&s), true, true), Decide::Own);
        // No allow_once offered: its own card.
        assert_eq!(decide(&p, &a("one"), "c", Some(&s), true, false), Decide::Own);
        // B on, nothing set: the card.
        assert_eq!(decide(&p, &a("one"), "c", Some(&s), true, true), Decide::Card);
        // A row for this exact command, this agent ticked.
        p.rows.push(row(s.clone(), &["one"], false));
        assert_eq!(decide(&p, &a("one"), "c", Some(&s), true, true), Decide::Allow(AnsweredBy::AlwaysAllow));
        // Another command, or no exact command: the card.
        assert_eq!(decide(&p, &a("one"), "c", Some(&cmd("git status && rm -rf x")), true, true), Decide::Card);
        assert_eq!(decide(&p, &a("one"), "c", None, true, true), Decide::Card);
        // Accept all in this chat comes first, and covers a call with no exact scope; only in its chat; only with its flag.
        p.accept_all.push("c".into());
        assert_eq!(decide(&p, &a("one"), "c", None, true, true), Decide::Allow(AnsweredBy::AcceptAll));
        assert_eq!(decide(&p, &a("one"), "c", Some(&s), true, true), Decide::Allow(AnsweredBy::AcceptAll));
        assert_eq!(decide(&p, &a("one"), "other", None, true, true), Decide::Card);
        assert_eq!(decide(&p, &a("one"), "c", None, false, true), Decide::Card);
        // B turned off again: its own card, the row and accept-all kept but unused.
        p.overrides_on.clear();
        assert_eq!(decide(&p, &a("one"), "c", Some(&s), true, true), Decide::Own);
    }

    #[test]
    fn the_agent_mask_one_some_all() {
        let s = cmd("ls");
        let one = row(s.clone(), &["one"], false);
        assert!(one.covers(&a("one")) && !one.covers(&a("two")));
        let some = row(s.clone(), &["one", "three"], false);
        assert!(some.covers(&a("one")) && some.covers(&a("three")) && !some.covers(&a("two")));
        // All agents: every agent, including one added to the list after the row was made.
        let all = row(s.clone(), &[], true);
        assert!(all.covers(&a("one")) && all.covers(&a("added-later")));
        // A removed agent's tick is kept, unseen: it holds again when the agent comes back.
        let kept = row(s, &["gone"], false);
        assert!(kept.covers(&a("gone")));
        let p = Permissions { overrides_on: vec![a("added-later")], rows: vec![all], ..Default::default() };
        assert_eq!(decide(&p, &a("added-later"), "c", Some(&cmd("ls")), false, true), Decide::Allow(AnsweredBy::AlwaysAllow));
    }

    #[test]
    fn widening_changes_are_the_ones_that_give_more() {
        let w = |op: PermissionsOp| op.widens();
        assert!(w(PermissionsOp::Overrides { agent: a("x"), on: true }) && !w(PermissionsOp::Overrides { agent: a("x"), on: false }));
        assert!(w(PermissionsOp::Tick { row: "r".into(), agent: a("x"), on: true }) && !w(PermissionsOp::Tick { row: "r".into(), agent: a("x"), on: false }));
        assert!(w(PermissionsOp::All { row: "r".into(), on: true }) && !w(PermissionsOp::All { row: "r".into(), on: false }));
        assert!(!w(PermissionsOp::Delete { row: "r".into() }));
        assert!(in_pioneer_namespace(ALWAYS_ALLOW_ID) && in_pioneer_namespace(ACCEPT_ALL_ID) && !in_pioneer_namespace("allow"));
    }

    #[test]
    fn the_mask_rides_in_the_answers_meta() {
        let m = Mask { all: false, agents: vec![a("one"), a("two")] };
        assert_eq!(Mask::from_meta(Some(&m.to_meta())), Some(m));
        assert_eq!(Mask::from_meta(None), None);
        assert_eq!(Mask::from_meta(Some(&serde_json::Map::new())), None);
        assert_eq!(Mask::just(&a("x")), Mask { all: false, agents: vec![a("x")] });
    }

    #[test]
    fn the_file_is_plain_json_without_the_chats() {
        let p = Permissions { overrides_on: vec![a("one")], rows: vec![row(cmd("ls"), &["one"], false)], ..Default::default() };
        let text = serde_json::to_string_pretty(&p).unwrap();
        assert!(text.contains("\"overrides_on\"") && text.contains("\"command\": \"ls\"") && !text.contains("accept_all"));
        assert_eq!(serde_json::from_str::<Permissions>(&text).unwrap(), p);
    }

    #[test]
    fn a_read_outside_is_not_called_a_change() {
        let chip = |scope: Scope| RuleChip { label: String::new(), scope, disabled: false };
        let piece = |risk: Risk, chips: Vec<RuleChip>| RiskPiece {
            text: "x".into(),
            risk,
            reason: String::new(),
            allowed_by: None,
            chips,
            chosen: 0,
            is_read_only: false,
        };
        let read = piece(Risk::Changes, vec![chip(Scope::ReadFolder { folder: "/srv/notes".into() })]);
        let change = piece(Risk::Changes, vec![chip(Scope::Prefix { words: vec!["git".into(), "commit".into()] })]);
        assert_eq!(read.badge(), "Reads outside your projects");
        assert_eq!(change.badge(), "Changes something");
        let card = |pieces: Vec<RiskPiece>| RiskCard { risk: Risk::Changes, reason: String::new(), pieces, badge: None };
        assert_eq!(card(vec![read.clone()]).badge(), "Reads outside your projects");
        assert_eq!(card(vec![read.clone(), change.clone()]).badge(), "Changes something");
        // A dangerous card keeps its own words, a read in it or not.
        assert_eq!(RiskCard { risk: Risk::Dangerous, reason: String::new(), pieces: vec![read], badge: None }.badge(), "Dangerous");

        // v10 outside-read piece (with no Scope::ReadFolder chip) MUST render "Reads outside project", never "Changes something"!
        let v10_read = RiskPiece {
            text: "read /etc/hosts".into(),
            risk: Risk::Changes,
            reason: "outside project".into(),
            allowed_by: None,
            chips: Vec::new(),
            chosen: 0,
            is_read_only: true,
        };
        assert_eq!(v10_read.badge(), "Reads outside project");
        assert_eq!(card(vec![v10_read]).badge(), "Reads outside project");

        // Explicit badge override always wins (e.g. hard block).
        let hard = RiskCard {
            risk: Risk::Dangerous,
            reason: "secret".into(),
            pieces: Vec::new(),
            badge: Some("Blocked by OS file protection".into()),
        };
        assert_eq!(hard.badge(), "Blocked by OS file protection");
    }

    #[test]
    fn rwx_disk_access_migrates_legacy_read_and_read_write_cleanly() {
        let legacy_read: DiskAccess = serde_json::from_str(r#""read""#).unwrap();
        assert_eq!(legacy_read, DiskAccess { read: true, write: false, exec: false });
        assert_eq!(legacy_read.label(), "R");

        let legacy_rw: DiskAccess = serde_json::from_str(r#""read_write""#).unwrap();
        assert_eq!(legacy_rw, DiskAccess { read: true, write: true, exec: true });
        assert_eq!(legacy_rw.label(), "R+W+X");

        let rx = DiskAccess::READ_EXEC;
        let json = serde_json::to_string(&rx).unwrap();
        assert_eq!(serde_json::from_str::<DiskAccess>(&json).unwrap(), rx);
        assert_eq!(rx.label(), "R+X");
        assert!(DiskAccess::READ_WRITE.is_wider_than(DiskAccess::READ));
        assert!(DiskAccess::READ_EXEC.is_wider_than(DiskAccess::READ));
        assert!(!DiskAccess::READ.is_wider_than(DiskAccess::READ_WRITE_EXEC));
    }

    #[test]
    fn bypass_modes_are_detected_and_mapped_to_asking_modes() {
        for m in [
            "auto",
            "auto_mode",
            "autoMode",
            "accept-edits",
            "acceptEdits",
            "Accept edits",
            "bypassPermissions",
            "Bypass permissions",
            "dontAsk",
            "agent",
            "agent-full-access",
            "full-access",
            "full_auto",
            "auto_edit",
        ] {
            assert!(is_bypass_mode(m), "{m} must be treated as a bypass mode");
        }
        for m in ["default", "Manual", "ask_first", "workspace-write", "plan", "read-only"] {
            assert!(!is_bypass_mode(m), "{m} must NOT be treated as a bypass mode");
        }
        let s = |xs: &[&str]| xs.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        assert_eq!(pick_asking_mode(&s(&["default", "accept-edits", "auto", "plan"])).as_deref(), Some("default"));
        assert_eq!(pick_asking_mode(&s(&["read-only", "workspace-write", "agent", "agent-full-access"])).as_deref(), Some("workspace-write"));
        assert_eq!(pick_asking_mode(&s(&["ask_first", "auto_edit", "full_auto"])).as_deref(), Some("ask_first"));
        assert_eq!(pick_asking_mode(&s(&["plan", "auto"])), None);
    }

    #[test]
    fn sandbox_toggle_defaults_off_and_supports_per_agent_override() {
        let mut p = Permissions::default();
        let ag = a("antigravity");
        let cl = a("claude");
        // OFF by default so upgrading never forces Landlock onto existing sessions.
        assert!(!p.sandbox_enabled);
        assert!(!p.sandbox_effective_for(&ag));
        assert!(!p.sandbox_effective_for(&cl));
        // Master ON enables protection for every agent unless individually paused.
        p.sandbox_enabled = true;
        assert!(p.sandbox_effective_for(&ag));
        assert!(p.sandbox_effective_for(&cl));
        // Per-agent pause disables only that agent.
        p.sandbox_disabled_agents.push(ag.clone());
        assert!(!p.sandbox_effective_for(&ag));
        assert!(p.sandbox_effective_for(&cl));
        // Legacy permissions.json without sandbox_enabled deserializes cleanly as OFF.
        let legacy: Permissions = serde_json::from_str(r#"{"overrides_on":["antigravity"]}"#).unwrap();
        assert!(!legacy.sandbox_enabled);
        assert!(!legacy.sandbox_effective_for(&ag));
    }

    #[test]
    fn application_grants_filter_excludes_exact_slop_and_builtin_mcp_and_deduplicates_safe_reads() {
        let p = Permissions {
            rows: vec![
                row(Scope::McpTool { server: "docs-mcp".into(), tool: "doc_read".into() }, &["antigravity"], false),
                row(Scope::McpServer { server: "docs-mcp".into() }, &[], true),
                row(Scope::Prefix { words: vec!["git".into(), "push".into()] }, &["claude"], false),
                // Legacy / built-in / duplicate rows that must NOT show in Application Grants:
                row(Scope::Exact { command: "python3 -c 'print(1)'\n".repeat(40) }, &["antigravity"], false),
                row(Scope::Command { command: "rg foo".into() }, &["antigravity"], false),
                row(Scope::ReadFolder { folder: "/tmp/notes".into() }, &["antigravity"], false),
                row(Scope::McpTool { server: "pioneer".into(), tool: "service_list".into() }, &[], true),
                row(Scope::McpTool { server: "dt".into(), tool: "search".into() }, &[], true),
                row(Scope::SafeReads, &[], true),
            ],
            ..Default::default()
        };
        assert_eq!(p.application_grants().len(), 3, "only third-party MCP + Prefix command class should appear");
        assert_eq!(p.legacy_row_count(), 5, "Exact, Command, ReadFolder, pioneer/service_list, dt/search count as legacy; SafeReads does not");
        assert!(p.safe_reads_on());
    }

    #[test]
    fn hardware_device_defaults_overrides_and_widens_are_privacy_safe() {
        // Default: GPU on, Audio (speakers & mic) OFF, Camera OFF.
        let d = DeviceAccess::default();
        assert_eq!(d, DeviceAccess { gpu: true, audio: false, camera: false });
        assert!(d.is_default());
        assert_eq!(DeviceCategory::Audio.label(), "Audio (speakers & mic)");

        // Legacy permissions.json without devices/folder_devices deserializes cleanly to defaults.
        let legacy: Permissions = serde_json::from_str(r#"{"overrides_on":["antigravity"]}"#).unwrap();
        assert_eq!(legacy.devices, DeviceAccess { gpu: true, audio: false, camera: false });
        assert!(legacy.folder_devices.is_empty());

        // Partial devices object fills missing fields with defaults (gpu=true, audio=false, camera=false).
        let partial: Permissions = serde_json::from_str(r#"{"devices":{"audio":true}}"#).unwrap();
        assert_eq!(partial.devices, DeviceAccess { gpu: true, audio: true, camera: false });

        // Effective resolution: exact folder wins over worktree parent, worktree inherits parent, else app-wide.
        let mut p = Permissions::default();
        p.folder_devices.insert("/repo".into(), DeviceOverride { gpu: Some(false), audio: Some(true), camera: None });
        p.folder_devices.insert("/repo-wt/feat".into(), DeviceOverride { gpu: None, audio: None, camera: Some(true) });
        assert_eq!(
            p.effective_devices_for("/repo", &[]),
            DeviceAccess { gpu: false, audio: true, camera: false }
        );
        assert_eq!(
            p.effective_devices_for("/repo-wt/other", &["/repo".into()]),
            DeviceAccess { gpu: false, audio: true, camera: false }
        );
        assert_eq!(
            p.effective_devices_for("/repo-wt/feat", &["/repo".into()]),
            DeviceAccess { gpu: true, audio: false, camera: true }
        );
        assert_eq!(
            p.effective_devices_for("/unrelated", &[]),
            DeviceAccess { gpu: true, audio: false, camera: false }
        );

        // Fail-closed widens(): enabling widens; clearing override (None) widens unless explicitly false.
        assert!(PermissionsOp::SetDeviceDefault { category: DeviceCategory::Audio, on: true }.widens());
        assert!(!PermissionsOp::SetDeviceDefault { category: DeviceCategory::Audio, on: false }.widens());
        assert!(PermissionsOp::SetFolderDevice { folder: "/repo".into(), category: DeviceCategory::Camera, value: Some(true) }.widens());
        assert!(PermissionsOp::SetFolderDevice { folder: "/repo".into(), category: DeviceCategory::Gpu, value: None }.widens());
        assert!(!PermissionsOp::SetFolderDevice { folder: "/repo".into(), category: DeviceCategory::Gpu, value: Some(false) }.widens());
    }

    #[test]
    fn os_protection_blocked_wire_contract_and_redacted_notice_round_trip() {
        assert_eq!(serde_json::to_string(&AnsweredBy::OsProtectionBlocked).unwrap(), r#""os_protection_blocked""#);
        assert_eq!(AnsweredBy::OsProtectionBlocked.words(), "blocked by OS protection · auto-denied");
        assert_eq!(AnsweredBy::OsProtectionBlocked.chosen_words(), "blocked by OS protection");

        // Legacy PioneerAnswered without reason omits `"reason"` on the wire and deserializes cleanly.
        let plain = PioneerAnswered {
            session_id: "s1".into(),
            tool_call_id: "tc1".into(),
            by: AnsweredBy::ProjectDefault,
            reason: None,
        };
        let plain_json = serde_json::to_string(&plain).unwrap();
        assert!(!plain_json.contains("reason"), "{plain_json}");
        assert_eq!(serde_json::from_str::<PioneerAnswered>(&plain_json).unwrap(), plain);

        // OsProtectionBlocked with reason round-trips cleanly.
        let blocked = PioneerAnswered {
            session_id: "s1".into(),
            tool_call_id: "tc2".into(),
            by: AnsweredBy::OsProtectionBlocked,
            reason: Some("Protected secret directory (~/.ssh) is blocked by OS file protection.".into()),
        };
        let blocked_json = serde_json::to_string(&blocked).unwrap();
        assert!(blocked_json.contains(r#""by":"os_protection_blocked""#));
        assert_eq!(serde_json::from_str::<PioneerAnswered>(&blocked_json).unwrap(), blocked);

        // `_meta.agentChatBlocked` round-trip.
        let notice = OsBlockedNotice {
            root: "~/.ssh".into(),
            reason: "Protected secret directory (~/.ssh) is blocked by OS file protection.".into(),
        };
        let mut meta = serde_json::Map::new();
        meta.insert(AGENT_CHAT_BLOCKED_META.into(), serde_json::to_value(&notice).unwrap());
        assert_eq!(os_blocked_of(Some(&meta)), Some(notice));
        assert_eq!(os_blocked_of(None), None);
    }

    #[test]
    fn effective_deadline_ms_prefers_explicit_deadline_and_falls_back_to_timeout_secs() {
        let mut meta = serde_json::Map::new();
        meta.insert(REQUESTED_AT_MS_META.into(), serde_json::Value::from(1_700_000_000_000u64));
        assert_eq!(effective_deadline_ms(Some(&meta)), None);

        meta.insert(TIMEOUT_SECS_META.into(), serde_json::Value::from(180u64));
        assert_eq!(timeout_secs(Some(&meta)), Some(180));
        assert_eq!(effective_deadline_ms(Some(&meta)), Some(1_700_000_180_000));

        meta.insert(DEADLINE_MS_META.into(), serde_json::Value::from(1_700_000_123_456u64));
        assert_eq!(deadline_ms(Some(&meta)), Some(1_700_000_123_456));
        assert_eq!(effective_deadline_ms(Some(&meta)), Some(1_700_000_123_456));
    }

    #[test]
    fn security_postures_types_widens_and_config_opt_in_allowlist() {
        assert_eq!(SandboxPosture::default(), SandboxPosture::OsSandboxed);
        assert!(!SandboxPosture::OsSandboxed.is_unsandboxed());
        assert!(SandboxPosture::HarnessNative.is_unsandboxed());
        assert!(SandboxPosture::HarnessNativeNoPrompts.is_unsandboxed());
        assert_eq!(SandboxPosture::OsSandboxed.chip_label(false), "Protected");
        assert_eq!(SandboxPosture::OsSandboxed.chip_label(true), "Protected · Accept All");
        assert_eq!(SandboxPosture::HarnessNative.chip_label(true), "Harness Native · Agent asks first");
        assert_eq!(SandboxPosture::HarnessNativeNoPrompts.chip_label(false), "No sandbox · No prompts");

        // Widening checks for posture and opt-in ops.
        assert!(!PermissionsOp::SetFolderPosture { folder: "/p".into(), posture: SandboxPosture::OsSandboxed }.widens());
        assert!(PermissionsOp::SetFolderPosture { folder: "/p".into(), posture: SandboxPosture::HarnessNative }.widens());
        assert!(PermissionsOp::SetFolderPosture { folder: "/p".into(), posture: SandboxPosture::HarnessNativeNoPrompts }.widens());
        assert!(!PermissionsOp::SetChatPosture { session_id: "s".into(), posture: None }.widens());
        assert!(!PermissionsOp::SetChatPosture { session_id: "s".into(), posture: Some(SandboxPosture::OsSandboxed) }.widens());
        assert!(PermissionsOp::SetChatPosture { session_id: "s".into(), posture: Some(SandboxPosture::HarnessNative) }.widens());
        assert!(!PermissionsOp::ApplyPostureToIdle { folder: None }.widens());
        assert!(PermissionsOp::SetProjectEnvOptIn { folder: "/p".into(), on: true }.widens());
        assert!(!PermissionsOp::SetProjectEnvOptIn { folder: "/p".into(), on: false }.widens());
        assert!(PermissionsOp::SetChatConfigOptIn { session_id: "s".into(), target: ".agents".into(), on: true }.widens());
        assert!(!PermissionsOp::SetChatConfigOptIn { session_id: "s".into(), target: ".agents".into(), on: false }.widens());

        // Strict allowlist for per-chat config opt-ins: .mcp.json and .git/hooks stay locked.
        assert!(is_allowed_chat_config_opt_in(".agents"));
        assert!(is_allowed_chat_config_opt_in(".cargo/config.toml"));
        assert!(!is_allowed_chat_config_opt_in(".mcp.json"));
        assert!(!is_allowed_chat_config_opt_in(".git/hooks"));
        assert!(!is_allowed_chat_config_opt_in(".git/config"));

        // Round-trip & backward-compatible empty omission.
        let default_json = serde_json::to_string(&Permissions::default()).unwrap();
        assert!(!default_json.contains("sticky_accept_all"));
        assert!(!default_json.contains("folder_postures"));
        assert!(!default_json.contains("chat_postures"));
        assert!(!default_json.contains("project_env_opt_ins"));
        assert!(!default_json.contains("chat_config_opt_ins"));

        let rp = RuntimePosture {
            sandbox_active: false,
            effective: SandboxPosture::HarnessNative,
            configured: SandboxPosture::OsSandboxed,
        };
        let rp_json = serde_json::to_string(&rp).unwrap();
        assert_eq!(serde_json::from_str::<RuntimePosture>(&rp_json).unwrap(), rp);
    }
}
