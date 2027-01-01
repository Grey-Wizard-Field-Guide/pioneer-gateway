//! Isolated pure-Rust Workspace Scale & Zoom prototype crate (`workspace-zoom`).
//!
//! Two-factor model:
//! - **Scale** (`15%..=200%`, `5%` steps, `Shift + Wheel`): scales the entire pane like an image
//!   or 3D HUD quad strictly inside its slot with zero workspace roll-off.
//! - **Zoom** (`75%`, `90%`, `100%`, `115%`, `125%`, `150%`, `Alt + Wheel`): reflows text and
//!   content inside the pane without changing outer slot dimensions.
//! - **Unified Threshold Handoff (`380 × 300 px`)**: panes automatically run in Zoom mode above
//!   `380 × 300 px` and flip to Auto-Scale below `380 × 300 px` with zero viewport roll-off.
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
pub use feature_slots::{
    PANE_SCALE_MAX_PCT, PANE_SCALE_MIN_PCT, PANE_THRESHOLD_H, PANE_THRESHOLD_W,
    approval_card_answerable_in_place,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Canonical prototype flag slug (`Settings -> Advanced -> Prototypes`).
pub const FLAG: &str = "workspace-zoom";
/// Key under `state/features/workspace-zoom.json` storing validated `ZoomSettings`.
pub const SETTINGS_KEY: &str = "settings";

/// Minimum physical slot width (px) for `1:1` Zoom mode before auto-flipping to Scale.
pub const ZOOM_THRESHOLD_W: f64 = PANE_THRESHOLD_W;
/// Minimum physical slot height (px) for `1:1` Zoom mode before auto-flipping to Scale.
pub const ZOOM_THRESHOLD_H: f64 = PANE_THRESHOLD_H;
/// Minimum virtual pane width (px) preserved by Workspace Scale when auto-fitting.
pub const ZOOM_MIN_W: f64 = ZOOM_THRESHOLD_W;
/// Minimum virtual pane height (px) preserved by Workspace Scale when auto-fitting.
pub const ZOOM_MIN_H: f64 = ZOOM_THRESHOLD_H;

/// Step increment for manual per-pane Scale gestures (`5%`).
pub const PANE_SCALE_STEP_PCT: u16 = 5;
/// Discrete manual per-pane Scale steps (`15%` to `200%` in `5%` steps).
pub const PANE_SCALE_STEPS_PCT: &[u16] = &[
    15, 20, 25, 30, 35, 40, 45, 50, 55, 60, 65, 70, 75, 80, 85, 90, 95, 100, 105, 110, 115, 120,
    125, 130, 135, 140, 145, 150, 155, 160, 165, 170, 175, 180, 185, 190, 195, 200,
];
/// Allowed discrete in-pane text Zoom percentages.
pub const ALLOWED_TEXT_ZOOM_PCTS: &[u16] = &[75, 90, 100, 115, 125, 150];
/// Default in-pane text Zoom percentage (`100%`).
pub const DEFAULT_TEXT_ZOOM_PCT: u16 = 100;
/// Default compact Scale percentage when toggling a roomy Zoom pane into Scale via 1-click header toggle.
pub const DEFAULT_COMPACT_SCALE_PCT: u16 = 75;
/// Accumulated normalized wheel pixels required to emit one Scale or Zoom step.
pub const WHEEL_ZOOM_STEP_THRESHOLD_PX: f64 = 80.0;
/// Per-event pixel clamp preventing fast scroll flicks from jumping multiple steps at once.
pub const WHEEL_ZOOM_EVENT_CLAMP_PX: f64 = 120.0;
/// Maximum stage pan expansion multiplier relative to the viewport size (explicit `All panes (scroll)` only).
pub const STAGE_MAX_MULT: f64 = 8.0;
/// Absolute upper pixel cap for stage pan expansion in either dimension.
pub const STAGE_MAX_ABS_PX: f64 = 16_384.0;

pub const DEFAULT_BEHAVIOR_OPTIONS: &[FeatureSettingOption] = &[
    FeatureSettingOption {
        value: "auto_fit",
        label: "Auto-fit inside window",
        detail: "Panes below 380 × 300 px auto-flip from Zoom to Scale strictly inside the window with zero roll-off.",
    },
    FeatureSettingOption {
        value: "manual_only",
        label: "Manual only (100%)",
        detail: "Keeps every pane at 100% Scale until you scale a pane yourself or click Fit all panes.",
    },
];

pub const MODE_100PCT_OPTIONS: &[FeatureSettingOption] = &[
    FeatureSettingOption {
        value: "single_pane",
        label: "Single pane",
        detail: "At 100% Scale on squeezed splits, shows one full-size pane at a time with a pane tab strip.",
    },
    FeatureSettingOption {
        value: "all_panes_scrollbars",
        label: "All panes (scroll)",
        detail: "The only mode that expands the workspace with scrollbars so every pane stays visible at 100% Scale.",
    },
];

pub const ZOOM_SETTINGS: &[FeatureSettingSpec] = &[
    FeatureSettingSpec {
        key: "default_behavior",
        label: "Default Scale behavior",
        description: "Controls whether narrow panes auto-flip from Zoom to Scale inside the window or stay at 100% until scaled manually.",
        kind: FeatureSettingKind::Select {
            default: "auto_fit",
            options: DEFAULT_BEHAVIOR_OPTIONS,
        },
    },
    FeatureSettingSpec {
        key: "mode_100pct",
        label: "At 100% Scale",
        description: "Choose whether 100% Scale on squeezed splits focuses a single pane or keeps all panes visible with workspace scrollbars.",
        kind: FeatureSettingKind::Select {
            default: "single_pane",
            options: MODE_100PCT_OPTIONS,
        },
    },
    FeatureSettingSpec {
        key: "default_text_zoom_pct",
        label: "Default text Zoom",
        description: "Default in-pane text reflow size (overridable per pane via Alt + Wheel or the Workspace Scale & Zoom popover).",
        kind: FeatureSettingKind::IntRange {
            default: 100,
            min: 75,
            max: 150,
            presets: &[75, 90, 100, 115, 125, 150],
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
    #[serde(default = "default_mode_100pct_val")]
    pub mode_100pct: String,
    #[serde(default = "default_text_zoom_pct_val")]
    pub default_text_zoom_pct: u16,
}

fn default_behavior_val() -> String {
    "auto_fit".to_owned()
}
fn default_mode_100pct_val() -> String {
    "single_pane".to_owned()
}
fn default_text_zoom_pct_val() -> u16 {
    DEFAULT_TEXT_ZOOM_PCT
}

impl Default for ZoomSettings {
    fn default() -> Self {
        Self {
            default_behavior: default_behavior_val(),
            mode_100pct: default_mode_100pct_val(),
            default_text_zoom_pct: default_text_zoom_pct_val(),
        }
    }
}

/// Returns `true` if `pct` is one of the allowed discrete text Zoom percentages.
pub fn is_valid_text_zoom_pct(pct: u16) -> bool {
    ALLOWED_TEXT_ZOOM_PCTS.contains(&pct)
}

/// Normalize any text Zoom percentage to the nearest allowed value in [`ALLOWED_TEXT_ZOOM_PCTS`].
pub fn normalize_text_zoom_pct(raw: u16) -> u16 {
    ALLOWED_TEXT_ZOOM_PCTS
        .iter()
        .copied()
        .min_by_key(|&v| v.abs_diff(raw))
        .unwrap_or(DEFAULT_TEXT_ZOOM_PCT)
}

impl ZoomSettings {
    /// Whether narrow split panes auto-fit inside the window by default (`"auto_fit"` vs `"manual_only"`).
    pub fn default_auto_fit(&self) -> bool {
        self.default_behavior != "manual_only"
    }

    /// Whether 100% Scale keeps all split panes visible with workspace scrollbars instead of
    /// collapsing squeezed panes into a single-pane tab strip.
    pub fn keep_all_panes_at_100pct(&self) -> bool {
        self.mode_100pct == "all_panes_scrollbars"
    }

    /// Validated default in-pane text Zoom percentage in [`ALLOWED_TEXT_ZOOM_PCTS`].
    pub fn text_zoom_pct(&self) -> u16 {
        normalize_text_zoom_pct(self.default_text_zoom_pct)
    }

    /// Clamp/normalize any out-of-range values to valid allowed defaults.
    pub fn normalized(&self) -> Self {
        let behavior = match self.default_behavior.as_str() {
            "auto_fit" | "manual_only" => self.default_behavior.clone(),
            _ => default_behavior_val(),
        };
        let mode_100pct = match self.mode_100pct.as_str() {
            "single_pane" | "all_panes_scrollbars" => self.mode_100pct.clone(),
            _ => default_mode_100pct_val(),
        };
        Self {
            default_behavior: behavior,
            mode_100pct,
            default_text_zoom_pct: normalize_text_zoom_pct(self.default_text_zoom_pct),
        }
    }
}

/// Strict `PUT /api/features/workspace-zoom/settings` patch payload rejecting unknown fields.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ZoomSettingsPatch {
    #[serde(default)]
    default_behavior: Option<Value>,
    #[serde(default)]
    mode_100pct: Option<Value>,
    #[serde(default)]
    default_text_zoom_pct: Option<Value>,
}

/// Decode persisted settings from disk with strict retired-key migration:
/// - Strips ONLY retired keys `"show_hover_callout"` and `"min_zoom_floor_pct"` before strict
///   deserialization (`corrupt_fallback = false`), so existing settings files upgrade silently.
/// - Validates the exact same enum/set rules as `PUT` (`default_behavior`, `mode_100pct`,
///   `default_text_zoom_pct` in `{75, 90, 100, 115, 125, 150}`, defaulting cleanly when absent).
/// - On any other unknown key, wrong JSON type, or out-of-set value, falls back to defaults with
///   `corrupt_fallback = true`.
pub fn decode_settings_from_disk(raw: Option<Value>) -> (ZoomSettings, bool) {
    let Some(mut v) = raw else {
        return (ZoomSettings::default(), false);
    };
    let Some(obj) = v.as_object_mut() else {
        return (ZoomSettings::default(), true);
    };
    obj.remove("show_hover_callout");
    obj.remove("min_zoom_floor_pct");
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
    if let Some(val) = patch.mode_100pct {
        let Some(s) = val.as_str() else {
            return (ZoomSettings::default(), true);
        };
        if matches!(s, "single_pane" | "all_panes_scrollbars") {
            out.mode_100pct = s.to_owned();
        } else {
            return (ZoomSettings::default(), true);
        }
    }
    if let Some(val) = patch.default_text_zoom_pct {
        let Some(n) = val.as_u64() else {
            return (ZoomSettings::default(), true);
        };
        if val.is_f64() || n > u16::MAX as u64 || !is_valid_text_zoom_pct(n as u16) {
            return (ZoomSettings::default(), true);
        }
        out.default_text_zoom_pct = n as u16;
    }
    (out, false)
}

/// Strictly validate and apply a `PUT` settings patch (`400 Bad Request` on unknown or retired keys
/// including `min_zoom_floor_pct` and `show_hover_callout`, wrong JSON types, invalid
/// `default_behavior`, invalid `mode_100pct`, or `default_text_zoom_pct` outside
/// `{75, 90, 100, 115, 125, 150}`).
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

    if let Some(val) = patch.mode_100pct {
        let s = val.as_str().ok_or_else(|| FeatureError::InvalidInput {
            message: "mode_100pct must be a string ('single_pane' or 'all_panes_scrollbars')"
                .into(),
        })?;
        match s {
            "single_pane" | "all_panes_scrollbars" => next.mode_100pct = s.to_owned(),
            other => {
                return Err(FeatureError::InvalidInput {
                    message: format!(
                        "invalid mode_100pct '{other}' (expected 'single_pane' or 'all_panes_scrollbars')"
                    ),
                });
            }
        }
    }

    if let Some(val) = patch.default_text_zoom_pct {
        let n = val.as_u64().ok_or_else(|| FeatureError::InvalidInput {
            message:
                "default_text_zoom_pct must be an integer in {75, 90, 100, 115, 125, 150}".into(),
        })?;
        if val.is_f64() || n > u16::MAX as u64 || !is_valid_text_zoom_pct(n as u16) {
            return Err(FeatureError::InvalidInput {
                message: format!(
                    "default_text_zoom_pct must be one of 75, 90, 100, 115, 125, or 150 (got {val})"
                ),
            });
        }
        next.default_text_zoom_pct = n as u16;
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

/// Explicit per-pane Scale state so automatic threshold handoff, one-shot fit, and manual Scales
/// never collide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PaneScaleState {
    /// Follow automatic `380 × 300 px` threshold under `"auto_fit"`, or `100%` under `"manual_only"`.
    #[default]
    Auto,
    /// Explicit one-shot fit on a docked pane (written by `Fit all panes` under `"manual_only"`):
    /// auto-scales slots below `380 × 300 px` inside the viewport and collapses back to `Auto`
    /// once widened back above threshold.
    Fit,
    /// Explicit user Scale from [`PANE_SCALE_STEPS_PCT`] (`15..=200` in `5%` steps) set by
    /// `Shift + Wheel`, header mode toggle, popover Scale stepper, or `Reset all to 100%`.
    Manual(u16),
}

/// Evaluated live presentation mode for one pane (`data-pane-mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneMode {
    /// Above `380 × 300 px` threshold (or `100%` in explicit 100% mode): crisp `1:1` text reflow.
    Zoom,
    /// Automatically flipped below `380 × 300 px` to fit strictly inside its physical slot.
    AutoScale,
    /// Manually scaled by user (`Shift + Wheel`, header toggle, or popover Scale stepper).
    ManualScale,
}

impl PaneMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Zoom => "zoom",
            Self::AutoScale => "auto_scale",
            Self::ManualScale => "manual_scale",
        }
    }
}

