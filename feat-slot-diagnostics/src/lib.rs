//! Read-only diagnostic prototype proving `feat-*` -> `feature-slots` isolation end to end.
//!
//! Depends strictly on `feature-slots` and `serde_json`: zero access to `host`, `chat`, `wire`,
//! `sandbox`, or sibling `feat-*` crates.

use feature_slots::{
    FeatureError, FeatureHandler, FeatureManifest, FeatureRpcRequest, FeatureRpcResponse,
    FeatureTier, HostDoors, RoundTableMetadata, UiSurface,
};
use serde_json::json;

/// Shared flag name matching `wire::devflags::PROTOTYPE_SLOT_DIAGNOSTICS`.
pub const FLAG: &str = "prototype-slot-diagnostics";

/// Static Round Table and catalog metadata for the diagnostics prototype.
pub const MANIFEST: FeatureManifest = FeatureManifest {
    flag: FLAG,
    label: "Feature slot diagnostics",
    summary: "Read-only status check for verifying prototype toggles and isolated feature-slot dispatch.",
    tier: FeatureTier::Prototype,
    owner_story: "prototype-rails",
    surfaces: &[UiSurface::Settings],
    conflicts_with: &[],
    settings: &[],
    corrupt_store_fallback: false,
    round_table: RoundTableMetadata {
        doors: &["snapshot"],
        resources_read: &["sessions.summary", "settings.rev"],
        resources_written: &[],
        source_crate: "feat-slot-diagnostics",
    },
};

/// Isolated read-only diagnostic handler implementing [`FeatureHandler`].
pub struct SlotDiagnosticsFeature;

impl FeatureHandler for SlotDiagnosticsFeature {
    fn manifest(&self) -> &'static FeatureManifest {
        &MANIFEST
    }

    fn handle_rpc(
        &self,
        doors: &dyn HostDoors,
        req: &FeatureRpcRequest,
    ) -> Result<FeatureRpcResponse, FeatureError> {
        match req.method.as_str() {
            "status" => {
                let snap = doors.snapshot();
                Ok(FeatureRpcResponse {
                    result: json!({
                        "flag": req.flag,
                        "active": true,
                        "settings_rev": snap.settings_rev,
                        "session_count": snap.sessions.len(),
                        "source_crate": MANIFEST.round_table.source_crate,
                    }),
                    intents: Vec::new(),
                })
            }
            other => Err(FeatureError::UnknownMethod {
                flag: req.flag.clone(),
                method: other.to_owned(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use feature_slots::{FeatureSnapshot, SessionRef};

    struct TestDoors;

    impl HostDoors for TestDoors {
        fn snapshot(&self) -> FeatureSnapshot {
            FeatureSnapshot {
                active_session: Some("s1".into()),
                active_folder: Some("/tmp/sample".into()),
                sessions: vec![SessionRef {
                    session_id: "s1".into(),
                    folder: "/tmp/sample".into(),
                    agent: "codex".into(),
                    active: true,
                }],
                settings_rev: 7,
            }
        }

        fn read_feature_data(&self, _flag: &str, _key: &str) -> Result<Option<serde_json::Value>, FeatureError> {
            Ok(None)
        }
    }

    #[test]
    fn status_method_reads_only_through_host_doors_snapshot() {
        let handler = SlotDiagnosticsFeature;
        assert_eq!(handler.manifest().flag, FLAG);
        assert_eq!(handler.manifest().tier, FeatureTier::Prototype);
        let req = FeatureRpcRequest {
            flag: FLAG.into(),
            method: "status".into(),
            params: serde_json::Value::Null,
        };
        let resp = handler.handle_rpc(&TestDoors, &req).unwrap();
        assert_eq!(resp.result["active"], true);
        assert_eq!(resp.result["session_count"], 1);
        assert_eq!(resp.result["settings_rev"], 7);
        assert_eq!(resp.result["source_crate"], "feat-slot-diagnostics");
        assert!(resp.intents.is_empty());
    }
}
