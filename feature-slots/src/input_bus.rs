//! Pure Shell Input Bus arbitration contract shared across keyboard, pointer, and wheel input.
//!
//! Defines the single ordered arbitration hierarchy:
//! `ModalElevated -> TextInput -> FloatingPane -> DockedPane -> WorldCanvas`.
//!
//! Unhandled events targeting `WorldCanvas` pass through untouched so a future 3D canvas layered
//! beneath the HUD panes receives native wheel/pointer/keyboard input cleanly.

use serde::{Deserialize, Serialize};

/// Ordered input arbitration scopes for the unified Shell Input Bus.
///
/// Variant declaration order matches highest-to-lowest precedence:
/// `ModalElevated` > `TextInput` > `FloatingPane` > `DockedPane` > `WorldCanvas`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputArbitrationScope {
    /// Open modal dialog, popover/context menu, approval tray, or elevated 1:1 Focus modal.
    ModalElevated,
    /// Focused or targeted text-entry control (`input`, `textarea`, `select`, `contenteditable`).
    TextInput,
    /// Floating HUD pane above the docked split tree.
    FloatingPane,
    /// Docked split pane inside the workspace grid.
    DockedPane,
    /// Underlying workspace canvas (passes unhandled events through to a future 3D world canvas).
    WorldCanvas,
}

/// Canonical precedence order from highest-priority shell surface to lowest-priority world canvas.
pub const ARBITRATION_ORDER: &[InputArbitrationScope] = &[
    InputArbitrationScope::ModalElevated,
    InputArbitrationScope::TextInput,
    InputArbitrationScope::FloatingPane,
    InputArbitrationScope::DockedPane,
    InputArbitrationScope::WorldCanvas,
];

impl InputArbitrationScope {
    /// Lower numeric rank means higher arbitration priority (`0` = highest).
    pub const fn precedence_rank(self) -> u8 {
        match self {
            Self::ModalElevated => 0,
            Self::TextInput => 1,
            Self::FloatingPane => 2,
            Self::DockedPane => 3,
            Self::WorldCanvas => 4,
        }
    }
}

/// Pure DOM-independent description of the surface under a pointer, click, or wheel target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SurfaceTargetContext {
    /// Target sits inside an approval tray, dialog, popover, or menu overlay.
    pub in_modal_or_menu: bool,
    /// Target sits inside an elevated `1:1 Focus` pane modal.
    pub in_elevated_modal: bool,
    /// Target is a text-entry control (`input`, `textarea`, `select`, `contenteditable`).
    pub in_text_input: bool,
    /// Target sits inside a floating pane slot (`.pane-slot.float-slot`).
    pub in_floating_pane: bool,
    /// Target sits inside a docked pane slot (`.pane-slot` that is not `.float-slot`).
    pub in_docked_pane: bool,
    /// Target sits inside a pane header bar (`.pane-header`).
    pub in_pane_header: bool,
    /// Target sits on an interactive header control (button, link, input, `.session-title`, badge).
    pub in_interactive_header_control: bool,
    /// Target sits on a per-pane header scale badge (`.display-pane-badge`).
    pub in_pane_badge: bool,
    /// Target sits inside an element with genuine horizontal scroll overflow (`scrollWidth > clientWidth + 1`
    /// and computed `overflow-x` of `auto` or `scroll`, e.g., wide `<pre>`, code block, diff, or table).
    pub in_horiz_scrollable: bool,
}

/// Pure routing decision emitted by the unified Shell Input Bus.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ShellInputDecision {
    /// Step per-pane HUD Scale along the dominant wheel axis (`Shift + Wheel`, `< 0` enlarges, `> 0` shrinks).
    PaneWheelScale { delta: f64 },
    /// Step per-pane in-buffer text reflow along the dominant wheel axis (`Alt + Wheel`, `< 0` enlarges, `> 0` shrinks).
    PaneWheelTextScale { delta: f64 },
    /// Toggle `1:1 Focus` on the targeted docked or floating pane (consuming the pointer event).
    PaneFocusToggle,
    /// Unhandled on an inner UI surface; let the browser/surface handle it normally.
    PassThroughToSurface,
    /// Unhandled on the open workspace background; pass through untouched to the underlying canvas.
    PassThroughToWorldCanvas,
}

