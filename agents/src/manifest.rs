//! Pure TOML drop-in manifest loader.
//!
//! Parses built-in manifests (`agents/manifests/*.toml`) AND user drop-in manifests from
//! `~/.pioneer/agents/*.toml` (or `$PIONEER_AGENTS_DIR/*.toml`) directly into `&'static AgentDef`
//! with ZERO Rust code or recompilation required to add a new ACP agent (such as OpenCode or any custom harness).

use std::{collections::BTreeMap, path::Path};

use agent_slots::{
    AgentDef, Change, InstructionRoute, Look, Media, MemoryKeys, MemoryRoute, Offered, Quirks, RulesHere,
    RulesSource, RuntimeFootprint, PreToolHook, SignsIn, Slot, SteerRoute,
    folder::Move,
    own::{Hand, OwnAgent},
    types::AgentKind,
};
use serde::Deserialize;

/// Declarative TOML manifest for any ACP agent (built-in or user drop-in in `~/.pioneer/agents/<id>.toml`).
#[derive(Debug, Clone, Deserialize)]
pub struct AgentManifest {
    pub id: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub flag: Option<String>,
    #[serde(default)]
    pub changes: Vec<String>,
    #[serde(default = "default_true")]
    pub learns_options: bool,
    #[serde(default)]
    pub look: LookSpec,
    pub launch: LaunchSpec,
    #[serde(default)]
    pub acp: AcpSpec,
    #[serde(default)]
    pub auth: Option<AuthSpec>,
    #[serde(default)]
    pub folder: Option<FolderSpec>,
    #[serde(default)]
    pub footprint: FootprintSpec,
    #[serde(default)]
    pub pre_tool_hook: Option<PreToolHookSpec>,
    #[serde(default)]
    pub media: MediaSpec,
    #[serde(default)]
    pub quirks: QuirksSpec,
    #[serde(default)]
    pub memory: Option<MemorySpec>,
    #[serde(default)]
    pub why_not: WhyNotSpec,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct LookSpec {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub short: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub colour: String,
    #[serde(default)]
    pub hex: String,
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LaunchSpec {
    pub program: String,
    #[serde(default)]
    pub adapter: Option<String>,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub hand_env: Option<String>,
    #[serde(default)]
    pub setting: Option<String>,
    #[serde(default = "default_min")]
    pub minimum: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub download: Option<String>,
    #[serde(default)]
    pub licence: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub extra_env: BTreeMap<String, String>,
}

fn default_min() -> String {
    "0.0.0".into()
}

#[derive(Debug, Clone, Deserialize)]
pub struct AcpSpec {
    #[serde(default = "default_protocol")]
    pub protocol: String,
}

impl Default for AcpSpec {
    fn default() -> Self {
        Self { protocol: default_protocol() }
    }
}

fn default_protocol() -> String {
    "auto".into()
}

#[derive(Debug, Clone, Deserialize)]
pub struct AuthSpec {
    pub what: String,
    pub how: String,
    #[serde(default)]
    pub retry_env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FolderSpec {
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub make: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FootprintSpec {
    #[serde(default)]
    pub home_rw: Vec<String>,
    #[serde(default)]
    pub home_ro: Vec<String>,
    #[serde(default)]
    pub isolated_rw: Vec<String>,
    #[serde(default)]
    pub isolated_ro: Vec<String>,
    #[serde(default)]
    pub env_override: Option<String>,
    #[serde(default)]
    pub shared_ro: Vec<String>,
    #[serde(default)]
    pub session_scratch_home: Vec<String>,
    #[serde(default)]
    pub session_scratch_isolated: Vec<String>,
    #[serde(default)]
    pub session_scratch_exclude: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PreToolHookSpec {
    pub format: String,
    pub config_rel_home: String,
    pub config_rel_isolated: String,
    #[serde(default = "default_hook_matcher")]
    pub matcher: String,
    #[serde(default = "default_hook_env_var")]
    pub env_var: String,
}

fn default_hook_matcher() -> String {
    "*".into()
}

fn default_hook_env_var() -> String {
    "PIONEER_SECURITY_HOOK".into()
}

#[derive(Debug, Clone, Deserialize)]
pub struct MediaSpec {
    #[serde(default = "default_true")]
    pub images: bool,
    #[serde(default = "default_true")]
    pub files: bool,
    #[serde(default = "default_true")]
    pub blobs: bool,
    #[serde(default)]
    pub image_limit: Option<usize>,
    #[serde(default = "default_media_says")]
    pub says: String,
}

impl Default for MediaSpec {
    fn default() -> Self {
        Self { images: true, files: true, blobs: true, image_limit: None, says: default_media_says() }
    }
}

fn default_media_says() -> String {
    "images and files".into()
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct QuirksSpec {
    #[serde(default)]
    pub says: Option<String>,
    #[serde(default)]
    pub steering: Option<String>,
    #[serde(default)]
    pub system_prompt_meta: Option<String>,
    #[serde(default)]
    pub subagent_tool: Option<String>,
    /// Whether permission approvals for this agent are subject to a bounded MCP tool timeout.
    #[serde(default)]
    pub mcp_bounded_approval: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MemorySpec {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub capture_label: Option<String>,
    #[serde(default)]
    pub called: Option<String>,
    #[serde(default)]
    pub capture_called: Option<String>,
    #[serde(default)]
    pub says: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct WhyNotSpec {
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub sessions: Option<String>,
    #[serde(default)]
    pub history: Option<String>,
    #[serde(default)]
    pub subagents: Option<String>,
    #[serde(default)]
    pub elsewhere: Option<String>,
    #[serde(default)]
    pub rewind: Option<String>,
}

fn leak_str(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn leak_str_slice(v: Vec<String>) -> &'static [&'static str] {
    let leaked: Vec<&'static str> = v.into_iter().map(leak_str).collect();
    Box::leak(leaked.into_boxed_slice())
}

fn leak_kv_slice(map: BTreeMap<String, String>) -> &'static [(&'static str, &'static str)] {
    let leaked: Vec<(&'static str, &'static str)> = map.into_iter().map(|(k, v)| (leak_str(k), leak_str(v))).collect();
    Box::leak(leaked.into_boxed_slice())
}

impl AgentManifest {
    /// Parse and validate one TOML manifest string.
    pub fn parse(toml_str: &str) -> Result<Self, String> {
        let m: Self = toml::from_str(toml_str).map_err(|e| format!("invalid agent manifest TOML: {e}"))?;
        if m.id.trim().is_empty() || !m.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(format!("invalid agent manifest id {:?}", m.id));
        }
        if m.launch.program.trim().is_empty() {
            return Err(format!("agent {:?}: [launch].program must not be empty", m.id));
        }
        Ok(m)
    }

    /// Render the packaging/pin `[<id>]` TOML table used by `AgentDef::pin()` and `agents.toml`.
    pub fn to_pin_toml(&self) -> String {
        let mut lines = vec![format!("[{}]", self.id)];
        if let Some(f) = &self.flag {
            lines.push(format!("flag = {}", toml_quote(f)));
        }
        if !self.changes.is_empty() {
            let cs: Vec<String> = self.changes.iter().map(|c| toml_quote(c)).collect();
            lines.push(format!("changes = [{}]", cs.join(", ")));
        }
        if let Some(a) = &self.launch.adapter {
            lines.push(format!("adapter = {}", toml_quote(a)));
        }
        if !self.look.name.is_empty() {
            lines.push(format!("name = {}", toml_quote(&self.look.name)));
        }
        lines.push(format!("program = {}", toml_quote(&self.launch.program)));
        lines.push(format!("minimum = {}", toml_quote(&self.launch.minimum)));
        if let Some(d) = &self.launch.download {
            lines.push(format!("download = {}", toml_quote(d)));
        }
        if let Some(l) = &self.launch.licence {
            lines.push(format!("licence = {}", toml_quote(l)));
        }
        if let Some(n) = &self.launch.note {
            lines.push(format!("note = {}", toml_quote(n)));
        }
        lines.join("\n") + "\n"
    }

    /// Materialize this Pure TOML manifest into a `&'static AgentDef` (allocated once at startup).
    /// Zero Rust code is required to add a new ACP agent!
    pub fn into_agent_def(self) -> &'static AgentDef {
        let pin_toml = leak_str(self.to_pin_toml());
        let id = leak_str(self.id.clone());
        let kind_str = leak_str(self.kind.clone().unwrap_or_else(|| self.id.clone()));
        let label = leak_str(self.label.clone().unwrap_or_else(|| self.id.clone()));

        let argv_vec = if !self.launch.argv.is_empty() {
            self.launch.argv.clone()
        } else if let Some(adapter) = &self.launch.adapter {
            vec!["npx".into(), "-y".into(), adapter.clone()]
        } else {
            vec![self.launch.program.clone(), "acp".into()]
        };
        let argv_static = Some(leak_str_slice(argv_vec));
        let source_str = self.launch.source.clone().unwrap_or_else(|| {
            if let Some(adapter) = &self.launch.adapter {
                agent_slots::source_of(adapter)
            } else {
                format!("{} ACP server", self.launch.program)
            }
        });
        let source_static = Some(leak_str(source_str));

        let setting = leak_str(self.launch.setting.clone().unwrap_or_else(|| format!("agents.{id}.executable")));
        let hand = match &self.launch.hand_env {
            Some(var) => Hand::Env(leak_str(var.clone())),
            None => Hand::Program,
        };
        let extra_env = leak_kv_slice(self.launch.extra_env.clone());
        let own = Some(OwnAgent { program: leak_str(self.launch.program.clone()), setting, hand, extra_env });

        let look_name = leak_str(if self.look.name.is_empty() { self.id.clone() } else { self.look.name.clone() });
        let look_short = leak_str(if self.look.short.is_empty() { self.id.clone() } else { self.look.short.clone() });
        let look = Look {
            name: look_name,
            short: look_short,
            icon: leak_str(if self.look.icon.is_empty() { "terminal".into() } else { self.look.icon.clone() }),
            colour: leak_str(if self.look.colour.is_empty() { format!("agent-{id}") } else { self.look.colour.clone() }),
            hex: leak_str(if self.look.hex.is_empty() { "#7dcfff".into() } else { self.look.hex.clone() }),
            path: leak_str(if self.look.path.is_empty() { "M3 4.5 7 8 3 11.5M8.5 11.5H13".into() } else { self.look.path.clone() }),
        };

        let signs_in = self.auth.as_ref().map(|a| SignsIn {
            what: leak_str(a.what.clone()),
            how: leak_str(a.how.clone()),
            retry_env: leak_kv_slice(a.retry_env.clone()),
        });
        let folder = self.folder.as_ref().map(|f| Move {
            env: leak_kv_slice(f.env.clone()),
            args: leak_str_slice(f.args.clone()),
            make: leak_str_slice(f.make.clone()),
        });

        let footprint = RuntimeFootprint {
            home_rw: leak_str_slice(self.footprint.home_rw.clone()),
            home_ro: leak_str_slice(self.footprint.home_ro.clone()),
            isolated_rw: leak_str_slice(self.footprint.isolated_rw.clone()),
            isolated_ro: leak_str_slice(self.footprint.isolated_ro.clone()),
            env_override: self.footprint.env_override.clone().map(leak_str),
            shared_ro: if self.footprint.shared_ro.is_empty() {
                &[".agents", ".config/dt"]
            } else {
                leak_str_slice(self.footprint.shared_ro.clone())
            },
            session_scratch_home: leak_str_slice(self.footprint.session_scratch_home.clone()),
            session_scratch_isolated: leak_str_slice(self.footprint.session_scratch_isolated.clone()),
            session_scratch_exclude: leak_str_slice(self.footprint.session_scratch_exclude.clone()),
        };

        let pre_tool_hook = self.pre_tool_hook.as_ref().map(|h| PreToolHook {
            format: leak_str(h.format.clone()),
            config_rel_home: leak_str(h.config_rel_home.clone()),
            config_rel_isolated: leak_str(h.config_rel_isolated.clone()),
            matcher: leak_str(h.matcher.clone()),
            env_var: leak_str(h.env_var.clone()),
        });

        let instruction_route = match &self.quirks.system_prompt_meta {
            Some(key) => InstructionRoute::Meta(leak_str(key.clone())),
            None => InstructionRoute::Standard,
        };
        let steering = match &self.quirks.steering {
            Some(s) => Offered::Yes(leak_str(s.clone())),
            None => Offered::Yes("told to the running turn (ACP)"),
        };

        let mem_label = self
            .memory
            .as_ref()
            .and_then(|m| m.label.clone())
            .unwrap_or_else(|| "pioneer".into());
        let cap_label = self
            .memory
            .as_ref()
            .and_then(|m| m.capture_label.clone())
            .unwrap_or_else(|| self.id.clone());
        let mem_called = self
            .memory
            .as_ref()
            .and_then(|m| m.called.clone())
            .unwrap_or_else(|| format!("{look_name} chat"));
        let cap_called = self
            .memory
            .as_ref()
            .and_then(|m| m.capture_called.clone())
            .unwrap_or_else(|| format!("{look_name} chat"));
        let mem_says = self
            .memory
            .as_ref()
            .and_then(|m| m.says.clone())
            .unwrap_or_else(|| format!("this app sends its record of each chat to this instance's store, as {id}__chat-<session>"));

        let mut changes_vec: Vec<Change> = Vec::new();
        if self.changes.iter().any(|c| c == "attach-while-steering") {
            changes_vec.push(Change { flag: "attach-while-steering", apply: |d| d.steer_attachments = true });
        }
        let changes: &'static [Change] = Box::leak(changes_vec.into_boxed_slice());

        let why_not: &'static [(Slot, &'static str)] = Box::leak(Box::new([
            (
                Slot::State,
                match &self.why_not.state {
                    Some(s) => leak_str(s.clone()),
                    None => leak_str(match &self.auth {
                        Some(a) => format!("known when a chat opens: it answers \"Authentication required\" if not signed in (run `{}`)", a.how),
                        None => "known when a chat opens over ACP".into(),
                    }),
                },
            ),
            (
                Slot::Sessions,
                match &self.why_not.sessions {
                    Some(s) => leak_str(s.clone()),
                    None => "past conversations come from ACP's session/list",
                },
            ),
            (
                Slot::History,
                match &self.why_not.history {
                    Some(s) => leak_str(s.clone()),
                    None => "this app's own record of each chat; none of its files is read",
                },
            ),
            (
                Slot::Subagents,
                match &self.why_not.subagents {
                    Some(s) => leak_str(s.clone()),
                    None => "live sub-agents show in the sub-agent rail",
                },
            ),
            (
                Slot::Elsewhere,
                match &self.why_not.elsewhere {
                    Some(s) => leak_str(s.clone()),
                    None => "not probed: none of its files or processes is read",
                },
            ),
            (
                Slot::Rewind,
                match &self.why_not.rewind {
                    Some(s) => leak_str(s.clone()),
                    None => agent_slots::CANT_REWIND,
                },
            ),
        ]));

        let rules_none = leak_str(format!("none kept here for {look_name}"));
        let rules_some = leak_str(format!("{{n}} given to {look_name} here"));
        let rules_says = leak_str(format!("managed centrally by Pioneer Permissions for {look_name}"));

        let def = AgentDef {
            id,
            interface: agent_slots::INTERFACE,
            kind: AgentKind::of(kind_str),
            label,
            learns_options: self.learns_options,
            reviews: false,
            quirks: Quirks {
                says: leak_str(self.quirks.says.clone().unwrap_or_else(|| "plain ACP client (Pure TOML manifest)".into())),
                shows_pages: false,
                pages: None,
                mcp_bounded_approval: self.quirks.mcp_bounded_approval,
            },
            steering,
            steer_route: SteerRoute::Prompt,
            instruction_route,
            signs_in,
            media: Media {
                images: self.media.images,
                files: self.media.files,
                blobs: self.media.blobs,
                image_limit: self.media.image_limit,
                says: leak_str(self.media.says.clone()),
            },
            rules: RulesSource::Host(
                rules_says,
                RulesHere {
                    source: "host",
                    none: rules_none,
                    some: rules_some,
                    every_folder: false,
                    shared: false,
                    shared_title: "",
                },
            ),
            memory: MemoryRoute::Host { says: leak_str(mem_says), label: leak_str(mem_label) },
            look,
            why_not,
            own,
            folder,
            memory_keys: MemoryKeys {
                called: leak_str(mem_called),
                conversations: Some(agent_slots::memory::from_spools),
                capture: Some(agent_slots::Capture::Record { label: leak_str(cap_label), called: leak_str(cap_called) }),
                ..MemoryKeys::BASE
            },
            pin: Some(pin_toml),
            changes,
            footprint,
            pre_tool_hook,
            argv_static,
            source_static,
            acp_protocol: leak_str(self.acp.protocol.clone()),
            subagent_tool: self.quirks.subagent_tool.clone().map(leak_str),
            ..AgentDef::BASE
        };
        Box::leak(Box::new(def))
    }

    /// Overlay a built-in TOML manifest's declarative launch/pin/ACP/auth/media/look/footprint fields
    /// onto a legacy `AgentDef` base (preserving read-only pre-Phase-2 disk history readers for
    /// Claude/Codex until replaces them).
    ///
    /// Makes `agents/manifests/{claude,codex}.toml` genuinely authoritative for `own`, `signs_in`,
    /// `media`, `look`, `pin`, `argv_static`, `source_static`, `acp_protocol`, `subagent_tool`, and
    /// `footprint` so there are zero dead or contradictory TOML fields.
    pub fn apply_onto_legacy(self, base: &AgentDef) -> &'static AgentDef {
        let mut def = *base;
        let pin_toml = leak_str(self.to_pin_toml());
        let argv_vec = if !self.launch.argv.is_empty() {
            self.launch.argv.clone()
        } else if let Some(adapter) = &self.launch.adapter {
            vec!["npx".into(), "-y".into(), adapter.clone()]
        } else {
            vec![self.launch.program.clone(), "acp".into()]
        };
        def.pin = Some(pin_toml);
        def.argv_static = Some(leak_str_slice(argv_vec));
        if let Some(adapter) = &self.launch.adapter {
            def.source_static = Some(leak_str(agent_slots::source_of(adapter)));
        } else if let Some(src) = &self.launch.source {
            def.source_static = Some(leak_str(src.clone()));
        }
        def.acp_protocol = leak_str(self.acp.protocol.clone());
        def.subagent_tool = self.quirks.subagent_tool.clone().map(leak_str);
        if let Some(s) = &self.quirks.steering {
            def.steering = Offered::Yes(leak_str(s.clone()));
            if self.acp.protocol == "v2" {
                def.steer_route = SteerRoute::Prompt;
            }
        }

        // Authoritative `[launch]` -> `own` (program, setting, hand_env, extra_env)
        if !self.launch.program.is_empty() {
            let setting = self
                .launch
                .setting
                .clone()
                .unwrap_or_else(|| format!("agents.{}.executable", self.id));
            let hand = match &self.launch.hand_env {
                Some(var) if !var.is_empty() => agent_slots::own::Hand::Env(leak_str(var.clone())),
                _ => agent_slots::own::Hand::Program,
            };
            let mut extra_pairs: Vec<(&'static str, &'static str)> = self
                .launch
                .extra_env
                .iter()
                .map(|(k, v)| (leak_str(k.clone()), leak_str(v.clone())))
                .collect();
            extra_pairs.sort_by_key(|(k, _)| *k);
            let extra_env: &'static [(&'static str, &'static str)] = Box::leak(extra_pairs.into_boxed_slice());
            def.own = Some(agent_slots::own::OwnAgent {
                program: leak_str(self.launch.program.clone()),
                setting: leak_str(setting),
                hand,
                extra_env,
            });
        }

        // Authoritative `[auth]` -> `signs_in`
        if let Some(auth) = &self.auth {
            if !auth.what.is_empty() {
                def.signs_in = Some(agent_slots::SignsIn {
                    what: leak_str(auth.what.clone()),
                    how: leak_str(auth.how.clone()),
                    retry_env: leak_kv_slice(auth.retry_env.clone()),
                });
            }
        }

        // Authoritative `[media]` -> `media`
        def.media = agent_slots::Media {
            images: self.media.images,
            files: self.media.files,
            blobs: self.media.blobs,
            image_limit: self.media.image_limit,
            says: if self.media.says.is_empty() {
                base.media.says
            } else {
                leak_str(self.media.says.clone())
            },
        };

        // Authoritative `[look]` -> `look`
        if !self.look.name.is_empty() {
            def.look = agent_slots::Look {
                name: leak_str(self.look.name.clone()),
                short: if self.look.short.is_empty() {
                    base.look.short
                } else {
                    leak_str(self.look.short.clone())
                },
                icon: if self.look.icon.is_empty() {
                    base.look.icon
                } else {
                    leak_str(self.look.icon.clone())
                },
                colour: if self.look.colour.is_empty() {
                    base.look.colour
                } else {
                    leak_str(self.look.colour.clone())
                },
                hex: if self.look.hex.is_empty() {
                    base.look.hex
                } else {
                    leak_str(self.look.hex.clone())
                },
                path: if self.look.path.is_empty() {
                    base.look.path
                } else {
                    leak_str(self.look.path.clone())
                },
            };
        }

        if !self.footprint.home_rw.is_empty()
            || !self.footprint.home_ro.is_empty()
            || !self.footprint.isolated_rw.is_empty()
            || !self.footprint.isolated_ro.is_empty()
            || self.footprint.env_override.is_some()
            || !self.footprint.session_scratch_home.is_empty()
            || !self.footprint.session_scratch_isolated.is_empty()
            || !self.footprint.session_scratch_exclude.is_empty()
        {
            def.footprint = RuntimeFootprint {
                home_rw: if self.footprint.home_rw.is_empty() {
                    base.footprint.home_rw
                } else {
                    leak_str_slice(self.footprint.home_rw.clone())
                },
                home_ro: if self.footprint.home_ro.is_empty() {
                    base.footprint.home_ro
                } else {
                    leak_str_slice(self.footprint.home_ro.clone())
                },
                isolated_rw: if self.footprint.isolated_rw.is_empty() {
                    base.footprint.isolated_rw
                } else {
                    leak_str_slice(self.footprint.isolated_rw.clone())
                },
                isolated_ro: if self.footprint.isolated_ro.is_empty() {
                    base.footprint.isolated_ro
                } else {
                    leak_str_slice(self.footprint.isolated_ro.clone())
                },
                env_override: self.footprint.env_override.clone().map(leak_str).or(base.footprint.env_override),
                shared_ro: if self.footprint.shared_ro.is_empty() {
                    base.footprint.shared_ro
                } else {
                    leak_str_slice(self.footprint.shared_ro.clone())
                },
                session_scratch_home: if self.footprint.session_scratch_home.is_empty() {
                    base.footprint.session_scratch_home
                } else {
                    leak_str_slice(self.footprint.session_scratch_home.clone())
                },
                session_scratch_isolated: if self.footprint.session_scratch_isolated.is_empty() {
                    base.footprint.session_scratch_isolated
                } else {
                    leak_str_slice(self.footprint.session_scratch_isolated.clone())
                },
                session_scratch_exclude: if self.footprint.session_scratch_exclude.is_empty() {
                    base.footprint.session_scratch_exclude
                } else {
                    leak_str_slice(self.footprint.session_scratch_exclude.clone())
                },
            };
        }
        if let Some(h) = &self.pre_tool_hook {
            def.pre_tool_hook = Some(PreToolHook {
                format: leak_str(h.format.clone()),
                config_rel_home: leak_str(h.config_rel_home.clone()),
                config_rel_isolated: leak_str(h.config_rel_isolated.clone()),
                matcher: leak_str(h.matcher.clone()),
                env_var: leak_str(h.env_var.clone()),
            });
        }
        Box::leak(Box::new(def))
    }
}

/// Load all valid drop-in `*.toml` agent manifests from `dir` (sorted by filename), skipping any
/// whose `id` already exists in `existing_ids`.
pub fn load_drop_in_dir(dir: &Path, existing_ids: &[&str]) -> Vec<&'static AgentDef> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut paths: Vec<_> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("toml"))
        .collect();
    paths.sort();
    let mut out = Vec::new();
    let mut seen: Vec<String> = existing_ids.iter().map(|s| (*s).to_owned()).collect();
    for path in paths {
        let Ok(raw) = std::fs::read_to_string(&path) else { continue };
        match AgentManifest::parse(&raw) {
            Ok(m) => {
                if seen.iter().any(|x| x == &m.id) {
                    continue;
                }
                seen.push(m.id.clone());
                out.push(m.into_agent_def());
            }
            Err(e) => eprintln!("agents: ignoring invalid drop-in manifest {}: {e}", path.display()),
        }
    }
    out
}

/// Resolve the user's drop-in manifest directory (`$PIONEER_AGENTS_DIR` if set, else `~/.pioneer/agents`).
pub fn user_manifests_dir() -> Option<std::path::PathBuf> {
    if let Ok(d) = std::env::var("PIONEER_AGENTS_DIR") {
        let p = std::path::PathBuf::from(d.trim());
        if !p.as_os_str().is_empty() {
            return Some(p);
        }
    }
    std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".pioneer/agents"))
}

fn toml_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_manifest_parses_auth_retry_env_and_others_default_empty() {
        let ag = AgentManifest::parse(include_str!("../manifests/antigravity.toml"))
            .expect("parse antigravity.toml")
            .into_agent_def();
        let signs_in = ag.signs_in.expect("antigravity declares [auth]");
        assert_eq!(
            signs_in.retry_env,
            &[("SSH_CONNECTION", "127.0.0.1 0 127.0.0.1 22")]
        );

        for (name, raw) in [
            ("claude", include_str!("../manifests/claude.toml")),
            ("codex", include_str!("../manifests/codex.toml")),
            ("opencode", include_str!("../manifests/opencode.toml")),
        ] {
            let def = AgentManifest::parse(raw)
                .unwrap_or_else(|e| panic!("parse {name}.toml: {e}"))
                .into_agent_def();
            if let Some(s) = def.signs_in {
                assert!(s.retry_env.is_empty(), "{name} should default to empty retry_env");
            }
        }
    }
}
