//! Pure TOML Agent Registry.
//!
//! Built-in external agents (`codex`, `claude`, `antigravity`) are defined declaratively in
//! `agents/manifests/*.toml` (carrying launch pins, ACP v1/v2 protocol selection, `RuntimeFootprint`,
//! auth, media, and quirks), and any user drop-in `*.toml` under `~/.pioneer/agents/` (or
//! `$PIONEER_AGENTS_DIR`) is loaded dynamically at Gateway startup with zero Rust code or recompilation.
//!
//! Legacy codegen (`agents/generate.py`), `exceptions.toml`, `standard_core_guard.py`, and the
//! `agent-antigravity` Rust crate are retired.

use std::sync::LazyLock;

use agent_slots::AgentDef;

pub mod manifest;
mod load;
pub use load::{LOADED, Loaded, load, with_changes};

const CODEX_TOML: &str = include_str!("../manifests/codex.toml");
const CLAUDE_TOML: &str = include_str!("../manifests/claude.toml");
const ANTIGRAVITY_TOML: &str = include_str!("../manifests/antigravity.toml");
const OPENCODE_TOML: &str = include_str!("../manifests/opencode.toml");

static BUILTIN_AGENTS: LazyLock<Vec<&'static AgentDef>> = LazyLock::new(|| {
    let codex = manifest::AgentManifest::parse(CODEX_TOML)
        .expect("built-in codex.toml must parse")
        .apply_onto_legacy(&agent_codex::CODEX);
    let claude = manifest::AgentManifest::parse(CLAUDE_TOML)
        .expect("built-in claude.toml must parse")
        .apply_onto_legacy(&agent_claude::CLAUDE);
    let antigravity = manifest::AgentManifest::parse(ANTIGRAVITY_TOML)
        .expect("built-in antigravity.toml must parse")
        .into_agent_def();
    let opencode = manifest::AgentManifest::parse(OPENCODE_TOML)
        .expect("built-in opencode.toml must parse")
        .into_agent_def();
    vec![
        &agent_harness::BUILDER,
        &agent_harness::AGENT1,
        codex,
        claude,
        antigravity,
        opencode,
    ]
});

/// Built-in agents in display order (constructed from Pure TOML manifests + dev-only test harnesses).
/// For runtime access including user drop-ins from `~/.pioneer/agents/*.toml`, use [`LOADED`].
#[derive(Clone, Copy)]
pub struct BuiltinAgents;

pub static AGENTS: BuiltinAgents = BuiltinAgents;

