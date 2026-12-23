//! Development flags: new features start behind a named flag (off by default); once graduated for
//! general release, a flag moves into [`DEFAULT_ON`] so clean installs ship with it on out of the box.
//!
//! When `PIONEER_CHAT_DEV_FLAGS` is set (comma-separated names, e.g. for an instance env file or test),
//! that list replaces the default set and `~/.pioneer/config`'s `[dev_flags]` table verbatim (`""` = none on).
//! When `PIONEER_CHAT_DEV_FLAGS` is unset (the clean packaged install path), the Gateway starts from
//! [`DEFAULT_ON`] plus graduated agent-manifest flags and applies `[dev_flags]` overrides from
//! `~/.pioneer/config` (`name = true` turns on opt-in flags; `name = false` disables even a default-on flag).
//! The Gateway reads them once at start (`host/src/bootstrap.rs`) and hands the page the active set in its
//! connect snapshot (`Registry`). Both sides ask the same way: `flags.on("name")`.
//!
//! A flag exists only once it is in [`KNOWN`], or is one an agent's own entry declares (the flag its entry is behind, its
//! `agent.toml`'s `flag`; no other: an agent's behaviour is never switched by a flag): a name set anywhere that is
//! neither is ignored (and logged). An agent's flags are its entry's, never in this shared list ("Bespoke agent code, reviewed", row B13): the
//! Gateway reads them from the entries and hands them in ([`DevFlags::parse_with`]). A flag leaves [`KNOWN`] when the
//! owner says yes to its feature for everyone (the feature is then always on and the flag removed from the code).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// Mail signed by its mailbox (the design rule card,: a chat holding one mailbox signed its mail with
/// another name and asked for replies at a folder no chat holds, and the replies sat there for hours with nothing said):
/// every mail the Gateway delivers into a chat tells it the mailbox it holds ("You hold the mailbox `<name>`: sign your
/// mail `from: <name>` and ask for replies at to-<name>/."), and mail can't silently go nowhere: a message in a `to-<name>/`
/// folder that no mailbox holds or had as an earlier name goes back to its sender ("let's do the
/// return-to-sender behavior"): a note from `gateway` in the sender's `to-<name>/` (an earlier name counts), once,
/// recorded in the mail ledger. A mail with no header, or whose `from:` names no mailbox, goes back to the sender its file
/// name declares (the mailbox README names every file `YYYYMMDD-HHMM-<from>-<slug>.md`; the longest mailbox name after
/// the stamp, an earlier name counting;: "this can be managed as a procedural check"), in a held folder too,
/// where it is then not delivered: the note says it had no header (or its `from:` named no mailbox) and to put
/// `from: <your mailbox>` and `to: <the receiver's>` first and send it again. One whose header and file name both name no
/// mailbox has nobody to go back to: it is listed in the mail view until the owner dismisses it (a held folder's is still
/// delivered). A good header: as before. The mail itself is never moved, deleted or rewritten. One seam,
/// `host/src/server/mailserve.rs`'s `mail_unheld` and `mail_arrived` (with `mail::Records::unheld`,
/// `mail::Records::return_unsigned` and `mail::held_line`). Off: as before.
pub const MAIL_SIGNED_BY_ITS_MAILBOX: &str = "mail-signed-by-its-mailbox";

/// Settings › Agents' "Fork a chat" words for an agent with no fork slot of its own that
/// has not reported yet: not a refusal (the page shows it as not known yet, not "not offered").
pub const FORK_NOT_REPORTED_YET: &str = "known once it first starts: it says then whether it forks";

/// The microphone opened too late: when holding Space starts dictation but the browser
/// opens the microphone only after Space was already released (so nothing could be recorded), the pane that dictated
/// says "The microphone opened too late, hold again" by its box for a while. Off: nothing is said, as before.
pub const MIC_OPENED_TOO_LATE: &str = "mic-opened-too-late";

/// A "Not available" pane shows a plain initial (to the standard the editor's audit E31): a pane whose
/// chat can't be shown draws an initial where the page knows no agent, instead of the icon of the agent whose chats
/// have Review changes (our harness's hexagon where it is listed, as before). One seam, `chat/src/agents.rs`'s
/// `no_agent`. Off: as before.
pub const UNAVAILABLE_PANE_SHOWS_AGENT_INITIAL: &str = "unavailable-pane-shows-agent-initial";