/// Outcome of clicking a pane header's mode toggle pill (`data-pane-mode-toggle`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeToggleOutcome {
    /// Open `1:1 Focus (Zoom)` for this pane (when currently below `380 × 300 px`).
    OpenFocus,
    /// Toggled Scale state in place (`Zoom ↔ ManualScale`).
    Updated,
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
    /// Per-docked-leaf computed auto-fit Scale percentage (`15..=100`).
    pub auto_pcts: Vec<u16>,
    /// Per-docked-leaf effective Scale percentage (`15..=200`).
    pub eff_pcts: Vec<u16>,
    /// Per-docked-leaf evaluated mode (`zoom` | `auto_scale` | `manual_scale`).
    pub pane_modes: Vec<PaneMode>,
    /// Per-docked-leaf slot dimensions `(slot_w, slot_h)` evaluated at `(stage_w, stage_h)`.
    pub slot_sizes: Vec<(f64, f64)>,
    /// Per-floating-pane effective Scale percentage (`15..=200`), keyed by pane ID.
    pub floating_eff_pcts: HashMap<String, u16>,
    /// Per-floating-pane evaluated mode (`zoom` | `manual_scale`), keyed by pane ID.
    pub floating_pane_modes: HashMap<String, PaneMode>,
}

/// Pure ephemeral per-tab Scale & Zoom state (never persisted to `SaveLayout` or `SetSettings`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TabZoomState {
    pub pane_scales: HashMap<String, PaneScaleState>,
    /// Remembered last manual Scale per pane for 1-click header mode toggling.
    pub last_manual_scale: HashMap<String, u16>,
    /// Session-only per-pane text Zoom overrides (values strictly in [`ALLOWED_TEXT_ZOOM_PCTS`]).
    pub pane_text_zooms: HashMap<String, u16>,
    /// True while the tab is in explicit `100%` Scale mode (`Reset all to 100%` / `All panes (scroll)`),
    /// so newly split panes inherit `100%` instead of spawning an auto-shrinking leaf.
    pub explicit_100pct_mode: bool,
    pub focus_pane: Option<String>,
    pub focus_origin_rect: Option<(f64, f64, f64, f64)>,
    pub focus_exiting: bool,
    pub anim_gen: u64,
    pub stage: Option<StageGeometry>,
    /// Cached latest computed auto-fit percentages for docked panes.
    pub last_auto_pcts: HashMap<String, u16>,
    /// Cached latest computed effective Scale percentages for docked and floating panes.
    pub last_eff_pcts: HashMap<String, u16>,
    /// Cached latest evaluated pane modes for docked and floating panes.
    pub last_pane_modes: HashMap<String, PaneMode>,
    /// Cached latest evaluated physical slot dimensions `(w, h)` for docked and floating panes.
    pub last_slot_sizes: HashMap<String, (f64, f64)>,
    /// Cached set of docked pane IDs on the most recent layout pass.
    pub last_docked_ids: HashSet<String>,
    /// Per-pane accumulated normalized wheel pixels for `Shift + Wheel` (Scale).
    pub wheel_accum: HashMap<String, f64>,
    /// Per-pane accumulated normalized wheel pixels for `Alt + Wheel` (text Zoom).
    pub text_zoom_wheel_accum: HashMap<String, f64>,
}

