//! Generic Workspace Display Mount host seam (`DisplayModeAdapter`, `DisplayMountHost`,
//! `TileMode`, `DisplayContentKind`, `LayoutSaveFilter`, core-applied HTML `inert`, and
//! 5-path click-swallow cleanup).
//!
//! Strictly feature-agnostic: zero prototype-specific types, names, or imports live here.
//! Any interactive workspace display prototype plugs in via `DisplayModeAdapter` and registers
//! once in `chat/src/features/mod.rs`.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
};

use dioxus::prelude::*;
pub use feature_slots::{
    PANE_SCALE_MAX_PCT, PANE_SCALE_MIN_PCT, PANE_THRESHOLD_H, PANE_THRESHOLD_W,
    approval_card_answerable_in_place,
};

use super::keymap::{CORE_BINDINGS, InputPolicy, KeyBinding, KeymapRegistry};

/// Per-pane context informing in-pane approval cards whether this pane is currently scaled or
/// below the `380 × 300 px` threshold so in-place approval controls and keyboard approvals must
/// stay disabled until opened in `1:1 Focus`.
#[derive(Clone, Copy)]
pub struct PaneApprovalGateCtx {
    pub gated: Signal<bool>,
}

/// Narrow props handed from the workspace pane host into an isolated feature-pane body
/// (zero `PaneCtx` or `crate::components` leakage into feature modules).
#[derive(Props, Clone, PartialEq)]
pub struct FeaturePaneProps {
    pub pane: String,
    /// Explicitly `None` whenever `FeaturePaneDef::needs_folder == false`.
    pub folder: Option<String>,
    pub alone: bool,
    pub focused: bool,
}

/// Feature-agnostic descriptor registered by any workspace-pane prototype.
pub struct FeaturePaneDef {
    pub id: &'static str,
    pub flag: &'static str,
    pub name: &'static str,
    pub glyph: &'static str,
    pub tint: &'static str,
    pub change_label: &'static str,
    pub beside_label: &'static str,
    pub blurb: &'static str,
    pub needs_folder: bool,
    pub folder_pill: bool,
    pub beside: bool,
    pub flag_off_note: &'static str,
    /// Optional live single-line `(title_suffix, status_line)` summary for display snapshots.
    pub status: fn(&str) -> Option<(String, String)>,
    pub render_body: fn(FeaturePaneProps) -> Element,
}

/// Sanitize a feature-pane status string: strips ASCII/Unicode control, BiDi, zero-width,
/// and tag-block characters, collapses whitespace to single spaces, and caps at 80 chars.
pub fn sanitize_feature_status(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_space = true;
    for ch in raw.chars() {
        let banned = ch.is_control()
            || matches!(
                ch,
                '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'..='\u{206F}'
                    | '\u{FEFF}'
                    | '\u{E0000}'..='\u{E007F}'
            );
        if banned {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space && out.chars().count() < 80 {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        if out.chars().count() >= 80 {
            break;
        }
        out.push(ch);
        prev_space = false;
    }
    out.trim().to_owned()
}

/// Update live sanitized status text for a mounted feature pane, bumping
/// `DisplayMountHost::revision` ONLY when the resulting text changes.
pub fn set_feature_pane_status(pane_id: &str, title_suffix: &str, status_line: &str) {
    let clean = (
        sanitize_feature_status(title_suffix),
        sanitize_feature_status(status_line),
    );
    let changed = FEATURE_PANE_STATUS.with(|cell| {
        let mut map = cell.borrow_mut();
        if map.get(pane_id) == Some(&clean) {
            false
        } else {
            map.insert(pane_id.to_owned(), clean);
            true
        }
    });
    if changed {
        DisplayMountHost::bump_revision_global();
    }
}

/// Remove cached live status text when a feature pane unmounts or its prototype turns OFF.
pub fn clear_feature_pane_status(pane_id: &str) {
    let changed = FEATURE_PANE_STATUS.with(|cell| cell.borrow_mut().remove(pane_id).is_some());
    if changed {
        DisplayMountHost::bump_revision_global();
    }
}

/// Read the latest sanitized `(title_suffix, status_line)` for `pane_id`.
pub fn feature_pane_status(pane_id: &str) -> Option<(String, String)> {
    FEATURE_PANE_STATUS.with(|cell| cell.borrow().get(pane_id).cloned())
}

/// Kinds of content that a workspace display tile may host (reusable across chat panes,
/// Agent Roster, and feature views).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayContentKind {
    ChatPane {
        pane_id: String,
        session_id: Option<String>,
    },
    AgentRoster {
        folder_filter: Option<String>,
    },
    FeatureView {
        flag: &'static str,
        view_id: &'static str,
    },
}

/// Core-interpreted presentation mode for each docked workspace tile.
#[derive(Debug, Clone, PartialEq)]
pub enum TileMode {
    Normal,
    InteractiveScaled {
        /// Visual screen rect `(x, y, w, h)` of the docked split slot inside `.pane-area`.
        slot_rect: (f64, f64, f64, f64),
        /// Clamped integer scale percentage `15..=200`.
        scale_pct: u16,
        /// Subtle header badge shown ONLY when this pane overrides baseline (e.g. `"135%"`, `"55%"`).
        override_badge: Option<String>,
    },
    /// Retained strictly for background slots or legacy adapters (never used on docked panes while interactive).
    ShieldedCanvas { highlighted: bool },
    ElevatedModal {
        rect: (f64, f64, f64, f64),
        /// Live docked slot rect captured immediately before elevation (or before dismissal) for FLIP animation.
        origin_rect: Option<(f64, f64, f64, f64)>,
        /// True during the 200 ms reverse-FLIP dismissal transition back into the docked slot.
        exiting: bool,
    },
}

/// Pure read-only layout summary computed by core `workspace_view.rs` and passed to adapters.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutSummary {
    pub tab_id: String,
    /// All live pane IDs in reading order (docked panes followed by floating panes).
    pub pane_ids: Vec<String>,
    /// Docked split-tree pane IDs, paired strictly 1-to-1 with `leaves`.
    pub docked_pane_ids: Vec<String>,
    /// Floating pane IDs hosted in `tab.floats`.
    pub floating_pane_ids: Vec<String>,
    pub focused_pane: String,
    pub squeezed: bool,
    /// Exact linear leaf equations `(f_w, c_w, f_h, c_h)` matching core `place()` for `docked_pane_ids`.
    pub leaves: Vec<(f64, f64, f64, f64)>,
    /// Visual unscaled tile rectangles `(pane_id, x, y, w, h)` in stage coordinates (docked + floating).
    pub tile_rects: Vec<(String, f64, f64, f64, f64)>,
}

/// Safe read-only metadata describing one pane, built by core so view adapters never import
/// `crate::components` or `crate::workspace`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DisplayPaneInfo {
    pub pane_id: String,
    pub pane_index: usize,
    pub pane_count: usize,
    pub title: String,
    pub folder_name: String,
    pub branch: Option<String>,
    pub provider_label: String,
    pub session_short_id: String,
    pub status_label: String,
    pub status_tone: String,
    pub preview_line: String,
    pub is_widget: bool,
    pub is_empty: bool,
}

/// Read-only workspace context snapshot handed into adapter slot renderers and command handlers.
#[derive(Debug, Clone, Default)]
pub struct DisplayContextSnapshot {
    pub tab_id: String,
    pub area_px: (f64, f64),
    pub scroll_px: (f64, f64),
    pub layout: Option<LayoutSummary>,
    pub panes: Vec<DisplayPaneInfo>,
    pub active_flag: Option<String>,
}

/// Narrow mutation callbacks exposed by core to an active [`DisplayModeAdapter`].
#[derive(Clone)]
pub struct DisplayHostOps {
    pub set_tab_focus: Rc<dyn Fn(&str, &str)>,
    pub scroll_pane_into_view: Rc<dyn Fn(&str, &str)>,
    pub focus_workspace_container: Rc<dyn Fn()>,
    pub blur_active_element: Rc<dyn Fn()>,
    pub capture_pre_shield_focus: Rc<dyn Fn()>,
}

impl Default for DisplayHostOps {
    fn default() -> Self {
        Self {
            set_tab_focus: Rc::new(|_, _| {}),
            scroll_pane_into_view: Rc::new(|_, _| {}),
            focus_workspace_container: Rc::new(|| {}),
            blur_active_element: Rc::new(|| {}),
            capture_pre_shield_focus: Rc::new(|| {}),
        }
    }
}

/// Presentation instructions returned by [`DisplayModeAdapter::viewport`].
#[derive(Debug, Clone, PartialEq)]
pub struct ViewportPresentation {
    pub active: bool,
    pub scaled: bool,
    pub scale: f64,
    pub virtual_w: f64,
    pub virtual_h: f64,
    pub scaled_w: f64,
    pub scaled_h: f64,
    pub pan_x: f64,
    pub pan_y: f64,
    pub use_tabs: bool,
    pub scope_attr: Option<&'static str>,
    pub text_scale_attr: Option<&'static str>,
    pub tile_modes: HashMap<String, TileMode>,
    pub pane_modes: HashMap<String, &'static str>,
    pub pane_text_scales: HashMap<String, u16>,
    pub approval_gated_panes: HashSet<String>,
    pub elevated_pane: Option<String>,
}

