//! Changes that wait for a person's click. The Editor-only settings —
//! `models.dictation`, `harness.agents.*`, a folder's kept rules or agents' rules, and the Gateway's
//! allowed hosts in `~/.pioneer/config` — are never changed
//! by a message alone: the launch secret in `<state>/settings-key` is readable by anything running as the
//! person, and a client that is not a browser can send any Origin, so a socket message may come from an
//! agent. A change of one is held here as pending; every open Editor shows "Allow this change?"; it is
//! applied only when Allow is clicked in an Editor page, carrying the one-time token made for it. Refuse
//! drops it; unanswered, it expires and is shown as expired.
//!
//! The token goes only to connections that loaded the Editor's page: each page load gets a one-time
//! render mark in its HTML (`<meta name="pioneer-render">`), and the socket it opens with that mark is a
//! rendered page. A script that only speaks the socket protocol never has one, so it hears that a change
//! waits, never its token. What this does not stop: a program that fetches the page first (or drives a
//! browser as the person) gets a render mark like the page does. A first step; stronger checks build on it.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::Value;
use wire::{AgentId, Decision, PendingChange, PendingList, Scope};

/// How long a change waits before it expires: five minutes (time to read it and decide; a change
/// nobody answers soon is not one the person is making). `PIONEER_CHAT_CONFIRM_SECS` sets it (the checks).
pub const DEFAULT_SECS: u64 = 300;

/// How long a page load's render mark stays good for opening its socket.
const RENDER_TTL: Duration = Duration::from_secs(600);

/// What a pending change does once allowed.
#[derive(Debug, Clone, PartialEq)]
pub enum Held {
    /// One setting written (or back to its default), as the Editor's; `old` is its value when asked.
    Write { key: String, value: Option<Value>, old: Value },
    /// A kept rule revoked (ours, or an agent's own: `claude:` / `codex:`).
    Revoke { rule_id: String },
    /// The Gateway's allowed hosts written into `~/.pioneer/config` (`old`: the file's list when asked).
    AllowedHosts { hosts: Vec<String>, old: Vec<String> },
    /// An Always answer kept as the folder's rule.
    Keep { folder: String, agent: AgentId, decision: Decision, scope: Scope },
    /// A change to Pioneer's permission overrides that gives an agent more (`pioneer-permission-overrides`).
    Permissions { op: wire::perms::PermissionsOp },
    /// A confirmed change to a Datalake Memory backup setting (`backup.destination`, or decreased retention).
    MemoryBackupSetting { key: String, value: Value, old: Value },
}