impl std::ops::Deref for BuiltinAgents {
    type Target = [&'static AgentDef];
    fn deref(&self) -> &Self::Target {
        &BUILTIN_AGENTS
    }
}

impl<'a> IntoIterator for &'a BuiltinAgents {
    type Item = &'a &'static AgentDef;
    type IntoIter = std::slice::Iter<'a, &'static AgentDef>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl IntoIterator for BuiltinAgents {
    type Item = &'static &'static AgentDef;
    type IntoIter = std::slice::Iter<'static, &'static AgentDef>;
    fn into_iter(self) -> Self::IntoIter {
        BUILTIN_AGENTS.iter()
    }
}

/// Every read-only source (none shipped in `0.1.0`; `zed-threads` removed in Phase 1).
pub static SOURCES: &[&agent_slots::source::SourceDef] = &[];

/// Built-in ids and kinds in display order.
pub const DECLARED: &[(&str, &str)] = &[
    ("harness/builder", "harness"),
    ("harness/agent1", "harness"),
    ("codex", "codex"),
    ("claude", "claude"),
    ("antigravity", "antigravity"),
    ("opencode", "opencode"),
];

/// The release's `agents.toml` shipped beside `bin/` for install/packaging version checks.
pub const AGENTS_TOML: &str = include_str!("../agents.toml");

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn builtin_pure_toml_manifests_load_and_match_agents_toml_pins() {
        let got: Vec<(&str, &str)> = AGENTS.iter().map(|d| (d.id, d.kind.key())).collect();
        assert_eq!(got, DECLARED.to_vec());

        // Verify Pure TOML pins, ACP protocol versions, footprints, and Antigravity sub-agent tool bridge.
        let codex = AGENTS.iter().find(|d| d.id == "codex").unwrap();
        assert_eq!(codex.pin().unwrap().adapter.as_deref(), Some("@agentclientprotocol/codex-acp@2.14.1"));
        assert_eq!(codex.acp_protocol, "v2");
        assert_eq!(codex.footprint.home_rw, &[".codex"]);
        assert_eq!(codex.footprint.env_override, Some("CODEX_HOME"));

        let claude = AGENTS.iter().find(|d| d.id == "claude").unwrap();
        assert_eq!(claude.pin().unwrap().adapter.as_deref(), Some("@agentclientprotocol/claude-agent-acp@0.117.1"));
        assert_eq!(claude.acp_protocol, "v2");
        assert_eq!(claude.footprint.home_rw, &[".claude", ".claude.json"]);
        assert_eq!(claude.footprint.env_override, Some("CLAUDE_CONFIG_DIR"));

        let agy = AGENTS.iter().find(|d| d.id == "antigravity").unwrap();
        assert_eq!(agy.acp_protocol, "v1");
        assert_eq!(agy.subagent_tool, Some("invoke_subagent"));
        assert_eq!(agy.footprint.home_rw, &[".gemini/antigravity-cli"]);
        assert_eq!(agy.footprint.home_ro, &[".gemini/config", ".gemini/settings.json"]);
        assert_eq!(agy.footprint.isolated_rw, &["gemini/app"]);
        assert_eq!(agy.footprint.isolated_ro, &["gemini/config"]);
        assert!(agy.pre_tool_hook.is_some());
        assert_eq!(agy.launch_argv(Path::new("/x")), vec!["agy", "acp", "--process-per-session"]);

        let oc = AGENTS.iter().find(|d| d.id == "opencode").unwrap();
        assert_eq!(oc.flag(), Some("agent-opencode"));
        assert_eq!(oc.acp_protocol, "v1");
        assert_eq!(oc.launch_argv(Path::new("/x")), vec!["opencode", "acp"]);
        assert_eq!(oc.footprint.home_rw, &[".config/opencode", ".local/share/opencode", ".local/state/opencode", ".cache/opencode"]);
        assert_eq!(oc.footprint.isolated_rw, &["data", "config", "state", "cache"]);
        assert!(oc.pin().is_ok());

        // Ensure release agents.toml stays in sync with Pure TOML manifests (no Python codegen needed).
        assert!(AGENTS_TOML.contains("@agentclientprotocol/codex-acp@2.14.1"));
        assert!(AGENTS_TOML.contains("@agentclientprotocol/claude-agent-acp@0.117.1"));
        assert!(AGENTS_TOML.contains("[antigravity]"));
        assert!(AGENTS_TOML.contains("[opencode]"));
    }

