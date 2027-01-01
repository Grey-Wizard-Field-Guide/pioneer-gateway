//! Narrow data-driven contract crate for isolated prototype features (`feat-*`).
//!
//! Every `feat-*` crate depends strictly on `feature-slots` (plus workspace `serde`/`serde_json`),
//! never on `host`, `chat`, `wire`, `sandbox`, or sibling `feat-*` crates.
//!
//! Feature handlers operate on read-only snapshots ([`FeatureSnapshot`]) retrieved through narrow
//! [`HostDoors`] capabilities and return pure typed [`FeatureIntent`] values. Host adapters enforce
//! authorization, feature flag gating (`FEATURE_DISABLED` / `-32004`), and side effects — never
//! exposing auth, OS sandbox configuration, `host_exec`, network reachability, or raw host state.
//!
//! [`scroll_anchor`] is explicitly permitted as the single pure scroll-anchoring math helper
//! alongside contract types (not a general utilities dumping ground), keeping scaled-viewport
//! resize anchoring decoupled from every feature crate.

pub mod input_bus;
pub mod scroll_anchor;

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// JSON-RPC error code returned when a disabled feature is invoked (fail-closed).
pub const FEATURE_DISABLED_CODE: i32 = -32004;

/// Minimum per-pane HUD scale percentage (`15%`).
pub const PANE_SCALE_MIN_PCT: u16 = 15;
/// Maximum per-pane HUD scale percentage (`200%`).
pub const PANE_SCALE_MAX_PCT: u16 = 200;
/// Minimum physical slot width (px) for `1:1` content mode and in-place approval cards.
pub const PANE_THRESHOLD_W: f64 = 380.0;
/// Minimum physical slot height (px) for `1:1` content mode and in-place approval cards.
pub const PANE_THRESHOLD_H: f64 = 300.0;

/// Unified safe scaled/miniature approval rule:
/// An in-pane approval card is answerable in place ONLY when:
/// - `is_1to1_focus == true`, OR
/// - `slot_w >= 380.0 && slot_h >= 300.0 && effective_scale == 100`.
pub fn approval_card_answerable_in_place(
    is_1to1_focus: bool,
    slot_w: f64,
    slot_h: f64,
    effective_scale: u16,
) -> bool {
    if is_1to1_focus {
        return true;
    }
    slot_w.is_finite()
        && slot_h.is_finite()
        && slot_w >= PANE_THRESHOLD_W
        && slot_h >= PANE_THRESHOLD_H
        && effective_scale == 100
}

/// Lifecycle tier of a feature flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureTier {
    /// Graduated for general release (may be enabled by default on clean installs).
    Graduated,
    /// Opt-in prototype (always OFF by default, toggleable in Settings -> Prototypes).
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

/// Static architecture metadata declared by a feature crate for boundary audits and conflict checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RoundTableMetadata {
    /// Narrow host capability doors this feature requests (e.g. `"snapshot"`, `"feature_data"`).
    pub doors: &'static [&'static str],
    /// Read-only host resources inspected by this feature.
    pub resources_read: &'static [&'static str],
    /// Scoped feature-owned resources mutated via typed intents.
    pub resources_written: &'static [&'static str],
    /// Workspace crate name implementing this feature.
    pub source_crate: &'static str,
}

/// One selectable option for a declarative [`FeatureSettingKind::Select`] setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FeatureSettingOption {
    pub value: &'static str,
    pub label: &'static str,
    pub detail: &'static str,
}

/// Typed control kind for a declarative prototype setting rendered inside Settings -> Prototypes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FeatureSettingKind {
    Toggle {
        default: bool,
    },
    Select {
        default: &'static str,
        options: &'static [FeatureSettingOption],
    },
    IntRange {
        default: i64,
        min: i64,
        max: i64,
        presets: &'static [i64],
    },
}

/// Static schema entry for one inline prototype setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FeatureSettingSpec {
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub kind: FeatureSettingKind,
}

/// Static descriptor for a feature module registered with the host router.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FeatureManifest {
    pub flag: &'static str,
    pub label: &'static str,
    pub summary: &'static str,
    pub tier: FeatureTier,
    pub owner_story: &'static str,
    pub surfaces: &'static [UiSurface],
    pub conflicts_with: &'static [&'static str],
    pub settings: &'static [FeatureSettingSpec],
    /// Whether a corrupt feature-store JSON file may fall back to defaults on read/write
    /// (true only for settings-only read-first prototypes; false for stateful stores).
    pub corrupt_store_fallback: bool,
    pub round_table: RoundTableMetadata,
}

