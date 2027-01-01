//! Development and prototype feature flags.
//!
//! New features start as [`FlagTier::Prototype`] (always OFF by default, toggleable at runtime from
//! Settings -> Prototypes and persisted via `prototype.<flag>` in `settings.json`). Once graduated
//! for general release, a flag moves to [`FlagTier::Graduated`] and [`DEFAULT_ON`] so clean installs
//! ship with it on out of the box.
//!
//! When `PIONEER_CHAT_DEV_FLAGS` is set (comma-separated names, e.g. for an instance env file or
//! test), that list replaces the startup default set and `~/.pioneer/config`'s `[dev_flags]` table
//! verbatim (`""` = none on). When `PIONEER_CHAT_DEV_FLAGS` is unset (the clean packaged install
//! path), the Gateway starts from [`DEFAULT_ON`] plus graduated agent-manifest flags and applies
//! `[dev_flags]` overrides from `~/.pioneer/config` (`name = true` turns on opt-in flags;
//! `name = false` disables even a default-on flag). In both modes, persisted `prototype.<flag>`
//! booleans from `settings.json` overlay onto the live `DevFlags` state so user toggles work
//! uniformly across restarts. Both host and page ask the same way: `flags.on("name")`.
//!
//! A flag exists only once it is in [`KNOWN`], or is one an agent's own entry declares (the flag its
//! entry is behind, its `agent.toml`'s `flag`). An agent's flags belong to its entry, never this
//! shared list: the Gateway reads them from the entries and hands them in ([`DevFlags::parse_with`]).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// JSON-RPC error code returned when a disabled prototype feature is invoked (fail-closed).
pub const FEATURE_DISABLED_CODE: i32 = -32004;

/// Lifecycle tier of a shared feature flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlagTier {
    /// Graduated for general release (eligible for [`DEFAULT_ON`]).
    Graduated,
    /// Opt-in prototype (never in [`DEFAULT_ON`]; surfaced in Settings -> Prototypes).
    Prototype,
}

/// UI surface a feature attaches to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiSurface {
    TopBar,
    Sidebar,
    WorkspacePane,
    Composer,
    Settings,
    Overlay,
    Background,
}

/// Typed static specification for a shared feature flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlagSpec {
    pub name: &'static str,
    pub label: &'static str,
    pub summary: &'static str,
    pub tier: FlagTier,
    pub owner_story: &'static str,
    pub surface: &'static [UiSurface],
    pub conflicts_with: &'static [&'static str],
}

/// Serializable catalog entry sent in `host/registry.prototype_catalog` so Settings -> Prototypes
/// renders automatically from [`KNOWN`] without per-prototype edits to the Settings UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrototypeInfo {
    pub name: String,
    pub label: String,
    pub summary: String,
    pub owner_story: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub surface: Vec<UiSurface>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts_with: Vec<String>,
}

impl From<&FlagSpec> for PrototypeInfo {
    fn from(spec: &FlagSpec) -> Self {
        Self {
            name: spec.name.to_owned(),
            label: spec.label.to_owned(),
            summary: spec.summary.to_owned(),
            owner_story: spec.owner_story.to_owned(),
            surface: spec.surface.to_vec(),
            conflicts_with: spec.conflicts_with.iter().map(|s| (*s).to_owned()).collect(),
        }
    }
}

/// Mail signed by its mailbox: delivered mail tells its chat which mailbox it holds, unheld mail
/// returns to its sender once, and unsigned mail is listed until dismissed.
pub const MAIL_SIGNED_BY_ITS_MAILBOX: &str = "mail-signed-by-its-mailbox";

/// Settings › Harnesses' "Fork a chat" words for an agent with no fork slot of its own that
/// has not reported yet.
pub const FORK_NOT_REPORTED_YET: &str = "known once it first starts: it says then whether it forks";

/// The microphone opened too late: shows a short notice by the composer when Space was released
/// before the microphone finished opening.
pub const MIC_OPENED_TOO_LATE: &str = "mic-opened-too-late";

/// A "Not available" pane shows a plain initial where the page knows no agent.
pub const UNAVAILABLE_PANE_SHOWS_AGENT_INITIAL: &str = "unavailable-pane-shows-agent-initial";

/// Uniform Pioneer-owned session identity (`pio_<uuid>` + `agent_session`), live UTC transcript
/// timestamps, and O(delta) incremental live memory capture.
pub const UNIFORM_MEMORY_CAPTURE: &str = "uniform-memory-capture";

/// Settings › Folders and projects master-detail layout redesign.
pub const SETTINGS_FOLDERS_LAYOUT: &str = "settings-folders-layout";

/// Structured non-human roles for Memory capture (`mail`, `task_notification`, `system_notice`).
pub const MEMORY_STRUCTURED_ROLES: &str = "memory-structured-roles";

