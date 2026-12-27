//! Declarative collision-proof keyboard shortcut registry and allow-list input shield.
//!
//! Drives all 26 workspace-level chord handlers in `chat_page.rs` across core and isolated
//! prototype display adapters. Enforces compile/test-time duplicate detection, explicit
//! scope-shadowing declarations (`shadows`), distinct `ctrl` vs. `meta` matching for feature
//! chords, `AltGraph` / IME (`isComposing`) / modal suppression, and automatic Shortcuts Help sync.

use std::collections::{HashMap, HashSet};

use dioxus::prelude::*;
use feature_slots::input_bus::{InputArbitrationScope, arbitrate_keyboard_scope};
use serde::Serialize;

/// Canonical chord descriptor. `ctrl` and `meta` are strictly distinct so `Super+Alt+0` never
/// matches `Ctrl+Alt+0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct KeyChord {
    pub ctrl: bool,
    pub meta: bool,
    pub alt: bool,
    pub shift: bool,
    /// Canonical `KeyboardEvent.code` (or `"?"` for layout-dependent question mark).
    pub code: &'static str,
}

impl KeyChord {
    pub const fn new(ctrl: bool, meta: bool, alt: bool, shift: bool, code: &'static str) -> Self {
        Self { ctrl, meta, alt, shift, code }
    }
}

/// Dispatch scope for a keyboard binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum KeyScope {
    Global,
    WorkspaceShielded,
    WorkspaceElevated,
}

/// Declarative binding registered by core (`owner_flag: None`) or a prototype (`owner_flag: Some`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct KeyBinding {
    pub chord: KeyChord,
    pub scope: KeyScope,
    pub command_id: &'static str,
    pub owner_flag: Option<&'static str>,
    /// Required when a scoped binding (`WorkspaceShielded` / `WorkspaceElevated`) intentionally
    /// overrides a `Global` core binding (e.g. `Some("core.escape")`, `Some("core.pane_prev")`).
    pub shadows: Option<&'static str>,
    pub display_keys: &'static str,
    pub description: &'static str,
    pub where_shown: &'static str,
}

/// Active input shielding policy reported by the workspace display host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputPolicy {
    #[default]
    Normal,
    /// Strict ALLOW-LIST: blocks all pane-mutating, composer, dictation, and paste keys by default,
    /// permitting only the active display's declared `WorkspaceShielded` / `Global` bindings plus
    /// verified core app-shell commands (`Ctrl+K`, `Ctrl+,`, `Ctrl+B`, `Ctrl+Alt+1..9`, `Alt+H`, `?`).
    ShieldedAllowList,
    /// Elevated 1:1 modal card: `Escape` runs the display's `WorkspaceElevated` exit (never
    /// core `TakeBack`/`Stop`); `Alt+P` exits and floats the elevated pane atomically in one
    /// keydown; all other shortcuts act normally on the elevated pane.
    ElevatedFocus,
}

/// Validation failure returned by [`KeymapRegistry::from_bindings`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeymapError {
    DuplicateChord {
        chord: KeyChord,
        scope: KeyScope,
        first: &'static str,
        second: &'static str,
    },
    UnshadowedGlobalCollision {
        chord: KeyChord,
        scope: KeyScope,
        global_command: &'static str,
        scoped_command: &'static str,
    },
}

/// Normalized keyboard event context used by [`KeymapRegistry::resolve`] (pure & unit-testable).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KeyEventCtx {
    pub ctrl: bool,
    pub meta: bool,
    pub alt: bool,
    pub shift: bool,
    pub code: String,
    pub key: String,
    /// True iff `KeyboardEvent::key()` was `Key::Character(_)` (false for `Key::Dead` and named keys).
    pub is_character: bool,
    pub is_repeat: bool,
    pub is_composing: bool,
    pub alt_graph: bool,
    pub modal_open: bool,
    pub in_text_input: bool,
    /// True when focus/event target sits inside `.approval-tray`.
    pub in_approval_tray: bool,
    /// True when focus sits in a text input outside `.pane-area` (Search, Settings, sidebar rename).
    pub in_external_text_input: bool,
    /// True when focus sits inside a floating pane (`.pane-slot.float-slot`).
    pub in_floating_pane: bool,
    /// True when focus sits inside a docked split pane (`.pane-slot` not `.float-slot`).
    pub in_docked_pane: bool,
    pub has_subagent: bool,
}

impl KeyEventCtx {
    /// Extract a [`KeyEventCtx`] from a Dioxus [`KeyboardEvent`] plus live DOM state.
    /// When `has_active_display` is `false`, skips document-wide modal `query_selector` scans.
    pub fn from_dioxus(e: &KeyboardEvent, has_subagent: bool, has_active_display: bool) -> Self {
        let mods = e.modifiers();
        let code = code_to_str(e.code());
        let raw_key = e.key();
        let is_character = matches!(&raw_key, Key::Character(_));
        let key = match raw_key {
            Key::Escape => "Escape".to_owned(),
            Key::Enter => "Enter".to_owned(),
            Key::End => "End".to_owned(),
            Key::F2 => "F2".to_owned(),
            Key::ArrowLeft => "ArrowLeft".to_owned(),
            Key::ArrowUp => "ArrowUp".to_owned(),
            Key::ArrowDown => "ArrowDown".to_owned(),
            Key::Character(c) => c,
            other => format!("{other:?}"),
        };
        let (
            alt_graph_dom,
            modal_open,
            in_text_input,
            in_approval_tray,
            in_external_text_input,
            in_floating_pane,
            in_docked_pane,
        ) = dom_event_flags(e, has_active_display);
        Self {
            ctrl: mods.ctrl(),
            meta: mods.meta(),
            alt: mods.alt(),
            shift: mods.shift(),
            code,
            key,
            is_character,
            is_repeat: e.is_auto_repeating(),
            is_composing: e.is_composing(),
            alt_graph: alt_graph_dom || mods.contains(Modifiers::ALT_GRAPH),
            modal_open,
            in_text_input,
            in_approval_tray,
            in_external_text_input,
            in_floating_pane,
            in_docked_pane,
            has_subagent,
        }
    }
}