/// Uniform Pioneer-owned session identity (`pio_<uuid>` + `agent_session`), honest live UTC transcript timestamps
/// (never fabricating today's clock on undated ACP `session/load` replays), and O(delta) incremental live memory
/// capture. Off: as before.
pub const UNIFORM_MEMORY_CAPTURE: &str = "uniform-memory-capture";

/// Settings › Folders and projects layout redesign (
/// Defaults to the active tab's folder/project,
/// removes nested folders from the narrow left Settings nav, and renders a spacious searchable
/// master-detail layout in the main body with independent scrolling and responsive collapse.
/// Off: exact legacy left-nav folder sub-list and alphabetical first-folder default.
pub const SETTINGS_FOLDERS_LAYOUT: &str = "settings-folders-layout";

/// Structured non-human roles for Memory capture (
/// Emits `("mail", "mail")` for Pioneer agent-to-agent mail,
/// `("system", "task_notification")` for automated `<task-notification>` wrappers, and
/// `("system", "system_notice")` for Gateway system/wake prompts & strict CLI wrappers (all with
/// `merge = false`), keeping `("user", "message")` strictly for human owner speech.
/// Off: exact legacy `("user", "message")` capture with merging.
pub const MEMORY_STRUCTURED_ROLES: &str = "memory-structured-roles";

/// Auto-continue after 'Save exception & restart chat' (
/// After the owner clicks `Save exception & restart chat`
/// on an OS-sandboxed folder-exception card and the chat cleanly restarts under the updated sandbox,
/// sends a single loop-safe system continuation prompt (`_meta.agentChatSystem`) so the agent resumes
/// without waiting for a manual nudge.
/// Off: `restart_session` stops after `start_existing` with zero continuation prompt.
pub const PERM_SAVE_RESTART_AUTO_CONTINUE: &str = "perm-save-restart-auto-continue";

/// Folder Picker polish, case-insensitive typing mask & persisted Favorites (
/// Removes the noisy missing-folder banner, masks visible folders
/// case-insensitively while typing in `.path-box` (prefix matches ranked first with highlighting), and adds a persisted
/// `chat.favorite_folders` star toggle + compact Favorites chip strip above `.dir-filter`.
/// Off: exact legacy `file-browser-improvements` behavior unchanged.
pub const FILE_BROWSER_FAVORITES: &str = "file-browser-favorites";

/// Prominent ACP protocol badge on each agent row in Settings › Agents (
/// Shows live negotiated `ACP v2` / `ACP v1` (or muted dashed
/// `ACP vN · cfg` before the first handshake) right beside the agent's source/version.
/// Off: no protocol badge on the main `.agent-row`; live protocol stays solely inside the expanded drawer.
pub const SETTINGS_AGENTS_PROTOCOL_BADGE: &str = "settings-agents-protocol-badge";

/// Auto-deny kernel-blocked secret root access (
/// Immediately auto-denies `HardBlock` secret-root tool calls
/// (fail-closed `RejectOnce` / `Cancelled`) with a calm collapsed/expandable thread notice and reload-safe
/// redacted `_meta.agentChatBlocked` update + standing guidance, never stalling on a 1-button Dismiss dialog.
/// Off: exact legacy `hard_block_card` 1-button dialog unchanged.
pub const PERM_AUTO_DENY_SECRET_ROOTS: &str = "perm-auto-deny-secret-roots";

/// Gateway restart recovery:
/// per-service 3-way `On startup` policy (`Resume last known state` default, `Always start`, `Never start`) with
/// host-reboot-safe `last_known_running` tracking, plus crash-loop-proof auto-wake for chats cut off mid-turn.
/// Off: legacy `After a restart` checkbox and zero automatic startup service reconciliation or chat waking.
pub const GATEWAY_RESTART_RECOVERY: &str = "gateway-restart-recovery";

