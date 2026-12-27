//! The bootstrap file, `~/.pioneer/config` (the the installer's Stage 1, section 1, agreed): what the
//! Gateway Service must know before anything else runs. One TOML file, written by the install's menu,
//! read once at start; a change takes effect at the next start.
//!
//! The Gateway Service reads, of its 21 keys:
//! - `data` (default `~/.pioneer/data`): its state is `<data>/gateway/`;
//! - `gateway.port` (default 8700): the Editor's page and its socket;
//! - `gateway.reachable` (default false): off listens on `127.0.0.1`, on on every interface;
//! - `gateway.allowed_hosts` (default empty): more `name:port` the Editor answers to, exactly (a front
//!   proxy's name, `guard.rs`); `localhost:<port>` and `127.0.0.1:<port>` always. An entry that isn't
//!   `name:port` (a wildcard, no port) stops the start. `PIONEER_CHAT_ALLOWED_HOSTS` (comma-separated)
//!   replaces it for an instance.
//! - `datalake.here`, `datalake.address`, `datalake.port` (default 8701): where the Datalake Service is.
//!   `address` when set; else `http://127.0.0.1:<port>` when `here = true`; else none.
//! - `gateway.mailbox` (pioneer-install's `Config:mailbox_dir`): the mailbox
//!   folder it delivers mail from: the key when set and not empty, else `<data>/mailbox`.
//! - `gateway.service_ports`: the services pool, "first-last", that projects'
//!   ranges are given from (the services page). Unset: the release's default, 8720–8899.
//! - `gateway.labs_dir` (default unset): optional folder for browser GUI experiments served at `/lab/<name>/`
//!   (`PIONEER_CHAT_LABS_DIR` overrides when non-empty).
//! - `gateway.native_ws_token` (default false): opt-in independent Bearer token (`<state>/ws-key`) for
//!   non-browser native `/ws` clients (`PIONEER_CHAT_NATIVE_WS_TOKEN` overrides when set).
//! - `[stack]`: optional preferred stack for new greenfield projects injected into session standing instructions
//!   (`enabled = true`, `web_ui`, `games_3d`, `backend`, `data`, `notes`). Unknown keys and invalid field types
//!   are ignored cleanly with defaults preserved.
//! - `[dictation]`: optional fallback speech-to-text configuration (`kind = "local" | "service"`, `folder` or
//!   `url`/`model`/`key_env`, and optional `idle_secs`, default `1800`, `0` = keep loaded). Used only when
//!   Editor `settings.dictation` is unset (`None`); unknown or partial/invalid fields never stop startup.
//! - `[dev_flags]`: `name = true` turns a development flag on
//!   (`wire::devflags`); every flag is off unless set. `PIONEER_CHAT_DEV_FLAGS` (comma-separated names) replaces
//!   the table for an instance (an empty value: none on). A name that is not a flag of this build, or a value that
//!   isn't true or false, is ignored with one log line: a flag never stops the start.
//!
//! Settings › Gateway edits one key here, `gateway.allowed_hosts` ([`save_allowed_hosts`]): only that key's
//! value is rewritten, the rest of the file kept byte for byte (comments and order), written atomically.
//!
//! A flag given on the command line wins over the file (`--port`, `--state`: our own instances, the
//! checks and dev hosts pass them). No file at all reads as every default. A key it does not know is
//! ignored (section 6: a newer `format` keeps working). A leading `~/` is the person's home folder.

use std::path::{Path, PathBuf};

/// The release's default port for the Gateway Service (Stage 1: 8700–8706 for the release).
pub const DEFAULT_PORT: u16 = 8700;
/// The services pool when `gateway.service_ports` is unset: the release's default.
pub const DEFAULT_SERVICE_PORTS: wire::PortBlock = wire::PortBlock { first: 8720, last: 8899 };

/// The Datalake Service's default port.
pub const DEFAULT_DATALAKE_PORT: u16 = 8701;
/// The Memory Builder Service's default port.
pub const DEFAULT_MEMORY_BUILDER_PORT: u16 = 8702;
/// SeaweedFS default ports (S3, Catalog, Admin).
pub const DEFAULT_SEAWEEDFS_S3_PORT: u16 = 8703;
pub const DEFAULT_SEAWEEDFS_CATALOG_PORT: u16 = 8704;
pub const DEFAULT_SEAWEEDFS_ADMIN_PORT: u16 = 8705;
/// Local model manager's default port.
pub const DEFAULT_MODELS_PORT: u16 = 8706;

/// Configured local Pioneer infrastructure ports parsed from `~/.pioneer/config`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfraPorts {
    /// Whether these ports came from an existing `~/.pioneer/config` file.
    pub from_config: bool,
    pub gateway: u16,
    pub datalake: u16,
    pub datalake_here: bool,
    pub memory_builder: u16,
    pub memory_builder_here: bool,
    pub seaweedfs_s3: u16,
    pub seaweedfs_catalog: u16,
    pub seaweedfs_admin: u16,
    pub models: u16,
}

impl Default for InfraPorts {
    fn default() -> Self {
        Self {
            from_config: false,
            gateway: DEFAULT_PORT,
            datalake: DEFAULT_DATALAKE_PORT,
            datalake_here: false,
            memory_builder: DEFAULT_MEMORY_BUILDER_PORT,
            memory_builder_here: false,
            seaweedfs_s3: DEFAULT_SEAWEEDFS_S3_PORT,
            seaweedfs_catalog: DEFAULT_SEAWEEDFS_CATALOG_PORT,
            seaweedfs_admin: DEFAULT_SEAWEEDFS_ADMIN_PORT,
            models: DEFAULT_MODELS_PORT,
        }
    }
}

/// Extract a loopback port from an `http(s)://127.0.0.1:<port>`, `localhost:<port>`, or `[::1]:<port>` URL.
pub fn local_url_port(url: &str) -> Option<u16> {
    let rest = url
        .trim()
        .strip_prefix("http://")
        .or_else(|| url.trim().strip_prefix("https://"))?;
    let host_port = rest.split(['/', '?', '#']).next().unwrap_or("");
    let port_str = host_port
        .strip_prefix("127.0.0.1:")
        .or_else(|| host_port.strip_prefix("localhost:"))
        .or_else(|| host_port.strip_prefix("[::1]:"))?;
    port_str.parse::<u16>().ok().filter(|p| *p > 0)
}

/// Default preferred stack entries injected into session standing instructions for new greenfield projects.
pub const DEFAULT_STACK_WEB_UI: &str = "Rust + Dioxus + Tailwind CSS";
pub const DEFAULT_STACK_GAMES_3D: &str = "Rust + Bevy (WebGPU pure canvas) + Dioxus DOM HUD over a typed event seam";
pub const DEFAULT_STACK_BACKEND: &str = "Rust + Axum";
pub const DEFAULT_STACK_DATA: &str = "Python + uv";

/// Optional `[stack]` table from `~/.pioneer/config`: preferred stack for new greenfield projects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackConfig {
    pub enabled: bool,
    pub web_ui: String,
    pub games_3d: String,
    pub backend: String,
    pub data: String,
    pub notes: String,
}

