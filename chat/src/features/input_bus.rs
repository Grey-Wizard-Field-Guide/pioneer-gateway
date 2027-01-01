//! Unified capture-phase Shell Input Bus for workspace pointer, click, double-click, and wheel
//! events, sharing the exact ordered arbitration scopes defined in `feature_slots::input_bus`:
//! `ModalElevated -> TextInput -> FloatingPane -> DockedPane -> WorldCanvas`.
//!
//! Strictly feature-agnostic: zero prototype-specific names or imports live here.
//! Registers a single capture-phase listener set on `.pane-area` ONLY while a display adapter is
//! active (zero non-passive wheel listener when OFF, preserving native browser fast-path scroll)
//! and tears down every listener cleanly on Flag-OFF or drop.

#[cfg(target_arch = "wasm32")]
use std::{cell::Cell, rc::Rc};

pub use feature_slots::input_bus::{
    ALT_CLICK_DRAG_GUARD_PX, ARBITRATION_ORDER, InputArbitrationScope, ShellInputDecision,
    SurfaceTargetContext, WHEEL_DELTA_MODE_LINE, WHEEL_DELTA_MODE_PAGE, WHEEL_DELTA_MODE_PIXEL,
    WHEEL_EVENT_CLAMP_PX, arbitrate_alt_click, arbitrate_dblclick, arbitrate_keyboard_scope,
    arbitrate_wheel, arbitrate_wheel_with_mode, classify_target_scope, dominant_wheel_delta,
    normalize_wheel_delta,
};

use super::display_host::{DisplayHostOps, DisplayMountHost};

#[cfg(target_arch = "wasm32")]
fn event_target_element(target: Option<web_sys::EventTarget>) -> Option<web_sys::Element> {
    use wasm_bindgen::JsCast;
    let t = target?;
    t.clone()
        .dyn_into::<web_sys::Element>()
        .ok()
        .or_else(|| t.dyn_into::<web_sys::Node>().ok().and_then(|n| n.parent_element()))
}

#[cfg(target_arch = "wasm32")]
fn inspect_surface_target(
    el: &web_sys::Element,
) -> (SurfaceTargetContext, Option<(web_sys::Element, String)>) {
    let slot = el.closest(".pane-slot[data-pane-slot]").ok().flatten();
    let pane_id = slot.as_ref().and_then(|s| s.get_attribute("data-pane-slot"));
    let in_floating_pane = slot
        .as_ref()
        .is_some_and(|s| s.class_list().contains("float-slot"));
    let in_docked_pane = slot.is_some() && !in_floating_pane;
    let in_elevated_modal = slot
        .as_ref()
        .is_some_and(|s| s.get_attribute("data-display-elevated").as_deref() == Some("yes"));
    let in_modal_or_menu = el
        .closest(
            ".approval-tray, .gate, [role='dialog'], [data-dialog], .menu-box, .open-box, .chat-menu, .settings-overlay, .project-editor",
        )
        .ok()
        .flatten()
        .is_some();
    let in_text_input = matches!(el.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT")
        || el
            .closest("[contenteditable='true']")
            .ok()
            .flatten()
            .is_some();
    let in_pane_header = el.closest(".pane-header").ok().flatten().is_some();
    let in_interactive_header_control = el
        .closest(
            "button, a, input, textarea, select, [contenteditable='true'], .session-title, [data-owns-dblclick='yes'], .display-pane-badge, [data-miniature-approval-gate='yes']",
        )
        .ok()
        .flatten()
        .is_some();
    let in_pane_badge = el
        .closest(".display-pane-badge, [data-miniature-approval-gate='yes']")
        .ok()
        .flatten()
        .is_some();

    // Detect whether target sits inside an inner horizontally scrollable block (e.g., wide <pre>,
    // code block, diff, or table) so Shift+Wheel preserves native horizontal scroll there.
    let mut in_horiz_scrollable = false;
    if !in_pane_header && !in_modal_or_menu {
        if let Some(win) = web_sys::window() {
            let mut cur = Some(el.clone());
            while let Some(node) = cur {
                let cl = node.class_list();
                if cl.contains("thread")
                    || cl.contains("thread-body")
                    || cl.contains("pane")
                    || cl.contains("display-pane-content")
                    || cl.contains("pane-slot")
                    || cl.contains("pane-area")
                {
                    break;
                }
                if node.scroll_width() > node.client_width() + 1 {
                    if let Ok(Some(cs)) = win.get_computed_style(&node) {
                        if let Ok(ox) = cs.get_property_value("overflow-x") {
                            let ox = ox.trim();
                            if ox == "auto" || ox == "scroll" {
                                in_horiz_scrollable = true;
                                break;
                            }
                        }
                    }
                }
                cur = node.parent_element();
            }
        }
    }

    let ctx = SurfaceTargetContext {
        in_modal_or_menu,
        in_elevated_modal,
        in_text_input,
        in_floating_pane,
        in_docked_pane,
        in_pane_header,
        in_interactive_header_control,
        in_pane_badge,
        in_horiz_scrollable,
    };
    let resolved = slot.zip(pane_id);
    (ctx, resolved)
}

#[cfg(target_arch = "wasm32")]
fn slot_rect_in_area(
    area: &web_sys::Element,
    slot: &web_sys::Element,
) -> Option<(f64, f64, f64, f64)> {
    let ar = area.get_bounding_client_rect();
    let sr = slot.get_bounding_client_rect();
    let x = sr.left() - ar.left() + area.scroll_left() as f64;
    let y = sr.top() - ar.top() + area.scroll_top() as f64;
    let w = sr.width();
    let h = sr.height();
    if x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
        Some((x, y, w, h))
    } else {
        None
    }
}

