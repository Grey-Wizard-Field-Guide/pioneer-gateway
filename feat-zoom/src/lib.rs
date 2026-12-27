//! Isolated pure-Rust Workspace Zoom prototype crate (`workspace-zoom`).
//!
//! Pure Per-Pane HUD Zoom: every split pane and floating pane owns its own independent scale
//! (`100%` default; `40%..=150%` in `10%` steps), with zero competing workspace-wide scale
//! transform. Only squeezed split panes auto-fit down to the configured readable floor while
//! roomy hero panes stay crisp `100%` and never pop.
//!
//! Depends strictly on `feature-slots`, `serde`, and `serde_json` — zero direct imports of
//! `host`, `chat`, `wire`, `sandbox`, Dioxus, `web-sys`, or sibling `feat-*` crates. Compiles
//! cleanly to both native (`host`) and `wasm32-unknown-unknown` (`chat`).

use std::collections::{HashMap, HashSet};

use feature_slots::{
    FeatureError, FeatureHandler, FeatureIntent, FeatureManifest, FeatureRpcRequest,
    FeatureRpcResponse, FeatureSettingKind, FeatureSettingOption, FeatureSettingSpec,
    FeatureTier, HostDoors, RoundTableMetadata, UiSurface,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Canonical prototype flag slug (`Settings -> Advanced -> Prototypes`).
pub const FLAG: &str = "workspace-zoom";
/// Key under `state/features/workspace-zoom.json` storing validated `ZoomSettings`.
pub const SETTINGS_KEY: &str = "settings";

/// Minimum virtual pane width (px) preserved by Workspace Zoom before auto-fitting.
pub const ZOOM_MIN_W: f64 = 380.0;
/// Minimum virtual pane height (px) preserved by Workspace Zoom before auto-fitting.
pub const ZOOM_MIN_H: f64 = 300.0;
/// Lowest configurable readable zoom floor (40%).
pub const ZOOM_FLOOR_MIN: f64 = 0.40;
/// Highest configurable readable zoom floor (60%).
pub const ZOOM_FLOOR_MAX: f64 = 0.60;
/// Allowed discrete floor percentages persisted in `ZoomSettings.min_zoom_floor_pct`.
pub const ALLOWED_FLOOR_PCTS: &[u32] = &[40, 50, 60];
/// Minimum per-pane scale percentage (`40%`).
pub const PANE_ZOOM_MIN_PCT: u16 = 40;
/// Maximum per-pane scale percentage (`150%`).
pub const PANE_ZOOM_MAX_PCT: u16 = 150;
/// Discrete per-pane zoom steps (`40%` to `150%` in `10%` steps).
pub const PANE_ZOOM_STEPS_PCT: &[u16] = &[40, 50, 60, 70, 80, 90, 100, 110, 120, 130, 140, 150];
/// Maximum stage pan expansion multiplier relative to the viewport size.
pub const STAGE_MAX_MULT: f64 = 8.0;
/// Absolute upper pixel cap for stage pan expansion in either dimension.
pub const STAGE_MAX_ABS_PX: f64 = 16_384.0;

pub const DEFAULT_BEHAVIOR_OPTIONS: &[FeatureSettingOption] = &[
    FeatureSettingOption {
        value: "auto_fit",
        label: "Auto-fit squeezed panes",
        detail: "Automatically scales only narrow or short split panes down to fit their slot, leaving roomy panes at 100%.",
    },
    FeatureSettingOption {
        value: "manual_only",
        label: "Manual only (100%)",
        detail: "Keeps every pane at 100% until you zoom a pane yourself or click Fit all panes.",
    },
];

pub const ZOOM_SETTINGS: &[FeatureSettingSpec] = &[
    FeatureSettingSpec {
        key: "default_behavior",
        label: "Default zoom behavior",
        description: "Controls whether squeezed split panes auto-fit or stay at 100% until you zoom them.",
        kind: FeatureSettingKind::Select {
            default: "auto_fit",
            options: DEFAULT_BEHAVIOR_OPTIONS,
        },
    },
    FeatureSettingSpec {
        key: "min_zoom_floor_pct",
        label: "Minimum readable zoom floor",
        description: "Squeezed panes stop auto-scaling at this floor and switch to smooth panning so text stays legible.",
        kind: FeatureSettingKind::IntRange {
            default: 40,
            min: 40,
            max: 60,
            presets: &[40, 50, 60],
        },
    },
];

/// Static manifest registered with the host feature router and verified against `wire::devflags`.
pub const ZOOM_MANIFEST: FeatureManifest = FeatureManifest {
    flag: FLAG,
    label: "Workspace Zoom",
    summary: "Keep 9 to 16+ split chats visible together at readable zoom with 1:1 Focus.",
    tier: FeatureTier::Prototype,
    owner_story: "workspace-zoom",
    surfaces: &[
        UiSurface::TopBar,
        UiSurface::WorkspacePane,
        UiSurface::Overlay,
        UiSurface::Settings,
    ],
    conflicts_with: &[],
    settings: ZOOM_SETTINGS,
    corrupt_store_fallback: true,
    round_table: RoundTableMetadata {
        doors: &["feature_data"],
        resources_read: &["feature_data.workspace-zoom"],
        resources_written: &["feature_data.workspace-zoom"],
        source_crate: "feat-zoom",
    },
};

/// Persisted user settings for `workspace-zoom`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoomSettings {
    #[serde(default = "default_behavior_val")]
    pub default_behavior: String,
    #[serde(default = "default_floor_pct")]
    pub min_zoom_floor_pct: u32,
}

fn default_behavior_val() -> String {
    "auto_fit".to_owned()
}
fn default_floor_pct() -> u32 {
    40
}

impl Default for ZoomSettings {
    fn default() -> Self {
        Self {
            default_behavior: default_behavior_val(),
            min_zoom_floor_pct: default_floor_pct(),
        }
    }
}

impl ZoomSettings {
    /// Configured minimum readable zoom floor as a discrete integer percentage in `{40, 50, 60}`.
    pub fn floor_pct(&self) -> u16 {
        clamp_floor_pct(self.min_zoom_floor_pct) as u16
    }

    /// Configured minimum readable zoom floor as a finite fraction in `[0.40, 0.60]`.
    pub fn floor_scale(&self) -> f64 {
        (self.floor_pct() as f64 / 100.0).clamp(ZOOM_FLOOR_MIN, ZOOM_FLOOR_MAX)
    }

