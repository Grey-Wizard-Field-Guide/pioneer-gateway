//! Isolated domain contract, settings schema, project-slug mapping, and status model
//! for the `pioneer-hub-preview` prototype pane.
//!
//! Depends strictly on `feature-slots`, `serde`, and `serde_json` — zero imports of `host`,
//! `chat`, `wire`, `sandbox`, `agent-*`, or sibling `feat-*` crates.

use std::collections::BTreeMap;

use feature_slots::{
    FeatureError, FeatureHandler, FeatureIntent, FeatureManifest, FeatureRpcRequest,
    FeatureRpcResponse, FeatureTier, HostDoors, RoundTableMetadata, UiSurface,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const FLAG: &str = "pioneer-hub-preview";
pub const SETTINGS_KEY: &str = "hub_settings";
pub const MOUNT_PREFIX: &str = "/features/pioneer-hub-preview/hub";

/// Maximum length of a Hub project slug.
pub const MAX_SLUG_LEN: usize = 64;
/// Maximum number of workspace-to-Hub project mapping overrides persisted in settings.
pub const MAX_MAPPINGS: usize = 64;

/// Static manifest for the `pioneer-hub-preview` prototype feature.
pub const MANIFEST: FeatureManifest = FeatureManifest {
    flag: FLAG,
    label: "Pioneer Hub",
    summary: "Open Pioneer Hub boards, priorities, releases, and docs inside a Pioneer workspace pane without running a separate app.",
    tier: FeatureTier::Prototype,
    owner_story: "pioneer-hub-preview",
    surfaces: &[
        UiSurface::WorkspacePane,
        UiSurface::Sidebar,
        UiSurface::Settings,
    ],
    conflicts_with: &[],
    settings: &[],
    corrupt_store_fallback: true,
    round_table: RoundTableMetadata {
        doors: &["snapshot", "feature_data"],
        resources_read: &["projects"],
        resources_written: &["feature_data:pioneer-hub-preview"],
        source_crate: "feat-hub",
    },
};

/// Calm, plain-English settings for `Settings > Pioneer Hub` (Part 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubSettings {
    /// Optional custom Hub data folder path (None = instance-isolated default).
    #[serde(default)]
    pub data_dir: Option<String>,
    /// Follow the active Pioneer project tab automatically.
    #[serde(default = "default_follow_active")]
    pub follow_active_project: bool,
    /// Optional explicit Pioneer project name (lowercased) -> Hub project slug overrides.
    #[serde(default)]
    pub project_mappings: BTreeMap<String, String>,
}

fn default_follow_active() -> bool {
    true
}

impl Default for HubSettings {
    fn default() -> Self {
        Self {
            data_dir: None,
            follow_active_project: true,
            project_mappings: BTreeMap::new(),
        }
    }
}

/// High-level status for the embedded Pioneer Hub instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubStatusKind {
    Ready,
    InUseElsewhere,
    Off,
    Error,
}

/// Minimal project summary surfaced in Settings > Pioneer Hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubProjectBrief {
    pub id: String,
    pub name: String,
}

/// Status snapshot returned by `host/feature_rpc` (`pioneer-hub-preview` / `status`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubStatusSnapshot {
    pub kind: HubStatusKind,
    /// Plain-English label for the data folder shown in Settings.
    pub data_dir_display: String,
    /// True when using the automatic instance-isolated default folder.
    pub using_default_dir: bool,
    pub projects_count: usize,
    #[serde(default)]
    pub projects: Vec<HubProjectBrief>,
    /// Plain-English conflict or error message when `kind` is `InUseElsewhere` or `Error`.
    #[serde(default)]
    pub message: Option<String>,
    pub settings: HubSettings,
}