#[cfg(target_arch = "wasm32")]
struct ShellInputBusBinding {
    el: web_sys::Element,
    wheel: wasm_bindgen::closure::Closure<dyn FnMut(web_sys::WheelEvent)>,
    pd: wasm_bindgen::closure::Closure<dyn FnMut(web_sys::PointerEvent)>,
    ck: wasm_bindgen::closure::Closure<dyn FnMut(web_sys::MouseEvent)>,
    dbl: wasm_bindgen::closure::Closure<dyn FnMut(web_sys::MouseEvent)>,
}

#[cfg(target_arch = "wasm32")]
impl Drop for ShellInputBusBinding {
    fn drop(&mut self) {
        use wasm_bindgen::JsCast;
        let _ = self.el.remove_event_listener_with_callback_and_bool(
            "wheel",
            self.wheel.as_ref().unchecked_ref(),
            true,
        );
        let _ = self.el.remove_event_listener_with_callback_and_bool(
            "pointerdown",
            self.pd.as_ref().unchecked_ref(),
            true,
        );
        let _ = self.el.remove_event_listener_with_callback_and_bool(
            "click",
            self.ck.as_ref().unchecked_ref(),
            true,
        );
        let _ = self.el.remove_event_listener_with_callback_and_bool(
            "dblclick",
            self.dbl.as_ref().unchecked_ref(),
            true,
        );
        let _ = self.el.remove_attribute("data-display-input-bus");
    }
}

/// RAII drop guard installing ONE unified capture-phase Shell Input Bus on `.pane-area` while a
/// display adapter is active, handling:
/// - `Alt + Wheel` (dominant-axis delta, rAF-throttled, `Node -> parent_element()` safe, docked & floating panes)
/// - `Alt + Click` (with `>= 5 px` drag guard, `AltGraph` exclusion, docked & floating panes, event consumed)
/// - Open `.pane-header` `dblclick` (protecting interactive controls & `.session-title`, docked & floating panes, event consumed)
/// - Clean pass-through of unhandled events on `WorldCanvas` for future 3D canvas surfaces.
#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub struct ShellInputBusGuard {
    bound: Option<ShellInputBusBinding>,
}