/// Minimum drag distance (px) that cancels an `Alt + Click` focus gesture.
pub const ALT_CLICK_DRAG_GUARD_PX: f64 = 5.0;
/// DOM `WheelEvent.deltaMode` constant for pixel deltas.
pub const WHEEL_DELTA_MODE_PIXEL: u32 = 0;
/// DOM `WheelEvent.deltaMode` constant for line deltas.
pub const WHEEL_DELTA_MODE_LINE: u32 = 1;
/// DOM `WheelEvent.deltaMode` constant for page deltas.
pub const WHEEL_DELTA_MODE_PAGE: u32 = 2;
/// Pixel equivalent per line delta (3 lines ≈ 100 px, one standard notched mouse click).
pub const WHEEL_LINE_PX: f64 = 33.333_333_333_3;
/// Pixel equivalent per page delta (clamped to one standard wheel click).
pub const WHEEL_PAGE_PX: f64 = 120.0;
/// Maximum normalized pixel magnitude accepted from any single wheel event.
pub const WHEEL_EVENT_CLAMP_PX: f64 = 120.0;

/// Classify a pointer/wheel target into its ordered [`InputArbitrationScope`].
pub const fn classify_target_scope(ctx: &SurfaceTargetContext) -> InputArbitrationScope {
    if ctx.in_modal_or_menu || ctx.in_elevated_modal {
        InputArbitrationScope::ModalElevated
    } else if ctx.in_text_input {
        InputArbitrationScope::TextInput
    } else if ctx.in_floating_pane {
        InputArbitrationScope::FloatingPane
    } else if ctx.in_docked_pane {
        InputArbitrationScope::DockedPane
    } else {
        InputArbitrationScope::WorldCanvas
    }
}

/// Classify a keyboard focus context into the exact same [`InputArbitrationScope`] hierarchy.
pub const fn arbitrate_keyboard_scope(
    modal_open: bool,
    elevated_focus: bool,
    in_text_input: bool,
    focused_in_floating_pane: bool,
    focused_in_docked_pane: bool,
) -> InputArbitrationScope {
    if modal_open || elevated_focus {
        InputArbitrationScope::ModalElevated
    } else if in_text_input {
        InputArbitrationScope::TextInput
    } else if focused_in_floating_pane {
        InputArbitrationScope::FloatingPane
    } else if focused_in_docked_pane {
        InputArbitrationScope::DockedPane
    } else {
        InputArbitrationScope::WorldCanvas
    }
}

/// Choose the dominant finite wheel delta axis (`if dy.abs() >= dx.abs() { dy } else { dx }`),
/// handling Linux/Chromium horizontal-axis translation on `Alt + Wheel`.
pub fn dominant_wheel_delta(dx: f64, dy: f64) -> Option<f64> {
    let sx = if dx.is_finite() { dx } else { 0.0 };
    let sy = if dy.is_finite() { dy } else { 0.0 };
    let dominant = if sy.abs() >= sx.abs() { sy } else { sx };
    (dominant.abs() >= 0.01).then_some(dominant)
}

/// Normalize raw `(dx, dy, delta_mode)` into a finite, clamped pixel delta along the dominant axis.
pub fn normalize_wheel_delta(dx: f64, dy: f64, delta_mode: u32) -> Option<f64> {
    let raw = dominant_wheel_delta(dx, dy)?;
    let mult = match delta_mode {
        WHEEL_DELTA_MODE_LINE => WHEEL_LINE_PX,
        WHEEL_DELTA_MODE_PAGE => WHEEL_PAGE_PX,
        _ => 1.0,
    };
    let px = (raw * mult).clamp(-WHEEL_EVENT_CLAMP_PX, WHEEL_EVENT_CLAMP_PX);
    (px.is_finite() && px.abs() >= 0.01).then_some(px)
}

/// Arbitrate a capture-phase wheel event through the unified Shell Input Bus using pixel `deltaMode`.
#[allow(clippy::too_many_arguments)]
pub fn arbitrate_wheel(
    ctx: &SurfaceTargetContext,
    ctrl: bool,
    meta: bool,
    alt: bool,
    shift: bool,
    alt_graph: bool,
    dx: f64,
    dy: f64,
) -> ShellInputDecision {
    arbitrate_wheel_with_mode(
        ctx,
        ctrl,
        meta,
        alt,
        shift,
        alt_graph,
        dx,
        dy,
        WHEEL_DELTA_MODE_PIXEL,
    )
}