/// Scalable multi-select `Agents ▾` filter dropdown in the left sidebar (
/// Replaces the cramped per-agent icon row next to Folders | Recent | Archive
/// with a single scalable `Agents ▾` dropdown button, multi-select checkboxes with live counts, 1-click narrowing
/// from All agents, and an active filter strip with 1-click Clear.
/// Off: exact legacy `.rail-filter[data-kind]` icon row untouched.
pub const AGENT_FILTER_DROPDOWN: &str = "agent-filter-dropdown";

/// Instant Push-to-Talk & Zero-Hot-Mic AudioWorklet (
/// `Ctrl + Space` (configurable in Settings › Dictation)
/// and opt-out unfocused bare `Space` start dictation at `0 ms` hold delay using a reusable suspended
/// `AudioContext` + `AudioWorkletNode(512)` with synchronous `MediaStreamTrack.stop()` (zero hot-mic
/// cooldown) and an honest amber `Opening mic…` -> red `Recording` 3-state cue.
/// Off: exact legacy hold-Space repeat detector and `ScriptProcessorNode(4096)` pipeline.
pub const DICTATION_FAST_START: &str = "dictation-fast-start";

/// Global Approval Tray across background tabs (
/// Surfaces any pending permission or `host_exec` gate for
/// chats not currently visible in the active tab/viewport in a compact top-right tray (`z-[29]`)
/// with full wrapped command visibility, honest elapsed/countdown timers, trusted 1-click Allow/Deny,
/// lock-safe Jump, and Safe-Share redaction. Off: zero tray DOM and zero timers.
pub const GLOBAL_APPROVAL_TRAY: &str = "global-approval-tray";

/// Two-strip Top Bar redesign: separates a slim 36 px utility bar (brand, sidebar toggle,
/// expanded search, quiet idle status / expandable active pill, privacy toggle, help, icon-only
/// Settings gear, and + New chat without inline shortcut pills) from a dedicated 34 px full-width
/// one-click project tab strip (no inline close buttons, left status dots, and bottom-edge
/// uncommitted-Git warnings). Off: exact legacy single-row Top Bar.
pub const TOPBAR_TWO_STRIP: &str = "topbar-two-strip";

/// Expanded 20-palette standard developer colour system (14 Dark + 6 Light) with visual mini-swatch
/// picker in Settings › Appearance and Light-mode support. Off: exact legacy 2-choice segmented
/// control (Tokyo Night / Noctis).
pub const APPEARANCE_COLOR_PALETTES: &str = "appearance-color-palettes";

pub const KNOWN: &[(&str, &str)] = &[
    (MAIL_SIGNED_BY_ITS_MAILBOX, "Mail signed by its mailbox: every delivered mail tells its chat the mailbox it holds (sign your mail from it, ask for replies at its folder), mail in a folder no chat holds goes back to its sender once, and mail signed with a name no mailbox holds is listed in the mail view until you dismiss it"),
    (MIC_OPENED_TOO_LATE, "The microphone opened too late: when the microphone opens only after a held Space was released, the pane says \"The microphone opened too late, hold again\" by its box"),
    (UNAVAILABLE_PANE_SHOWS_AGENT_INITIAL, "A \"Not available\" pane shows a plain initial where the page knows no agent, instead of the reviewing agent's icon"),
    (UNIFORM_MEMORY_CAPTURE, "Pioneer-owned session IDs (pio_<uuid> + agent_session), honest live UTC transcript timestamps, and O(delta) incremental live memory capture with external_id and sweep deduplication"),
    (SETTINGS_FOLDERS_LAYOUT, "Settings › Folders and projects layout redesign: active-tab default selection, clean left nav, and spacious searchable main-body master-detail list"),
    (MEMORY_STRUCTURED_ROLES, "Structured non-human roles in Memory capture: emits (mail, mail), (system, task_notification), and (system, system_notice) with merge=false, keeping (user, message) strictly for human owner speech"),
    (PERM_SAVE_RESTART_AUTO_CONTINUE, "Auto-continue chat after 'Save exception & restart chat': sends a single system continuation prompt once the chat restarts under the updated OS sandbox"),
    (FILE_BROWSER_FAVORITES, "Folder Picker polish: case-insensitive typing mask in the location box, no noisy missing-folder banner, and persisted pinned Favorites strip (chat.favorite_folders)"),
    (SETTINGS_AGENTS_PROTOCOL_BADGE, "Prominent ACP protocol badge on each Settings › Agents row showing live negotiated ACP version or pre-connect configured protocol"),
    (PERM_AUTO_DENY_SECRET_ROOTS, "Auto-deny kernel-blocked secret root access immediately with a calm non-blocking thread notice and standing guidance instead of stalling on a 1-button Dismiss dialog"),
    (GATEWAY_RESTART_RECOVERY, "Gateway restart recovery: per-service On startup policy (Resume last known state / Always start / Never start) and crash-loop-proof auto-wake for chats cut off mid-turn"),
    (AGENT_FILTER_DROPDOWN, "Scalable multi-select Agents filter dropdown in the left sidebar replacing the cramped per-agent icon row"),
    (DICTATION_FAST_START, "Instant push-to-talk dictation (Ctrl + Space default, configurable hotkey, opt-out instant unfocused Space, zero-hot-mic AudioWorkletNode(512), honest 3-state recording cue)"),
    (GLOBAL_APPROVAL_TRAY, "Global Approval Tray across background tabs: surfaces pending permission and host_exec gates from non-visible chats in a compact top-right tray with full command visibility, honest timers, and trusted 1-click Allow/Deny or lock-safe Jump"),
    (TOPBAR_TWO_STRIP, "Two-strip Top Bar redesign: slim 36 px utility bar with expanded search and icon-only Settings gear above a dedicated 34 px full-width one-click project strip with zero inline close buttons"),
    (APPEARANCE_COLOR_PALETTES, "Standard 20-palette developer colour library (14 Dark + 6 Light) with visual swatch picker in Settings › Appearance and full Light-mode surface and syntax support"),
];