/// Snap any percentage to the nearest discrete step in [`PANE_SCALE_STEPS_PCT`] (`15..=200` in `5%` steps).
pub fn nearest_pane_step(pct: u16) -> u16 {
    let clamped = pct.clamp(PANE_SCALE_MIN_PCT, PANE_SCALE_MAX_PCT);
    (((clamped + (PANE_SCALE_STEP_PCT / 2)) / PANE_SCALE_STEP_PCT) * PANE_SCALE_STEP_PCT)
        .clamp(PANE_SCALE_MIN_PCT, PANE_SCALE_MAX_PCT)
}

/// Accumulate a normalized wheel delta (`< 0` enlarges, `> 0` shrinks) for `pane_id`.
///
/// - Direction reversal immediately clears opposite-sign residual so reversing wheel direction feels instant.
/// - Single notched mouse wheel clicks (`|delta| >= WHEEL_ZOOM_STEP_THRESHOLD_PX`) emit one crisp
///   step and reset residual cleanly.
/// - High-resolution trackpad micro-deltas accumulate smoothly until reaching
///   `WHEEL_ZOOM_STEP_THRESHOLD_PX`, emitting at most one step per event.
pub fn accumulate_wheel_zoom_step(
    accum: &mut HashMap<String, f64>,
    pane_id: &str,
    normalized_delta_px: f64,
) -> Option<bool> {
    if !normalized_delta_px.is_finite() || normalized_delta_px.abs() < 0.01 {
        return None;
    }
    let clamped = normalized_delta_px.clamp(-WHEEL_ZOOM_EVENT_CLAMP_PX, WHEEL_ZOOM_EVENT_CLAMP_PX);
    let entry = accum.entry(pane_id.to_owned()).or_insert(0.0);
    if !entry.is_finite() || (*entry != 0.0 && entry.signum() != clamped.signum()) {
        *entry = 0.0;
    }
    if clamped.abs() >= WHEEL_ZOOM_STEP_THRESHOLD_PX {
        *entry = 0.0;
        return Some(clamped < 0.0);
    }
    *entry += clamped;
    if entry.abs() >= WHEEL_ZOOM_STEP_THRESHOLD_PX {
        let dir_in = *entry < 0.0;
        *entry -= entry.signum() * WHEEL_ZOOM_STEP_THRESHOLD_PX;
        if entry.abs() < 0.01 {
            *entry = 0.0;
        }
        return Some(dir_in);
    }
    None
}

/// Step a per-pane Scale percentage cleanly along [`PANE_SCALE_STEPS_PCT`] (`15..=200`).
pub fn step_pane_scale_pct(current_pct: u16, dir_in: bool) -> u16 {
    let cur = current_pct.clamp(PANE_SCALE_MIN_PCT, PANE_SCALE_MAX_PCT);
    if dir_in {
        PANE_SCALE_STEPS_PCT
            .iter()
            .copied()
            .find(|&s| s > cur)
            .unwrap_or(PANE_SCALE_MAX_PCT)
    } else {
        PANE_SCALE_STEPS_PCT
            .iter()
            .rev()
            .copied()
            .find(|&s| s < cur)
            .unwrap_or(PANE_SCALE_MIN_PCT)
    }
}

/// Step an in-pane text Zoom percentage cleanly along [`ALLOWED_TEXT_ZOOM_PCTS`] (`75..=150`).
pub fn step_text_zoom_pct(current_pct: u16, dir_in: bool) -> u16 {
    let cur = normalize_text_zoom_pct(current_pct);
    if dir_in {
        ALLOWED_TEXT_ZOOM_PCTS
            .iter()
            .copied()
            .find(|&s| s > cur)
            .unwrap_or(*ALLOWED_TEXT_ZOOM_PCTS.last().unwrap_or(&150))
    } else {
        ALLOWED_TEXT_ZOOM_PCTS
            .iter()
            .rev()
            .copied()
            .find(|&s| s < cur)
            .unwrap_or(*ALLOWED_TEXT_ZOOM_PCTS.first().unwrap_or(&75))
    }
}