    /// Whether squeezed split panes auto-fit by default (`"auto_fit"` vs `"manual_only"`).
    pub fn default_auto_fit(&self) -> bool {
        self.default_behavior != "manual_only"
    }

    /// Clamp/normalize any out-of-range values to valid allowed defaults.
    pub fn normalized(&self) -> Self {
        let behavior = match self.default_behavior.as_str() {
            "auto_fit" | "manual_only" => self.default_behavior.clone(),
            _ => default_behavior_val(),
        };
        Self {
            default_behavior: behavior,
            min_zoom_floor_pct: clamp_floor_pct(self.min_zoom_floor_pct),
        }
    }
}

/// Clamp any integer percentage cleanly to the nearest allowed discrete floor `{40, 50, 60}`.
pub fn clamp_floor_pct(raw: u32) -> u32 {
    if raw <= 45 {
        40
    } else if raw <= 55 {
        50
    } else {
        60
    }
}

/// Strict `PUT /api/features/workspace-zoom/settings` patch payload rejecting unknown fields.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ZoomSettingsPatch {
    #[serde(default)]
    default_behavior: Option<Value>,
    #[serde(default)]
    min_zoom_floor_pct: Option<Value>,
}

/// Decode persisted settings from disk with strict single-key migration:
/// - If the JSON object contains the retired `"show_hover_callout"` key, strip ONLY that key.
/// - Deserialize strictly (`deny_unknown_fields`) and validate the exact same enum/range rules as
///   `PUT` (`default_behavior` in `{"auto_fit", "manual_only"}`, `min_zoom_floor_pct` in `{40, 50, 60}`).
/// - On any other unknown key, wrong JSON type, or out-of-range value, fall back to defaults with
///   `corrupt_fallback = true`.
pub fn decode_settings_from_disk(raw: Option<Value>) -> (ZoomSettings, bool) {
    let Some(mut v) = raw else {
        return (ZoomSettings::default(), false);
    };
    let Some(obj) = v.as_object_mut() else {
        return (ZoomSettings::default(), true);
    };
    obj.remove("show_hover_callout");
    let Ok(patch) = serde_json::from_value::<ZoomSettingsPatch>(v) else {
        return (ZoomSettings::default(), true);
    };
    let mut out = ZoomSettings::default();
    if let Some(val) = patch.default_behavior {
        let Some(s) = val.as_str() else {
            return (ZoomSettings::default(), true);
        };
        if matches!(s, "auto_fit" | "manual_only") {
            out.default_behavior = s.to_owned();
        } else {
            return (ZoomSettings::default(), true);
        }
    }
    if let Some(val) = patch.min_zoom_floor_pct {
        let Some(n) = val.as_u64() else {
            return (ZoomSettings::default(), true);
        };
        if val.is_f64() || !matches!(n, 40 | 50 | 60) {
            return (ZoomSettings::default(), true);
        }
        out.min_zoom_floor_pct = n as u32;
    }
    (out, false)
}

/// Strictly validate and apply a `PUT` settings patch (`400 Bad Request` on unknown keys including
/// retired `show_hover_callout`, wrong JSON types, invalid `default_behavior`, or
/// `min_zoom_floor_pct` outside `{40, 50, 60}`).
pub fn apply_settings_patch(
    current: &ZoomSettings,
    params: &Value,
) -> Result<ZoomSettings, FeatureError> {
    if !params.is_object() {
        return Err(FeatureError::InvalidInput {
            message: "settings update body must be a JSON object".into(),
        });
    }
    let patch: ZoomSettingsPatch =
        serde_json::from_value(params.clone()).map_err(|e| FeatureError::InvalidInput {
            message: format!("invalid workspace-zoom settings payload: {e}"),
        })?;
    let mut next = current.normalized();

    if let Some(val) = patch.default_behavior {
        let s = val.as_str().ok_or_else(|| FeatureError::InvalidInput {
            message: "default_behavior must be a string ('auto_fit' or 'manual_only')".into(),
        })?;
        match s {
            "auto_fit" | "manual_only" => next.default_behavior = s.to_owned(),
            other => {
                return Err(FeatureError::InvalidInput {
                    message: format!(
                        "invalid default_behavior '{other}' (expected 'auto_fit' or 'manual_only')"
                    ),
                });
            }
        }
    }

    if let Some(val) = patch.min_zoom_floor_pct {
        let n = val.as_u64().ok_or_else(|| FeatureError::InvalidInput {
            message: "min_zoom_floor_pct must be an integer in {40, 50, 60}".into(),
        })?;
        if val.is_f64() || !matches!(n, 40 | 50 | 60) {
            return Err(FeatureError::InvalidInput {
                message: format!("min_zoom_floor_pct must be one of 40, 50, or 60 (got {val})"),
            });
        }
        next.min_zoom_floor_pct = n as u32;
    }

    Ok(next)
}

/// Host-side pure [`FeatureHandler`] for `workspace-zoom`.
pub struct ZoomFeature;

/// Return the singleton host handler for `workspace-zoom`.
pub fn handler() -> &'static ZoomFeature {
    &ZoomFeature
}

impl FeatureHandler for ZoomFeature {
    fn manifest(&self) -> &'static FeatureManifest {
        &ZOOM_MANIFEST
    }

    fn handle_rpc(
        &self,
        doors: &dyn HostDoors,
        req: &FeatureRpcRequest,
    ) -> Result<FeatureRpcResponse, FeatureError> {
        match req.method.as_str() {
            "settings" => {
                let raw = doors.read_feature_data(&req.flag, SETTINGS_KEY)?;
                let (current, corrupt_fallback) = decode_settings_from_disk(raw);
                if req.params.is_null() {
                    return Ok(FeatureRpcResponse {
                        result: json!({
                            "flag": FLAG,
                            "schema": ZOOM_SETTINGS,
                            "values": current,
                            "corrupt_fallback": corrupt_fallback,
                        }),
                        intents: Vec::new(),
                    });
                }
                let updated = apply_settings_patch(&current, &req.params)?;
                let encoded = serde_json::to_value(&updated).map_err(|e| FeatureError::Internal {
                    message: format!("serialize zoom settings: {e}"),
                })?;
                Ok(FeatureRpcResponse {
                    result: json!({
                        "flag": FLAG,
                        "schema": ZOOM_SETTINGS,
                        "values": updated,
                    }),
                    intents: vec![FeatureIntent::SetFeatureData {
                        key: SETTINGS_KEY.to_owned(),
                        value: encoded,
                    }],
                })
            }
            other => Err(FeatureError::UnknownMethod {
                flag: req.flag.clone(),
                method: other.to_owned(),
            }),
        }
    }
}

