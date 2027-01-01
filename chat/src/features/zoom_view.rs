//! Isolated Workspace Scale & Zoom view adapter (`workspace-zoom`).
//!
//! Two-factor model:
//! - **Scale** (`15%..=200%`, `5%` steps, `Shift + Wheel`): scales a pane like an image or 3D HUD
//!   quad strictly inside its slot with zero workspace roll-off.
//! - **Zoom** (`75%..=150%`, `Alt + Wheel`): reflows text inside the pane without altering outer
//!   `.pane-slot` dimensions.
//! - **Threshold Handoff (`380 × 300 px`)**: panes automatically run in Zoom mode above
//!   `380 × 300 px` and flip to Auto-Scale below `380 × 300 px`.
//!
//! Strictly allow-listed imports ONLY (`feat_zoom`, `feature_slots`, `dioxus`, `display_host`,
//! `keymap`, `safeshare`, `serde_json`). Never touches core UI internals or DOM query APIs directly.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use dioxus::prelude::*;
use feat_zoom::{
    ALLOWED_TEXT_ZOOM_PCTS, FLAG, ModeToggleOutcome, PANE_SCALE_MAX_PCT, PANE_SCALE_MIN_PCT,
    PaneMode, StageGeometry, TabZoomState, ZoomSettings, accumulate_wheel_zoom_step,
    approval_card_answerable_in_place, compute_auto_pcts_at_area,
    compute_per_pane_hud_zoom_with_mode, current_pane_eff_pct, current_pane_text_zoom_pct,
    elevated_focus_rect, fit_all_panes_in_tab, inherit_explicit_100pct_for_new_panes,
    is_valid_text_zoom_pct, layout_differs_beyond_zoom_focus, normalize_pane_scales_on_resize,
    reconcile_all_tabs, reconcile_tab, reset_all_panes_to_100, reset_pane_scale_to_auto,
    reset_pane_text_zoom, set_pane_manual_scale, set_pane_text_zoom, step_pane_scale_pct,
    step_text_zoom_pct, toggle_pane_mode_click,
};

use super::{
    display_host::{
        DisplayContextSnapshot, DisplayHostOps, DisplayModeAdapter, DisplayMountHost,
        LayoutSnapshot, LayoutSummary, TileMode, ViewportPresentation, prefers_reduced_motion,
    },
    keymap::{InputPolicy, KeyBinding, KeyChord, KeyScope},
    roll::api::{post_feature, put_feature},
};

const PROTO_ZOOM_CSS: Asset = asset!("/assets/features/proto-zoom.css");

const FLAG_OFF_NOTE: &str = "Note: Turning this prototype off cancels any active 1:1 Focus, clears all pane Scales and text Zooms, removes the Row 1 Scale & Zoom icon, and returns every tab to standard 100% layout right away without changing your saved splits, drafts, or scroll position.";

/// Collision-free Workspace Scale & Zoom shortcut bindings (per-pane Scale + 1:1 Focus).
/// Verified against `CORE_BINDINGS`: `Alt + -`, `Alt + \`, and `Alt + [ / ]` stay core.
pub const ZOOM_KEY_BINDINGS: &[KeyBinding] = &[
    KeyBinding {
        chord: KeyChord::new(true, false, true, false, "BracketRight"),
        scope: KeyScope::Global,
        command_id: "workspace-zoom.pane-step-in",
        owner_flag: Some(FLAG),
        shadows: None,
        display_keys: "Ctrl Alt ]",
        description: "Workspace Scale: scale focused pane up (+5%, up to 200%)",
        where_shown: "Scale & Zoom popover / Shift+Wheel over pane",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, true, false, "BracketLeft"),
        scope: KeyScope::Global,
        command_id: "workspace-zoom.pane-step-out",
        owner_flag: Some(FLAG),
        shadows: None,
        display_keys: "Ctrl Alt [",
        description: "Workspace Scale: scale focused pane down (−5%, down to 15%)",
        where_shown: "Scale & Zoom popover / Shift+Wheel over pane",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, true, false, "Backslash"),
        scope: KeyScope::Global,
        command_id: "workspace-zoom.pane-reset",
        owner_flag: Some(FLAG),
        shadows: None,
        display_keys: "Ctrl Alt \\",
        description: "Workspace Scale: reset focused pane Scale to automatic threshold",
        where_shown: "Pane Reset Scale button / Scale & Zoom popover",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, true, false, "Enter"),
        scope: KeyScope::Global,
        command_id: "workspace-zoom.toggle-focus",
        owner_flag: Some(FLAG),
        shadows: None,
        display_keys: "Ctrl Alt Enter",
        description: "Workspace Scale: toggle 1:1 Focus (Zoom) on focused pane",
        where_shown: "Double-click pane header or Alt+Click",
    },
    KeyBinding {
        chord: KeyChord::new(true, false, true, false, "NumpadEnter"),
        scope: KeyScope::Global,
        command_id: "workspace-zoom.toggle-focus",
        owner_flag: Some(FLAG),
        shadows: None,
        display_keys: "Ctrl Alt Enter",
        description: "Workspace Scale: toggle 1:1 Focus (Zoom) on focused pane",
        where_shown: "Double-click pane header or Alt+Click",
    },
    KeyBinding {
        chord: KeyChord::new(false, false, false, false, "Escape"),
        scope: KeyScope::WorkspaceElevated,
        command_id: "workspace-zoom.exit-focus",
        owner_flag: Some(FLAG),
        shadows: Some("core.escape"),
        display_keys: "Esc",
        description: "Workspace Scale: exit 1:1 Focus back to Scale slot",
        where_shown: "Back to Scale button",
    },
];

#[derive(Default)]
struct ZoomInner {
    tabs: HashMap<String, TabZoomState>,
    popover_open: bool,
    settings: ZoomSettings,
    settings_loaded: bool,
    settings_loading: bool,
    last_area_px: Option<(f64, f64)>,
}

/// Concrete [`DisplayModeAdapter`] backing `workspace-zoom`.
pub struct ZoomAdapter {
    inner: Rc<RefCell<ZoomInner>>,
    rev: Signal<u64>,
}

/// Construct a new [`ZoomAdapter`] for registration in `chat/src/features/mod.rs`.
pub fn adapter() -> Rc<dyn DisplayModeAdapter> {
    Rc::new(ZoomAdapter {
        inner: Rc::new(RefCell::new(ZoomInner::default())),
        rev: Signal::new(0u64),
    })
}

fn slot_rect_for_pane(
    layout: &LayoutSummary,
    pane_id: &str,
    area: (f64, f64),
    stage: &StageGeometry,
    is_floating: bool,
) -> (f64, f64, f64, f64) {
    let (sx, sy) = if !is_floating && area.0.is_finite() && area.0 > 1.0 && stage.stage_w > 1.0 {
        let sx = stage.stage_w / area.0;
        let sy = if area.1.is_finite() && area.1 > 1.0 && stage.stage_h > 1.0 {
            stage.stage_h / area.1
        } else {
            1.0
        };
        (sx, sy)
    } else {
        (1.0, 1.0)
    };
    if let Some(&(_, rx, ry, rw, rh)) = layout.tile_rects.iter().find(|(id, ..)| id == pane_id) {
        (rx * sx, ry * sy, rw * sx, rh * sy)
    } else {
        (0.0, 0.0, stage.stage_w.max(0.0), stage.stage_h.max(0.0))
    }
}

fn resolve_target_pane_id(layout: &LayoutSummary) -> Option<String> {
    layout
        .pane_ids
        .iter()
        .find(|p| **p == layout.focused_pane)
        .or_else(|| layout.pane_ids.first())
        .cloned()
}

fn tab_is_zoomed(tab: &TabZoomState) -> bool {
    tab.focus_pane.is_some()
        || tab.stage.is_some_and(|s| s.any_scaled || s.pan_x > 0.5 || s.pan_y > 0.5)
        || tab.last_eff_pcts.values().any(|&p| p != 100)
        || !tab.pane_text_zooms.is_empty()
}

fn clear_focus_on_scale_action(entry: &mut TabZoomState) -> bool {
    if entry.focus_pane.is_some() {
        entry.focus_pane = None;
        entry.focus_origin_rect = None;
        entry.focus_exiting = false;
        entry.anim_gen = entry.anim_gen.wrapping_add(1);
        entry.wheel_accum.clear();
        true
    } else {
        false
    }
}

impl ZoomAdapter {
    fn bump(&self) {
        let mut s = self.rev;
        let next = s.peek().wrapping_add(1);
        s.set(next);
        DisplayMountHost::bump_revision_global();
    }

    fn ensure_settings_loaded(&self) {
        let should_fetch = {
            let mut st = self.inner.borrow_mut();
            if st.settings_loaded || st.settings_loading {
                false
            } else {
                st.settings_loading = true;
                true
            }
        };
        if !should_fetch {
            return;
        }
        self.spawn_fetch_settings();
    }

    fn spawn_fetch_settings(&self) {
        let inner = self.inner.clone();
        let mut rev = self.rev;
        spawn(async move {
            let res = post_feature(FLAG, "settings", &serde_json::Value::Null).await;
            {
                let mut st = inner.borrow_mut();
                st.settings_loading = false;
                st.settings_loaded = true;
                if let Ok(v) = res {
                    if let Ok(parsed) = serde_json::from_value::<ZoomSettings>(v["values"].clone()) {
                        st.settings = parsed.normalized();
                        for tab in st.tabs.values_mut() {
                            tab.stage = None;
                        }
                    }
                }
            }
            let next = rev.peek().wrapping_add(1);
            rev.set(next);
            DisplayMountHost::bump_revision_global();
        });
    }