impl Default for StackConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            web_ui: DEFAULT_STACK_WEB_UI.to_owned(),
            games_3d: DEFAULT_STACK_GAMES_3D.to_owned(),
            backend: DEFAULT_STACK_BACKEND.to_owned(),
            data: DEFAULT_STACK_DATA.to_owned(),
            notes: String::new(),
        }
    }
}

/// Optional `[dictation]` table from `~/.pioneer/config`: runtime fallback speech engine when
/// Editor settings have not explicitly set `models.dictation`, plus optional idle-unload timeout.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DictationConfig {
    /// Fallback dictation target (`local` or `service`), if validly configured.
    pub target: Option<wire::SpeechTo>,
    /// Optional idle-unload timeout in seconds (`0` keeps the model loaded).
    pub idle_secs: Option<u64>,
}

fn dictation_http_ok(u: &str) -> bool {
    u.strip_prefix("http://")
        .or_else(|| u.strip_prefix("https://"))
        .is_some_and(|rest| !rest.trim().is_empty())
}

fn dictation_key_env_ok(n: &str) -> bool {
    n.is_empty()
        || (n.starts_with("MODEL_KEY_")
            && n.len() > "MODEL_KEY_".len()
            && n.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'))
}

/// What the Gateway Service takes from the bootstrap file.
#[derive(Debug, Clone, PartialEq)]
pub struct Bootstrap {
    /// The file, when it was there and read.
    pub file: Option<PathBuf>,
    /// `data`: where every part keeps its data.
    pub data: PathBuf,
    /// `gateway.port`.
    pub port: u16,
    /// `gateway.reachable`.
    pub reachable: bool,
    /// `gateway.allowed_hosts`, each as `guard::host_entry` writes it.
    pub allowed_hosts: Vec<String>,
    /// The Datalake Service's address, if there is one (`datalake.address`, or `here` and `port`).
    pub datalake: Option<String>,
    /// `gateway.mailbox`, expanded, when the file sets it (else the folder is `<data>/mailbox`).
    pub mailbox: Option<PathBuf>,
    /// `gateway.service_ports`: the services pool.
    pub service_ports: wire::PortBlock,
    /// `gateway.labs_dir`, expanded, when set (browser experiments served at `/lab/<name>/`).
    pub labs_dir: Option<PathBuf>,
    /// `gateway.native_ws_token`: opt-in independent Bearer token for non-browser `/ws` clients (`<state>/ws-key`).
    pub native_ws_token: bool,
    /// `[dev_flags]`, as written: each name and its value (`None`: not true or false).
    pub dev_flags: Vec<(String, Option<bool>)>,
    /// `[stack]`: preferred stack for new greenfield projects injected into session standing guidance.
    pub stack: StackConfig,
    /// `[dictation]`: optional fallback dictation engine and idle-unload timeout.
    pub dictation: DictationConfig,
    /// Configured local Pioneer infrastructure ports (`gateway`, `datalake`, `memory_builder`, `seaweedfs`, `models`).
    pub infra_ports: InfraPorts,
}

impl Bootstrap {
    /// `$HOME/.pioneer/config`, or every default when it isn't there. A file that can't be read as TOML
    /// stops the start with its reason (a half-read file would run on the wrong port or folder).
    pub fn load(home: &Path) -> Result<Self, String> {
        let file = home.join(".pioneer/config");
        match std::fs::read_to_string(&file) {
            Ok(text) => Self::parse(&text, home).map(|mut b| {
                b.file = Some(file);
                b.infra_ports.from_config = true;
                b
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::defaults(home)),
            Err(e) => Err(format!("{} could not be read: {e}", file.display())),
        }
    }

    pub fn defaults(home: &Path) -> Self {
        Self { file: None, data: home.join(".pioneer/data"), port: DEFAULT_PORT, reachable: false, allowed_hosts: Vec::new(), datalake: None, mailbox: None, service_ports: DEFAULT_SERVICE_PORTS, labs_dir: None, native_ws_token: false, dev_flags: Vec::new(), stack: StackConfig::default(), dictation: DictationConfig::default(), infra_ports: InfraPorts::default() }
    }

    /// The file's text. `home` resolves a leading `~/`.
    pub fn parse(text: &str, home: &Path) -> Result<Self, String> {
        let t: toml::Table = text.parse().map_err(|e: toml::de::Error| format!("~/.pioneer/config is not TOML: {}", e.message()))?;
        let mut b = Self::defaults(home);
        let wrong = |k: &str, want: &str| format!("~/.pioneer/config: `{k}` must be {want}");
        if let Some(v) = t.get("data") {
            let s = v.as_str().ok_or_else(|| wrong("data", "a path in quotes"))?;
            if !s.is_empty() {
                b.data = expand(s, home);
            }
        }
        let table = |name: &str| t.get(name).and_then(|v| v.as_table());
        let port = |tb: &toml::Table, part: &str| -> Result<Option<u16>, String> {
            match tb.get("port") {
                None => Ok(None),
                Some(v) => v.as_integer().and_then(|n| u16::try_from(n).ok()).filter(|n| *n > 0).map(Some).ok_or_else(|| wrong(&format!("{part}.port"), "a port number (1–65535)")),
            }
        };
        if let Some(g) = table("gateway") {
            if let Some(p) = port(g, "gateway")? {
                b.port = p;
                b.infra_ports.gateway = p;
            }
            if let Some(v) = g.get("reachable") {
                b.reachable = v.as_bool().ok_or_else(|| wrong("gateway.reachable", "true or false"))?;
            }
            if let Some(v) = g.get("allowed_hosts") {
                let want = "a list of \"name:port\" in quotes, each exact (no wildcards; the port required)";
                let list = v.as_array().ok_or_else(|| wrong("gateway.allowed_hosts", want))?;
                b.allowed_hosts = list.iter().map(|e| e.as_str().and_then(crate::guard::host_entry)).collect::<Option<Vec<_>>>().ok_or_else(|| wrong("gateway.allowed_hosts", want))?;
            }
            if let Some(v) = g.get("service_ports") {
                let s = v.as_str().ok_or_else(|| wrong("gateway.service_ports", "a range in quotes, \"first-last\""))?;
                if !s.trim().is_empty() {
                    b.service_ports = wire::PortBlock::parse(s).ok_or_else(|| wrong("gateway.service_ports", "a range in quotes, \"first-last\""))?;
                }
            }
            if let Some(v) = g.get("mailbox") {
                let s = v.as_str().ok_or_else(|| wrong("gateway.mailbox", "a path in quotes"))?;
                if !s.is_empty() {
                    b.mailbox = Some(expand(s, home));
                }
            }
            if let Some(v) = g.get("labs_dir") {
                let s = v.as_str().ok_or_else(|| wrong("gateway.labs_dir", "a path in quotes"))?;
                let s = s.trim();
                if !s.is_empty() {
                    b.labs_dir = Some(expand(s, home));
                }
            }
            if let Some(v) = g.get("native_ws_token") {
                b.native_ws_token = v.as_bool().ok_or_else(|| wrong("gateway.native_ws_token", "true or false"))?;
            }
        }
        if let Some(f) = t.get("dev_flags") {
            // Not a table: nothing is on (said at the start by `dev_flags_with`).
            b.dev_flags = match f.as_table() {
                Some(f) => f.iter().map(|(k, v)| (k.clone(), v.as_bool())).collect(),
                None => vec![(String::new(), None)],
            };
        }
        if let Some(d) = table("datalake") {
            let address = d.get("address").and_then(|v| v.as_str()).map(|s| s.trim().trim_end_matches('/')).filter(|s| !s.is_empty());
            let here = d.get("here").and_then(|v| v.as_bool()).unwrap_or(false);
            let explicit_port = port(d, "datalake")?;
            let p = explicit_port.unwrap_or(DEFAULT_DATALAKE_PORT);
            b.infra_ports.datalake_here = here;
            b.infra_ports.datalake = explicit_port
                .or_else(|| address.and_then(local_url_port))
                .unwrap_or(DEFAULT_DATALAKE_PORT);
            b.datalake = match address {
                Some(a) => Some(a.to_owned()),
                None if here => Some(format!("http://127.0.0.1:{p}")),
                None => None,
            };
        }
        let soft_port = |tb: &toml::Table, key: &str| -> Option<u16> {
            tb.get(key)
                .and_then(|v| v.as_integer())
                .and_then(|n| u16::try_from(n).ok())
                .filter(|n| *n > 0)
        };
        if let Some(mb) = table("memory_builder") {
            if let Some(here) = mb.get("here").and_then(|v| v.as_bool()) {
                b.infra_ports.memory_builder_here = here;
            }
            if let Some(p) = soft_port(mb, "port") {
                b.infra_ports.memory_builder = p;
            }
        }
        if let Some(sw) = table("seaweedfs") {
            if let Some(p) = soft_port(sw, "s3_port") {
                b.infra_ports.seaweedfs_s3 = p;
            }
            if let Some(p) = soft_port(sw, "catalog_port") {
                b.infra_ports.seaweedfs_catalog = p;
            }
            if let Some(p) = soft_port(sw, "admin_port") {
                b.infra_ports.seaweedfs_admin = p;
            }
        }
        if let Some(m) = table("models") {
            if let Some(p) = soft_port(m, "port") {
                b.infra_ports.models = p;
            }
        }
        if let Some(st) = table("stack") {
            if let Some(on) = st.get("enabled").and_then(|v| v.as_bool()) {
                b.stack.enabled = on;
            }
            if let Some(s) = st.get("web_ui").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                b.stack.web_ui = s.to_owned();
            }
            if let Some(s) = st.get("games_3d").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                b.stack.games_3d = s.to_owned();
            }
            if let Some(s) = st.get("backend").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                b.stack.backend = s.to_owned();
            }
            if let Some(s) = st.get("data").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                b.stack.data = s.to_owned();
            }
            if let Some(s) = st.get("notes").and_then(|v| v.as_str()) {
                b.stack.notes = s.trim().to_owned();
            }
        }
        if let Some(dt) = table("dictation") {
            if let Some(n) = dt.get("idle_secs").and_then(|v| v.as_integer()).and_then(|n| u64::try_from(n).ok()) {
                b.dictation.idle_secs = Some(n);
            }
            match dt.get("kind").and_then(|v| v.as_str()).map(|s| s.trim().to_ascii_lowercase()).as_deref() {
                Some("local") => {
                    if let Some(folder) = dt.get("folder").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                        b.dictation.target = Some(wire::SpeechTo::Local {
                            folder: expand(folder, home).to_string_lossy().into_owned(),
                        });
                    }
                }
                Some("service") => {
                    let url = dt.get("url").and_then(|v| v.as_str()).map(str::trim).unwrap_or("");
                    let model = dt.get("model").and_then(|v| v.as_str()).map(str::trim).unwrap_or("").to_owned();
                    let key_env = dt.get("key_env").and_then(|v| v.as_str()).map(str::trim).unwrap_or("");
                    if dictation_http_ok(url) && dictation_key_env_ok(key_env) {
                        b.dictation.target = Some(wire::SpeechTo::Service {
                            url: url.to_owned(),
                            model,
                            key_env: key_env.to_owned(),
                        });
                    }
                }
                _ => {}
            }
        }
        Ok(b)
    }

    /// The allowed hosts, from `PIONEER_CHAT_ALLOWED_HOSTS` (comma-separated, an instance's own) when it is
    /// set, else `gateway.allowed_hosts`. An entry that isn't `name:port`: the reason.
    pub fn allowed_hosts_with(&self, env: Option<&str>) -> Result<Vec<String>, String> {
        let Some(v) = env else { return Ok(self.allowed_hosts.clone()) };
        v.split(',')
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(|e| crate::guard::host_entry(e).ok_or_else(|| format!("PIONEER_CHAT_ALLOWED_HOSTS: `{e}` must be \"name:port\", exact (no wildcards; the port required)")))
            .collect()
    }

    /// The development flags that are on:
    /// - When `PIONEER_CHAT_DEV_FLAGS` is set (`Some(v)`): exact instance override (`""` = none on;
    ///   `"a,b"` = only those flags on).
    /// - When `PIONEER_CHAT_DEV_FLAGS` is unset (`None`): starts from graduated defaults
    ///   (`wire::devflags::DEFAULT_ON` + default-on agent manifest flags) and applies `[dev_flags]`
    ///   overrides from `~/.pioneer/config` (`name = true` enables opt-in flags; `name = false` disables
    ///   even a default-on flag).
    pub fn dev_flags_with(&self, env: Option<&str>) -> (wire::DevFlags, Vec<String>) {
        let mut notes = Vec::new();
        // The agents' own flags are their entries' (B13), known beside the shared list.
        let own = crate::agent::entry_flags();
        let (flags, unknown, from) = match env {
            Some(v) => {
                let (f, u) = wire::DevFlags::parse_list_with(v, &own);
                (f, u, "PIONEER_CHAT_DEV_FLAGS")
            }
            None => {
                let default_own = crate::agent::default_on_entry_flags();
                let mut flags = wire::DevFlags::default_on_with(&default_own);
                let wrong: Vec<&str> = self.dev_flags.iter().filter(|(_, v)| v.is_none()).map(|(k, _)| k.as_str()).collect();
                if !wrong.is_empty() {
                    notes.push(if wrong == [""] {
                        "dev flags: ~/.pioneer/config's `dev_flags` is not a table (`[dev_flags]`, `name = true`): ignored, defaults kept".to_owned()
                    } else {
                        format!("dev flags: ~/.pioneer/config's [dev_flags] {} not true or false: ignored", wrong.join(", "))
                    });
                }
                let mut unknown = Vec::new();
                for (k, v) in &self.dev_flags {
                    let Some(val) = v else { continue };
                    let name = k.trim();
                    if name.is_empty() {
                        continue;
                    }
                    if !flags.set_known(name, *val, &own) && !unknown.iter().any(|u| u == name) {
                        unknown.push(name.to_owned());
                    }
                }
                (flags, unknown, "~/.pioneer/config's [dev_flags]")
            }
        };
        if !unknown.is_empty() {
            notes.push(format!("dev flags: {from} names {} not a flag of this build: ignored", unknown.join(", ")));
        }
        (flags, notes)
    }

    /// Where it listens: `127.0.0.1`, or every interface when reachable.
    pub fn ip(&self) -> std::net::IpAddr {
        if self.reachable { std::net::Ipv4Addr::UNSPECIFIED.into() } else { std::net::Ipv4Addr::LOCALHOST.into() }
    }

    /// The mailbox folder: `gateway.mailbox` when set, else `<data>/mailbox` (pioneer-install's
    /// `Config::mailbox_dir`).
    pub fn mailbox_dir(&self) -> PathBuf {
        self.mailbox.clone().unwrap_or_else(|| self.data.join("mailbox"))
    }

    /// The Gateway Service's own data: `<data>/gateway`.
    pub fn state_dir(&self) -> PathBuf {
        self.data.join("gateway")
    }

    /// Experimental GUI labs folder: `PIONEER_CHAT_LABS_DIR` when non-empty (expanding leading `~/`),
    /// else `gateway.labs_dir`.
    pub fn labs_dir_with(&self, env: Option<&str>, home: &Path) -> Option<PathBuf> {
        match env.map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => Some(expand(s, home)),
            None => self.labs_dir.clone(),
        }
    }

    /// Opt-in native `/ws` Bearer token: `PIONEER_CHAT_NATIVE_WS_TOKEN` (`1`/`true`/`on` -> `true`,
    /// `0`/`false`/`off` -> `false`) when recognized, else `gateway.native_ws_token`.
    pub fn native_ws_token_with(&self, env: Option<&str>) -> bool {
        match env.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("1" | "true" | "on") => true,
            Some("0" | "false" | "off") => false,
            _ => self.native_ws_token,
        }
    }
}