#[cfg(target_arch = "wasm32")]
impl ShellInputBusGuard {
    pub fn set_active(
        &mut self,
        area: Option<&web_sys::Element>,
        tab_id: &str,
        host: &DisplayMountHost,
        host_ops: &DisplayHostOps,
        active: bool,
    ) {
        if !active {
            self.bound = None;
            return;
        }
        let Some(el) = area else {
            self.bound = None;
            return;
        };
        if self.bound.as_ref().is_some_and(|b| b.el == *el) {
            return;
        }
        self.bound = None;

        use wasm_bindgen::{JsCast, closure::Closure};
        let Some(rt) = dioxus::prelude::dioxus_core::Runtime::try_current() else {
            return;
        };
        let _ = el.set_attribute("data-display-input-bus", "1");

        // 1. Capture-phase non-passive `wheel`:
        //    - `Shift + Wheel` -> per-pane Scale (with wide <pre>/code horizontal scroll coexistence)
        //    - `Alt + Wheel` -> per-pane text reflow
        let wheel_opts = web_sys::AddEventListenerOptions::new();
        wheel_opts.set_capture(true);
        wheel_opts.set_passive(false);
        let tid_wh = tab_id.to_owned();
        let host_wh = host.clone();
        let rt_wh = rt.clone();
        let wheel = Closure::<dyn FnMut(web_sys::WheelEvent)>::new(move |ev: web_sys::WheelEvent| {
            // Fast path: skip all DOM inspection during normal non-modifier scrolling.
            if (!ev.shift_key() && !ev.alt_key()) || ev.ctrl_key() || ev.meta_key() {
                return;
            }
            let Some(target) = event_target_element(ev.target()) else {
                return;
            };
            let (ctx, resolved) = inspect_surface_target(&target);
            let decision = arbitrate_wheel_with_mode(
                &ctx,
                ev.ctrl_key(),
                ev.meta_key(),
                ev.alt_key(),
                ev.shift_key(),
                ev.get_modifier_state("AltGraph"),
                ev.delta_x(),
                ev.delta_y(),
                ev.delta_mode(),
            );
            let Some((_, pane_id)) = resolved else {
                return;
            };
            match decision {
                ShellInputDecision::PaneWheelScale { delta } => {
                    let _rt_guard = dioxus::prelude::dioxus_core::RuntimeGuard::new(rt_wh.clone());
                    if let Some(adapter) = host_wh.active_adapter() {
                        if adapter.handle_pane_wheel_scale(&tid_wh, &pane_id, delta) {
                            ev.prevent_default();
                            ev.stop_propagation();
                        }
                    }
                }
                ShellInputDecision::PaneWheelTextScale { delta } => {
                    let _rt_guard = dioxus::prelude::dioxus_core::RuntimeGuard::new(rt_wh.clone());
                    if let Some(adapter) = host_wh.active_adapter() {
                        if adapter.handle_pane_wheel_text_scale(&tid_wh, &pane_id, delta) {
                            ev.prevent_default();
                            ev.stop_propagation();
                        }
                    }
                }
                _ => {}
            }
        });
        let _ = el.add_event_listener_with_callback_and_add_event_listener_options(
            "wheel",
            wheel.as_ref().unchecked_ref(),
            &wheel_opts,
        );

        let cap = web_sys::AddEventListenerOptions::new();
        cap.set_capture(true);

        // 2. Capture-phase `pointerdown` recording drag origin for `Alt + Click` guard.
        let down_pos: Rc<Cell<Option<(f64, f64)>>> = Rc::new(Cell::new(None));
        let dp_pd = down_pos.clone();
        let pd =
            Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |ev: web_sys::PointerEvent| {
                if ev.button() == 0 {
                    dp_pd.set(Some((ev.client_x() as f64, ev.client_y() as f64)));
                } else {
                    dp_pd.set(None);
                }
            });
        let _ = el.add_event_listener_with_callback_and_add_event_listener_options(
            "pointerdown",
            pd.as_ref().unchecked_ref(),
            &cap,
        );