/// Auto-continue after 'Save exception & restart chat' with a single loop-safe system prompt.
pub const PERM_SAVE_RESTART_AUTO_CONTINUE: &str = "perm-save-restart-auto-continue";

/// Folder Picker polish: case-insensitive typing mask and persisted Favorites strip.
pub const FILE_BROWSER_FAVORITES: &str = "file-browser-favorites";

/// Prominent ACP protocol badge on each harness row in Settings › Harnesses.
pub const SETTINGS_AGENTS_PROTOCOL_BADGE: &str = "settings-agents-protocol-badge";

/// Auto-deny kernel-blocked secret root access immediately with a non-blocking thread notice.
pub const PERM_AUTO_DENY_SECRET_ROOTS: &str = "perm-auto-deny-secret-roots";

/// Gateway restart recovery: per-service On startup policy and crash-loop-proof chat auto-wake.
pub const GATEWAY_RESTART_RECOVERY: &str = "gateway-restart-recovery";

/// Scalable multi-select `Agents ▾` filter dropdown in the left sidebar.
pub const AGENT_FILTER_DROPDOWN: &str = "agent-filter-dropdown";

/// Instant Push-to-Talk (`Ctrl + Space` / opt-out unfocused `Space`) and zero-hot-mic AudioWorklet.
pub const DICTATION_FAST_START: &str = "dictation-fast-start";

/// Global Approval Tray surfacing pending background permission and `host_exec` gates.
pub const GLOBAL_APPROVAL_TRAY: &str = "global-approval-tray";

/// Two-strip Top Bar redesign separating the utility bar from the full-width project tab strip.
pub const TOPBAR_TWO_STRIP: &str = "topbar-two-strip";

/// Expanded 20-palette developer colour library (14 Dark + 6 Light) with visual swatch picker.
pub const APPEARANCE_COLOR_PALETTES: &str = "appearance-color-palettes";

/// Read-only diagnostic prototype verifying live toggle propagation and fail-closed feature-slot dispatch
/// (retired from the customer-facing catalog in favor of `roll-agent-preview`; kept for slot contract tests).
pub const PROTOTYPE_SLOT_DIAGNOSTICS: &str = "prototype-slot-diagnostics";

/// Agent Roster & Roll: graduated ON by default for `0.1.1`.
pub const ROLL_AGENT_PREVIEW: &str = "roll-agent-preview";

/// Opt-in Workspace Zoom prototype (OFF by default everywhere; Settings -> Advanced -> Prototypes).
pub const WORKSPACE_ZOOM: &str = "workspace-zoom";

/// Opt-in 2D Map Debugger & Round Table prototype (OFF by default everywhere; Settings -> Advanced -> Prototypes).
pub const ROUND_TABLE_2D: &str = "round-table-2d";

/// Settings › Memory Backup & Restore + Storage Health UI: graduated ON by default for `0.1.1`.
pub const MEMORY_BACKUP_UI: &str = "memory-backup-ui";

/// Project-first workspaces: retires Everything in favor of a normal editable Default project, adds
/// Safe-Share zero-tab handling and quiet hidden-approval dot, and adds cross-project scope
/// controls (graduated ON by default for `0.1.1`).
pub const PROJECT_FIRST_WORKSPACES: &str = "project-first-workspaces";

/// Gateway-managed Linux agent resource limits, Rust build queueing, and Settings throttle controls.
pub const AGENT_BUILD_GOVERNANCE: &str = "agent-build-governance";

/// Opt-in Agent Teams, Interactive 2D Org & Workflow Canvas, and Crew Request prototype
/// (off by default).
pub const AGENT_TEAMS_PREVIEW: &str = "agent-teams-preview";

/// Unified Agent Identity: two-way Agent/chat rename & icon sync, stale-rules alerts,
/// first-class mailbox history & stray cleanup, and shut-down chat registration.
pub const UNIFIED_AGENT_IDENTITY: &str = "unified-agent-identity";

/// Opt-in kernel-confined per-project shared Rust compile cache (`sccache`) across sibling worktrees.
pub const RUST_PROJECT_SCCACHE: &str = "rust-project-sccache";

/// Opt-in Pioneer Hub embedded workspace pane prototype (off by default).
pub const PIONEER_HUB_PREVIEW: &str = "pioneer-hub-preview";

/// Focused contextual right-click menus with keyboard/viewport-aware flyout submenus,
/// never-silent chat registration, and Agent Roster row context menus.
pub const CONTEXT_MENU_RETHINK: &str = "context-menu-rethink";

/// Default-in voice dictation across all text inputs and textareas (Agent Create/Edit,
/// modals, dialogs, settings, and embedded Pioneer Apps) via shared text-input primitives.
pub const DICTATION_EVERYWHERE: &str = "dictation-everywhere";

/// Security postures & quiet permissions: per-launch verified scratch binding, unknown scalar
/// command metadata under live sandbox, sticky per-chat Accept All, calm Level 0 Harness Native
/// opt-out, scoped worktree resets, and rendered-page config opt-ins.
pub const SECURITY_POSTURES_PREVIEW: &str = "security-postures-preview";