/// Read-only summary of one session visible to a feature via [`HostDoors::snapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SessionRef {
    pub session_id: String,
    pub folder: String,
    pub agent: String,
    pub active: bool,
}

/// Immutable, read-only host snapshot handed into feature handlers.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FeatureSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_folder: Option<String>,
    #[serde(default)]
    pub sessions: Vec<SessionRef>,
    pub settings_rev: u64,
}

/// Pure typed intent emitted by a feature handler for the host adapter to validate and apply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FeatureIntent {
    /// Surface a short plain-language notice to the user.
    Notify { message: String },
    /// Emit a scoped feature notification payload on a named topic.
    EmitEvent { topic: String, payload: Value },
    /// Persist a JSON value in this feature's own isolated key/value namespace.
    SetFeatureData { key: String, value: Value },
    /// Delete a key from this feature's own isolated key/value namespace.
    ClearFeatureData { key: String },
}

/// Inbound RPC call routed to a feature module.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeatureRpcRequest {
    pub flag: String,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// Outbound RPC result and pure side-effect intents returned by a feature module.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FeatureRpcResponse {
    pub result: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub intents: Vec<FeatureIntent>,
}

/// Structured error returned by feature flag gating or a feature handler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "error", rename_all = "snake_case")]
pub enum FeatureError {
    /// Feature flag is off (fail-closed: JSON-RPC `-32004`, HTTP `404`).
    Disabled { flag: String },
    /// No feature handler is registered for the requested flag.
    UnknownFeature { flag: String },
    /// The feature is enabled, but does not implement the requested method.
    UnknownMethod { flag: String, method: String },
    /// Caller parameters failed validation.
    InvalidInput { message: String },
    /// Requested entity was not found.
    NotFound { message: String },
    /// Action refused by host policy or boundary rules.
    Denied { message: String },
    /// Concurrency conflict or precondition failure (HTTP `409 Conflict`).
    Conflict {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        message: String,
    },
    /// Request body or edited handoff exceeded server-enforced ceiling (HTTP `413 Payload Too Large`).
    PayloadTooLarge { message: String },
    /// Rate-limited / cooldown rejection (HTTP `429 Too Many Requests`).
    RateLimited {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        message: String,
    },
    /// Structured feature error carrying an explicit HTTP status, machine code, and optional
    /// JSON-serialized detail payload (e.g. `409 SUMMARIZER_CHANGED` carrying fresh status).
    Structured {
        status: u16,
        code: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail_json: Option<String>,
    },
    /// Internal failure inside the feature module.
    Internal { message: String },
}

impl FeatureError {
    /// JSON-RPC 2.0 error code for this error.
    pub fn json_rpc_code(&self) -> i32 {
        match self {
            Self::Disabled { .. } => FEATURE_DISABLED_CODE,
            Self::UnknownFeature { .. } | Self::UnknownMethod { .. } => -32601,
            Self::InvalidInput { .. } => -32602,
            Self::NotFound { .. } => -32001,
            Self::Denied { .. } => -32003,
            Self::Conflict { .. } => -32009,
            Self::PayloadTooLarge { .. } => -32013,
            Self::RateLimited { .. } => -32029,
            Self::Structured { status, .. } => -32000 - (*status as i32 % 100),
            Self::Internal { .. } => -32603,
        }
    }

    /// HTTP status code for this error.
    pub fn http_status(&self) -> u16 {
        match self {
            Self::Disabled { .. }
            | Self::UnknownFeature { .. }
            | Self::UnknownMethod { .. }
            | Self::NotFound { .. } => 404,
            Self::InvalidInput { .. } => 400,
            Self::Denied { .. } => 403,
            Self::Conflict { .. } => 409,
            Self::PayloadTooLarge { .. } => 413,
            Self::RateLimited { .. } => 429,
            Self::Structured { status, .. } => *status,
            Self::Internal { .. } => 500,
        }
    }
}