fn code_to_str(c: Code) -> String {
    match c {
        Code::Escape => "Escape",
        Code::Enter => "Enter",
        Code::NumpadEnter => "NumpadEnter",
        Code::End => "End",
        Code::F2 => "F2",
        Code::ArrowLeft => "ArrowLeft",
        Code::ArrowUp => "ArrowUp",
        Code::ArrowDown => "ArrowDown",
        Code::Digit0 => "Digit0",
        Code::Digit1 => "Digit1",
        Code::Digit2 => "Digit2",
        Code::Digit3 => "Digit3",
        Code::Digit4 => "Digit4",
        Code::Digit5 => "Digit5",
        Code::Digit6 => "Digit6",
        Code::Digit7 => "Digit7",
        Code::Digit8 => "Digit8",
        Code::Digit9 => "Digit9",
        Code::Numpad0 => "Numpad0",
        Code::NumpadAdd => "NumpadAdd",
        Code::NumpadSubtract => "NumpadSubtract",
        Code::Equal => "Equal",
        Code::Minus => "Minus",
        Code::Backslash => "Backslash",
        Code::BracketLeft => "BracketLeft",
        Code::BracketRight => "BracketRight",
        Code::Comma => "Comma",
        Code::Slash => "Slash",
        Code::KeyA => "KeyA",
        Code::KeyB => "KeyB",
        Code::KeyF => "KeyF",
        Code::KeyH => "KeyH",
        Code::KeyK => "KeyK",
        Code::KeyN => "KeyN",
        Code::KeyP => "KeyP",
        Code::KeyR => "KeyR",
        Code::KeyS => "KeyS",
        Code::KeyU => "KeyU",
        Code::KeyW => "KeyW",
        other => return other.to_string(),
    }
    .to_owned()
}

#[cfg(target_arch = "wasm32")]
fn dom_event_flags(
    e: &KeyboardEvent,
    has_active_display: bool,
) -> (bool, bool, bool, bool, bool, bool, bool) {
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
        return (false, false, false, false, false, false, false);
    };
    let active_el = doc.active_element();
    let in_text_input = active_el
        .as_ref()
        .is_some_and(|a| matches!(a.tag_name().as_str(), "TEXTAREA" | "INPUT"));
    if !has_active_display {
        return (false, false, in_text_input, false, false, false, false);
    }
    let alt_graph = e
        .data()
        .downcast::<web_sys::KeyboardEvent>()
        .is_some_and(|ke| ke.get_modifier_state("AltGraph"));
    let modal_open = doc
        .query_selector("[role='dialog'], [data-dialog], .open-box, .menu-box, .settings-overlay, .project-editor")
        .ok()
        .flatten()
        .is_some();
    let in_approval_tray = active_el
        .as_ref()
        .is_some_and(|a| a.closest(".approval-tray").ok().flatten().is_some());
    let editable_el = active_el.as_ref().is_some_and(|a| {
        matches!(a.tag_name().as_str(), "TEXTAREA" | "INPUT" | "SELECT")
            || a.get_attribute("contenteditable").is_some_and(|v| v != "false")
    });
    let in_external_text_input = editable_el
        && active_el
            .as_ref()
            .is_some_and(|a| a.closest(".pane-area").ok().flatten().is_none());
    let slot_el = active_el
        .as_ref()
        .and_then(|a| a.closest(".pane-slot[data-pane-slot]").ok().flatten());
    let in_floating_pane = slot_el
        .as_ref()
        .is_some_and(|s| s.class_list().contains("float-slot"));
    let in_docked_pane = slot_el.is_some() && !in_floating_pane;
    (
        alt_graph,
        modal_open,
        in_text_input,
        in_approval_tray,
        in_external_text_input,
        in_floating_pane,
        in_docked_pane,
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn dom_event_flags(
    _e: &KeyboardEvent,
    _has_active_display: bool,
) -> (bool, bool, bool, bool, bool, bool, bool) {
    (false, false, false, false, false, false, false)
}

/// Core workspace commands resolved by [`KeymapRegistry::resolve`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreCommand {
    Escape,
    CloseSubagent,
    ToLatest,
    RenameChat,
    SessionPrev,
    SessionNext,
    WorkspaceTab(usize),
    SafeShareOn,
    PaneSplitRow,
    PaneSplitCol,
    PaneClose,
    PaneFloat,
    PanePrev,
    PaneNext,
    ToggleSidebar,
    OpenSearch,
    NewChat,
    ShutdownChat,
    ArchiveChat,
    OpenReview,
    Attach,
    FolderSettings,
    OpenSettings,
    TextBigger,
    TextSmaller,
    TextReset,
    ToggleHelpSheet,
}

/// Dispatch outcome produced by [`KeymapRegistry::resolve`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyDispatch {
    /// Execute a core workspace command.
    Core(CoreCommand),
    /// Execute a prototype display command (`owner_flag`, `command_id`).
    Feature {
        flag: &'static str,
        command_id: &'static str,
    },
    /// Atomically exit elevated focus and float the elevated pane in one keydown (`Alt+P`).
    ElevatedFloat,
    /// Explicitly blocked by `InputPolicy::ShieldedAllowList` (caller should `prevent_default()`).
    Blocked,
    /// Not handled by workspace keymap.
    Unhandled,
}

/// Core app-shell commands permitted even while `InputPolicy::ShieldedAllowList` is active.
pub const SHIELDED_CORE_ALLOWLIST: &[&str] = &[
    "core.open_search",
    "core.open_settings",
    "core.toggle_sidebar",
    "core.workspace_tab_1",
    "core.workspace_tab_2",
    "core.workspace_tab_3",
    "core.workspace_tab_4",
    "core.workspace_tab_5",
    "core.workspace_tab_6",
    "core.workspace_tab_7",
    "core.workspace_tab_8",
    "core.workspace_tab_9",
    "core.safe_share",
    "core.help_sheet",
];