/// Explicit per-pane zoom state so auto-fit, one-shot fit, and manual scales never collide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PaneScaleState {
    /// Follow `default_behavior`: auto-fits squeezed docked slots under `"auto_fit"`
    /// (with sub-floor stage panning), or stays `100%` under `"manual_only"`.
    #[default]
    Auto,
    /// Explicit one-shot fit on a docked pane (written by `Fit all panes` under `"manual_only"`):
    /// auto-fits squeezed slots down to `floor`, allows sub-floor stage panning, and collapses
    /// back to `Auto` once the slot widens to `100%`.
    Fit,
    /// Explicit user scale from [`PANE_ZOOM_STEPS_PCT`] (`40..=150` in `10%` steps) set by
    /// `Alt+Wheel`, `Ctrl+Alt+[/]`, popover `+/-`, or `Reset` on a squeezed pane.
    /// NEVER triggers stage pan expansion. Works on both docked and floating panes.
    Manual(u16),
}

/// Derived stage dimensions and panning state for one tab (`scale` is always `1.0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StageGeometry {
    pub stage_w: f64,
    pub stage_h: f64,
    pub pan_x: f64,
    pub pan_y: f64,
    pub use_tabs: bool,
    pub any_scaled: bool,
}

/// Full pure evaluation result of [`compute_per_pane_hud_zoom`] for one tab.
#[derive(Debug, Clone, PartialEq)]
pub struct PerPaneHudLayout {
    pub stage: StageGeometry,
    /// Per-docked-leaf computed auto-fit scale percentage (`floor_pct..=100`).
    pub auto_pcts: Vec<u16>,
    /// Per-docked-leaf effective scale percentage (`40..=150`).
    pub eff_pcts: Vec<u16>,
    /// Per-docked-leaf slot dimensions `(slot_w, slot_h)` evaluated at `(stage_w, stage_h)`.
    pub slot_sizes: Vec<(f64, f64)>,
    /// Per-floating-pane effective scale percentage (`40..=150`), keyed by pane ID.
    pub floating_eff_pcts: HashMap<String, u16>,
}

/// Pure ephemeral per-tab zoom state (never persisted to `SaveLayout` or `SetSettings`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TabZoomState {
    pub pane_scales: HashMap<String, PaneScaleState>,
    pub focus_pane: Option<String>,
    pub focus_origin_rect: Option<(f64, f64, f64, f64)>,
    pub focus_exiting: bool,
    pub anim_gen: u64,
    pub stage: Option<StageGeometry>,
    /// Cached latest computed auto-fit percentages for docked panes (used for instant command/badge actions).
    pub last_auto_pcts: HashMap<String, u16>,
    /// Cached latest computed effective percentages for docked and floating panes.
    pub last_eff_pcts: HashMap<String, u16>,
    /// Cached set of docked pane IDs on the most recent layout pass.
    pub last_docked_ids: HashSet<String>,
}

/// Snap any percentage to the nearest discrete step in [`PANE_ZOOM_STEPS_PCT`] (`40..=150` in `10%` steps).
pub fn nearest_pane_step(pct: u16) -> u16 {
    let clamped = pct.clamp(PANE_ZOOM_MIN_PCT, PANE_ZOOM_MAX_PCT);
    (((clamped + 5) / 10) * 10).clamp(PANE_ZOOM_MIN_PCT, PANE_ZOOM_MAX_PCT)
}

/// Step a per-pane scale percentage cleanly along [`PANE_ZOOM_STEPS_PCT`] (`40..=150`).
pub fn step_pane_zoom_pct(current_pct: u16, dir_in: bool) -> u16 {
    let cur = current_pct.clamp(PANE_ZOOM_MIN_PCT, PANE_ZOOM_MAX_PCT);
    if dir_in {
        PANE_ZOOM_STEPS_PCT
            .iter()
            .copied()
            .find(|&s| s > cur)
            .unwrap_or(PANE_ZOOM_MAX_PCT)
    } else {
        PANE_ZOOM_STEPS_PCT
            .iter()
            .rev()
            .copied()
            .find(|&s| s < cur)
            .unwrap_or(PANE_ZOOM_MIN_PCT)
    }
}

/// Compute raw auto-fit percentage for a single docked leaf equation at `(w, h)`.
fn leaf_auto_pct(
    leaf: (f64, f64, f64, f64),
    stage_w: f64,
    stage_h: f64,
    floor: f64,
    floor_u16: u16,
) -> (u16, (f64, f64)) {
    let (fw, cw, fh, ch) = leaf;
    let slot_w = if fw.is_finite() && cw.is_finite() {
        (fw * stage_w + cw).max(0.0)
    } else {
        0.0
    };
    let slot_h = if fh.is_finite() && ch.is_finite() {
        (fh * stage_h + ch).max(0.0)
    } else {
        0.0
    };
    let raw = (slot_w / ZOOM_MIN_W).min(slot_h / ZOOM_MIN_H);
    let auto_pct = if !raw.is_finite() || slot_w <= 0.0 || slot_h <= 0.0 {
        100u16
    } else {
        let scaled = raw.clamp(floor, 1.0) * 100.0;
        if !scaled.is_finite() {
            100u16
        } else {
            let raw_pct = scaled.round() as u16;
            raw_pct.clamp(floor_u16, 100)
        }
    };
    (auto_pct, (slot_w, slot_h))
}

/// Compute per-leaf auto-fit percentages directly against an unexpanded viewport `area`.
pub fn compute_auto_pcts_at_area(
    leaves: &[(f64, f64, f64, f64)],
    area: (f64, f64),
    floor_pct: u32,
) -> Vec<u16> {
    let floor_u16 = clamp_floor_pct(floor_pct) as u16;
    let floor = (floor_u16 as f64 / 100.0).clamp(ZOOM_FLOOR_MIN, ZOOM_FLOOR_MAX);
    let aw = if area.0.is_finite() && area.0 > 0.0 { area.0 } else { 0.0 };
    let ah = if area.1.is_finite() && area.1 > 0.0 { area.1 } else { 0.0 };
    if aw <= 1.0 || ah <= 1.0 {
        return vec![100; leaves.len()];
    }
    leaves
        .iter()
        .map(|&leaf| leaf_auto_pct(leaf, aw, ah, floor, floor_u16).0)
        .collect()
}