impl fmt::Display for FeatureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled { flag } => write!(f, "FEATURE_DISABLED: prototype '{flag}' is off"),
            Self::UnknownFeature { flag } => write!(f, "unknown feature '{flag}'"),
            Self::UnknownMethod { flag, method } => write!(f, "feature '{flag}' has no method '{method}'"),
            Self::InvalidInput { message } => write!(f, "invalid input: {message}"),
            Self::NotFound { message } => write!(f, "not found: {message}"),
            Self::Denied { message } => write!(f, "denied: {message}"),
            Self::Conflict { code: Some(code), message } => write!(f, "{code}: {message}"),
            Self::Conflict { code: None, message } => write!(f, "conflict: {message}"),
            Self::PayloadTooLarge { message } => write!(f, "payload too large: {message}"),
            Self::RateLimited { code: Some(code), message } => write!(f, "{code}: {message}"),
            Self::RateLimited { code: None, message } => write!(f, "rate limited: {message}"),
            Self::Structured { code, message, .. } => write!(f, "{code}: {message}"),
            Self::Internal { message } => write!(f, "internal error: {message}"),
        }
    }
}

impl std::error::Error for FeatureError {}

/// Narrow read-only capability interface exposed by the host to feature crates.
///
/// Explicitly excludes authentication, OS sandbox configuration, `host_exec`,
/// network reachability, and mutable access to host state.
pub trait HostDoors: Send + Sync {
    /// Capture an immutable point-in-time snapshot of safe session and settings metadata.
    fn snapshot(&self) -> FeatureSnapshot;

    /// Read a previously stored value from this feature's isolated data namespace.
    fn read_feature_data(&self, flag: &str, key: &str) -> Result<Option<Value>, FeatureError>;
}

/// Page-side privacy hooks supplied by the host UI shell so isolated feature views
/// filter private-project entries and mask free-text fields uniformly when Privacy Mode is ON.
#[derive(Clone, Copy)]
pub struct FeaturePrivacyHooks {
    pub hidden: fn(Option<&str>, &str) -> bool,
    pub mask_name: fn(&str, &str) -> String,
    pub mask_text: fn(&str) -> String,
}

fn passthrough_hidden(_chat: Option<&str>, _folder: &str) -> bool {
    false
}

fn passthrough_mask_name(_full: &str, shown: &str) -> String {
    shown.to_owned()
}

fn passthrough_mask_text(text: &str) -> String {
    text.to_owned()
}

impl Default for FeaturePrivacyHooks {
    fn default() -> Self {
        Self {
            hidden: passthrough_hidden,
            mask_name: passthrough_mask_name,
            mask_text: passthrough_mask_text,
        }
    }
}

impl fmt::Debug for FeaturePrivacyHooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FeaturePrivacyHooks").finish_non_exhaustive()
    }
}

impl FeaturePrivacyHooks {
    /// Returns `true` when an entry belonging to `chat` / `folder` must be omitted from display.
    pub fn is_hidden(&self, chat: Option<&str>, folder: &str) -> bool {
        (self.hidden)(chat, folder)
    }

    /// Mask a folder's display name using its full path and shown label.
    pub fn folder_name(&self, full: &str, shown: &str) -> String {
        (self.mask_name)(full, shown)
    }

    /// Mask a free-text display string (role, mission, standing rules, handoff, title).
    pub fn text(&self, raw: &str) -> String {
        (self.mask_text)(raw)
    }
}

/// Trait implemented by an isolated feature module.
pub trait FeatureHandler: Send + Sync {
    fn manifest(&self) -> &'static FeatureManifest;

    fn handle_rpc(
        &self,
        doors: &dyn HostDoors,
        req: &FeatureRpcRequest,
    ) -> Result<FeatureRpcResponse, FeatureError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct MockDoors {
        snap: FeatureSnapshot,
    }

    impl HostDoors for MockDoors {
        fn snapshot(&self) -> FeatureSnapshot {
            self.snap.clone()
        }

        fn read_feature_data(&self, flag: &str, key: &str) -> Result<Option<Value>, FeatureError> {
            if flag == "demo-proto" && key == "counter" {
                Ok(Some(json!(3)))
            } else {
                Ok(None)
            }
        }
    }

    struct DemoFeature;

    const DEMO_MANIFEST: FeatureManifest = FeatureManifest {
        flag: "demo-proto",
        label: "Demo prototype",
        summary: "Verifies pure snapshot-in, intent-out contract",
        tier: FeatureTier::Prototype,
        owner_story: "prototype-rails",
        surfaces: &[UiSurface::Settings],
        conflicts_with: &[],
        settings: &[],
        corrupt_store_fallback: false,
        round_table: RoundTableMetadata {
            doors: &["snapshot", "feature_data"],
            resources_read: &["sessions.summary", "feature_data.demo-proto"],
            resources_written: &["feature_data.demo-proto"],
            source_crate: "feature-slots",
        },
    };