/// Declarative table of all 26 core workspace-level chord handlers in `chat_page.rs`.
pub const CORE_BINDINGS: &[KeyBinding] = &[
    KeyBinding {
        chord: KeyChord::new(false, false, false, false, "Escape"),
        scope: KeyScope::Global,
        command_id: "core.escape",
        owner_flag: None,
        shadows: None,
        display_keys: "Esc",
        description: "close what is open · cancel dictation · take back the latest queued message · twice within a second: stop all",
        where_shown: "Stop in the message box",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, true, false, "ArrowLeft"),
        scope: KeyScope::Global,
        command_id: "core.subagent_back",
        owner_flag: None,
        shadows: None,
        display_keys: "Alt ←",
        description: "from a sub-agent back to its parent",
        where_shown: "the back button in the sub-agent's view",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, false, false, "End"),
        scope: KeyScope::Global,
        command_id: "core.to_latest",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl End",
        description: "back to the latest in this chat",
        where_shown: "the ↓ button over the thread when scrolled up",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, false, false, "F2"),
        scope: KeyScope::Global,
        command_id: "core.rename_chat",
        owner_flag: None,
        shadows: None,
        display_keys: "F2",
        description: "rename this chat",
        where_shown: "double-click its name, or ⋯ › Rename",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, true, false, "ArrowUp"),
        scope: KeyScope::Global,
        command_id: "core.session_prev",
        owner_flag: None,
        shadows: None,
        display_keys: "Alt ↑",
        description: "previous session in the rail",
        where_shown: "a click on a chat in the list",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, true, false, "ArrowDown"),
        scope: KeyScope::Global,
        command_id: "core.session_next",
        owner_flag: None,
        shadows: None,
        display_keys: "Alt ↓",
        description: "next session in the rail",
        where_shown: "a click on a chat in the list",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, true, false, "Digit1"),
        scope: KeyScope::Global,
        command_id: "core.workspace_tab_1",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl Alt 1…9",
        description: "go to workspace tab 1…9",
        where_shown: "a click on the tab",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, true, false, "Digit2"),
        scope: KeyScope::Global,
        command_id: "core.workspace_tab_2",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl Alt 1…9",
        description: "go to workspace tab 1…9",
        where_shown: "a click on the tab",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, true, false, "Digit3"),
        scope: KeyScope::Global,
        command_id: "core.workspace_tab_3",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl Alt 1…9",
        description: "go to workspace tab 1…9",
        where_shown: "a click on the tab",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, true, false, "Digit4"),
        scope: KeyScope::Global,
        command_id: "core.workspace_tab_4",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl Alt 1…9",
        description: "go to workspace tab 1…9",
        where_shown: "a click on the tab",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, true, false, "Digit5"),
        scope: KeyScope::Global,
        command_id: "core.workspace_tab_5",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl Alt 1…9",
        description: "go to workspace tab 1…9",
        where_shown: "a click on the tab",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, true, false, "Digit6"),
        scope: KeyScope::Global,
        command_id: "core.workspace_tab_6",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl Alt 1…9",
        description: "go to workspace tab 1…9",
        where_shown: "a click on the tab",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, true, false, "Digit7"),
        scope: KeyScope::Global,
        command_id: "core.workspace_tab_7",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl Alt 1…9",
        description: "go to workspace tab 1…9",
        where_shown: "a click on the tab",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, true, false, "Digit8"),
        scope: KeyScope::Global,
        command_id: "core.workspace_tab_8",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl Alt 1…9",
        description: "go to workspace tab 1…9",
        where_shown: "a click on the tab",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, true, false, "Digit9"),
        scope: KeyScope::Global,
        command_id: "core.workspace_tab_9",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl Alt 1…9",
        description: "go to workspace tab 1…9",
        where_shown: "a click on the tab",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, true, false, "KeyH"),
        scope: KeyScope::Global,
        command_id: "core.safe_share",
        owner_flag: None,
        shadows: None,
        display_keys: "Alt H",
        description: "Privacy mode for this window (on only; a click on its badge turns it off)",
        where_shown: "the eye in the top bar › Privacy mode for this window",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, true, false, "Backslash"),
        scope: KeyScope::Global,
        command_id: "core.pane_split_row",
        owner_flag: None,
        shadows: None,
        display_keys: "Alt \\",
        description: "split the pane to the right",
        where_shown: "the pane's ⋯ › Split right",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, true, false, "Minus"),
        scope: KeyScope::Global,
        command_id: "core.pane_split_col",
        owner_flag: None,
        shadows: None,
        display_keys: "Alt -",
        description: "split the pane down",
        where_shown: "the pane's ⋯ › Split down",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, true, false, "KeyW"),
        scope: KeyScope::Global,
        command_id: "core.pane_close",
        owner_flag: None,
        shadows: None,
        display_keys: "Alt W",
        description: "close the pane (the chat keeps running)",
        where_shown: "× on the pane",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, true, false, "KeyP"),
        scope: KeyScope::Global,
        command_id: "core.pane_float",
        owner_flag: None,
        shadows: None,
        display_keys: "Alt P",
        description: "float the pane above the others, or put it back",
        where_shown: "the float button in the pane's header",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, true, false, "BracketLeft"),
        scope: KeyScope::Global,
        command_id: "core.pane_prev",
        owner_flag: None,
        shadows: None,
        display_keys: "Alt [",
        description: "previous pane",
        where_shown: "a click in the pane",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, true, false, "BracketRight"),
        scope: KeyScope::Global,
        command_id: "core.pane_next",
        owner_flag: None,
        shadows: None,
        display_keys: "Alt ]",
        description: "next pane",
        where_shown: "a click in the pane",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, false, false, "KeyB"),
        scope: KeyScope::Global,
        command_id: "core.toggle_sidebar",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl B",
        description: "hide or show the list",
        where_shown: "the list button left of the tabs",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, false, false, "KeyK"),
        scope: KeyScope::Global,
        command_id: "core.open_search",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl K",
        description: "Open…: chats, folders, conversations and actions",
        where_shown: "the Open… field in the top bar",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, false, false, "KeyN"),
        scope: KeyScope::Global,
        command_id: "core.new_chat",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl N",
        description: "new chat",
        where_shown: "+ New chat in the top bar",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, true, false, "KeyS"),
        scope: KeyScope::Global,
        command_id: "core.shutdown_chat",
        owner_flag: None,
        shadows: None,
        display_keys: "Alt S",
        description: "shut down this chat (its agent stops; the chat stays)",
        where_shown: "the pane's ⋯ › Shut down",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, true, false, "KeyA"),
        scope: KeyScope::Global,
        command_id: "core.archive_chat",
        owner_flag: None,
        shadows: None,
        display_keys: "Alt A",
        description: "archive this chat (Undo in the bar)",
        where_shown: "the pane's ⋯ › Archive",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, true, false, "KeyR"),
        scope: KeyScope::Global,
        command_id: "core.open_review",
        owner_flag: None,
        shadows: None,
        display_keys: "Alt R",
        description: "review this session's changes",
        where_shown: "the pane's ⋯ › Review changes",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, true, false, "KeyU"),
        scope: KeyScope::Global,
        command_id: "core.attach",
        owner_flag: None,
        shadows: None,
        display_keys: "Alt U",
        description: "attach images or files (the paperclip; or paste or drop them on the box)",
        where_shown: "the paperclip in the message box",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, true, false, "KeyF"),
        scope: KeyScope::Global,
        command_id: "core.folder_settings",
        owner_flag: None,
        shadows: None,
        display_keys: "Alt F",
        description: "this folder's settings",
        where_shown: "the folder pill › Folder settings",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, false, false, "Comma"),
        scope: KeyScope::Global,
        command_id: "core.open_settings",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl ,",
        description: "Settings",
        where_shown: "the Settings gear in the top bar",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, false, false, "Equal"),
        scope: KeyScope::Global,
        command_id: "core.text_bigger",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl +",
        description: "text sizes: larger",
        where_shown: "Settings › Appearance",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, false, false, "NumpadAdd"),
        scope: KeyScope::Global,
        command_id: "core.text_bigger",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl +",
        description: "text sizes: larger",
        where_shown: "Settings › Appearance",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, false, false, "Minus"),
        scope: KeyScope::Global,
        command_id: "core.text_smaller",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl −",
        description: "text sizes: smaller",
        where_shown: "Settings › Appearance",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, false, false, "NumpadSubtract"),
        scope: KeyScope::Global,
        command_id: "core.text_smaller",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl −",
        description: "text sizes: smaller",
        where_shown: "Settings › Appearance",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, false, false, "Digit0"),
        scope: KeyScope::Global,
        command_id: "core.text_reset",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl 0",
        description: "text sizes: the usual",
        where_shown: "Settings › Appearance",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, false, false, "Numpad0"),
        scope: KeyScope::Global,
        command_id: "core.text_reset",
        owner_flag: None,
        shadows: None,
        display_keys: "Ctrl 0",
        description: "text sizes: the usual",
        where_shown: "Settings › Appearance",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, false, false, "?"),
        scope: KeyScope::Global,
        command_id: "core.help_sheet",
        owner_flag: None,
        shadows: None,
        display_keys: "?",
        description: "this sheet",
        where_shown: "? in the top bar",
    },
];