/// Validate a Hub project slug: lowercase ASCII alphanumerics, `-`, `_`, `1..=64` chars,
/// starting with an alphanumeric character (prevents path traversal and URL/hash injection).
pub fn valid_hub_slug(slug: &str) -> bool {
    if slug.is_empty() || slug.len() > MAX_SLUG_LEN {
        return false;
    }
    let mut chars = slug.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Normalize a human Pioneer project tab name into a candidate Hub project slug.
pub fn normalize_workspace_name(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch.is_whitespace()) && !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= MAX_SLUG_LEN {
            break;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Percent-encode a validated slug for safe embedding in the iframe hash fragment.
pub fn encode_slug_for_hash(slug: &str) -> String {
    let mut out = String::with_capacity(slug.len());
    for b in slug.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Resolve the active Hub project slug for a Pioneer workspace tab name.
pub fn resolve_project_slug(
    workspace_name: Option<&str>,
    settings: &HubSettings,
    available_slugs: &[String],
) -> Option<String> {
    if settings.follow_active_project
        && let Some(ws) = workspace_name
    {
        let key = ws.trim().to_ascii_lowercase();
        if let Some(mapped) = settings.project_mappings.get(&key)
            && valid_hub_slug(mapped)
            && (available_slugs.is_empty() || available_slugs.iter().any(|s| s == mapped))
        {
            return Some(mapped.clone());
        }
        let candidate = normalize_workspace_name(ws);
        if valid_hub_slug(&candidate)
            && available_slugs.iter().any(|s| s == &candidate)
        {
            return Some(candidate);
        }
    }
    available_slugs
        .iter()
        .find(|s| valid_hub_slug(s))
        .cloned()
}

/// Build the embedded same-origin iframe `src` URL for the Pioneer Hub pane.
pub fn embedded_iframe_src(project_slug: Option<&str>) -> String {
    match project_slug.filter(|s| valid_hub_slug(s)) {
        Some(slug) => format!(
            "{MOUNT_PREFIX}/?embed=1#project={}",
            encode_slug_for_hash(slug)
        ),
        None => format!("{MOUNT_PREFIX}/?embed=1"),
    }
}

/// Sanitize and validate incoming `HubSettings` updates.
pub fn sanitize_settings(mut input: HubSettings) -> Result<HubSettings, String> {
    if let Some(ref mut dir) = input.data_dir {
        let trimmed = dir.trim().to_owned();
        if trimmed.is_empty() {
            input.data_dir = None;
        } else if trimmed.contains('\0') || trimmed.len() > 1024 {
            return Err("Hub data folder path is invalid.".to_owned());
        } else {
            *dir = trimmed;
        }
    }
    if input.project_mappings.len() > MAX_MAPPINGS {
        return Err(format!(
            "Too many project mappings (maximum {MAX_MAPPINGS})."
        ));
    }
    let mut clean_map = BTreeMap::new();
    for (k, v) in input.project_mappings {
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim().to_ascii_lowercase();
        if key.is_empty() || key.len() > 128 {
            return Err("Workspace name in mapping is invalid.".to_owned());
        }
        if !valid_hub_slug(&val) {
            return Err(format!("Invalid Pioneer Hub project slug '{val}'."));
        }
        clean_map.insert(key, val);
    }
    input.project_mappings = clean_map;
    Ok(input)
}

/// Pure `FeatureHandler` for `pioneer-hub-preview` (used for metadata & settings storage).
pub struct HubFeature;

impl FeatureHandler for HubFeature {
    fn manifest(&self) -> &'static FeatureManifest {
        &MANIFEST
    }

    fn handle_rpc(
        &self,
        doors: &dyn HostDoors,
        req: &FeatureRpcRequest,
    ) -> Result<FeatureRpcResponse, FeatureError> {
        match req.method.as_str() {
            "manifest" => Ok(FeatureRpcResponse {
                result: serde_json::to_value(MANIFEST).unwrap_or(Value::Null),
                intents: Vec::new(),
            }),
            "settings" => {
                if req.params.is_null() {
                    let current = read_settings(doors);
                    Ok(FeatureRpcResponse {
                        result: serde_json::to_value(current).unwrap_or(Value::Null),
                        intents: Vec::new(),
                    })
                } else {
                    let parsed: HubSettings =
                        serde_json::from_value(req.params.clone()).map_err(|e| {
                            FeatureError::InvalidInput {
                                message: format!("invalid hub settings: {e}"),
                            }
                        })?;
                    let clean =
                        sanitize_settings(parsed).map_err(|message| FeatureError::InvalidInput {
                            message,
                        })?;
                    let val = serde_json::to_value(&clean).unwrap_or(json!({}));
                    Ok(FeatureRpcResponse {
                        result: val.clone(),
                        intents: vec![FeatureIntent::SetFeatureData {
                            key: SETTINGS_KEY.to_owned(),
                            value: val,
                        }],
                    })
                }
            }
            other => Err(FeatureError::InvalidInput {
                message: format!("unknown feat-hub method '{other}'"),
            }),
        }
    }
}

pub fn read_settings(doors: &dyn HostDoors) -> HubSettings {
    doors
        .read_feature_data(FLAG, SETTINGS_KEY)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value::<HubSettings>(v).ok())
        .and_then(|s| sanitize_settings(s).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_validation_and_encoding_reject_injection() {
        assert!(valid_hub_slug("pioneer"));
        assert!(valid_hub_slug("studio_2"));
        assert!(!valid_hub_slug(""));
        assert!(!valid_hub_slug("../etc"));
        assert!(!valid_hub_slug("Pioneer"));
        assert!(!valid_hub_slug("-leading"));
        assert!(!valid_hub_slug("a b"));
        assert_eq!(
            embedded_iframe_src(Some("studio")),
            "/features/pioneer-hub-preview/hub/?embed=1#project=studio"
        );
        assert_eq!(
            embedded_iframe_src(Some("../evil")),
            "/features/pioneer-hub-preview/hub/?embed=1"
        );
    }

    #[test]
    fn workspace_slug_resolution_prefers_mapping_then_normalized_match() {
        let mut settings = HubSettings::default();
        settings
            .project_mappings
            .insert("art department".into(), "studio".into());
        let avail = vec!["pioneer".into(), "studio".into()];
        assert_eq!(
            resolve_project_slug(Some("Art Department"), &settings, &avail).as_deref(),
            Some("studio")
        );
        assert_eq!(
            resolve_project_slug(Some("Pioneer"), &settings, &avail).as_deref(),
            Some("pioneer")
        );
        assert_eq!(
            resolve_project_slug(Some("Unknown Tab"), &settings, &avail).as_deref(),
            Some("pioneer")
        );
        settings.follow_active_project = false;
        assert_eq!(
            resolve_project_slug(Some("Art Department"), &settings, &avail).as_deref(),
            Some("pioneer")
        );
    }

    #[test]
    fn sanitize_settings_rejects_bad_slugs_and_null_bytes() {
        let bad = HubSettings {
            data_dir: Some("/tmp/bad\0path".into()),
            ..HubSettings::default()
        };
        assert!(sanitize_settings(bad).is_err());

        let mut bad_map = HubSettings::default();
        bad_map
            .project_mappings
            .insert("pioneer".into(), "../escape".into());
        assert!(sanitize_settings(bad_map).is_err());
    }
}