    impl FeatureHandler for DemoFeature {
        fn manifest(&self) -> &'static FeatureManifest {
            &DEMO_MANIFEST
        }

        fn handle_rpc(
            &self,
            doors: &dyn HostDoors,
            req: &FeatureRpcRequest,
        ) -> Result<FeatureRpcResponse, FeatureError> {
            match req.method.as_str() {
                "ping" => {
                    let snap = doors.snapshot();
                    let cur = doors
                        .read_feature_data(&req.flag, "counter")?
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    Ok(FeatureRpcResponse {
                        result: json!({
                            "sessions": snap.sessions.len(),
                            "settings_rev": snap.settings_rev,
                            "counter": cur,
                        }),
                        intents: vec![FeatureIntent::SetFeatureData {
                            key: "counter".into(),
                            value: json!(cur + 1),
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

    #[test]
    fn disabled_error_maps_to_fail_closed_codes() {
        let err = FeatureError::Disabled { flag: "sample-proto".into() };
        assert_eq!(err.json_rpc_code(), FEATURE_DISABLED_CODE);
        assert_eq!(err.json_rpc_code(), -32004);
        assert_eq!(err.http_status(), 404);
        assert!(err.to_string().contains("FEATURE_DISABLED"));
    }

    #[test]
    fn pure_snapshot_in_intent_out_handler_round_trips() {
        let doors = MockDoors {
            snap: FeatureSnapshot {
                active_session: Some("s1".into()),
                active_folder: Some("/tmp/demo".into()),
                sessions: vec![SessionRef {
                    session_id: "s1".into(),
                    folder: "/tmp/demo".into(),
                    agent: "codex".into(),
                    active: true,
                }],
                settings_rev: 12,
            },
        };
        let req = FeatureRpcRequest {
            flag: "demo-proto".into(),
            method: "ping".into(),
            params: json!({}),
        };
        let feature = DemoFeature;
        assert_eq!(feature.manifest().tier, FeatureTier::Prototype);
        assert_eq!(feature.manifest().round_table.doors, &["snapshot", "feature_data"]);
        let resp = feature.handle_rpc(&doors, &req).unwrap();
        assert_eq!(resp.result, json!({ "sessions": 1, "settings_rev": 12, "counter": 3 }));
        assert_eq!(
            resp.intents,
            vec![FeatureIntent::SetFeatureData { key: "counter".into(), value: json!(4) }]
        );

        let encoded = serde_json::to_string(&resp).unwrap();
        let decoded: FeatureRpcResponse = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, resp);
    }

    #[test]
    fn unknown_method_returns_not_found_and_method_not_found_code() {
        let doors = MockDoors { snap: FeatureSnapshot::default() };
        let req = FeatureRpcRequest {
            flag: "demo-proto".into(),
            method: "nope".into(),
            params: Value::Null,
        };
        let err = DemoFeature.handle_rpc(&doors, &req).unwrap_err();
        assert_eq!(err.json_rpc_code(), -32601);
        assert_eq!(err.http_status(), 404);
    }

    #[test]
    fn privacy_hooks_default_passes_through_and_custom_hooks_filter_and_mask() {
        let def = FeaturePrivacyHooks::default();
        assert!(!def.is_hidden(Some("s1"), "/work/secret"));
        assert_eq!(def.folder_name("/work/secret", "secret"), "secret");
        assert_eq!(def.text("hello secret"), "hello secret");

        let strict = FeaturePrivacyHooks {
            hidden: |chat, folder| chat == Some("s-priv") || folder.contains("/private"),
            mask_name: |full, shown| {
                if full.contains("/work/") {
                    "Folder 1".into()
                } else {
                    shown.to_owned()
                }
            },
            mask_text: |t| t.replace("Acme", "[redacted]"),
        };
        assert!(strict.is_hidden(Some("s-priv"), "/work/public"));
        assert!(strict.is_hidden(None, "/work/private/repo"));
        assert!(!strict.is_hidden(Some("s-pub"), "/work/public"));
        assert_eq!(strict.folder_name("/work/app", "app"), "Folder 1");
        assert_eq!(strict.text("Build Acme release"), "Build [redacted] release");
    }
}