/// Compute raw auto-fit Scale percentage (`15..=100`, using `floor`) for a single docked leaf
/// equation at `(stage_w, stage_h)`. Zero 40% floor!
fn leaf_auto_pct(
    leaf: (f64, f64, f64, f64),
    stage_w: f64,
    stage_h: f64,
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
    if slot_w <= 0.0 || slot_h <= 0.0 {
        return (100, (slot_w, slot_h));
    }
    if slot_w >= ZOOM_THRESHOLD_W && slot_h >= ZOOM_THRESHOLD_H {
        return (100, (slot_w, slot_h));
    }
    let raw = (slot_w / ZOOM_THRESHOLD_W).min(slot_h / ZOOM_THRESHOLD_H);
    let auto_pct = if !raw.is_finite() {
        100u16
    } else {
        let scaled = (raw.clamp(0.0, 1.0) * 100.0).floor();
        if !scaled.is_finite() {
            100u16
        } else {
            (scaled as u16).clamp(PANE_SCALE_MIN_PCT, 100)
        }
    };
    (auto_pct, (slot_w, slot_h))
}

/// Compute per-leaf auto-fit Scale percentages directly against an unexpanded viewport `area`.
pub fn compute_auto_pcts_at_area(leaves: &[(f64, f64, f64, f64)], area: (f64, f64)) -> Vec<u16> {
    let aw = if area.0.is_finite() && area.0 > 0.0 { area.0 } else { 0.0 };
    let ah = if area.1.is_finite() && area.1 > 0.0 { area.1 } else { 0.0 };
    if aw <= 1.0 || ah <= 1.0 {
        return vec![100; leaves.len()];
    }
    leaves
        .iter()
        .map(|&leaf| leaf_auto_pct(leaf, aw, ah).0)
        .collect()
}

/// Compute pure per-pane Scale & Zoom geometry for docked leaves and floating panes inside `area`.
#[allow(clippy::too_many_arguments)]
pub fn compute_per_pane_hud_zoom(
    docked_pane_ids: &[String],
    leaves: &[(f64, f64, f64, f64)],
    floating_pane_ids: &[String],
    squeezed: bool,
    area: (f64, f64),
    default_auto_fit: bool,
    pane_scales: &HashMap<String, PaneScaleState>,
    focus_active: bool,
) -> PerPaneHudLayout {
    compute_per_pane_hud_zoom_with_mode(
        docked_pane_ids,
        leaves,
        floating_pane_ids,
        squeezed,
        area,
        default_auto_fit,
        false,
        pane_scales,
        focus_active,
    )
}

/// Compute pure per-pane Scale & Zoom geometry with strict viewport containment:
/// - Stage expansion (`stage_w > aw` or `stage_h > ah`, `pan_x > 0` / `pan_y > 0`) runs ONLY when
///   `keep_all_panes_100pct == true` (`mode_100pct == "all_panes_scrollbars"`) AND every docked
///   pane in the tab has effective Scale `>= 100%`.
/// - In ALL other cases (including Auto-fit AND Manual Scale `> 100%` up to `200%`), `stage_w == aw`,
///   `stage_h == ah`, `pan_x == 0.0`, `pan_y == 0.0`.
/// - Zero 40% floor: auto-scaled panes below `380 × 300 px` fit strictly inside their slot down to
///   `PANE_SCALE_MIN_PCT` (`15%`).
#[allow(clippy::too_many_arguments)]
pub fn compute_per_pane_hud_zoom_with_mode(
    docked_pane_ids: &[String],
    leaves: &[(f64, f64, f64, f64)],
    floating_pane_ids: &[String],
    squeezed: bool,
    area: (f64, f64),
    default_auto_fit: bool,
    keep_all_panes_100pct: bool,
    pane_scales: &HashMap<String, PaneScaleState>,
    focus_active: bool,
) -> PerPaneHudLayout {
    let aw = if area.0.is_finite() && area.0 > 0.0 { area.0 } else { 0.0 };
    let ah = if area.1.is_finite() && area.1 > 0.0 { area.1 } else { 0.0 };

    let mut floating_eff_pcts = HashMap::with_capacity(floating_pane_ids.len());
    let mut floating_pane_modes = HashMap::with_capacity(floating_pane_ids.len());
    for fpid in floating_pane_ids {
        let (pct, mode) = match pane_scales.get(fpid).copied().unwrap_or(PaneScaleState::Auto) {
            PaneScaleState::Manual(p) => {
                let s = nearest_pane_step(p);
                (s, if s == 100 { PaneMode::Zoom } else { PaneMode::ManualScale })
            }
            PaneScaleState::Auto | PaneScaleState::Fit => (100, PaneMode::Zoom),
        };
        floating_eff_pcts.insert(fpid.clone(), pct);
        floating_pane_modes.insert(fpid.clone(), mode);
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
                use_tabs: if focus_active || keep_all_panes_100pct {
                    false
                } else {
                    squeezed
                },
                any_scaled: any_floating_scaled,
            },
            auto_pcts: vec![100; n],
            eff_pcts: vec![100; n],
            pane_modes: vec![PaneMode::Zoom; n],
            slot_sizes: vec![(0.0, 0.0); n],
            floating_eff_pcts,
            floating_pane_modes,
        };
    }

    // Strict stage expansion gate: ONLY expand when mode_100pct == "all_panes_scrollbars" AND
    // every docked pane in the tab has effective Scale >= 100%.
    let area_auto_pcts = compute_auto_pcts_at_area(leaves, (aw, ah));
    let all_docked_ge_100 = leaves.iter().enumerate().all(|(i, _)| {
        let state_i = docked_pane_ids
            .get(i)
            .and_then(|pid| pane_scales.get(pid))
            .copied()
            .unwrap_or(PaneScaleState::Auto);
        let auto_i = area_auto_pcts.get(i).copied().unwrap_or(100);
        match state_i {
            PaneScaleState::Manual(p) => nearest_pane_step(p) >= 100,
            PaneScaleState::Fit => auto_i >= 100,
            PaneScaleState::Auto => !default_auto_fit || auto_i >= 100,
        }
    });

    let (stage_w, stage_h) = if keep_all_panes_100pct && all_docked_ge_100 {
        let max_stage_w = (aw * STAGE_MAX_MULT).min(STAGE_MAX_ABS_PX).max(aw);
        let max_stage_h = (ah * STAGE_MAX_MULT).min(STAGE_MAX_ABS_PX).max(ah);
        let mut max_req_w = aw;
        let mut max_req_h = ah;
        for &(fw, cw, fh, ch) in leaves {
            if fw.is_finite() && cw.is_finite() && fw > 1e-4 {
                let req_w = ((ZOOM_THRESHOLD_W - cw).max(1.0)) / fw;
                if req_w.is_finite() {
                    max_req_w = max_req_w.max(req_w);
                }
            }
            if fh.is_finite() && ch.is_finite() && fh > 1e-4 {
                let req_h = ((ZOOM_THRESHOLD_H - ch).max(1.0)) / fh;
                if req_h.is_finite() {
                    max_req_h = max_req_h.max(req_h);
                }
            }
        }
        let sw = if max_req_w.is_finite() {
            aw.max(max_req_w).min(max_stage_w)
        } else {
            aw
        };
        let sh = if max_req_h.is_finite() {
            ah.max(max_req_h).min(max_stage_h)
        } else {
            ah
        };
        (sw, sh)
    } else {
        (aw, ah)
    };
    let pan_x = (stage_w - aw).max(0.0);
    let pan_y = (stage_h - ah).max(0.0);

    let mut auto_pcts = Vec::with_capacity(leaves.len());
    let mut eff_pcts = Vec::with_capacity(leaves.len());
    let mut pane_modes = Vec::with_capacity(leaves.len());
    let mut slot_sizes = Vec::with_capacity(leaves.len());

    for (i, &leaf) in leaves.iter().enumerate() {
        let (auto_pct, slot_size) = leaf_auto_pct(leaf, stage_w, stage_h);
        let below_threshold = slot_size.0 < ZOOM_THRESHOLD_W || slot_size.1 < ZOOM_THRESHOLD_H;
        let state_i = docked_pane_ids
            .get(i)
            .and_then(|pid| pane_scales.get(pid))
            .copied()
            .unwrap_or(PaneScaleState::Auto);
        let (eff_pct, mode) = match state_i {
            PaneScaleState::Manual(p) => {
                let snapped = nearest_pane_step(p);
                let m = if snapped == 100 && !below_threshold {
                    PaneMode::Zoom
                } else {
                    PaneMode::ManualScale
                };
                (snapped, m)
            }
            PaneScaleState::Fit => {
                if below_threshold {
                    (auto_pct, PaneMode::AutoScale)
                } else {
                    (100, PaneMode::Zoom)
                }
            }
            PaneScaleState::Auto => {
                if default_auto_fit && below_threshold {
                    (auto_pct, PaneMode::AutoScale)
                } else {
                    (100, PaneMode::Zoom)
                }
            }
        };
        auto_pcts.push(auto_pct);
        eff_pcts.push(eff_pct);
        pane_modes.push(mode);
        slot_sizes.push(slot_size);
    }

    let any_docked_scaled = eff_pcts.iter().any(|&p| p != 100);
    let any_floating_scaled = floating_eff_pcts.values().any(|&p| p != 100);
    let use_tabs = if any_docked_scaled
        || focus_active
        || (keep_all_panes_100pct && all_docked_ge_100)
    {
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
        pane_modes,
        slot_sizes,
        floating_eff_pcts,
        floating_pane_modes,
    }
}