/// The bootstrap file's place under `home`.
pub fn config_path(home: &Path) -> PathBuf {
    home.join(".pioneer/config")
}

/// Each entry checked as the start checks it (`wire::host_entry`), written as compared; a repeat dropped.
/// The first refused entry: its reason.
pub fn checked_hosts(hosts: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for h in hosts {
        let e = wire::host_entry_checked(h)?;
        if !out.contains(&e) {
            out.push(e);
        }
    }
    Ok(out)
}

/// The file's text with `gateway.allowed_hosts` set to `hosts` (checked as at the start). Everything else is
/// kept byte for byte, comments and order included; the key's own trailing comment too. No `[gateway]`
/// table: one is added at the end. A text that isn't TOML is refused (nothing to keep it by).
pub fn with_allowed_hosts(text: &str, hosts: &[String]) -> Result<String, String> {
    let list = checked_hosts(hosts)?;
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| format!("~/.pioneer/config is not TOML: {}", e.message()))?;
    let mut arr = toml_edit::Array::new();
    for h in &list {
        arr.push(h.as_str());
    }
    let root = doc.as_table_mut();
    match root.get_mut("gateway") {
        None => {
            let mut t = toml_edit::Table::new();
            t.insert("allowed_hosts", toml_edit::value(arr));
            root.insert("gateway", toml_edit::Item::Table(t));
        }
        Some(g) => {
            let g = g.as_table_like_mut().ok_or_else(|| "~/.pioneer/config: `gateway` is not a table".to_owned())?;
            match g.get_mut("allowed_hosts") {
                Some(item) => {
                    let mut v = toml_edit::Value::Array(arr);
                    if let Some(old) = item.as_value() {
                        *v.decor_mut() = old.decor().clone();
                    }
                    *item = toml_edit::Item::Value(v);
                }
                None => {
                    g.insert("allowed_hosts", toml_edit::value(arr));
                }
            }
        }
    }
    let out = doc.to_string();
    // What the start will read back: the same list.
    let back = Bootstrap::parse(&out, Path::new("/")).map_err(|e| format!("not written: {e}"))?;
    if back.allowed_hosts != list {
        return Err("not written: the file would not read back as this list".into());
    }
    Ok(out)
}