/// Every shared flag known to this build (one entry per line to keep parallel merges conflict-free).
pub const KNOWN: &[FlagSpec] = &[
    FlagSpec { name: MAIL_SIGNED_BY_ITS_MAILBOX, label: "Mail signed by its mailbox", summary: "Every delivered mail tells its chat the mailbox it holds, unheld mail returns to its sender once, and unsigned mail is listed until dismissed.", tier: FlagTier::Graduated, owner_story: "core-0.1.0", surface: &[UiSurface::Background], conflicts_with: &[] },
    FlagSpec { name: MIC_OPENED_TOO_LATE, label: "Microphone opened too late notice", summary: "When the microphone opens only after a held Space was released, the pane displays a short retry notice by its composer.", tier: FlagTier::Graduated, owner_story: "core-0.1.0", surface: &[UiSurface::Composer], conflicts_with: &[] },
    FlagSpec { name: UNAVAILABLE_PANE_SHOWS_AGENT_INITIAL, label: "Unavailable pane initial", summary: "A Not available pane draws a plain initial when the page knows no agent.", tier: FlagTier::Graduated, owner_story: "core-0.1.0", surface: &[UiSurface::WorkspacePane], conflicts_with: &[] },
    FlagSpec { name: UNIFORM_MEMORY_CAPTURE, label: "Uniform memory capture", summary: "Pioneer-owned session IDs, live UTC transcript timestamps, and incremental memory capture with deduplication.", tier: FlagTier::Graduated, owner_story: "core-0.1.0", surface: &[UiSurface::Background], conflicts_with: &[] },
    FlagSpec { name: SETTINGS_FOLDERS_LAYOUT, label: "Settings folders layout", summary: "Active-tab default folder selection, clean left navigation, and searchable master-detail folder settings.", tier: FlagTier::Graduated, owner_story: "core-0.1.0", surface: &[UiSurface::Settings], conflicts_with: &[] },
    FlagSpec { name: MEMORY_STRUCTURED_ROLES, label: "Structured memory roles", summary: "Emits distinct mail, task notification, and system notice roles in memory capture.", tier: FlagTier::Graduated, owner_story: "core-0.1.0", surface: &[UiSurface::Background], conflicts_with: &[] },
    FlagSpec { name: PERM_SAVE_RESTART_AUTO_CONTINUE, label: "Auto-continue after sandbox restart", summary: "Sends a single loop-safe continuation prompt after Save exception and restart chat completes.", tier: FlagTier::Graduated, owner_story: "core-0.1.0", surface: &[UiSurface::Background], conflicts_with: &[] },
    FlagSpec { name: FILE_BROWSER_FAVORITES, label: "Folder picker favorites", summary: "Case-insensitive folder typing mask and persisted pinned favorites strip.", tier: FlagTier::Graduated, owner_story: "core-0.1.0", surface: &[UiSurface::Overlay], conflicts_with: &[] },
    FlagSpec { name: SETTINGS_AGENTS_PROTOCOL_BADGE, label: "Harness protocol badge", summary: "Prominent ACP protocol version badge on each Settings › Harnesses row.", tier: FlagTier::Graduated, owner_story: "core-0.1.0", surface: &[UiSurface::Settings], conflicts_with: &[] },
    FlagSpec { name: PERM_AUTO_DENY_SECRET_ROOTS, label: "Auto-deny secret root access", summary: "Immediately auto-denies kernel-blocked secret root access with a calm inline thread notice.", tier: FlagTier::Graduated, owner_story: "core-0.1.0", surface: &[UiSurface::WorkspacePane, UiSurface::Background], conflicts_with: &[] },
    FlagSpec { name: GATEWAY_RESTART_RECOVERY, label: "Gateway restart recovery", summary: "Per-service startup policy and crash-loop-proof auto-wake for chats interrupted mid-turn.", tier: FlagTier::Graduated, owner_story: "core-0.1.0", surface: &[UiSurface::Background], conflicts_with: &[] },
    FlagSpec { name: AGENT_FILTER_DROPDOWN, label: "Agent filter dropdown", summary: "Scalable multi-select Agents filter dropdown in the left sidebar.", tier: FlagTier::Graduated, owner_story: "core-0.1.0", surface: &[UiSurface::Sidebar], conflicts_with: &[] },
    FlagSpec { name: DICTATION_FAST_START, label: "Instant push-to-talk dictation", summary: "Zero-delay Ctrl + Space push-to-talk and zero-hot-mic AudioWorklet recording pipeline.", tier: FlagTier::Graduated, owner_story: "core-0.1.0", surface: &[UiSurface::Composer, UiSurface::Settings], conflicts_with: &[] },
    FlagSpec { name: GLOBAL_APPROVAL_TRAY, label: "Global approval tray", summary: "Surfaces pending permission and host command approvals from background tabs in a top-right tray.", tier: FlagTier::Graduated, owner_story: "core-0.1.0", surface: &[UiSurface::Overlay], conflicts_with: &[] },
    FlagSpec { name: TOPBAR_TWO_STRIP, label: "Two-strip top bar", summary: "Slim utility bar above a dedicated full-width project tab strip.", tier: FlagTier::Graduated, owner_story: "core-0.1.0", surface: &[UiSurface::TopBar], conflicts_with: &[] },
    FlagSpec { name: APPEARANCE_COLOR_PALETTES, label: "20-palette colour library", summary: "Fourteen dark and six light developer colour palettes with swatch picker in Settings › Appearance.", tier: FlagTier::Graduated, owner_story: "core-0.1.0", surface: &[UiSurface::Settings], conflicts_with: &[] },
    FlagSpec { name: ROLL_AGENT_PREVIEW, label: "Agent Roster & Roll", summary: "High-density workspace agent directory, first-class mailbox ownership, and two-step Roll with inspectable Memory handoff.", tier: FlagTier::Graduated, owner_story: "agent-roster", surface: &[UiSurface::TopBar, UiSurface::WorkspacePane, UiSurface::Overlay, UiSurface::Settings], conflicts_with: &[] },
    FlagSpec { name: WORKSPACE_ZOOM, label: "Workspace Zoom", summary: "Keep 9 to 16+ split chats visible together at readable zoom with 1:1 Focus.", tier: FlagTier::Prototype, owner_story: "workspace-zoom", surface: &[UiSurface::TopBar, UiSurface::WorkspacePane, UiSurface::Overlay, UiSurface::Settings], conflicts_with: &[] },
    FlagSpec { name: ROUND_TABLE_2D, label: "2D Map Debugger & Round Table", summary: "Inspect code architecture as a live 2D Round Table floor plan, System/Entity/Grid code maps, and commit history.", tier: FlagTier::Prototype, owner_story: "round-table-2d", surface: &[UiSurface::WorkspacePane, UiSurface::Settings], conflicts_with: &[] },
    FlagSpec { name: MEMORY_BACKUP_UI, label: "Memory Backup & Storage Health", summary: "One-click and automatic daily local Memory snapshots, storage health alerts, and a guided offline CLI restore drawer in Settings › Memory.", tier: FlagTier::Graduated, owner_story: "memory-backup-ui", surface: &[UiSurface::Settings], conflicts_with: &[] },
    FlagSpec { name: PROJECT_FIRST_WORKSPACES, label: "Project-first workspaces", summary: "Retires the Everything tab in favor of a normal editable Default project, adds Safe-Share zero-tab empty state and quiet hidden-approval eye indicator, and enables cross-project scope controls.", tier: FlagTier::Graduated, owner_story: "project-first-workspaces", surface: &[UiSurface::TopBar, UiSurface::Sidebar, UiSurface::WorkspacePane, UiSurface::Overlay], conflicts_with: &[] },
    FlagSpec { name: AGENT_BUILD_GOVERNANCE, label: "Agent build resource limits", summary: "Keeps heavy agent builds from slowing down your desktop using Linux CPU, memory, and swap caps, automatic Rust build queueing, and Quiet / Balanced / Fast presets in Settings.", tier: FlagTier::Prototype, owner_story: "agent-build-governance", surface: &[UiSurface::Settings, UiSurface::Background], conflicts_with: &[] },
    FlagSpec { name: AGENT_TEAMS_PREVIEW, label: "Agent Teams & Org Canvas", summary: "Per-project Delegate Teams, flat cross-project Consultants, an interactive 2D Org & Workflow Canvas inside Agent Roster, Blueprint stencils, and owner-approved supervisor team-edit proposals.", tier: FlagTier::Prototype, owner_story: "agent-teams-preview", surface: &[UiSurface::WorkspacePane, UiSurface::Overlay, UiSurface::Background], conflicts_with: &[] },
    FlagSpec { name: UNIFIED_AGENT_IDENTITY, label: "Unified Agent Identity", summary: "Keeps Agent name, icon, active chat, mailbox history, stray cleanup, and Rules edited alerts unified under one durable Registered Agent record.", tier: FlagTier::Prototype, owner_story: "unified-agent-identity", surface: &[UiSurface::WorkspacePane, UiSurface::Sidebar, UiSurface::Overlay], conflicts_with: &[] },
    FlagSpec { name: RUST_PROJECT_SCCACHE, label: "Shared project Rust cache", summary: "Shares compiled Rust crates across sibling worktrees of the same project using a kernel-confined per-project sccache daemon.", tier: FlagTier::Prototype, owner_story: "rust-project-sccache", surface: &[UiSurface::Settings, UiSurface::Background], conflicts_with: &[] },
    FlagSpec { name: PIONEER_HUB_PREVIEW, label: "Pioneer Hub", summary: "Open an existing Pioneer Hub planning board in a workspace pane. It cannot create a new board, so it is only useful if you already have a Hub folder.", tier: FlagTier::Prototype, owner_story: "pioneer-hub-preview", surface: &[UiSurface::WorkspacePane, UiSurface::Sidebar, UiSurface::Settings], conflicts_with: &[] },
    FlagSpec { name: CONTEXT_MENU_RETHINK, label: "Contextual right-click menus", summary: "Collapses chat and pane right-click menus into 10 focused rows with keyboard and viewport-aware flyout submenus, enables Register as Agent on shut-down chats, removes misplaced sidebar clutter, and adds right-click menus to Agent Roster rows.", tier: FlagTier::Prototype, owner_story: "context-menu-rethink", surface: &[UiSurface::Sidebar, UiSurface::WorkspacePane, UiSurface::Overlay], conflicts_with: &[] },
    FlagSpec { name: DICTATION_EVERYWHERE, label: "Voice dictation in every text input", summary: "Enables voice dictation by default across every text input and textarea in Pioneer (starting with Agent Create and Edit descriptor fields, modals, dialogs, settings, and embedded apps) with cursor-preserving insertion and inline mic controls.", tier: FlagTier::Prototype, owner_story: "dictation-everywhere", surface: &[UiSurface::Composer, UiSurface::Overlay, UiSurface::Settings, UiSurface::WorkspacePane], conflicts_with: &[] },
    FlagSpec { name: SECURITY_POSTURES_PREVIEW, label: "Security postures & quiet permissions", summary: "Removes routine sandbox prompts, persists sticky per-chat Accept All across restarts, adds a calm Harness Native opt-out, allows safe secondary-worktree resets, and adds explicit project config opt-ins.", tier: FlagTier::Prototype, owner_story: "security-postures-preview", surface: &[UiSurface::TopBar, UiSurface::WorkspacePane, UiSurface::Settings, UiSurface::Background], conflicts_with: &[] },
];