impl ViewportPresentation {
    pub fn normal(area: (f64, f64), squeezed: bool) -> Self {
        let w = if area.0.is_finite() { area.0.max(0.0) } else { 0.0 };
        let h = if area.1.is_finite() { area.1.max(0.0) } else { 0.0 };
        Self {
            active: false,
            scaled: false,
            scale: 1.0,
            virtual_w: w,
            virtual_h: h,
            scaled_w: w,
            scaled_h: h,
            pan_x: 0.0,
            pan_y: 0.0,
            use_tabs: squeezed,
            scope_attr: None,
            text_scale_attr: None,
            tile_modes: HashMap::new(),
            pane_modes: HashMap::new(),
            pane_text_scales: HashMap::new(),
            approval_gated_panes: HashSet::new(),
            elevated_pane: None,
        }
    }
}

/// Snapshot passed into `LayoutSaveFilter` (`should_persist_layout`) when an adapter is active.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutSnapshot {
    pub active: String,
    pub tabs: Vec<wire::WorkspaceTab>,
}

/// Trait implemented by any workspace display prototype mounted into [`DisplayMountHost`].
pub trait DisplayModeAdapter {
    fn flag(&self) -> &'static str;

    /// Optional plain-English note shown inside Settings -> Prototypes explaining Flag-OFF cleanup.
    fn flag_off_note(&self) -> Option<&'static str> {
        None
    }

    /// Declarative keymap bindings contributed when this adapter's flag is ON.
    fn key_bindings(&self) -> &'static [KeyBinding] {
        &[]
    }

    /// Current input shielding policy for `tab_id`.
    fn input_policy(&self, tab_id: &str) -> InputPolicy;

    /// Pane ID currently shown in an elevated `1:1` modal for `tab_id`, if any.
    fn elevated_pane_id(&self, _tab_id: &str) -> Option<String> {
        None
    }

    /// Compute viewport scaling, virtual stage dimensions, and per-tile `TileMode`.
    fn viewport(&self, tab_id: &str, layout: &LayoutSummary, area: (f64, f64)) -> ViewportPresentation;

    /// Whether `tab_id`'s active viewport is currently scaled (`scale < 1.0`).
    fn active_viewport_is_scaled(&self, tab_id: &str) -> bool;

    /// Return `false` to suppress incidental `SaveLayout` emissions (e.g. transient focus-only
    /// changes inside a scaled display tab). Never invoked when this adapter's flag is OFF.
    fn should_persist_layout(&self, prev: &LayoutSnapshot, next: &LayoutSnapshot) -> bool;

    /// Reconcile ephemeral adapter state when the host adds/removes/replaces panes in `tab_id`.
    fn reconcile_workspace(&self, tab_id: &str, live_pane_ids: &[String]);

    /// Reconcile ephemeral adapter state across ALL live tabs, pruning closed tabs and closed panes.
    fn reconcile_tabs(&self, live_tabs: &HashMap<String, Vec<String>>) {
        for (tid, panes) in live_tabs {
            self.reconcile_workspace(tid, panes);
        }
    }

    /// Handle a declared shortcut command routed by [`KeymapRegistry`].
    fn handle_command(
        &self,
        command_id: &str,
        snap: &DisplayContextSnapshot,
        host_ops: &DisplayHostOps,
    ) -> bool;

    /// Handle primary click on a `ShieldedCanvas` tile (e.g. open `ElevatedModal`).
    fn handle_tile_click(&self, tab_id: &str, pane_id: &str, host_ops: &DisplayHostOps) -> bool;

    /// Handle hover enter/leave on a `ShieldedCanvas` tile.
    fn handle_tile_hover(&self, tab_id: &str, pane_id: Option<&str>);

    /// Handle explicit `1:1 Focus` toggle (header double-click or `Alt + Click`) on a docked or floating pane.
    fn handle_pane_focus_toggle(
        &self,
        _tab_id: &str,
        _pane_id: &str,
        _origin_rect: Option<(f64, f64, f64, f64)>,
        _host_ops: &DisplayHostOps,
    ) -> bool {
        false
    }

    /// Handle `Shift + Wheel` single-pane scaling gesture (`delta < 0` scales in, `> 0` scales out).
    fn handle_pane_wheel_scale(&self, _tab_id: &str, _pane_id: &str, _delta: f64) -> bool {
        false
    }

    /// Handle `Alt + Wheel` single-pane text reflow gesture (`delta < 0` enlarges, `> 0` shrinks).
    fn handle_pane_wheel_text_scale(&self, _tab_id: &str, _pane_id: &str, _delta: f64) -> bool {
        false
    }

    /// Finalize reverse-FLIP `ElevatedModal` dismissal after the exit transition finishes.
    fn finish_elevated_exit(&self, _tab_id: &str, _pane_id: &str) {}

    /// Exit any active `ElevatedModal` cleanly (used by backdrop click; may animate reverse FLIP).
    fn exit_elevated(&self, tab_id: &str, host_ops: &DisplayHostOps);

    /// Immediately clear any active `ElevatedModal` with `0ms` animation (used by atomic `Alt+P` float).
    fn exit_elevated_immediate(&self, tab_id: &str, host_ops: &DisplayHostOps) {
        self.exit_elevated(tab_id, host_ops);
    }

    /// Called when this prototype's inline settings change via `PUT /api/features/<flag>/settings`.
    fn on_settings_changed(&self);

    /// Called immediately in every open window when this prototype's flag transitions `ON -> OFF`
    /// (live broadcast OR first state sync after WebSocket reconnect).
    fn on_flag_disabled(&self);

    /// Render the top-bar slot (e.g. icon button + popover).
    fn render_topbar_slot(&self, snap: &DisplayContextSnapshot, host_ops: &DisplayHostOps) -> Element;

    /// Render the `z-[26]` overlay slot inside `.pane-area` (empty when unused).
    fn render_overlay_slot(&self, snap: &DisplayContextSnapshot) -> Element;

    /// Render the per-pane header controls right before the `⋯` button (empty when none).
    fn render_pane_badge_slot(
        &self,
        _tab_id: &str,
        _pane_id: &str,
        _host_ops: &DisplayHostOps,
    ) -> Element {
        rsx! {}
    }

    /// Render the elevated modal's header bar (e.g. `1:1 Focus` + `Back to workspace`).
    fn render_elevated_header_slot(
        &self,
        tab_id: &str,
        pane_id: &str,
        host_ops: &DisplayHostOps,
    ) -> Element;
}

thread_local! {
    /// Cached sanitized status text per mounted feature pane.
    static FEATURE_PANE_STATUS: RefCell<HashMap<String, (String, String)>> = RefCell::new(HashMap::new());
    /// Global mirror of the mounted [`DisplayMountHost`] for synchronous `SaveLayout` filtering
    /// and WebSocket `HostToPage::Registry` / `Settings` reconnect teardown in `main.rs`.
    static GLOBAL_HOST: RefCell<Option<DisplayMountHost>> = const { RefCell::new(None) };
    /// Cached scaled-viewport state by tab ID for synchronous queries from `thread.rs` and `main.rs`.
    static SCALED_TABS: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// Active pane ID whose composer held focus immediately before entering `ShieldedAllowList`.
    static PRE_SHIELD_FOCUS_PANE: RefCell<Option<String>> = const { RefCell::new(None) };
    /// Whether the document-level 5-path click-swallow cleaner is installed.
    #[cfg(target_arch = "wasm32")]
    static SWALLOW_CLEANER_INSTALLED: Cell<bool> = const { Cell::new(false) };
    /// Monotonic generation token for the 250 ms click-swallow fallback timer.
    static SWALLOW_GEN: Cell<u64> = const { Cell::new(0) };
}

/// Shared host coordinating registered [`DisplayModeAdapter`]s and [`KeymapRegistry`].
#[derive(Clone)]
pub struct DisplayMountHost {
    adapters: Rc<Vec<Rc<dyn DisplayModeAdapter>>>,
    keymap: Rc<KeymapRegistry>,
    enabled_flags: Signal<HashSet<String>>,
    /// Reactive version tick bumped on any adapter/flag/settings state change.
    pub revision: Signal<u64>,
}

impl DisplayMountHost {
    /// Construct a new host from registered adapters, validating the unified [`KeymapRegistry`].
    pub fn new(adapters: Vec<Rc<dyn DisplayModeAdapter>>) -> Self {
        let mut feature_bindings: Vec<KeyBinding> = Vec::new();
        for a in &adapters {
            feature_bindings.extend_from_slice(a.key_bindings());
        }
        let keymap = KeymapRegistry::from_bindings(CORE_BINDINGS, &feature_bindings)
            .expect("registered display adapters must have collision-free keymaps");
        let host = Self {
            adapters: Rc::new(adapters),
            keymap: Rc::new(keymap),
            enabled_flags: Signal::new(HashSet::new()),
            revision: Signal::new(0u64),
        };
        GLOBAL_HOST.with(|cell| {
            *cell.borrow_mut() = Some(host.clone());
        });
        host
    }