    fn open_focus(
        &self,
        tab_id: &str,
        pane_id: &str,
        origin_rect: Option<(f64, f64, f64, f64)>,
        host_ops: &DisplayHostOps,
    ) {
        {
            let mut st = self.inner.borrow_mut();
            let entry = st.tabs.entry(tab_id.to_owned()).or_default();
            entry.focus_pane = Some(pane_id.to_owned());
            entry.focus_origin_rect = origin_rect;
            entry.focus_exiting = false;
            entry.wheel_accum.remove(pane_id);
            entry.anim_gen = entry.anim_gen.wrapping_add(1);
            st.popover_open = false;
        }
        (host_ops.set_tab_focus)(tab_id, pane_id);
        self.bump();
    }

    fn begin_close_focus(&self, tab_id: &str, immediate: bool, host_ops: &DisplayHostOps) {
        let should_focus_ws = {
            let mut st = self.inner.borrow_mut();
            let Some(entry) = st.tabs.get_mut(tab_id) else {
                return;
            };
            if entry.focus_pane.is_none() {
                return;
            }
            entry.anim_gen = entry.anim_gen.wrapping_add(1);
            entry.wheel_accum.clear();
            if immediate || prefers_reduced_motion() {
                entry.focus_pane = None;
                entry.focus_origin_rect = None;
                entry.focus_exiting = false;
                true
            } else if !entry.focus_exiting {
                entry.focus_exiting = true;
                false
            } else {
                return;
            }
        };
        if should_focus_ws {
            (host_ops.focus_workspace_container)();
        }
        self.bump();
    }

    fn current_zoomed_tab_ids(&self) -> HashSet<String> {
        let st = self.inner.borrow();
        st.tabs
            .iter()
            .filter_map(|(tid, tab)| tab_is_zoomed(tab).then(|| tid.clone()))
            .collect()
    }
}

fn tab_fingerprint(tab: &wire::WorkspaceTab) -> String {
    let mut clone = tab.clone();
    clone.focused.clear();
    serde_json::to_string(&clone).unwrap_or_default()
}

