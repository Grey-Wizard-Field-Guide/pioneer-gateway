//! Live observed ACP capabilities.
//!
//! Persisted by the Gateway in `<state>/agent-capabilities.json` on every ACP `initialize` handshake
//! (both v1 and v2) and streamed to `Settings → Agents` so the capability matrix renders real observed
//! protocol facts automatically with zero hand-written prose.

use serde::{Deserialize, Serialize};

/// Live ACP capabilities observed during an agent's most recent `initialize` handshake.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedCapabilities {
    /// Negotiated ACP protocol version (`1` or `2`).
    #[serde(default)]
    pub protocol_version: u16,
    /// Server / adapter name reported in `agentInfo` (v1) or `info` (v2).
    #[serde(default)]
    pub server_name: String,
    /// Server / adapter version reported in `agentInfo` (v1) or `info` (v2).
    #[serde(default)]
    pub server_version: String,
    /// RFC 3339 UTC timestamp when these capabilities were last observed.
    #[serde(default)]
    pub observed_at: String,

    // Session lifecycle capabilities
    #[serde(default)]
    pub load_session: bool,
    #[serde(default)]
    pub resume_session: bool,
    #[serde(default)]
    pub fork_session: bool,
    #[serde(default)]
    pub list_sessions: bool,
    #[serde(default)]
    pub close_session: bool,
    #[serde(default)]
    pub delete_session: bool,
    #[serde(default)]
    pub additional_directories: bool,
    #[serde(default)]
    pub session_options: bool,
    #[serde(default)]
    pub session_title: bool,

    // Prompt & media capabilities
    #[serde(default)]
    pub prompt_image: bool,
    #[serde(default)]
    pub prompt_audio: bool,
    #[serde(default)]
    pub prompt_embedded_context: bool,
    #[serde(default)]
    pub system_prompt: bool,
    #[serde(default)]
    pub steering: bool,

    // MCP transport capabilities
    #[serde(default)]
    pub mcp_http: bool,
    #[serde(default)]
    pub mcp_stdio: bool,
    #[serde(default)]
    pub mcp_sse: bool,
    #[serde(default)]
    pub mcp_acp: bool,

    // Sub-agents, auth, quota & providers
    #[serde(default)]
    pub subagents: bool,
    #[serde(default)]
    pub auth_status: bool,
    #[serde(default)]
    pub auth_logout: bool,
    #[serde(default)]
    pub quota: bool,
    #[serde(default)]
    pub providers: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auth_methods: Vec<String>,
}

impl ObservedCapabilities {
    /// Plain-English summary rows for `Settings → Agents` (capability matrix as a live byproduct).
    pub fn matrix_rows(&self) -> Vec<(&'static str, bool, String)> {
        let proto = if self.protocol_version > 0 {
            format!("ACP v{}", self.protocol_version)
        } else {
            "ACP".to_owned()
        };
        let server = if !self.server_name.is_empty() && !self.server_version.is_empty() {
            format!("{proto} · {} {}", self.server_name, self.server_version)
        } else if !self.server_name.is_empty() {
            format!("{proto} · {}", self.server_name)
        } else {
            proto
        };

        let mut session_parts = Vec::new();
        if self.resume_session { session_parts.push("resume"); }
        if self.load_session { session_parts.push("load"); }
        if self.fork_session { session_parts.push("fork"); }
        if self.list_sessions { session_parts.push("list"); }
        if self.additional_directories { session_parts.push("extra folders"); }
        if self.session_options { session_parts.push("options"); }

        let mut media_parts = Vec::new();
        if self.prompt_image { media_parts.push("images"); }
        if self.prompt_audio { media_parts.push("audio"); }
        if self.prompt_embedded_context { media_parts.push("embedded files"); }

        let mut mcp_parts = Vec::new();
        if self.mcp_http { mcp_parts.push("HTTP"); }
        if self.mcp_stdio { mcp_parts.push("stdio"); }
        if self.mcp_sse { mcp_parts.push("SSE"); }
        if self.mcp_acp { mcp_parts.push("ACP"); }

        vec![
            ("Protocol", self.protocol_version > 0, server),
            (
                "Sessions",
                !session_parts.is_empty(),
                if session_parts.is_empty() { "new sessions only".into() } else { session_parts.join(" · ") },
            ),
            (
                "Prompt input",
                !media_parts.is_empty(),
                if media_parts.is_empty() { "text only".into() } else { format!("text · {}", media_parts.join(" · ")) },
            ),
            (
                "MCP servers",
                !mcp_parts.is_empty(),
                if mcp_parts.is_empty() { "none advertised".into() } else { mcp_parts.join(" · ") },
            ),
            (
                "Mid-turn steering",
                self.steering,
                if self.steering { "supported".into() } else { "queued until turn ends".into() },
            ),
            (
                "Sub-agent rail",
                self.subagents,
                if self.subagents { "supported".into() } else { "not advertised".into() },
            ),
            (
                "Auth & account",
                self.auth_status || !self.auth_methods.is_empty(),
                if !self.auth_methods.is_empty() {
                    self.auth_methods.join(" · ")
                } else if self.auth_status {
                    "status probe supported".into()
                } else {
                    "checked on first chat".into()
                },
            ),
        ]
    }
}