/// Compute pure per-pane HUD zoom geometry for docked leaves and floating panes inside `area`.
///
/// - Never produces a workspace-wide scale transform (`scale` is always `1.0`).
/// - Only docked panes in `PaneScaleState::Fit` or (`PaneScaleState::Auto` with `default_auto_fit`)
///   participate in sub-floor stage panning; `PaneScaleState::Manual(_)` never triggers stage pan.
/// - Strictly guards divisors (`fw > 1e-4`, `fh > 1e-4`, finite checks) and caps stage size by
///   both [`STAGE_MAX_MULT`] (`8x`) and [`STAGE_MAX_ABS_PX`] (`16,384 px`).
/// - `use_tabs` is `false` iff any docked pane has `eff_pct != 100` or `focus_active` is `true`;
///   otherwise falls back to the workspace layout's own `squeezed`.
pub fn compute_per_pane_hud_zoom(
    docked_pane_ids: &[String],
    leaves: &[(f64, f64, f64, f64)],
    floating_pane_ids: &[String],
    squeezed: bool,
    area: (f64, f64),
    floor_pct: u32,
    default_auto_fit: bool,
    pane_scales: &HashMap<String, PaneScaleState>,
    focus_active: bool,
) -> PerPaneHudLayout {
    let floor_u16 = clamp_floor_pct(floor_pct) as u16;
    let floor = (floor_u16 as f64 / 100.0).clamp(ZOOM_FLOOR_MIN, ZOOM_FLOOR_MAX);
    let aw = if area.0.is_finite() && area.0 > 0.0 { area.0 } else { 0.0 };
    let ah = if area.1.is_finite() && area.1 > 0.0 { area.1 } else { 0.0 };

    let mut floating_eff_pcts = HashMap::with_capacity(floating_pane_ids.len());
    for fpid in floating_pane_ids {
        let pct = match pane_scales.get(fpid).copied().unwrap_or(PaneScaleState::Auto) {
            PaneScaleState::Manual(p) => nearest_pane_step(p),
            PaneScaleState::Auto | PaneScaleState::Fit => 100,
        };
        floating_eff_pcts.insert(fpid.clone(), pct);
    }

    if aw <= 1.0 || ah <= 1.0 || leaves.is_empty() {
        let n = leaves.len();
        let any_floating_scaled = floating_eff_pcts.values().any(|&p| p != 100);
        return PerPaneHudLayout {
            stage: StageGeometry {
                stage_w: aw,
                stage_h: ah,
                pan_x: 0.0,
                pan_y: 0.0,
                use_tabs: if focus_active { false } else { squeezed },
                any_scaled: any_floating_scaled,
            },
            auto_pcts: vec![100; n],
            eff_pcts: vec![100; n],
            slot_sizes: vec![(0.0, 0.0); n],
            floating_eff_pcts,
        };
    }

    let max_stage_w = (aw * STAGE_MAX_MULT).min(STAGE_MAX_ABS_PX).max(aw);
    let max_stage_h = (ah * STAGE_MAX_MULT).min(STAGE_MAX_ABS_PX).max(ah);
    let min_phys_w = ZOOM_MIN_W * floor;
    let min_phys_h = ZOOM_MIN_H * floor;

    let mut max_req_w = aw;
    let mut max_req_h = ah;
    for (i, &(fw, cw, fh, ch)) in leaves.iter().enumerate() {
        let state_i = docked_pane_ids
            .get(i)
            .and_then(|pid| pane_scales.get(pid))
            .copied()
            .unwrap_or(PaneScaleState::Auto);
        let participates = matches!(state_i, PaneScaleState::Fit)
            || (matches!(state_i, PaneScaleState::Auto) && default_auto_fit);
        if !participates {
            continue;
        }
        if fw.is_finite() && cw.is_finite() && fw > 1e-4 {
            let req_w = ((min_phys_w - cw).max(1.0)) / fw;
            if req_w.is_finite() {
                max_req_w = max_req_w.max(req_w);
            }
        }
        if fh.is_finite() && ch.is_finite() && fh > 1e-4 {
            let req_h = ((min_phys_h - ch).max(1.0)) / fh;
            if req_h.is_finite() {
                max_req_h = max_req_h.max(req_h);
            }
        }
    }

    let stage_w = if max_req_w.is_finite() {
        aw.max(max_req_w).min(max_stage_w)
    } else {
        aw
    };
    let stage_h = if max_req_h.is_finite() {
        ah.max(max_req_h).min(max_stage_h)
    } else {
        ah
    };
    let pan_x = (stage_w - aw).max(0.0);
    let pan_y = (stage_h - ah).max(0.0);

    let mut auto_pcts = Vec::with_capacity(leaves.len());
    let mut eff_pcts = Vec::with_capacity(leaves.len());
    let mut slot_sizes = Vec::with_capacity(leaves.len());

    for (i, &leaf) in leaves.iter().enumerate() {
        let (auto_pct, slot_size) = leaf_auto_pct(leaf, stage_w, stage_h, floor, floor_u16);
        let state_i = docked_pane_ids
            .get(i)
            .and_then(|pid| pane_scales.get(pid))
            .copied()
            .unwrap_or(PaneScaleState::Auto);
        let eff_pct = match state_i {
            PaneScaleState::Manual(p) => nearest_pane_step(p),
            PaneScaleState::Fit => auto_pct,
            PaneScaleState::Auto => {
                if default_auto_fit {
                    auto_pct
                } else {
                    100
                }
            }
        };
        auto_pcts.push(auto_pct);
        eff_pcts.push(eff_pct);
        slot_sizes.push(slot_size);
    }

    let any_docked_scaled = eff_pcts.iter().any(|&p| p != 100);
    let any_floating_scaled = floating_eff_pcts.values().any(|&p| p != 100);
    let use_tabs = if any_docked_scaled || focus_active {
        false
    } else {
        squeezed
    };

    PerPaneHudLayout {
        stage: StageGeometry {
            stage_w,
            stage_h,
            pan_x,
            pan_y,
            use_tabs,
            any_scaled: any_docked_scaled || any_floating_scaled,
        },
        auto_pcts,
        eff_pcts,
        slot_sizes,
        floating_eff_pcts,
    }
}