/// Shared graduated flags enabled by default on clean installs (when `PIONEER_CHAT_DEV_FLAGS` is unset
/// and not explicitly disabled via `[dev_flags] <flag> = false` in `~/.pioneer/config`).
/// Never contains any [`FlagTier::Prototype`] flag.
pub const DEFAULT_ON: &[&str] = &[
    MAIL_SIGNED_BY_ITS_MAILBOX,
    MIC_OPENED_TOO_LATE,
    UNAVAILABLE_PANE_SHOWS_AGENT_INITIAL,
    UNIFORM_MEMORY_CAPTURE,
    SETTINGS_FOLDERS_LAYOUT,
    MEMORY_STRUCTURED_ROLES,
    PERM_SAVE_RESTART_AUTO_CONTINUE,
    FILE_BROWSER_FAVORITES,
    SETTINGS_AGENTS_PROTOCOL_BADGE,
    PERM_AUTO_DENY_SECRET_ROOTS,
    GATEWAY_RESTART_RECOVERY,
    AGENT_FILTER_DROPDOWN,
    DICTATION_FAST_START,
    GLOBAL_APPROVAL_TRAY,
    TOPBAR_TWO_STRIP,
    APPEARANCE_COLOR_PALETTES,
    ROLL_AGENT_PREVIEW,
    MEMORY_BACKUP_UI,
    PROJECT_FIRST_WORKSPACES,
];