impl DisplayModeAdapter for ZoomAdapter {
    fn flag(&self) -> &'static str {
        FLAG
    }

    fn flag_off_note(&self) -> Option<&'static str> {
        Some(FLAG_OFF_NOTE)
    }

    fn key_bindings(&self) -> &'static [KeyBinding] {
        ZOOM_KEY_BINDINGS
    }

    fn input_policy(&self, tab_id: &str) -> InputPolicy {
        let st = self.inner.borrow();
        let Some(tab) = st.tabs.get(tab_id) else {
            return InputPolicy::Normal;
        };
        if tab.focus_pane.is_some() {
            InputPolicy::ElevatedFocus
        } else {
            InputPolicy::Normal
        }
    }

    fn elevated_pane_id(&self, tab_id: &str) -> Option<String> {
        let st = self.inner.borrow();
        st.tabs.get(tab_id).and_then(|tab| tab.focus_pane.clone())
    }

    fn viewport(
        &self,
        tab_id: &str,
        layout: &LayoutSummary,
        area: (f64, f64),
    ) -> ViewportPresentation {
        let _ = self.rev.read();
        self.ensure_settings_loaded();

        let (
            default_auto_fit,
            keep_all_panes_100pct,
            default_text_zoom_pct,
            focus_pane,
            focus_origin_rect,
            focus_exiting,
            pane_scales,
            pane_text_zooms,
        ) = {
            let mut st = self.inner.borrow_mut();
            let auto_def = st.settings.default_auto_fit();
            let keep_100 = st.settings.keep_all_panes_at_100pct();
            let def_tz = st.settings.text_zoom_pct();
            let entry = st.tabs.entry(tab_id.to_owned()).or_default();
            // Split inheritance in explicit 100% mode: newly split panes inherit 100% Scale.
            inherit_explicit_100pct_for_new_panes(entry, &layout.docked_pane_ids, auto_def);
            (
                auto_def,
                keep_100,
                def_tz,
                entry.focus_pane.clone(),
                entry.focus_origin_rect,
                entry.focus_exiting,
                entry.pane_scales.clone(),
                entry.pane_text_zooms.clone(),
            )
        };

        let live_focus = focus_pane.filter(|pid| layout.pane_ids.iter().any(|p| p == pid));
        let eval = compute_per_pane_hud_zoom_with_mode(
            &layout.docked_pane_ids,
            &layout.leaves,
            &layout.floating_pane_ids,
            layout.squeezed,
            area,
            default_auto_fit,
            keep_all_panes_100pct,
            &pane_scales,
            live_focus.is_some(),
        );
        let area_auto_pcts = compute_auto_pcts_at_area(&layout.leaves, area);

        let mut tile_modes = HashMap::with_capacity(layout.pane_ids.len());
        let mut pane_modes = HashMap::with_capacity(layout.pane_ids.len());
        let mut pane_text_scales = HashMap::with_capacity(layout.pane_ids.len());
        let mut approval_gated_panes = HashSet::new();
        let mut computed_slot_sizes: HashMap<String, (f64, f64)> =
            HashMap::with_capacity(layout.pane_ids.len());
        let focus_rect = elevated_focus_rect(area);

        for (i, pid) in layout.docked_pane_ids.iter().enumerate() {
            let live_slot_rect = slot_rect_for_pane(layout, pid, area, &eval.stage, false);
            let slot_size = eval
                .slot_sizes
                .get(i)
                .copied()
                .filter(|&(w, h)| w > 0.0 && h > 0.0)
                .unwrap_or((live_slot_rect.2, live_slot_rect.3));
            computed_slot_sizes.insert(pid.clone(), slot_size);

            let eff_pct = eval.eff_pcts.get(i).copied().unwrap_or(100);
            let mode = eval.pane_modes.get(i).copied().unwrap_or(PaneMode::Zoom);
            let tz = pane_text_zooms
                .get(pid)
                .copied()
                .filter(|&v| is_valid_text_zoom_pct(v))
                .unwrap_or(default_text_zoom_pct);
            if is_valid_text_zoom_pct(tz) {
                pane_text_scales.insert(pid.clone(), tz);
            }

            let is_elevated = live_focus.as_deref() == Some(pid.as_str());
            if !approval_card_answerable_in_place(is_elevated, slot_size.0, slot_size.1, eff_pct) {
                approval_gated_panes.insert(pid.clone());
            }

            if is_elevated {
                pane_modes.insert(pid.clone(), PaneMode::Zoom.as_str());
                let origin = if focus_exiting {
                    Some(live_slot_rect)
                } else {
                    focus_origin_rect.or(Some(live_slot_rect))
                };
                tile_modes.insert(
                    pid.clone(),
                    TileMode::ElevatedModal {
                        rect: focus_rect,
                        origin_rect: origin,
                        exiting: focus_exiting,
                    },
                );
            } else {
                pane_modes.insert(pid.clone(), mode.as_str());
                if eff_pct == 100 {
                    tile_modes.insert(pid.clone(), TileMode::Normal);
                } else {
                    tile_modes.insert(
                        pid.clone(),
                        TileMode::InteractiveScaled {
                            slot_rect: live_slot_rect,
                            scale_pct: eff_pct,
                            override_badge: Some(format!("{eff_pct}%")),
                        },
                    );
                }
            }
        }

        for fpid in &layout.floating_pane_ids {
            let live_slot_rect = slot_rect_for_pane(layout, fpid, area, &eval.stage, true);
            let slot_size = (live_slot_rect.2, live_slot_rect.3);
            computed_slot_sizes.insert(fpid.clone(), slot_size);

            let eff_pct = eval.floating_eff_pcts.get(fpid).copied().unwrap_or(100);
            let mode = eval
                .floating_pane_modes
                .get(fpid)
                .copied()
                .unwrap_or(PaneMode::Zoom);
            let tz = pane_text_zooms
                .get(fpid)
                .copied()
                .filter(|&v| is_valid_text_zoom_pct(v))
                .unwrap_or(default_text_zoom_pct);
            if is_valid_text_zoom_pct(tz) {
                pane_text_scales.insert(fpid.clone(), tz);
            }

            let is_elevated = live_focus.as_deref() == Some(fpid.as_str());
            if !approval_card_answerable_in_place(is_elevated, slot_size.0, slot_size.1, eff_pct) {
                approval_gated_panes.insert(fpid.clone());
            }

            if is_elevated {
                pane_modes.insert(fpid.clone(), PaneMode::Zoom.as_str());
                let origin = if focus_exiting {
                    Some(live_slot_rect)
                } else {
                    focus_origin_rect.or(Some(live_slot_rect))
                };
                tile_modes.insert(
                    fpid.clone(),
                    TileMode::ElevatedModal {
                        rect: focus_rect,
                        origin_rect: origin,
                        exiting: focus_exiting,
                    },
                );
            } else {
                pane_modes.insert(fpid.clone(), mode.as_str());
                if eff_pct == 100 {
                    tile_modes.insert(fpid.clone(), TileMode::Normal);
                } else {
                    tile_modes.insert(
                        fpid.clone(),
                        TileMode::InteractiveScaled {
                            slot_rect: live_slot_rect,
                            scale_pct: eff_pct,
                            override_badge: Some(format!("{eff_pct}%")),
                        },
                    );
                }
            }
        }

        {
            let mut st = self.inner.borrow_mut();
            if area.0.is_finite() && area.1.is_finite() && area.0 > 1.0 && area.1 > 1.0 {
                st.last_area_px = Some(area);
            }
            let entry = st.tabs.entry(tab_id.to_owned()).or_default();
            normalize_pane_scales_on_resize(
                entry,
                &layout.docked_pane_ids,
                &area_auto_pcts,
                &layout.floating_pane_ids,
            );
            entry.stage = Some(eval.stage);
            entry.last_auto_pcts.clear();
            entry.last_eff_pcts.clear();
            entry.last_pane_modes.clear();
            entry.last_slot_sizes = computed_slot_sizes;
            entry.last_docked_ids.clear();
            for (((pid, &auto_pct), &eff_pct), &mode) in layout
                .docked_pane_ids
                .iter()
                .zip(eval.auto_pcts.iter())
                .zip(eval.eff_pcts.iter())
                .zip(eval.pane_modes.iter())
            {
                entry.last_docked_ids.insert(pid.clone());
                entry.last_auto_pcts.insert(pid.clone(), auto_pct);
                entry.last_eff_pcts.insert(pid.clone(), eff_pct);
                entry.last_pane_modes.insert(pid.clone(), mode);
            }
            for (fpid, &eff_pct) in &eval.floating_eff_pcts {
                entry.last_eff_pcts.insert(fpid.clone(), eff_pct);
                let mode = eval
                    .floating_pane_modes
                    .get(fpid)
                    .copied()
                    .unwrap_or(PaneMode::Zoom);
                entry.last_pane_modes.insert(fpid.clone(), mode);
            }
        }

        ViewportPresentation {
            active: true,
            scaled: eval.stage.any_scaled,
            scale: 1.0,
            virtual_w: eval.stage.stage_w,
            virtual_h: eval.stage.stage_h,
            scaled_w: eval.stage.stage_w,
            scaled_h: eval.stage.stage_h,
            pan_x: eval.stage.pan_x,
            pan_y: eval.stage.pan_y,
            use_tabs: eval.stage.use_tabs,
            scope_attr: Some("data-proto-zoom"),
            text_scale_attr: Some("data-pane-text-zoom"),
            tile_modes,
            pane_modes,
            pane_text_scales,
            approval_gated_panes,
            elevated_pane: live_focus,
        }
    }

    fn active_viewport_is_scaled(&self, tab_id: &str) -> bool {
        let st = self.inner.borrow();
        st.tabs.get(tab_id).is_some_and(tab_is_zoomed)
    }

    fn should_persist_layout(&self, prev: &LayoutSnapshot, next: &LayoutSnapshot) -> bool {
        let zoomed = self.current_zoomed_tab_ids();
        if zoomed.is_empty() {
            return prev != next;
        }
        let prev_tabs: Vec<(String, String, String)> = prev
            .tabs
            .iter()
            .map(|t| (t.id.clone(), t.focused.clone(), tab_fingerprint(t)))
            .collect();
        let next_tabs: Vec<(String, String, String)> = next
            .tabs
            .iter()
            .map(|t| (t.id.clone(), t.focused.clone(), tab_fingerprint(t)))
            .collect();
        layout_differs_beyond_zoom_focus(
            &prev.active,
            &next.active,
            &prev_tabs,
            &next_tabs,
            &zoomed,
        )
    }

    fn reconcile_workspace(&self, tab_id: &str, live_pane_ids: &[String]) {
        let changed = {
            let mut st = self.inner.borrow_mut();
            st.tabs
                .get_mut(tab_id)
                .is_some_and(|tab| reconcile_tab(tab, live_pane_ids))
        };
        if changed {
            let mut s = self.rev;
            let next = s.peek().wrapping_add(1);
            s.set(next);
        }
    }

    fn reconcile_tabs(&self, live_tabs: &HashMap<String, Vec<String>>) {
        let changed = {
            let mut st = self.inner.borrow_mut();
            reconcile_all_tabs(&mut st.tabs, live_tabs)
        };
        if changed {
            let mut s = self.rev;
            let next = s.peek().wrapping_add(1);
            s.set(next);
        }
    }

    fn handle_command(
        &self,
        command_id: &str,
        snap: &DisplayContextSnapshot,
        host_ops: &DisplayHostOps,
    ) -> bool {
        let tab_id = &snap.tab_id;
        match command_id {
            "workspace-zoom.pane-step-in" | "workspace-zoom.pane-step-out" => {
                let Some(ref layout) = snap.layout else {
                    return false;
                };
                let Some(pid) = resolve_target_pane_id(layout) else {
                    return false;
                };
                let dir_in = command_id == "workspace-zoom.pane-step-in";
                let is_docked = layout.docked_pane_ids.iter().any(|p| p == &pid);
                let changed = {
                    let mut st = self.inner.borrow_mut();
                    let default_auto_fit = st.settings.default_auto_fit();
                    let entry = st.tabs.entry(tab_id.to_owned()).or_default();
                    let exited_focus = clear_focus_on_scale_action(entry);
                    let cur = current_pane_eff_pct(entry, &pid, default_auto_fit);
                    let next = step_pane_scale_pct(cur, dir_in);
                    let auto_pct = if is_docked {
                        entry.last_auto_pcts.get(&pid).copied().unwrap_or(100)
                    } else {
                        100
                    };
                    set_pane_manual_scale(entry, &pid, next, is_docked, auto_pct, default_auto_fit)
                        || exited_focus
                };
                if changed {
                    self.bump();
                }
                true
            }
            "workspace-zoom.pane-reset" => {
                let Some(ref layout) = snap.layout else {
                    return false;
                };
                let Some(pid) = resolve_target_pane_id(layout) else {
                    return false;
                };
                let changed = {
                    let mut st = self.inner.borrow_mut();
                    let entry = st.tabs.entry(tab_id.to_owned()).or_default();
                    let exited_focus = clear_focus_on_scale_action(entry);
                    reset_pane_scale_to_auto(entry, &pid) || exited_focus
                };
                if changed {
                    self.bump();
                }
                true
            }
            "workspace-zoom.toggle-focus" => {
                let currently_focused = self
                    .inner
                    .borrow()
                    .tabs
                    .get(tab_id)
                    .and_then(|t| t.focus_pane.clone());
                if currently_focused.is_some() {
                    self.begin_close_focus(tab_id, false, host_ops);
                    return true;
                }
                let Some(ref layout) = snap.layout else {
                    return false;
                };
                let Some(pid) = resolve_target_pane_id(layout) else {
                    return false;
                };
                let is_floating = layout.floating_pane_ids.iter().any(|p| p == &pid);
                let origin = {
                    let st = self.inner.borrow();
                    let stage = st.tabs.get(tab_id).and_then(|t| t.stage);
                    stage
                        .map(|g| slot_rect_for_pane(layout, &pid, snap.area_px, &g, is_floating))
                        .or_else(|| {
                            layout
                                .tile_rects
                                .iter()
                                .find(|(id, ..)| id == &pid)
                                .map(|&(_, x, y, w, h)| (x, y, w, h))
                        })
                };
                self.open_focus(tab_id, &pid, origin, host_ops);
                true
            }
            "workspace-zoom.exit-focus" => {
                let had_focus = self
                    .inner
                    .borrow()
                    .tabs
                    .get(tab_id)
                    .is_some_and(|t| t.focus_pane.is_some());
                if had_focus {
                    self.begin_close_focus(tab_id, false, host_ops);
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    fn handle_tile_click(&self, _tab_id: &str, _pane_id: &str, _host_ops: &DisplayHostOps) -> bool {
        false
    }

    fn handle_tile_hover(&self, _tab_id: &str, _pane_id: Option<&str>) {}

    fn handle_pane_focus_toggle(
        &self,
        tab_id: &str,
        pane_id: &str,
        origin_rect: Option<(f64, f64, f64, f64)>,
        host_ops: &DisplayHostOps,
    ) -> bool {
        let (current, exiting) = {
            let st = self.inner.borrow();
            match st.tabs.get(tab_id) {
                Some(t) => (t.focus_pane.clone(), t.focus_exiting),
                None => (None, false),
            }
        };
        if current.as_deref() == Some(pane_id) {
            self.begin_close_focus(tab_id, exiting, host_ops);
        } else {
            self.open_focus(tab_id, pane_id, origin_rect, host_ops);
        }
        true
    }

    fn handle_pane_wheel_scale(&self, tab_id: &str, pane_id: &str, delta: f64) -> bool {
        if !delta.is_finite() || delta.abs() < 0.01 {
            return false;
        }
        let changed = {
            let mut st = self.inner.borrow_mut();
            let default_auto_fit = st.settings.default_auto_fit();
            let entry = st.tabs.entry(tab_id.to_owned()).or_default();
            let Some(dir_in) = accumulate_wheel_zoom_step(&mut entry.wheel_accum, pane_id, delta)
            else {
                // Consume Shift+Wheel while accumulating micro-deltas so container doesn't drift.
                return true;
            };
            let is_docked = entry.last_docked_ids.contains(pane_id);
            let cur = current_pane_eff_pct(entry, pane_id, default_auto_fit);
            let auto_pct = if is_docked {
                entry.last_auto_pcts.get(pane_id).copied().unwrap_or(100)
            } else {
                100
            };

            if clear_focus_on_scale_action(entry) {
                // Scale action exits 1:1 Focus cleanly so the user watches the grid tile scale live.
                let target = if dir_in {
                    step_pane_scale_pct(cur.max(100), true)
                } else if cur >= 100 {
                    step_pane_scale_pct(cur, false)
                } else {
                    cur
                };
                if target != cur {
                    let _ = set_pane_manual_scale(
                        entry,
                        pane_id,
                        target,
                        is_docked,
                        auto_pct,
                        default_auto_fit,
                    );
                }
                true
            } else {
                let next = step_pane_scale_pct(cur, dir_in);
                set_pane_manual_scale(entry, pane_id, next, is_docked, auto_pct, default_auto_fit)
            }
        };
        if changed {
            self.bump();
        }
        true
    }

    fn handle_pane_wheel_text_scale(&self, tab_id: &str, pane_id: &str, delta: f64) -> bool {
        if !delta.is_finite() || delta.abs() < 0.01 {
            return false;
        }
        let changed = {
            let mut st = self.inner.borrow_mut();
            let def_tz = st.settings.text_zoom_pct();
            let entry = st.tabs.entry(tab_id.to_owned()).or_default();
            let Some(dir_in) =
                accumulate_wheel_zoom_step(&mut entry.text_zoom_wheel_accum, pane_id, delta)
            else {
                return true;
            };
            // Alt+Wheel stays in 1:1 Focus when active and reflows text live!
            let cur = current_pane_text_zoom_pct(entry, pane_id, def_tz);
            let next = step_text_zoom_pct(cur, dir_in);
            set_pane_text_zoom(entry, pane_id, next, def_tz)
        };
        if changed {
            self.bump();
        }
        true
    }

    fn finish_elevated_exit(&self, tab_id: &str, pane_id: &str) {
        let changed = {
            let mut st = self.inner.borrow_mut();
            if let Some(entry) = st.tabs.get_mut(tab_id) {
                if entry.focus_pane.as_deref() == Some(pane_id) && entry.focus_exiting {
                    entry.focus_pane = None;
                    entry.focus_origin_rect = None;
                    entry.focus_exiting = false;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if changed {
            self.bump();
        }
    }

    fn exit_elevated(&self, tab_id: &str, host_ops: &DisplayHostOps) {
        self.begin_close_focus(tab_id, false, host_ops);
    }

    fn exit_elevated_immediate(&self, tab_id: &str, host_ops: &DisplayHostOps) {
        self.begin_close_focus(tab_id, true, host_ops);
    }

    fn on_settings_changed(&self) {
        self.spawn_fetch_settings();
    }

    fn on_flag_disabled(&self) {
        {
            let mut st = self.inner.borrow_mut();
            st.tabs.clear();
            st.popover_open = false;
            st.settings_loaded = false;
            st.settings_loading = false;
        }
        let mut s = self.rev;
        let next = s.peek().wrapping_add(1);
        s.set(next);
    }

    fn render_topbar_slot(&self, snap: &DisplayContextSnapshot, host_ops: &DisplayHostOps) -> Element {
        let _ = self.rev.read();
        self.ensure_settings_loaded();

        let tab_id = snap.tab_id.clone();
        let pane_count = snap.layout.as_ref().map(|l| l.pane_ids.len()).unwrap_or(1);
        let focused_pane_id = snap
            .layout
            .as_ref()
            .and_then(resolve_target_pane_id)
            .unwrap_or_default();
        let raw_focused_title = snap
            .panes
            .iter()
            .find(|p| p.pane_id == focused_pane_id)
            .map(|p| p.title.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Focused pane".to_owned());
        // Preserve Safe-Share masking on the focused pane title inside the popover.
        let focused_pane_title = crate::safeshare::m(&raw_focused_title);

        let (settings, popover_open, tab_state, eff_area) = {
            let st = self.inner.borrow();
            let tab = st.tabs.get(&tab_id).cloned().unwrap_or_default();
            let eff_area = if snap.area_px.0 > 1.0 && snap.area_px.1 > 1.0 {
                snap.area_px
            } else {
                st.last_area_px.unwrap_or(snap.area_px)
            };
            (st.settings.clone(), st.popover_open, tab, eff_area)
        };

        let default_auto_fit = settings.default_auto_fit();
        let keep_all_panes_100pct = settings.keep_all_panes_at_100pct();
        let default_text_zoom_pct = settings.text_zoom_pct();
        let focus_active = tab_state.focus_pane.as_ref().is_some_and(|fp| {
            snap.layout
                .as_ref()
                .is_none_or(|l| l.pane_ids.iter().any(|p| p == fp))
        });

        let (
            scaled_count,
            pan_active,
            focused_pct,
            focused_mode,
            focused_is_docked,
            focused_auto_pct,
            docked_ids,
            auto_pcts_at_area,
            focus_origin_for_btn,
        ) = if let Some(ref l) = snap.layout {
            let eval = compute_per_pane_hud_zoom_with_mode(
                &l.docked_pane_ids,
                &l.leaves,
                &l.floating_pane_ids,
                l.squeezed,
                eff_area,
                default_auto_fit,
                keep_all_panes_100pct,
                &tab_state.pane_scales,
                focus_active,
            );
            let docked_scaled = eval.eff_pcts.iter().filter(|&&p| p != 100).count();
            let float_scaled = eval.floating_eff_pcts.values().filter(|&&p| p != 100).count();
            let total_scaled = docked_scaled + float_scaled;
            let pan_on = eval.stage.pan_x > 0.5 || eval.stage.pan_y > 0.5;

            let docked_idx = l.docked_pane_ids.iter().position(|p| p == &focused_pane_id);
            let (fpct, fmode, fis_docked, fauto) = if let Some(idx) = docked_idx {
                (
                    eval.eff_pcts.get(idx).copied().unwrap_or(100),
                    eval.pane_modes.get(idx).copied().unwrap_or(PaneMode::Zoom),
                    true,
                    eval.auto_pcts.get(idx).copied().unwrap_or(100),
                )
            } else {
                (
                    eval.floating_eff_pcts
                        .get(&focused_pane_id)
                        .copied()
                        .unwrap_or(100),
                    eval.floating_pane_modes
                        .get(&focused_pane_id)
                        .copied()
                        .unwrap_or(PaneMode::Zoom),
                    false,
                    100,
                )
            };
            let auto_area = compute_auto_pcts_at_area(&l.leaves, eff_area);
            let origin = (!focused_pane_id.is_empty()).then(|| {
                slot_rect_for_pane(l, &focused_pane_id, eff_area, &eval.stage, !fis_docked)
            });
            (
                total_scaled,
                pan_on,
                fpct,
                fmode,
                fis_docked,
                fauto,
                l.docked_pane_ids.clone(),
                auto_area,
                origin,
            )
        } else {
            let sc = tab_state
                .last_eff_pcts
                .values()
                .filter(|&&p| p != 100)
                .count();
            let pan_on = tab_state
                .stage
                .is_some_and(|s| s.pan_x > 0.5 || s.pan_y > 0.5);
            let fpct = current_pane_eff_pct(&tab_state, &focused_pane_id, default_auto_fit);
            let fmode = tab_state
                .last_pane_modes
                .get(&focused_pane_id)
                .copied()
                .unwrap_or(PaneMode::Zoom);
            let fis_docked = tab_state.last_docked_ids.contains(&focused_pane_id);
            let fauto = tab_state
                .last_auto_pcts
                .get(&focused_pane_id)
                .copied()
                .unwrap_or(100);
            (sc, pan_on, fpct, fmode, fis_docked, fauto, Vec::new(), Vec::new(), None)
        };

        let focused_text_zoom_pct =
            current_pane_text_zoom_pct(&tab_state, &focused_pane_id, default_text_zoom_pct);
        let min_tz = *ALLOWED_TEXT_ZOOM_PCTS.first().unwrap_or(&75);
        let max_tz = *ALLOWED_TEXT_ZOOM_PCTS.last().unwrap_or(&150);
        let focused_has_manual_scale = focused_mode == PaneMode::ManualScale
            || tab_state.pane_scales.contains_key(&focused_pane_id);
        let active_look =
            scaled_count > 0 || focus_active || pan_active || focused_text_zoom_pct != 100;
        let btn_cls = if active_look {
            "zoom-icon-btn h-[26px] w-[26px] shrink-0 grid place-items-center rounded-[7px] border border-blue/60 bg-blue/12 text-blue cursor-pointer hover:bg-blue/20"
        } else {
            "zoom-icon-btn h-[26px] w-[26px] shrink-0 grid place-items-center rounded-[7px] border border-line2 bg-bg text-muted cursor-pointer hover:text-fg hover:bg-raised"
        };

        let inner_esc = self.inner.clone();
        let rev_esc = self.rev;
        let inner_toggle = self.inner.clone();
        let rev_toggle = self.rev;
        let inner_close = self.inner.clone();
        let rev_close = self.rev;
        let inner_p_minus = self.inner.clone();
        let rev_p_minus = self.rev;
        let inner_p_plus = self.inner.clone();
        let rev_p_plus = self.rev;
        let inner_p_fit = self.inner.clone();
        let rev_p_fit = self.rev;
        let inner_p_reset = self.inner.clone();
        let rev_p_reset = self.rev;
        let inner_tz_minus = self.inner.clone();
        let rev_tz_minus = self.rev;
        let inner_tz_plus = self.inner.clone();
        let rev_tz_plus = self.rev;
        let inner_tz_reset = self.inner.clone();
        let rev_tz_reset = self.rev;
        let inner_focus = self.inner.clone();
        let rev_focus = self.rev;
        let ops_focus = host_ops.clone();
        let inner_fit_all = self.inner.clone();
        let rev_fit_all = self.rev;
        let inner_reset_all = self.inner.clone();
        let rev_reset_all = self.rev;
        let inner_mode_single = self.inner.clone();
        let rev_mode_single = self.rev;
        let inner_mode_scroll = self.inner.clone();
        let rev_mode_scroll = self.rev;

        let tid_pm = tab_id.clone();
        let pid_pm = focused_pane_id.clone();
        let tid_pp = tab_id.clone();
        let pid_pp = focused_pane_id.clone();
        let tid_pfit = tab_id.clone();
        let pid_pfit = focused_pane_id.clone();
        let tid_pr = tab_id.clone();
        let pid_pr = focused_pane_id.clone();
        let tid_tzm = tab_id.clone();
        let pid_tzm = focused_pane_id.clone();
        let tid_tzp = tab_id.clone();
        let pid_tzp = focused_pane_id.clone();
        let tid_tzr = tab_id.clone();
        let pid_tzr = focused_pane_id.clone();
        let tid_pf = tab_id.clone();
        let pid_pf = focused_pane_id.clone();
        let tid_fit = tab_id.clone();
        let docked_fit = docked_ids.clone();
        let auto_fit = auto_pcts_at_area.clone();
        let tid_rst = tab_id.clone();
        let docked_rst = docked_ids.clone();
        let auto_rst = auto_pcts_at_area.clone();
        let tid_ms = tab_id.clone();
        let docked_ms = docked_ids.clone();
        let auto_ms = auto_pcts_at_area.clone();
        let tid_ma = tab_id.clone();
        let docked_ma = docked_ids;
        let auto_ma = auto_pcts_at_area;

        rsx! {
            document::Link { rel: "stylesheet", href: PROTO_ZOOM_CSS }
            div {
                class: "relative shrink-0",
                "data-proto-zoom": "yes",
                onkeydown: move |e: KeyboardEvent| {
                    if e.key() == Key::Escape && inner_esc.borrow().popover_open {
                        e.prevent_default();
                        e.stop_propagation();
                        inner_esc.borrow_mut().popover_open = false;
                        let mut r = rev_esc;
                        let n = r.peek().wrapping_add(1);
                        r.set(n);
                        DisplayMountHost::bump_revision_global();
                    }
                },
                button {
                    r#type: "button",
                    class: "{btn_cls}",
                    "aria-label": "Workspace Scale & Zoom",
                    "aria-expanded": if popover_open { "true" } else { "false" },
                    "data-zoom-scaled-count": "{scaled_count}",
                    "data-zoom-active": if active_look { "yes" } else { "no" },
                    title: "Workspace Scale & Zoom",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        {
                            let mut st = inner_toggle.borrow_mut();
                            st.popover_open = !st.popover_open;
                        }
                        let mut r = rev_toggle;
                        let n = r.peek().wrapping_add(1);
                        r.set(n);
                        DisplayMountHost::bump_revision_global();
                    },
                    svg { width: "14", height: "14", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.5", stroke_linecap: "round", stroke_linejoin: "round", "aria-hidden": "true",
                        circle { cx: "7", cy: "7", r: "4.5" }
                        path { d: "M10.5 10.5 14 14" }
                    }
                }
                if popover_open {
                    div {
                        class: "fixed inset-0 z-[27]",
                        onclick: move |_| {
                            inner_close.borrow_mut().popover_open = false;
                            let mut r = rev_close;
                            let n = r.peek().wrapping_add(1);
                            r.set(n);
                            DisplayMountHost::bump_revision_global();
                        },
                    }
                    div {
                        class: "zoom-popover fixed top-[44px] right-3 sm:right-[140px] z-[28] w-[min(316px,calc(100vw-24px))] rounded-xl border border-line2 bg-panel p-2.5 flex flex-col gap-2 text-[12px] shadow-[0_16px_42px_rgba(0,0,0,.55)]",
                        "data-proto-zoom": "yes",
                        "data-dialog": "display-popover",
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        div { class: "flex items-center justify-between px-1",
                            span { class: "text-fg-strong font-semibold", "Workspace Scale & Zoom" }
                            span { class: "text-faint text-[11px]", "{pane_count} pane(s) · this tab" }
                        }

                        // Section 1: Focused pane Scale (15%..=200%) & independent text Zoom (75%..=150%).
                        if !focused_pane_id.is_empty() {
                            div { class: "pt-1.5 border-t border-line flex flex-col gap-2",
                                div { class: "flex items-center justify-between gap-2 px-0.5",
                                    span { class: "text-fg-strong font-semibold text-[11.5px] shrink-0", "Focused pane" }
                                    span {
                                        class: "zoom-focused-title text-fg-dim text-[11px] truncate max-w-[180px]",
                                        title: "{focused_pane_title}",
                                        "{focused_pane_title}"
                                    }
                                }

                                // Scale (Pane HUD / image scaling: 15%..=200%, Shift+Wheel). Exits 1:1 Focus.
                                div { class: "flex flex-col gap-1 px-0.5",
                                    div { class: "flex items-center justify-between text-[11px] text-fg-dim",
                                        span { class: "font-medium", "Scale (pane HUD)" }
                                        span { class: "text-faint", "Shift+Wheel" }
                                    }
                                    div { class: "flex items-center gap-1",
                                        button {
                                            r#type: "button",
                                            class: "zoom-pane-step-out size-7 shrink-0 grid place-items-center rounded-[7px] border border-line2 bg-card text-fg font-semibold cursor-pointer hover:border-blue/60 disabled:opacity-45 disabled:cursor-default",
                                            disabled: focused_pct <= PANE_SCALE_MIN_PCT,
                                            title: "Scale pane down −5% (Ctrl Alt [)",
                                            onclick: move |_| {
                                                {
                                                    let mut st = inner_p_minus.borrow_mut();
                                                    let auto_def = st.settings.default_auto_fit();
                                                    let entry = st.tabs.entry(tid_pm.clone()).or_default();
                                                    clear_focus_on_scale_action(entry);
                                                    let cur = current_pane_eff_pct(entry, &pid_pm, auto_def);
                                                    let next = step_pane_scale_pct(cur, false);
                                                    set_pane_manual_scale(entry, &pid_pm, next, focused_is_docked, focused_auto_pct, auto_def);
                                                }
                                                let mut r = rev_p_minus;
                                                let n = r.peek().wrapping_add(1);
                                                r.set(n);
                                                DisplayMountHost::bump_revision_global();
                                            },
                                            "−"
                                        }
                                        div {
                                            class: "zoom-pane-pct flex-1 h-7 grid place-items-center rounded-[7px] border border-line2 bg-bg text-fg-strong font-mono text-[12px]",
                                            "data-focused-pane-pct": "{focused_pct}",
                                            "{focused_pct}%"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "zoom-pane-step-in size-7 shrink-0 grid place-items-center rounded-[7px] border border-line2 bg-card text-fg font-semibold cursor-pointer hover:border-blue/60 disabled:opacity-45 disabled:cursor-default",
                                            disabled: focused_pct >= PANE_SCALE_MAX_PCT,
                                            title: "Scale pane up +5% (Ctrl Alt ])",
                                            onclick: move |_| {
                                                {
                                                    let mut st = inner_p_plus.borrow_mut();
                                                    let auto_def = st.settings.default_auto_fit();
                                                    let entry = st.tabs.entry(tid_pp.clone()).or_default();
                                                    clear_focus_on_scale_action(entry);
                                                    let cur = current_pane_eff_pct(entry, &pid_pp, auto_def);
                                                    let next = step_pane_scale_pct(cur, true);
                                                    set_pane_manual_scale(entry, &pid_pp, next, focused_is_docked, focused_auto_pct, auto_def);
                                                }
                                                let mut r = rev_p_plus;
                                                let n = r.peek().wrapping_add(1);
                                                r.set(n);
                                                DisplayMountHost::bump_revision_global();
                                            },
                                            "+"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "zoom-pane-fit h-7 px-2 shrink-0 rounded-[7px] border border-line2 bg-card text-fg-dim text-[11px] cursor-pointer hover:text-fg hover:border-blue/60",
                                            title: "Fit focused pane to slot",
                                            onclick: move |_| {
                                                {
                                                    let mut st = inner_p_fit.borrow_mut();
                                                    let entry = st.tabs.entry(tid_pfit.clone()).or_default();
                                                    clear_focus_on_scale_action(entry);
                                                    entry.pane_scales.insert(pid_pfit.clone(), feat_zoom::PaneScaleState::Fit);
                                                    entry.explicit_100pct_mode = false;
                                                    entry.stage = None;
                                                }
                                                let mut r = rev_p_fit;
                                                let n = r.peek().wrapping_add(1);
                                                r.set(n);
                                                DisplayMountHost::bump_revision_global();
                                            },
                                            "Fit"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "zoom-pane-reset h-7 px-2 shrink-0 rounded-[7px] border border-line2 bg-card text-fg-dim text-[11px] cursor-pointer hover:text-fg hover:border-blue/60 disabled:opacity-45 disabled:cursor-default",
                                            "data-popover-reset-scale": "yes",
                                            disabled: !focused_has_manual_scale && !focus_active,
                                            title: "Reset Scale to automatic threshold (Ctrl Alt \\)",
                                            onclick: move |_| {
                                                {
                                                    let mut st = inner_p_reset.borrow_mut();
                                                    let entry = st.tabs.entry(tid_pr.clone()).or_default();
                                                    clear_focus_on_scale_action(entry);
                                                    reset_pane_scale_to_auto(entry, &pid_pr);
                                                }
                                                let mut r = rev_p_reset;
                                                let n = r.peek().wrapping_add(1);
                                                r.set(n);
                                                DisplayMountHost::bump_revision_global();
                                            },
                                            "Reset Scale"
                                        }
                                    }
                                }

                                // Zoom (Text reflow: 75%..=150%, Alt+Wheel). Stays in 1:1 Focus when active!
                                div { class: "flex flex-col gap-1 px-0.5",
                                    div { class: "flex items-center justify-between text-[11px] text-fg-dim",
                                        span { class: "font-medium", "Zoom (text reflow)" }
                                        span { class: "text-faint", "Alt+Wheel" }
                                    }
                                    div { class: "flex items-center gap-1",
                                        button {
                                            r#type: "button",
                                            class: "zoom-text-step-out h-7 px-2 shrink-0 grid place-items-center rounded-[7px] border border-line2 bg-card text-fg font-semibold text-[11.5px] cursor-pointer hover:border-blue/60 disabled:opacity-45 disabled:cursor-default",
                                            disabled: focused_text_zoom_pct <= min_tz,
                                            title: "Decrease text Zoom",
                                            onclick: move |_| {
                                                {
                                                    let mut st = inner_tz_minus.borrow_mut();
                                                    let def_tz = st.settings.text_zoom_pct();
                                                    let entry = st.tabs.entry(tid_tzm.clone()).or_default();
                                                    let cur = current_pane_text_zoom_pct(entry, &pid_tzm, def_tz);
                                                    let next = step_text_zoom_pct(cur, false);
                                                    set_pane_text_zoom(entry, &pid_tzm, next, def_tz);
                                                }
                                                let mut r = rev_tz_minus;
                                                let n = r.peek().wrapping_add(1);
                                                r.set(n);
                                                DisplayMountHost::bump_revision_global();
                                            },
                                            "A−"
                                        }
                                        div {
                                            class: "zoom-text-pct flex-1 h-7 grid place-items-center rounded-[7px] border border-line2 bg-bg text-fg-strong font-mono text-[12px]",
                                            "data-focused-text-zoom-pct": "{focused_text_zoom_pct}",
                                            "{focused_text_zoom_pct}%"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "zoom-text-step-in h-7 px-2 shrink-0 grid place-items-center rounded-[7px] border border-line2 bg-card text-fg font-semibold text-[11.5px] cursor-pointer hover:border-blue/60 disabled:opacity-45 disabled:cursor-default",
                                            disabled: focused_text_zoom_pct >= max_tz,
                                            title: "Increase text Zoom",
                                            onclick: move |_| {
                                                {
                                                    let mut st = inner_tz_plus.borrow_mut();
                                                    let def_tz = st.settings.text_zoom_pct();
                                                    let entry = st.tabs.entry(tid_tzp.clone()).or_default();
                                                    let cur = current_pane_text_zoom_pct(entry, &pid_tzp, def_tz);
                                                    let next = step_text_zoom_pct(cur, true);
                                                    set_pane_text_zoom(entry, &pid_tzp, next, def_tz);
                                                }
                                                let mut r = rev_tz_plus;
                                                let n = r.peek().wrapping_add(1);
                                                r.set(n);
                                                DisplayMountHost::bump_revision_global();
                                            },
                                            "A+"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "zoom-text-reset h-7 px-2 shrink-0 rounded-[7px] border border-line2 bg-card text-fg-dim text-[11px] cursor-pointer hover:text-fg hover:border-blue/60 disabled:opacity-45 disabled:cursor-default",
                                            "data-popover-reset-text-zoom": "yes",
                                            disabled: focused_text_zoom_pct == default_text_zoom_pct && default_text_zoom_pct == 100,
                                            title: "Reset text Zoom",
                                            onclick: move |_| {
                                                {
                                                    let mut st = inner_tz_reset.borrow_mut();
                                                    let def_tz = st.settings.text_zoom_pct();
                                                    let entry = st.tabs.entry(tid_tzr.clone()).or_default();
                                                    reset_pane_text_zoom(entry, &pid_tzr, def_tz);
                                                }
                                                let mut r = rev_tz_reset;
                                                let n = r.peek().wrapping_add(1);
                                                r.set(n);
                                                DisplayMountHost::bump_revision_global();
                                            },
                                            "Reset Zoom"
                                        }
                                    }
                                }

                                button {
                                    r#type: "button",
                                    class: if focus_active {
                                        "zoom-pane-focus-btn w-full flex items-center justify-between px-2.5 py-1.5 rounded-[7px] border border-blue/60 bg-blue/15 text-fg-strong font-medium cursor-pointer hover:bg-blue/22"
                                    } else {
                                        "zoom-pane-focus-btn w-full flex items-center justify-between px-2.5 py-1.5 rounded-[7px] border border-line2 bg-card text-fg cursor-pointer hover:border-blue/60"
                                    },
                                    onclick: move |_| {
                                        let should_focus_ws = {
                                            let mut st = inner_focus.borrow_mut();
                                            st.popover_open = false;
                                            let entry = st.tabs.entry(tid_pf.clone()).or_default();
                                            if entry.focus_pane.is_some() {
                                                entry.anim_gen = entry.anim_gen.wrapping_add(1);
                                                if prefers_reduced_motion() {
                                                    entry.focus_pane = None;
                                                    entry.focus_origin_rect = None;
                                                    entry.focus_exiting = false;
                                                    Some(true)
                                                } else {
                                                    entry.focus_exiting = true;
                                                    Some(false)
                                                }
                                            } else {
                                                entry.focus_pane = Some(pid_pf.clone());
                                                entry.focus_origin_rect = focus_origin_for_btn;
                                                entry.focus_exiting = false;
                                                entry.anim_gen = entry.anim_gen.wrapping_add(1);
                                                None
                                            }
                                        };
                                        match should_focus_ws {
                                            Some(true) => (ops_focus.focus_workspace_container)(),
                                            Some(false) => {}
                                            None => (ops_focus.set_tab_focus)(&tid_pf, &pid_pf),
                                        }
                                        let mut r = rev_focus;
                                        let n = r.peek().wrapping_add(1);
                                        r.set(n);
                                        DisplayMountHost::bump_revision_global();
                                    },
                                    span { if focus_active { "Exit 1:1 Focus" } else { "1:1 Focus (Zoom)" } }
                                    span { class: "kbd", "Ctrl Alt ↵" }
                                }
                            }
                        }

                        // Section 2: This tab (one-shot bulk actions).
                        div { class: "pt-1.5 border-t border-line flex flex-col gap-1.5",
                            div { class: "px-0.5 text-fg-dim font-medium text-[11px]", "This tab (one-shot)" }
                            div { class: "grid grid-cols-2 gap-1",
                                button {
                                    r#type: "button",
                                    class: "zoom-tab-fit-all px-2 py-1.5 rounded-[7px] border border-line2 bg-card text-fg text-[11.5px] cursor-pointer hover:border-blue/60",
                                    onclick: move |_| {
                                        {
                                            let mut st = inner_fit_all.borrow_mut();
                                            let auto_def = st.settings.default_auto_fit();
                                            let entry = st.tabs.entry(tid_fit.clone()).or_default();
                                            clear_focus_on_scale_action(entry);
                                            fit_all_panes_in_tab(entry, &docked_fit, &auto_fit, auto_def);
                                            st.popover_open = false;
                                        }
                                        let mut r = rev_fit_all;
                                        let n = r.peek().wrapping_add(1);
                                        r.set(n);
                                        DisplayMountHost::bump_revision_global();
                                    },
                                    "Fit all panes"
                                }
                                button {
                                    r#type: "button",
                                    class: "zoom-tab-reset-all px-2 py-1.5 rounded-[7px] border border-line2 bg-card text-fg text-[11.5px] cursor-pointer hover:border-blue/60",
                                    onclick: move |_| {
                                        {
                                            let mut st = inner_reset_all.borrow_mut();
                                            let auto_def = st.settings.default_auto_fit();
                                            let entry = st.tabs.entry(tid_rst.clone()).or_default();
                                            clear_focus_on_scale_action(entry);
                                            reset_all_panes_to_100(entry, &docked_rst, &auto_rst, auto_def);
                                            st.popover_open = false;
                                        }
                                        let mut r = rev_reset_all;
                                        let n = r.peek().wrapping_add(1);
                                        r.set(n);
                                        DisplayMountHost::bump_revision_global();
                                    },
                                    "Reset all to 100%"
                                }
                            }
                        }

                        // Section 3: At 100% Scale (persisted toggle).
                        div { class: "pt-1.5 border-t border-line flex flex-col gap-1.5",
                            div { class: "px-0.5 text-fg-dim font-medium text-[11px]", "At 100% Scale" }
                            div { class: "grid grid-cols-2 gap-1",
                                button {
                                    r#type: "button",
                                    class: if !keep_all_panes_100pct {
                                        "zoom-mode-single-pane px-2 py-1.5 rounded-[7px] border border-blue/60 bg-blue/15 text-fg-strong font-medium text-[11.5px] cursor-pointer"
                                    } else {
                                        "zoom-mode-single-pane px-2 py-1.5 rounded-[7px] border border-line2 bg-card text-fg-dim text-[11.5px] cursor-pointer hover:text-fg hover:border-blue/60"
                                    },
                                    "data-mode-100pct": "single_pane",
                                    "aria-pressed": if !keep_all_panes_100pct { "true" } else { "false" },
                                    title: "Focus one full-screen pane at 100% Scale when splits are squeezed",
                                    onclick: move |_| {
                                        {
                                            let mut st = inner_mode_single.borrow_mut();
                                            st.settings.mode_100pct = "single_pane".to_owned();
                                            let auto_def = st.settings.default_auto_fit();
                                            for t in st.tabs.values_mut() {
                                                t.stage = None;
                                            }
                                            let entry = st.tabs.entry(tid_ms.clone()).or_default();
                                            clear_focus_on_scale_action(entry);
                                            reset_all_panes_to_100(entry, &docked_ms, &auto_ms, auto_def);
                                        }
                                        let mut r = rev_mode_single;
                                        let n = r.peek().wrapping_add(1);
                                        r.set(n);
                                        DisplayMountHost::bump_revision_global();
                                        spawn(async move {
                                            let _ = put_feature(
                                                FLAG,
                                                "settings",
                                                &serde_json::json!({ "mode_100pct": "single_pane" }),
                                            )
                                            .await;
                                        });
                                    },
                                    "Single pane"
                                }
                                button {
                                    r#type: "button",
                                    class: if keep_all_panes_100pct {
                                        "zoom-mode-all-panes px-2 py-1.5 rounded-[7px] border border-blue/60 bg-blue/15 text-fg-strong font-medium text-[11.5px] cursor-pointer"
                                    } else {
                                        "zoom-mode-all-panes px-2 py-1.5 rounded-[7px] border border-line2 bg-card text-fg-dim text-[11.5px] cursor-pointer hover:text-fg hover:border-blue/60"
                                    },
                                    "data-mode-100pct": "all_panes_scrollbars",
                                    "aria-pressed": if keep_all_panes_100pct { "true" } else { "false" },
                                    title: "Keep all split panes visible at 100% Scale with workspace scrollbars",
                                    onclick: move |_| {
                                        {
                                            let mut st = inner_mode_scroll.borrow_mut();
                                            st.settings.mode_100pct = "all_panes_scrollbars".to_owned();
                                            let auto_def = st.settings.default_auto_fit();
                                            for t in st.tabs.values_mut() {
                                                t.stage = None;
                                            }
                                            let entry = st.tabs.entry(tid_ma.clone()).or_default();
                                            clear_focus_on_scale_action(entry);
                                            reset_all_panes_to_100(entry, &docked_ma, &auto_ma, auto_def);
                                        }
                                        let mut r = rev_mode_scroll;
                                        let n = r.peek().wrapping_add(1);
                                        r.set(n);
                                        DisplayMountHost::bump_revision_global();
                                        spawn(async move {
                                            let _ = put_feature(
                                                FLAG,
                                                "settings",
                                                &serde_json::json!({ "mode_100pct": "all_panes_scrollbars" }),
                                            )
                                            .await;
                                        });
                                    },
                                    "All panes (scroll)"
                                }
                            }
                        }

                        // Clean 2-line footer hint.
                        div { class: "pt-1.5 border-t border-line text-faint text-[11px] flex flex-col gap-0.5 leading-snug",
                            div { "Scale: Shift+Wheel · Focus: Alt+Click or dbl-click header" }
                            div { "Zoom text: Alt+Wheel · Ctrl Alt [ / ] / \\" }
                        }
                    }
                }
            }
        }
    }

    fn render_overlay_slot(&self, _snap: &DisplayContextSnapshot) -> Element {
        rsx! {}
    }

    fn render_pane_badge_slot(
        &self,
        tab_id: &str,
        pane_id: &str,
        host_ops: &DisplayHostOps,
    ) -> Element {
        let _ = self.rev.read();
        let (eff_pct, mode, is_docked, auto_pct, slot_size, text_zoom_pct) = {
            let st = self.inner.borrow();
            let Some(tab) = st.tabs.get(tab_id) else {
                return rsx! {};
            };
            if tab.focus_pane.as_deref() == Some(pane_id) {
                return rsx! {};
            }
            let auto_def = st.settings.default_auto_fit();
            let def_tz = st.settings.text_zoom_pct();
            let eff = current_pane_eff_pct(tab, pane_id, auto_def);
            let mode = tab
                .last_pane_modes
                .get(pane_id)
                .copied()
                .unwrap_or(if eff == 100 {
                    PaneMode::Zoom
                } else {
                    PaneMode::AutoScale
                });
            let docked = tab.last_docked_ids.contains(pane_id);
            let auto = tab.last_auto_pcts.get(pane_id).copied().unwrap_or(100);
            let sz = tab
                .last_slot_sizes
                .get(pane_id)
                .copied()
                .unwrap_or((600.0, 500.0));
            let tz = current_pane_text_zoom_pct(tab, pane_id, def_tz);
            (eff, mode, docked, auto, sz, tz)
        };

        let mode_label = match mode {
            PaneMode::Zoom => "Zoom 100% ⇄".to_owned(),
            PaneMode::AutoScale | PaneMode::ManualScale => format!("Scale {eff_pct}% ⇄"),
        };
        let mode_title = match mode {
            PaneMode::Zoom => "Zoom mode (100%) · click to toggle compact Scale mode",
            PaneMode::AutoScale => "Auto-scaled below 380×300 · click to open 1:1 Focus (Zoom)",
            PaneMode::ManualScale => {
                if slot_size.0 < feat_zoom::ZOOM_THRESHOLD_W
                    || slot_size.1 < feat_zoom::ZOOM_THRESHOLD_H
                {
                    "Manually scaled · click to open 1:1 Focus (Zoom)"
                } else {
                    "Manually scaled · click to return to Zoom mode (100%)"
                }
            }
        };
        let pill_cls = match mode {
            PaneMode::Zoom => "zoom-pane-pill shrink-0 h-5 px-1.5 rounded-[5px] border border-line2 bg-card text-fg-dim text-[10.5px] font-mono font-medium cursor-pointer hover:text-fg hover:border-blue/60 whitespace-nowrap",
            PaneMode::AutoScale | PaneMode::ManualScale => "zoom-pane-pill shrink-0 h-5 px-1.5 rounded-[5px] border border-blue/55 bg-blue/12 text-blue text-[10.5px] font-mono font-semibold cursor-pointer hover:bg-blue/22 whitespace-nowrap",
        };

        let inner_mode = self.inner.clone();
        let rev_mode = self.rev;
        let ops_mode = host_ops.clone();
        let tid_mode = tab_id.to_owned();
        let pid_mode = pane_id.to_owned();

        let inner_rs = self.inner.clone();
        let rev_rs = self.rev;
        let tid_rs = tab_id.to_owned();
        let pid_rs = pane_id.to_owned();

        let inner_rz = self.inner.clone();
        let rev_rz = self.rev;
        let tid_rz = tab_id.to_owned();
        let pid_rz = pane_id.to_owned();

        rsx! {
            span {
                class: "display-pane-badge inline-flex items-center gap-1 shrink-0",
                "data-proto-zoom": "yes",
                button {
                    r#type: "button",
                    class: "{pill_cls}",
                    "data-pane-mode-toggle": "yes",
                    "data-pane-mode": mode.as_str(),
                    "data-pane-zoom-pct": "{eff_pct}",
                    title: "{mode_title}",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        let outcome = {
                            let mut st = inner_mode.borrow_mut();
                            let auto_def = st.settings.default_auto_fit();
                            let entry = st.tabs.entry(tid_mode.clone()).or_default();
                            toggle_pane_mode_click(
                                entry,
                                &pid_mode,
                                mode,
                                slot_size.0,
                                slot_size.1,
                                is_docked,
                                auto_pct,
                                auto_def,
                            )
                        };
                        match outcome {
                            ModeToggleOutcome::OpenFocus => {
                                {
                                    let mut st = inner_mode.borrow_mut();
                                    let entry = st.tabs.entry(tid_mode.clone()).or_default();
                                    entry.focus_pane = Some(pid_mode.clone());
                                    entry.focus_origin_rect = None;
                                    entry.focus_exiting = false;
                                    entry.wheel_accum.remove(&pid_mode);
                                    entry.anim_gen = entry.anim_gen.wrapping_add(1);
                                    st.popover_open = false;
                                }
                                (ops_mode.set_tab_focus)(&tid_mode, &pid_mode);
                            }
                            ModeToggleOutcome::Updated => {}
                        }
                        let mut r = rev_mode;
                        let n = r.peek().wrapping_add(1);
                        r.set(n);
                        DisplayMountHost::bump_revision_global();
                    },
                    "{mode_label}"
                }
                if mode == PaneMode::ManualScale {
                    button {
                        r#type: "button",
                        class: "zoom-pane-reset-scale shrink-0 h-5 px-1.5 rounded-[5px] border border-yellow/55 bg-yellow/12 text-yellow text-[10.5px] font-medium cursor-pointer hover:bg-yellow/22 whitespace-nowrap",
                        "data-pane-reset-scale": "yes",
                        title: "Reset Scale back to automatic threshold",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            let changed = {
                                let mut st = inner_rs.borrow_mut();
                                let entry = st.tabs.entry(tid_rs.clone()).or_default();
                                reset_pane_scale_to_auto(entry, &pid_rs)
                            };
                            if changed {
                                let mut r = rev_rs;
                                let n = r.peek().wrapping_add(1);
                                r.set(n);
                                DisplayMountHost::bump_revision_global();
                            }
                        },
                        "↺ Reset Scale"
                    }
                }
                if text_zoom_pct != 100 {
                    button {
                        r#type: "button",
                        class: "zoom-pane-reset-text shrink-0 h-5 px-1.5 rounded-[5px] border border-purple/55 bg-purple/12 text-purple text-[10.5px] font-mono font-medium cursor-pointer hover:bg-purple/22 whitespace-nowrap",
                        "data-pane-reset-text-zoom": "yes",
                        "data-text-zoom-pct": "{text_zoom_pct}",
                        title: "Text Zoom {text_zoom_pct}% · click to reset text Zoom",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            let changed = {
                                let mut st = inner_rz.borrow_mut();
                                let def_tz = st.settings.text_zoom_pct();
                                let entry = st.tabs.entry(tid_rz.clone()).or_default();
                                reset_pane_text_zoom(entry, &pid_rz, def_tz)
                            };
                            if changed {
                                let mut r = rev_rz;
                                let n = r.peek().wrapping_add(1);
                                r.set(n);
                                DisplayMountHost::bump_revision_global();
                            }
                        },
                        "↺ Reset Zoom ({text_zoom_pct}%)"
                    }
                }
            }
        }
    }

    fn render_elevated_header_slot(
        &self,
        tab_id: &str,
        pane_id: &str,
        host_ops: &DisplayHostOps,
    ) -> Element {
        let _ = self.rev.read();
        let text_zoom_pct = {
            let st = self.inner.borrow();
            let def_tz = st.settings.text_zoom_pct();
            st.tabs
                .get(tab_id)
                .map(|t| current_pane_text_zoom_pct(t, pane_id, def_tz))
                .unwrap_or(def_tz)
        };
        let tid = tab_id.to_owned();
        let pid = pane_id.to_owned();
        let inner = self.inner.clone();
        let rev = self.rev;
        let ops = host_ops.clone();

        let tid_rz = tab_id.to_owned();
        let pid_rz = pane_id.to_owned();
        let inner_rz = self.inner.clone();
        let rev_rz = self.rev;

        rsx! {
            div {
                class: "zoom-focus-bar shrink-0 h-7 px-3 flex items-center justify-between gap-2 bg-blue/12 border-b border-blue/40 text-[11.5px] text-fg",
                "data-proto-zoom": "yes",
                "data-focus-pane": "{pid}",
                div { class: "flex items-center gap-2 min-w-0",
                    span { class: "inline-flex items-center gap-1.5 font-medium text-blue shrink-0",
                        "1:1 Focus (Zoom)"
                    }
                    span { class: "hidden sm:inline text-faint text-[11px] truncate",
                        "Alt+Wheel refines text · Shift+Wheel or Esc returns to Scale"
                    }
                }
                div { class: "flex items-center gap-1.5 shrink-0",
                    if text_zoom_pct != 100 {
                        button {
                            r#type: "button",
                            class: "zoom-focus-reset-text shrink-0 inline-flex items-center gap-1 h-5 px-2 rounded-md border border-purple/55 bg-purple/15 text-purple text-[11px] font-mono cursor-pointer hover:bg-purple/25",
                            "data-focus-reset-text-zoom": "yes",
                            "data-pane-reset-text-zoom": "yes",
                            title: "Reset text Zoom back to default",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                let changed = {
                                    let mut st = inner_rz.borrow_mut();
                                    let def_tz = st.settings.text_zoom_pct();
                                    let entry = st.tabs.entry(tid_rz.clone()).or_default();
                                    reset_pane_text_zoom(entry, &pid_rz, def_tz)
                                };
                                if changed {
                                    let mut r = rev_rz;
                                    let n = r.peek().wrapping_add(1);
                                    r.set(n);
                                    DisplayMountHost::bump_revision_global();
                                }
                            },
                            "↺ Reset Zoom ({text_zoom_pct}%)"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "zoom-focus-back shrink-0 inline-flex items-center gap-1.5 h-5 px-2 rounded-md border border-blue/50 bg-card text-fg text-[11px] cursor-pointer hover:border-blue",
                        title: "Return to Scale slot (Esc)",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            let immediate = prefers_reduced_motion();
                            let should_focus = {
                                let mut st = inner.borrow_mut();
                                if let Some(entry) = st.tabs.get_mut(&tid) {
                                    if entry.focus_pane.is_some() {
                                        entry.anim_gen = entry.anim_gen.wrapping_add(1);
                                        if immediate {
                                            entry.focus_pane = None;
                                            entry.focus_origin_rect = None;
                                            entry.focus_exiting = false;
                                            true
                                        } else {
                                            entry.focus_exiting = true;
                                            false
                                        }
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                }
                            };
                            if should_focus {
                                (ops.focus_workspace_container)();
                            }
                            let mut r = rev;
                            let n = r.peek().wrapping_add(1);
                            r.set(n);
                            DisplayMountHost::bump_revision_global();
                        },
                        "Back to Scale"
                        span { class: "kbd", "Esc" }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::keymap::{CORE_BINDINGS, CoreCommand, KeyDispatch, KeyEventCtx, KeymapRegistry};

    #[test]
    fn zoom_keymap_has_only_per_pane_and_focus_bindings_and_retires_global_chords() {
        let reg = KeymapRegistry::from_bindings(CORE_BINDINGS, ZOOM_KEY_BINDINGS)
            .expect("zoom keymap must have zero collisions with core");
        let on: HashSet<String> = [FLAG.to_owned()].into_iter().collect();
        let off: HashSet<String> = HashSet::new();

        // Flag OFF: zero zoom help entries and per-pane chords are Unhandled.
        assert!(reg.active_help_entries(&off).is_empty());
        let ev_in = KeyEventCtx {
            ctrl: true,
            alt: true,
            code: "BracketRight".into(),
            key: "]".into(),
            ..Default::default()
        };
        assert_eq!(reg.resolve(&ev_in, InputPolicy::Normal, None, &off), KeyDispatch::Unhandled);

        // Retired global chords (Ctrl+Alt+0, Ctrl+Alt++, Ctrl+Alt+-) MUST NOT dispatch!
        for (code, key) in [
            ("Digit0", "0"),
            ("Numpad0", "0"),
            ("Equal", "="),
            ("NumpadAdd", "+"),
            ("Minus", "-"),
            ("NumpadSubtract", "-"),
        ] {
            let ev = KeyEventCtx {
                ctrl: true,
                alt: true,
                code: code.into(),
                key: key.into(),
                ..Default::default()
            };
            assert_eq!(
                reg.resolve(&ev, InputPolicy::Normal, Some(FLAG), &on),
                KeyDispatch::Unhandled,
                "retired global chord Ctrl+Alt+{code} must be Unhandled"
            );
        }

        // Remaining per-pane Scale + 1:1 Focus chords resolve uniquely in Normal policy.
        assert_eq!(reg.active_help_entries(&on).len(), 5);
        for (code, key, expected_cmd) in [
            ("BracketRight", "]", "workspace-zoom.pane-step-in"),
            ("BracketLeft", "[", "workspace-zoom.pane-step-out"),
            ("Backslash", "\\", "workspace-zoom.pane-reset"),
            ("Enter", "Enter", "workspace-zoom.toggle-focus"),
            ("NumpadEnter", "Enter", "workspace-zoom.toggle-focus"),
        ] {
            let ev = KeyEventCtx {
                ctrl: true,
                alt: true,
                code: code.into(),
                key: key.into(),
                ..Default::default()
            };
            assert_eq!(
                reg.resolve(&ev, InputPolicy::Normal, Some(FLAG), &on),
                KeyDispatch::Feature { flag: FLAG, command_id: expected_cmd }
            );
        }

        // Core Alt+-, Alt+[, Alt+], Alt+\ stay strictly core commands in Normal policy.
        assert_eq!(
            reg.resolve(
                &KeyEventCtx { alt: true, code: "Minus".into(), key: "-".into(), ..Default::default() },
                InputPolicy::Normal,
                Some(FLAG),
                &on
            ),
            KeyDispatch::Core(CoreCommand::PaneSplitCol)
        );
        assert_eq!(
            reg.resolve(
                &KeyEventCtx { alt: true, code: "Backslash".into(), key: "\\".into(), ..Default::default() },
                InputPolicy::Normal,
                Some(FLAG),
                &on
            ),
            KeyDispatch::Core(CoreCommand::PaneSplitRow)
        );
        assert_eq!(
            reg.resolve(
                &KeyEventCtx { alt: true, code: "BracketLeft".into(), key: "[".into(), ..Default::default() },
                InputPolicy::Normal,
                Some(FLAG),
                &on
            ),
            KeyDispatch::Core(CoreCommand::PanePrev)
        );
        assert_eq!(
            reg.resolve(
                &KeyEventCtx { alt: true, code: "BracketRight".into(), key: "]".into(), ..Default::default() },
                InputPolicy::Normal,
                Some(FLAG),
                &on
            ),
            KeyDispatch::Core(CoreCommand::PaneNext)
        );

        // Escape in ElevatedFocus exits 1:1 Focus cleanly (never triggers core.escape).
        let ev_esc = KeyEventCtx {
            code: "Escape".into(),
            key: "Escape".into(),
            ..Default::default()
        };
        assert_eq!(
            reg.resolve(&ev_esc, InputPolicy::ElevatedFocus, Some(FLAG), &on),
            KeyDispatch::Feature { flag: FLAG, command_id: "workspace-zoom.exit-focus" }
        );
    }
}