    pub fn keymap(&self) -> &KeymapRegistry {
        &self.keymap
    }

    pub fn bump_revision(&mut self) {
        let next = self.revision.peek().wrapping_add(1);
        self.revision.set(next);
    }

    /// Bump the globally mounted host's revision safely from any runtime context.
    pub fn bump_revision_global() {
        let host = GLOBAL_HOST.with(|cell| cell.borrow().clone());
        if let Some(mut h) = host {
            h.bump_revision();
        }
    }

    pub fn enabled_flags_snapshot(&self) -> HashSet<String> {
        self.enabled_flags.peek().clone()
    }

    /// Return the currently enabled display adapter (if any).
    pub fn active_adapter(&self) -> Option<Rc<dyn DisplayModeAdapter>> {
        let flags = self.enabled_flags.peek();
        self.adapters
            .iter()
            .find(|a| flags.contains(a.flag()))
            .cloned()
    }

    /// Return the currently enabled display adapter, subscribing the current component reactively.
    pub fn active_adapter_reactive(&self) -> Option<Rc<dyn DisplayModeAdapter>> {
        let _ = self.revision.read();
        let flags = self.enabled_flags.read();
        self.adapters
            .iter()
            .find(|a| flags.contains(a.flag()))
            .cloned()
    }

    /// Return an adapter's Flag-OFF helper note for Settings -> Prototypes (zero feature names in core).
    pub fn flag_off_note(&self, flag: &str) -> Option<&'static str> {
        self.adapters
            .iter()
            .find(|a| a.flag() == flag)
            .and_then(|a| a.flag_off_note())
    }

    /// Notify an adapter that its inline settings were saved via `PUT /api/features/<flag>/settings`.
    pub fn notify_settings_changed(&mut self, flag: &str) {
        if let Some(a) = self.adapters.iter().find(|a| a.flag() == flag) {
            a.on_settings_changed();
            self.bump_revision();
        }
    }

    /// Reconcile live `DevFlags` across every registered adapter (called on live
    /// `HostToPage::Settings`, `HostToPage::Registry`, and first sync after WS reconnect).
    pub fn reconcile_flags(&mut self, dev_flags: &wire::DevFlags) {
        let mut next: HashSet<String> = HashSet::new();
        for a in self.adapters.iter() {
            if dev_flags.on(a.flag()) {
                next.insert(a.flag().to_owned());
            }
        }
        let prev = self.enabled_flags.peek().clone();
        let mut disabled_any = false;
        for a in self.adapters.iter() {
            let was_on = prev.contains(a.flag());
            let now_on = next.contains(a.flag());
            if was_on && !now_on {
                a.on_flag_disabled();
                disabled_any = true;
            }
        }
        if prev != next {
            self.enabled_flags.set(next);
            self.bump_revision();
        }
        if disabled_any {
            SCALED_TABS.with(|c| c.borrow_mut().clear());
            clear_all_swallow_clicks();
            clear_all_display_inerts_in_document();
            restore_pre_shield_focus_or_workspace();
        }
    }

    /// Reconcile flags on the globally mounted host (safe no-op if not mounted yet).
    pub fn reconcile_flags_global(dev_flags: &wire::DevFlags) {
        let host = GLOBAL_HOST.with(|cell| cell.borrow().clone());
        if let Some(mut h) = host {
            h.reconcile_flags(dev_flags);
        }
    }

    /// Notify the globally mounted host that a prototype's inline settings changed.
    pub fn notify_settings_changed_global(flag: &str) {
        let host = GLOBAL_HOST.with(|cell| cell.borrow().clone());
        if let Some(mut h) = host {
            h.notify_settings_changed(flag);
        }
    }

    /// Return active prototype Shortcuts Help entries for `settings.rs::shortcuts()`.
    pub fn active_help_entries_global() -> Vec<(String, String, &'static str)> {
        let host = GLOBAL_HOST.with(|cell| cell.borrow().clone());
        match host {
            Some(h) => {
                let flags = h.enabled_flags_snapshot();
                h.keymap.active_help_entries(&flags)
            }
            None => Vec::new(),
        }
    }

    /// Whether `tab_id` currently has an actively scaled display viewport (`scale < 1.0`).
    /// Always `false` when no display adapter is enabled so `thread.rs` runs exact unchanged `main`.
    pub fn active_viewport_is_scaled(&self, tab_id: &str) -> bool {
        let Some(adapter) = self.active_adapter() else {
            return false;
        };
        adapter.active_viewport_is_scaled(tab_id)
    }

    /// Synchronous scaled-viewport check used by `thread.rs` without extra context churn.
    pub fn is_any_viewport_scaled_global() -> bool {
        SCALED_TABS.with(|c| !c.borrow().is_empty())
    }

    /// Record whether `tab_id` currently has an actively scaled viewport.
    pub fn set_tab_scaled(tab_id: &str, scaled: bool) {
        SCALED_TABS.with(|c| {
            let mut set = c.borrow_mut();
            if scaled {
                set.insert(tab_id.to_owned());
            } else {
                set.remove(tab_id);
            }
        });
    }

    /// `LayoutSaveFilter` hook called from `main.rs` before sending `PageToHost::SaveLayout`.
    ///
    /// Fast-path Flag-OFF bypass: when NO display adapter is enabled, returns `prev != next`
    /// directly without consulting any adapter!
    pub fn should_persist_layout_global(prev: &LayoutSnapshot, next: &LayoutSnapshot) -> bool {
        if prev == next {
            return false;
        }
        let host = GLOBAL_HOST.with(|cell| cell.borrow().clone());
        let Some(h) = host else {
            return true;
        };
        let Some(adapter) = h.active_adapter() else {
            return true;
        };
        adapter.should_persist_layout(prev, next)
    }

    /// Current `InputPolicy` for `tab_id` (`InputPolicy::Normal` when no adapter is enabled).
    pub fn input_policy(&self, tab_id: &str) -> InputPolicy {
        let Some(adapter) = self.active_adapter() else {
            return InputPolicy::Normal;
        };
        adapter.input_policy(tab_id)
    }

    /// Return the pane ID currently elevated in `tab_id` (if any), so `ElevatedFocus` commands
    /// strictly target the elevated pane rather than any stale `tab.focused`.
    pub fn elevated_pane_id(&self, tab_id: &str) -> Option<String> {
        let adapter = self.active_adapter()?;
        adapter.elevated_pane_id(tab_id)
    }

    /// Compute viewport presentation for `tab_id`, falling back to `ViewportPresentation::normal`.
    pub fn viewport(
        &self,
        tab_id: &str,
        layout: &LayoutSummary,
        area: (f64, f64),
    ) -> ViewportPresentation {
        let Some(adapter) = self.active_adapter_reactive() else {
            Self::set_tab_scaled(tab_id, false);
            return ViewportPresentation::normal(area, layout.squeezed);
        };
        let mut pres = adapter.viewport(tab_id, layout, area);
        if !pres.scale.is_finite() {
            pres.scale = 1.0;
        }
        pres.scale = pres.scale.clamp(0.1, 1.0);
        Self::set_tab_scaled(tab_id, pres.active && pres.scaled);
        pres
    }

    /// Reconcile live pane IDs in `tab_id` when the host closes or replaces panes.
    pub fn reconcile_workspace(&self, tab_id: &str, live_pane_ids: &[String]) {
        if let Some(adapter) = self.active_adapter() {
            adapter.reconcile_workspace(tab_id, live_pane_ids);
        }
    }

    /// Reconcile live tabs and pane IDs across the whole workspace (dropping closed tabs/panes).
    pub fn reconcile_tabs(&self, live_tabs: &HashMap<String, Vec<String>>) {
        if let Some(adapter) = self.active_adapter() {
            adapter.reconcile_tabs(live_tabs);
        }
    }

    /// Render the active adapter's top-bar slot (empty when no adapter is enabled).
    pub fn render_topbar_slot(&self, snap: &DisplayContextSnapshot, host_ops: &DisplayHostOps) -> Element {
        let Some(adapter) = self.active_adapter_reactive() else {
            return rsx! {};
        };
        adapter.render_topbar_slot(snap, host_ops)
    }

    /// Render the active adapter's `z-[26]` overlay slot (empty when no adapter is enabled).
    pub fn render_overlay_slot(&self, snap: &DisplayContextSnapshot) -> Element {
        let Some(adapter) = self.active_adapter_reactive() else {
            return rsx! {};
        };
        adapter.render_overlay_slot(snap)
    }

    /// Render the active adapter's per-pane header controls (empty when none or Flag OFF).
    pub fn render_pane_badge_slot(
        &self,
        tab_id: &str,
        pane_id: &str,
        host_ops: &DisplayHostOps,
    ) -> Element {
        let Some(adapter) = self.active_adapter_reactive() else {
            return rsx! {};
        };
        adapter.render_pane_badge_slot(tab_id, pane_id, host_ops)
    }

    /// Render the active adapter's elevated modal header bar.
    pub fn render_elevated_header_slot(
        &self,
        tab_id: &str,
        pane_id: &str,
        host_ops: &DisplayHostOps,
    ) -> Element {
        let Some(adapter) = self.active_adapter_reactive() else {
            return rsx! {};
        };
        adapter.render_elevated_header_slot(tab_id, pane_id, host_ops)
    }
}