        // 3. Capture-phase `click` for `Alt + Click` 1:1 Focus toggle (docked & floating panes).
        let area_ck = el.clone();
        let tid_ck = tab_id.to_owned();
        let host_ck = host.clone();
        let ops_ck = host_ops.clone();
        let rt_ck = rt.clone();
        let dp_ck = down_pos.clone();
        let ck = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |ev: web_sys::MouseEvent| {
            let drag_dist = dp_ck
                .take()
                .map(|(x0, y0)| (ev.client_x() as f64 - x0).hypot(ev.client_y() as f64 - y0))
                .unwrap_or(0.0);
            // Fast path: skip all DOM inspection during normal non-Alt clicks.
            if !ev.alt_key()
                || ev.ctrl_key()
                || ev.meta_key()
                || ev.shift_key()
                || ev.button() != 0
            {
                return;
            }
            let Some(target) = event_target_element(ev.target()) else {
                return;
            };
            let (ctx, resolved) = inspect_surface_target(&target);
            let decision = arbitrate_alt_click(
                &ctx,
                ev.ctrl_key(),
                ev.meta_key(),
                ev.alt_key(),
                ev.shift_key(),
                ev.get_modifier_state("AltGraph"),
                ev.button(),
                drag_dist,
            );
            if decision != ShellInputDecision::PaneFocusToggle {
                return;
            }
            let Some((slot, pane_id)) = resolved else {
                return;
            };
            let origin = slot_rect_in_area(&area_ck, &slot);
            ev.prevent_default();
            ev.stop_propagation();
            let _rt_guard = dioxus::prelude::dioxus_core::RuntimeGuard::new(rt_ck.clone());
            if let Some(adapter) = host_ck.active_adapter() {
                let _ = adapter.handle_pane_focus_toggle(&tid_ck, &pane_id, origin, &ops_ck);
            }
        });
        let _ = el.add_event_listener_with_callback_and_add_event_listener_options(
            "click",
            ck.as_ref().unchecked_ref(),
            &cap,
        );

        // 4. Capture-phase `dblclick` on open `.pane-header` space (docked & floating panes).
        let area_dbl = el.clone();
        let tid_dbl = tab_id.to_owned();
        let host_dbl = host.clone();
        let ops_dbl = host_ops.clone();
        let rt_dbl = rt.clone();
        let dbl = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |ev: web_sys::MouseEvent| {
            let Some(target) = event_target_element(ev.target()) else {
                return;
            };
            let (ctx, resolved) = inspect_surface_target(&target);
            if arbitrate_dblclick(&ctx) != ShellInputDecision::PaneFocusToggle {
                return;
            }
            let Some((slot, pane_id)) = resolved else {
                return;
            };
            let origin = slot_rect_in_area(&area_dbl, &slot);
            ev.prevent_default();
            ev.stop_propagation();
            if let Some(sel) = web_sys::window().and_then(|w| w.get_selection().ok().flatten()) {
                let _ = sel.remove_all_ranges();
            }
            let _rt_guard = dioxus::prelude::dioxus_core::RuntimeGuard::new(rt_dbl.clone());
            if let Some(adapter) = host_dbl.active_adapter() {
                let _ = adapter.handle_pane_focus_toggle(&tid_dbl, &pane_id, origin, &ops_dbl);
            }
        });
        let _ = el.add_event_listener_with_callback_and_add_event_listener_options(
            "dblclick",
            dbl.as_ref().unchecked_ref(),
            &cap,
        );

        self.bound = Some(ShellInputBusBinding {
            el: el.clone(),
            wheel,
            pd,
            ck,
            dbl,
        });
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub struct ShellInputBusGuard;

#[cfg(not(target_arch = "wasm32"))]
impl ShellInputBusGuard {
    pub fn set_active(
        &mut self,
        _area: Option<&web_sys::Element>,
        _tab_id: &str,
        _host: &DisplayMountHost,
        _host_ops: &DisplayHostOps,
        _active: bool,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_input_bus_reexports_ordered_scopes_and_arbitration() {
        assert_eq!(
            ARBITRATION_ORDER,
            &[
                InputArbitrationScope::ModalElevated,
                InputArbitrationScope::TextInput,
                InputArbitrationScope::FloatingPane,
                InputArbitrationScope::DockedPane,
                InputArbitrationScope::WorldCanvas,
            ]
        );
        let fl = SurfaceTargetContext {
            in_floating_pane: true,
            ..Default::default()
        };
        assert_eq!(
            arbitrate_wheel(&fl, false, false, false, true, false, 120.0, 0.0),
            ShellInputDecision::PaneWheelScale { delta: 120.0 }
        );
        assert_eq!(
            arbitrate_wheel(&fl, false, false, true, false, false, 120.0, 0.0),
            ShellInputDecision::PaneWheelTextScale { delta: 120.0 }
        );
    }
}