    #[test]
    fn user_drop_in_toml_manifest_loads_without_rust_code() {
        let dir = std::env::temp_dir().join(format!("pioneer-dropin-manifest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("acme-coder.toml"),
            r##"
id = "acme-coder"
label = "acme-coder"

[look]
name = "Acme Coder"
short = "acme"
hex = "#9ece6a"

[launch]
program = "acme-coder"
argv = ["acme-coder", "acp"]
minimum = "1.0.0"
download = "https://acme.example"

[acp]
protocol = "v1"

[footprint]
home_rw = [".config/acme-coder", ".local/share/acme-coder"]
shared_ro = [".agents", ".config/dt"]
"##,
        )
        .unwrap();

        let existing: Vec<&str> = AGENTS.iter().map(|d| d.id).collect();
        let added = manifest::load_drop_in_dir(&dir, &existing);
        assert_eq!(added.len(), 1);
        let ac = added[0];
        assert_eq!(ac.id, "acme-coder");
        assert_eq!(ac.acp_protocol, "v1");
        assert_eq!(ac.launch_argv(Path::new("/x")), vec!["acme-coder", "acp"]);
        assert_eq!(ac.footprint.home_rw, &[".config/acme-coder", ".local/share/acme-coder"]);
        assert!(ac.pin().is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn toml_manifests_are_authoritative_for_claude_and_codex_fields() {
        let claude = AGENTS.iter().find(|d| d.id == "claude").expect("claude");
        assert!(!claude.media.blobs, "claude.toml must set blobs = false");
        assert_eq!(claude.media.image_limit, Some(10 * 1024 * 1024));
        assert_eq!(claude.signs_in.map(|s| s.how), Some("claude, then /login"));
        assert_eq!(claude.own.map(|o| o.program), Some("claude"));

        let codex = AGENTS.iter().find(|d| d.id == "codex").expect("codex");
        assert!(codex.media.blobs, "codex.toml must set blobs = true");
        assert_eq!(codex.signs_in.map(|s| s.how), Some("codex login"));
        assert_eq!(codex.own.map(|o| o.program), Some("codex"));

        // Prove apply_onto_legacy genuinely overrides base fields from TOML (not silently ignored).
        let custom = manifest::AgentManifest::parse(
            r##"
id = "claude"
kind = "claude"
label = "claude"
[look]
name = "Claude Custom"
short = "claude"
icon = "star"
colour = "agent-claude"
hex = "#123456"
path = "M0 0"
[launch]
program = "claude-custom"
hand_env = "CUSTOM_CLAUDE_BIN"
extra_env = { CUSTOM_FLAG = "1" }
[auth]
what = "Custom Auth"
how = "custom login"
[media]
images = true
files = false
blobs = true
image_limit = 4096
says = "custom media"
[acp]
protocol = "v2"
"##,
        )
        .unwrap();
        let applied = custom.apply_onto_legacy(claude);
        assert_eq!(applied.look.name, "Claude Custom");
        assert_eq!(applied.look.hex, "#123456");
        assert_eq!(applied.signs_in.map(|s| s.how), Some("custom login"));
        assert!(applied.media.blobs);
        assert_eq!(applied.media.image_limit, Some(4096));
        assert_eq!(applied.own.map(|o| o.program), Some("claude-custom"));
        assert_eq!(applied.own.map(|o| o.extra_env), Some(&[("CUSTOM_FLAG", "1")][..]));
    }

    #[test]
    fn builtin_manifests_and_acp_v2_steering_routes_have_full_parity() {
        use agent_slots::{Offered, SteerRoute};

        let pairs = [
            ("codex", CODEX_TOML),
            ("claude", CLAUDE_TOML),
            ("antigravity", ANTIGRAVITY_TOML),
            ("opencode", OPENCODE_TOML),
        ];
        for (id, raw) in pairs {
            let m = manifest::AgentManifest::parse(raw).expect("built-in manifest must parse");
            let def = AGENTS.iter().find(|d| d.id == id).unwrap_or_else(|| panic!("missing built-in {id}"));
            assert_eq!(def.acp_protocol, m.acp.protocol, "{id}: acp_protocol mismatch");
            if let Some(expected_steer) = &m.quirks.steering {
                assert!(
                    matches!(def.steering, Offered::Yes(s) if s == expected_steer),
                    "{id}: steering mismatch (got {:?}, expected Yes({expected_steer:?}))",
                    def.steering
                );
            }
            assert_eq!(
                def.steer_route,
                SteerRoute::Prompt,
                "{id}: all 4 built-in external harnesses must route mid-turn steering via SteerRoute::Prompt"
            );
        }

        // Global invariant: every ACP v2 agent declaring steering MUST use SteerRoute::Prompt
        // (never legacy v1 `_session/steering` `SteerRoute::Extension`).
        for def in AGENTS.iter() {
            if def.acp_protocol == "v2" && matches!(def.steering, Offered::Yes(_)) {
                assert_eq!(
                    def.steer_route,
                    SteerRoute::Prompt,
                    "{}: ACP v2 agent declaring steering must use SteerRoute::Prompt",
                    def.id
                );
            }
        }

        // Verify legacy Rust bases also carry SteerRoute::Prompt directly AND apply_onto_legacy
        // overrides any legacy SteerRoute::Extension when [acp].protocol = "v2" + [quirks].steering.
        assert_eq!(agent_claude::CLAUDE.steer_route, SteerRoute::Prompt);
        assert_eq!(agent_codex::CODEX.steer_route, SteerRoute::Prompt);
        let mut stale_legacy = agent_claude::CLAUDE;
        stale_legacy.steer_route = SteerRoute::Extension;
        let patched = manifest::AgentManifest::parse(CLAUDE_TOML)
            .unwrap()
            .apply_onto_legacy(&stale_legacy);
        assert_eq!(
            patched.steer_route,
            SteerRoute::Prompt,
            "apply_onto_legacy must enforce SteerRoute::Prompt on ACP v2 manifests"
        );
    }

    #[test]
    fn the_sources_are_no_agents() {
        for (i, s) in SOURCES.iter().enumerate() {
            assert!(!AGENTS.iter().any(|d| d.kind == s.kind || d.sessions.as_ref().is_some_and(|x| x.source == s.key)), "{}", s.key);
            assert!(!SOURCES[..i].iter().any(|o| o.key == s.key), "{} twice", s.key);
        }
    }
}
