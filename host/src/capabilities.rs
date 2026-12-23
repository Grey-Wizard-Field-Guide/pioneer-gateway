//! Persistent live ACP capability store (`<state>/agent-capabilities.json`).
//!
//! Records observed ACP `initialize` capabilities (for both v1 and v2 handshakes) atomically to disk so
//! `Settings → Agents` renders the real capability matrix automatically with zero stale hand-written prose.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use wire::ObservedCapabilities;

const FILE_NAME: &str = "agent-capabilities.json";

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct DiskFile {
    #[serde(default = "schema_v1")]
    schema_version: u32,
    #[serde(default)]
    agents: BTreeMap<String, ObservedCapabilities>,
}

fn schema_v1() -> u32 {
    1
}

/// Thread-safe store for `<state>/agent-capabilities.json`.
#[derive(Debug, Default)]
pub struct CapabilitiesStore {
    path: PathBuf,
    agents: BTreeMap<String, ObservedCapabilities>,
}

impl CapabilitiesStore {
    /// Load existing observed capabilities from `<state_dir>/agent-capabilities.json` (empty on first boot).
    pub fn load(state_dir: &Path) -> Self {
        let path = state_dir.join(FILE_NAME);
        let agents = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<DiskFile>(&s).ok())
            .map(|f| f.agents)
            .unwrap_or_default();
        Self { path, agents }
    }

    /// Look up the last observed capabilities for `agent_id`.
    pub fn get(&self, agent_id: &str) -> Option<ObservedCapabilities> {
        self.agents.get(agent_id).cloned()
    }

    /// Snapshot of all observed capabilities keyed by agent ID.
    pub fn all(&self) -> BTreeMap<String, ObservedCapabilities> {
        self.agents.clone()
    }

    /// Record new observed capabilities for `agent_id` and persist atomically if changed (ignoring `observed_at`
    /// churn when nothing functional changed, while always writing on first observation or version/cap change).
    pub fn record(&mut self, agent_id: &str, caps: ObservedCapabilities) -> bool {
        let changed = match self.agents.get(agent_id) {
            Some(prev) => !same_caps(prev, &caps),
            None => true,
        };
        self.agents.insert(agent_id.to_owned(), caps);
        if changed {
            self.save();
        }
        changed
    }

    fn save(&self) {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let doc = DiskFile { schema_version: 1, agents: self.agents.clone() };
        let Ok(json) = serde_json::to_string_pretty(&doc) else { return };
        let tmp = self.path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

fn same_caps(a: &ObservedCapabilities, b: &ObservedCapabilities) -> bool {
    let mut a2 = a.clone();
    let mut b2 = b.clone();
    a2.observed_at.clear();
    b2.observed_at.clear();
    a2 == b2
}

/// Format current wall-clock time as RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`) with zero extra crate deps.
pub fn now_rfc3339_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    unix_to_rfc3339(secs)
}

fn unix_to_rfc3339(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;
    // Howard Hinnant's civil_from_days algorithm (exact UTC Gregorian date).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_store_round_trips_and_deduplicates_writes() {
        let dir = std::env::temp_dir().join(format!("pioneer-caps-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut store = CapabilitiesStore::load(&dir);
        assert!(store.get("codex").is_none());

        let caps = ObservedCapabilities {
            protocol_version: 2,
            server_name: "@agentclientprotocol/codex-acp".into(),
            server_version: "2.14.1".into(),
            observed_at: "2026-12-13T19:00:00Z".into(),
            resume_session: true,
            fork_session: true,
            list_sessions: true,
            prompt_image: true,
            mcp_http: true,
            steering: true,
            subagents: true,
            auth_methods: vec!["API Key".into(), "ChatGPT".into()],
            ..Default::default()
        };
        assert!(store.record("codex", caps.clone()));
        // Re-recording identical capabilities with a newer timestamp reports unchanged.
        let mut same = caps.clone();
        same.observed_at = "2026-12-13T19:05:00Z".into();
        assert!(!store.record("codex", same));

        // Reload from disk and verify exact round-trip + matrix rows.
        let reloaded = CapabilitiesStore::load(&dir);
        let got = reloaded.get("codex").expect("persisted on disk");
        assert_eq!(got.protocol_version, 2);
        assert_eq!(got.server_version, "2.14.1");
        assert!(got.fork_session && got.mcp_http && got.steering);
        let rows = got.matrix_rows();
        assert!(rows.iter().any(|(k, ok, v)| *k == "Protocol" && *ok && v.contains("ACP v2") && v.contains("2.14.1")));
        assert!(rows.iter().any(|(k, ok, v)| *k == "MCP servers" && *ok && v.contains("HTTP")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unix_to_rfc3339_formats_epoch_and_known_date() {
        assert_eq!(unix_to_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(unix_to_rfc3339(1_765_652_400), "2025-12-13T19:00:00Z");
    }
}