/// The flags that are on. Built only from [`DevFlags::parse`]-checked names, so it holds known names only.
/// Wire serialization remains a flat JSON array of active flag names for full backward compatibility.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DevFlags(BTreeSet<String>);

/// Look up a shared flag's typed [`FlagSpec`] by name.
pub fn spec(name: &str) -> Option<&'static FlagSpec> {
    KNOWN.iter().find(|s| s.name == name)
}

/// Whether `name` is a flag of this build's shared list ([`KNOWN`]).
pub fn known(name: &str) -> bool {
    spec(name).is_some()
}

/// Whether `name` is a flag of this build: in [`KNOWN`], or one of `also`, the flags the agents' own entries declare.
pub fn known_with(name: &str, also: &[&str]) -> bool {
    known(name) || also.contains(&name)
}

/// Whether `name` is a registered [`FlagTier::Prototype`] flag (eligible for `prototype.<flag>` toggles).
pub fn is_prototype(name: &str) -> bool {
    spec(name).is_some_and(|s| s.tier == FlagTier::Prototype)
}

/// All registered [`FlagTier::Prototype`] flags for `host/registry.prototype_catalog`.
pub fn prototype_catalog() -> Vec<PrototypeInfo> {
    KNOWN
        .iter()
        .filter(|s| s.tier == FlagTier::Prototype)
        .map(PrototypeInfo::from)
        .collect()
}