/// Validated collision-free keymap uniting core bindings and prototype bindings.
#[derive(Debug, Clone)]
pub struct KeymapRegistry {
    bindings: Vec<KeyBinding>,
}

impl KeymapRegistry {
    /// Construct and validate a registry from `core` and `features` bindings.
    ///
    /// Rejects:
    /// 1. Any duplicate `(KeyChord, KeyScope)` across core and all features.
    /// 2. Any `(KeyChord, WorkspaceShielded | WorkspaceElevated)` colliding with a `Global`
    ///    binding unless the scoped binding explicitly sets `shadows: Some(global_command_id)`.
    pub fn from_bindings(
        core: &[KeyBinding],
        features: &[KeyBinding],
    ) -> Result<Self, KeymapError> {
        let mut by_slot: HashMap<(KeyChord, KeyScope), &'static str> = HashMap::new();
        let mut globals: HashMap<KeyChord, &'static str> = HashMap::new();
        let all: Vec<KeyBinding> = core.iter().chain(features.iter()).copied().collect();

        for b in &all {
            if let Some(&prev) = by_slot.get(&(b.chord, b.scope)) {
                return Err(KeymapError::DuplicateChord {
                    chord: b.chord,
                    scope: b.scope,
                    first: prev,
                    second: b.command_id,
                });
            }
            by_slot.insert((b.chord, b.scope), b.command_id);
            if b.scope == KeyScope::Global {
                globals.insert(b.chord, b.command_id);
            }
        }

        for b in &all {
            if matches!(b.scope, KeyScope::WorkspaceShielded | KeyScope::WorkspaceElevated) {
                if let Some(&global_cmd) = globals.get(&b.chord) {
                    if b.shadows != Some(global_cmd) {
                        return Err(KeymapError::UnshadowedGlobalCollision {
                            chord: b.chord,
                            scope: b.scope,
                            global_command: global_cmd,
                            scoped_command: b.command_id,
                        });
                    }
                }
            }
        }

        Ok(Self { bindings: all })
    }

    /// Return shortcuts-help entries `(display_keys, description, where_shown)` for currently
    /// enabled prototype flags (deduplicated by `(display_keys, description)` so numpad aliases
    /// show once). When no prototype is enabled, returns an empty Vec.
    pub fn active_help_entries(
        &self,
        enabled_flags: &HashSet<String>,
    ) -> Vec<(String, String, &'static str)> {
        let mut seen: HashSet<(&'static str, &'static str)> = HashSet::new();
        let mut out = Vec::new();
        for b in &self.bindings {
            let Some(flag) = b.owner_flag else { continue };
            if !enabled_flags.contains(flag) {
                continue;
            }
            if b.display_keys.is_empty() || b.description.is_empty() {
                continue;
            }
            if seen.insert((b.display_keys, b.description)) {
                out.push((b.display_keys.to_owned(), b.description.to_owned(), b.where_shown));
            }
        }
        out
    }

    /// Classify the keyboard event under the unified Shell Input Bus arbitration order:
    /// `ModalElevated -> TextInput -> FloatingPane -> DockedPane -> WorldCanvas`.
    pub fn arbitration_scope(&self, ev: &KeyEventCtx, policy: InputPolicy) -> InputArbitrationScope {
        arbitrate_keyboard_scope(
            ev.modal_open || ev.in_approval_tray,
            policy == InputPolicy::ElevatedFocus,
            ev.in_text_input || ev.in_external_text_input,
            ev.in_floating_pane,
            ev.in_docked_pane,
        )
    }