/// Normalize stale `Manual(100)` or `Fit` entries back to absent (`Auto`) once a docked slot
/// widens to `auto_pct == 100`, and drop redundant `Manual(100)` / `Fit` / `Auto` entries on
/// floating panes.
pub fn normalize_pane_scales_on_resize(
    tab: &mut TabZoomState,
    docked_pane_ids: &[String],
    auto_pcts: &[u16],
    floating_pane_ids: &[String],
) -> bool {
    let mut changed = false;
    for (pid, &auto_pct) in docked_pane_ids.iter().zip(auto_pcts.iter()) {
        if auto_pct == 100
            && matches!(
                tab.pane_scales.get(pid),
                Some(PaneScaleState::Manual(100) | PaneScaleState::Fit | PaneScaleState::Auto)
            )
        {
            tab.pane_scales.remove(pid);
            changed = true;
        }
    }
    for fpid in floating_pane_ids {
        if matches!(
            tab.pane_scales.get(fpid),
            Some(PaneScaleState::Manual(100) | PaneScaleState::Fit | PaneScaleState::Auto)
        ) {
            tab.pane_scales.remove(fpid);
            changed = true;
        }
    }
    changed
}

/// Read the latest effective percentage for `pane_id`, preferring any immediately written
/// `PaneScaleState::Manual(p)` so consecutive rapid keypresses or wheel ticks never drop steps.
pub fn current_pane_eff_pct(tab: &TabZoomState, pane_id: &str, default_auto_fit: bool) -> u16 {
    match tab.pane_scales.get(pane_id).copied().unwrap_or(PaneScaleState::Auto) {
        PaneScaleState::Manual(p) => nearest_pane_step(p),
        PaneScaleState::Fit => tab.last_auto_pcts.get(pane_id).copied().unwrap_or(100),
        PaneScaleState::Auto => {
            if default_auto_fit && tab.last_docked_ids.contains(pane_id) {
                tab.last_auto_pcts.get(pane_id).copied().unwrap_or(100)
            } else {
                100
            }
        }
    }
}

/// Apply an explicit manual scale percentage (`40..=150` snapped to `10%` steps) to `pane_id`.
/// Removes the entry when `target_pct == 100` on an unsqueezed docked pane, a floating pane, or
/// under `manual_only`; stores `Manual(100)` when resetting a currently squeezed docked pane under
/// `auto_fit`.
pub fn set_pane_manual_scale(
    tab: &mut TabZoomState,
    pane_id: &str,
    target_pct: u16,
    is_docked: bool,
    auto_pct: u16,
    default_auto_fit: bool,
) -> bool {
    let snapped = nearest_pane_step(target_pct);
    let prev = tab.pane_scales.get(pane_id).copied();
    let next = if snapped == 100 {
        if is_docked && default_auto_fit && auto_pct < 100 {
            Some(PaneScaleState::Manual(100))
        } else {
            None
        }
    } else {
        Some(PaneScaleState::Manual(snapped))
    };
    if prev == next {
        return false;
    }
    match next {
        Some(state) => {
            tab.pane_scales.insert(pane_id.to_owned(), state);
        }
        None => {
            tab.pane_scales.remove(pane_id);
        }
    }
    true
}

/// Reset a single pane cleanly to `100%` (storing `Manual(100)` if currently squeezed under
/// `auto_fit`, or removing its entry otherwise).
pub fn reset_pane_to_100(
    tab: &mut TabZoomState,
    pane_id: &str,
    is_docked: bool,
    auto_pct: u16,
    default_auto_fit: bool,
) -> bool {
    set_pane_manual_scale(tab, pane_id, 100, is_docked, auto_pct, default_auto_fit)
}

/// One-shot **`Fit all panes`** action on the active tab:
/// - Under `auto_fit`: clears all `pane_scales` so squeezed docked panes return to `Auto` and
///   roomy panes (plus floats) stay `100%`.
/// - Under `manual_only`: sets `PaneScaleState::Fit` on squeezed docked panes (`auto_pct < 100`)
///   and clears unsqueezed docked panes and floats to `Auto` (`100%`).
pub fn fit_all_panes_in_tab(
    tab: &mut TabZoomState,
    docked_pane_ids: &[String],
    auto_pcts_at_area: &[u16],
    default_auto_fit: bool,
) {
    tab.pane_scales.clear();
    if !default_auto_fit {
        for (pid, &auto_pct) in docked_pane_ids.iter().zip(auto_pcts_at_area.iter()) {
            if auto_pct < 100 {
                tab.pane_scales.insert(pid.clone(), PaneScaleState::Fit);
            }
        }
    }
    tab.stage = None;
}

/// One-shot **`Reset all to 100%`** action on the active tab:
/// - Clears all manual/fit scales.
/// - Under `auto_fit`: marks every currently squeezed docked pane (`auto_pct < 100`) with
///   `Manual(100)` so every pane renders at `100%` with zero header badges and `use_tabs` falls
///   back to `layout.squeezed`.
/// - Under `manual_only`: leaves `pane_scales` empty.
pub fn reset_all_panes_to_100(
    tab: &mut TabZoomState,
    docked_pane_ids: &[String],
    auto_pcts_at_area: &[u16],
    default_auto_fit: bool,
) {
    tab.pane_scales.clear();
    if default_auto_fit {
        for (pid, &auto_pct) in docked_pane_ids.iter().zip(auto_pcts_at_area.iter()) {
            if auto_pct < 100 {
                tab.pane_scales.insert(pid.clone(), PaneScaleState::Manual(100));
            }
        }
    }
    tab.stage = None;
}

/// Prune stale pane IDs (including closed focus targets) inside a single tab.
/// `live_pane_ids` MUST include both docked and floating panes so floating pane scales persist.
pub fn reconcile_tab(tab: &mut TabZoomState, live_pane_ids: &[String]) -> bool {
    let mut changed = false;
    let before = tab.pane_scales.len();
    tab.pane_scales
        .retain(|pid, _| live_pane_ids.iter().any(|live| live == pid));
    if tab.pane_scales.len() != before {
        changed = true;
    }
    tab.last_eff_pcts
        .retain(|pid, _| live_pane_ids.iter().any(|live| live == pid));
    tab.last_auto_pcts
        .retain(|pid, _| live_pane_ids.iter().any(|live| live == pid));
    tab.last_docked_ids
        .retain(|pid| live_pane_ids.iter().any(|live| live == pid));
    if let Some(ref fp) = tab.focus_pane {
        if !live_pane_ids.iter().any(|live| live == fp) {
            tab.focus_pane = None;
            tab.focus_origin_rect = None;
            tab.focus_exiting = false;
            tab.anim_gen = tab.anim_gen.wrapping_add(1);
            changed = true;
        }
    }
    changed
}