/// What `~/.pioneer/config` under `home` holds now for `gateway.allowed_hosts` (no file: none).
pub fn saved_allowed_hosts(home: &Path) -> Result<Vec<String>, String> {
    Bootstrap::load(home).map(|b| b.allowed_hosts)
}

/// Write `gateway.allowed_hosts` = `hosts` into `~/.pioneer/config` under `home`, when the file still holds
/// `expect` (else refused: it was changed elsewhere since). Only that key changes ([`with_allowed_hosts`]);
/// the file is written beside itself and renamed over (atomic), keeping its permissions; a symlinked file
/// is written where it points. No file yet: one is made holding only this. Answers the list written.
pub fn save_allowed_hosts(home: &Path, hosts: &[String], expect: &[String]) -> Result<Vec<String>, String> {
    use std::io::Write;
    let link = config_path(home);
    let path = std::fs::canonicalize(&link).unwrap_or_else(|_| link.clone());
    let (text, perms) = match std::fs::read_to_string(&path) {
        Ok(t) => (t, std::fs::metadata(&path).ok().map(|m| m.permissions())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (String::new(), None),
        Err(e) => return Err(format!("{} could not be read: {e}", path.display())),
    };
    let now = Bootstrap::parse(&text, home)?.allowed_hosts;
    if now != expect {
        return Err("Not changed: the allowed hosts in ~/.pioneer/config were changed elsewhere after this was asked; make the change again if you still want it.".into());
    }
    let out = with_allowed_hosts(&text, hosts)?;
    let dir = path.parent().ok_or_else(|| "no folder for ~/.pioneer/config".to_owned())?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{} could not be made: {e}", dir.display()))?;
    let tmp = dir.join(format!(".config.allowed-hosts-{}", std::process::id()));
    let written = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        if let Some(p) = &perms {
            f.set_permissions(p.clone())?;
        }
        f.write_all(out.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path)?;
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{} could not be written: {e}", path.display()));
    }
    Ok(checked_hosts(hosts)?)
}