impl Held {
    /// What the change is to, apart from the value asked for: a second request for the same thing replaces the
    /// pending one (the newest intent wins), so repeated clicks never stack.
    pub fn target(&self) -> String {
        use wire::perms::PermissionsOp as Op;
        match self {
            Held::Write { key, .. } => format!("write:{key}"),
            Held::Revoke { rule_id } => format!("revoke:{rule_id}"),
            Held::AllowedHosts { .. } => "allowed-hosts".into(),
            Held::Keep { folder, agent, scope, .. } => format!("keep:{folder}:{}:{scope:?}", agent.0),
            Held::Permissions { op } => match op {
                Op::Overrides { agent, .. } => format!("perm-overrides:{}", agent.0),
                Op::Tick { row, agent, .. } => format!("perm-tick:{row}:{}", agent.0),
                Op::All { row, .. } => format!("perm-all:{row}"),
                Op::Delete { row } => format!("perm-delete:{row}"),
                Op::AcceptAll { session_id, .. } => format!("perm-accept-all:{session_id}"),
                Op::AddProject { folder } | Op::RemoveProject { folder } => format!("perm-project:{folder}"),
                Op::SetSafeReads { .. } => "perm-safe-reads".into(),
                Op::AddDiskGrant { path, .. } => format!("perm-disk-add:{path}"),
                Op::SetDiskGrantAccess { id, .. } | Op::RemoveDiskGrant { id } | Op::PromoteDiskGrant { id } => format!("perm-disk:{id}"),
                Op::ClearLegacyRows => "perm-clear-legacy".into(),
                Op::ToggleProtectedPort { port, .. } => format!("perm-port:{port}"),
                Op::SetSandboxEnabled { .. } => "perm-sandbox-enabled".into(),
                Op::SetAgentSandbox { agent, .. } => format!("perm-sandbox-agent:{}", agent.0),
                Op::SetDeviceDefault { category, .. } => format!("perm-device-default:{}", category.id()),
                Op::SetFolderDevice { folder, category, .. } => format!("perm-device-folder:{folder}:{}", category.id()),
                Op::SetFolderPosture { folder, .. } => format!("perm-posture-folder:{folder}"),
                Op::SetChatPosture { session_id, .. } => format!("perm-posture-chat:{session_id}"),
                Op::ApplyPostureToIdle { .. } => "perm-posture-apply-idle".into(),
                Op::SetProjectEnvOptIn { folder, .. } => format!("perm-env-opt-in:{folder}"),
                Op::SetChatConfigOptIn { session_id, target, .. } => format!("perm-chat-cfg-opt-in:{session_id}:{target}"),
            },
            Held::MemoryBackupSetting { key, .. } => format!("memory-backup:{key}"),
        }
    }
}

/// Who asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// A rendered Editor page's Settings.
    Settings,
    /// An Always answer to an approval in a chat.
    Approval,
    /// A connection that did not load the page.
    Connection,
}