/// Capture which pane's composer currently holds focus before entering `ShieldedAllowList`, then
/// blur it cleanly so `Enter`, `Space`, and `Ctrl+V` cannot leak into a background chat.
#[cfg(target_arch = "wasm32")]
pub fn capture_and_blur_pre_shield_focus() {
    use wasm_bindgen::JsCast;
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
    let Some(active) = doc.active_element() else { return };
    let is_composer = matches!(active.tag_name().as_str(), "TEXTAREA" | "INPUT");
    if is_composer {
        if let Some(pane) = active.closest("[data-pane]").ok().flatten() {
            if let Some(pid) = pane.get_attribute("data-pane") {
                PRE_SHIELD_FOCUS_PANE.with(|c| *c.borrow_mut() = Some(pid));
            }
        }
        if let Some(h) = active.dyn_ref::<web_sys::HtmlElement>() {
            let _ = h.blur();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn capture_and_blur_pre_shield_focus() {}

/// Focus the workspace container (used when returning from `ElevatedModal` via `Back to overview`).
#[cfg(target_arch = "wasm32")]
pub fn focus_workspace_container() {
    use wasm_bindgen::JsCast;
    if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
        if let Some(el) = doc
            .query_selector(".tab-layer[data-tab-open='yes'] .pane-area, .chat-page")
            .ok()
            .flatten()
            .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
        {
            let _ = el.focus();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn focus_workspace_container() {}

/// Deterministic focus landing on Flag-OFF teardown: restore focus ONLY to the exact composer
/// that held focus prior to entering shielded mode (if that pane still exists), otherwise focus
/// the workspace container.
#[cfg(target_arch = "wasm32")]
fn restore_pre_shield_focus_or_workspace() {
    use wasm_bindgen::JsCast;
    let saved = PRE_SHIELD_FOCUS_PANE.with(|c| c.borrow_mut().take());
    if let Some(pid) = saved {
        if let Some(el) = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.query_selector(&format!("[data-pane='{pid}'] textarea")).ok().flatten())
            .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
        {
            let _ = el.focus();
            return;
        }
    }
    focus_workspace_container();
}

#[cfg(not(target_arch = "wasm32"))]
fn restore_pre_shield_focus_or_workspace() {}

/// Core-applied universal HTML `inert` allow-list on a `.pane-slot` when `TileMode::ShieldedCanvas`
/// is active (strictly zero CSS `pointer-events: none`, zero `!important`).
///
/// - Marks EVERY direct child of `.pane` EXCEPT the ancestor chain of `.thread` as `inert`.
/// - Inside `.thread`, marks `.thread-body` AND every non-scroll sibling control (`.to-latest`,
///   `.gate`, `.permission-card`, banners, etc.) as `inert`, leaving ONLY the `.thread` overflow
///   container wheel-scrollable while shielding every inner link, button, input, and `Tab` stop.
#[cfg(target_arch = "wasm32")]
pub fn sync_tile_inert(slot: &web_sys::Element, shielded: bool) {
    use wasm_bindgen::JsCast;

    if !shielded {
        if let Ok(nodes) = slot.query_selector_all("[data-display-inert='1']") {
            for i in 0..nodes.length() {
                if let Some(el) = nodes.item(i).and_then(|n| n.dyn_into::<web_sys::Element>().ok()) {
                    let _ = el.remove_attribute("inert");
                    let _ = el.remove_attribute("data-display-inert");
                }
            }
        }
        if let Ok(nodes) = slot.query_selector_all("[data-display-orig-ti]") {
            for i in 0..nodes.length() {
                if let Some(el) = nodes.item(i).and_then(|n| n.dyn_into::<web_sys::Element>().ok()) {
                    let orig = el.get_attribute("data-display-orig-ti").unwrap_or_default();
                    if orig.is_empty() {
                        let _ = el.remove_attribute("tabindex");
                    } else {
                        let _ = el.set_attribute("tabindex", &orig);
                    }
                    let _ = el.remove_attribute("data-display-orig-ti");
                }
            }
        }
        return;
    }

    let pane = slot
        .query_selector(":scope .pane")
        .ok()
        .flatten()
        .unwrap_or_else(|| slot.clone());

    if let Some(th) = pane.query_selector(".thread").ok().flatten() {
        // Walk from `.thread` up to `.pane`, marking every sibling at every nesting level `inert`.
        let mut cur = th.clone();
        while let Some(parent) = cur.parent_element() {
            let mut sib = parent.first_element_child();
            while let Some(s) = sib {
                sib = s.next_element_sibling();
                if s != cur {
                    let _ = s.set_attribute("inert", "");
                    let _ = s.set_attribute("data-display-inert", "1");
                }
            }
            if parent == pane {
                break;
            }
            cur = parent;
        }
        // Prevent Chromium KeyboardFocusableScrollers from landing `Tab` on `.thread`.
        if !th.has_attribute("data-display-orig-ti") {
            let orig = th.get_attribute("tabindex").unwrap_or_default();
            let _ = th.set_attribute("data-display-orig-ti", &orig);
        }
        let _ = th.set_attribute("tabindex", "-1");
        // Mark EVERY direct child inside `.thread` (including `.thread-body` and all non-scroll
        // siblings) `inert`, leaving `.thread` itself wheel-scrollable.
        let mut child = th.first_element_child();
        while let Some(ch) = child {
            child = ch.next_element_sibling();
            let _ = ch.set_attribute("inert", "");
            let _ = ch.set_attribute("data-display-inert", "1");
        }
    } else {
        // Non-chat panes (empty pane, AgentRoster, FeatureView, Git, Code, Browser, etc.):
        // shield EVERY direct child of `.pane`.
        let mut child = pane.first_element_child();
        while let Some(ch) = child {
            child = ch.next_element_sibling();
            let _ = ch.set_attribute("inert", "");
            let _ = ch.set_attribute("data-display-inert", "1");
        }
    }

    // If keyboard focus was inside this now-shielded tile, capture & blur cleanly.
    if let Some(active_el) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.active_element()) {
        if slot.contains(Some(active_el.unchecked_ref())) {
            capture_and_blur_pre_shield_focus();
            if let Some(h) = active_el.dyn_ref::<web_sys::HtmlElement>() {
                let _ = h.blur();
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn sync_tile_inert(_slot: &web_sys::Element, _shielded: bool) {}

/// Synchronize `inert` across all `.pane-slot` children of `.pane-area`.
///
/// - When `data-display-elevated="<pid>"` is set on `.pane-area`, EVERY other `.pane-slot`
///   (both background docked panes AND every `.float-slot`) is marked `inert` so keyboard `Tab`
///   walks can never reach hidden background composers behind the dimmed backdrop.
/// - When no tile is elevated, slot-level background `inert` is immediately removed from every
///   slot and `.float-slot`, and inner shielding applies ONLY to tiles carrying
///   `data-display-shielded="yes"`.
#[cfg(target_arch = "wasm32")]
pub fn sync_area_tile_inerts(area: &web_sys::Element) {
    use wasm_bindgen::JsCast;
    let elevated = area.get_attribute("data-display-elevated").filter(|s| !s.is_empty());
    let active_el = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.active_element());

    if let Ok(slots) = area.query_selector_all(":scope > .pane-slot, .display-stage > .pane-slot") {
        for i in 0..slots.length() {
            let Some(el) = slots.item(i).and_then(|n| n.dyn_into::<web_sys::Element>().ok()) else {
                continue;
            };
            let pid = el.get_attribute("data-pane-slot").unwrap_or_default();
            if let Some(ref elev_pid) = elevated {
                if &pid == elev_pid {
                    if el.get_attribute("data-display-inert").as_deref() == Some("1") {
                        let _ = el.remove_attribute("inert");
                        let _ = el.remove_attribute("data-display-inert");
                    }
                    sync_tile_inert(&el, false);
                } else {
                    let _ = el.set_attribute("inert", "");
                    let _ = el.set_attribute("data-display-inert", "1");
                    if let Some(ref ae) = active_el {
                        if el.contains(Some(ae.unchecked_ref())) {
                            if let Some(h) = ae.dyn_ref::<web_sys::HtmlElement>() {
                                let _ = h.blur();
                            }
                        }
                    }
                }
            } else {
                if el.get_attribute("data-display-inert").as_deref() == Some("1") {
                    let _ = el.remove_attribute("inert");
                    let _ = el.remove_attribute("data-display-inert");
                }
                let shielded = el.get_attribute("data-display-shielded").as_deref() == Some("yes");
                sync_tile_inert(&el, shielded);
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn sync_area_tile_inerts(_area: &web_sys::Element) {}

/// Strip all core-applied `data-display-inert` attributes across the document on Flag-OFF teardown.
#[cfg(target_arch = "wasm32")]
fn clear_all_display_inerts_in_document() {
    use wasm_bindgen::JsCast;
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
    if let Ok(nodes) = doc.query_selector_all("[data-display-inert='1']") {
        for i in 0..nodes.length() {
            if let Some(el) = nodes.item(i).and_then(|n| n.dyn_into::<web_sys::Element>().ok()) {
                let _ = el.remove_attribute("inert");
                let _ = el.remove_attribute("data-display-inert");
            }
        }
    }
    if let Ok(nodes) = doc.query_selector_all("[data-display-orig-ti]") {
        for i in 0..nodes.length() {
            if let Some(el) = nodes.item(i).and_then(|n| n.dyn_into::<web_sys::Element>().ok()) {
                let orig = el.get_attribute("data-display-orig-ti").unwrap_or_default();
                if orig.is_empty() {
                    let _ = el.remove_attribute("tabindex");
                } else {
                    let _ = el.set_attribute("tabindex", &orig);
                }
                let _ = el.remove_attribute("data-display-orig-ti");
            }
        }
    }
    if let Ok(nodes) = doc.query_selector_all("[data-display-scope-attr]") {
        for i in 0..nodes.length() {
            if let Some(el) = nodes.item(i).and_then(|n| n.dyn_into::<web_sys::Element>().ok()) {
                if let Some(attr) = el.get_attribute("data-display-scope-attr") {
                    if !attr.is_empty() {
                        let _ = el.remove_attribute(&attr);
                    }
                }
                let _ = el.remove_attribute("data-display-scope-attr");
            }
        }
    }
    if let Ok(nodes) = doc.query_selector_all("[data-display-text-attr]") {
        for i in 0..nodes.length() {
            if let Some(el) = nodes.item(i).and_then(|n| n.dyn_into::<web_sys::Element>().ok()) {
                if let Some(attr) = el.get_attribute("data-display-text-attr") {
                    if !attr.is_empty() {
                        let _ = el.remove_attribute(&attr);
                    }
                }
                let _ = el.remove_attribute("data-display-text-attr");
            }
        }
    }
}

/// Synchronize a prototype CSS scoping attribute (e.g. `data-proto-<flag>`) on a host container
/// element so core markup never hardcodes any prototype attribute name.
#[cfg(target_arch = "wasm32")]
pub fn sync_element_scope_attr(el: &web_sys::Element, scope_attr: Option<&str>) {
    let prev = el.get_attribute("data-display-scope-attr");
    if prev.as_deref() != scope_attr {
        if let Some(old) = prev.filter(|s| !s.is_empty()) {
            let _ = el.remove_attribute(&old);
        }
        match scope_attr {
            Some(next) if !next.is_empty() => {
                let _ = el.set_attribute(next, "yes");
                let _ = el.set_attribute("data-display-scope-attr", next);
            }
            _ => {
                let _ = el.remove_attribute("data-display-scope-attr");
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn sync_element_scope_attr(_el: &web_sys::Element, _scope_attr: Option<&str>) {}

/// Synchronize an adapter-named text-scale attribute on a `.pane` element without hardcoding any
/// prototype-specific attribute name in core markup.
#[cfg(target_arch = "wasm32")]
pub fn sync_element_text_scale_attr(
    el: &web_sys::Element,
    attr_name: Option<&str>,
    value: Option<u16>,
) {
    let prev = el.get_attribute("data-display-text-attr");
    match (attr_name.filter(|s| !s.is_empty()), value) {
        (Some(name), Some(val)) => {
            if let Some(old) = prev.as_deref().filter(|o| !o.is_empty() && *o != name) {
                let _ = el.remove_attribute(old);
            }
            let val_str = val.to_string();
            if el.get_attribute(name).as_deref() != Some(val_str.as_str()) {
                let _ = el.set_attribute(name, &val_str);
            }
            if prev.as_deref() != Some(name) {
                let _ = el.set_attribute("data-display-text-attr", name);
            }
        }
        _ => {
            if let Some(old) = prev.filter(|s| !s.is_empty()) {
                let _ = el.remove_attribute(&old);
            }
            let _ = el.remove_attribute("data-display-text-attr");
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn sync_element_text_scale_attr(
    _el: &web_sys::Element,
    _attr_name: Option<&str>,
    _value: Option<u16>,
) {
}

#[cfg(not(target_arch = "wasm32"))]
fn clear_all_display_inerts_in_document() {}

/// Clear all armed click-swallow flags immediately across the document (5th cleanup path: teardown).
#[cfg(target_arch = "wasm32")]
pub fn clear_all_swallow_clicks() {
    use wasm_bindgen::JsCast;
    SWALLOW_GEN.with(|g| g.set(g.get().wrapping_add(1)));
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
    if let Ok(nodes) = doc.query_selector_all("[data-display-swallow-click]") {
        for i in 0..nodes.length() {
            if let Some(el) = nodes.item(i).and_then(|n| n.dyn_into::<web_sys::Element>().ok()) {
                let _ = el.remove_attribute("data-display-swallow-click");
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn clear_all_swallow_clicks() {
    SWALLOW_GEN.with(|g| g.set(g.get().wrapping_add(1)));
}

/// Arm the one-shot click-swallow guard on `slot` with 5-path cleanup:
/// `pointerup`, `pointercancel`, `window` blur, `250 ms` timer, and `on_flag_disabled()` teardown.
#[cfg(target_arch = "wasm32")]
pub fn arm_click_swallow_guard(slot: &web_sys::Element) {
    use wasm_bindgen::{JsCast, closure::Closure};

    let _ = slot.set_attribute("data-display-swallow-click", "1");
    let seq = SWALLOW_GEN.with(|g| {
        let next = g.get().wrapping_add(1);
        g.set(next);
        next
    });

    // 4th cleanup path: 250 ms safety timer in case pointerup/blur was missed.
    wasm_bindgen_futures::spawn_local(async move {
        crate::clock::sleep_ms(250).await;
        if SWALLOW_GEN.with(Cell::get) == seq {
            clear_all_swallow_clicks();
        }
    });

    let already = SWALLOW_CLEANER_INSTALLED.with(|c| {
        let prev = c.get();
        c.set(true);
        prev
    });
    if already {
        return;
    }
    let Some(win) = web_sys::window() else { return };
    let cap = web_sys::AddEventListenerOptions::new();
    cap.set_capture(true);
    let schedule_clear = || {
        wasm_bindgen_futures::spawn_local(async move {
            crate::clock::sleep_ms(0).await;
            clear_all_swallow_clicks();
        });
    };
    let cb_up = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| schedule_clear());
    let _ = win.add_event_listener_with_callback_and_add_event_listener_options(
        "pointerup",
        cb_up.as_ref().unchecked_ref(),
        &cap,
    );
    let _ = win.add_event_listener_with_callback_and_add_event_listener_options(
        "pointercancel",
        cb_up.as_ref().unchecked_ref(),
        &cap,
    );
    let _ = win.add_event_listener_with_callback_and_add_event_listener_options(
        "blur",
        cb_up.as_ref().unchecked_ref(),
        &cap,
    );
    cb_up.forget();
}

#[cfg(not(target_arch = "wasm32"))]
pub fn arm_click_swallow_guard(_slot: &web_sys::Element) {}

/// Smoothly pan a tab's `.pane-area` scroll container so `pane_id` is cleanly visible.
#[cfg(target_arch = "wasm32")]
pub fn scroll_pane_into_view(tab_id: &str, pane_id: &str) {
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
    let area_sel = format!(".tab-layer[data-tab='{tab_id}'] .pane-area");
    let slot_sel = format!(".tab-layer[data-tab='{tab_id}'] .pane-slot[data-pane-slot='{pane_id}']");
    let (Some(area), Some(slot)) = (
        doc.query_selector(&area_sel).ok().flatten(),
        doc.query_selector(&slot_sel).ok().flatten(),
    ) else {
        return;
    };
    let ar = area.get_bounding_client_rect();
    let sr = slot.get_bounding_client_rect();
    let pad = 12.0;
    let mut sl = area.scroll_left() as f64;
    let mut st = area.scroll_top() as f64;
    if sr.right() > ar.right() - pad {
        sl += sr.right() - (ar.right() - pad);
    } else if sr.left() < ar.left() + pad {
        sl -= (ar.left() + pad) - sr.left();
    }
    if sr.bottom() > ar.bottom() - pad {
        st += sr.bottom() - (ar.bottom() - pad);
    } else if sr.top() < ar.top() + pad {
        st -= (ar.top() + pad) - sr.top();
    }
    area.set_scroll_left(sl.max(0.0).round() as i32);
    area.set_scroll_top(st.max(0.0).round() as i32);
}

#[cfg(not(target_arch = "wasm32"))]
pub fn scroll_pane_into_view(_tab_id: &str, _pane_id: &str) {}

/// MutationObserver on `.pane-area` keeping newly mounted children inside shielded tiles `inert`.
#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub struct DisplayShieldObserver {
    observer: Option<web_sys::MutationObserver>,
    _cb: Option<wasm_bindgen::closure::Closure<dyn FnMut(js_sys::Array, web_sys::MutationObserver)>>,
}

#[cfg(target_arch = "wasm32")]
impl DisplayShieldObserver {
    pub fn set_active(&mut self, area: Option<&web_sys::Element>, active: bool) {
        if !active {
            if let Some(obs) = self.observer.take() {
                obs.disconnect();
            }
            self._cb = None;
            return;
        }
        let Some(area_el) = area else { return };
        if self.observer.is_some() {
            return;
        }
        use wasm_bindgen::{JsCast, closure::Closure};
        let a = area_el.clone();
        let cb = Closure::<dyn FnMut(js_sys::Array, web_sys::MutationObserver)>::new(move |_, _| {
            sync_area_tile_inerts(&a);
        });
        if let Ok(obs) = web_sys::MutationObserver::new(cb.as_ref().unchecked_ref()) {
            let init = web_sys::MutationObserverInit::new();
            init.set_child_list(true);
            init.set_subtree(true);
            let _ = obs.observe_with_options(area_el, &init);
            self.observer = Some(obs);
            self._cb = Some(cb);
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for DisplayShieldObserver {
    fn drop(&mut self) {
        if let Some(obs) = self.observer.take() {
            obs.disconnect();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub struct DisplayShieldObserver;

#[cfg(not(target_arch = "wasm32"))]
impl DisplayShieldObserver {
    pub fn set_active(&mut self, _area: Option<&web_sys::Element>, _active: bool) {}
}

/// RAII drop guard for capture-phase listeners attached to a `.pane-slot` while a display adapter
/// is active. Unregisters all 4 listeners cleanly on Flag-OFF, pane close, or drop (zero `.forget()`).
#[cfg(target_arch = "wasm32")]
struct SlotListenerEntry {
    el: web_sys::Element,
    pd: wasm_bindgen::closure::Closure<dyn FnMut(web_sys::PointerEvent)>,
    md: wasm_bindgen::closure::Closure<dyn FnMut(web_sys::MouseEvent)>,
    ck: wasm_bindgen::closure::Closure<dyn FnMut(web_sys::MouseEvent)>,
    kd: wasm_bindgen::closure::Closure<dyn FnMut(web_sys::KeyboardEvent)>,
}

#[cfg(target_arch = "wasm32")]
impl Drop for SlotListenerEntry {
    fn drop(&mut self) {
        use wasm_bindgen::JsCast;
        let _ = self.el.remove_event_listener_with_callback_and_bool(
            "pointerdown",
            self.pd.as_ref().unchecked_ref(),
            true,
        );
        let _ = self.el.remove_event_listener_with_callback_and_bool(
            "mousedown",
            self.md.as_ref().unchecked_ref(),
            true,
        );
        let _ = self.el.remove_event_listener_with_callback_and_bool(
            "click",
            self.ck.as_ref().unchecked_ref(),
            true,
        );
        let _ = self.el.remove_event_listener_with_callback_and_bool(
            "keydown",
            self.kd.as_ref().unchecked_ref(),
            true,
        );
        let _ = self.el.remove_attribute("data-display-listeners");
    }
}

/// Manages `.pane-slot` capture listeners for one `.pane-area`, attaching ONLY while a display
/// adapter is active and removing everything on Flag-OFF or unmount.
#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub struct SlotDisplayListenersGuard {
    entries: HashMap<String, SlotListenerEntry>,
}

#[cfg(target_arch = "wasm32")]
impl SlotDisplayListenersGuard {
    pub fn sync(
        &mut self,
        area: Option<&web_sys::Element>,
        tab_id: &str,
        host: &DisplayMountHost,
        host_ops: &DisplayHostOps,
        active: bool,
    ) {
        if !active {
            self.entries.clear();
            return;
        }
        let Some(area_el) = area else {
            self.entries.clear();
            return;
        };
        use wasm_bindgen::{JsCast, closure::Closure};

        let mut seen: HashSet<String> = HashSet::new();
        let Ok(slots) = area_el.query_selector_all(":scope > .pane-slot") else {
            return;
        };
        let Some(rt) = dioxus::prelude::dioxus_core::Runtime::try_current() else {
            return;
        };
        for i in 0..slots.length() {
            let Some(el) = slots.item(i).and_then(|n| n.dyn_into::<web_sys::Element>().ok()) else {
                continue;
            };
            let Some(pane_id) = el.get_attribute("data-pane-slot") else {
                continue;
            };
            seen.insert(pane_id.clone());
            if let Some(existing) = self.entries.get(&pane_id) {
                if existing.el == el {
                    continue;
                }
            }
            let _ = el.set_attribute("data-display-listeners", "1");
            let cap = web_sys::AddEventListenerOptions::new();
            cap.set_capture(true);

            let el_pd = el.clone();
            let tid_pd = tab_id.to_owned();
            let pid_pd = pane_id.clone();
            let host_pd = host.clone();
            let ops_pd = host_ops.clone();
            let rt_pd = rt.clone();
            let pd = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |ev: web_sys::PointerEvent| {
                if el_pd.get_attribute("data-display-shielded").as_deref() != Some("yes") {
                    return;
                }
                ev.prevent_default();
                ev.stop_propagation();
                if ev.button() != 0 {
                    return;
                }
                let _rt_guard = dioxus::prelude::dioxus_core::RuntimeGuard::new(rt_pd.clone());
                if let Some(adapter) = host_pd.active_adapter() {
                    arm_click_swallow_guard(&el_pd);
                    let _ = adapter.handle_tile_click(&tid_pd, &pid_pd, &ops_pd);
                }
            });
            let _ = el.add_event_listener_with_callback_and_add_event_listener_options(
                "pointerdown",
                pd.as_ref().unchecked_ref(),
                &cap,
            );

            let el_md = el.clone();
            let md = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |ev: web_sys::MouseEvent| {
                if el_md.get_attribute("data-display-shielded").as_deref() == Some("yes") {
                    ev.prevent_default();
                    ev.stop_propagation();
                }
            });
            let _ = el.add_event_listener_with_callback_and_add_event_listener_options(
                "mousedown",
                md.as_ref().unchecked_ref(),
                &cap,
            );

            let el_ck = el.clone();
            let ck = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |ev: web_sys::MouseEvent| {
                if el_ck.get_attribute("data-display-shielded").as_deref() == Some("yes") {
                    ev.prevent_default();
                    ev.stop_propagation();
                    return;
                }
                if el_ck.has_attribute("data-display-swallow-click") {
                    let _ = el_ck.remove_attribute("data-display-swallow-click");
                    ev.prevent_default();
                    ev.stop_propagation();
                }
            });
            let _ = el.add_event_listener_with_callback_and_add_event_listener_options(
                "click",
                ck.as_ref().unchecked_ref(),
                &cap,
            );

            let el_kd = el.clone();
            let kd = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |ev: web_sys::KeyboardEvent| {
                if el_kd.get_attribute("data-display-shielded").as_deref() != Some("yes") {
                    return;
                }
                let k = ev.key();
                if k == "Enter" || k == " " {
                    ev.prevent_default();
                    ev.stop_propagation();
                }
            });
            let _ = el.add_event_listener_with_callback_and_add_event_listener_options(
                "keydown",
                kd.as_ref().unchecked_ref(),
                &cap,
            );

            self.entries.insert(pane_id, SlotListenerEntry { el, pd, md, ck, kd });
        }
        self.entries.retain(|pid, _| seen.contains(pid));
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub struct SlotDisplayListenersGuard;

#[cfg(not(target_arch = "wasm32"))]
impl SlotDisplayListenersGuard {
    pub fn sync(
        &mut self,
        _area: Option<&web_sys::Element>,
        _tab_id: &str,
        _host: &DisplayMountHost,
        _host_ops: &DisplayHostOps,
        _active: bool,
    ) {}
}

/// RAII drop guard for `.display-shield-hit` overlay listeners (zero `.forget()` leaks).
#[cfg(target_arch = "wasm32")]
struct ShieldHitEntry {
    el: web_sys::Element,
    pd: wasm_bindgen::closure::Closure<dyn FnMut(web_sys::PointerEvent)>,
    mouse: wasm_bindgen::closure::Closure<dyn FnMut(web_sys::MouseEvent)>,
    wheel: wasm_bindgen::closure::Closure<dyn FnMut(web_sys::WheelEvent)>,
}

#[cfg(target_arch = "wasm32")]
impl Drop for ShieldHitEntry {
    fn drop(&mut self) {
        use wasm_bindgen::JsCast;
        let _ = self.el.remove_event_listener_with_callback("pointerdown", self.pd.as_ref().unchecked_ref());
        let _ = self.el.remove_event_listener_with_callback("mousedown", self.mouse.as_ref().unchecked_ref());
        let _ = self.el.remove_event_listener_with_callback("click", self.mouse.as_ref().unchecked_ref());
        let _ = self.el.remove_event_listener_with_callback("wheel", self.wheel.as_ref().unchecked_ref());
        let _ = self.el.remove_attribute("data-display-hit-bound");
    }
}

/// Manages `.display-shield-hit` listeners across all shielded tiles in a `.pane-area`, cleaning
/// up immediately when leaving overview, toggling Flag-OFF, or unmounting.
#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub struct ShieldHitListenersGuard {
    entries: HashMap<String, ShieldHitEntry>,
}

#[cfg(target_arch = "wasm32")]
impl ShieldHitListenersGuard {
    pub fn sync(
        &mut self,
        area: Option<&web_sys::Element>,
        tab_id: &str,
        host: &DisplayMountHost,
        host_ops: &DisplayHostOps,
        active: bool,
    ) {
        if !active {
            self.entries.clear();
            return;
        }
        let Some(area_el) = area else {
            self.entries.clear();
            return;
        };
        use wasm_bindgen::{JsCast, closure::Closure};

        let mut seen: HashSet<String> = HashSet::new();
        let Ok(hits) = area_el.query_selector_all(":scope > .pane-slot > .display-shield-hit") else {
            return;
        };
        let Some(rt) = dioxus::prelude::dioxus_core::Runtime::try_current() else {
            return;
        };
        for i in 0..hits.length() {
            let Some(el) = hits.item(i).and_then(|n| n.dyn_into::<web_sys::Element>().ok()) else {
                continue;
            };
            let Some(pane_id) = el.parent_element().and_then(|p| p.get_attribute("data-pane-slot")) else {
                continue;
            };
            seen.insert(pane_id.clone());
            if let Some(existing) = self.entries.get(&pane_id) {
                if existing.el == el {
                    continue;
                }
            }
            let _ = el.set_attribute("data-display-hit-bound", "1");

            let el_pd = el.clone();
            let tid_pd = tab_id.to_owned();
            let pid_pd = pane_id.clone();
            let host_pd = host.clone();
            let ops_pd = host_ops.clone();
            let rt_pd = rt.clone();
            let pd = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |ev: web_sys::PointerEvent| {
                ev.prevent_default();
                ev.stop_propagation();
                if ev.button() != 0 {
                    return;
                }
                let _rt_guard = dioxus::prelude::dioxus_core::RuntimeGuard::new(rt_pd.clone());
                if let Some(slot) = el_pd.parent_element() {
                    arm_click_swallow_guard(&slot);
                }
                if let Some(adapter) = host_pd.active_adapter() {
                    let _ = adapter.handle_tile_click(&tid_pd, &pid_pd, &ops_pd);
                }
            });
            let _ = el.add_event_listener_with_callback("pointerdown", pd.as_ref().unchecked_ref());

            let mouse = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |ev: web_sys::MouseEvent| {
                ev.prevent_default();
                ev.stop_propagation();
            });
            let _ = el.add_event_listener_with_callback("mousedown", mouse.as_ref().unchecked_ref());
            let _ = el.add_event_listener_with_callback("click", mouse.as_ref().unchecked_ref());

            let wheel_opts = web_sys::AddEventListenerOptions::new();
            wheel_opts.set_passive(false);
            let el_wh = el.clone();
            let wheel = Closure::<dyn FnMut(web_sys::WheelEvent)>::new(move |ev: web_sys::WheelEvent| {
                if ev.ctrl_key() || ev.meta_key() || ev.alt_key() {
                    return;
                }
                let Some(slot) = el_wh.parent_element() else { return };
                let Ok(Some(th)) = slot.query_selector(".thread") else { return };
                if th.scroll_height() <= th.client_height() {
                    return;
                }
                let mult = match ev.delta_mode() {
                    1 => 16.0,
                    2 => (th.client_height() as f64).max(100.0),
                    _ => 1.0,
                };
                let dy = ev.delta_y() * mult;
                if dy.abs() < 0.01 {
                    return;
                }
                let before = th.scroll_top();
                let next = (before as f64 + dy).round() as i32;
                th.set_scroll_top(next);
                if th.scroll_top() != before {
                    ev.prevent_default();
                    ev.stop_propagation();
                }
            });
            let _ = el.add_event_listener_with_callback_and_add_event_listener_options(
                "wheel",
                wheel.as_ref().unchecked_ref(),
                &wheel_opts,
            );

            self.entries.insert(pane_id, ShieldHitEntry { el, pd, mouse, wheel });
        }
        self.entries.retain(|pid, _| seen.contains(pid));
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub struct ShieldHitListenersGuard;

#[cfg(not(target_arch = "wasm32"))]
impl ShieldHitListenersGuard {
    pub fn sync(
        &mut self,
        _area: Option<&web_sys::Element>,
        _tab_id: &str,
        _host: &DisplayMountHost,
        _host_ops: &DisplayHostOps,
        _active: bool,
    ) {}
}

/// Pure defensive FLIP transform math: validates all 8 rect components are finite and positive
/// before computing `(dx, dy, sx, sy)`. Returns `None` if any value is non-finite or zero-sized.
pub fn compute_flip_delta(
    origin: (f64, f64, f64, f64),
    target: (f64, f64, f64, f64),
) -> Option<(f64, f64, f64, f64)> {
    let (fx, fy, fw, fh) = origin;
    let (tx, ty, tw, th) = target;
    let all_finite = [fx, fy, fw, fh, tx, ty, tw, th].into_iter().all(f64::is_finite);
    if !all_finite || fw <= 0.0 || fh <= 0.0 || tw <= 0.0 || th <= 0.0 {
        return None;
    }
    let dx = fx - tx;
    let dy = fy - ty;
    let sx = (fw / tw).clamp(0.15, 1.5);
    let sy = (fh / th).clamp(0.15, 1.5);
    if dx.is_finite() && dy.is_finite() && sx.is_finite() && sy.is_finite() {
        Some((dx, dy, sx, sy))
    } else {
        None
    }
}

/// Whether the user's OS/browser prefers reduced motion (`prefers-reduced-motion: reduce`).
#[cfg(target_arch = "wasm32")]
pub fn prefers_reduced_motion() -> bool {
    use wasm_bindgen::{JsCast, JsValue};
    let Some(win) = web_sys::window() else {
        return false;
    };
    let Ok(mm) = js_sys::Reflect::get(&win, &JsValue::from_str("matchMedia")) else {
        return false;
    };
    let Ok(func) = mm.dyn_into::<js_sys::Function>() else {
        return false;
    };
    let Ok(mql) = func.call1(&win, &JsValue::from_str("(prefers-reduced-motion: reduce)")) else {
        return false;
    };
    js_sys::Reflect::get(&mql, &JsValue::from_str("matches"))
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn prefers_reduced_motion() -> bool {
    false
}

/// Manages smooth FLIP enter and reverse-FLIP exit transitions on the elevated `.pane-slot`,
/// clearing inline `transform` back to `none` in steady-state `1:1 Focus` and honoring
/// `prefers-reduced-motion: reduce` with `0ms` snap.
#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub struct ElevatedFlipAnimator {
    last_state: Option<(String, bool)>,
    anim_gen: Rc<Cell<u64>>,
    active_slot: Option<web_sys::Element>,
    active_listener: Option<wasm_bindgen::closure::Closure<dyn FnMut(web_sys::TransitionEvent)>>,
}

#[cfg(target_arch = "wasm32")]
impl ElevatedFlipAnimator {
    fn clear_listener_and_styles(&mut self) {
        use wasm_bindgen::JsCast;
        if let (Some(slot), Some(cb)) = (self.active_slot.take(), self.active_listener.take()) {
            let _ = slot.remove_event_listener_with_callback(
                "transitionend",
                cb.as_ref().unchecked_ref(),
            );
            if let Some(he) = slot.dyn_ref::<web_sys::HtmlElement>() {
                let st = he.style();
                let _ = st.remove_property("transform");
                let _ = st.remove_property("transform-origin");
                let _ = st.remove_property("transition");
                let _ = st.remove_property("will-change");
            }
        } else if let Some(slot) = self.active_slot.take() {
            if let Some(he) = slot.dyn_ref::<web_sys::HtmlElement>() {
                let st = he.style();
                let _ = st.remove_property("transform");
                let _ = st.remove_property("transform-origin");
                let _ = st.remove_property("transition");
                let _ = st.remove_property("will-change");
            }
        }
    }

    pub fn sync(
        &mut self,
        area: Option<&web_sys::Element>,
        tab_id: &str,
        host: &DisplayMountHost,
        elevated: Option<(&str, (f64, f64, f64, f64), Option<(f64, f64, f64, f64)>, bool)>,
    ) {
        use wasm_bindgen::{JsCast, closure::Closure};

        let next_key = elevated.map(|(pid, _, _, ex)| (pid.to_owned(), ex));
        if next_key == self.last_state {
            return;
        }
        self.last_state = next_key;
        let my_gen = self.anim_gen.get().wrapping_add(1);
        self.anim_gen.set(my_gen);
        self.clear_listener_and_styles();

        let Some((pid, target_rect, origin_rect, exiting)) = elevated else {
            return;
        };
        let Some(area_el) = area else {
            if exiting {
                if let Some(a) = host.active_adapter() {
                    a.finish_elevated_exit(tab_id, pid);
                }
            }
            return;
        };
        let sel = format!(":scope > .pane-slot[data-pane-slot='{pid}'][data-display-elevated='yes']");
        let Some(slot) = area_el.query_selector(&sel).ok().flatten() else {
            if exiting {
                if let Some(a) = host.active_adapter() {
                    a.finish_elevated_exit(tab_id, pid);
                }
            }
            return;
        };
        let Some(he) = slot.dyn_ref::<web_sys::HtmlElement>() else {
            return;
        };

        let delta = origin_rect.and_then(|orig| compute_flip_delta(orig, target_rect));
        if prefers_reduced_motion() || delta.is_none() {
            let st = he.style();
            let _ = st.remove_property("transform");
            let _ = st.remove_property("transform-origin");
            let _ = st.remove_property("transition");
            let _ = st.remove_property("will-change");
            if exiting {
                if let Some(a) = host.active_adapter() {
                    a.finish_elevated_exit(tab_id, pid);
                }
            }
            return;
        }
        let (dx, dy, sx, sy) = delta.unwrap();
        let st = he.style();

        if !exiting {
            // Enter FLIP: start inverted at docked slot rect, animate to identity, then clear transform and will-change.
            let _ = st.set_property("will-change", "transform");
            let _ = st.set_property("transition", "none");
            let _ = st.set_property("transform-origin", "top left");
            let _ = st.set_property(
                "transform",
                &format!("translate3d({dx:.2}px, {dy:.2}px, 0) scale({sx:.5}, {sy:.5})"),
            );
            let _ = slot.get_bounding_client_rect();

            let gen_done = self.anim_gen.clone();
            let slot_done = slot.clone();
            let done_fn = Rc::new(move || {
                if gen_done.get() != my_gen {
                    return;
                }
                if let Some(h) = slot_done.dyn_ref::<web_sys::HtmlElement>() {
                    let s = h.style();
                    let _ = s.remove_property("transform");
                    let _ = s.remove_property("transform-origin");
                    let _ = s.remove_property("transition");
                    let _ = s.remove_property("will-change");
                }
            });

            let slot_te = slot.clone();
            let done_te = done_fn.clone();
            let cb = Closure::<dyn FnMut(web_sys::TransitionEvent)>::new(
                move |ev: web_sys::TransitionEvent| {
                    let matches_self = ev
                        .target()
                        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                        .is_some_and(|el| el == slot_te);
                    if matches_self && ev.property_name() == "transform" {
                        done_te();
                    }
                },
            );
            let _ = slot.add_event_listener_with_callback("transitionend", cb.as_ref().unchecked_ref());
            self.active_slot = Some(slot.clone());
            self.active_listener = Some(cb);

            let slot_raf = slot.clone();
            let gen_raf = self.anim_gen.clone();
            if let Some(win) = web_sys::window() {
                let step = Closure::once_into_js(move || {
                    if gen_raf.get() != my_gen {
                        return;
                    }
                    if let Some(h) = slot_raf.dyn_ref::<web_sys::HtmlElement>() {
                        let s = h.style();
                        let _ = s.remove_property("transition");
                        let _ = s.set_property("transform", "translate3d(0px, 0px, 0) scale(1, 1)");
                    }
                });
                let _ = win.request_animation_frame(step.unchecked_ref());
            }

            let done_timer = done_fn.clone();
            wasm_bindgen_futures::spawn_local(async move {
                crate::clock::sleep_ms(260).await;
                done_timer();
            });
        } else {
            // Reverse FLIP exit: animate back to live docked slot rect, then invoke `finish_elevated_exit`.
            let Some(rt) = dioxus::prelude::dioxus_core::Runtime::try_current() else {
                if let Some(a) = host.active_adapter() {
                    a.finish_elevated_exit(tab_id, pid);
                }
                return;
            };
            let _ = st.set_property("will-change", "transform");
            let _ = st.set_property("transform-origin", "top left");
            let _ = st.set_property("transform", "translate3d(0px, 0px, 0) scale(1, 1)");
            let _ = slot.get_bounding_client_rect();

            let gen_done = self.anim_gen.clone();
            let finished = Rc::new(Cell::new(false));
            let slot_done = slot.clone();
            let host_done = host.clone();
            let tid_done = tab_id.to_owned();
            let pid_done = pid.to_owned();
            let rt_done = rt.clone();
            let finish_fn = Rc::new(move || {
                if gen_done.get() != my_gen || finished.replace(true) {
                    return;
                }
                if let Some(h) = slot_done.dyn_ref::<web_sys::HtmlElement>() {
                    let s = h.style();
                    let _ = s.remove_property("transform");
                    let _ = s.remove_property("transform-origin");
                    let _ = s.remove_property("transition");
                    let _ = s.remove_property("will-change");
                }
                let _rt_guard = dioxus::prelude::dioxus_core::RuntimeGuard::new(rt_done.clone());
                if let Some(a) = host_done.active_adapter() {
                    a.finish_elevated_exit(&tid_done, &pid_done);
                }
            });

            let slot_te = slot.clone();
            let fin_te = finish_fn.clone();
            let cb = Closure::<dyn FnMut(web_sys::TransitionEvent)>::new(
                move |ev: web_sys::TransitionEvent| {
                    let matches_self = ev
                        .target()
                        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                        .is_some_and(|el| el == slot_te);
                    if matches_self && ev.property_name() == "transform" {
                        fin_te();
                    }
                },
            );
            let _ = slot.add_event_listener_with_callback("transitionend", cb.as_ref().unchecked_ref());
            self.active_slot = Some(slot.clone());
            self.active_listener = Some(cb);

            let slot_raf = slot.clone();
            let gen_raf = self.anim_gen.clone();
            if let Some(win) = web_sys::window() {
                let step = Closure::once_into_js(move || {
                    if gen_raf.get() != my_gen {
                        return;
                    }
                    if let Some(h) = slot_raf.dyn_ref::<web_sys::HtmlElement>() {
                        let s = h.style();
                        let _ = s.set_property(
                            "transform",
                            &format!("translate3d({dx:.2}px, {dy:.2}px, 0) scale({sx:.5}, {sy:.5})"),
                        );
                    }
                });
                let _ = win.request_animation_frame(step.unchecked_ref());
            }

            let fin_timer = finish_fn.clone();
            wasm_bindgen_futures::spawn_local(async move {
                crate::clock::sleep_ms(260).await;
                fin_timer();
            });
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for ElevatedFlipAnimator {
    fn drop(&mut self) {
        self.clear_listener_and_styles();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub struct ElevatedFlipAnimator;

#[cfg(not(target_arch = "wasm32"))]
impl ElevatedFlipAnimator {
    pub fn sync(
        &mut self,
        _area: Option<&web_sys::Element>,
        _tab_id: &str,
        _host: &DisplayMountHost,
        _elevated: Option<(&str, (f64, f64, f64, f64), Option<(f64, f64, f64, f64)>, bool)>,
    ) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_off_layout_save_filter_fast_path_compares_directly() {
        let s1 = LayoutSnapshot { active: "t1".into(), tabs: vec![] };
        let s2 = LayoutSnapshot { active: "t2".into(), tabs: vec![] };
        assert!(!DisplayMountHost::should_persist_layout_global(&s1, &s1));
        assert!(DisplayMountHost::should_persist_layout_global(&s1, &s2));
        assert!(!DisplayMountHost::is_any_viewport_scaled_global());
    }

    #[test]
    fn compute_flip_delta_guards_non_finite_and_zero_rects() {
        assert!(compute_flip_delta((0.0, 0.0, 0.0, 100.0), (10.0, 10.0, 400.0, 300.0)).is_none());
        assert!(compute_flip_delta((f64::NAN, 0.0, 200.0, 100.0), (10.0, 10.0, 400.0, 300.0)).is_none());
        assert!(compute_flip_delta((10.0, 10.0, 200.0, 100.0), (10.0, 10.0, 0.0, 300.0)).is_none());
        let (dx, dy, sx, sy) =
            compute_flip_delta((50.0, 60.0, 300.0, 200.0), (100.0, 40.0, 600.0, 400.0)).unwrap();
        assert!((dx - (-50.0)).abs() < 1e-6);
        assert!((dy - 20.0).abs() < 1e-6);
        assert!((sx - 0.5).abs() < 1e-6);
        assert!((sy - 0.5).abs() < 1e-6);
    }
}