/// Arbitrate a capture-phase wheel event through the unified Shell Input Bus with `deltaMode`
/// normalization.
///
/// - Checks `ctx.in_modal_or_menu` FIRST for all wheel gestures so menus, dialogs, and approval
///   trays are never hijacked.
/// - Bare `Shift + Wheel` (`shift && !ctrl && !meta && !alt && !alt_graph`) scales a hovered
///   docked, floating, or elevated `1:1 Focus` pane (`PaneWheelScale`), EXCEPT when targeting a
///   horizontally scrollable block (`ctx.in_horiz_scrollable && !ctx.in_pane_header`), where
///   native horizontal scroll wins.
/// - Bare `Alt + Wheel` (`alt && !ctrl && !meta && !shift && !alt_graph`) steps in-pane text
///   reflow (`PaneWheelTextScale`) on docked, floating, or elevated `1:1 Focus` panes.
/// - Unhandled wheel events over `WorldCanvas` pass through untouched.
#[allow(clippy::too_many_arguments)]
pub fn arbitrate_wheel_with_mode(
    ctx: &SurfaceTargetContext,
    ctrl: bool,
    meta: bool,
    alt: bool,
    shift: bool,
    alt_graph: bool,
    dx: f64,
    dy: f64,
    delta_mode: u32,
) -> ShellInputDecision {
    let scope = classify_target_scope(ctx);
    if ctx.in_modal_or_menu {
        return ShellInputDecision::PassThroughToSurface;
    }
    if ctrl || meta || alt_graph {
        return if scope == InputArbitrationScope::WorldCanvas {
            ShellInputDecision::PassThroughToWorldCanvas
        } else {
            ShellInputDecision::PassThroughToSurface
        };
    }
    let is_shift_scale = shift && !alt;
    let is_alt_text = alt && !shift;
    if !is_shift_scale && !is_alt_text {
        return if scope == InputArbitrationScope::WorldCanvas {
            ShellInputDecision::PassThroughToWorldCanvas
        } else {
            ShellInputDecision::PassThroughToSurface
        };
    }
    if is_shift_scale && ctx.in_horiz_scrollable && !ctx.in_pane_header {
        return ShellInputDecision::PassThroughToSurface;
    }
    if ctx.in_elevated_modal || ctx.in_floating_pane || ctx.in_docked_pane {
        if let Some(delta) = normalize_wheel_delta(dx, dy, delta_mode) {
            return if is_shift_scale {
                ShellInputDecision::PaneWheelScale { delta }
            } else {
                ShellInputDecision::PaneWheelTextScale { delta }
            };
        }
        return ShellInputDecision::PassThroughToSurface;
    }
    ShellInputDecision::PassThroughToWorldCanvas
}

/// Arbitrate a capture-phase `Alt + Click` event on docked and floating panes.
pub fn arbitrate_alt_click(
    ctx: &SurfaceTargetContext,
    ctrl: bool,
    meta: bool,
    alt: bool,
    shift: bool,
    alt_graph: bool,
    button: i16,
    drag_dist_px: f64,
) -> ShellInputDecision {
    let scope = classify_target_scope(ctx);
    let modifiers_ok = alt && !ctrl && !meta && !shift && !alt_graph && button == 0;
    let drag_ok = drag_dist_px.is_finite() && drag_dist_px < ALT_CLICK_DRAG_GUARD_PX;
    if !modifiers_ok || !drag_ok || ctx.in_modal_or_menu || ctx.in_pane_badge {
        return if scope == InputArbitrationScope::WorldCanvas {
            ShellInputDecision::PassThroughToWorldCanvas
        } else {
            ShellInputDecision::PassThroughToSurface
        };
    }
    if ctx.in_floating_pane || ctx.in_docked_pane || ctx.in_elevated_modal {
        ShellInputDecision::PaneFocusToggle
    } else {
        ShellInputDecision::PassThroughToWorldCanvas
    }
}