/// Prune closed tabs completely and reconcile every remaining tab's live pane IDs (both docked
/// and floating panes across active and background tabs).
pub fn reconcile_all_tabs(
    tabs: &mut HashMap<String, TabZoomState>,
    live_tabs: &HashMap<String, Vec<String>>,
) -> bool {
    let mut changed = false;
    let before_tabs = tabs.len();
    tabs.retain(|tid, _| live_tabs.contains_key(tid));
    if tabs.len() != before_tabs {
        changed = true;
    }
    for (tid, tab) in tabs.iter_mut() {
        if let Some(live_panes) = live_tabs.get(tid) {
            if reconcile_tab(tab, live_panes) {
                changed = true;
            }
        }
    }
    changed
}

/// Compute centered `1:1 Focus` modal rectangle (`88% x 90%`, clamped neatly inside viewport).
pub fn elevated_focus_rect(area: (f64, f64)) -> (f64, f64, f64, f64) {
    let aw = if area.0.is_finite() { area.0.max(0.0) } else { 0.0 };
    let ah = if area.1.is_finite() { area.1.max(0.0) } else { 0.0 };
    let max_w = (aw - 24.0).max(0.0);
    let max_h = (ah - 24.0).max(0.0);
    let min_w = 320.0f64.min(max_w);
    let min_h = 280.0f64.min(max_h);
    let w = (aw * 0.88).clamp(min_w, max_w);
    let h = (ah * 0.90).clamp(min_h, max_h);
    let x = ((aw - w) * 0.5).max(8.0);
    let y = ((ah - h) * 0.5).max(8.0);
    (x, y, w, h)
}