fn expand(s: &str, home: &Path) -> PathBuf {
    match s.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if s == "~" => home.to_path_buf(),
        None => PathBuf::from(s),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> PathBuf {
        PathBuf::from("/home/someone")
    }

    /// Development flags: clean default (`None` env, empty config) enables all 17 graduated flags while
    /// keeping experimental agent-manifest change flags off; `[dev_flags]` applies true/false overrides;
    /// `PIONEER_CHAT_DEV_FLAGS` replaces the set verbatim (`""` = none on); unknown names and non-boolean
    /// values warn without stopping start.
    #[test]
    fn dev_flags_default_on_graduation_config_overrides_and_instance_env_replacement() {
        let none = Bootstrap::parse("[gateway]\nport = 8700\n", &home()).unwrap();
        let (f, notes) = none.dev_flags_with(None);
        assert!(notes.is_empty(), "{notes:?}");
        for graduated in wire::devflags::DEFAULT_ON {
            assert!(f.on(graduated), "clean default must enable {graduated}");
        }
        let default_agent_flags = crate::agent::default_on_entry_flags();
        assert_eq!(default_agent_flags.len(), 1, "expected 1 default-on manifest flag: {default_agent_flags:?}");
        for af in &default_agent_flags {
            assert!(f.on(af), "clean default must enable {af}");
        }
        assert_eq!(f.names().count(), 20, "clean default must enable all 20 graduated flags: {:?}", f.names().collect::<Vec<_>>());
        assert!(f.active_prototypes().is_empty(), "clean default must have zero Prototype flags active: {:?}", f.active_prototypes());
        assert!(!f.on(wire::devflags::WORKSPACE_ZOOM), "prototype flags must stay OFF on clean default boot");
        assert!(!f.on(wire::devflags::ROUND_TABLE_2D), "prototype flags must stay OFF on clean default boot");
        assert!(f.on(wire::devflags::ROLL_AGENT_PREVIEW), "roll-agent-preview is graduated ON by default");
        assert!(f.on(wire::devflags::MEMORY_BACKUP_UI), "memory-backup-ui is graduated ON by default");
        assert!(f.on(wire::devflags::PROJECT_FIRST_WORKSPACES), "project-first-workspaces is graduated ON by default");
        assert!(f.on(wire::devflags::TOPBAR_TWO_STRIP), "topbar-two-strip is graduated ON by default");
        assert!(f.on(wire::devflags::APPEARANCE_COLOR_PALETTES), "appearance-color-palettes is graduated ON by default");
        assert!(!f.on("attach-while-steering"), "experimental agent change flag stays OFF by default");

        // `[dev_flags]` turns on experimental flags and can explicitly disable even a DEFAULT_ON flag.
        let b = Bootstrap::parse(
            "[dev_flags]\nattach-while-steering = true\ntopbar-two-strip = false\nmail-signed-by-its-mailbox = false\n",
            &home(),
        )
        .unwrap();
        let (f, notes) = b.dev_flags_with(None);
        assert!(notes.is_empty(), "{notes:?}");
        assert!(!f.on(wire::devflags::TOPBAR_TWO_STRIP));
        assert!(f.on("attach-while-steering"));
        assert!(!f.on(wire::devflags::MAIL_SIGNED_BY_ITS_MAILBOX));
        assert!(f.on(wire::devflags::GLOBAL_APPROVAL_TRAY));

        // Explicit `= false` on a default-on agent manifest flag disables it cleanly.
        let af0 = default_agent_flags[0];
        let off_agent = Bootstrap::parse(&format!("[dev_flags]\n{af0} = false\n"), &home()).unwrap();
        let (f, notes) = off_agent.dev_flags_with(None);
        assert!(!f.on(af0) && notes.is_empty());

        // The instance's env var replaces defaults and file table verbatim: `""` = none on.
        let (f, _) = none.dev_flags_with(Some("mail-signed-by-its-mailbox,attach-while-steering"));
        assert!(f.on("mail-signed-by-its-mailbox") && f.on("attach-while-steering"));
        assert!(!f.on(wire::devflags::GLOBAL_APPROVAL_TRAY));
        assert_eq!(f.log_line(), "dev flags on: attach-while-steering, mail-signed-by-its-mailbox");
        let (f, notes) = b.dev_flags_with(Some(""));
        assert!(f.is_empty() && notes.is_empty(), "an empty PIONEER_CHAT_DEV_FLAGS: none on");

        // Unknown names: ignored, one line naming them.
        let u = Bootstrap::parse("[dev_flags]\nmail-signed-by-its-mailbox = true\nmade-up = true\nalso-made-up = false\n", &home()).unwrap();
        let (f, notes) = u.dev_flags_with(None);
        assert!(f.on("mail-signed-by-its-mailbox") && !f.on("made-up"));
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("made-up") && notes[0].contains("also-made-up") && notes[0].contains("ignored"), "{notes:?}");
        let (f, notes) = none.dev_flags_with(Some("made-up,mail-signed-by-its-mailbox"));
        assert!(f.on("mail-signed-by-its-mailbox") && notes.len() == 1 && notes[0].contains("PIONEER_CHAT_DEV_FLAGS names made-up"), "{notes:?}");

        // A value that isn't true or false, or a `dev_flags` that isn't a table: ignored with warning, defaults intact.
        let w = Bootstrap::parse("[dev_flags]\nattach-while-steering = \"yes\"\n", &home()).unwrap();
        let (f, notes) = w.dev_flags_with(None);
        assert!(!f.on("attach-while-steering") && f.on(wire::devflags::GLOBAL_APPROVAL_TRAY) && notes.len() == 1 && notes[0].contains("not true or false"), "{notes:?}");
        let t = Bootstrap::parse("dev_flags = \"mail-signed-by-its-mailbox\"\n", &home()).unwrap();
        let (f, notes) = t.dev_flags_with(None);
        assert!(f.on(wire::devflags::GLOBAL_APPROVAL_TRAY) && notes.len() == 1 && notes[0].contains("not a table"), "{notes:?}");
    }

    #[test]
    fn no_file_is_every_default() {
        let b = Bootstrap::load(Path::new("/nonexistent-home-for-a-test")).unwrap();
        assert_eq!(b.file, None);
        assert_eq!(b.port, 8700);
        assert!(!b.reachable);
        assert_eq!(b.datalake, None);
        assert_eq!(b.state_dir(), PathBuf::from("/nonexistent-home-for-a-test/.pioneer/data/gateway"));
    }

    #[test]
    fn the_stage_one_example_reads_as_agreed() {
        let text = r#"
format = 1
data = "~/.pioneer/data"

[gateway]
here = true
port = 8700
reachable = false

[gateway.acp]
codex = true
claude = false
claude_licence_date = ""
claude_licence_sdk = ""

[datalake]
here = true
port = 8701
reachable = false

[memory_builder]
here = true
port = 8702
reachable = false

[seaweedfs]
s3_port = 8703
catalog_port = 8704
admin_port = 8705
"#;
        let b = Bootstrap::parse(text, &home()).unwrap();
        assert_eq!(b.data, PathBuf::from("/home/someone/.pioneer/data"));
        assert_eq!(b.port, 8700);
        assert!(!b.reachable);
        assert_eq!(b.ip().to_string(), "127.0.0.1");
        assert_eq!(b.datalake.as_deref(), Some("http://127.0.0.1:8701"));
    }

    #[test]
    fn a_gateway_only_machine_and_the_switch() {
        let b = Bootstrap::parse("data = \"/srv/p\"\n[gateway]\nport = 8455\nreachable = true\n[datalake]\nhere = false\naddress = \"http://datalake-box:8701/\"\n", &home()).unwrap();
        assert_eq!(b.state_dir(), PathBuf::from("/srv/p/gateway"));
        assert_eq!(b.port, 8455);
        assert_eq!(b.ip().to_string(), "0.0.0.0");
        assert_eq!(b.datalake.as_deref(), Some("http://datalake-box:8701"));
        // No Datalake Service at all.
        let none = Bootstrap::parse("[datalake]\nhere = false\naddress = \"\"\n", &home()).unwrap();
        assert_eq!(none.datalake, None);
        // A newer format's unknown keys are ignored.
        assert!(Bootstrap::parse("format = 2\nsomething_new = 1\n[gateway]\nport = 8700\nnew_key = \"x\"\n", &home()).is_ok());
    }

    #[test]
    fn a_wrong_value_stops_with_its_reason() {
        assert!(Bootstrap::parse("[gateway]\nport = \"8700\"\n", &home()).unwrap_err().contains("gateway.port"));
        assert!(Bootstrap::parse("[gateway]\nport = 70000\n", &home()).unwrap_err().contains("gateway.port"));
        assert!(Bootstrap::parse("[gateway]\nreachable = \"yes\"\n", &home()).unwrap_err().contains("gateway.reachable"));
        assert!(Bootstrap::parse("port = [", &home()).unwrap_err().contains("not TOML"));
    }

    #[test]
    fn the_services_pool_is_the_key_else_the_release_default() {
        let h = home();
        assert_eq!(Bootstrap::parse("", &h).unwrap().service_ports, wire::PortBlock { first: 8720, last: 8899 });
        assert_eq!(Bootstrap::parse("[gateway]\nservice_ports = \"8720-8899\"\n", &h).unwrap().service_ports, wire::PortBlock { first: 8720, last: 8899 });
        assert_eq!(Bootstrap::parse("[gateway]\nservice_ports = \"\"\n", &h).unwrap().service_ports, DEFAULT_SERVICE_PORTS);
        assert!(Bootstrap::parse("[gateway]\nservice_ports = \"8899-8720\"\n", &h).unwrap_err().contains("gateway.service_ports"));
        assert!(Bootstrap::parse("[gateway]\nservice_ports = 8720\n", &h).unwrap_err().contains("gateway.service_ports"));
    }

    #[test]
    fn the_mailbox_folder_is_the_key_else_inside_the_data_folder() {
        let h = home();
        assert_eq!(Bootstrap::parse("", &h).unwrap().mailbox_dir(), h.join(".pioneer/data/mailbox"));
        assert_eq!(Bootstrap::parse("data = \"/srv/pioneer\"\n", &h).unwrap().mailbox_dir(), PathBuf::from("/srv/pioneer/mailbox"));
        assert_eq!(Bootstrap::parse("[gateway]\nmailbox = \"\"\n", &h).unwrap().mailbox_dir(), h.join(".pioneer/data/mailbox"));
        assert_eq!(Bootstrap::parse("[gateway]\nmailbox = \"~/mail\"\n", &h).unwrap().mailbox_dir(), h.join("mail"));
        assert_eq!(Bootstrap::parse("[gateway]\nmailbox = \"/srv/m\"\n", &h).unwrap().mailbox_dir(), PathBuf::from("/srv/m"));
        assert!(Bootstrap::parse("[gateway]\nmailbox = 3\n", &h).unwrap_err().contains("gateway.mailbox"));
    }

    #[test]
    fn the_allowed_hosts_are_exact_names_with_their_ports() {
        let h = home();
        assert!(Bootstrap::parse("", &h).unwrap().allowed_hosts.is_empty());
        assert!(Bootstrap::parse("[gateway]\nallowed_hosts = []\n", &h).unwrap().allowed_hosts.is_empty());
        let b = Bootstrap::parse("[gateway]\nallowed_hosts = [\"Chat.Example.org.:8700\", \"box.lan:9443\"]\n", &h).unwrap();
        assert_eq!(b.allowed_hosts, vec!["chat.example.org:8700".to_string(), "box.lan:9443".to_string()]);
        // Listening stays on this machine: the list names who may be served, not where it listens.
        assert_eq!(b.ip().to_string(), "127.0.0.1");
        for bad in ["[\"*.example.org:8700\"]", "[\"chat.example.org\"]", "\"chat.example.org:8700\"", "[8700]", "[\"https://chat.example.org:8700\"]"] {
            assert!(Bootstrap::parse(&format!("[gateway]\nallowed_hosts = {bad}\n"), &h).unwrap_err().contains("gateway.allowed_hosts"), "{bad}");
        }
        // An instance's own list replaces the file's; empty is none.
        assert_eq!(b.allowed_hosts_with(None).unwrap(), b.allowed_hosts);
        assert_eq!(b.allowed_hosts_with(Some(" a.lan:8441 , B.lan:8442,")).unwrap(), vec!["a.lan:8441".to_string(), "b.lan:8442".to_string()]);
        assert!(b.allowed_hosts_with(Some("")).unwrap().is_empty());
        assert!(b.allowed_hosts_with(Some("*.lan:8441")).unwrap_err().contains("PIONEER_CHAT_ALLOWED_HOSTS"));
    }

    const SAMPLE: &str = "# Pioneer's bootstrap file\nformat = 1\ndata = \"~/.pioneer/data\"   # where everything lives\n\n[gateway]\n# the Editor's port\nport = 8700\nreachable = false\nallowed_hosts = [\"chat.example.org:8700\"]   # empty by default\nmailbox = \"\"\n\n# the store\n[datalake]\nhere = true\nport = 8701\n";

    #[test]
    fn only_the_allowed_hosts_change_and_every_other_byte_is_kept() {
        let out = with_allowed_hosts(SAMPLE, &["Box.lan.:9443".into(), "chat.example.org:8700".into()]).unwrap();
        let want = SAMPLE.replace("[\"chat.example.org:8700\"]", "[\"box.lan:9443\", \"chat.example.org:8700\"]");
        assert_eq!(out, want);
        // Taken off: an empty list, the comment kept.
        let out = with_allowed_hosts(SAMPLE, &[]).unwrap();
        assert_eq!(out, SAMPLE.replace("[\"chat.example.org:8700\"]", "[]"));
        assert!(out.contains("allowed_hosts = []   # empty by default"));
        // The same list again: the file unchanged.
        assert_eq!(with_allowed_hosts(SAMPLE, &["chat.example.org:8700".into()]).unwrap(), SAMPLE);
        // It reads back as the list.
        assert_eq!(Bootstrap::parse(&with_allowed_hosts(SAMPLE, &["a.lan:1".into()]).unwrap(), &home()).unwrap().allowed_hosts, vec!["a.lan:1".to_string()]);
    }

    #[test]
    fn the_key_is_added_where_the_file_has_none() {
        let text = "# mine\n[gateway]\nport = 8700   # the port\n\n# the store\n[datalake]\nhere = true\n";
        let out = with_allowed_hosts(text, &["a.lan:8700".into()]).unwrap();
        assert_eq!(out, "# mine\n[gateway]\nport = 8700   # the port\nallowed_hosts = [\"a.lan:8700\"]\n\n# the store\n[datalake]\nhere = true\n");
        let text = "# only a comment\ndata = \"/srv\"\n";
        let out = with_allowed_hosts(text, &["a.lan:8700".into()]).unwrap();
        assert!(out.starts_with(text), "{out}");
        assert_eq!(Bootstrap::parse(&out, &home()).unwrap().allowed_hosts, vec!["a.lan:8700".to_string()]);
        assert_eq!(Bootstrap::parse(&with_allowed_hosts("", &["a.lan:1".into()]).unwrap(), &home()).unwrap().allowed_hosts, vec!["a.lan:1".to_string()]);
        // Dotted and inline forms keep their form.
        let out = with_allowed_hosts("gateway.port = 8700\n", &["a.lan:1".into()]).unwrap();
        assert!(out.starts_with("gateway.port = 8700\n"), "{out}");
        assert_eq!(Bootstrap::parse(&out, &home()).unwrap().allowed_hosts, vec!["a.lan:1".to_string()]);
        let out = with_allowed_hosts("gateway = { port = 8700 }\n", &["a.lan:1".into()]).unwrap();
        assert_eq!(Bootstrap::parse(&out, &home()).unwrap().allowed_hosts, vec!["a.lan:1".to_string()]);
    }

    #[test]
    fn invalid_entries_and_files_are_refused() {
        for bad in ["*.example.org:8700", "chat.example.org", "chat.example.org:", "chat.example.org:0", "chat.example.org:99999", "https://chat.example.org:8700", "a b:1", ""] {
            let e = with_allowed_hosts(SAMPLE, &[bad.into()]).unwrap_err();
            assert!(e.contains("must be \"name:port\""), "{bad}: {e}");
        }
        assert!(wire::host_entry_checked("*.x:1").unwrap_err().contains("no wildcards"));
        assert!(wire::host_entry_checked("x.lan").unwrap_err().contains("port is required"));
        assert!(wire::host_entry_checked("x.lan:0").unwrap_err().contains("1 to 65535"));
        assert!(with_allowed_hosts("[gateway\nport = 1\n", &[]).unwrap_err().contains("not TOML"));
        assert!(with_allowed_hosts("gateway = 3\n", &[]).unwrap_err().contains("not a table"));
        // A repeat is kept once.
        assert_eq!(checked_hosts(&["A.lan:1".into(), "a.lan.:1".into()]).unwrap(), vec!["a.lan:1".to_string()]);
    }

    #[test]
    fn the_file_is_written_atomically_only_when_it_still_holds_what_was_asked() {
        let dir = std::env::temp_dir().join(format!("pioneer-boot-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".pioneer")).unwrap();
        let f = config_path(&dir);
        std::fs::write(&f, SAMPLE).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o640)).unwrap();
        let was = vec!["chat.example.org:8700".to_string()];
        assert_eq!(saved_allowed_hosts(&dir).unwrap(), was);
        assert!(save_allowed_hosts(&dir, &["x.lan:1".into()], &[]).unwrap_err().contains("changed elsewhere"));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), SAMPLE);
        assert!(save_allowed_hosts(&dir, &["*.lan:1".into()], &was).is_err());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), SAMPLE);
        save_allowed_hosts(&dir, &["x.lan:1".into(), "chat.example.org:8700".into()], &was).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), SAMPLE.replace("[\"chat.example.org:8700\"]", "[\"x.lan:1\", \"chat.example.org:8700\"]"));
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(std::fs::read_dir(dir.join(".pioneer")).unwrap().count(), 1, "no temporary file left");
        // No file yet: one holding only the list.
        std::fs::remove_file(&f).unwrap();
        save_allowed_hosts(&dir, &["y.lan:2".into()], &[]).unwrap();
        assert_eq!(saved_allowed_hosts(&dir).unwrap(), vec!["y.lan:2".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn labs_dir_and_native_ws_token_parse_and_override() {
        let h = home();
        let def = Bootstrap::parse("", &h).unwrap();
        assert_eq!(def.labs_dir, None);
        assert!(!def.native_ws_token);
        assert_eq!(def.labs_dir_with(None, &h), None);
        assert_eq!(def.labs_dir_with(Some(""), &h), None);
        assert_eq!(def.labs_dir_with(Some("  "), &h), None);
        assert_eq!(def.labs_dir_with(Some("~/my-labs"), &h), Some(h.join("my-labs")));
        assert_eq!(def.labs_dir_with(Some("/srv/labs"), &h), Some(PathBuf::from("/srv/labs")));

        let cfg = Bootstrap::parse("[gateway]\nlabs_dir = \"~/.pioneer/labs\"\nnative_ws_token = true\n", &h).unwrap();
        assert_eq!(cfg.labs_dir, Some(h.join(".pioneer/labs")));
        assert!(cfg.native_ws_token);
        // Empty/unset env keeps bootstrap value; non-empty env overrides.
        assert_eq!(cfg.labs_dir_with(None, &h), Some(h.join(".pioneer/labs")));
        assert_eq!(cfg.labs_dir_with(Some(""), &h), Some(h.join(".pioneer/labs")));
        assert_eq!(cfg.labs_dir_with(Some("/tmp/override-labs"), &h), Some(PathBuf::from("/tmp/override-labs")));

        // native_ws_token env override semantics.
        for on in ["1", "true", "TRUE", "on", " On "] {
            assert!(def.native_ws_token_with(Some(on)), "{on}");
        }
        for off in ["0", "false", "FALSE", "off", " Off "] {
            assert!(!cfg.native_ws_token_with(Some(off)), "{off}");
        }
        assert!(cfg.native_ws_token_with(None));
        assert!(cfg.native_ws_token_with(Some("")));
        assert!(!def.native_ws_token_with(Some("")));

        // Empty labs_dir string stays None.
        let empty = Bootstrap::parse("[gateway]\nlabs_dir = \"\"\nnative_ws_token = false\n", &h).unwrap();
        assert_eq!(empty.labs_dir, None);
        assert!(!empty.native_ws_token);

        // Invalid types stop with clear errors.
        assert!(Bootstrap::parse("[gateway]\nlabs_dir = 42\n", &h).unwrap_err().contains("gateway.labs_dir"));
        assert!(Bootstrap::parse("[gateway]\nlabs_dir = true\n", &h).unwrap_err().contains("gateway.labs_dir"));
        assert!(Bootstrap::parse("[gateway]\nnative_ws_token = \"yes\"\n", &h).unwrap_err().contains("gateway.native_ws_token"));
        assert!(Bootstrap::parse("[gateway]\nnative_ws_token = 1\n", &h).unwrap_err().contains("gateway.native_ws_token"));
    }

    #[test]
    fn stack_config_defaults_overrides_disable_and_invalid_type_resilience() {
        let h = home();
        // Absent [stack] uses full defaults with enabled = true.
        let def = Bootstrap::parse("", &h).unwrap();
        assert_eq!(def.stack, StackConfig::default());
        assert!(def.stack.enabled);
        assert_eq!(def.stack.web_ui, DEFAULT_STACK_WEB_UI);
        assert_eq!(def.stack.games_3d, DEFAULT_STACK_GAMES_3D);
        assert_eq!(def.stack.backend, DEFAULT_STACK_BACKEND);
        assert_eq!(def.stack.data, DEFAULT_STACK_DATA);
        assert!(def.stack.notes.is_empty());

        // Partial override keeps unspecified defaults and ignores unknown keys.
        let custom = Bootstrap::parse(
            "[stack]\nweb_ui = \"TypeScript + Svelte\"\nnotes = \"Prefer SQLite for local tools.\"\nfuture_field = 123\n",
            &h,
        )
        .unwrap();
        assert!(custom.stack.enabled);
        assert_eq!(custom.stack.web_ui, "TypeScript + Svelte");
        assert_eq!(custom.stack.games_3d, DEFAULT_STACK_GAMES_3D);
        assert_eq!(custom.stack.backend, DEFAULT_STACK_BACKEND);
        assert_eq!(custom.stack.data, DEFAULT_STACK_DATA);
        assert_eq!(custom.stack.notes, "Prefer SQLite for local tools.");

        // Explicit disable turns stack injection off.
        let off = Bootstrap::parse("[stack]\nenabled = false\n", &h).unwrap();
        assert!(!off.stack.enabled);
        assert_eq!(off.stack.web_ui, DEFAULT_STACK_WEB_UI);

        // Invalid field types and non-table `stack` never fail startup and fall back cleanly to defaults.
        let bad_fields = Bootstrap::parse(
            "[stack]\nenabled = \"nope\"\nweb_ui = 42\ngames_3d = true\nbackend = [\"a\"]\ndata = 3.14\nnotes = 99\n",
            &h,
        )
        .unwrap();
        assert_eq!(bad_fields.stack, StackConfig::default());

        let non_table = Bootstrap::parse("stack = \"not-a-table\"\n", &h).unwrap();
        assert_eq!(non_table.stack, StackConfig::default());
    }

    #[test]
    fn dictation_config_parses_local_service_idle_secs_and_ignores_invalid_entries() {
        let h = home();
        let def = Bootstrap::parse("", &h).unwrap();
        assert_eq!(def.dictation, DictationConfig::default());

        // Local with tilde expansion + custom idle_secs + unknown future key.
        let loc = Bootstrap::parse(
            "[dictation]\nkind = \"local\"\nfolder = \"~/.pioneer/data/models/speech/parakeet-tdt-0.6b-v3\"\nidle_secs = 900\nfuture = true\n",
            &h,
        )
        .unwrap();
        assert_eq!(
            loc.dictation.target,
            Some(wire::SpeechTo::Local {
                folder: h.join(".pioneer/data/models/speech/parakeet-tdt-0.6b-v3").to_string_lossy().into_owned(),
            })
        );
        assert_eq!(loc.dictation.idle_secs, Some(900));

        // Service with valid https URL, model, key_env, and idle_secs = 0 (keep loaded).
        let svc = Bootstrap::parse(
            "[dictation]\nkind = \"service\"\nurl = \"https://api.openai.com/v1/audio/transcriptions\"\nmodel = \"whisper-1\"\nkey_env = \"MODEL_KEY_SPEECH\"\nidle_secs = 0\n",
            &h,
        )
        .unwrap();
        assert_eq!(
            svc.dictation.target,
            Some(wire::SpeechTo::Service {
                url: "https://api.openai.com/v1/audio/transcriptions".into(),
                model: "whisper-1".into(),
                key_env: "MODEL_KEY_SPEECH".into(),
            })
        );
        assert_eq!(svc.dictation.idle_secs, Some(0));

        // Invalid URL scheme, non-MODEL_KEY_* key_env, negative idle_secs, missing folder, or non-table never fail startup.
        for bad in [
            "[dictation]\nkind = \"service\"\nurl = \"file:///etc/passwd\"\nkey_env = \"MODEL_KEY_SPEECH\"\n",
            "[dictation]\nkind = \"service\"\nurl = \"https://example.com/v1\"\nkey_env = \"bad-key\"\n",
            "[dictation]\nkind = \"service\"\nurl = \"https://example.com/v1\"\nkey_env = \"AWS_SECRET_ACCESS_KEY\"\n",
            "[dictation]\nkind = \"service\"\nurl = \"https://example.com/v1\"\nkey_env = \"S3_SECRET_KEY\"\n",
            "[dictation]\nkind = \"service\"\nurl = \"https://example.com/v1\"\nkey_env = \"MODEL_KEY_\"\n",
            "[dictation]\nkind = \"local\"\nfolder = \"   \"\nidle_secs = -5\n",
            "[dictation]\nkind = \"unknown\"\nidle_secs = \"fast\"\n",
            "dictation = \"not-a-table\"\n",
        ] {
            let parsed = Bootstrap::parse(bad, &h).unwrap();
            assert_eq!(parsed.dictation.target, None, "{bad}");
            assert_eq!(parsed.dictation.idle_secs, None, "{bad}");
        }
    }

    #[test]
    fn infra_ports_parse_defaults_and_custom_customer_ports() {
        let h = home();
        let def = Bootstrap::parse("", &h).unwrap();
        assert_eq!(def.infra_ports.gateway, 8700);
        assert_eq!(def.infra_ports.datalake, 8701);
        assert_eq!(def.infra_ports.memory_builder, 8702);
        assert_eq!(def.infra_ports.seaweedfs_s3, 8703);
        assert_eq!(def.infra_ports.seaweedfs_catalog, 8704);
        assert_eq!(def.infra_ports.seaweedfs_admin, 8705);
        assert_eq!(def.infra_ports.models, 8706);

        let custom = Bootstrap::parse(
            r#"
[gateway]
port = 9700

[datalake]
here = true
port = 9701

[memory_builder]
here = true
port = 9702

[seaweedfs]
s3_port = 9703
catalog_port = 9704
admin_port = 9705

[models]
port = 9706
"#,
            &h,
        )
        .unwrap();
        assert_eq!(custom.infra_ports.gateway, 9700);
        assert_eq!(custom.infra_ports.datalake, 9701);
        assert!(custom.infra_ports.datalake_here);
        assert_eq!(custom.infra_ports.memory_builder, 9702);
        assert!(custom.infra_ports.memory_builder_here);
        assert_eq!(custom.infra_ports.seaweedfs_s3, 9703);
        assert_eq!(custom.infra_ports.seaweedfs_catalog, 9704);
        assert_eq!(custom.infra_ports.seaweedfs_admin, 9705);
        assert_eq!(custom.infra_ports.models, 9706);
        assert_eq!(local_url_port("http://127.0.0.1:9701/api"), Some(9701));
        assert_eq!(local_url_port("http://localhost:8701"), Some(8701));
        assert_eq!(local_url_port("http://datalake-box:8701"), None);
    }
}