/// Shared flags graduated ON by default on clean installs (when `PIONEER_CHAT_DEV_FLAGS` is unset
/// and not explicitly disabled via `[dev_flags] <flag> = false` in `~/.pioneer/config`).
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
];

/// The flags that are on. Built only from [`DevFlags::parse`]-checked names, so it holds known names only.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DevFlags(BTreeSet<String>);

/// Whether `name` is a flag of this build's shared list ([`KNOWN`]).
pub fn known(name: &str) -> bool {
    KNOWN.iter().any(|(k, _)| *k == name)
}

/// Whether `name` is a flag of this build: in [`KNOWN`], or one of `also`, the flags the agents' own entries declare
/// (the Gateway hands them in; B13).
pub fn known_with(name: &str, also: &[&str]) -> bool {
    known(name) || also.contains(&name)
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

    /// Every flag on: the checks of every entry (never a running instance's set).
    pub fn all() -> Self {
        Self::all_with(&[])
    }

    /// [`DevFlags::all`], and the agents' own flags `also`.
    pub fn all_with(also: &[&str]) -> Self {
        Self(KNOWN.iter().map(|(k, _)| *k).chain(also.iter().copied()).map(str::to_owned).collect())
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

    /// An agent's own flag (B13) is known only when handed in from its entry: never in the shared list.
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
    fn active_dev_flags_are_off_unless_set() {
        for f in [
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
        ] {
            assert!(known(f) && !DevFlags::none().on(f) && DevFlags::all().on(f), "{f}");
        }
        assert_eq!(KNOWN.len(), 16);
    }

    #[test]
    fn default_on_contains_all_16_graduated_shared_flags() {
        assert_eq!(DEFAULT_ON.len(), 16);
        let d = DevFlags::default_on_with(&[]);
        for f in DEFAULT_ON {
            assert!(known(f) && d.on(f), "{f} must be known and ON in DEFAULT_ON");
        }
        assert!(d.on(TOPBAR_TWO_STRIP), "topbar-two-strip is graduated ON by default");
        assert!(d.on(APPEARANCE_COLOR_PALETTES), "appearance-color-palettes is graduated ON by default");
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
    fn the_page_reads_the_same_set() {
        let (f, _) = DevFlags::parse_with(["agent-of-its-own"], &["agent-of-its-own"]);
        let json = serde_json::to_string(&f).unwrap();
        assert_eq!(json, r#"["agent-of-its-own"]"#);
        let back: DevFlags = serde_json::from_str(&json).unwrap();
        assert!(back.on("agent-of-its-own"));
    }
}