    /// Resolve a workspace-level keydown event under the active `InputPolicy` and enabled flags.
    pub fn resolve(
        &self,
        ev: &KeyEventCtx,
        policy: InputPolicy,
        active_display_flag: Option<&str>,
        enabled_flags: &HashSet<String>,
    ) -> KeyDispatch {
        // Auto-repeating Escape is never a press.
        if ev.key == "Escape" && ev.is_repeat {
            return KeyDispatch::Unhandled;
        }

        // 1. Check scoped bindings for the active display first (WorkspaceShielded / WorkspaceElevated).
        if let Some(active_flag) = active_display_flag {
            if enabled_flags.contains(active_flag) {
                let target_scope = match policy {
                    InputPolicy::ShieldedAllowList => Some(KeyScope::WorkspaceShielded),
                    InputPolicy::ElevatedFocus => Some(KeyScope::WorkspaceElevated),
                    InputPolicy::Normal => None,
                };
                if let Some(scope) = target_scope {
                    // Never fire Escape/Enter/Alt+[/] over an open core dialog/modal (Settings, Roll, etc.)
                    // or during IME composition / AltGraph.
                    if !ev.modal_open && !ev.is_composing && !ev.alt_graph {
                        if let Some(b) = self.find_feature_binding(ev, scope, Some(active_flag)) {
                            return KeyDispatch::Feature {
                                flag: b.owner_flag.unwrap_or(""),
                                command_id: b.command_id,
                            };
                        }
                    }
                }
            }
        }

        // 2. ElevatedFocus: Alt+P exits elevated focus and floats the pane atomically in one keydown.
        if policy == InputPolicy::ElevatedFocus
            && !ev.modal_open
            && !ev.is_composing
            && !ev.alt_graph
            && ev.alt
            && !ev.ctrl
            && !ev.meta
            && ev.code == "KeyP"
        {
            return KeyDispatch::ElevatedFloat;
        }

        // 3. Check enabled Global prototype bindings (suppressed when modal_open, isComposing,
        //    AltGraph, or typing in a text input for non-Ctrl+Alt chords).
        if !ev.modal_open && !ev.is_composing && !ev.alt_graph {
            let allow_in_text = ev.ctrl && ev.alt;
            if !ev.in_text_input || allow_in_text {
                if let Some(b) = self.find_feature_binding_any_enabled(ev, KeyScope::Global, enabled_flags) {
                    return KeyDispatch::Feature {
                        flag: b.owner_flag.unwrap_or(""),
                        command_id: b.command_id,
                    };
                }
            }
        }

        // 4. Match core workspace command (preserving exact main behavior for Ctrl/Meta & character fallback).
        let core_match = resolve_core_command(ev);

        match policy {
            InputPolicy::Normal => match core_match {
                Some((_, cmd)) => KeyDispatch::Core(cmd),
                None => KeyDispatch::Unhandled,
            },
            InputPolicy::ElevatedFocus => match core_match {
                // Block pane-switching (`Alt+[` / `Alt+]`) while elevated so focus never drifts to a
                // shielded background tile underneath the 1:1 Focus modal.
                Some((_, CoreCommand::PanePrev | CoreCommand::PaneNext)) => KeyDispatch::Blocked,
                Some((_, cmd)) => KeyDispatch::Core(cmd),
                None => KeyDispatch::Unhandled,
            },
            InputPolicy::ShieldedAllowList => {
                // Respect open modals (Search, Settings, Roll), the Global Approval Tray, and text
                // inputs outside `.pane-area` so Enter/Space/Ctrl+V work normally there.
                let external_surface =
                    ev.modal_open || ev.in_approval_tray || ev.in_external_text_input;
                if let Some((cmd_id, cmd)) = core_match {
                    if SHIELDED_CORE_ALLOWLIST.contains(&cmd_id) {
                        return KeyDispatch::Core(cmd);
                    }
                    if external_surface {
                        return if cmd_id == "core.escape" {
                            KeyDispatch::Core(cmd)
                        } else {
                            KeyDispatch::Unhandled
                        };
                    }
                    // Any non-allowlisted core shortcut (F2, Ctrl+End, Alt+W, Alt+P, Alt+S,
                    // Alt+A, Alt+\, Alt+-, Alt+R, Alt+U, Alt+F, etc.) is explicitly blocked.
                    return KeyDispatch::Blocked;
                }
                if external_surface {
                    return KeyDispatch::Unhandled;
                }
                // Block bare paste (Ctrl+V / Meta+V) and bare Enter / Space from leaking to background panes.
                let ctrl_or_meta = ev.ctrl || ev.meta;
                let key_low = ev.key.to_ascii_lowercase();
                if (ctrl_or_meta && !ev.alt && (key_low == "v" || ev.code == "KeyV"))
                    || (!ctrl_or_meta && !ev.alt && matches!(ev.key.as_str(), "Enter" | " "))
                {
                    return KeyDispatch::Blocked;
                }
                KeyDispatch::Unhandled
            }
        }
    }

    fn find_feature_binding(
        &self,
        ev: &KeyEventCtx,
        scope: KeyScope,
        only_flag: Option<&str>,
    ) -> Option<&KeyBinding> {
        self.bindings.iter().find(|b| {
            b.scope == scope
                && b.owner_flag.is_some()
                && only_flag.is_none_or(|f| b.owner_flag == Some(f))
                && feature_chord_matches(&b.chord, ev)
        })
    }

    fn find_feature_binding_any_enabled(
        &self,
        ev: &KeyEventCtx,
        scope: KeyScope,
        enabled_flags: &HashSet<String>,
    ) -> Option<&KeyBinding> {
        self.bindings.iter().find(|b| {
            b.scope == scope
                && b.owner_flag.is_some_and(|f| enabled_flags.contains(f))
                && feature_chord_matches(&b.chord, ev)
        })
    }
}

/// Strict modifier matching for prototype chords: `ctrl` and `meta` are distinct (so `Super+Alt+0`
/// never matches `Ctrl+Alt+0`), `alt` must match, and `shift` must match (except `Equal` where
/// some keyboards require Shift to type `+` on `Ctrl+Alt++`).
fn feature_chord_matches(chord: &KeyChord, ev: &KeyEventCtx) -> bool {
    if ev.ctrl != chord.ctrl || ev.meta != chord.meta || ev.alt != chord.alt {
        return false;
    }
    let shift_ok = if chord.code == "Equal" && chord.ctrl && chord.alt {
        true
    } else {
        ev.shift == chord.shift
    };
    if !shift_ok {
        return false;
    }
    if chord.code == ev.code {
        return true;
    }
    // Support NumpadEnter alongside Enter for WorkspaceShielded focus open.
    chord.code == "Enter" && ev.code == "NumpadEnter"
}

