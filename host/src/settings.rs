//! The Gateway Service's settings (Stage 1 of the settings format, agreed; "a setting lives with
//! the service that uses it"): every setting of the Gateway Service and the Editor, by the keys of its
//! list (`settings-list.toml`, the one description of each key's type, range and default), in one
//! readable file in its own state, `settings.json`: `{ "list": 1, "rev": 42, "settings": { "<key>": value } }`,
//! holding the keys that are set. No store is needed.
//!
//! `rev` counts every change. A write names the revision its writer last read (`base_rev`); a key
//! another writer changed since then is refused as stale, never overwritten. A folder's own settings
//! are `folders.<path>`, and reach the folders inside it unless a closer one sets them (the nearest
//! folder wins, applied here when read). The folder list itself stays in `folders.json`.
//!
//! The move-over: a state folder from before keeps `settings.json` as the app-wide settings and each
//! folder's own settings in `folders.json`; the first start brings every value under the list's keys,
//! keeps both old files beside it (`*.before-list`), and leaves `folders.json` the folder list.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wire::{AgentId, AgentRule, AppSettings, Decision, FolderSettings, Folders, Rule, Scope, WhenDone};

/// The list, as it ships with the Gateway Service.
pub const LIST_TOML: &str = include_str!("../settings-list.toml");

/// Who may write: the menu, the Editor, the Gateway Service itself, the Memory Builder Service.
pub const WRITERS: [&str; 4] = ["menu", "editor", "gateway", "memory-builder"];

#[derive(Debug, Clone, Deserialize)]
struct ListFile {
    list: u32,
    setting: Vec<Spec>,
}

/// One key of the list.
#[derive(Debug, Clone, Deserialize)]
pub struct Spec {
    pub key: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub step: Option<f64>,
    #[serde(default)]
    pub at_least: Option<String>,
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default)]
    pub nullable: bool,
    #[serde(default)]
    default: Option<toml::Value>,
}

impl Spec {
    pub fn default_value(&self) -> Value {
        self.default.as_ref().and_then(|d| serde_json::to_value(d).ok()).unwrap_or(Value::Null)
    }

    /// The pattern's fixed start and end (`agents.` and `.on` for `agents.<id>.on`); `None` for a plain key.
    fn pattern(&self) -> Option<(&str, &str)> {
        let open = self.key.find('<')?;
        let close = self.key[open..].find('>')? + open;
        Some((&self.key[..open], &self.key[close + 1..]))
    }
}

/// The settings list: its version and its keys.
#[derive(Debug, Clone)]
pub struct List {
    pub version: u32,
    pub specs: Vec<Spec>,
}

impl List {
    pub fn shipped() -> Self {
        let f: ListFile = toml::from_str(LIST_TOML).expect("settings-list.toml is part of the build");
        Self { version: f.list, specs: f.setting }
    }

    /// The key's place in the list (a plain key, or one a pattern covers).
    pub fn spec(&self, key: &str) -> Option<&Spec> {
        self.specs.iter().find(|s| match s.pattern() {
            None => s.key == key,
            Some((pre, post)) => key.len() > pre.len() + post.len() && key.starts_with(pre) && key.ends_with(post),
        })
    }
}

/// A folder's own settings (`folders.<path>`), each absent unless the folder sets it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderPrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fold_subagents: Option<WhenDone>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fold_tools: Option<WhenDone>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkin_amber: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkin_red: Option<u32>,
    /// The mode each agent's new chats start in here, by agent id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub start_modes: BTreeMap<String, String>,
    /// Our harness's kept "always" answers here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Rule>,
    /// Codex's and Claude's own "always" answers (read from their own files when shown).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_rules: Vec<AgentRule>,
}

impl FolderPrefs {
    fn of(f: &FolderSettings) -> Self {
        Self {
            fold_subagents: f.fold_subagents,
            fold_tools: f.fold_tools,
            checkin_amber: f.checkin_amber_min,
            checkin_red: f.checkin_red_min,
            start_modes: f.start_modes.iter().map(|(a, m)| (a.0.clone(), m.clone())).collect(),
            rules: f.rules.clone(),
            agent_rules: f.agent_rules.clone(),
        }
    }

    /// Onto a folder of the list (its path, name and place on the list kept).
    pub fn onto(&self, f: &mut FolderSettings) {
        f.fold_subagents = self.fold_subagents;
        f.fold_tools = self.fold_tools;
        f.checkin_amber_min = self.checkin_amber;
        f.checkin_red_min = self.checkin_red;
        f.start_modes = self.start_modes.iter().map(|(a, m)| (AgentId(a.clone()), m.clone())).collect();
        f.rules = self.rules.clone();
        f.agent_rules = self.agent_rules.clone();
    }

    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// A folder's settings with none of its own (what `folders.json` keeps for the folder list).
pub fn bare(f: &FolderSettings) -> FolderSettings {
    let mut b = f.clone();
    FolderPrefs::default().onto(&mut b);
    b
}

/// Who made a change: a page of the Editor (its connection), a call, or the Gateway Service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Writer {
    /// One page (its connection to this host).
    Page(u64),
    /// A page's folder change (read and written here at once; no base revision).
    Editor,
    Call,
    Host,
}

/// One setting as the calls answer it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    pub value: Value,
    pub default: Value,
    pub set: bool,
}

/// One change, as the change stream sends it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SettingEvent {
    pub key: String,
    pub value: Value,
    pub set: bool,
    pub rev: u64,
    pub by: String,
}

/// Why a write was refused.
#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    NoSetting { key: String, list: u32 },
    BadValue { key: String, message: String },
    Stale { key: String, value: Value, rev: u64, by: Option<String> },
    BadRequest(String),
}

impl Refusal {
    /// The HTTP status and `{ error, message, detail }`, as the Datalake Service answers refusals.
    pub fn answer(&self) -> (u16, Value) {
        match self {
            Refusal::NoSetting { key, list } => {
                (404, json!({ "error": "no_setting", "message": format!("{key} is not in the Gateway Service's settings list (version {list})"), "detail": { "key": key, "list": list } }))
            }
            Refusal::BadValue { key, message } => (400, json!({ "error": "bad_value", "message": message, "detail": { "key": key } })),
            Refusal::Stale { key, value, rev, by } => (
                409,
                json!({ "error": "stale", "message": self.plain(), "detail": { "key": key, "value": value, "rev": rev, "by": by } }),
            ),
            Refusal::BadRequest(m) => (400, json!({ "error": "bad_request", "message": m, "detail": null })),
        }
    }