/// Mutually exclusive prototype flags that conflict with `name` (symmetric across `specs`).
pub fn conflicts_in<'a>(specs: &'a [FlagSpec], name: &str) -> Vec<&'a str> {
    let mut out: Vec<&'a str> = Vec::new();
    let mut push_unique = |other: &'a str| {
        if other != name && !out.contains(&other) {
            out.push(other);
        }
    };
    if let Some(target) = specs.iter().find(|s| s.name == name && s.tier == FlagTier::Prototype) {
        for &c in target.conflicts_with {
            if specs.iter().any(|s| s.name == c && s.tier == FlagTier::Prototype) {
                push_unique(c);
            }
        }
    }
    for s in specs.iter().filter(|s| s.tier == FlagTier::Prototype) {
        if s.conflicts_with.contains(&name) {
            push_unique(s.name);
        }
    }
    out
}

/// Mutually exclusive prototype flags that conflict with `name` in [`KNOWN`].
pub fn conflicts_of(name: &str) -> Vec<&'static str> {
    conflicts_in(KNOWN, name)
}

impl DevFlags {
    /// None on.
    pub fn none() -> Self {
        Self::default()
    }

    /// Graduated shared flags ([`DEFAULT_ON`]) plus any default-on agent-manifest flags `also`.
    pub fn default_on_with(also: &[&str]) -> Self {
        Self(
            DEFAULT_ON
                .iter()
                .copied()
                .chain(also.iter().copied())
                .map(str::to_owned)
                .collect(),
        )
    }

    /// Turn a known flag on or off; returns `false` if `name` is unknown.
    pub fn set_known(&mut self, name: &str, on: bool, also: &[&str]) -> bool {
        if !known_with(name, also) {
            return false;
        }
        if on {
            self.0.insert(name.to_owned());
        } else {
            self.0.remove(name);
        }
        true
    }