/// Arbitrate a capture-phase `dblclick` event on open `.pane-header` space.
pub fn arbitrate_dblclick(ctx: &SurfaceTargetContext) -> ShellInputDecision {
    let scope = classify_target_scope(ctx);
    if !ctx.in_pane_header || ctx.in_interactive_header_control || ctx.in_modal_or_menu {
        return if scope == InputArbitrationScope::WorldCanvas {
            ShellInputDecision::PassThroughToWorldCanvas
        } else {
            ShellInputDecision::PassThroughToSurface
        };
    }
    if ctx.in_floating_pane || ctx.in_docked_pane || ctx.in_elevated_modal {
        ShellInputDecision::PaneFocusToggle
    } else {
        ShellInputDecision::PassThroughToWorldCanvas
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_precedence_order_is_strictly_monotonic() {
        for pair in ARBITRATION_ORDER.windows(2) {
            assert!(pair[0] < pair[1], "{:?} must precede {:?}", pair[0], pair[1]);
            assert!(pair[0].precedence_rank() < pair[1].precedence_rank());
        }
        assert_eq!(ARBITRATION_ORDER.len(), 5);
    }

    #[test]
    fn target_and_keyboard_scope_classification_follow_identical_hierarchy() {
        // Modal/Elevated beats everything else.
        let modal_in_float = SurfaceTargetContext {
            in_modal_or_menu: true,
            in_text_input: true,
            in_floating_pane: true,
            in_docked_pane: true,
            ..Default::default()
        };
        assert_eq!(classify_target_scope(&modal_in_float), InputArbitrationScope::ModalElevated);
        assert_eq!(
            arbitrate_keyboard_scope(true, false, true, true, true),
            InputArbitrationScope::ModalElevated
        );
        assert_eq!(
            arbitrate_keyboard_scope(false, true, true, true, true),
            InputArbitrationScope::ModalElevated
        );

        // TextInput beats FloatingPane and DockedPane.
        let text_in_float = SurfaceTargetContext {
            in_text_input: true,
            in_floating_pane: true,
            ..Default::default()
        };
        assert_eq!(classify_target_scope(&text_in_float), InputArbitrationScope::TextInput);
        assert_eq!(
            arbitrate_keyboard_scope(false, false, true, true, true),
            InputArbitrationScope::TextInput
        );

        // FloatingPane beats DockedPane.
        let fl = SurfaceTargetContext {
            in_floating_pane: true,
            in_docked_pane: true,
            ..Default::default()
        };
        assert_eq!(classify_target_scope(&fl), InputArbitrationScope::FloatingPane);
        assert_eq!(
            arbitrate_keyboard_scope(false, false, false, true, true),
            InputArbitrationScope::FloatingPane
        );

        // DockedPane beats WorldCanvas.
        let dk = SurfaceTargetContext {
            in_docked_pane: true,
            ..Default::default()
        };
        assert_eq!(classify_target_scope(&dk), InputArbitrationScope::DockedPane);
        assert_eq!(
            arbitrate_keyboard_scope(false, false, false, false, true),
            InputArbitrationScope::DockedPane
        );

        // Open background resolves cleanly to WorldCanvas.
        assert_eq!(
            classify_target_scope(&SurfaceTargetContext::default()),
            InputArbitrationScope::WorldCanvas
        );
        assert_eq!(
            arbitrate_keyboard_scope(false, false, false, false, false),
            InputArbitrationScope::WorldCanvas
        );
    }

    #[test]
    fn wheel_arbitration_uses_dominant_axis_retires_ctrl_alt_and_passes_world_canvas() {
        let docked = SurfaceTargetContext { in_docked_pane: true, ..Default::default() };
        let floating = SurfaceTargetContext { in_floating_pane: true, ..Default::default() };
        let float_textarea = SurfaceTargetContext {
            in_floating_pane: true,
            in_text_input: true,
            ..Default::default()
        };
        let elevated = SurfaceTargetContext {
            in_docked_pane: true,
            in_elevated_modal: true,
            ..Default::default()
        };
        let world = SurfaceTargetContext::default();

        // Standard Shift+Wheel (Scale) Y & X axes on docked & floating panes.
        assert_eq!(
            arbitrate_wheel(&docked, false, false, false, true, false, 0.0, 120.0),
            ShellInputDecision::PaneWheelScale { delta: 120.0 }
        );
        assert_eq!(
            arbitrate_wheel(&floating, false, false, false, true, false, 0.0, -120.0),
            ShellInputDecision::PaneWheelScale { delta: -120.0 }
        );
        // Linux/Chromium Shift+Wheel horizontal-axis translation (deltaX != 0, deltaY == 0).
        assert_eq!(
            arbitrate_wheel(&docked, false, false, false, true, false, 100.0, 0.0),
            ShellInputDecision::PaneWheelScale { delta: 100.0 }
        );
        // Wide horizontally scrollable <pre>/code block lets native horizontal scroll win (except on .pane-header).
        let horiz_pre = SurfaceTargetContext {
            in_docked_pane: true,
            in_horiz_scrollable: true,
            ..Default::default()
        };
        assert_eq!(
            arbitrate_wheel(&horiz_pre, false, false, false, true, false, 100.0, 0.0),
            ShellInputDecision::PassThroughToSurface
        );
        let horiz_header = SurfaceTargetContext {
            in_docked_pane: true,
            in_horiz_scrollable: true,
            in_pane_header: true,
            ..Default::default()
        };
        assert_eq!(
            arbitrate_wheel(&horiz_header, false, false, false, true, false, 100.0, 0.0),
            ShellInputDecision::PaneWheelScale { delta: 100.0 }
        );
        // Alt+Wheel steps in-pane text reflow (PaneWheelTextScale) on docked, floating, and elevated panes.
        assert_eq!(
            arbitrate_wheel(&docked, false, false, true, false, false, 0.0, -120.0),
            ShellInputDecision::PaneWheelTextScale { delta: -120.0 }
        );
        assert_eq!(
            arbitrate_wheel(&float_textarea, false, false, true, false, false, -80.0, 10.0),
            ShellInputDecision::PaneWheelTextScale { delta: -80.0 }
        );
        // Retired Ctrl+Alt+Wheel and Shift+Alt+Wheel are NOT handled!
        assert_eq!(
            arbitrate_wheel(&docked, true, false, true, false, false, 0.0, 120.0),
            ShellInputDecision::PassThroughToSurface
        );
        assert_eq!(
            arbitrate_wheel(&docked, false, false, true, true, false, 0.0, 120.0),
            ShellInputDecision::PassThroughToSurface
        );
        // AltGraph is excluded.
        assert_eq!(
            arbitrate_wheel(&docked, false, false, true, false, true, 0.0, 120.0),
            ShellInputDecision::PassThroughToSurface
        );
        // Elevated 1:1 Focus modal accepts both Shift+Wheel (Scale exits focus) and Alt+Wheel (Text reflow stays in focus).
        assert_eq!(
            arbitrate_wheel(&elevated, false, false, false, true, false, 0.0, 120.0),
            ShellInputDecision::PaneWheelScale { delta: 120.0 }
        );
        assert_eq!(
            arbitrate_wheel(&elevated, false, false, true, false, false, 0.0, -120.0),
            ShellInputDecision::PaneWheelTextScale { delta: -120.0 }
        );
        // Menus, dialogs, and approval trays inside an elevated modal are still blocked FIRST.
        let elevated_menu = SurfaceTargetContext {
            in_docked_pane: true,
            in_elevated_modal: true,
            in_modal_or_menu: true,
            ..Default::default()
        };
        assert_eq!(
            arbitrate_wheel(&elevated_menu, false, false, false, true, false, 0.0, 120.0),
            ShellInputDecision::PassThroughToSurface
        );
        assert_eq!(
            arbitrate_wheel(&elevated_menu, false, false, true, false, false, 0.0, 120.0),
            ShellInputDecision::PassThroughToSurface
        );
        // WorldCanvas passes unhandled wheel events straight through.
        assert_eq!(
            arbitrate_wheel(&world, false, false, false, true, false, 0.0, 120.0),
            ShellInputDecision::PassThroughToWorldCanvas
        );
        assert_eq!(
            arbitrate_wheel(&world, false, false, true, false, false, 0.0, 120.0),
            ShellInputDecision::PassThroughToWorldCanvas
        );
        assert_eq!(
            arbitrate_wheel(&world, false, false, false, false, false, 0.0, 120.0),
            ShellInputDecision::PassThroughToWorldCanvas
        );
        // Non-finite deltas are safely sanitized.
        assert_eq!(dominant_wheel_delta(f64::NAN, f64::INFINITY), None);
        assert_eq!(dominant_wheel_delta(f64::NAN, -50.0), Some(-50.0));
    }

    #[test]
    fn wheel_delta_mode_normalization_and_clamping_cover_pixel_line_and_page_modes() {
        let docked = SurfaceTargetContext { in_docked_pane: true, ..Default::default() };

        // High-res trackpad micro-delta stays unamplified in pixel mode.
        assert_eq!(normalize_wheel_delta(0.0, 8.0, WHEEL_DELTA_MODE_PIXEL), Some(8.0));
        // Giant single pixel flick clamps to WHEEL_EVENT_CLAMP_PX.
        assert_eq!(
            normalize_wheel_delta(0.0, 600.0, WHEEL_DELTA_MODE_PIXEL),
            Some(WHEEL_EVENT_CLAMP_PX)
        );
        assert_eq!(
            normalize_wheel_delta(0.0, -450.0, WHEEL_DELTA_MODE_PIXEL),
            Some(-WHEEL_EVENT_CLAMP_PX)
        );
        // Line-mode wheel (3 lines = ~100 px standard notch; large line flick clamps at 120 px).
        let three_lines = normalize_wheel_delta(0.0, 3.0, WHEEL_DELTA_MODE_LINE).unwrap();
        assert!((three_lines - 100.0).abs() < 0.01, "got {three_lines}");
        assert_eq!(
            normalize_wheel_delta(0.0, -10.0, WHEEL_DELTA_MODE_LINE),
            Some(-WHEEL_EVENT_CLAMP_PX)
        );
        // Page-mode wheel clamps cleanly to one standard tick.
        assert_eq!(
            arbitrate_wheel_with_mode(
                &docked,
                false,
                false,
                false,
                true,
                false,
                0.0,
                1.0,
                WHEEL_DELTA_MODE_PAGE
            ),
            ShellInputDecision::PaneWheelScale { delta: WHEEL_EVENT_CLAMP_PX }
        );
        assert_eq!(
            arbitrate_wheel_with_mode(
                &docked,
                false,
                false,
                true,
                false,
                false,
                0.0,
                1.0,
                WHEEL_DELTA_MODE_PAGE
            ),
            ShellInputDecision::PaneWheelTextScale { delta: WHEEL_EVENT_CLAMP_PX }
        );
    }

    #[test]
    fn alt_click_and_header_dblclick_support_docked_and_floating_while_guarding_controls() {
        let docked = SurfaceTargetContext { in_docked_pane: true, ..Default::default() };
        let floating = SurfaceTargetContext { in_floating_pane: true, ..Default::default() };
        let modal = SurfaceTargetContext {
            in_docked_pane: true,
            in_modal_or_menu: true,
            ..Default::default()
        };
        let badge = SurfaceTargetContext {
            in_docked_pane: true,
            in_pane_badge: true,
            ..Default::default()
        };
        let world = SurfaceTargetContext::default();

        assert_eq!(
            arbitrate_alt_click(&docked, false, false, true, false, false, 0, 1.5),
            ShellInputDecision::PaneFocusToggle
        );
        assert_eq!(
            arbitrate_alt_click(&floating, false, false, true, false, false, 0, 0.0),
            ShellInputDecision::PaneFocusToggle
        );
        // >= 5px drag guard cancels Alt+Click.
        assert_eq!(
            arbitrate_alt_click(&docked, false, false, true, false, false, 0, 5.0),
            ShellInputDecision::PassThroughToSurface
        );
        // AltGraph, modals, and pane badge are excluded.
        assert_eq!(
            arbitrate_alt_click(&docked, false, false, true, false, true, 0, 0.0),
            ShellInputDecision::PassThroughToSurface
        );
        assert_eq!(
            arbitrate_alt_click(&modal, false, false, true, false, false, 0, 0.0),
            ShellInputDecision::PassThroughToSurface
        );
        assert_eq!(
            arbitrate_alt_click(&badge, false, false, true, false, false, 0, 0.0),
            ShellInputDecision::PassThroughToSurface
        );
        assert_eq!(
            arbitrate_alt_click(&world, false, false, true, false, false, 0, 0.0),
            ShellInputDecision::PassThroughToWorldCanvas
        );

        // Open header dblclick works on both docked and floating panes, never on interactive controls.
        let float_hdr = SurfaceTargetContext {
            in_floating_pane: true,
            in_pane_header: true,
            ..Default::default()
        };
        let hdr_rename = SurfaceTargetContext {
            in_docked_pane: true,
            in_pane_header: true,
            in_interactive_header_control: true,
            ..Default::default()
        };
        assert_eq!(arbitrate_dblclick(&float_hdr), ShellInputDecision::PaneFocusToggle);
        assert_eq!(arbitrate_dblclick(&hdr_rename), ShellInputDecision::PassThroughToSurface);
        assert_eq!(arbitrate_dblclick(&world), ShellInputDecision::PassThroughToWorldCanvas);
    }
}