/// Pure `LayoutSaveFilter` helper (zero `wire` dependency): each tab is represented by
/// `(tab_id, focused_pane, rest_fingerprint)` where `rest_fingerprint` encodes everything on the
/// tab EXCEPT `focused`. Returns `true` ONLY if something other than transient `focused` inside a
/// zoomed tab changed!
pub fn layout_differs_beyond_zoom_focus(
    prev_active: &str,
    next_active: &str,
    prev_tabs: &[(String, String, String)],
    next_tabs: &[(String, String, String)],
    zoomed_tabs: &HashSet<String>,
) -> bool {
    if prev_active != next_active || prev_tabs.len() != next_tabs.len() {
        return true;
    }
    for ((pid, pfoc, prest), (nid, nfoc, nrest)) in prev_tabs.iter().zip(next_tabs.iter()) {
        if pid != nid || prest != nrest {
            return true;
        }
        if pfoc != nfoc && !zoomed_tabs.contains(nid) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| (*s).to_owned()).collect()
    }

    fn grid_leaves(cols: usize, rows: usize) -> Vec<(f64, f64, f64, f64)> {
        let fw = 1.0 / cols as f64;
        let fh = 1.0 / rows as f64;
        vec![(fw, -4.0, fh, -4.0); cols * rows]
    }

    #[test]
    fn asymmetric_three_pane_split_keeps_hero_100_and_auto_fits_narrow_panes() {
        // 1180 x 800 viewport split into 644 | 268 | 268
        // Hero: 644/1180 ≈ 0.54576, two narrow right columns: 268/1180 ≈ 0.22712 each.
        let docked = ids(&["hero", "narrow1", "narrow2"]);
        let leaves = vec![
            (644.0 / 1180.0, 0.0, 1.0, 0.0),
            (268.0 / 1180.0, 0.0, 1.0, 0.0),
            (268.0 / 1180.0, 0.0, 1.0, 0.0),
        ];
        let res = compute_per_pane_hud_zoom(
            &docked,
            &leaves,
            &[],
            true,
            (1180.0, 800.0),
            40,
            true,
            &HashMap::new(),
            false,
        );
        assert_eq!(res.eff_pcts[0], 100, "hero pane must stay crisp 100%");
        assert_eq!(res.auto_pcts[0], 100);
        // 268 / 380 = 0.70526 -> 71%
        assert!((70..=71).contains(&res.eff_pcts[1]), "narrow1={}", res.eff_pcts[1]);
        assert!((70..=71).contains(&res.eff_pcts[2]), "narrow2={}", res.eff_pcts[2]);
        assert!(!res.stage.use_tabs);
        assert!(res.stage.any_scaled);
        assert_eq!(res.stage.pan_x, 0.0);
        assert_eq!(res.stage.pan_y, 0.0);
        assert_eq!(res.stage.stage_w, 1180.0);
        assert_eq!(res.stage.stage_h, 800.0);
    }

    #[test]
    fn widening_narrow_pane_back_to_roomy_restores_100_and_normalizes_state() {
        let docked = ids(&["p1", "p2"]);
        let narrow_leaves = vec![(0.75, -2.0, 1.0, 0.0), (0.25, -2.0, 1.0, 0.0)];
        let wide_leaves = vec![(0.5, -2.0, 1.0, 0.0), (0.5, -2.0, 1.0, 0.0)];
        let mut tab = TabZoomState::default();

        // Under manual_only, Fit scales narrow p2, then widening to 50/50 at 1200px collapses Fit -> Auto (absent).
        let auto_narrow = compute_auto_pcts_at_area(&narrow_leaves, (1200.0, 800.0), 40);
        fit_all_panes_in_tab(&mut tab, &docked, &auto_narrow, false);
        assert_eq!(tab.pane_scales.get("p2"), Some(&PaneScaleState::Fit));
        assert!(!tab.pane_scales.contains_key("p1"));

        let res_narrow = compute_per_pane_hud_zoom(
            &docked,
            &narrow_leaves,
            &[],
            true,
            (1200.0, 800.0),
            40,
            false,
            &tab.pane_scales,
            false,
        );
        assert_eq!(res_narrow.eff_pcts[0], 100);
        assert!(res_narrow.eff_pcts[1] < 100);

        // Widen p2 to 600px (>= 380px): auto_pct becomes 100 and normalization clears Fit & Manual(100).
        tab.pane_scales.insert("p1".into(), PaneScaleState::Manual(100));
        let res_wide = compute_per_pane_hud_zoom(
            &docked,
            &wide_leaves,
            &[],
            false,
            (1200.0, 800.0),
            40,
            false,
            &tab.pane_scales,
            false,
        );
        assert_eq!(res_wide.auto_pcts, vec![100, 100]);
        assert_eq!(res_wide.eff_pcts, vec![100, 100]);
        assert!(normalize_pane_scales_on_resize(&mut tab, &docked, &res_wide.auto_pcts, &[]));
        assert!(tab.pane_scales.is_empty());
    }

    #[test]
    fn manual_40_never_expands_stage_while_fit_on_sub_floor_pane_expands_stage() {
        // 4 columns at 500px wide -> 125px each < min_phys_w (380 * 0.50 = 190px at 50% floor).
        let docked = ids(&["p1", "p2", "p3", "p4"]);
        let leaves = grid_leaves(4, 1);

        // Manual(40) under manual_only: NEVER expands stage!
        let mut manual_scales = HashMap::new();
        manual_scales.insert("p1".into(), PaneScaleState::Manual(40));
        let res_manual = compute_per_pane_hud_zoom(
            &docked,
            &leaves,
            &[],
            true,
            (500.0, 800.0),
            50,
            false,
            &manual_scales,
            false,
        );
        assert_eq!(res_manual.stage.stage_w, 500.0);
        assert_eq!(res_manual.stage.pan_x, 0.0);
        assert_eq!(res_manual.eff_pcts[0], 40);
        assert_eq!(res_manual.eff_pcts[1], 100);

        // Fit under manual_only: expands stage so sub-floor pane reaches readable floor!
        let mut fit_scales = HashMap::new();
        fit_scales.insert("p1".into(), PaneScaleState::Fit);
        let res_fit = compute_per_pane_hud_zoom(
            &docked,
            &leaves,
            &[],
            true,
            (500.0, 800.0),
            50,
            false,
            &fit_scales,
            false,
        );
        assert!(res_fit.stage.stage_w > 500.0, "expected stage pan expansion");
        assert!(res_fit.stage.pan_x > 100.0);
        assert_eq!(res_fit.eff_pcts[0], 50);
    }

    #[test]
    fn reset_all_to_100_on_crowded_12_pane_tab_restores_use_tabs_to_layout_squeezed() {
        let docked: Vec<String> = (1..=12).map(|i| format!("p{i}")).collect();
        let leaves = grid_leaves(4, 3);
        let area = (1200.0, 800.0);
        let mut tab = TabZoomState::default();

        // Initially auto-fit scales panes and keeps use_tabs = false.
        let r0 = compute_per_pane_hud_zoom(&docked, &leaves, &[], true, area, 40, true, &tab.pane_scales, false);
        assert!(!r0.stage.use_tabs);
        assert!(r0.stage.any_scaled);

        // One-shot Reset all to 100%: every pane reads 100% and use_tabs falls back to layout.squeezed (true).
        let auto_at_area = compute_auto_pcts_at_area(&leaves, area, 40);
        reset_all_panes_to_100(&mut tab, &docked, &auto_at_area, true);
        let r1 = compute_per_pane_hud_zoom(&docked, &leaves, &[], true, area, 40, true, &tab.pane_scales, false);
        assert!(r1.eff_pcts.iter().all(|&p| p == 100));
        assert!(!r1.stage.any_scaled);
        assert!(r1.stage.use_tabs, "Reset all to 100% must restore use_tabs == layout.squeezed");

        // Opening 1:1 Focus still forces use_tabs = false.
        let r_focus = compute_per_pane_hud_zoom(&docked, &leaves, &[], true, area, 40, true, &tab.pane_scales, true);
        assert!(!r_focus.stage.use_tabs);
    }

    #[test]
    fn guarded_math_caps_64_pane_grid_tiny_fw_and_non_finite_values() {
        // 1. 64-pane grid (8x8) at 60% floor on 1440x900 stays bounded by 8x and 16,384 px.
        let docked64: Vec<String> = (1..=64).map(|i| format!("p{i}")).collect();
        let leaves64 = grid_leaves(8, 8);
        let r64 = compute_per_pane_hud_zoom(
            &docked64,
            &leaves64,
            &[],
            true,
            (1440.0, 900.0),
            60,
            true,
            &HashMap::new(),
            false,
        );
        assert!(r64.stage.stage_w.is_finite() && r64.stage.stage_w <= (1440.0 * STAGE_MAX_MULT).min(STAGE_MAX_ABS_PX));
        assert!(r64.stage.stage_h.is_finite() && r64.stage.stage_h <= (900.0 * STAGE_MAX_MULT).min(STAGE_MAX_ABS_PX));
        assert!(r64.eff_pcts.iter().all(|&p| (60..=100).contains(&p)));

        // 2. Huge viewport + near-zero fw_i + NaN cw_i + negative/NaN area never panics or exceeds caps.
        let weird_docked = ids(&["tiny", "nan_c", "ok"]);
        let weird_leaves = vec![
            (1e-7, -2.0, 1e-7, -2.0),
            (0.5, f64::NAN, 0.5, f64::INFINITY),
            (0.5, -2.0, 0.5, -2.0),
        ];
        for area in [(1440.0, 900.0), (5000.0, 4000.0), (0.0, 0.0), (-10.0, f64::NAN), (f64::INFINITY, 900.0)] {
            let r = compute_per_pane_hud_zoom(
                &weird_docked,
                &weird_leaves,
                &[],
                true,
                area,
                50,
                true,
                &HashMap::new(),
                false,
            );
            assert!(r.stage.stage_w.is_finite() && r.stage.stage_w <= STAGE_MAX_ABS_PX);
            assert!(r.stage.stage_h.is_finite() && r.stage.stage_h <= STAGE_MAX_ABS_PX);
            assert!(r.stage.pan_x.is_finite() && r.stage.pan_y.is_finite());
            assert!(r.eff_pcts.iter().all(|&p| (50..=100).contains(&p)));
        }
    }

    #[test]
    fn floating_panes_keep_manual_scale_and_reconcile_across_all_tabs() {
        let docked = ids(&["p1"]);
        let floats = ids(&["f1"]);
        let leaves = vec![(1.0, 0.0, 1.0, 0.0)];

        let mut tab1 = TabZoomState::default();
        assert!(set_pane_manual_scale(&mut tab1, "f1", 120, false, 100, true));
        assert_eq!(tab1.pane_scales.get("f1"), Some(&PaneScaleState::Manual(120)));

        let r = compute_per_pane_hud_zoom(
            &docked,
            &leaves,
            &floats,
            false,
            (1440.0, 900.0),
            40,
            true,
            &tab1.pane_scales,
            false,
        );
        assert_eq!(r.eff_pcts, vec![100]);
        assert_eq!(r.floating_eff_pcts.get("f1"), Some(&120));
        assert!(r.stage.any_scaled);

        // Float -> dock transition preserves Manual(120) because pane_scales is keyed by pane_id.
        let r_redocked = compute_per_pane_hud_zoom(
            &ids(&["p1", "f1"]),
            &grid_leaves(2, 1),
            &[],
            false,
            (1440.0, 900.0),
            40,
            true,
            &tab1.pane_scales,
            false,
        );
        assert_eq!(r_redocked.eff_pcts, vec![100, 120]);

        // All-tab reconciliation keeps live floating pane, prunes closed pane in background tab, and drops closed tab.
        let mut tab2 = TabZoomState::default();
        tab2.pane_scales.insert("bg_live".into(), PaneScaleState::Manual(80));
        tab2.pane_scales.insert("bg_dead".into(), PaneScaleState::Manual(60));
        tab2.focus_pane = Some("bg_dead".into());
        let mut tab3 = TabZoomState::default();
        tab3.pane_scales.insert("t3p1".into(), PaneScaleState::Manual(90));

        let mut tabs = HashMap::new();
        tabs.insert("t1".into(), tab1);
        tabs.insert("t2".into(), tab2);
        tabs.insert("t3".into(), tab3);

        let mut live = HashMap::new();
        live.insert("t1".into(), ids(&["p1", "f1"]));
        live.insert("t2".into(), ids(&["bg_live"]));

        assert!(reconcile_all_tabs(&mut tabs, &live));
        assert!(!tabs.contains_key("t3"), "closed tab must be dropped");
        assert_eq!(tabs["t1"].pane_scales.get("f1"), Some(&PaneScaleState::Manual(120)));
        assert_eq!(tabs["t2"].pane_scales.get("bg_live"), Some(&PaneScaleState::Manual(80)));
        assert!(!tabs["t2"].pane_scales.contains_key("bg_dead"));
        assert_eq!(tabs["t2"].focus_pane, None);
    }

    #[test]
    fn settings_validation_round_trips_v4a_json_and_strips_retired_hover_callout() {
        let base = ZoomSettings::default();
        assert_eq!(base.default_behavior, "auto_fit");
        assert_eq!(base.min_zoom_floor_pct, 40);
        assert!(base.default_auto_fit());
        assert_eq!(ZOOM_SETTINGS.len(), 2);

        let ok = apply_settings_patch(
            &base,
            &json!({ "default_behavior": "manual_only", "min_zoom_floor_pct": 60 }),
        )
        .unwrap();
        assert_eq!(ok.default_behavior, "manual_only");
        assert_eq!(ok.min_zoom_floor_pct, 60);
        assert!(!ok.default_auto_fit());

        for bad in [
            json!({ "evil_key": true }),
            json!({ "show_hover_callout": true }),
            json!({ "show_hover_callout": false }),
            json!({ "min_zoom_floor_pct": 45 }),
            json!({ "min_zoom_floor_pct": 10 }),
            json!({ "min_zoom_floor_pct": 50.5 }),
            json!({ "min_zoom_floor_pct": "50" }),
            json!({ "default_behavior": "bogus" }),
        ] {
            assert_eq!(
                apply_settings_patch(&base, &bad).unwrap_err().http_status(),
                400,
                "expected 400 for {bad}"
            );
        }

        // Strict single-key disk migration for legacy files.
        let (migrated, corrupt) = decode_settings_from_disk(Some(json!({
            "default_behavior": "manual_only",
            "min_zoom_floor_pct": 50,
            "show_hover_callout": false
        })));
        assert!(!corrupt);
        assert_eq!(migrated.default_behavior, "manual_only");
        assert_eq!(migrated.min_zoom_floor_pct, 50);

        for bad_disk in [
            json!({ "default_behavior": "bogus", "min_zoom_floor_pct": 40 }),
            json!({ "default_behavior": "auto_fit", "min_zoom_floor_pct": 99 }),
            json!({ "default_behavior": "auto_fit", "min_zoom_floor_pct": 40, "extra_key": 1 }),
            json!("not-an-object"),
        ] {
            let (fallback, was_corrupt) = decode_settings_from_disk(Some(bad_disk.clone()));
            assert!(was_corrupt, "expected corrupt_fallback for {bad_disk}");
            assert_eq!(fallback, ZoomSettings::default());
        }
    }

    #[test]
    fn elevated_focus_rect_never_panics_on_narrow_or_non_finite_areas() {
        for area in [
            (0.0, 0.0),
            (10.0, 10.0),
            (150.0, 150.0),
            (320.0, 280.0),
            (-50.0, f64::NAN),
            (f64::INFINITY, 100.0),
            (1440.0, 900.0),
        ] {
            let (x, y, w, h) = elevated_focus_rect(area);
            assert!(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite());
            assert!(w >= 0.0 && h >= 0.0);
        }
    }

    #[test]
    fn layout_differs_beyond_zoom_focus_suppresses_only_zoomed_tab_focus_changes() {
        let zoomed: HashSet<String> = ["t1".to_owned()].into_iter().collect();
        let prev = vec![("t1".into(), "p1".into(), "layout-a".into())];
        let next_focus_only = vec![("t1".into(), "p2".into(), "layout-a".into())];
        let next_split = vec![("t1".into(), "p2".into(), "layout-b".into())];

        assert!(!layout_differs_beyond_zoom_focus("t1", "t1", &prev, &next_focus_only, &zoomed));
        assert!(layout_differs_beyond_zoom_focus("t1", "t1", &prev, &next_split, &zoomed));
        assert!(layout_differs_beyond_zoom_focus("t1", "t1", &prev, &next_focus_only, &HashSet::new()));
    }

    #[test]
    fn stepping_and_nearest_step_clamp_cleanly() {
        assert_eq!(nearest_pane_step(0), 40);
        assert_eq!(nearest_pane_step(73), 70);
        assert_eq!(nearest_pane_step(76), 80);
        assert_eq!(nearest_pane_step(200), 150);
        assert_eq!(step_pane_zoom_pct(70, true), 80);
        assert_eq!(step_pane_zoom_pct(70, false), 60);
        assert_eq!(step_pane_zoom_pct(71, true), 80);
        assert_eq!(step_pane_zoom_pct(71, false), 70);
        assert_eq!(step_pane_zoom_pct(150, true), 150);
        assert_eq!(step_pane_zoom_pct(40, false), 40);
    }
}