    /// Turn a [`FlagTier::Prototype`] flag on or off, automatically disabling any conflicting
    /// prototype flags when turning it on. Returns the list of auto-disabled conflicting flag names,
    /// or `None` if `name` is not a registered prototype flag.
    pub fn set_prototype(&mut self, name: &str, on: bool) -> Option<Vec<&'static str>> {
        self.set_prototype_in(KNOWN, name, on)
    }

    /// Pure [`Self::set_prototype`] parameterized over a `specs` slice for unit testing mutual exclusion.
    pub fn set_prototype_in<'a>(&mut self, specs: &'a [FlagSpec], name: &str, on: bool) -> Option<Vec<&'a str>> {
        if !specs.iter().any(|s| s.name == name && s.tier == FlagTier::Prototype) {
            return None;
        }
        let mut disabled = Vec::new();
        if on {
            for conflict in conflicts_in(specs, name) {
                if self.0.remove(conflict) {
                    disabled.push(conflict);
                }
            }
            self.0.insert(name.to_owned());
        } else {
            self.0.remove(name);
        }
        Some(disabled)
    }

    /// Every flag on: the checks of every entry (never a running instance's set).
    pub fn all() -> Self {
        Self::all_with(&[])
    }

    /// [`DevFlags::all`], and the agents' own flags `also`.
    pub fn all_with(also: &[&str]) -> Self {
        Self(KNOWN.iter().map(|s| s.name).chain(also.iter().copied()).map(str::to_owned).collect())
    }

    /// The flags `names` turns on, and the names that are not flags (ignored). Names are trimmed; empty
    /// ones are skipped; a repeat counts once.
    pub fn parse<'a>(names: impl IntoIterator<Item = &'a str>) -> (Self, Vec<String>) {
        Self::parse_with(names, &[])
    }

    /// [`DevFlags::parse`], the agents' own flags `also` known too ([`known_with`]).
    pub fn parse_with<'a>(names: impl IntoIterator<Item = &'a str>, also: &[&str]) -> (Self, Vec<String>) {
        let mut on = BTreeSet::new();
        let mut unknown = Vec::new();
        for n in names.into_iter().map(str::trim).filter(|n| !n.is_empty()) {
            if known_with(n, also) {
                on.insert(n.to_owned());
            } else if !unknown.iter().any(|u| u == n) {
                unknown.push(n.to_owned());
            }
        }
        (Self(on), unknown)
    }

    /// From `PIONEER_CHAT_DEV_FLAGS`'s comma-separated value.
    pub fn parse_list(list: &str) -> (Self, Vec<String>) {
        Self::parse(list.split(','))
    }

    /// [`DevFlags::parse_list`], the agents' own flags `also` known too.
    pub fn parse_list_with(list: &str, also: &[&str]) -> (Self, Vec<String>) {
        Self::parse_with(list.split(','), also)
    }

    /// Whether the flag `name` is on.
    pub fn on(&self, name: &str) -> bool {
        self.0.contains(name)
    }

    /// Active [`FlagTier::Prototype`] flag names currently enabled in this set.
    pub fn active_prototypes(&self) -> Vec<&str> {
        self.0.iter().map(String::as_str).filter(|n| is_prototype(n)).collect()
    }

    /// The flags that are on, in name order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The start's log line: `dev flags on: a, b`, or `dev flags on: none`.
    pub fn log_line(&self) -> String {
        format!("dev flags on: {}", if self.is_empty() { "none".to_owned() } else { self.names().collect::<Vec<_>>().join(", ") })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRADUATED_010_SHARED: &[&str] = &[
        MAIL_SIGNED_BY_ITS_MAILBOX,
        MIC_OPENED_TOO_LATE,
        UNAVAILABLE_PANE_SHOWS_AGENT_INITIAL,
        UNIFORM_MEMORY_CAPTURE,
        SETTINGS_FOLDERS_LAYOUT,
        MEMORY_STRUCTURED_ROLES,
        PERM_SAVE_RESTART_AUTO_CONTINUE,
        FILE_BROWSER_FAVORITES,
        SETTINGS_AGENTS_PROTOCOL_BADGE,
        PERM_AUTO_DENY_SECRET_ROOTS,
        GATEWAY_RESTART_RECOVERY,
        AGENT_FILTER_DROPDOWN,
        DICTATION_FAST_START,
        GLOBAL_APPROVAL_TRAY,
        TOPBAR_TWO_STRIP,
        APPEARANCE_COLOR_PALETTES,
        ROLL_AGENT_PREVIEW,
        MEMORY_BACKUP_UI,
        PROJECT_FIRST_WORKSPACES,
    ];

    #[test]
    fn all_off_unless_set() {
        let f = DevFlags::none();
        assert!(!f.on(MAIL_SIGNED_BY_ITS_MAILBOX));
        assert_eq!(f.log_line(), "dev flags on: none");
        let (f, unknown) = DevFlags::parse_list("");
        assert!(f.is_empty() && unknown.is_empty());
    }

    #[test]
    fn a_list_turns_known_flags_on_and_names_the_unknown() {
        let (f, unknown) = DevFlags::parse_list(" mail-signed-by-its-mailbox , no-such-flag,,mail-signed-by-its-mailbox, no-such-flag");
        assert!(f.on("mail-signed-by-its-mailbox"));
        assert!(!f.on("no-such-flag"));
        assert_eq!(unknown, vec!["no-such-flag".to_owned()]);
        assert_eq!(f.log_line(), "dev flags on: mail-signed-by-its-mailbox");
    }

    #[test]
    fn an_agents_own_flag_is_known_from_its_entry_only() {
        let own = "agent-of-its-own";
        assert!(!known(own) && known_with(own, &[own]) && known_with(MAIL_SIGNED_BY_ITS_MAILBOX, &[own]));
        let (f, unknown) = DevFlags::parse_list(own);
        assert!(!f.on(own) && unknown == vec![own.to_owned()]);
        let (f, unknown) = DevFlags::parse_list_with(&format!("{own},mail-signed-by-its-mailbox,made-up"), &[own]);
        assert!(f.on(own) && f.on(MAIL_SIGNED_BY_ITS_MAILBOX) && unknown == vec!["made-up".to_owned()]);
        assert!(DevFlags::all_with(&[own]).on(own) && !DevFlags::all().on(own));
    }

    #[test]
    fn known_has_unique_names_and_typed_tiers() {
        let mut seen = BTreeSet::new();
        for s in KNOWN {
            assert!(seen.insert(s.name), "duplicate flag in KNOWN: {}", s.name);
            assert!(!s.label.is_empty() && !s.summary.is_empty(), "empty metadata on {}", s.name);
            assert!(!s.surface.is_empty(), "missing surface on {}", s.name);
        }
        for &f in GRADUATED_010_SHARED {
            let s = spec(f).expect("graduated shared flag must exist in KNOWN");
            assert_eq!(s.tier, FlagTier::Graduated, "{f} must remain Graduated");
            assert!(!is_prototype(f), "{f} must not be classified as Prototype");
        }
        assert!(!is_prototype(ROLL_AGENT_PREVIEW));
        assert!(!is_prototype(MEMORY_BACKUP_UI));
        assert!(!is_prototype(PROJECT_FIRST_WORKSPACES));
        assert!(is_prototype(WORKSPACE_ZOOM));
        assert!(is_prototype(ROUND_TABLE_2D));
        assert!(!is_prototype("no-such-flag"));
    }

    #[test]
    fn default_on_contains_all_graduated_shared_flags_and_zero_prototypes() {
        let mut unique_defaults = BTreeSet::new();
        for &f in DEFAULT_ON {
            assert!(unique_defaults.insert(f), "duplicate flag in DEFAULT_ON: {f}");
            let s = spec(f).expect("DEFAULT_ON entry must exist in KNOWN");
            assert_eq!(
                s.tier,
                FlagTier::Graduated,
                "FlagTier::Prototype flag '{f}' must never appear in DEFAULT_ON"
            );
        }
        let d = DevFlags::default_on_with(&[]);
        for &f in GRADUATED_010_SHARED {
            assert!(d.on(f), "graduated default {f} must be ON env-free");
        }
        assert!(
            d.active_prototypes().is_empty(),
            "clean default_on_with must have zero Prototype flags active: {:?}",
            d.active_prototypes()
        );
        for s in KNOWN.iter().filter(|s| s.tier == FlagTier::Prototype) {
            assert!(!DEFAULT_ON.contains(&s.name), "prototype {} must not be in DEFAULT_ON", s.name);
            assert!(!d.on(s.name), "prototype {} must be OFF by default", s.name);
        }
        assert!(DevFlags::none().is_empty() && DevFlags::default().is_empty());

        let mut custom = DevFlags::default_on_with(&["agent-of-its-own"]);
        assert!(custom.on("agent-of-its-own"));
        assert!(custom.set_known(MAIL_SIGNED_BY_ITS_MAILBOX, false, &["agent-of-its-own"]));
        assert!(!custom.on(MAIL_SIGNED_BY_ITS_MAILBOX));
        assert!(custom.set_known(TOPBAR_TWO_STRIP, false, &["agent-of-its-own"]));
        assert!(!custom.on(TOPBAR_TWO_STRIP));
        assert!(custom.set_known(TOPBAR_TWO_STRIP, true, &["agent-of-its-own"]));
        assert!(custom.on(TOPBAR_TWO_STRIP));
        assert!(!custom.set_known("no-such-flag", true, &["agent-of-its-own"]));
    }

    #[test]
    fn prototype_catalog_and_mutual_exclusion_enforcement() {
        let cat = prototype_catalog();
        assert!(cat.iter().any(|p| p.name == WORKSPACE_ZOOM));
        assert!(cat.iter().any(|p| p.name == ROUND_TABLE_2D));
        assert!(!cat.iter().any(|p| p.name == ROLL_AGENT_PREVIEW));
        assert!(!cat.iter().any(|p| p.name == MEMORY_BACKUP_UI));
        assert!(!cat.iter().any(|p| p.name == PROJECT_FIRST_WORKSPACES));
        assert!(cat.iter().all(|p| is_prototype(&p.name)));

        const SYNTHETIC: &[FlagSpec] = &[
            FlagSpec {
                name: "proto-alpha",
                label: "Alpha",
                summary: "Alpha surface",
                tier: FlagTier::Prototype,
                owner_story: "test",
                surface: &[UiSurface::TopBar],
                conflicts_with: &["proto-beta"],
            },
            FlagSpec {
                name: "proto-beta",
                label: "Beta",
                summary: "Beta surface",
                tier: FlagTier::Prototype,
                owner_story: "test",
                surface: &[UiSurface::TopBar],
                conflicts_with: &[],
            },
            FlagSpec {
                name: "grad-one",
                label: "Grad",
                summary: "Graduated",
                tier: FlagTier::Graduated,
                owner_story: "test",
                surface: &[UiSurface::TopBar],
                conflicts_with: &[],
            },
        ];

        // Conflicts are symmetric even when only one side declares `conflicts_with`.
        assert_eq!(conflicts_in(SYNTHETIC, "proto-alpha"), vec!["proto-beta"]);
        assert_eq!(conflicts_in(SYNTHETIC, "proto-beta"), vec!["proto-alpha"]);

        let mut flags = DevFlags::none();
        assert_eq!(flags.set_prototype_in(SYNTHETIC, "grad-one", true), None);
        assert_eq!(flags.set_prototype_in(SYNTHETIC, "unknown-proto", true), None);

        assert_eq!(flags.set_prototype_in(SYNTHETIC, "proto-alpha", true), Some(vec![]));
        assert!(flags.on("proto-alpha") && !flags.on("proto-beta"));

        // Enabling proto-beta automatically disables mutually exclusive proto-alpha.
        assert_eq!(flags.set_prototype_in(SYNTHETIC, "proto-beta", true), Some(vec!["proto-alpha"]));
        assert!(!flags.on("proto-alpha") && flags.on("proto-beta"));

        // Turning proto-alpha back on automatically disables proto-beta.
        assert_eq!(flags.set_prototype_in(SYNTHETIC, "proto-alpha", true), Some(vec!["proto-beta"]));
        assert!(flags.on("proto-alpha") && !flags.on("proto-beta"));

        assert_eq!(flags.set_prototype_in(SYNTHETIC, "proto-alpha", false), Some(vec![]));
        assert!(!flags.on("proto-alpha") && !flags.on("proto-beta"));
    }

    #[test]
    fn the_page_reads_the_same_set() {
        let (f, _) = DevFlags::parse_with(["agent-of-its-own"], &["agent-of-its-own"]);
        let json = serde_json::to_string(&f).unwrap();
        assert_eq!(json, r#"["agent-of-its-own"]"#);
        let back: DevFlags = serde_json::from_str(&json).unwrap();
        assert!(back.on("agent-of-its-own"));
    }
}