    /// In plain words, for the Editor.
    pub fn plain(&self) -> String {
        match self {
            Refusal::NoSetting { key, list } => format!("Not saved: {key} is not a setting this Gateway Service knows (its list is version {list})."),
            Refusal::BadValue { message, .. } => format!("Not saved: {message}."),
            Refusal::Stale { key, value, by, .. } => format!(
                "Not saved: {key} was changed {} after this page read it. It now shows that change ({value}); make yours again if you still want it.",
                match by.as_deref() {
                    Some("editor") => "in another window".to_owned(),
                    Some("gateway") => "by the Gateway Service".to_owned(),
                    Some(b) => format!("by the {b}"),
                    None => "elsewhere".to_owned(),
                }
            ),
            Refusal::BadRequest(m) => format!("Not saved: {m}."),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    list: u32,
    rev: u64,
    settings: BTreeMap<String, Value>,
}

pub struct Settings {
    file: PathBuf,
    pub list: List,
    values: BTreeMap<String, Value>,
    rev: u64,
    /// The rev at start: a key with no change recorded since may have changed at any rev up to it.
    loaded_rev: u64,
    changed: HashMap<String, (u64, Writer, String)>,
    app: AppSettings,
    events: tokio::sync::broadcast::Sender<SettingEvent>,
}

impl Settings {
    /// The settings in a state folder (moved over first when it holds the files of before).
    pub fn load(dir: &Path) -> Self {
        if let Some(line) = move_over(dir) {
            eprintln!("{line}");
        }
        let file = dir.join("settings.json");
        let f: File = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let list = List::shipped();
        // A key the list does not know (a newer list's) is kept in the file and ignored.
        let mut s = Self { file, list, values: f.settings, rev: f.rev, loaded_rev: f.rev, changed: HashMap::new(), app: AppSettings::default(), events: tokio::sync::broadcast::channel(256).0 };
        s.app = s.build_app(&s.values).unwrap_or_default();
        s
    }

    /// The app-wide settings, as the Editor and the Gateway Service read them.
    pub fn get(&self) -> AppSettings {
        self.app.clone()
    }

    /// Server names allowed to auto-load from a workspace's `.mcp.json` (`harness-phase1-permissions`).
    /// Always includes `"dt"` by default; additional names may be listed in `settings.json` under
    /// `"mcp.trusted_servers"` (`["name", ...]`) or env `PIONEER_CHAT_TRUSTED_MCP_SERVERS` (comma-separated).
    pub fn trusted_mcp_servers(&self) -> Vec<String> {
        let mut out = vec!["dt".to_owned()];
        if let Some(arr) = self.values.get("mcp.trusted_servers").and_then(|v| v.as_array()) {
            for s in arr.iter().filter_map(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                if !out.iter().any(|x| x == s) {
                    out.push(s.to_owned());
                }
            }
        }
        if let Ok(raw) = std::env::var("PIONEER_CHAT_TRUSTED_MCP_SERVERS") {
            for s in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if !out.iter().any(|x| x == s) {
                    out.push(s.to_owned());
                }
            }
        }
        out
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<SettingEvent> {
        self.events.subscribe()
    }

    fn entry_of(&self, spec: &Spec, key: &str) -> Entry {
        let default = spec.default_value();
        match self.values.get(key) {
            Some(v) => Entry { value: v.clone(), default, set: true },
            None => Entry { value: default.clone(), default, set: false },
        }
    }

    /// Validate `prototype.<flag>` keys strictly against `FlagTier::Prototype` entries only.
    /// Graduated flags and unknown names are refused so prototype toggles can never flip core flags.
    fn validate_prototype_key(&self, key: &str) -> Result<(), Refusal> {
        if let Some(flag) = key.strip_prefix("prototype.")
            && !wire::devflags::is_prototype(flag)
        {
            return Err(Refusal::NoSetting { key: key.into(), list: self.list.version });
        }
        Ok(())
    }

    /// One setting; a key not in the list (or a non-prototype `prototype.*` key): `NoSetting`.
    pub fn entry(&self, key: &str) -> Result<Entry, Refusal> {
        self.validate_prototype_key(key)?;
        let spec = self.list.spec(key).ok_or_else(|| Refusal::NoSetting { key: key.into(), list: self.list.version })?;
        Ok(self.entry_of(spec, key))
    }

    /// Persisted `prototype.<flag>` boolean overrides stored in `settings.json`.
    pub fn prototype_overrides(&self) -> Vec<(String, bool)> {
        self.values
            .iter()
            .filter_map(|(k, v)| {
                let flag = k.strip_prefix("prototype.")?;
                if !wire::devflags::is_prototype(flag) {
                    return None;
                }
                Some((flag.to_owned(), v.as_bool()?))
            })
            .collect()
    }

    /// Every setting: the list's plain keys, and each pattern's keys that are set (an agent's four
    /// together once one is).
    pub fn all(&self) -> BTreeMap<String, Entry> {
        let mut out = BTreeMap::new();
        for spec in &self.list.specs {
            if spec.pattern().is_none() {
                out.insert(spec.key.clone(), self.entry_of(spec, &spec.key));
            }
        }
        for key in self.values.keys() {
            let Some(spec) = self.list.spec(key) else { continue };
            if spec.pattern().is_none() {
                continue;
            }
            if let Some(flag) = key.strip_prefix("prototype.")
                && !wire::devflags::is_prototype(flag)
            {
                continue;
            }
            if let Some(rest) = key.strip_prefix("agents.")
                && let Some((id, _)) = rest.rsplit_once('.')
            {
                for f in ["on", "start_mode", "model", "effort"] {
                    let k = format!("agents.{id}.{f}");
                    if let Some(s) = self.list.spec(&k) {
                        out.insert(k.clone(), self.entry_of(s, &k));
                    }
                }
                // Its folder and its terms seen only once set, so the answer is as before for everyone else.
                if key.ends_with(".folder") || key.ends_with(".terms_seen") {
                    out.insert(key.clone(), self.entry_of(spec, key));
                }
            } else {
                out.insert(key.clone(), self.entry_of(spec, key));
            }
        }
        out
    }

    /// `GET /settings`'s answer.
    pub fn answer(&self) -> Value {
        json!({ "list": self.list.version, "rev": self.rev, "settings": self.all() })
    }

    /// Write settings, all or none: each checked against the list, against the others' writes since
    /// `base_rev` (a writer's own are never stale to it), and as a whole (a key at least another).
    /// `None` puts a key back to its default. Each change counts one on `rev`. Answers the new rev.
    pub fn write(&mut self, changes: &[(String, Option<Value>)], by: &str, base_rev: Option<u64>, writer: Writer) -> Result<u64, Refusal> {
        if !WRITERS.contains(&by) {
            return Err(Refusal::BadRequest(format!("by is {by:?}; it must be one of {}", WRITERS.join(", "))));
        }
        let mut next = self.values.clone();
        let mut applied_keys: Vec<String> = Vec::with_capacity(changes.len());
        for (key, value) in changes {
            self.validate_prototype_key(key)?;
            let spec = self.list.spec(key).ok_or_else(|| Refusal::NoSetting { key: key.clone(), list: self.list.version })?;
            let normalized = if let Some(v) = value {
                check_value(spec, key, v)?;
                if key == "chat.favorite_folders" {
                    Some(normalize_and_check_favorite_folders(key, v, &crate::agent::home().home)?)
                } else {
                    Some(v.clone())
                }
            } else {
                None
            };
            if let Some(base) = base_rev {
                let (at, who, name) = self.changed.get(key).cloned().unwrap_or((self.loaded_rev, Writer::Host, String::new()));
                let own = matches!(writer, Writer::Page(_)) && who == writer;
                if at > base && !own {
                    let e = self.entry_of(spec, key);
                    return Err(Refusal::Stale { key: key.clone(), value: e.value, rev: self.rev, by: (!name.is_empty()).then_some(name) });
                }
            }
            match normalized {
                Some(v) => {
                    if let Some(flag) = key.strip_prefix("prototype.")
                        && v.as_bool() == Some(true)
                    {
                        for conflict in wire::devflags::conflicts_of(flag) {
                            let ck = format!("prototype.{conflict}");
                            if next.get(&ck).and_then(Value::as_bool) == Some(true) {
                                next.insert(ck.clone(), Value::Bool(false));
                                if !applied_keys.contains(&ck) {
                                    applied_keys.push(ck);
                                }
                            }
                        }
                    }
                    next.insert(key.clone(), v);
                }
                None => {
                    next.remove(key);
                }
            };
            if !applied_keys.contains(key) {
                applied_keys.push(key.clone());
            }
        }
        // Keys that must be at least another's, on the settings as they would be.
        for spec in self.list.specs.iter().filter(|s| s.at_least.is_some()) {
            let other = spec.at_least.as_deref().unwrap_or_default();
            if !changes.iter().any(|(k, _)| k == &spec.key || k == other) {
                continue;
            }
            let get = |k: &str| next.get(k).cloned().or_else(|| self.list.spec(k).map(|s| s.default_value())).and_then(|v| v.as_f64());
            if let (Some(this), Some(that)) = (get(&spec.key), get(other))
                && this < that
            {
                return Err(Refusal::BadValue { key: spec.key.clone(), message: format!("{} is {this}; it must be at least {other} ({that})", spec.key) });
            }
        }
        let app = self.build_app(&next).map_err(|m| Refusal::BadValue { key: changes.first().map(|c| c.0.clone()).unwrap_or_default(), message: m })?;
        self.values = next;
        self.app = app;
        for key in &applied_keys {
            self.rev += 1;
            self.changed.insert(key.clone(), (self.rev, writer, by.to_owned()));
            let e = self.entry(key).expect("checked above");
            let _ = self.events.send(SettingEvent { key: key.clone(), value: e.value, set: e.set, rev: self.rev, by: by.to_owned() });
        }
        self.save();
        Ok(self.rev)
    }

    fn save(&self) {
        let f = File { list: self.list.version, rev: self.rev, settings: self.values.clone() };
        write_atomic(&self.file, &(serde_json::to_string_pretty(&f).unwrap_or_default() + "\n"));
    }

    /// The app-wide settings from a set of values (defaults under them); refused when they do not make one.
    fn build_app(&self, values: &BTreeMap<String, Value>) -> Result<AppSettings, String> {
        let mut doc = serde_json::to_value(AppSettings::default()).unwrap_or_default();
        for (key, v) in values {
            let Some(path) = wire::app_setting_path(key) else { continue };
            if self.list.spec(key).is_none() {
                continue;
            }
            let mut at = &mut doc;
            for (i, p) in path.iter().enumerate() {
                let Value::Object(m) = at else { break };
                if i + 1 == path.len() {
                    m.insert(p.clone(), v.clone());
                    break;
                }
                at = m.entry(p.clone()).or_insert_with(|| if path[0] == "agents" && i == 1 { serde_json::to_value(wire::AgentDefaults::default()).unwrap_or_default() } else { json!({}) });
            }
        }
        serde_json::from_value(doc).map_err(|e| format!("the settings would not read: {e}"))
    }

    // ---- Folders: `folders.<path>`, the nearest folder winning ----

    /// Each folder's own settings, as folder settings (path only; the list adds names).
    pub fn folder_overrides(&self) -> Vec<FolderSettings> {
        self.values
            .iter()
            .filter_map(|(k, v)| {
                let path = k.strip_prefix("folders.")?;
                let prefs: FolderPrefs = serde_json::from_value(v.clone()).ok()?;
                let mut f = FolderSettings { path: path.into(), display: path.into(), ..Default::default() };
                prefs.onto(&mut f);
                Some(f)
            })
            .collect()
    }

    pub fn folder(&self, path: &str) -> FolderPrefs {
        self.values.get(&format!("folders.{path}")).and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default()
    }

    /// Change one folder's own settings (the Editor's folder changes: one key, read and written here at once).
    pub fn update_folder(&mut self, path: &str, writer: Writer, f: impl FnOnce(&mut FolderPrefs)) -> Result<u64, Refusal> {
        let mut p = self.folder(path);
        f(&mut p);
        let value = (!p.is_empty()).then(|| serde_json::to_value(&p).unwrap_or_default());
        let by = if writer == Writer::Host { "gateway" } else { "editor" };
        self.write(&[(format!("folders.{path}"), value)], by, None, writer)
    }

    /// The kept rule that answers this call, if any. A reject wins over an allow. The nearest folder
    /// wins: this folder's own rule for the call, else the nearest folder's it is in.
    pub fn matching(&self, folder: &str, agent: &AgentId, scope: &Scope) -> Option<Rule> {
        let all = self.folder_overrides();
        wire::nearest_setting(&all, folder, |f| {
            let rules: Vec<&Rule> = f.rules.iter().filter(|r| &r.agent == agent && &r.scope == scope).collect();
            rules.iter().find(|r| r.decision == Decision::Reject).or(rules.first()).map(|r| (*r).clone())
        })
        .map(|(r, _)| r)
    }

    /// The mode an agent's new chats start in here: this folder's, else the nearest folder's it is in.
    pub fn start_mode(&self, folder: &str, agent: &AgentId) -> Option<String> {
        let all = self.folder_overrides();
        wire::nearest_setting(&all, folder, |f| f.start_modes.iter().find(|(a, _)| a == agent).map(|(_, m)| m.clone())).map(|(m, _)| m)
    }

    /// A folder's check-in thresholds (minutes): the nearest folder's that sets them, else the app-wide ones.
    pub fn checkin(&self, path: &str) -> (u32, u32) {
        let app = (self.app.chat.checkin_amber, self.app.chat.checkin_red);
        let all = self.folder_overrides();
        wire::nearest_setting(&all, path, |f| f.checkin_amber_min.map(|a| (a, f.checkin_red_min.unwrap_or(app.1)))).map(|(v, _)| v).unwrap_or(app)
    }

    /// Keep an "always" answer; an earlier rule for the same scope is replaced.
    pub fn add_rule(&mut self, folder: &str, agent: &AgentId, decision: Decision, scope: Scope, writer: Writer) -> Rule {
        let next = self.folder_overrides().iter().flat_map(|f| &f.rules).filter_map(|r| r.id.strip_prefix("rule-")?.parse::<u64>().ok()).max().unwrap_or(0) + 1;
        let rule = Rule { id: format!("rule-{next}"), agent: agent.clone(), decision, scope, created_at: crate::now_rfc3339() };
        let r = rule.clone();
        let _ = self.update_folder(folder, writer, move |p| {
            p.rules.retain(|x| !(x.agent == r.agent && x.scope == r.scope));
            p.rules.push(r);
        });
        rule
    }

    pub fn revoke(&mut self, rule_id: &str, writer: Writer) -> bool {
        let Some(path) = self.folder_overrides().into_iter().find(|f| f.rules.iter().any(|r| r.id == rule_id)).map(|f| f.path) else { return false };
        self.update_folder(&path, writer, |p| p.rules.retain(|r| r.id != rule_id)).is_ok()
    }

    /// The mode an agent's new chats start in here; an empty mode clears it (back to app-wide).
    pub fn set_start_mode(&mut self, folder: &str, agent: &AgentId, mode: String, writer: Writer) {
        let _ = self.update_folder(folder, writer, |p| {
            p.start_modes.remove(&agent.0);
            if !mode.is_empty() {
                p.start_modes.insert(agent.0.clone(), mode);
            }
        });
    }

    /// A folder's own check-in thresholds; 0 and 0 clear them (back to the app-wide ones).
    pub fn set_checkin(&mut self, folder: &str, amber_min: u32, red_min: u32, writer: Writer) {
        let _ = self.update_folder(folder, writer, |p| {
            if amber_min == 0 && red_min == 0 {
                p.checkin_amber = None;
                p.checkin_red = None;
            } else {
                p.checkin_amber = Some(amber_min.max(1));
                p.checkin_red = Some(red_min.max(amber_min.max(1)));
            }
        });
    }

    /// This folder's own folding; `None` takes the app-wide value.
    pub fn set_folding(&mut self, folder: &str, subagents: Option<WhenDone>, tools: Option<WhenDone>, writer: Writer) {
        let _ = self.update_folder(folder, writer, |p| {
            p.fold_subagents = subagents;
            p.fold_tools = tools;
        });
    }
}

/// Settings that change approvals or what runs: only the Editor's own socket may change them; a call
/// over HTTP is refused with this plain reason (security review). For `folders.<path>` only a change
/// of its kept rules or agents' rules counts; its folding, check-in and start modes may be written.
pub fn editor_only(s: &Settings, key: &str, value: Option<&Value>) -> Option<String> {
    let says = |what: &str| Some(format!("{key} {what}; change it in the Editor"));
    if key == "models.dictation" {
        return says("chooses where your speech is sent");
    }
    if crate::agent::AGENTS.iter().filter_map(|d| d.checkout).any(|c| key.starts_with(c.settings)) {
        return says("chooses the model service an agent runs on");
    }
    if let Some(path) = key.strip_prefix("folders.") {
        let now = s.folder(path);
        let next: FolderPrefs = match value {
            None => FolderPrefs::default(),
            Some(v) => serde_json::from_value(v.clone()).unwrap_or_default(),
        };
        if next.rules != now.rules || next.agent_rules != now.agent_rules {
            return says("holds the folder's kept approvals, and these may not be changed here");
        }
    }
    None
}

fn shown(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

/// A key's name in the secrets: empty (no key) or `MODEL_KEY_<NAME>` (upper case letters, digits, `_`).
/// Restricting to `MODEL_KEY_*` prevents arbitrary env vars (such as `S3_*` or `AWS_SECRET_*`) from
/// being exfiltrated as bearer tokens.
fn key_name_ok(n: &str) -> bool {
    n.is_empty()
        || (n.starts_with("MODEL_KEY_")
            && n.len() > "MODEL_KEY_".len()
            && n.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'))
}

fn http_ok(u: &str) -> bool {
    u.strip_prefix("http://").or_else(|| u.strip_prefix("https://")).is_some_and(|rest| !rest.is_empty())
}

/// A value against its key's type, range and choices.
fn check_value(spec: &Spec, key: &str, v: &Value) -> Result<(), Refusal> {
    let bad = |message: String| Err(Refusal::BadValue { key: key.into(), message });
    if v.is_null() {
        return if spec.nullable { Ok(()) } else { bad(format!("{key} may not be null")) };
    }
    match spec.kind.as_str() {
        "number" => {
            let Some(n) = v.as_f64() else { return bad(format!("{key} is {}; it must be a number", shown(v))) };
            if let (Some(lo), Some(hi)) = (spec.min, spec.max)
                && (n < lo || n > hi)
            {
                return bad(format!("{key} is {}; it must be between {lo} and {hi}", shown(v)));
            }
            if let (Some(lo), None) = (spec.min, spec.max)
                && n < lo
            {
                return bad(format!("{key} is {}; it must be at least {lo}", shown(v)));
            }
            if let Some(step) = spec.step {
                let k = (n - spec.min.unwrap_or(0.0)) / step;
                if (k - k.round()).abs() > 1e-6 {
                    return bad(format!("{key} is {}; it goes in steps of {step}", shown(v)));
                }
            }
            Ok(())
        }
        "integer" => {
            let Some(n) = v.as_i64() else { return bad(format!("{key} is {}; it must be a whole number", shown(v))) };
            if let Some(lo) = spec.min
                && (n as f64) < lo
            {
                return bad(format!("{key} is {n}; it must be at least {lo}"));
            }
            if let Some(hi) = spec.max
                && (n as f64) > hi
            {
                return bad(format!("{key} is {n}; it must be at most {hi}"));
            }
            if n > u32::MAX as i64 {
                return bad(format!("{key} is {n}; it is too large"));
            }
            Ok(())
        }
        "bool" => {
            if v.is_boolean() {
                Ok(())
            } else {
                bad(format!("{key} is {}; it must be true or false", shown(v)))
            }
        }
        "choice" => match v.as_str() {
            Some(s) if spec.choices.iter().any(|c| c == s) => Ok(()),
            _ => bad(format!("{key} is {}; it must be one of {}", shown(v), spec.choices.join(", "))),
        },
        "list" => match v.as_array() {
            Some(a) if a.iter().all(|x| x.is_string()) => {
                if key == "chat.favorite_folders" {
                    normalize_and_check_favorite_folders(key, v, &crate::agent::home().home).map(|_| ())
                } else {
                    Ok(())
                }
            }
            _ => bad(format!("{key} is {}; it must be a list of text", shown(v))),
        },
        "words" => match serde_json::from_value::<Vec<wire::safeshare::ShareWord>>(v.clone()) {
            Ok(w) if w.iter().all(|x| !x.word.trim().is_empty()) => Ok(()),
            Ok(_) => bad(format!("{key}: every entry needs a word")),
            Err(_) => bad(format!("{key} is {}; it must be a list of {{ word, shows_as }}", shown(v))),
        },
        "text" => {
            if v.is_string() {
                Ok(())
            } else {
                bad(format!("{key} is {}; it must be text or null", shown(v)))
            }
        }
        "folder" => {
            let path = key.strip_prefix("folders.").unwrap_or_default();
            if !path.starts_with('/') {
                return bad(format!("{key}: a folder's key needs an absolute path, not {path:?}"));
            }
            let p: FolderPrefs = match serde_json::from_value(v.clone()) {
                Ok(p) => p,
                Err(e) => return bad(format!("{key} is not a folder's settings: {e}")),
            };
            match (p.checkin_amber, p.checkin_red) {
                (Some(0), _) | (_, Some(0)) => bad(format!("{key}: its check-in minutes must be at least 1")),
                (Some(a), Some(r)) if r < a => bad(format!("{key}: its checkin_red ({r}) must be at least its checkin_amber ({a})")),
                _ => Ok(()),
            }
        }
        "speech" => match serde_json::from_value::<wire::SpeechTo>(v.clone()) {
            Ok(wire::SpeechTo::Service { url, .. }) if !http_ok(&url) => bad(format!("{key}'s url is {url:?}; it must start with http:// or https://")),
            Ok(wire::SpeechTo::Service { key_env, .. }) if !key_name_ok(&key_env) => {
                bad(format!("{key}'s key_env is {key_env:?}; a key's name must be empty or MODEL_KEY_<NAME> (upper case letters, digits and _)"))
            }
            Ok(_) => Ok(()),
            Err(e) => bad(format!("{key} is not a dictation choice: {e}")),
        },
        "hotkey" => match serde_json::from_value::<wire::DictationHotkey>(v.clone()) {
            Ok(hk) => match hk.validate() {
                Ok(()) => Ok(()),
                Err(msg) => bad(format!("{key}: {msg}")),
            },
            Err(e) => bad(format!("{key} is not a push-to-talk shortcut: {e}")),
        },
        "model_service" => {
            let o = v.as_object();
            let field = |n: &str| o.and_then(|o| o.get(n)).and_then(|x| x.as_str());
            match (field("protocol"), field("url"), field("model"), field("key_env")) {
                (Some(_), Some(url), Some(_), Some(k)) if o.is_some_and(|o| o.len() == 4) => {
                    if !http_ok(url) {
                        bad(format!("{key}'s url is {url:?}; it must start with http:// or https://"))
                    } else if !key_name_ok(k) {
                        bad(format!("{key}'s key_env is {k:?}; a key's name must be empty or MODEL_KEY_<NAME> (upper case letters, digits and _)"))
                    } else {
                        Ok(())
                    }
                }
                _ => bad(format!("{key} is {}; a model service is {{ protocol, url, model, key_env }}, all text", shown(v))),
            }
        }
        other => bad(format!("{key} has a type this Gateway Service does not know ({other})")),
    }
}

/// Maximum number of pinned favorite folders.
pub const MAX_FAVORITE_FOLDERS: usize = 50;

/// Validate, normalize trailing slashes, deduplicate, and enforce the single-source-of-truth
/// secret-root & root/home boundary on `chat.favorite_folders` (Lock-In #2).
fn normalize_and_check_favorite_folders(key: &str, v: &Value, home: &Path) -> Result<Value, Refusal> {
    let bad = |m: String| Err(Refusal::BadValue { key: key.to_owned(), message: m });
    let Some(arr) = v.as_array() else {
        return bad(format!("{key} must be a list of folder paths"));
    };
    if arr.len() > MAX_FAVORITE_FOLDERS {
        return bad(format!("{key} has {} entries; at most {MAX_FAVORITE_FOLDERS} are allowed", arr.len()));
    }
    let mut out: Vec<String> = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(raw) = item.as_str() else {
            return bad(format!("{key} entries must be text"));
        };
        if raw.contains('\0') {
            return bad(format!("{key} entry contains a NUL byte"));
        }
        let trimmed = raw.trim();
        if !trimmed.starts_with('/') {
            return bad(format!("{key} entry {trimmed:?} must be an absolute path"));
        }
        let norm = if trimmed == "/" {
            "/".to_owned()
        } else {
            let s = trimmed.trim_end_matches('/');
            if s.is_empty() { "/".to_owned() } else { s.to_owned() }
        };
        let resolved = crate::sandbox::model::resolve_path_strict(Path::new(&norm));
        if let Some(reason) = crate::sandbox::model::is_kernel_excluded_secret_root(&resolved, home) {
            return bad(format!("{key} cannot pin protected folder {norm:?} ({reason})"));
        }
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    Ok(Value::Array(out.into_iter().map(Value::String).collect()))
}

fn write_atomic(file: &Path, text: &str) {
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = file.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(tmp, file);
    }
}

/// The file is already the list's keys.
fn is_list_file(text: &str) -> bool {
    serde_json::from_str::<Value>(text).ok().and_then(|v| v.get("list").and_then(|l| l.as_u64())).is_some()
}

/// The move-over (once): the settings of before under the list's keys. A value at its default comes
/// over unset; dictation's choice always comes over once recorded (it marks the carry-over as done).
/// Both old files are kept beside the new one (`*.before-list`); `folders.json` keeps the folder list.
/// One setting's value as the state folder's settings file holds it, if set (read before the Gateway
/// Service's settings are loaded: the agents are found first).
pub fn read_value(dir: &Path, key: &str) -> Option<Value> {
    let f: File = serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).ok()?).ok()?;
    f.settings.get(key).cloned().filter(|v| !v.is_null())
}

pub fn move_over(dir: &Path) -> Option<String> {
    let sfile = dir.join("settings.json");
    let ffile = dir.join("folders.json");
    let stext = std::fs::read_to_string(&sfile).ok();
    if stext.as_deref().is_some_and(is_list_file) {
        return None;
    }
    let ftext = std::fs::read_to_string(&ffile).ok();
    let list = List::shipped();
    let old: AppSettings = stext.as_deref().and_then(|t| serde_json::from_str(t).ok()).unwrap_or_default();
    let mut values = BTreeMap::new();
    for (key, v) in wire::app_setting_values(&old) {
        let Some(spec) = list.spec(&key) else { continue };
        if key == "models.dictation" || spec.default_value() != v {
            values.insert(key, v);
        }
    }
    let mut folders: Folders = ftext.as_deref().and_then(|t| serde_json::from_str(t).ok()).unwrap_or_default();
    let mut moved_folders = 0;
    for f in &mut folders.folders {
        let p = FolderPrefs::of(f);
        if !p.is_empty() && f.path.starts_with('/') {
            values.insert(format!("folders.{}", f.path), serde_json::to_value(&p).unwrap_or_default());
            moved_folders += 1;
        }
        *f = bare(f);
    }
    if let Some(t) = &stext {
        let _ = std::fs::write(dir.join("settings.json.before-list"), t);
    }
    if let Some(t) = &ftext {
        let _ = std::fs::write(dir.join("folders.json.before-list"), t);
    }
    let n = values.len() as u64;
    let f = File { list: list.version, rev: n, settings: values };
    write_atomic(&sfile, &(serde_json::to_string_pretty(&f).unwrap_or_default() + "\n"));
    if ftext.is_some() {
        folders.machine_rules.clear();
        write_atomic(&ffile, &serde_json::to_string_pretty(&folders).unwrap_or_default());
    }
    (stext.is_some() || ftext.is_some()).then(|| {
        format!("settings: moved {n} values ({moved_folders} folders' own) from settings.json and folders.json under the settings list's keys; the old files are kept as *.before-list")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pioneer-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_lists_defaults_are_the_apps_and_every_app_setting_is_in_the_list() {
        let list = List::shipped();
        assert_eq!(list.version, 1);
        let app = wire::app_setting_values(&AppSettings { dictation: Some(wire::SpeechTo::Nothing), ..Default::default() });
        for (k, v) in &app {
            let spec = list.spec(k).unwrap_or_else(|| panic!("{k} is not in settings-list.toml"));
            assert_eq!(&spec.default_value(), v, "{k}'s default");
        }
        let agent = wire::app_setting_values(&AppSettings { agents: [("codex".to_owned(), wire::AgentDefaults::default())].into(), ..Default::default() });
        for (k, v) in agent.iter().filter(|(k, _)| k.starts_with("agents.")) {
            assert_eq!(&list.spec(k).unwrap().default_value(), v, "{k}'s default");
        }
        for k in ["folders./a/b.c", "harness.agents.builder", "agents.harness/agent1.on"] {
            assert!(list.spec(k).is_some(), "{k}");
        }
        for k in ["agents..on", "folders.", "appearance.nope", "agents.codex.colour"] {
            assert!(list.spec(k).is_none(), "{k}");
        }
    }

    /// Idle shutdown: on, 30 minutes on a fresh install; any fraction of a minute from 0.05 up is
    /// taken (the checks use seconds); below it, or not a number, is refused.
    #[test]
    fn idle_shutdown_defaults_to_30_minutes_and_takes_fractions() {
        let d = dir("idle");
        let mut s = Settings::load(&d);
        assert!(s.get().chat.idle_shutdown);
        assert_eq!(s.get().chat.idle_minutes, 30.0);
        assert!(matches!(s.write(&[("chat.idle_minutes".into(), Some(json!(0.01)))], "menu", Some(s.rev()), Writer::Call), Err(Refusal::BadValue { .. })));
        assert!(matches!(s.write(&[("chat.idle_minutes".into(), Some(json!("ten")))], "menu", Some(s.rev()), Writer::Call), Err(Refusal::BadValue { .. })));
        assert!(s.write(&[("chat.idle_minutes".into(), Some(json!(0.1)))], "menu", Some(s.rev()), Writer::Call).is_ok());
        assert_eq!(s.get().chat.idle_minutes, 0.1);
        assert!(s.write(&[("chat.idle_minutes".into(), Some(json!(240)))], "menu", Some(s.rev()), Writer::Call).is_ok());
        assert_eq!(s.get().chat.idle_minutes, 240.0);
        assert!(s.write(&[("chat.idle_shutdown".into(), Some(json!(false)))], "menu", Some(s.rev()), Writer::Call).is_ok());
        assert!(!Settings::load(&d).get().chat.idle_shutdown);
    }

    #[test]
    fn a_write_is_checked_counted_and_kept_and_a_stale_one_refused() {
        let d = dir("write");
        let mut s = Settings::load(&d);
        let r0 = s.rev();
        assert_eq!(s.entry("appearance.ui_px").unwrap(), Entry { value: json!(13.0), default: json!(13.0), set: false });
        assert!(matches!(s.write(&[("appearance.ui_px".into(), Some(json!(9)))], "menu", Some(r0), Writer::Call), Err(Refusal::BadValue { .. })));
        assert!(matches!(s.write(&[("chat.checkin_red".into(), Some(json!(30)))], "menu", Some(r0), Writer::Call), Err(Refusal::BadValue { .. })));
        assert!(matches!(s.write(&[("nope.x".into(), Some(json!(1)))], "menu", Some(r0), Writer::Call), Err(Refusal::NoSetting { .. })));
        assert_eq!(s.rev(), r0);
        let mut ev = s.subscribe();
        assert_eq!(s.write(&[("appearance.chat_px".into(), Some(json!(15.0)))], "menu", Some(r0), Writer::Call), Ok(r0 + 1));
        assert_eq!(ev.try_recv().unwrap(), SettingEvent { key: "appearance.chat_px".into(), value: json!(15.0), set: true, rev: r0 + 1, by: "menu".into() });
        assert_eq!(s.get().appearance.chat_px, 15.0);
        // Stale for another writer; a page's own writes never stale to it; another key is fine.
        assert!(matches!(s.write(&[("appearance.chat_px".into(), Some(json!(16.0)))], "menu", Some(r0), Writer::Call), Err(Refusal::Stale { .. })));
        assert_eq!(s.write(&[("appearance.chat_px".into(), Some(json!(16.0)))], "editor", Some(r0 + 1), Writer::Page(1)), Ok(r0 + 2));
        assert_eq!(s.write(&[("appearance.chat_px".into(), Some(json!(16.5)))], "editor", Some(r0 + 1), Writer::Page(1)), Ok(r0 + 3));
        assert!(matches!(s.write(&[("appearance.chat_px".into(), Some(json!(17.0)))], "editor", Some(r0 + 1), Writer::Page(2)), Err(Refusal::Stale { .. })));
        assert_eq!(s.write(&[("appearance.code_px".into(), Some(json!(12.0)))], "menu", Some(r0), Writer::Call), Ok(r0 + 4));
        assert_eq!(s.write(&[("appearance.code_px".into(), None)], "menu", Some(r0 + 4), Writer::Call), Ok(r0 + 5));
        assert!(!s.entry("appearance.code_px").unwrap().set);
        // A restart keeps values and rev; a write behind the rev it started at is stale (it may have missed one).
        let mut s = Settings::load(&d);
        assert_eq!((s.rev(), s.get().appearance.chat_px), (r0 + 5, 16.5));
        assert!(matches!(s.write(&[("appearance.ui_px".into(), Some(json!(14.0)))], "menu", Some(r0 + 4), Writer::Call), Err(Refusal::Stale { .. })));
        assert_eq!(s.write(&[("appearance.ui_px".into(), Some(json!(14.0)))], "menu", Some(r0 + 5), Writer::Call), Ok(r0 + 6));
        // The colour scheme (stage 1): the menu's write is taken; a scheme not on the list is refused.
        assert_eq!(s.entry("appearance.colours").unwrap(), Entry { value: json!("tokyo-night"), default: json!("tokyo-night"), set: false });
        assert!(matches!(s.write(&[("appearance.colours".into(), Some(json!("solarized")))], "menu", Some(r0 + 6), Writer::Call), Err(Refusal::BadValue { .. })));
        assert_eq!(s.write(&[("appearance.colours".into(), Some(json!("noctis")))], "menu", Some(r0 + 6), Writer::Call), Ok(r0 + 7));
        assert_eq!(s.get().appearance.colours, wire::Colours::Noctis);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_folders_settings_reach_the_folders_inside_it_and_the_nearest_wins() {
        let d = dir("nearest");
        let mut s = Settings::load(&d);
        let agent = AgentId("claude".into());
        s.set_start_mode("/a", &agent, "plan".into(), Writer::Host);
        s.set_checkin("/a", 7, 9, Writer::Host);
        let scope = Scope::Tool { name: "Bash".into() };
        s.add_rule("/a", &agent, Decision::Allow, scope.clone(), Writer::Host);
        assert_eq!(s.start_mode("/a/b/c", &agent).as_deref(), Some("plan"));
        assert_eq!(s.checkin("/a/b"), (7, 9));
        assert_eq!(s.matching("/a/b", &agent, &scope).map(|r| r.decision), Some(Decision::Allow));
        s.set_start_mode("/a/b", &agent, "auto".into(), Writer::Host);
        s.set_checkin("/a/b", 3, 4, Writer::Host);
        let r = s.add_rule("/a/b", &agent, Decision::Reject, scope.clone(), Writer::Host);
        assert_eq!(r.id, "rule-2");
        assert_eq!(s.start_mode("/a/b/c", &agent).as_deref(), Some("auto"));
        assert_eq!(s.checkin("/a/b/c"), (3, 4));
        assert_eq!(s.matching("/a/b/c", &agent, &scope).map(|r| r.decision), Some(Decision::Reject));
        assert_eq!(s.matching("/a", &agent, &scope).map(|r| r.decision), Some(Decision::Allow));
        assert_eq!(s.start_mode("/ab", &agent), None);
        assert_eq!(s.checkin("/ab"), (60, 240));
        assert!(s.revoke("rule-2", Writer::Host));
        assert_eq!(s.matching("/a/b/c", &agent, &scope).map(|r| r.decision), Some(Decision::Allow));
        // Cleared, a folder's key goes back to its default (unset).
        s.set_start_mode("/a/b", &agent, String::new(), Writer::Host);
        s.set_checkin("/a/b", 0, 0, Writer::Host);
        assert!(!s.entry("folders./a/b").unwrap().set);
        let _ = std::fs::remove_dir_all(d);
    }

    /// Panel Top Session Title: kept by the Gateway like Density, on unless switched off, a
    /// true or false only, and kept across a start.
    #[test]
    fn panel_top_session_title_is_kept_on_by_default_and_off_once_switched() {
        let d = dir("paneltitle");
        let mut s = Settings::load(&d);
        assert_eq!(s.entry("appearance.panel_top_title").unwrap(), Entry { value: json!(true), default: json!(true), set: false });
        assert!(s.get().appearance.panel_top_title);
        let r0 = s.rev();
        assert!(matches!(s.write(&[("appearance.panel_top_title".into(), Some(json!("off")))], "menu", Some(r0), Writer::Call), Err(Refusal::BadValue { .. })));
        assert_eq!(s.write(&[("appearance.panel_top_title".into(), Some(json!(false)))], "editor", Some(r0), Writer::Page(1)), Ok(r0 + 1));
        assert!(!s.get().appearance.panel_top_title);
        let again = Settings::load(&d);
        assert!(!again.get().appearance.panel_top_title && again.entry("appearance.panel_top_title").unwrap().set);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn approvals_and_what_runs_are_the_editors_only() {
        let d = dir("editor-only");
        let mut s = Settings::load(&d);
        assert!(editor_only(&s, "models.dictation", Some(&json!({ "kind": "nothing" }))).is_some_and(|m| m.contains("Editor")));
        assert!(editor_only(&s, "harness.agents.builder", None).is_some());
        assert!(editor_only(&s, "appearance.ui_px", Some(&json!(14))).is_none());
        // A folder: its folding and start modes may be written; its kept rules may not, nor dropped.
        assert!(editor_only(&s, "folders./a", Some(&json!({ "start_modes": { "codex": "agent" } }))).is_none());
        let rule = json!({ "id": "rule-1", "agent": "codex", "decision": "allow", "scope": { "kind": "edits" }, "created_at": "x" });
        assert!(editor_only(&s, "folders./a", Some(&json!({ "rules": [rule] }))).is_some());
        s.add_rule("/a", &AgentId("codex".into()), Decision::Allow, Scope::Edits, Writer::Host);
        assert!(editor_only(&s, "folders./a", None).is_some());
        let mut keep = s.folder("/a");
        keep.fold_tools = Some(WhenDone::Fold);
        assert!(editor_only(&s, "folders./a", Some(&serde_json::to_value(&keep).unwrap())).is_none());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn the_move_over_brings_every_value_under_the_lists_keys_once() {
        let d = dir("move");
        let old = r#"{"appearance":{"ui_px":13.0,"chat_px":15.0,"code_px":14.0,"density":"comfortable","reply_width":"120"},
            "agents":{"claude":{"on":true,"start_mode":"auto","model":null,"effort":null}},
            "chat":{"checkin_amber":60,"checkin_red":240,"own_tab":["github.com","example.org"],"pages_outside":"named","pages_allowed":[]},
            "dictation":{"kind":"local","folder":"/m"}}"#;
        let folders = r#"{"folders":[{"path":"/p","display":"~/p","rules":[],"agent_rules":[],"start_modes":[["codex","agent"]],"checkin_amber_min":null,"checkin_red_min":null,"listed":true,"listed_since":"2026-11-01T00:00:00Z","fold_subagents":"fold"},
            {"path":"/q","display":"~/q","rules":[],"agent_rules":[],"start_modes":[],"listed":null}]}"#;
        std::fs::write(d.join("settings.json"), old).unwrap();
        std::fs::write(d.join("folders.json"), folders).unwrap();
        let before: AppSettings = serde_json::from_str(old).unwrap();
        let s = Settings::load(&d);
        assert_eq!(s.get(), before);
        assert_eq!(s.entry("appearance.chat_px").unwrap(), Entry { value: json!(15.0), default: json!(13.0), set: true });
        assert!(!s.entry("appearance.ui_px").unwrap().set);
        assert_eq!(s.entry("folders./p").unwrap().value, json!({ "fold_subagents": "fold", "start_modes": { "codex": "agent" } }));
        assert!(!s.entry("folders./q").unwrap().set);
        assert_eq!(std::fs::read_to_string(d.join("settings.json.before-list")).unwrap(), old);
        assert_eq!(std::fs::read_to_string(d.join("folders.json.before-list")).unwrap(), folders);
        let list: Folders = serde_json::from_str(&std::fs::read_to_string(d.join("folders.json")).unwrap()).unwrap();
        assert_eq!(
            list.folders.iter().map(|f| (f.path.as_str(), f.display.as_str(), f.listed, f.start_modes.len(), f.fold_subagents)).collect::<Vec<_>>(),
            [("/p", "~/p", Some(true), 0, None), ("/q", "~/q", None, 0, None)]
        );
        let text = std::fs::read_to_string(d.join("settings.json")).unwrap();
        assert!(text.contains("\"appearance.chat_px\": 15.0"), "{text}");
        // Once: a second start reads the new file as it is.
        assert_eq!(move_over(&d), None);
        assert_eq!(std::fs::read_to_string(d.join("settings.json")).unwrap(), text);
        // A fresh state folder: nothing moved, nothing kept, dictation not yet recorded.
        let e = dir("fresh");
        let s = Settings::load(&e);
        assert_eq!((s.get(), s.rev()), (AppSettings::default(), 0));
        assert!(!e.join("settings.json.before-list").exists());
        let _ = std::fs::remove_dir_all(d);
        let _ = std::fs::remove_dir_all(e);
    }

    /// Lock-In #1 & #2:
    /// - Pinning first favorite and unpinning the LAST favorite (`["/a"] -> []`) round-trip through
    ///   `wire::settings_changes` + `Settings::write()` + `Settings::load()`.
    /// - Trailing slashes normalize cleanly, duplicates collapse, max 50 and NUL bytes are enforced,
    ///   and `/`, `$HOME`, `~/.ssh`, `~/.aws`, and `pioneer-chat/{prod,test}/state` are rejected.
    #[test]
    fn favorite_folders_persist_clear_last_and_enforce_secret_root_guard() {
        let d = dir("fav-folders");
        let mut s = Settings::load(&d);
        assert!(s.get().chat.favorite_folders.is_empty());

        // Pin first favorite (with trailing slash -> normalized cleanly) via wire::settings_changes.
        let before = s.get();
        let mut after = before.clone();
        after.chat.favorite_folders = vec!["/tmp/pioneer-fav-a/".into(), "/tmp/pioneer-fav-a".into()];
        let changes: Vec<(String, Option<Value>)> = wire::settings_changes(&before, &after)
            .into_iter()
            .map(|c| (c.key, c.value))
            .collect();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].0, "chat.favorite_folders");
        let rev1 = s.write(&changes, "editor", Some(s.rev()), Writer::Editor).unwrap();
        assert_eq!(s.get().chat.favorite_folders, vec!["/tmp/pioneer-fav-a".to_owned()]);

        // Reload from disk: persisted normalized value survives reload.
        let mut s2 = Settings::load(&d);
        assert_eq!(s2.get().chat.favorite_folders, vec!["/tmp/pioneer-fav-a".to_owned()]);

        // Unpin the LAST favorite (`["/tmp/pioneer-fav-a"] -> []`) via wire::settings_changes!
        let before_clear = s2.get();
        let mut after_clear = before_clear.clone();
        after_clear.chat.favorite_folders.clear();
        let clear_changes: Vec<(String, Option<Value>)> = wire::settings_changes(&before_clear, &after_clear)
            .into_iter()
            .map(|c| (c.key, c.value))
            .collect();
        assert_eq!(clear_changes.len(), 1, "clearing last favorite must emit a SettingChange: {clear_changes:?}");
        assert_eq!(clear_changes[0].0, "chat.favorite_folders");
        let _rev2 = s2.write(&clear_changes, "editor", Some(rev1), Writer::Editor).unwrap();
        assert!(s2.get().chat.favorite_folders.is_empty());

        // Reload from disk again: last favorite stays cleanly removed.
        let s3 = Settings::load(&d);
        assert!(s3.get().chat.favorite_folders.is_empty());

        // Security & bounds validation (Lock-In #2).
        let home = crate::agent::home().home;
        for bad_path in [
            "/".to_owned(),
            home.to_string_lossy().into_owned(),
            home.join(".ssh").to_string_lossy().into_owned(),
            home.join(".aws").to_string_lossy().into_owned(),
            home.join(".local/share/pioneer-chat/prod/state").to_string_lossy().into_owned(),
            home.join(".local/share/pioneer-chat/test/state").to_string_lossy().into_owned(),
            "relative/path".to_owned(),
            "/tmp/bad\0path".to_owned(),
        ] {
            let res = normalize_and_check_favorite_folders("chat.favorite_folders", &json!([bad_path]), &home);
            assert!(res.is_err(), "expected {bad_path:?} to be rejected");
        }
        let too_many: Vec<Value> = (0..51).map(|i| json!(format!("/tmp/fav-{i}"))).collect();
        assert!(normalize_and_check_favorite_folders("chat.favorite_folders", &Value::Array(too_many), &home).is_err());

        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn governance_settings_round_trip_toggle_persist_and_reload() {
        let d = dir("gov-roundtrip");
        let mut s = Settings::load(&d);
        let init = s.get();
        assert!(init.governance.use_mold, "use_mold defaults true");
        assert!(init.governance.rust_project_sccache_enabled, "sccache defaults true when flag & host ready");
        assert_eq!(init.governance.sccache_project_cap_gb, 4);
        assert_eq!(init.governance.sccache_global_cap_gb, 16);
        assert_eq!(init.governance.preset, "balanced");
        assert_eq!(init.governance.rust_debug, "lean");

        // Toggle OFF & customize via wire::settings_changes (exact Editor write path).
        let mut edited = init.clone();
        edited.governance.use_mold = false;
        edited.governance.rust_project_sccache_enabled = false;
        edited.governance.sccache_project_cap_gb = 8;
        edited.governance.sccache_global_cap_gb = 32;
        edited.governance.preset = "fast".to_owned();
        edited.governance.build_slots = Some(4);
        edited.governance.jobs_per_build = Some(8);
        let changes: Vec<(String, Option<Value>)> = wire::settings_changes(&init, &edited)
            .into_iter()
            .map(|c| (c.key, c.value))
            .collect();
        assert_eq!(changes.len(), 7, "all 7 governance edits must produce SettingChanges: {changes:?}");
        let rev1 = s
            .write(&changes, "editor", Some(s.rev()), Writer::Editor)
            .expect("all governance.* keys must be registered in settings-list.toml");

        // Reload from disk and verify every override survived.
        let mut reloaded = Settings::load(&d);
        let g = reloaded.get().governance;
        assert!(!g.use_mold);
        assert!(!g.rust_project_sccache_enabled);
        assert_eq!(g.sccache_project_cap_gb, 8);
        assert_eq!(g.sccache_global_cap_gb, 32);
        assert_eq!(g.preset, "fast");
        assert_eq!(g.build_slots, Some(4));
        assert_eq!(g.jobs_per_build, Some(8));

        // Reset back to defaults via None and verify reload restores optimized defaults.
        let reset: Vec<(String, Option<Value>)> = [
            "governance.use_mold",
            "governance.rust_project_sccache_enabled",
            "governance.sccache_project_cap_gb",
            "governance.sccache_global_cap_gb",
            "governance.preset",
            "governance.build_slots",
            "governance.jobs_per_build",
        ]
        .into_iter()
        .map(|k| (k.to_owned(), None))
        .collect();
        reloaded.write(&reset, "editor", Some(rev1), Writer::Editor).unwrap();
        let after_reset = Settings::load(&d).get().governance;
        assert!(after_reset.use_mold);
        assert!(after_reset.rust_project_sccache_enabled);
        assert_eq!(after_reset.sccache_project_cap_gb, 4);
        assert_eq!(after_reset.sccache_global_cap_gb, 16);
        assert_eq!(after_reset.preset, "balanced");
        assert_eq!(after_reset.build_slots, None);
        assert_eq!(after_reset.jobs_per_build, None);

        let _ = std::fs::remove_dir_all(d);
    }
}