impl Origin {
    fn id(self) -> &'static str {
        match self {
            Origin::Settings => "settings",
            Origin::Approval => "approval",
            Origin::Connection => "connection",
        }
    }

    fn words(self) -> &'static str {
        match self {
            Origin::Settings => "the Editor's Settings page",
            Origin::Approval => "an Always answer in a chat",
            Origin::Connection => "another connection",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Pending {
    pub id: String,
    token: String,
    pub held: Held,
    pub what: String,
    pub from: String,
    pub to: String,
    pub origin: Origin,
    /// The page (its connection) that asked, if one did.
    pub page: Option<u64>,
    at_ms: u64,
    expires_ms: u64,
    pub expired: bool,
}

pub struct Confirms {
    items: Vec<Pending>,
    next: u64,
    renders: HashMap<String, Instant>,
    pub secs: u64,
}

impl Default for Confirms {
    fn default() -> Self {
        let secs = std::env::var("PIONEER_CHAT_CONFIRM_SECS").ok().and_then(|s| s.parse().ok()).filter(|s| *s > 0).unwrap_or(DEFAULT_SECS);
        Self { items: Vec::new(), next: 1, renders: HashMap::new(), secs }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// 32 bytes from the system's random source, as hex. Fails closed if `/dev/urandom` cannot be read.
pub fn random_hex() -> String {
    use std::io::Read;
    let mut bytes = [0u8; 32];
    let mut f = std::fs::File::open("/dev/urandom").expect("open /dev/urandom for confirmation token");
    f.read_exact(&mut bytes).expect("read /dev/urandom for confirmation token");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl Confirms {
    /// A fresh render mark for one page load.
    pub fn render_mark(&mut self) -> String {
        let now = Instant::now();
        self.renders.retain(|_, at| now.duration_since(*at) < RENDER_TTL);
        let m = random_hex();
        self.renders.insert(m.clone(), now);
        m
    }

    /// The socket opened with a page load's mark: a rendered page (the mark is used up).
    pub fn take_render(&mut self, mark: &str) -> bool {
        let fresh = self.renders.remove(mark).is_some_and(|at| at.elapsed() < RENDER_TTL);
        fresh && !mark.is_empty()
    }

    /// Hold a change; answers its id.
    /// A pending change to the same thing is replaced, never stacked (the newest intent wins).
    pub fn hold(&mut self, held: Held, what: String, from: String, to: String, origin: Origin, page: Option<u64>) -> String {
        self.drop_target(&held.target());
        let id = format!("pc-{}", self.next);
        self.next += 1;
        let at = now_ms();
        self.items.push(Pending { id: id.clone(), token: random_hex(), held, what, from, to, origin, page, at_ms: at, expires_ms: at + self.secs * 1000, expired: false });
        id
    }

    /// What one connection is told: every pending change; its token only to a rendered page.
    pub fn view(&self, page: u64, rendered: bool) -> PendingList {
        let items = self
            .items
            .iter()
            .map(|p| PendingChange {
                id: p.id.clone(),
                what: p.what.clone(),
                from: p.from.clone(),
                to: p.to.clone(),
                requested_by: p.origin.words().into(),
                origin: p.origin.id().into(),
                yours: p.page == Some(page),
                at_ms: p.at_ms,
                expires_ms: p.expires_ms,
                state: if p.expired { "expired".into() } else { "open".into() },
                token: (rendered && !p.expired).then(|| p.token.clone()),
            })
            .collect();
        PendingList { items, secs: self.secs }
    }

    /// A person's answer: the open change with this id and token, taken out (one time).
    pub fn take(&mut self, id: &str, token: &str) -> Result<Pending, String> {
        let Some(i) = self.items.iter().position(|p| p.id == id) else { return Err("that change is no longer waiting".into()) };
        if self.items[i].expired {
            return Err("that change expired; nothing was changed".into());
        }
        if token.is_empty() || !same(&self.items[i].token, token) {
            return Err("not answered: only a click in the Editor's page answers this".into());
        }
        Ok(self.items.remove(i))
    }

    /// Take away any pending change to this thing (a newer change to it was made or held); answers whether one was.
    pub fn drop_target(&mut self, target: &str) -> bool {
        let n = self.items.len();
        self.items.retain(|p| p.held.target() != target);
        n != self.items.len()
    }

    /// Mark the changes whose time is up; answers whether any was.
    pub fn expire_due(&mut self) -> bool {
        let now = now_ms();
        let mut any = false;
        for p in self.items.iter_mut().filter(|p| !p.expired && p.expires_ms <= now) {
            p.expired = true;
            any = true;
        }
        any
    }

    /// Put away an expired one (only expired ones; an open one needs a person's answer).
    pub fn dismiss(&mut self, id: &str) -> bool {
        let n = self.items.len();
        self.items.retain(|p| !(p.id == id && p.expired));
        n != self.items.len()
    }
}

// ---- In plain words ----

/// Where speech is sent, from `models.dictation`'s value.
pub fn speech_words(v: &Value) -> String {
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_owned();
    match v.get("kind").and_then(|k| k.as_str()) {
        Some("local") => format!("the model on this machine in {}", s("folder")),
        Some("service") => {
            let key = s("key_env");
            format!("the model service {} (model {}, {})", s("url"), s("model"), if key.is_empty() { "no key".into() } else { format!("key from ${key}") })
        }
        _ => "nothing chosen".into(),
    }
}

/// An agent's model service, from its setting's value (an agent that runs from a checkout: its entry's `checkout`);
/// `unset`: where it comes from when unset (our harness's "harness.toml's").
pub fn service_words(v: &Value, unset: &str) -> String {
    if v.is_null() || v.as_object().is_some_and(|o| o.is_empty()) {
        return format!("not set ({unset})");
    }
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_owned();
    let key = s("key_env");
    format!("{} (model {}, {})", s("url"), s("model"), if key.is_empty() { "no key".into() } else { format!("key from ${key}") })
}

pub fn agent_short(a: &str) -> &str {
    a.rsplit('/').next().unwrap_or(a)
}

pub fn scope_words(s: &Scope) -> String {
    match s {
        Scope::Edits => "edits to any file in the folder".into(),
        Scope::Command { command } => format!("run {command}"),
        Scope::Tool { name } => format!("use {name}"),
        Scope::McpTool { server, tool } => format!("use {tool} of {server}"),
        Scope::McpServer { server } => format!("use all tools on {server}"),
        Scope::SafeReads | Scope::Prefix { .. } | Scope::Exact { .. } | Scope::ReadFolder { .. } => wire::perms::rule_words(s),
    }
}

pub fn decided(d: Decision) -> &'static str {
    if d == Decision::Reject { "rejected always" } else { "allowed always" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_request_for_the_same_change_replaces_the_pending_one() {
        use wire::perms::PermissionsOp as Op;
        let mut c = Confirms { secs: 60, ..Default::default() };
        let a = wire::AgentId("harness/one".into());
        let b = wire::AgentId("harness/two".into());
        let on = |agent: &wire::AgentId| Held::Permissions { op: Op::Overrides { agent: agent.clone(), on: true } };
        for _ in 0..8 {
            c.hold(on(&a), "w".into(), "off".into(), "on".into(), Origin::Settings, Some(1));
        }
        assert_eq!(c.view(1, true).items.len(), 1, "eight clicks, one pending change");
        let last = c.hold(on(&a), "w".into(), "off".into(), "on".into(), Origin::Settings, Some(1));
        assert_eq!(c.view(1, true).items[0].id, last, "the newest one is kept");
        c.hold(on(&b), "w".into(), "off".into(), "on".into(), Origin::Settings, Some(1));
        c.hold(Held::Permissions { op: Op::Tick { row: "allow-1".into(), agent: a.clone(), on: true } }, "w".into(), "a".into(), "b".into(), Origin::Settings, Some(1));
        assert_eq!(c.view(1, true).items.len(), 3, "other changes stay");
        // Its reverse, applied at once, takes the pending one away.
        let off = Held::Permissions { op: Op::Overrides { agent: a.clone(), on: false } };
        assert!(c.drop_target(&off.target()));
        assert_eq!(c.view(1, true).items.len(), 2);
        assert!(!c.drop_target(&off.target()));
    }

    #[test]
    fn a_held_change_is_answered_once_with_its_token_and_only_a_rendered_page_gets_it() {
        let mut c = Confirms { secs: 60, ..Default::default() };
        let id = c.hold(Held::Revoke { rule_id: "rule-1".into() }, "w".into(), "a".into(), "b".into(), Origin::Settings, Some(3));
        let script = c.view(9, false);
        assert!(script.items[0].token.is_none() && !script.items[0].yours);
        let page = c.view(3, true);
        let tok = page.items[0].token.clone().unwrap();
        assert!(page.items[0].yours);
        assert!(c.take(&id, "").is_err());
        assert!(c.take(&id, &"0".repeat(64)).is_err());
        assert!(c.take(&id, &tok).is_ok());
        assert!(c.take(&id, &tok).is_err(), "one time");
    }

    #[test]
    fn a_change_expires_and_an_expired_one_cannot_be_allowed() {
        let mut c = Confirms { secs: 0, ..Default::default() };
        let id = c.hold(Held::Revoke { rule_id: "rule-1".into() }, "w".into(), "a".into(), "b".into(), Origin::Connection, None);
        let tok = c.items[0].token.clone();
        assert!(c.expire_due());
        assert_eq!(c.view(1, true).items[0].state, "expired");
        assert!(c.view(1, true).items[0].token.is_none());
        assert!(c.take(&id, &tok).is_err());
        assert!(c.dismiss(&id));
    }

    #[test]
    fn a_render_mark_opens_one_socket() {
        let mut c = Confirms::default();
        let m = c.render_mark();
        assert!(c.take_render(&m));
        assert!(!c.take_render(&m));
        assert!(!c.take_render(""));
    }
}