/// Inherit explicit `100%` Scale on newly split docked panes (and any existing roomy pane shrunk
/// below threshold by a split) while the tab is explicitly in `100%` mode so splitting never
/// spawns an auto-shrinking leaf that pulls the tab out of `All panes (scroll)`.
pub fn inherit_explicit_100pct_for_new_panes(
    tab: &mut TabZoomState,
    docked_pane_ids: &[String],
    default_auto_fit: bool,
) -> bool {
    if !tab.explicit_100pct_mode || !default_auto_fit {
        return false;
    }
    let mut changed = false;
    for pid in docked_pane_ids {
        if !tab.pane_scales.contains_key(pid) {
            tab.pane_scales.insert(pid.clone(), PaneScaleState::Manual(100));
            changed = true;
        }
    }
    changed
}

/// Normalize stale `Manual(100)` or `Fit` entries back to absent (`Auto`) once a docked slot
/// widens above `380 × 300 px` (`auto_pct == 100`), and drop redundant `Manual(100)` / `Fit` / `Auto`
/// entries on floating panes. Preserves `Manual(100)` while `tab.explicit_100pct_mode` is active.
pub fn normalize_pane_scales_on_resize(
    tab: &mut TabZoomState,
    docked_pane_ids: &[String],
    auto_pcts: &[u16],
    floating_pane_ids: &[String],
) -> bool {
    let mut changed = false;
    if !tab.explicit_100pct_mode {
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

/// Read the latest effective Scale percentage for `pane_id`, preferring any immediately written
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

/// Read the effective in-pane text Zoom percentage for `pane_id` (always in [`ALLOWED_TEXT_ZOOM_PCTS`]).
pub fn current_pane_text_zoom_pct(
    tab: &TabZoomState,
    pane_id: &str,
    default_text_zoom_pct: u16,
) -> u16 {
    tab.pane_text_zooms
        .get(pane_id)
        .copied()
        .filter(|&p| is_valid_text_zoom_pct(p))
        .unwrap_or_else(|| normalize_text_zoom_pct(default_text_zoom_pct))
}

/// Set an explicit per-pane text Zoom override (`75..=150`). Removes the override entry when equal
/// to `default_text_zoom_pct`.
pub fn set_pane_text_zoom(
    tab: &mut TabZoomState,
    pane_id: &str,
    target_pct: u16,
    default_text_zoom_pct: u16,
) -> bool {
    let snapped = normalize_text_zoom_pct(target_pct);
    let def = normalize_text_zoom_pct(default_text_zoom_pct);
    let prev = tab.pane_text_zooms.get(pane_id).copied();
    let next = if snapped == def { None } else { Some(snapped) };
    if prev == next {
        return false;
    }
    match next {
        Some(v) => {
            tab.pane_text_zooms.insert(pane_id.to_owned(), v);
        }
        None => {
            tab.pane_text_zooms.remove(pane_id);
        }
    }
    true
}

/// Reset a pane's text Zoom back to `default_text_zoom_pct` (or `100%` if it already matches a
/// non-100 default so clicking `Reset Zoom` on a non-100 pane always gives an immediate reset).
pub fn reset_pane_text_zoom(
    tab: &mut TabZoomState,
    pane_id: &str,
    default_text_zoom_pct: u16,
) -> bool {
    let def = normalize_text_zoom_pct(default_text_zoom_pct);
    if tab.pane_text_zooms.contains_key(pane_id) {
        tab.pane_text_zooms.remove(pane_id);
        true
    } else if def != DEFAULT_TEXT_ZOOM_PCT {
        tab.pane_text_zooms
            .insert(pane_id.to_owned(), DEFAULT_TEXT_ZOOM_PCT);
        true
    } else {
        false
    }
}

/// Apply an explicit manual Scale percentage (`15..=200` snapped to `5%` steps) to `pane_id`.
pub fn set_pane_manual_scale(
    tab: &mut TabZoomState,
    pane_id: &str,
    target_pct: u16,
    is_docked: bool,
    auto_pct: u16,
    default_auto_fit: bool,
) -> bool {
    let snapped = nearest_pane_step(target_pct);
    if snapped != 100 {
        tab.last_manual_scale.insert(pane_id.to_owned(), snapped);
    }
    if snapped < 100 {
        tab.explicit_100pct_mode = false;
    }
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

/// Reset a single pane's Scale back to automatic threshold behavior (`PaneScaleState::Auto`):
/// `100%` Zoom mode above `380 × 300 px`, or Auto-fit Scale below `380 × 300 px`.
/// Also clears any remembered custom Scale for this pane so the next 1-click toggle starts cleanly
/// at `DEFAULT_COMPACT_SCALE_PCT` (`75%`).
pub fn reset_pane_scale_to_auto(tab: &mut TabZoomState, pane_id: &str) -> bool {
    let removed = tab.pane_scales.remove(pane_id).is_some();
    tab.last_manual_scale.remove(pane_id);
    if removed {
        tab.explicit_100pct_mode = false;
        tab.stage = None;
    }
    removed
}

/// Reset a single pane cleanly to `100%` (storing `Manual(100)` if currently below threshold under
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

/// Handle 1-click `.pane-head` mode pill (`data-pane-mode-toggle`) per unified threshold handoff:
/// - `AutoScale` (below `380 × 300 px`) -> `OpenFocus`
/// - `ManualScale` -> `OpenFocus` if below `380 × 300 px`, else reset cleanly to `Auto` (`Zoom`, `100%`)
/// - `Zoom` (above threshold) -> toggle cleanly into `ManualScale` (last remembered custom Scale,
///   defaulting to `75%` compact HUD scale).
pub fn toggle_pane_mode_click(
    tab: &mut TabZoomState,
    pane_id: &str,
    mode: PaneMode,
    slot_w: f64,
    slot_h: f64,
    is_docked: bool,
    auto_pct: u16,
    default_auto_fit: bool,
) -> ModeToggleOutcome {
    let below_threshold = slot_w < ZOOM_THRESHOLD_W || slot_h < ZOOM_THRESHOLD_H;
    match mode {
        PaneMode::AutoScale => ModeToggleOutcome::OpenFocus,
        PaneMode::ManualScale => {
            if below_threshold {
                ModeToggleOutcome::OpenFocus
            } else {
                // Toggle back to Zoom mode while preserving `last_manual_scale` so clicking the
                // toggle pill again returns cleanly to the pane's remembered custom Scale.
                tab.pane_scales.remove(pane_id);
                tab.explicit_100pct_mode = false;
                tab.stage = None;
                ModeToggleOutcome::Updated
            }
        }
        PaneMode::Zoom => {
            let target = tab
                .last_manual_scale
                .get(pane_id)
                .copied()
                .filter(|&p| p != 100)
                .unwrap_or(DEFAULT_COMPACT_SCALE_PCT);
            set_pane_manual_scale(tab, pane_id, target, is_docked, auto_pct, default_auto_fit);
            ModeToggleOutcome::Updated
        }
    }
}

/// One-shot **`Fit all panes`** action on the active tab:
/// - Clears `explicit_100pct_mode`.
/// - Under `auto_fit`: clears all `pane_scales` so below-threshold docked panes return to `Auto`
///   and roomy panes (plus floats) stay `100%`.
/// - Under `manual_only`: sets `PaneScaleState::Fit` on below-threshold docked panes (`auto_pct < 100`)
///   and clears roomy docked panes and floats to `Auto` (`100%`).
pub fn fit_all_panes_in_tab(
    tab: &mut TabZoomState,
    docked_pane_ids: &[String],
    auto_pcts_at_area: &[u16],
    default_auto_fit: bool,
) {
    tab.pane_scales.clear();
    tab.explicit_100pct_mode = false;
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
/// - Clears all manual/fit scales and sets `explicit_100pct_mode = true` so subsequent splits
///   inherit `100%` cleanly.
/// - Under `auto_fit`: marks every currently below-threshold docked pane (`auto_pct < 100`) with
///   `Manual(100)` so every pane renders at `100%`.
/// - Under `manual_only`: leaves `pane_scales` empty.
pub fn reset_all_panes_to_100(
    tab: &mut TabZoomState,
    docked_pane_ids: &[String],
    _auto_pcts_at_area: &[u16],
    default_auto_fit: bool,
) {
    tab.pane_scales.clear();
    tab.explicit_100pct_mode = true;
    if default_auto_fit {
        for pid in docked_pane_ids {
            tab.pane_scales.insert(pid.clone(), PaneScaleState::Manual(100));
        }
    }
    tab.stage = None;
}

/// Prune stale pane IDs (including closed focus targets and text Zoom overrides) inside a single tab.
/// `live_pane_ids` MUST include both docked and floating panes so floating pane scales persist.
pub fn reconcile_tab(tab: &mut TabZoomState, live_pane_ids: &[String]) -> bool {
    let mut changed = false;
    let before = tab.pane_scales.len();
    tab.pane_scales
        .retain(|pid, _| live_pane_ids.iter().any(|live| live == pid));
    if tab.pane_scales.len() != before {
        changed = true;
    }
    let before_tz = tab.pane_text_zooms.len();
    tab.pane_text_zooms
        .retain(|pid, _| live_pane_ids.iter().any(|live| live == pid));
    if tab.pane_text_zooms.len() != before_tz {
        changed = true;
    }
    tab.last_manual_scale
        .retain(|pid, _| live_pane_ids.iter().any(|live| live == pid));
    tab.last_eff_pcts
        .retain(|pid, _| live_pane_ids.iter().any(|live| live == pid));
    tab.last_auto_pcts
        .retain(|pid, _| live_pane_ids.iter().any(|live| live == pid));
    tab.last_pane_modes
        .retain(|pid, _| live_pane_ids.iter().any(|live| live == pid));
    tab.last_slot_sizes
        .retain(|pid, _| live_pane_ids.iter().any(|live| live == pid));
    tab.last_docked_ids
        .retain(|pid| live_pane_ids.iter().any(|live| live == pid));
    tab.wheel_accum
        .retain(|pid, _| live_pane_ids.iter().any(|live| live == pid));
    tab.text_zoom_wheel_accum
        .retain(|pid, _| live_pane_ids.iter().any(|live| live == pid));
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
    fn asymmetric_split_keeps_hero_zoom_and_auto_scales_below_threshold_with_zero_rolloff() {
        // 1180 x 800 viewport split into 644 | 268 | 268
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
            true,
            &HashMap::new(),
            false,
        );
        assert_eq!(res.eff_pcts[0], 100);
        assert_eq!(res.pane_modes[0], PaneMode::Zoom);
        // floor(268 / 380 * 100) = 70
        assert_eq!(res.eff_pcts[1], 70);
        assert_eq!(res.pane_modes[1], PaneMode::AutoScale);
        assert_eq!(res.eff_pcts[2], 70);
        assert_eq!(res.pane_modes[2], PaneMode::AutoScale);
        assert!(!res.stage.use_tabs);
        assert!(res.stage.any_scaled);
        assert_eq!(res.stage.stage_w, 1180.0);
        assert_eq!(res.stage.stage_h, 800.0);
        assert_eq!(res.stage.pan_x, 0.0);
        assert_eq!(res.stage.pan_y, 0.0);
    }

    #[test]
    fn ultra_dense_40_pane_grid_scales_down_to_15pct_with_zero_floor_and_zero_rolloff() {
        // 8 x 5 = 40 panes in 1440 x 900 -> ~176 x 176 px per slot -> floor(176/380*100) = 46%,
        // and 16 x 8 = 128 panes -> ~86 x 108 px -> floor(86/380*100) = 22%,
        // and 24 x 10 -> ~56 x 86 px -> clamped cleanly to 15% (NO 40% floor, NO stage expansion!).
        let docked: Vec<String> = (1..=40).map(|i| format!("p{i}")).collect();
        let leaves = grid_leaves(8, 5);
        let r = compute_per_pane_hud_zoom(
            &docked,
            &leaves,
            &[],
            true,
            (1440.0, 900.0),
            true,
            &HashMap::new(),
            false,
        );
        assert_eq!(r.stage.stage_w, 1440.0);
        assert_eq!(r.stage.stage_h, 900.0);
        assert_eq!(r.stage.pan_x, 0.0);
        assert_eq!(r.stage.pan_y, 0.0);

        let tiny_docked: Vec<String> = (1..=24).map(|i| format!("t{i}")).collect();
        let tiny_leaves = grid_leaves(24, 1);
        let r_tiny = compute_per_pane_hud_zoom(
            &tiny_docked,
            &tiny_leaves,
            &[],
            true,
            (1440.0, 900.0),
            true,
            &HashMap::new(),
            false,
        );
        assert_eq!(r_tiny.stage.stage_w, 1440.0);
        assert_eq!(r_tiny.stage.pan_x, 0.0);
        assert!(r_tiny.eff_pcts.iter().all(|&p| p == 15), "got {:?}", r_tiny.eff_pcts);
        assert!(r_tiny.pane_modes.iter().all(|&m| m == PaneMode::AutoScale));
    }

    #[test]
    fn manual_scale_up_to_200_never_expands_stage_even_in_asymmetric_auto_fit() {
        let docked = ids(&["hero", "art", "narrow"]);
        let leaves = vec![
            (0.45, -2.0, 0.5, -2.0),
            (0.45, -2.0, 0.5, -2.0),
            (0.10, -2.0, 1.0, 0.0),
        ];
        let mut scales = HashMap::new();
        scales.insert("art".into(), PaneScaleState::Manual(200));
        let r = compute_per_pane_hud_zoom_with_mode(
            &docked,
            &leaves,
            &[],
            true,
            (1440.0, 900.0),
            true,
            true, // even if mode_100pct == all_panes_scrollbars, narrow is AutoScale (<100%) so NO expansion!
            &scales,
            false,
        );
        assert_eq!(r.stage.stage_w, 1440.0);
        assert_eq!(r.stage.stage_h, 900.0);
        assert_eq!(r.stage.pan_x, 0.0);
        assert_eq!(r.stage.pan_y, 0.0);
        assert_eq!(r.eff_pcts[0], 100);
        assert_eq!(r.pane_modes[0], PaneMode::Zoom);
        assert_eq!(r.eff_pcts[1], 200);
        assert_eq!(r.pane_modes[1], PaneMode::ManualScale);
        assert!(r.eff_pcts[2] < 40);
        assert_eq!(r.pane_modes[2], PaneMode::AutoScale);
    }

    #[test]
    fn widening_narrow_pane_flips_back_to_zoom_and_normalizes_state() {
        let docked = ids(&["p1", "p2"]);
        let narrow_leaves = vec![(0.75, -2.0, 1.0, 0.0), (0.25, -2.0, 1.0, 0.0)];
        let wide_leaves = vec![(0.5, -2.0, 1.0, 0.0), (0.5, -2.0, 1.0, 0.0)];
        let mut tab = TabZoomState::default();

        let auto_narrow = compute_auto_pcts_at_area(&narrow_leaves, (1200.0, 800.0));
        fit_all_panes_in_tab(&mut tab, &docked, &auto_narrow, false);
        assert_eq!(tab.pane_scales.get("p2"), Some(&PaneScaleState::Fit));

        let res_narrow = compute_per_pane_hud_zoom(
            &docked,
            &narrow_leaves,
            &[],
            true,
            (1200.0, 800.0),
            false,
            &tab.pane_scales,
            false,
        );
        assert_eq!(res_narrow.pane_modes, vec![PaneMode::Zoom, PaneMode::AutoScale]);

        let res_wide = compute_per_pane_hud_zoom(
            &docked,
            &wide_leaves,
            &[],
            false,
            (1200.0, 800.0),
            false,
            &tab.pane_scales,
            false,
        );
        assert_eq!(res_wide.pane_modes, vec![PaneMode::Zoom, PaneMode::Zoom]);
        assert_eq!(res_wide.eff_pcts, vec![100, 100]);
        assert!(normalize_pane_scales_on_resize(&mut tab, &docked, &res_wide.auto_pcts, &[]));
        assert!(tab.pane_scales.is_empty());
    }

    #[test]
    fn mode_100pct_all_panes_scrollbars_expands_only_when_all_ge_100_and_inherits_splits() {
        let docked: Vec<String> = (1..=12).map(|i| format!("p{i}")).collect();
        let leaves = grid_leaves(4, 3);
        let area = (1164.0, 829.0);
        let mut tab = TabZoomState::default();

        let auto_at_area = compute_auto_pcts_at_area(&leaves, area);
        reset_all_panes_to_100(&mut tab, &docked, &auto_at_area, true);
        assert!(tab.explicit_100pct_mode);

        // Record docked IDs as if rendered once.
        tab.last_docked_ids = docked.iter().cloned().collect();

        // Single-pane mode collapses squeezed 100% splits into tabs with 0 pan.
        let single = compute_per_pane_hud_zoom_with_mode(
            &docked,
            &leaves,
            &[],
            true,
            area,
            true,
            false,
            &tab.pane_scales,
            false,
        );
        assert!(single.stage.use_tabs);
        assert_eq!(single.stage.pan_x, 0.0);
        assert_eq!(single.stage.pan_y, 0.0);

        // All-panes-scrollbars mode expands cleanly when all panes >= 100%.
        let all_scroll = compute_per_pane_hud_zoom_with_mode(
            &docked,
            &leaves,
            &[],
            true,
            area,
            true,
            true,
            &tab.pane_scales,
            false,
        );
        assert!(!all_scroll.stage.use_tabs);
        assert!(all_scroll.eff_pcts.iter().all(|&p| p == 100));
        assert!(all_scroll.pane_modes.iter().all(|&m| m == PaneMode::Zoom));
        assert!(all_scroll.stage.pan_x > 200.0);
        assert!(all_scroll.stage.pan_y > 40.0);

        // Splitting spawns p13: inherit_explicit_100pct_for_new_panes initializes p13 at 100%.
        let mut docked_after_split = docked.clone();
        docked_after_split.push("p13".into());
        assert!(inherit_explicit_100pct_for_new_panes(&mut tab, &docked_after_split, true));
        assert_eq!(tab.pane_scales.get("p13"), Some(&PaneScaleState::Manual(100)));
    }

    #[test]
    fn unified_approval_answerable_rule_gates_all_non_1to1_and_undersized_cases() {
        // Positive control: roomy >= 380x300 at 100% Scale.
        assert!(approval_card_answerable_in_place(false, 600.0, 500.0, 100));
        assert!(approval_card_answerable_in_place(false, 380.0, 300.0, 100));

        // Undersized slots: NEVER answerable in place regardless of scale.
        assert!(!approval_card_answerable_in_place(false, 200.0, 200.0, 15));
        assert!(!approval_card_answerable_in_place(false, 200.0, 200.0, 30));
        assert!(!approval_card_answerable_in_place(false, 200.0, 200.0, 55));
        assert!(!approval_card_answerable_in_place(false, 300.0, 240.0, 100));
        assert!(!approval_card_answerable_in_place(false, 200.0, 200.0, 135));

        // Roomy slot manually scaled down OR up: NEVER answerable in place.
        assert!(!approval_card_answerable_in_place(false, 600.0, 500.0, 15));
        assert!(!approval_card_answerable_in_place(false, 600.0, 500.0, 50));
        assert!(!approval_card_answerable_in_place(false, 600.0, 500.0, 75));
        assert!(!approval_card_answerable_in_place(false, 600.0, 500.0, 135));
        assert!(!approval_card_answerable_in_place(false, 600.0, 500.0, 200));

        // Inside 1:1 Focus: ALWAYS answerable!
        assert!(approval_card_answerable_in_place(true, 100.0, 100.0, 15));
        assert!(approval_card_answerable_in_place(true, 600.0, 500.0, 200));
    }

    #[test]
    fn settings_validation_round_trips_migrates_retired_keys_and_rejects_bad_puts() {
        let base = ZoomSettings::default();
        assert_eq!(base.default_behavior, "auto_fit");
        assert_eq!(base.mode_100pct, "single_pane");
        assert_eq!(base.default_text_zoom_pct, 100);
        assert_eq!(ZOOM_SETTINGS.len(), 3);
        assert_eq!(
            ZOOM_SETTINGS.iter().map(|s| s.key).collect::<Vec<_>>(),
            vec!["default_behavior", "mode_100pct", "default_text_zoom_pct"]
        );

        let ok = apply_settings_patch(
            &base,
            &json!({
                "default_behavior": "manual_only",
                "mode_100pct": "all_panes_scrollbars",
                "default_text_zoom_pct": 125
            }),
        )
        .unwrap();
        assert_eq!(ok.default_behavior, "manual_only");
        assert_eq!(ok.mode_100pct, "all_panes_scrollbars");
        assert_eq!(ok.default_text_zoom_pct, 125);

        // Retired & invalid keys strictly rejected with 400 on PUT.
        for bad in [
            json!({ "evil_key": true }),
            json!({ "show_hover_callout": false }),
            json!({ "min_zoom_floor_pct": 40 }),
            json!({ "min_zoom_floor_pct": 60 }),
            json!({ "default_text_zoom_pct": 80 }),
            json!({ "default_text_zoom_pct": 100.5 }),
            json!({ "default_text_zoom_pct": "125" }),
            json!({ "default_behavior": "bogus" }),
            json!({ "mode_100pct": "bogus" }),
        ] {
            assert_eq!(
                apply_settings_patch(&base, &bad).unwrap_err().http_status(),
                400,
                "expected 400 for {bad}"
            );
        }

        // Disk migration silently strips retired show_hover_callout and min_zoom_floor_pct.
        let (migrated, corrupt) = decode_settings_from_disk(Some(json!({
            "default_behavior": "manual_only",
            "min_zoom_floor_pct": 50,
            "show_hover_callout": false,
            "mode_100pct": "all_panes_scrollbars"
        })));
        assert!(!corrupt);
        assert_eq!(migrated.default_behavior, "manual_only");
        assert_eq!(migrated.mode_100pct, "all_panes_scrollbars");
        assert_eq!(migrated.default_text_zoom_pct, 100);

        for bad_disk in [
            json!({ "default_behavior": "bogus" }),
            json!({ "default_text_zoom_pct": 85 }),
            json!({ "extra_key": 1 }),
            json!("not-an-object"),
        ] {
            let (fallback, was_corrupt) = decode_settings_from_disk(Some(bad_disk.clone()));
            assert!(was_corrupt, "expected corrupt_fallback for {bad_disk}");
            assert_eq!(fallback, ZoomSettings::default());
        }
    }

    #[test]
    fn header_mode_toggle_and_text_zoom_stepping_and_reconcile() {
        let mut tab = TabZoomState::default();
        // Roomy Zoom -> 1-click toggles to 75% ManualScale.
        assert_eq!(
            toggle_pane_mode_click(&mut tab, "p1", PaneMode::Zoom, 600.0, 500.0, true, 100, true),
            ModeToggleOutcome::Updated
        );
        assert_eq!(tab.pane_scales.get("p1"), Some(&PaneScaleState::Manual(75)));
        // Clicking again in roomy ManualScale resets back to Auto (Zoom).
        assert_eq!(
            toggle_pane_mode_click(&mut tab, "p1", PaneMode::ManualScale, 600.0, 500.0, true, 100, true),
            ModeToggleOutcome::Updated
        );
        assert!(!tab.pane_scales.contains_key("p1"));
        // AutoScale below threshold -> opens 1:1 Focus.
        assert_eq!(
            toggle_pane_mode_click(&mut tab, "p2", PaneMode::AutoScale, 200.0, 200.0, true, 52, true),
            ModeToggleOutcome::OpenFocus
        );

        // Text Zoom stepping & reconciliation.
        assert_eq!(step_text_zoom_pct(100, true), 115);
        assert_eq!(step_text_zoom_pct(115, true), 125);
        assert_eq!(step_text_zoom_pct(150, true), 150);
        assert_eq!(step_text_zoom_pct(100, false), 90);
        assert_eq!(step_text_zoom_pct(90, false), 75);
        assert_eq!(step_text_zoom_pct(75, false), 75);
        assert!(set_pane_text_zoom(&mut tab, "p1", 125, 100));
        assert_eq!(current_pane_text_zoom_pct(&tab, "p1", 100), 125);
        assert!(reconcile_tab(&mut tab, &ids(&["p2"])));
        assert!(!tab.pane_text_zooms.contains_key("p1"));
    }

    #[test]
    fn stepping_and_nearest_step_cover_15_to_200() {
        assert_eq!(nearest_pane_step(0), 15);
        assert_eq!(nearest_pane_step(15), 15);
        assert_eq!(nearest_pane_step(72), 70);
        assert_eq!(nearest_pane_step(73), 75);
        assert_eq!(nearest_pane_step(200), 200);
        assert_eq!(nearest_pane_step(250), 200);
        assert_eq!(step_pane_scale_pct(15, false), 15);
        assert_eq!(step_pane_scale_pct(15, true), 20);
        assert_eq!(step_pane_scale_pct(195, true), 200);
        assert_eq!(step_pane_scale_pct(200, true), 200);
        assert_eq!(step_pane_scale_pct(71, true), 75);
        assert_eq!(step_pane_scale_pct(71, false), 70);
    }

    #[test]
    fn wheel_accumulator_and_layout_save_filter_and_elevated_rect() {
        let mut accum = HashMap::new();
        assert_eq!(accumulate_wheel_zoom_step(&mut accum, "p1", 100.0), Some(false));
        assert_eq!(accumulate_wheel_zoom_step(&mut accum, "p1", -120.0), Some(true));
        let (x, y, w, h) = elevated_focus_rect((1440.0, 900.0));
        assert!(x >= 8.0 && y >= 8.0 && w > 800.0 && h > 500.0);

        let zoomed: HashSet<String> = ["t1".to_owned()].into_iter().collect();
        let prev = vec![("t1".into(), "p1".into(), "layout-a".into())];
        let next_focus_only = vec![("t1".into(), "p2".into(), "layout-a".into())];
        assert!(!layout_differs_beyond_zoom_focus("t1", "t1", &prev, &next_focus_only, &zoomed));
    }
}
