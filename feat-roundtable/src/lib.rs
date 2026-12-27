//! Isolated pure-Rust domain crate for the `round-table-2d` prototype feature.
//!
//! Owns the feature manifest, typed settings contract, fail-closed loopback proxy allowlist and
//! payload validators, and pure-Rust Round Table / Code Maps models and layout engines. Depends
//! strictly on `feature-slots`, `serde`, and `serde_json`.

pub mod doc;
pub mod fit;
pub mod map_layout;
pub mod map_model;
pub mod nav_types;
pub mod proxy_policy;
pub mod route;

use feature_slots::{
    FeatureError, FeatureHandler, FeatureIntent, FeatureManifest, FeatureRpcRequest,
    FeatureRpcResponse, FeatureSettingKind, FeatureSettingOption, FeatureSettingSpec,
    FeatureTier, HostDoors, RoundTableMetadata, UiSurface,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Shared prototype flag name for 2D Map Debugger & Round Table.
pub const FLAG: &str = "round-table-2d";
/// Key under `state/features/round-table-2d.json` storing persisted settings.
pub const SETTINGS_KEY: &str = "settings";
/// Default local spike-service HTTP port (loopback only).
pub const DEFAULT_SERVICE_PORT: u16 = 8151;
/// Default initial viewpoint when opening a Round Table pane.
pub const DEFAULT_VIEWPOINT: &str = "floor_plan";

pub const VIEWPOINTS: &[&str] = &[
    "floor_plan",
    "system_view",
    "entity_view",
    "grid",
    "history",
];

pub const VIEWPOINT_OPTIONS: &[FeatureSettingOption] = &[
    FeatureSettingOption {
        value: "floor_plan",
        label: "Floor plan",
        detail: "Start on the 2D Round Table room with desks, blocks, doors, and walls.",
    },
    FeatureSettingOption {
        value: "system_view",
        label: "System view",
        detail: "Start on the System view interactive code map.",
    },
    FeatureSettingOption {
        value: "entity_view",
        label: "Entity view",
        detail: "Start on the Entity view interactive code map.",
    },
    FeatureSettingOption {
        value: "grid",
        label: "Grid",
        detail: "Start on the data access spreadsheet grid.",
    },
    FeatureSettingOption {
        value: "history",
        label: "History",
        detail: "Start on the repository commit history view.",
    },
];

pub const SETTINGS: &[FeatureSettingSpec] = &[
    FeatureSettingSpec {
        key: "service_port",
        label: "Local map service port",
        description: "Loopback port (1024-65535) for the local map service on 127.0.0.1.",
        kind: FeatureSettingKind::IntRange {
            min: 1024,
            max: 65535,
            default: DEFAULT_SERVICE_PORT as i64,
            presets: &[8151],
        },
    },
    FeatureSettingSpec {
        key: "default_viewpoint",
        label: "Default viewpoint",
        description: "Viewpoint opened first when launching a new 2D Map Debugger pane.",
        kind: FeatureSettingKind::Select {
            options: VIEWPOINT_OPTIONS,
            default: DEFAULT_VIEWPOINT,
        },
    },
    FeatureSettingSpec {
        key: "allow_writes",
        label: "Allow map rebuilds and flush",
        description: "Enable opt-in map regeneration, commit map builds, and store flush actions. Desk placement always stays available.",
        kind: FeatureSettingKind::Toggle { default: false },
    },
];

pub const ROUND_TABLE_MANIFEST: FeatureManifest = FeatureManifest {
    flag: FLAG,
    label: "2D Map Debugger & Round Table",
    summary: "Inspect code architecture as a live 2D Round Table floor plan, System/Entity/Grid code maps, and commit history.",
    tier: FeatureTier::Prototype,
    owner_story: "round-table-2d",
    surfaces: &[UiSurface::WorkspacePane, UiSurface::Settings],
    conflicts_with: &[],
    settings: SETTINGS,
    corrupt_store_fallback: true,
    round_table: RoundTableMetadata {
        doors: &["feature_data"],
        resources_read: &["feature_data.round-table-2d"],
        resources_written: &["feature_data.round-table-2d"],
        source_crate: "feat-roundtable",
    },
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundTableSettings {
    #[serde(default = "default_service_port")]
    pub service_port: u16,
    #[serde(default = "default_viewpoint")]
    pub default_viewpoint: String,
    #[serde(default)]
    pub allow_writes: bool,
}

fn default_service_port() -> u16 {
    DEFAULT_SERVICE_PORT
}

fn default_viewpoint() -> String {
    DEFAULT_VIEWPOINT.to_owned()
}

impl Default for RoundTableSettings {
    fn default() -> Self {
        Self {
            service_port: DEFAULT_SERVICE_PORT,
            default_viewpoint: DEFAULT_VIEWPOINT.to_owned(),
            allow_writes: false,
        }
    }
}

impl RoundTableSettings {
    pub fn initial_viewpoint(&self) -> nav_types::Viewpoint {
        match self.default_viewpoint.as_str() {
            "system_view" => nav_types::Viewpoint::SystemView,
            "entity_view" => nav_types::Viewpoint::EntityView,
            "grid" => nav_types::Viewpoint::Grid,
            "history" => nav_types::Viewpoint::History,
            _ => nav_types::Viewpoint::FloorPlan,
        }
    }
}

/// Decode persisted settings from disk, falling back to safe defaults if any field is missing,
/// out of range, or corrupt.
pub fn decode_settings_from_disk(stored: Option<Value>) -> RoundTableSettings {
    let Some(Value::Object(map)) = stored else {
        return RoundTableSettings::default();
    };
    let mut out = RoundTableSettings::default();
    if let Some(p) = map.get("service_port").and_then(Value::as_u64) {
        if (1024..=65535).contains(&p) {
            let port = p as u16;
            if !proxy_policy::RESERVED_PIONEER_PORTS.contains(&port) {
                out.service_port = port;
            }
        }
    }
    if let Some(vp) = map.get("default_viewpoint").and_then(Value::as_str) {
        if VIEWPOINTS.contains(&vp) {
            out.default_viewpoint = vp.to_owned();
        }
    }
    if let Some(aw) = map.get("allow_writes").and_then(Value::as_bool) {
        out.allow_writes = aw;
    }
    out
}

/// Validate and apply a partial settings patch from `PUT /api/features/round-table-2d/settings`.
pub fn apply_settings_patch(
    current: &RoundTableSettings,
    patch: &Value,
) -> Result<RoundTableSettings, FeatureError> {
    let obj = patch.as_object().ok_or_else(|| FeatureError::InvalidInput {
        message: "settings update must be a JSON object".into(),
    })?;
    let mut next = current.clone();
    for (k, v) in obj {
        match k.as_str() {
            "service_port" => {
                let raw = v.as_i64().ok_or_else(|| FeatureError::InvalidInput {
                    message: "service_port must be an integer in 1024..=65535".into(),
                })?;
                if !(1024..=65535).contains(&raw) {
                    return Err(FeatureError::InvalidInput {
                        message: "service_port must be between 1024 and 65535".into(),
                    });
                }
                let port = raw as u16;
                if proxy_policy::RESERVED_PIONEER_PORTS.contains(&port) {
                    return Err(FeatureError::InvalidInput {
                        message: format!("port {port} is reserved for Pioneer services"),
                    });
                }
                next.service_port = port;
            }
            "default_viewpoint" => {
                let vp = v.as_str().ok_or_else(|| FeatureError::InvalidInput {
                    message: "default_viewpoint must be a string".into(),
                })?;
                if !VIEWPOINTS.contains(&vp) {
                    return Err(FeatureError::InvalidInput {
                        message: format!(
                            "default_viewpoint must be one of: {}",
                            VIEWPOINTS.join(", ")
                        ),
                    });
                }
                next.default_viewpoint = vp.to_owned();
            }
            "allow_writes" => {
                let aw = v.as_bool().ok_or_else(|| FeatureError::InvalidInput {
                    message: "allow_writes must be a boolean".into(),
                })?;
                next.allow_writes = aw;
            }
            other => {
                return Err(FeatureError::InvalidInput {
                    message: format!("unknown setting '{other}'"),
                });
            }
        }
    }
    Ok(next)
}

#[derive(Debug, Default)]
pub struct RoundTableFeature;

static HANDLER: RoundTableFeature = RoundTableFeature;

pub fn handler() -> &'static RoundTableFeature {
    &HANDLER
}

impl FeatureHandler for RoundTableFeature {
    fn manifest(&self) -> &'static FeatureManifest {
        &ROUND_TABLE_MANIFEST
    }

    fn handle_rpc(
        &self,
        doors: &dyn HostDoors,
        req: &FeatureRpcRequest,
    ) -> Result<FeatureRpcResponse, FeatureError> {
        let current = decode_settings_from_disk(doors.read_feature_data(FLAG, SETTINGS_KEY)?);
        match req.method.as_str() {
            "settings" => {
                if req.params.is_null() {
                    Ok(FeatureRpcResponse {
                        result: json!({
                            "flag": FLAG,
                            "values": current,
                            "schema": ROUND_TABLE_MANIFEST.settings,
                        }),
                        intents: Vec::new(),
                    })
                } else {
                    let next = apply_settings_patch(&current, &req.params)?;
                    let val = serde_json::to_value(&next).map_err(|e| FeatureError::Internal {
                        message: format!("serialize settings: {e}"),
                    })?;
                    Ok(FeatureRpcResponse {
                        result: json!({
                            "flag": FLAG,
                            "values": next,
                            "schema": ROUND_TABLE_MANIFEST.settings,
                        }),
                        intents: vec![FeatureIntent::SetFeatureData {
                            key: SETTINGS_KEY.to_owned(),
                            value: val,
                        }],
                    })
                }
            }
            "health" => Ok(FeatureRpcResponse {
                result: json!({
                    "flag": FLAG,
                    "service_port": current.service_port,
                    "allow_writes": current.allow_writes,
                    "default_viewpoint": current.default_viewpoint,
                }),
                intents: Vec::new(),
            }),
            other => Err(FeatureError::UnknownMethod {
                flag: FLAG.to_owned(),
                method: other.to_owned(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use feature_slots::FeatureSnapshot;

    struct MemDoors(Option<Value>);
    impl HostDoors for MemDoors {
        fn snapshot(&self) -> FeatureSnapshot {
            FeatureSnapshot::default()
        }
        fn read_feature_data(&self, _flag: &str, _key: &str) -> Result<Option<Value>, FeatureError> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn settings_defaults_patch_and_validation() {
        let cur = decode_settings_from_disk(None);
        assert_eq!(cur.service_port, 8151);
        assert_eq!(cur.default_viewpoint, "floor_plan");
        assert!(!cur.allow_writes);

        let updated = apply_settings_patch(
            &cur,
            &json!({ "service_port": 9151, "default_viewpoint": "grid", "allow_writes": true }),
        )
        .unwrap();
        assert_eq!(updated.service_port, 9151);
        assert_eq!(updated.default_viewpoint, "grid");
        assert!(updated.allow_writes);

        assert!(apply_settings_patch(&cur, &json!({ "service_port": 80 })).is_err());
        assert!(apply_settings_patch(&cur, &json!({ "service_port": 8317 })).is_err());
        assert!(apply_settings_patch(&cur, &json!({ "service_port": 8491 })).is_err());
        assert!(apply_settings_patch(&cur, &json!({ "default_viewpoint": "bogus" })).is_err());
        assert!(apply_settings_patch(&cur, &json!({ "unknown_key": true })).is_err());
    }

    #[test]
    fn corrupt_disk_values_fall_back_safely() {
        let s = decode_settings_from_disk(Some(json!({
            "service_port": 8317,
            "default_viewpoint": "nope",
            "allow_writes": "yes"
        })));
        assert_eq!(s, RoundTableSettings::default());
    }

    #[test]
    fn handler_rpc_get_put_and_health() {
        let doors = MemDoors(None);
        let get = handler()
            .handle_rpc(
                &doors,
                &FeatureRpcRequest {
                    flag: FLAG.into(),
                    method: "settings".into(),
                    params: Value::Null,
                },
            )
            .unwrap();
        assert_eq!(get.result["values"]["service_port"], 8151);
        assert!(get.intents.is_empty());

        let put = handler()
            .handle_rpc(
                &doors,
                &FeatureRpcRequest {
                    flag: FLAG.into(),
                    method: "settings".into(),
                    params: json!({ "allow_writes": true }),
                },
            )
            .unwrap();
        assert_eq!(put.result["values"]["allow_writes"], true);
        assert_eq!(put.intents.len(), 1);
    }
}