/// Pure core chord matcher mirroring all 26 `chat_page.rs` workspace handlers identically.
fn resolve_core_command(ev: &KeyEventCtx) -> Option<(&'static str, CoreCommand)> {
    let alt = ev.alt;
    let ctrl = ev.ctrl || ev.meta;

    match ev.key.as_str() {
        "Escape" if ev.is_repeat => None,
        "Escape" => Some(("core.escape", CoreCommand::Escape)),
        "ArrowLeft" if alt && ev.has_subagent => {
            Some(("core.subagent_back", CoreCommand::CloseSubagent))
        }
        "End" if ctrl && !alt => Some(("core.to_latest", CoreCommand::ToLatest)),
        "F2" => Some(("core.rename_chat", CoreCommand::RenameChat)),
        "ArrowUp" if alt => Some(("core.session_prev", CoreCommand::SessionPrev)),
        "ArrowDown" if alt => Some(("core.session_next", CoreCommand::SessionNext)),
        _ if ctrl && alt && ev.code.starts_with("Digit") => {
            let n: usize = ev.code.trim_start_matches("Digit").parse().unwrap_or(0);
            if (1..=9).contains(&n) {
                let id = match n {
                    1 => "core.workspace_tab_1",
                    2 => "core.workspace_tab_2",
                    3 => "core.workspace_tab_3",
                    4 => "core.workspace_tab_4",
                    5 => "core.workspace_tab_5",
                    6 => "core.workspace_tab_6",
                    7 => "core.workspace_tab_7",
                    8 => "core.workspace_tab_8",
                    _ => "core.workspace_tab_9",
                };
                Some((id, CoreCommand::WorkspaceTab(n)))
            } else {
                None
            }
        }
        _ if alt && !ctrl && ev.code == "KeyH" => {
            Some(("core.safe_share", CoreCommand::SafeShareOn))
        }
        _ if alt && !ctrl && ev.code == "Backslash" => {
            Some(("core.pane_split_row", CoreCommand::PaneSplitRow))
        }
        _ if alt && !ctrl && ev.code == "Minus" => {
            Some(("core.pane_split_col", CoreCommand::PaneSplitCol))
        }
        _ if alt && !ctrl && ev.code == "KeyW" => {
            Some(("core.pane_close", CoreCommand::PaneClose))
        }
        _ if alt && !ctrl && ev.code == "KeyP" => {
            Some(("core.pane_float", CoreCommand::PaneFloat))
        }
        _ if alt && !ctrl && ev.code == "BracketLeft" => {
            Some(("core.pane_prev", CoreCommand::PanePrev))
        }
        _ if alt && !ctrl && ev.code == "BracketRight" => {
            Some(("core.pane_next", CoreCommand::PaneNext))
        }
        c if ev.is_character => {
            let low = c.to_lowercase();
            if ctrl && low == "b" && !alt {
                Some(("core.toggle_sidebar", CoreCommand::ToggleSidebar))
            } else if ctrl && low == "k" {
                Some(("core.open_search", CoreCommand::OpenSearch))
            } else if ctrl && low == "n" {
                Some(("core.new_chat", CoreCommand::NewChat))
            } else if alt && (low == "s" || ev.code == "KeyS") {
                Some(("core.shutdown_chat", CoreCommand::ShutdownChat))
            } else if alt && (low == "a" || ev.code == "KeyA") {
                Some(("core.archive_chat", CoreCommand::ArchiveChat))
            } else if alt && (low == "r" || ev.code == "KeyR") {
                Some(("core.open_review", CoreCommand::OpenReview))
            } else if alt && (low == "u" || ev.code == "KeyU") {
                Some(("core.attach", CoreCommand::Attach))
            } else if alt && (low == "f" || ev.code == "KeyF") {
                Some(("core.folder_settings", CoreCommand::FolderSettings))
            } else if ctrl && !alt && (low == "," || ev.code == "Comma") {
                Some(("core.open_settings", CoreCommand::OpenSettings))
            } else if ctrl
                && !alt
                && (low == "=" || low == "+" || matches!(ev.code.as_str(), "Equal" | "NumpadAdd"))
            {
                Some(("core.text_bigger", CoreCommand::TextBigger))
            } else if ctrl
                && !alt
                && (low == "-"
                    || low == "_"
                    || matches!(ev.code.as_str(), "Minus" | "NumpadSubtract"))
            {
                Some(("core.text_smaller", CoreCommand::TextSmaller))
            } else if ctrl
                && !alt
                && (low == "0" || matches!(ev.code.as_str(), "Digit0" | "Numpad0"))
            {
                Some(("core.text_reset", CoreCommand::TextReset))
            } else if low == "?" && !alt && !ctrl && !ev.in_text_input {
                Some(("core.help_sheet", CoreCommand::ToggleHelpSheet))
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(ctrl: bool, meta: bool, alt: bool, shift: bool, code: &str, key: &str) -> KeyEventCtx {
        let is_character = key.chars().count() == 1;
        KeyEventCtx {
            ctrl,
            meta,
            alt,
            shift,
            code: code.to_owned(),
            key: key.to_owned(),
            is_character,
            ..Default::default()
        }
    }

    fn mk_dead(alt: bool, code: &str) -> KeyEventCtx {
        KeyEventCtx {
            alt,
            code: code.to_owned(),
            key: "Dead".to_owned(),
            is_character: false,
            ..Default::default()
        }
    }

    #[test]
    fn commit1_table_driven_parity_all_26_chat_page_handlers() {
        let reg = KeymapRegistry::from_bindings(CORE_BINDINGS, &[]).expect("core bindings valid");
        let empty_flags = HashSet::new();

        let cases: Vec<(&str, KeyEventCtx, KeyDispatch)> = vec![
            ("1. Escape", mk(false, false, false, false, "Escape", "Escape"), KeyDispatch::Core(CoreCommand::Escape)),
            ("1b. Escape auto-repeat ignored", KeyEventCtx { is_repeat: true, ..mk(false, false, false, false, "Escape", "Escape") }, KeyDispatch::Unhandled),
            ("2. Alt+ArrowLeft (subagent open)", KeyEventCtx { has_subagent: true, ..mk(false, false, true, false, "ArrowLeft", "ArrowLeft") }, KeyDispatch::Core(CoreCommand::CloseSubagent)),
            ("2b. Alt+ArrowLeft (no subagent)", mk(false, false, true, false, "ArrowLeft", "ArrowLeft"), KeyDispatch::Unhandled),
            ("3. Ctrl+End", mk(true, false, false, false, "End", "End"), KeyDispatch::Core(CoreCommand::ToLatest)),
            ("4. F2", mk(false, false, false, false, "F2", "F2"), KeyDispatch::Core(CoreCommand::RenameChat)),
            ("5. Alt+ArrowUp", mk(false, false, true, false, "ArrowUp", "ArrowUp"), KeyDispatch::Core(CoreCommand::SessionPrev)),
            ("6. Alt+ArrowDown", mk(false, false, true, false, "ArrowDown", "ArrowDown"), KeyDispatch::Core(CoreCommand::SessionNext)),
            ("7. Ctrl+Alt+Digit1", mk(true, false, true, false, "Digit1", "1"), KeyDispatch::Core(CoreCommand::WorkspaceTab(1))),
            ("7b. Ctrl+Alt+Digit9", mk(true, false, true, false, "Digit9", "9"), KeyDispatch::Core(CoreCommand::WorkspaceTab(9))),
            ("8. Alt+H Safe-Share", mk(false, false, true, false, "KeyH", "h"), KeyDispatch::Core(CoreCommand::SafeShareOn)),
            ("9. Alt+Backslash split row", mk(false, false, true, false, "Backslash", "\\"), KeyDispatch::Core(CoreCommand::PaneSplitRow)),
            ("10. Alt+Minus split col", mk(false, false, true, false, "Minus", "-"), KeyDispatch::Core(CoreCommand::PaneSplitCol)),
            ("11. Alt+W close pane", mk(false, false, true, false, "KeyW", "w"), KeyDispatch::Core(CoreCommand::PaneClose)),
            ("12. Alt+P float pane", mk(false, false, true, false, "KeyP", "p"), KeyDispatch::Core(CoreCommand::PaneFloat)),
            ("13. Alt+[ prev pane", mk(false, false, true, false, "BracketLeft", "["), KeyDispatch::Core(CoreCommand::PanePrev)),
            ("14. Alt+] next pane", mk(false, false, true, false, "BracketRight", "]"), KeyDispatch::Core(CoreCommand::PaneNext)),
            ("15. Ctrl+B toggle sidebar", mk(true, false, false, false, "KeyB", "b"), KeyDispatch::Core(CoreCommand::ToggleSidebar)),
            ("16. Ctrl+K open search", mk(true, false, false, false, "KeyK", "k"), KeyDispatch::Core(CoreCommand::OpenSearch)),
            ("17. Ctrl+N new chat", mk(true, false, false, false, "KeyN", "n"), KeyDispatch::Core(CoreCommand::NewChat)),
            ("18. Alt+S shutdown chat", mk(false, false, true, false, "KeyS", "s"), KeyDispatch::Core(CoreCommand::ShutdownChat)),
            ("19. Alt+A archive chat", mk(false, false, true, false, "KeyA", "a"), KeyDispatch::Core(CoreCommand::ArchiveChat)),
            ("20. Alt+R review", mk(false, false, true, false, "KeyR", "r"), KeyDispatch::Core(CoreCommand::OpenReview)),
            ("21. Alt+U attach", mk(false, false, true, false, "KeyU", "u"), KeyDispatch::Core(CoreCommand::Attach)),
            ("22. Alt+F folder settings", mk(false, false, true, false, "KeyF", "f"), KeyDispatch::Core(CoreCommand::FolderSettings)),
            ("23. Ctrl+, settings", mk(true, false, false, false, "Comma", ","), KeyDispatch::Core(CoreCommand::OpenSettings)),
            ("24. Ctrl+= text bigger", mk(true, false, false, false, "Equal", "="), KeyDispatch::Core(CoreCommand::TextBigger)),
            ("24b. Ctrl+NumpadAdd text bigger", mk(true, false, false, false, "NumpadAdd", "+"), KeyDispatch::Core(CoreCommand::TextBigger)),
            ("25. Ctrl+- text smaller", mk(true, false, false, false, "Minus", "-"), KeyDispatch::Core(CoreCommand::TextSmaller)),
            ("25b. Ctrl+NumpadSubtract text smaller", mk(true, false, false, false, "NumpadSubtract", "-"), KeyDispatch::Core(CoreCommand::TextSmaller)),
            ("26. Ctrl+0 text reset", mk(true, false, false, false, "Digit0", "0"), KeyDispatch::Core(CoreCommand::TextReset)),
            ("26b. Ctrl+Numpad0 text reset", mk(true, false, false, false, "Numpad0", "0"), KeyDispatch::Core(CoreCommand::TextReset)),
            ("27. ? outside text input", mk(false, false, false, true, "Slash", "?"), KeyDispatch::Core(CoreCommand::ToggleHelpSheet)),
            ("27b. ? inside text input ignored", KeyEventCtx { in_text_input: true, ..mk(false, false, false, true, "Slash", "?") }, KeyDispatch::Unhandled),
            ("28. Bare Enter in Normal untouched (composer owns)", mk(false, false, false, false, "Enter", "Enter"), KeyDispatch::Unhandled),
            ("29. Bare Space in Normal untouched (Hold Space owns)", mk(false, false, false, false, "Space", " "), KeyDispatch::Unhandled),
            ("30a. macOS Option+U Dead key must NOT misfire Attach", mk_dead(true, "KeyU"), KeyDispatch::Unhandled),
            ("30b. macOS Option+E Dead key must NOT misfire", mk_dead(true, "KeyE"), KeyDispatch::Unhandled),
            ("30c. macOS Option+S Dead key must NOT misfire Shutdown", mk_dead(true, "KeyS"), KeyDispatch::Unhandled),
            ("30d. macOS Option+A Dead key must NOT misfire Archive", mk_dead(true, "KeyA"), KeyDispatch::Unhandled),
            ("30e. macOS Option+R Dead key must NOT misfire Review", mk_dead(true, "KeyR"), KeyDispatch::Unhandled),
            ("30f. macOS Option+F Dead key must NOT misfire FolderSettings", mk_dead(true, "KeyF"), KeyDispatch::Unhandled),
        ];

        for (label, ev, expected) in cases {
            let got = reg.resolve(&ev, InputPolicy::Normal, None, &empty_flags);
            assert_eq!(got, expected, "parity mismatch on case: {label}");
        }
        assert!(reg.active_help_entries(&empty_flags).is_empty());
    }

    #[test]
    fn collision_and_shadowing_rules_enforce_safety_and_distinct_ctrl_meta() {
        // Duplicate (KeyChord, KeyScope) rejected.
        let dup = [KeyBinding {
            chord: KeyChord::new(true, false, false, false, "KeyK"),
            scope: KeyScope::Global,
            command_id: "sample.hijack",
            owner_flag: Some("sample-display"),
            shadows: None,
            display_keys: "Ctrl K",
            description: "Hijack",
            where_shown: "top bar",
        }];
        assert!(matches!(
            KeymapRegistry::from_bindings(CORE_BINDINGS, &dup),
            Err(KeymapError::DuplicateChord { .. })
        ));

        // Scoped binding matching Global without explicit `shadows` rejected.
        let unshadowed = [KeyBinding {
            chord: KeyChord::new(false, false, false, false, "Escape"),
            scope: KeyScope::WorkspaceElevated,
            command_id: "sample.exit",
            owner_flag: Some("sample-display"),
            shadows: None,
            display_keys: "Esc",
            description: "Exit",
            where_shown: "header",
        }];
        assert!(matches!(
            KeymapRegistry::from_bindings(CORE_BINDINGS, &unshadowed),
            Err(KeymapError::UnshadowedGlobalCollision { .. })
        ));

        // Properly shadowed + global feature binding passes.
        let good = [
            KeyBinding {
                chord: KeyChord::new(true, false, true, false, "Digit0"),
                scope: KeyScope::Global,
                command_id: "sample.toggle",
                owner_flag: Some("sample-display"),
                shadows: None,
                display_keys: "Ctrl Alt 0",
                description: "Toggle display",
                where_shown: "top bar",
            },
            KeyBinding {
                chord: KeyChord::new(false, false, false, false, "Escape"),
                scope: KeyScope::WorkspaceElevated,
                command_id: "sample.exit",
                owner_flag: Some("sample-display"),
                shadows: Some("core.escape"),
                display_keys: "Esc",
                description: "Exit elevated view",
                where_shown: "header",
            },
        ];
        let reg = KeymapRegistry::from_bindings(CORE_BINDINGS, &good).unwrap();
        let on: HashSet<String> = ["sample-display".to_owned()].into_iter().collect();
        let off: HashSet<String> = HashSet::new();

        // Ctrl+Alt+0 fires when ON, does NOT fire when OFF.
        let ev_ctrl_alt_0 = mk(true, false, true, false, "Digit0", "0");
        assert_eq!(
            reg.resolve(&ev_ctrl_alt_0, InputPolicy::Normal, None, &on),
            KeyDispatch::Feature { flag: "sample-display", command_id: "sample.toggle" }
        );
        assert_eq!(
            reg.resolve(&ev_ctrl_alt_0, InputPolicy::Normal, None, &off),
            KeyDispatch::Unhandled
        );

        // Super+Alt+0 (meta=true, ctrl=false) MUST NOT match Ctrl+Alt+0!
        let ev_super_alt_0 = mk(false, true, true, false, "Digit0", "0");
        assert_eq!(
            reg.resolve(&ev_super_alt_0, InputPolicy::Normal, None, &on),
            KeyDispatch::Unhandled
        );

        // AltGraph, modal_open, and isComposing suppress global feature chords.
        assert_eq!(
            reg.resolve(&KeyEventCtx { alt_graph: true, ..ev_ctrl_alt_0.clone() }, InputPolicy::Normal, None, &on),
            KeyDispatch::Unhandled
        );
        assert_eq!(
            reg.resolve(&KeyEventCtx { modal_open: true, ..ev_ctrl_alt_0.clone() }, InputPolicy::Normal, None, &on),
            KeyDispatch::Unhandled
        );
        assert_eq!(
            reg.resolve(&KeyEventCtx { is_composing: true, ..ev_ctrl_alt_0 }, InputPolicy::Normal, None, &on),
            KeyDispatch::Unhandled
        );

        // ShieldedAllowList blocks F2, Alt+W, Alt+P, Ctrl+End, Ctrl+V, Enter, Space, while allowing Ctrl+K & Ctrl+B.
        for blocked in [
            mk(false, false, false, false, "F2", "F2"),
            mk(true, false, false, false, "End", "End"),
            mk(false, false, true, false, "KeyW", "w"),
            mk(false, false, true, false, "KeyP", "p"),
            mk(false, false, true, false, "KeyS", "s"),
            mk(false, false, true, false, "KeyA", "a"),
            mk(false, false, true, false, "Backslash", "\\"),
            mk(false, false, true, false, "Minus", "-"),
            mk(true, false, false, false, "KeyV", "v"),
            mk(false, false, false, false, "Enter", "Enter"),
            mk(false, false, false, false, "Space", " "),
        ] {
            assert_eq!(
                reg.resolve(&blocked, InputPolicy::ShieldedAllowList, Some("sample-display"), &on),
                KeyDispatch::Blocked,
                "expected Blocked for {blocked:?}"
            );
        }
        assert_eq!(
            reg.resolve(&mk(true, false, false, false, "KeyK", "k"), InputPolicy::ShieldedAllowList, Some("sample-display"), &on),
            KeyDispatch::Core(CoreCommand::OpenSearch)
        );
        assert_eq!(
            reg.resolve(&mk(true, false, false, false, "KeyB", "b"), InputPolicy::ShieldedAllowList, Some("sample-display"), &on),
            KeyDispatch::Core(CoreCommand::ToggleSidebar)
        );

        // ShieldedAllowList respects modals, Approval Tray, and external text inputs for Enter/Space/Ctrl+V.
        for ev in [
            mk(false, false, false, false, "Enter", "Enter"),
            mk(false, false, false, false, "Space", " "),
            mk(true, false, false, false, "KeyV", "v"),
        ] {
            assert_eq!(
                reg.resolve(&KeyEventCtx { modal_open: true, ..ev.clone() }, InputPolicy::ShieldedAllowList, Some("sample-display"), &on),
                KeyDispatch::Unhandled
            );
            assert_eq!(
                reg.resolve(&KeyEventCtx { in_approval_tray: true, ..ev.clone() }, InputPolicy::ShieldedAllowList, Some("sample-display"), &on),
                KeyDispatch::Unhandled
            );
            assert_eq!(
                reg.resolve(&KeyEventCtx { in_external_text_input: true, ..ev }, InputPolicy::ShieldedAllowList, Some("sample-display"), &on),
                KeyDispatch::Unhandled
            );
        }

        // ElevatedFocus: Esc runs feature exit; Alt+P returns ElevatedFloat atomically; Alt+[/] blocked.
        assert_eq!(
            reg.resolve(&mk(false, false, false, false, "Escape", "Escape"), InputPolicy::ElevatedFocus, Some("sample-display"), &on),
            KeyDispatch::Feature { flag: "sample-display", command_id: "sample.exit" }
        );
        assert_eq!(
            reg.resolve(&mk(false, false, true, false, "KeyP", "p"), InputPolicy::ElevatedFocus, Some("sample-display"), &on),
            KeyDispatch::ElevatedFloat
        );
        assert_eq!(
            reg.resolve(&mk(false, false, true, false, "BracketLeft", "["), InputPolicy::ElevatedFocus, Some("sample-display"), &on),
            KeyDispatch::Blocked
        );
        assert_eq!(
            reg.resolve(&mk(false, false, true, false, "BracketRight", "]"), InputPolicy::ElevatedFocus, Some("sample-display"), &on),
            KeyDispatch::Blocked
        );
    }
}
